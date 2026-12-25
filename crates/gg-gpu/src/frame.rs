//! Frames in flight: each frame records its commands and submits them.
//!
//! A timeline semaphore paces the frames, so the CPU gets at most `FRAMES_IN_FLIGHT` frames ahead
//! of the GPU.
//!
//! - A frame runs the passes of a [`Graph`] in order, and places every barrier between them. It
//!   can render into several targets, such as an app's windows, and present all their swapchains
//!   at once. Its later passes can sample what its earlier ones rendered offscreen.
//! - On a device that has a compute queue, passes added to run on it run there. They run in
//!   batches of their own, and semaphores order those against the graphics queue's (see
//!   `batches`).
//! - A frame reads back a few pixels of the IDs its passes render, small buffers its compute
//!   shaders write, and the times its passes took on the GPU. The frame two later finds them read.
//!   That frame reuses the first frame's resources once the first has finished.
//! - On a device that uploads through a transfer queue, a frame's copies go in a submission of
//!   their own. Another timeline paces those submissions, and no frame waits for it.
//! - On a device with ray queries, a frame builds acceleration structures before its passes. On one
//!   with micromaps, build passes also build BLASes over micromaps (see `builds`).

#[deny(unsafe_code)]
mod batches;
mod builds;
mod compute;
#[deny(unsafe_code)]
pub(crate) mod graph;
mod marks;
mod pass;
mod timer;
mod transients;
mod upload;

use std::ffi::{CStr, CString};
use std::fmt;
use std::mem::ManuallyDrop;
use std::ops::Range;
use std::slice;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ash::vk;
use gg_core::{Error, Result};
use tracing::error;

use crate::bindless::PUSH_CONSTANTS;
use crate::buffer::Buffer;
use crate::codes;
use crate::swapchain::{Failure, Stretch, failure};
use crate::vma::Memory;
use crate::wait::Watch;
use crate::{
    COLOR_RANGE, ColorImage, DEPTH_RANGE, DepthImage, Device, StorageImage, Swapchain, copy_region,
    vk_error, vk_failed,
};
use batches::{Plan, Timelines, Written};
use graph::{Access, BufferDecl, Hazard, ImageDecl, PassKind, Queue, Use};
use marks::Marks;
use timer::Timer;
use transients::Transients;
use upload::Arena;

pub use builds::Build;
pub use compute::Compute;
pub use graph::{
    BufferId, BuildPass, ComputePass, Graph, ImageId, ImageKind, MAX_BUFFER_READ, MAX_BUFFER_READS,
    PassId, RenderPass,
};
pub use pass::{Indices, Pass};
pub use transients::{BUFFER_SHRINK_WINDOW, SKIP_EVICT_FRAMES, UNDECLARED_FRAMES};
pub use upload::Upload;

/// How many frames the GPU works on at once.
pub(crate) const FRAMES_IN_FLIGHT: u64 = 2;

/// The most IDs a frame reads back ([`Frame::read_ids`]).
pub const MAX_READS: usize = 64;

/// The most BLAS compacted-size queries a frame records ([`Frame::query_compacted_size`],
/// [`Build::query_compacted_size`]).
pub const MAX_COMPACTION_QUERIES: usize = 64;

const ID_BYTES: usize = size_of::<[u32; 2]>();

/// What the frames' arenas hold and the most a frame has taken, in bytes.
///
/// [`Frames::arenas`] gives them. [`Frame::upload`] copies into the arenas. A run's log compares
/// the two: an arena grows by doubling, then keeps about a quarter more than its frames take, up to
/// the device's buffer limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Arenas {
    /// The bytes of every slot's arena's buffers.
    pub held: u64,
    /// The most bytes one frame's uploads took of its arena, each from a multiple of 16.
    pub peak: u64,
}

/// What a frame renders or computes into.
pub enum Target<'a> {
    /// The next image of a window's swapchain, presented when the frame is submitted.
    Swapchain(&'a mut Swapchain),
    /// An offscreen image.
    Image(&'a mut ColorImage),
    /// A storage image. Compute passes write it and passes sample it, but no pass draws into it.
    Storage(&'a mut StorageImage),
    /// An image of depth that lasts from frame to frame.
    ///
    /// Passes draw depth into it ([`RenderPass::depth`]), sample it, and copy depth into it and
    /// from it ([`Graph::copy_depth`]). No pass draws colors into it, writes it as storage or
    /// reads it back.
    Depth(&'a mut DepthImage),
}

/// A rectangle of texels that [`Frame::copy_depth`] copies: `size` texels from `from` in the
/// image copied from, to `to` in the image copied into.
///
/// Corners are columns and rows from the top left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CopyRegion {
    /// The top-left texel copied from.
    pub from: [u32; 2],
    /// The top-left texel copied into.
    pub to: [u32; 2],
    /// The width and height in texels.
    pub size: [u32; 2],
}

/// How many rectangles one `vkCmdCopyImage` of [`Frame::copy_depth`] copies. More go in more
/// commands, so the copies need no allocation.
const COPIES: usize = 16;

/// The resources of the frames in flight, and the timeline semaphore that paces them.
///
/// A device's resources retire by its frames, so a device has one `Frames` at a time. Once a
/// `Frames` has begun a frame, the device has no other `Frames` for its whole life.
pub struct Frames {
    device: Arc<Device>,
    /// Reaches N when the Nth frame has finished on the GPU, on every queue.
    timeline: vk::Semaphore,
    submitted: u64,
    /// What the frame timeline had reached as the frame being recorded began. Frames up to it have
    /// finished on the GPU.
    finished: u64,
    slots: Vec<Slot>,
    /// For a device with a compute queue, each queue's timeline, by [`Queue::index`]. Reaches N
    /// when the queue has run its Nth batch; null otherwise.
    queue_timelines: [vk::Semaphore; 2],
    /// How far the timelines are planned and waited for, as the last frame begun left them.
    timelines: Timelines,
    plan: Plan,
    #[cfg(target_os = "macos")]
    packets: Option<crate::metal::Packets>,
    batch_commands: Vec<vk::CommandBuffer>,
    /// Whether the frame being recorded has written a buffer outside its passes, in its first
    /// batch. A compute-queue batch then waits for that batch.
    buffers_written: bool,
    /// What frames wrote outside their passes that no compute-queue batch has waited for.
    written: Written,
    arenas: Vec<Arena>,
    staging: Arena,
    /// For a device that uploads through a transfer queue, reaches N when the Nth submission of
    /// copies has finished; null otherwise.
    transfer_timeline: vk::Semaphore,
    /// How many times copies have been submitted. They're counted apart from frames, because a
    /// frame may submit none.
    transfers_submitted: u64,
    /// The command buffers copies record into, each with the submission it was last in. A frame
    /// takes one whose submission has finished, or makes another, so no frame waits.
    transfers: Vec<TransferCommands>,
    /// What the transfer timeline had reached as the frame being recorded began. Copies submitted
    /// up to then have finished.
    transfers_finished: u64,
    /// The submission of copies the frame being recorded waits on, 0 for none. It's the last
    /// submission that filled what the frame takes over from the transfer queue.
    transfer_wait: u64,
    /// What frames read IDs back into, [`MAX_READS`] for each slot, in slot order. Made by the
    /// first read, so apps that read none hold none.
    reads: Option<Buffer>,
    /// What the last frame to use the slot of the frame being begun read back. It's what
    /// [`Frame::ids_read`] gives.
    read: Read,
    /// What frames read buffers back into ([`Frame::read_back`]).
    ///
    /// It holds [`MAX_BUFFER_READ`] bytes for each of a frame's [`MAX_BUFFER_READS`]. Each slot's
    /// part follows the part of the slot before. The first read makes it.
    buffer_reads: Option<Buffer>,
    /// What [`Frame::buffer_read`] gives for the frame being begun.
    ///
    /// It holds the number of the frame whose buffer reads the frame being begun gives (0 for
    /// none), what that frame read, and the bytes of each read.
    buffer_read: (
        u64,
        BufferReads,
        [[u8; MAX_BUFFER_READ as usize]; MAX_BUFFER_READS],
    ),
    /// What the frame two before the frame being begun queried for compacted BLAS sizes
    /// ([`Frame::compacted_sizes`]), as `(tag, compacted_size)` pairs.
    compaction_results: Vec<(u64, u64)>,
    /// What each slot's frames read offscreen images back into ([`Frame::read_image`]), in slot
    /// order.
    image_reads: Vec<ImageReads>,
    /// For each target of the frame being recorded, its image as the commands so far leave it.
    /// `None` for a swapchain that had no image ready.
    images: Vec<Option<Tracked>>,
    transients: Transients,
    /// The passes' timestamps on each queue, by [`Queue::index`].
    timers: [Timer; 2],
    /// The GPU time of the last frame whose timestamps came back, as [`Frames::gpu_time`] says.
    gpu_time: Option<Duration>,
    /// The last timestamp of the last frame that was timed, in the bits that count.
    timed_end: Option<u64>,
    /// The stages of the last frame whose timestamps came back, as [`Frames::stage_times`] says.
    stage_times: Vec<(&'static str, Duration)>,
    /// How far the GPU got through each frame, where passes are marked ([`Frames::mark_passes`]).
    marks: Option<Marks>,
    /// The barriers before the pass or the blit being recorded, kept so frames don't allocate.
    barriers: Vec<vk::ImageMemoryBarrier2<'static>>,
    buffer_barriers: Vec<vk::BufferMemoryBarrier2<'static>>,
    /// The last frame's list of targets, emptied. The next frame reuses its memory.
    spare_targets: Vec<Target<'static>>,
    /// The bytes the next frame begun takes of its arena ([`Frames::reserve`]).
    reserve: u64,
    /// The largest single upload in the next frame's reserve ([`Frames::reserve_sized`]).
    reserved_largest: u64,
    scratch: Scratch,
    /// How long the last `begin` waited, as [`Frames::waited`] describes.
    waited: Duration,
    /// Whether a frame begun is still being recorded. It's cleared as the frame is submitted or
    /// dropped, so a forgotten frame is caught as the next begins.
    recording: bool,
    /// Whether a frame failed in one of these ways:
    ///
    /// - It failed after acquiring an image, other than by another target's swapchain failing.
    /// - It failed to submit.
    /// - It lost the device.
    ///
    /// Such a failure can leave the semaphores its acquires signaled with no wait pending, so no
    /// frame begins after it. A swapchain's own failure affects only that swapchain. A failed
    /// acquire signals nothing, and a present waits on nothing of the frame's. A failed submit can
    /// leave the frame's batches running, and the frame timeline never counts them. So the drop
    /// waits for the whole device after a failed submit.
    failed: bool,
}

/// A target's image as the frame being recorded uses it.
#[derive(Clone, Copy, Debug)]
struct Tracked {
    /// The swapchain image's index, or 0 for an offscreen image.
    index: u32,
    /// The layout the frame's commands so far leave it in.
    layout: vk::ImageLayout,
    /// What the image's earlier uses left for its next use to wait for.
    hazard: Hazard,
}

/// What one frame in flight records into and synchronizes with.
struct Slot {
    /// Each queue's command pool, by [`Queue::index`]; null for a queue the device doesn't have.
    pools: [vk::CommandPool; 2],
    /// The command buffers made from each pool, each with its name.
    ///
    /// The frame's batches on the pool's queue take them in turn. The name is kept to name the
    /// command buffer again as it's begun, without allocating.
    commands: [Vec<(vk::CommandBuffer, CString)>; 2],
    /// For each target, signaled when the swapchain image the frame renders into is ready. Each
    /// slot has as many as the most targets any frame has had.
    acquired: Vec<vk::Semaphore>,
    /// The number of the frame that last began in the slot (0 for none), and how many IDs it read
    /// back into the slot's part of `Frames::reads`.
    reads: (u64, usize),
    /// The buffers that frame read back into the slot's part of `Frames::buffer_reads`.
    buffer_reads: BufferReads,
    /// Query pool for BLAS compacted sizes (`ACCELERATION_STRUCTURE_COMPACTED_SIZE_KHR`), created
    /// lazily on the first query in this slot; null until then.
    compaction_pool: vk::QueryPool,
    /// Tags paired with each compaction query recorded in this slot's frame, in query order.
    compaction_tags: Vec<u64>,
    /// How many compaction queries were recorded in this slot's frame.
    compaction_used: u32,
    /// Whether the slot's last frame with compaction queries was submitted to the GPU.
    compaction_submitted: bool,
}

/// The buffers a frame read back, in order, each into its own part of its slot's part.
///
/// It holds each buffer's name and bytes read, and how many buffers the frame read.
#[derive(Clone, Copy, Debug, Default)]
struct BufferReads {
    reads: [(&'static str, usize); MAX_BUFFER_READS],
    count: usize,
}

/// A command buffer that copies on the transfer queue record into. It serves one submission at a
/// time.
struct TransferCommands {
    pool: vk::CommandPool,
    commands: vk::CommandBuffer,
    /// The pool's and the commands' name. It's kept to name the commands again as they're begun,
    /// without allocating.
    name: CString,
    /// The submission of copies the commands were last in; 0 for none. The commands are free once
    /// the transfer timeline has reached it.
    submitted: u64,
}

/// The IDs a frame read back, as the next frame in its slot found them once the frame had
/// finished.
struct Read {
    /// The frame's number; 0 for none.
    frame: u64,
    /// How many of `values` it read.
    count: usize,
    values: [[u32; 2]; MAX_READS],
}

/// The buffer a slot's frames read an offscreen image back into, and what the last read was.
///
/// The first read that needs the buffer makes it or makes it larger.
#[derive(Default)]
struct ImageReads {
    buffer: Option<Buffer>,
    /// The number of the frame that read into it last (0 for none), the image's size, and its
    /// bytes.
    frame: u64,
    size: [u32; 2],
    bytes: u64,
}

/// An offscreen image or one of its pixels as a frame read it back, once the frame finished.
/// [`Frames::image_read`] gives it.
pub struct ImageRead<'a> {
    size: [u32; 2],
    bytes: u64,
    buffer: &'a Buffer,
}

impl ImageRead<'_> {
    /// The width and height read, both 1 for [`Frame::read_pixel`].
    pub fn size(&self) -> [u32; 2] {
        self.size
    }

    /// How many bytes the image's pixels take.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Copies the image's pixels into `out`, without allocating.
    ///
    /// The pixels are tightly packed rows in the image's format, top row first: sRGB RGBA8 for a
    /// graph color image or sRGB target, linear RGBA in 16-bit floats for a graph HDR image, or as
    /// the target's [`ColorSpace`] has them.
    ///
    /// # Panics
    ///
    /// - `out` doesn't hold [`bytes`](Self::bytes) bytes.
    ///
    /// [`ColorSpace`]: crate::ColorSpace
    pub fn read_into(&self, out: &mut [u8]) -> Result<()> {
        let [width, height] = self.size;
        assert_eq!(
            out.len() as u64,
            self.bytes,
            "a {width}x{height} image's {} bytes fill what they're read into",
            self.bytes
        );
        self.buffer.read_into(0, out)
    }
}

/// A batch's submission.
///
/// It holds its waits and signals, in `Scratch::waits` and `Scratch::signals`, and the value of
/// the other queue's timeline it waits for, 0 for none.
struct Submission {
    waits: Range<usize>,
    signals: Range<usize>,
    waits_on: u64,
}

/// The lists submissions and their present are built in, kept so frames don't allocate.
#[derive(Default)]
struct Scratch {
    /// The regions of a buffer's write, as [`Frame::write_buffer_pieces`] copies them.
    copies: Vec<vk::BufferCopy>,
    /// The regions of a texture's write, as [`Frame::write_texture_regions`] copies them.
    image_copies: Vec<vk::BufferImageCopy>,
    waits: Vec<vk::SemaphoreSubmitInfo<'static>>,
    signals: Vec<vk::SemaphoreSubmitInfo<'static>>,
    commands: Vec<vk::CommandBufferSubmitInfo<'static>>,
    batches: Vec<Submission>,
    /// The batches submitted in a call. It's emptied between calls, because their lists borrow
    /// the lists above.
    submits: Vec<vk::SubmitInfo2<'static>>,
    rendered: Vec<vk::Semaphore>,
    swapchains: Vec<vk::SwapchainKHR>,
    images: Vec<u32>,
    /// Each present's fence, if every swapchain gave one ([`Swapchain::present_fence`]).
    fences: Vec<vk::Fence>,
    results: Vec<vk::Result>,
}

impl Frames {
    /// Makes the frames that render with `device`, and their resources in flight.
    ///
    /// # Panics
    ///
    /// If the device has a `Frames`, or had one that began a frame. This one's frame numbers
    /// would repeat that one's.
    pub fn new(device: &Arc<Device>) -> Result<Self> {
        // The timers are made before the claim. They hold nothing of the device's until a frame
        // is timed, so neither a failure here nor a refused claim leaves anything to destroy.
        let timers = [
            Timer::new(device, Queue::Graphics)?,
            Timer::new(device, Queue::Compute)?,
        ];
        device.claim_frames();
        // From here on, dropping `frames` destroys what has been made so far. It also gives up
        // the claim, because it began no frame.
        let mut frames = Self {
            device: device.clone(),
            timeline: vk::Semaphore::null(),
            submitted: 0,
            finished: 0,
            slots: Vec::new(),
            queue_timelines: [vk::Semaphore::null(); 2],
            timelines: Timelines::default(),
            plan: Plan::default(),
            #[cfg(target_os = "macos")]
            packets: None,
            batch_commands: Vec::new(),
            buffers_written: false,
            written: Written::default(),
            arenas: (0..FRAMES_IN_FLIGHT).map(Arena::frame).collect(),
            staging: Arena::staging(),
            transfer_timeline: vk::Semaphore::null(),
            transfers_submitted: 0,
            transfers: Vec::new(),
            transfers_finished: 0,
            transfer_wait: 0,
            reads: None,
            read: Read {
                frame: 0,
                count: 0,
                values: [[0; 2]; MAX_READS],
            },
            buffer_reads: None,
            buffer_read: (
                0,
                BufferReads::default(),
                [[0; MAX_BUFFER_READ as usize]; MAX_BUFFER_READS],
            ),
            compaction_results: Vec::with_capacity(MAX_COMPACTION_QUERIES),
            image_reads: (0..FRAMES_IN_FLIGHT)
                .map(|_| ImageReads::default())
                .collect(),
            images: Vec::new(),
            transients: Transients::new(device),
            timers,
            gpu_time: None,
            timed_end: None,
            stage_times: Vec::with_capacity(timer::MOST_STAGES),
            marks: None,
            barriers: Vec::new(),
            buffer_barriers: Vec::new(),
            spare_targets: Vec::new(),
            reserve: 0,
            reserved_largest: 0,
            scratch: Scratch::default(),
            waited: Duration::ZERO,
            recording: false,
            failed: false,
        };
        let raw = device.raw();
        let mut timeline_info =
            vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE);
        let info = vk::SemaphoreCreateInfo::default().push_next(&mut timeline_info);
        // SAFETY: the device is live, with timeline semaphores enabled.
        frames.timeline = unsafe { raw.create_semaphore(&info, None) }.map_err(vk_failed(
            "vkCreateSemaphore",
            "semaphore \"frame timeline\"",
        ))?;
        // SAFETY: the semaphore is live.
        unsafe { device.set_name(frames.timeline, "frame timeline") };
        let transfer_family = device.transfer_family();
        if transfer_family.is_some() {
            // SAFETY: as above.
            frames.transfer_timeline = unsafe { raw.create_semaphore(&info, None) }.map_err(
                vk_failed("vkCreateSemaphore", "semaphore \"upload timeline\""),
            )?;
            // SAFETY: the semaphore is live.
            unsafe { device.set_name(frames.transfer_timeline, "upload timeline") };
        }
        let compute_family = device.compute_family();
        if compute_family.is_some() {
            for (timeline, name) in (frames.queue_timelines.iter_mut())
                .zip(["graphics queue timeline", "compute queue timeline"])
            {
                // SAFETY: as above.
                *timeline = unsafe { raw.create_semaphore(&info, None) }.map_err(vk_failed(
                    "vkCreateSemaphore",
                    format_args!("semaphore {name:?}"),
                ))?;
                // SAFETY: the semaphore is live.
                unsafe { device.set_name(*timeline, name) };
            }
        }
        for i in 0..FRAMES_IN_FLIGHT {
            // The slot goes in the list first, so dropping `frames` destroys the pools made.
            frames.slots.push(Slot {
                pools: [vk::CommandPool::null(); 2],
                commands: [Vec::new(), Vec::new()],
                acquired: Vec::new(),
                reads: (0, 0),
                buffer_reads: BufferReads::default(),
                compaction_pool: vk::QueryPool::null(),
                compaction_tags: Vec::with_capacity(MAX_COMPACTION_QUERIES),
                compaction_used: 0,
                compaction_submitted: false,
            });
            let slot = frames.slots.last_mut().expect("just pushed");
            let families = [Some(device.graphics_family()), compute_family];
            let names = ["graphics", "compute"];
            for ((pool, family), queue) in slot.pools.iter_mut().zip(families).zip(names) {
                if let Some(family) = family {
                    *pool = command_pool(device, family, &format!("frame {i} {queue}"))?;
                }
            }
        }
        Ok(frames)
    }

    /// Starts a frame that runs `graph`'s passes and renders into `targets`.
    ///
    /// `targets` are the graph's targets, by index. The frame starts once the GPU has finished the
    /// frame that last used this one's resources.
    ///
    /// Targets:
    ///
    /// - The first paces the frame: a swapchain waits until the display lets go of an image, unless
    ///   it keeps one already ([`await_next`](Self::await_next)).
    ///   Returns `None` if the first has nothing to render into, like a minimized window's
    ///   swapchain.
    /// - The others are rendered into only if their swapchains have an image free at once, so a
    ///   slower display doesn't slow the frame. An offscreen image is always rendered into.
    /// - A later swapchain whose window isn't shown is left out ([`Swapchain::set_visible`]). On
    ///   macOS, asking for an image can block for up to a second, whatever timeout it's given.
    /// - A later swapchain is left out with a warning, like one without an image free, if it's
    ///   lost for good ([`Swapchain::lost`]) or its acquire fails other than by device loss.
    /// - A swapchain whose surface was lost makes another for its window as it acquires.
    ///
    /// The graph's own images are an earlier frame's if that frame's graph declared them alike by
    /// name, kind and size. The uses of the images that share memory must also still not overlap.
    /// Otherwise the images are made again, and the old ones retire.
    ///
    /// Once this slot's last frame has finished, its read-backs ([`Frame::read_ids`],
    /// [`Frame::read_back`]) come out through [`Frame::ids_read`] and [`Frame::buffer_read`]. Its
    /// pass times come out through [`Frames::gpu_time`]. The slot forgets them only as a frame
    /// begins.
    ///
    /// Fails before anything is acquired:
    ///
    /// - With the first target's error.
    /// - If the graph's images or buffers can't be made, such as with `gpu.image_too_large` for a
    ///   side past the device's limit, or `gpu.out_of_memory`.
    /// - With `gpu.out_of_memory` if the slot's arena can't hold what [`Frames::reserve`] asked.
    ///
    /// A frame whose graph or arena didn't fit leaves the frames as one with nothing to render into
    /// does: they haven't [`failed`](Frames::failed), and the next frame may begin.
    ///
    /// - It keeps the arena's buffers, and the graph's buffers and images, that the frames before
    ///   it had. Only an image it declares at another size, or makes again because its uses now
    ///   overlap another's, goes at once. So a graph that fit before needs no more memory to fit
    ///   again, unless such an image of its own went.
    /// - What it made stays too, until frames that begin go without it: a buffer for one such
    ///   frame, an image for [`UNDECLARED_FRAMES`] in a row.
    /// - It [settles](Frames::settle), so what it let go of is destroyed before the next frame
    ///   begins.
    ///
    /// Fails with `gpu.frame_failed` once a frame has failed in one of these ways:
    ///
    /// - It failed after acquiring an image, except by another target's swapchain failing.
    /// - It failed to submit.
    /// - It lost the device.
    ///
    /// That frame's acquires' semaphores may have no wait pending, so no frame can begin again,
    /// and the frames can only be dropped. A swapchain's present that fails otherwise fails only
    /// that swapchain.
    ///
    /// # Panics
    ///
    /// - `targets` is empty or holds one another device made.
    /// - The graph uses a target `targets` doesn't have, or uses a swapchain's image other than
    ///   to draw into it.
    /// - The graph uses a target as depth or copies depth into it, and it isn't a
    ///   [`Target::Depth`].
    /// - The graph uses a [`Target::Depth`] other than as depth, sampled, or copied into or from
    ///   as depth: as a color target, as storage, or read back.
    /// - The last frame was forgotten rather than submitted or dropped.
    pub fn begin<'a>(
        &'a mut self,
        targets: impl IntoIterator<Item = Target<'a>>,
        graph: &'a Graph,
    ) -> Result<Option<Frame<'a>>> {
        let _zone = gg_core::zone!();
        assert!(
            !self.recording,
            "frame {} was forgotten rather than submitted or dropped, so its images were never \
             presented and the semaphores its acquires signaled can't be used again",
            self.submitted + 1
        );
        if self.failed {
            return Err(Error::new(
                codes::GPU_FRAME_FAILED,
                "a frame failed after acquiring an image, or to submit, or the device was lost, \
                 which can leave its semaphores signaled, so no frame begins after it; the frames \
                 can only be dropped",
            ));
        }
        let slot = (self.submitted % FRAMES_IN_FLIGHT) as usize;
        let reserve = std::mem::take(&mut self.reserve);
        let reserved_largest = std::mem::take(&mut self.reserved_largest);
        self.waited = Duration::ZERO;
        if let Some(previous) = self.submitted.checked_sub(FRAMES_IN_FLIGHT) {
            let start = Instant::now();
            self.wait(previous + 1)?;
            self.waited = start.elapsed();
        }
        // Frames past the one waited for may have finished too, such as the last before a run of
        // frames that didn't begin. What they were the last to use goes now.
        self.note_finished()?;
        self.transfer_wait = 0;
        // SAFETY: the slot's last frame has finished, so no submitted frame that the GPU may still
        // run uses its set.
        unsafe { self.device.bindless().apply(self.device.raw(), slot) };
        // The slot's last frame has finished, and its reads, compaction queries and timestamps
        // with it.
        self.find_read(slot)?;
        self.find_compactions(slot)?;
        let mut clock = None;
        for timer in &mut self.timers {
            timer.finished(&self.device, slot, &mut clock)?;
        }
        self.time_finished();
        let mut list: Vec<Target<'a>> = std::mem::take(&mut self.spare_targets);
        list.extend(targets);
        assert!(!list.is_empty(), "a frame renders into at least one target");
        // These checks come before any image is acquired, because a panic or failure would leave
        // the image unpresented.
        for target in &list {
            match target {
                Target::Swapchain(swapchain) => self
                    .device
                    .check_made("a swapchain among the targets", swapchain.device()),
                Target::Image(image) => self
                    .device
                    .check_made("an offscreen image among the targets", image.device()),
                Target::Storage(image) => self
                    .device
                    .check_made("a storage image among the targets", image.device()),
                Target::Depth(image) => self
                    .device
                    .check_made("a depth image among the targets", image.device()),
            }
        }
        check_targets(graph, &list);
        if let Err(error) = self.transients.prepare(graph) {
            self.spare_targets = emptied(list);
            self.unbegin(true)?;
            if error.code() == codes::GPU_OUT_OF_MEMORY && self.transients.note_oom_skip(graph) {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the OOM error is returned to the caller; a settle failure is secondary"
                )]
                let _ = self.settle();
            }
            return Err(error);
        }
        // Every slot grows to the most targets at once. A set bound only some frames, such as the
        // sky's light as the sun rises, can land in one slot each time, until a late frame shifts
        // it into the other, which would then allocate.
        for (i, Slot { acquired, .. }) in self.slots.iter_mut().enumerate() {
            while acquired.len() < list.len() {
                let name = format!("frame {i} target {} image acquired", acquired.len());
                // SAFETY: the device is live.
                let semaphore = unsafe {
                    self.device
                        .raw()
                        .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
                }
                .map_err(vk_failed(
                    "vkCreateSemaphore",
                    format_args!("semaphore {name:?}"),
                ))?;
                // SAFETY: the semaphore is live.
                unsafe { self.device.set_name(semaphore, &name) };
                acquired.push(semaphore);
            }
        }
        // The arena makes room before any image is acquired, so a frame whose uploads don't fit
        // fails while it can still be dropped. Buffers it lets go retire with the frame begun.
        self.device.frame_begun(self.submitted + 1);
        if let Err(error) = self.arenas[slot].reset(&self.device, reserve, reserved_largest) {
            self.spare_targets = emptied(list);
            self.unbegin(true)?;
            if error.code() == codes::GPU_OUT_OF_MEMORY && self.transients.note_oom_skip(graph) {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the OOM error is returned to the caller; a settle failure is secondary"
                )]
                let _ = self.settle();
            }
            return Err(error);
        }
        // What the graph leaves undeclared goes, as the frame begins. Only `start` can still fail
        // the frame for want of memory: acquiring, a swapchain made again as it acquires, the
        // command pool it resets, or the command buffers it allocates and begins. A frame that
        // failed above kept it for the next.
        self.transients.let_go(graph);
        // What the frame leaves of the buffers and the timelines takes effect only once it begins.
        let transients = &self.transients;
        let computes = self.device.compute_family().is_some();
        let crossing = |buffer| transients.crossing(BufferId(buffer as u32));
        self.plan.make(graph, computes, crossing, self.timelines);
        #[cfg(target_os = "macos")]
        if graph.after_metal.is_none() {
            self.packets = None;
        }
        self.images.clear();
        if let Err(error) = self.start(slot, &mut list) {
            // A swapchain image acquired before the failure goes unpresented, and its semaphore
            // stays signaled, so no frame may acquire with it again.
            self.failed |= (list.iter().zip(&self.images))
                .any(|(target, image)| matches!(target, Target::Swapchain(_)) && image.is_some());
            self.spare_targets = emptied(list);
            self.unbegin(false)?;
            return Err(error);
        }
        if self.images.is_empty() {
            self.spare_targets = emptied(list);
            self.unbegin(false)?;
            return Ok(None);
        }
        self.timelines = self.plan.timelines;
        self.transients.cross(&self.plan.crossings);
        self.buffers_written = false;
        self.recording = true;
        self.slots[slot].reads = (self.submitted + 1, 0);
        self.slots[slot].buffer_reads = BufferReads::default();
        self.slots[slot].compaction_tags.clear();
        self.slots[slot].compaction_used = 0;
        self.slots[slot].compaction_submitted = false;
        Ok(Some(Frame {
            frames: self,
            targets: list,
            graph,
            next: 0,
            slot,
            submitted: false,
            #[cfg(target_os = "macos")]
            intersection: None,
            transfers: None,
            commands: vk::CommandBuffer::null(),
            queue: Queue::Graphics,
            rendering: false,
            pass_begun: false,
            built: false,
            needs_query_barrier: false,
        }))
    }

    /// Waits until the next frame can begin without a wait: until the GPU has finished the frame
    /// that last used its resources, and the display has let go of an image of `swapchain`, which
    /// the swapchain keeps for it.
    ///
    /// Returns when the GPU finished that frame, if this waited for it.
    ///
    /// A swapchain that keeps no image leaves the wait, or its failure, to the frame.
    ///
    /// # Errors
    ///
    /// - The wait for the GPU fails, such as with `gpu.hang` past its deadline, or with the
    ///   device's loss.
    /// - The wait for the display passes its deadline, or loses the device.
    pub fn await_next(&mut self, swapchain: Option<&mut Swapchain>) -> Result<Option<Instant>> {
        let _zone = gg_core::zone!();
        let mut freed = None;
        if self.failed {
            return Ok(freed);
        }
        if let Some(previous) = self.submitted.checked_sub(FRAMES_IN_FLIGHT) {
            // SAFETY: the timeline semaphore is live.
            let finished =
                unsafe { self.device.raw().get_semaphore_counter_value(self.timeline) }.map_err(
                    vk_failed("vkGetSemaphoreCounterValue", "semaphore \"frame timeline\""),
                )?;
            if finished <= previous {
                self.wait(previous + 1)?;
                freed = Some(Instant::now());
            }
        }
        match swapchain.map_or(Ok(()), Swapchain::acquire_ahead) {
            Err(error) if matches!(failure(&error), Failure::Surface | Failure::Memory) => {
                gg_core::log_debug!(error);
                Ok(freed)
            }
            acquired => acquired.map(|()| freed),
        }
    }

    /// Leaves the frames as before a begin that recorded nothing: the last frame submitted is again
    /// the last begun, and what the begin let go of retires with it.
    ///
    /// With `settle`, for a begin that failed before it acquired anything, it also
    /// [settles](Frames::settle). So what the begin let go of is destroyed now, and a frame that
    /// didn't fit in memory leaves the next as much room as the frames before it had.
    fn unbegin(&mut self, settle: bool) -> Result<()> {
        self.device.frame_unbegun(self.submitted);
        if settle {
            let start = Instant::now();
            self.settle()?;
            self.waited += start.elapsed();
        }
        Ok(())
    }

    /// Waits for the GPU to finish the frames submitted, and destroys what they and the finished
    /// copies were the last to use.
    ///
    /// A frame skipped before it begins calls it, so what was let go of since the last frame is
    /// freed before the next tries again. Otherwise only the next [`Frames::begin`] frees it,
    /// and a run of skipped frames would hold all of it.
    ///
    /// # Errors
    ///
    /// - The wait fails, such as with `gpu.hang` past its deadline, or with the device's loss.
    pub fn settle(&mut self) -> Result<()> {
        if self.submitted > 0 {
            self.wait(self.submitted)?;
        }
        self.note_finished()
    }

    /// Notes how far the GPU has got through the frames and the copies, without waiting, and
    /// destroys what the finished ones were the last to use.
    fn note_finished(&mut self) -> Result<()> {
        // SAFETY: the timeline semaphore is live.
        let finished =
            unsafe { self.device.raw().get_semaphore_counter_value(self.timeline) }.map_err(
                vk_failed("vkGetSemaphoreCounterValue", "semaphore \"frame timeline\""),
            )?;
        self.finished = finished;
        self.device.frames_finished(finished);
        if self.transfer_timeline != vk::Semaphore::null() {
            // SAFETY: the timeline semaphore is live.
            let finished = unsafe {
                self.device
                    .raw()
                    .get_semaphore_counter_value(self.transfer_timeline)
            }
            .map_err(vk_failed(
                "vkGetSemaphoreCounterValue",
                "semaphore \"upload timeline\"",
            ))?;
            self.transfers_finished = finished;
            self.device.transfers_finished(finished);
        }
        Ok(())
    }

    /// Acquires `targets`' images into `images`, as [`Frames::begin`] says.
    ///
    /// If the first target has an image, readies the planned batches' commands and timestamps, and
    /// begins recording the commands. `images` stays empty if the first target has no image.
    fn start(&mut self, slot: usize, targets: &mut [Target<'_>]) -> Result<()> {
        for (i, target) in targets.iter_mut().enumerate() {
            let acquired = &mut self.slots[slot].acquired[i];
            let image = match target {
                // A lost swapchain is left out, like one without an image free, because it
                // presents nothing again.
                Target::Swapchain(swapchain)
                    if i > 0 && (swapchain.lost() || !swapchain.visible()) =>
                {
                    None
                }
                Target::Swapchain(swapchain) => {
                    // SAFETY: the semaphore is unsignaled with no wait pending. It's new, or the
                    // frame that last used this slot waited on it or left it unsignaled, and that
                    // frame has finished. A forgotten or failed frame could have left it
                    // signaled, but such a frame keeps frames from beginning.
                    let acquired = unsafe { swapchain.acquire(acquired, i == 0, &mut self.waited) };
                    skip_lost(acquired, i)?.map(|index| Tracked {
                        index,
                        layout: vk::ImageLayout::UNDEFINED,
                        hazard: swapchain.first_hazard(),
                    })
                }
                // A target starts from what earlier frames' last uses left, so its first use
                // waits for those uses alone, not for all work before it.
                Target::Image(image) => {
                    let (layout, hazard) = image.kept();
                    Some(Tracked {
                        index: 0,
                        layout,
                        hazard,
                    })
                }
                Target::Storage(image) => {
                    let (layout, hazard) = image.kept();
                    Some(Tracked {
                        index: 0,
                        layout,
                        hazard,
                    })
                }
                Target::Depth(image) => {
                    let (layout, hazard) = image.kept();
                    Some(Tracked {
                        index: 0,
                        layout,
                        hazard,
                    })
                }
            };
            if i == 0 && image.is_none() {
                return Ok(());
            }
            self.images.push(image);
        }
        let device = &self.device;
        let raw = device.raw();
        let Slot {
            pools,
            commands,
            compaction_pool,
            ..
        } = &mut self.slots[slot];
        let compaction_pool = *compaction_pool;
        for &pool in pools
            .iter()
            .filter(|&&pool| pool != vk::CommandPool::null())
        {
            // SAFETY: the GPU has finished the slot's previous frame, so nothing uses the pool's
            // commands.
            unsafe { raw.reset_command_pool(pool, vk::CommandPoolResetFlags::empty()) }.map_err(
                vk_failed("vkResetCommandPool", format_args!("frame {slot}'s pool")),
            )?;
        }
        if let Some(marks) = &mut self.marks {
            marks.begin_frame(slot, self.submitted + 1);
        }
        let mut passes = [0; 2];
        for &batch in &self.plan.of_pass {
            passes[self.plan.batches[batch].queue.index()] += 1;
        }
        let bindless = device.bindless();
        let mut taken = [0; 2];
        self.batch_commands.clear();
        for batch in &self.plan.batches {
            let queue = batch.queue.index();
            let (made, nth) = (&mut commands[queue], taken[queue]);
            taken[queue] += 1;
            if made.len() == nth {
                let name = ["graphics", "compute"][queue];
                let name = format!("frame {slot} {name} {nth}");
                made.push(allocate_commands(device, pools[queue], name)?);
            }
            let (batch_commands, ref name) = made[nth];
            // The graphics queue runs compute passes too.
            let bind_points: &[_] = match batch.queue {
                Queue::Graphics => &[
                    vk::PipelineBindPoint::GRAPHICS,
                    vk::PipelineBindPoint::COMPUTE,
                ],
                Queue::Compute => &[vk::PipelineBindPoint::COMPUTE],
            };
            // SAFETY: the command buffer's pool was just reset. The sets and layout live as long
            // as the device. The push constants are the layout's whole range, in every stage.
            unsafe {
                begin_commands(device, batch_commands, name)?;
                for &bind_point in bind_points {
                    raw.cmd_bind_descriptor_sets(
                        batch_commands,
                        bind_point,
                        bindless.pipeline_layout(),
                        0,
                        &[bindless.set(slot)],
                        &[],
                    );
                }
                // Every push constant is set to zeros before any pass. Without maintenance4, a
                // draw or dispatch whose shader uses one a pass didn't push is invalid
                // (VUID-vkCmdDraw-maintenance4-08602). With it, the shader reads what's undefined.
                // Every pipeline shares the layout, so what's pushed holds across the batch.
                raw.cmd_push_constants(
                    batch_commands,
                    bindless.pipeline_layout(),
                    vk::ShaderStageFlags::ALL,
                    0,
                    &[0; PUSH_CONSTANTS as usize],
                );
            }
            if nth == 0 {
                let timer = &mut self.timers[queue];
                timer.begin_frame(device, batch_commands, slot, passes[queue])?;
                if queue == Queue::Graphics.index() && compaction_pool != vk::QueryPool::null() {
                    // SAFETY: the commands are recording outside a pass, the GPU has finished the
                    // slot's previous frame, and the pool is live.
                    unsafe {
                        raw.cmd_reset_query_pool(
                            batch_commands,
                            compaction_pool,
                            0,
                            MAX_COMPACTION_QUERIES as u32,
                        );
                    }
                }
            }
            self.batch_commands.push(batch_commands);
        }
        Ok(())
    }

    /// Copies what slot `slot`'s last frame read back, once that frame has finished. The frame
    /// begun in the slot gives it.
    fn find_read(&mut self, slot: usize) -> Result<()> {
        let (frame, count) = self.slots[slot].reads;
        let buffers = self.slots[slot].buffer_reads;
        self.buffer_read.0 = frame;
        self.buffer_read.1 = buffers;
        let read = buffers.reads[..buffers.count].iter();
        for ((i, &(_, bytes)), out) in read.enumerate().zip(&mut self.buffer_read.2) {
            let reads = (self.buffer_reads.as_ref())
                .expect("a frame that read a buffer back made what it read into");
            reads.read_into(buffer_read_offset(slot, i), &mut out[..bytes])?;
        }
        self.read.frame = frame;
        self.read.count = count;
        if count == 0 {
            return Ok(());
        }
        let reads = (self.reads.as_ref()).expect("a frame that read IDs back made their buffer");
        let mut bytes = [0; MAX_READS * ID_BYTES];
        let bytes = &mut bytes[..count * ID_BYTES];
        reads.read_into(read_offset(slot, 0), bytes)?;
        let (words, _) = bytes.as_chunks::<4>();
        let (read, _) = words.as_chunks::<2>();
        for (value, &[low, high]) in self.read.values.iter_mut().zip(read) {
            *value = [u32::from_ne_bytes(low), u32::from_ne_bytes(high)];
        }
        Ok(())
    }

    /// Reads the compacted BLAS sizes slot `slot`'s last frame queried, once that frame has
    /// finished. The frame begun in the slot gives them through [`Frame::compacted_sizes`].
    fn find_compactions(&mut self, slot: usize) -> Result<()> {
        self.compaction_results.clear();
        let slot_state = &self.slots[slot];
        let count = slot_state.compaction_used as usize;
        let pool = slot_state.compaction_pool;
        if !slot_state.compaction_submitted || count == 0 || pool == vk::QueryPool::null() {
            return Ok(());
        }
        let mut sizes = [0u64; MAX_COMPACTION_QUERIES];
        // SAFETY: the pool is live, and its first `count` queries were reset and written by the
        // slot's last frame, which was submitted and has finished.
        let read = unsafe {
            self.device.raw().get_query_pool_results(
                pool,
                0,
                &mut sizes[..count],
                vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT,
            )
        };
        match read {
            Ok(()) => {
                for (&tag, &size) in
                    (slot_state.compaction_tags[..count].iter()).zip(&sizes[..count])
                {
                    self.compaction_results.push((tag, size));
                }
            }
            Err(vk::Result::NOT_READY) => {}
            Err(e) => {
                let subject = format_args!("frame {slot}'s compaction queries");
                return Err(vk_error("vkGetQueryPoolResults", subject, e));
            }
        }
        Ok(())
    }

    /// How long the last [`Frames::begin`] waited for the GPU to finish the frame that last used
    /// its resources, and for the display to let go of the first target's image.
    pub fn waited(&self) -> Duration {
        self.waited
    }

    /// The last frame number the GPU had finished as of the last [`Frames::begin`] or
    /// [`Frames::settle`], or 0 before any finishes.
    pub fn finished(&self) -> u64 {
        self.finished
    }

    /// The GPU time of the last frame whose timestamps came back.
    ///
    /// A frame's begin reads the timestamps of the frame two before it. The time runs to the
    /// frame's last pass's end, barrier and semaphore waits included. It runs from the frame's
    /// first pass's beginning, on either queue, or from the end of the frame timed before it if
    /// that's later. A compute-queue pass can begin beside the frame before's graphics passes, and
    /// that time is the frame before's. `None` before then, after a frame of no passes, and for a
    /// GPU whose graphics queue writes no timestamps.
    pub fn gpu_time(&self) -> Option<Duration> {
        self.gpu_time
    }

    /// Times each stage of the frames begun after ([`Graph::stage`]), if `on`.
    ///
    /// Each stage costs a timestamp. On KosmicKrisp it lets no pass after it run beside one before
    /// it, so the frames take a little longer. With gg-core's `tracy` feature, which times each
    /// pass, no stage is timed.
    pub fn time_stages(&mut self, on: bool) {
        for timer in &mut self.timers {
            timer.stages = on;
        }
    }

    /// The GPU time of each stage of the frame [`Frames::gpu_time`] gives, in the order they
    /// first ran, those only the compute queue ran last. On one queue they add up to about that
    /// time. On two they add up to more, because the queues run side by side.
    ///
    /// A stage lasts from its first pass's beginning to the next stage's on the same queue. One
    /// that ran more than once, or on both queues, has the sum. Empty unless the stages were timed
    /// ([`Frames::time_stages`]).
    pub fn stage_times(&self) -> &[(&'static str, Duration)] {
        &self.stage_times
    }

    /// Has the GPU mark each pass of the frames begun after as finished. The messages of a slow
    /// wait, a hang and a lost device then name the pass the GPU was in.
    ///
    /// # Errors
    ///
    /// - The marks' buffer can't be made, such as with `gpu.out_of_memory`.
    pub fn mark_passes(&mut self) -> Result<()> {
        if self.marks.is_none() {
            self.marks = Some(Marks::new(&self.device)?);
        }
        Ok(())
    }

    /// Takes [`Frames::gpu_time`] and [`Frames::stage_times`] from the timers, once they've read a
    /// frame's timestamps.
    fn time_finished(&mut self) {
        let period = f64::from(self.device.limits().timestamp_period);
        let time = |ticks: u64| Duration::from_nanos((ticks as f64 * period) as u64);
        self.stage_times.clear();
        for &(stage, ticks) in self.timers.iter().flat_map(Timer::staged) {
            match (self.stage_times.iter_mut()).find(|(name, _)| *name == stage) {
                Some((_, sum)) => *sum += time(ticks),
                None => self.stage_times.push((stage, time(ticks))),
            }
        }
        let spans = self.timers.iter().filter_map(Timer::span);
        let Some((first, last)) = spans.reduce(|(a, b), (c, d)| (a.min(c), b.max(d))) else {
            self.gpu_time = None;
            return;
        };
        // Spans come only from a queue with a mask, and both queues' masks are the bits both count.
        let mask = (self.timers.iter().find_map(Timer::mask)).expect("a timed queue's mask");
        let ticks = timer::frame_ticks(first, last, self.timed_end, mask);
        self.timed_end = Some(last & mask);
        self.gpu_time = Some(time(ticks));
    }

    /// The bytes of GPU memory the graphs' own images are in, as the last frame begun made or
    /// kept them. Images whose uses in a frame don't overlap share memory.
    pub fn transient_bytes(&self) -> u64 {
        self.transients.bytes()
    }

    /// Whether the last frame's graph left its HDR image named `name`, `size` pixels, for the next
    /// frame's graph to hold ([`Graph::held`]).
    ///
    /// It left none once another of its images used the same memory after, or if a frame has failed
    /// to begin since with a graph that didn't hold it.
    pub fn holds(&self, name: &str, size: [u32; 2]) -> bool {
        self.transients.holds(name, size)
    }

    /// How many frames have been submitted. Frames count from 1, so it's the number of the last.
    /// A [`Frames::begin`] that returns `None` begins no frame.
    pub fn submitted(&self) -> u64 {
        self.submitted
    }

    /// Has the next frame begun make room in its arena for `bytes` of uploads, before it acquires
    /// anything.
    ///
    /// So a frame whose uploads GPU memory has no room for fails as it begins, when it can still
    /// be dropped, rather than as it uploads. Uploads past `bytes` grow the arena as they come.
    /// Only the next [`Frames::begin`] takes it, whether or not that frame begins.
    pub fn reserve(&mut self, bytes: u64) {
        self.reserve_sized(bytes, bytes);
    }

    /// Has the next frame begun make room in its arena for `bytes` of uploads whose largest single
    /// upload is `largest` bytes, before it acquires anything.
    ///
    /// When `bytes` passes the device's buffer limit, knowing `largest` lets the arena size its
    /// trailing spare buffer to the worst-case packing remainder instead of a full limit-sized
    /// buffer. Passing `0` for `largest` falls back to the conservative bound of `bytes`. Only the
    /// next [`Frames::begin`] takes it, whether or not that frame begins.
    pub fn reserve_sized(&mut self, bytes: u64, largest: u64) {
        self.reserve = bytes;
        self.reserved_largest = largest;
    }

    /// Whether a frame failed in a way that keeps any frame from beginning again, as
    /// [`Frames::begin`] lists. Then the frames can only be dropped.
    pub fn failed(&self) -> bool {
        self.failed
    }

    /// What the frames' arenas hold, and the most a frame has taken of its own arena. See
    /// [`Arenas`].
    pub fn arenas(&self) -> Arenas {
        Arenas {
            held: self.arenas.iter().map(Arena::held).sum(),
            peak: self.arenas.iter().map(Arena::peak).max().unwrap_or(0),
        }
    }

    /// What the `frame`th frame read back of an offscreen image ([`Frame::read_image`]).
    ///
    /// This waits for the GPU to finish that frame. `None` if the frame read none, wasn't
    /// submitted, or a later frame (the one two after, say) has read into its slot's buffer.
    pub fn image_read(&self, frame: u64) -> Result<Option<ImageRead<'_>>> {
        let Some(slot) = frame.checked_sub(1) else {
            return Ok(None);
        };
        let reads = &self.image_reads[(slot % FRAMES_IN_FLIGHT) as usize];
        let read =
            (reads.buffer.as_ref()).filter(|_| reads.frame == frame && frame <= self.submitted);
        let Some(buffer) = read else {
            return Ok(None);
        };
        self.wait(frame)?;
        Ok(Some(ImageRead {
            size: reads.size,
            bytes: reads.bytes,
            buffer,
        }))
    }

    fn wait(&self, frame: u64) -> Result<()> {
        self.wait_by(Watch::WORK, frame)
    }

    /// Waits for the GPU to finish `frame` as `watch` says.
    fn wait_by(&self, watch: Watch<'_>, frame: u64) -> Result<()> {
        let progress = Marks::progress(self.marks.as_ref());
        wait_on(
            &self.device,
            watch,
            self.timeline,
            "frame timeline",
            frame,
            progress,
        )
    }

    /// [`Frames::settle`], warning after each `slice` and never failing for its length, for tests
    /// of slow frames.
    pub(crate) fn settle_by(&mut self, slice: Duration) -> Result<()> {
        self.wait_by(Watch::new(slice, None), self.submitted)?;
        self.note_finished()
    }
}

/// What a frame takes of acquiring the image of its swapchain target `target`: the image or none.
///
/// For a target after the first, a failure other than the device's loss is logged and gives none.
/// The other targets' images, acquired already, are then presented, and the frame goes on without
/// the window. The window's swapchain tries again at the next acquire or is lost for good, as
/// [`Failure`] says. Any other failure fails the frame. The first target's failure fails it before
/// it has acquired anything.
fn skip_lost(acquired: Result<Option<u32>>, target: usize) -> Result<Option<u32>> {
    match acquired {
        Err(error) if target > 0 && failure(&error) != Failure::Device => {
            gg_core::log_warn!(
                error,
                target,
                "{error:#}; the frame goes on without the swapchain"
            );
            Ok(None)
        }
        acquired => acquired,
    }
}

/// Waits until `timeline`, the semaphore named `name`, reaches `value`. Its messages end with
/// `progress`.
///
/// Past the deadline it fails with `gpu.hang`, as [`Device::wait`] says.
fn wait_on(
    device: &Device,
    watch: Watch<'_>,
    timeline: vk::Semaphore,
    name: &str,
    value: u64,
    progress: impl fmt::Display,
) -> Result<()> {
    let _zone = gg_core::zone!("wait for the GPU");
    let subject = format_args!("semaphore {name:?} reaching {value}{progress}");
    device.wait_semaphores_by(watch, &[timeline], &[value], subject)
}

/// Where the `read`th ID that slot `slot`'s frame reads back goes in `Frames::reads`.
fn read_offset(slot: usize, read: usize) -> u64 {
    ((slot * MAX_READS + read) * ID_BYTES) as u64
}

/// Where the `read`th buffer that slot `slot`'s frame reads back goes in `Frames::buffer_reads`.
fn buffer_read_offset(slot: usize, read: usize) -> u64 {
    (slot * MAX_BUFFER_READS + read) as u64 * MAX_BUFFER_READ
}

/// How many bytes one texel of an uncompressed, single-plane `format` takes.
///
/// # Panics
///
/// If `format` is compressed, multi-planar, packed across texels, or unknown.
fn texel_bytes(format: vk::Format) -> u64 {
    match format {
        vk::Format::R8_UNORM
        | vk::Format::R8_SNORM
        | vk::Format::R8_USCALED
        | vk::Format::R8_SSCALED
        | vk::Format::R8_UINT
        | vk::Format::R8_SINT
        | vk::Format::R8_SRGB => 1,
        vk::Format::R8G8_UNORM
        | vk::Format::R8G8_SNORM
        | vk::Format::R8G8_USCALED
        | vk::Format::R8G8_SSCALED
        | vk::Format::R8G8_UINT
        | vk::Format::R8G8_SINT
        | vk::Format::R8G8_SRGB
        | vk::Format::R16_UNORM
        | vk::Format::R16_SNORM
        | vk::Format::R16_USCALED
        | vk::Format::R16_SSCALED
        | vk::Format::R16_UINT
        | vk::Format::R16_SINT
        | vk::Format::R16_SFLOAT
        | vk::Format::D16_UNORM
        | vk::Format::R4G4B4A4_UNORM_PACK16
        | vk::Format::B4G4R4A4_UNORM_PACK16
        | vk::Format::R5G6B5_UNORM_PACK16
        | vk::Format::B5G6R5_UNORM_PACK16
        | vk::Format::R5G5B5A1_UNORM_PACK16
        | vk::Format::B5G5R5A1_UNORM_PACK16
        | vk::Format::A1R5G5B5_UNORM_PACK16 => 2,
        vk::Format::R8G8B8_UNORM
        | vk::Format::R8G8B8_SNORM
        | vk::Format::R8G8B8_USCALED
        | vk::Format::R8G8B8_SSCALED
        | vk::Format::R8G8B8_UINT
        | vk::Format::R8G8B8_SINT
        | vk::Format::R8G8B8_SRGB
        | vk::Format::B8G8R8_UNORM
        | vk::Format::B8G8R8_SNORM
        | vk::Format::B8G8R8_USCALED
        | vk::Format::B8G8R8_SSCALED
        | vk::Format::B8G8R8_UINT
        | vk::Format::B8G8R8_SINT
        | vk::Format::B8G8R8_SRGB => 3,
        vk::Format::R8G8B8A8_UNORM
        | vk::Format::R8G8B8A8_SNORM
        | vk::Format::R8G8B8A8_USCALED
        | vk::Format::R8G8B8A8_SSCALED
        | vk::Format::R8G8B8A8_UINT
        | vk::Format::R8G8B8A8_SINT
        | vk::Format::R8G8B8A8_SRGB
        | vk::Format::B8G8R8A8_UNORM
        | vk::Format::B8G8R8A8_SNORM
        | vk::Format::B8G8R8A8_USCALED
        | vk::Format::B8G8R8A8_SSCALED
        | vk::Format::B8G8R8A8_UINT
        | vk::Format::B8G8R8A8_SINT
        | vk::Format::B8G8R8A8_SRGB
        | vk::Format::A8B8G8R8_UNORM_PACK32
        | vk::Format::A8B8G8R8_SNORM_PACK32
        | vk::Format::A8B8G8R8_USCALED_PACK32
        | vk::Format::A8B8G8R8_SSCALED_PACK32
        | vk::Format::A8B8G8R8_UINT_PACK32
        | vk::Format::A8B8G8R8_SINT_PACK32
        | vk::Format::A8B8G8R8_SRGB_PACK32
        | vk::Format::A2R10G10B10_UNORM_PACK32
        | vk::Format::A2R10G10B10_SNORM_PACK32
        | vk::Format::A2R10G10B10_USCALED_PACK32
        | vk::Format::A2R10G10B10_SSCALED_PACK32
        | vk::Format::A2R10G10B10_UINT_PACK32
        | vk::Format::A2R10G10B10_SINT_PACK32
        | vk::Format::A2B10G10R10_UNORM_PACK32
        | vk::Format::A2B10G10R10_SNORM_PACK32
        | vk::Format::A2B10G10R10_USCALED_PACK32
        | vk::Format::A2B10G10R10_SSCALED_PACK32
        | vk::Format::A2B10G10R10_UINT_PACK32
        | vk::Format::A2B10G10R10_SINT_PACK32
        | vk::Format::R16G16_UNORM
        | vk::Format::R16G16_SNORM
        | vk::Format::R16G16_USCALED
        | vk::Format::R16G16_SSCALED
        | vk::Format::R16G16_UINT
        | vk::Format::R16G16_SINT
        | vk::Format::R16G16_SFLOAT
        | vk::Format::R32_UINT
        | vk::Format::R32_SINT
        | vk::Format::R32_SFLOAT
        | vk::Format::B10G11R11_UFLOAT_PACK32
        | vk::Format::E5B9G9R9_UFLOAT_PACK32
        | vk::Format::D32_SFLOAT => 4,
        vk::Format::R16G16B16_UNORM
        | vk::Format::R16G16B16_SNORM
        | vk::Format::R16G16B16_USCALED
        | vk::Format::R16G16B16_SSCALED
        | vk::Format::R16G16B16_UINT
        | vk::Format::R16G16B16_SINT
        | vk::Format::R16G16B16_SFLOAT => 6,
        vk::Format::R16G16B16A16_UNORM
        | vk::Format::R16G16B16A16_SNORM
        | vk::Format::R16G16B16A16_USCALED
        | vk::Format::R16G16B16A16_SSCALED
        | vk::Format::R16G16B16A16_UINT
        | vk::Format::R16G16B16A16_SINT
        | vk::Format::R16G16B16A16_SFLOAT
        | vk::Format::R32G32_UINT
        | vk::Format::R32G32_SINT
        | vk::Format::R32G32_SFLOAT
        | vk::Format::R64_UINT
        | vk::Format::R64_SINT
        | vk::Format::R64_SFLOAT => 8,
        vk::Format::R32G32B32_UINT | vk::Format::R32G32B32_SINT | vk::Format::R32G32B32_SFLOAT => {
            12
        }
        vk::Format::R32G32B32A32_UINT
        | vk::Format::R32G32B32A32_SINT
        | vk::Format::R32G32B32A32_SFLOAT
        | vk::Format::R64G64_UINT
        | vk::Format::R64G64_SINT
        | vk::Format::R64G64_SFLOAT => 16,
        _ => panic!("image read-back doesn't support format {format:?}"),
    }
}

/// Checks how `graph` uses its targets.
///
/// - It uses only targets of `targets`.
/// - It uses swapchains' images only to draw into.
/// - It uses storage images only to write and sample.
/// - It writes only storage images.
/// - It uses depth images only as depth, to sample and to copy depth into and from.
/// - It uses only depth images as depth or to copy depth into.
/// - It copies depth only from depth images and from its own images of depth.
///
/// # Panics
///
/// If a check fails.
fn check_targets(graph: &Graph, targets: &[Target<'_>]) {
    for (i, &decl) in graph.images.iter().enumerate() {
        let ImageDecl::Target(target) = decl else {
            continue;
        };
        let Some(found) = targets.get(target) else {
            panic!(
                "the graph uses target {target}, but the frame has {} targets",
                targets.len()
            );
        };
        let (what, fits): (_, fn(&Use) -> bool) = match found {
            Target::Swapchain(_) => ("a swapchain's, which passes only draw into", |use_| {
                matches!(use_, Use::Color(_))
            }),
            Target::Storage(_) => (
                "a storage image, which passes only write and sample",
                |use_| {
                    matches!(
                        use_,
                        Use::Storage { .. } | Use::Sampled | Use::ComputeSampled
                    )
                },
            ),
            Target::Image(_) => (
                "an offscreen image of colors, which no pass writes as storage, uses as depth, or \
                 copies depth into or from",
                |use_| {
                    !matches!(
                        use_,
                        Use::Storage { .. } | Use::Depth { .. } | Use::CopyDestination
                    )
                },
            ),
            Target::Depth(_) => (
                "a depth image, which passes only use as depth, sample, and copy depth into and \
                 from",
                |use_| {
                    matches!(
                        use_,
                        Use::Depth { .. }
                            | Use::Sampled
                            | Use::ComputeSampled
                            | Use::CopyDestination
                    )
                },
            ),
        };
        let image = ImageId(i as u32);
        // A copy of depth copies from a depth image, and nothing else does.
        let fits = |pass: &graph::PassDecl, use_: Use| match (use_, pass.kind) {
            (Use::CopySource, PassKind::CopyDepth) => matches!(found, Target::Depth(_)),
            _ => fits(&use_),
        };
        let misused = graph.passes.iter().find_map(|pass| {
            let uses = graph.uses[pass.uses.clone()].iter();
            let mut uses = uses.filter(|&&(used, use_)| used == image && !fits(pass, use_));
            uses.next().map(|&(_, use_)| use_)
        });
        if let Some(use_) = misused {
            panic!("target {target} is {what}, but one uses it as {use_:?}");
        }
    }
}

fn target_parts(target: &Target<'_>, index: u32) -> (vk::Image, vk::ImageView, vk::Extent2D) {
    match target {
        Target::Swapchain(swapchain) => swapchain.image(index),
        Target::Image(image) => image.parts(),
        Target::Storage(image) => image.parts(),
        Target::Depth(image) => image.parts(),
    }
}

/// What a target's barriers cover: the whole of its image, every level and layer.
fn target_range(target: &Target<'_>) -> vk::ImageSubresourceRange {
    match target {
        Target::Swapchain(_) | Target::Image(_) => COLOR_RANGE,
        Target::Storage(image) => image.range(),
        Target::Depth(_) => DEPTH_RANGE,
    }
}

/// Records a lagging swapchain's blit of `stretch`, with linear filtering, and the barriers before
/// it.
///
/// - The stand-in becomes the blit's source after the frame's uses of it, which its layout and
///   hazard in `stand_in` say. Its pixels are kept.
/// - The swapchain's image becomes the destination after what `image` says came before.
///
/// Both are left as the blit leaves them.
///
/// # Safety
///
/// `commands` must be recording outside a pass, and both images must live until they finish.
unsafe fn record_stretch(
    device: &Device,
    commands: vk::CommandBuffer,
    barriers: &mut Vec<vk::ImageMemoryBarrier2<'static>>,
    stretch: &Stretch,
    stand_in: (&mut vk::ImageLayout, &mut Hazard),
    image: (&mut vk::ImageLayout, &mut Hazard),
) {
    let source = Access {
        stages: vk::PipelineStageFlags2::BLIT,
        reads: vk::AccessFlags2::TRANSFER_READ,
        writes: vk::AccessFlags2::NONE,
        layout: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
        discards: false,
    };
    let destination = Access {
        stages: vk::PipelineStageFlags2::BLIT,
        reads: vk::AccessFlags2::NONE,
        writes: vk::AccessFlags2::TRANSFER_WRITE,
        layout: vk::ImageLayout::TRANSFER_DST_OPTIMAL,
        discards: true,
    };
    barriers.clear();
    let (layout, hazard) = stand_in;
    let to_source = hazard.follow(layout, source);
    barriers.extend(to_source.map(|barrier| barrier.on(stretch.stand_in, COLOR_RANGE)));
    let (layout, hazard) = image;
    let to_destination = hazard.follow(layout, destination);
    barriers.extend(to_destination.map(|barrier| barrier.on(stretch.image, COLOR_RANGE)));
    let corner = |size: vk::Extent2D| vk::Offset3D {
        x: size.width as i32,
        y: size.height as i32,
        z: 1,
    };
    let layers = vk::ImageSubresourceLayers {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        mip_level: 0,
        base_array_layer: 0,
        layer_count: 1,
    };
    let region = vk::ImageBlit {
        src_subresource: layers,
        src_offsets: [vk::Offset3D::default(), corner(stretch.drawn)],
        dst_subresource: layers,
        dst_offsets: [vk::Offset3D::default(), corner(stretch.size)],
    };
    let raw = device.raw();
    // SAFETY: the caller guarantees the commands and the images. The barriers put the images in
    // the layouts the blit names, and the swapchain checked that its format blits with a linear
    // filter. The label closes after the blit.
    unsafe {
        device.begin_label(commands, c"swapchain stretch");
        raw.cmd_pipeline_barrier2(
            commands,
            &vk::DependencyInfo::default().image_memory_barriers(barriers),
        );
        raw.cmd_blit_image(
            commands,
            stretch.stand_in,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            stretch.image,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &[region],
            vk::Filter::LINEAR,
        );
        device.end_label(commands);
    }
}

/// Empties `list` and keeps its memory, so frames don't allocate.
///
/// The next use borrows for another lifetime, like the next frame's targets do. `T` and `U` are
/// one type except for their lifetimes. This isn't done by collecting, because std doesn't promise
/// that collecting reuses the memory.
fn emptied<T, U>(mut list: Vec<T>) -> Vec<U> {
    const {
        assert!(size_of::<T>() == size_of::<U>() && align_of::<T>() == align_of::<U>());
    }
    list.clear();
    let mut list = ManuallyDrop::new(list);
    // SAFETY: the parts are what `from_raw_parts` requires. With capacity, the memory is the
    // global allocator's, made by a `Vec` for `capacity` values of a type as large and as aligned
    // as `U`. Without capacity, the pointer isn't null and is as aligned as `U`. The memory holds
    // no values. The old `Vec` is never dropped, so only the new one frees the memory.
    unsafe { Vec::from_raw_parts(list.as_mut_ptr().cast::<U>(), 0, list.capacity()) }
}

impl Drop for Frames {
    fn drop(&mut self) {
        if self.recording {
            error!(
                code = codes::GPU_FRAME_FORGOTTEN.as_str(),
                frame = self.submitted + 1,
                "A frame was forgotten rather than submitted or dropped, so its images were never presented"
            );
        }
        // The copies run apart from the frames, so both are waited for. A wait can fail. Frames
        // that submitted none may have failed to make their timeline.
        let frames_waited = if self.submitted > 0 {
            self.wait(self.submitted)
        } else {
            Ok(())
        };
        let waited = frames_waited.and_then(|()| {
            if self.transfers_submitted > 0 {
                wait_on(
                    &self.device,
                    Watch::WORK,
                    self.transfer_timeline,
                    "upload timeline",
                    self.transfers_submitted,
                    "",
                )
            } else {
                Ok(())
            }
        });
        // After a failed frame, the whole device is waited for too. A failed submit may follow
        // submits of the frame's other batches. Those batches run past the last frame submitted,
        // because the frame timeline's signal is in the frame's last batch.
        if self.failed || waited.is_err() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a hang is logged and marks the device hung, which is checked next"
            )]
            let _ = self.device.wait_idle();
        }
        // A hung GPU may still use what the frames made, so it's leaked. So are the resources
        // retired meanwhile, which the device keeps.
        if self.device.hung() {
            self.device.release_frames();
            return;
        }
        self.device.frames_finished(self.submitted);
        self.device.transfers_finished(self.transfers_submitted);
        let raw = self.device.raw();
        // SAFETY: the GPU has finished every frame, on every queue, and every copy, so nothing here
        // is in use. Null handles are allowed. A failed `new` leaves them, and so does a device
        // that doesn't upload through a transfer queue, has no compute queue, or recorded no
        // compaction queries. The command pools go before all query pools (compaction and timers'),
        // because a forgotten frame's command buffer, still recording, writes queries to them.
        // Vulkan allows either order. But KosmicKrisp, freeing such a buffer, ends its Metal
        // encoder. The encoder reads the query pool, and KosmicKrisp crashes if the pool is gone.
        unsafe {
            for slot in &self.slots {
                for &semaphore in &slot.acquired {
                    raw.destroy_semaphore(semaphore, None);
                }
                for &pool in &slot.pools {
                    raw.destroy_command_pool(pool, None);
                }
            }
            for slot in &self.slots {
                raw.destroy_query_pool(slot.compaction_pool, None);
            }
            for transfers in &self.transfers {
                raw.destroy_command_pool(transfers.pool, None);
            }
            for timer in &self.timers {
                timer.destroy(&self.device);
            }
            raw.destroy_semaphore(self.timeline, None);
            raw.destroy_semaphore(self.transfer_timeline, None);
            for &timeline in &self.queue_timelines {
                raw.destroy_semaphore(timeline, None);
            }
        }
        // This goes last. Another `Frames` may then claim the device's frames, if these began
        // none.
        self.device.release_frames();
    }
}

/// A frame being recorded. Submitting or dropping it sends its commands to the GPU and presents
/// its swapchains' images. Forgetting it is caught as the next frame begins.
#[must_use = "a frame's commands reach the GPU when it's submitted"]
pub struct Frame<'a> {
    frames: &'a mut Frames,
    targets: Vec<Target<'a>>,
    graph: &'a Graph,
    next: usize,
    slot: usize,
    submitted: bool,
    #[cfg(target_os = "macos")]
    intersection: Option<crate::metal::Job>,
    /// The command buffer the frame's transfer-queue copies record into, among
    /// `Frames::transfers`, once begun.
    transfers: Option<usize>,
    commands: vk::CommandBuffer,
    queue: Queue,
    /// Whether a pass is open. Only the pass's drop closes it. The frame records nothing of its
    /// own while a pass is open, so a forgotten pass is caught at the frame's next call.
    rendering: bool,
    /// Whether a pass has begun in the frame.
    ///
    /// What the frame records outside its passes, its writes and uploads, goes in its first batch.
    /// That batch runs before all the passes, so those commands are recorded before the passes. A
    /// texture that comes to show an image takes the image into its slot in the frame's bindless
    /// set at once. Every pass recorded before then would sample the image as the frame is
    /// submitted, before what makes the image ready.
    pass_begun: bool,
    /// Whether the frame has built acceleration structures that no barrier has yet made visible
    /// to ray queries. They're made visible together, before the first pass.
    built: bool,
    /// Whether acceleration structures written before passes need a barrier before a compaction
    /// query reads them.
    needs_query_barrier: bool,
}

impl<'a> Frame<'a> {
    /// The frame's number: frames count from 1, as [`Frames::submitted`] counts them.
    pub fn number(&self) -> u64 {
        self.frames.submitted + 1
    }

    /// The last frame number the GPU had finished when this frame began, or 0 before any finishes.
    pub fn finished(&self) -> u64 {
        self.frames.finished
    }

    /// The GPU time of the frame two before this one, as [`Frames::gpu_time`] says.
    pub fn gpu_time(&self) -> Option<Duration> {
        self.frames.gpu_time()
    }

    /// What the frame two before this one read back ([`Frame::read_ids`]).
    ///
    /// That frame has finished, and it last used this one's resources. Returns its number, and the
    /// IDs it read, in order. No IDs if it read none. The number is 0 for no frame, like before
    /// the first two. A frame that doesn't begin, like a minimized window's, leaves them for the
    /// next frame that does.
    pub fn ids_read(&self) -> (u64, &[[u32; 2]]) {
        let read = &self.frames.read;
        (read.frame, &read.values[..read.count])
    }

    /// What the frame two before this one read back of the buffer named `name`
    /// ([`Frame::read_back`]).
    ///
    /// That frame has finished, and it last used this one's resources. Returns its number, and the
    /// buffer's bytes as its last read of that name found them. No bytes if it read none of that
    /// name. The number is 0 for no frame, like [`Frame::ids_read`] gives.
    pub fn buffer_read(&self, name: &str) -> (u64, &[u8]) {
        let (frame, buffers, bytes) = &self.frames.buffer_read;
        let reads = buffers.reads[..buffers.count].iter().zip(bytes);
        let read = reads.rev().find(|((read, _), _)| *read == name);
        (
            *frame,
            read.map_or(&[][..], |((_, size), bytes)| &bytes[..*size]),
        )
    }

    /// The compacted BLAS sizes the frame two before this one queried
    /// ([`Frame::query_compacted_size`], [`Build::query_compacted_size`]).
    ///
    /// Each pair is `(tag, compacted_size)` in bytes, in the order queried. Empty before the first
    /// two frames, or if that frame queried none. A frame that doesn't begin leaves them for the
    /// next frame that does.
    pub fn compacted_sizes(&self) -> &[(u64, u64)] {
        &self.frames.compaction_results
    }

    /// Checks that no pass is open.
    ///
    /// # Panics
    ///
    /// If one is: a pass was forgotten rather than dropped, and its rendering never ended.
    fn outside_pass(&self) {
        assert!(
            !self.rendering,
            "a pass was forgotten rather than dropped, so its rendering never ended; the frame can \
             neither record outside it nor be submitted"
        );
    }

    /// Checks that `pass` is the graph's next pass to record and of `kind`, and counts it
    /// recorded.
    ///
    /// # Panics
    ///
    /// If a forgotten pass is still open, or `pass` isn't the next or of `kind`.
    fn take_pass(&mut self, pass: PassId, kind: PassKind) -> &'a graph::PassDecl {
        self.outside_pass();
        let graph = self.graph;
        let decl = (graph.passes.get(pass.0 as usize)).expect("a pass of the frame's graph");
        assert!(
            pass.0 as usize == self.next,
            "a frame records its graph's passes in the order they were added: pass {} next, not \
             pass {} ({:?})",
            self.next,
            pass.0,
            decl.label
        );
        assert_eq!(
            decl.kind, kind,
            "pass {:?} is recorded as what it was added as",
            decl.label
        );
        self.next += 1;
        self.finish_builds();
        self.pass_begun = true;
        let plan = &self.frames.plan;
        let batch = plan.of_pass[pass.0 as usize];
        (self.commands, self.queue) =
            (self.frames.batch_commands[batch], plan.batches[batch].queue);
        decl
    }

    /// The commands of the frame's first batch, the graphics queue's.
    ///
    /// What the frame records outside its passes goes in this batch, to run before all the passes.
    ///
    /// # Panics
    ///
    /// If a forgotten pass is still open, or a pass has begun in the frame. A frame's writes and
    /// uploads are recorded before its passes.
    fn before_passes(&self) -> vk::CommandBuffer {
        self.outside_pass();
        assert!(
            !self.pass_begun,
            "a frame records its writes and uploads before its passes, which they run before"
        );
        self.frames.batch_commands[0]
    }

    /// Starts `pass`: records its timestamp, its label, and the barriers its uses need.
    ///
    /// The barriers order the pass's uses after the uses before them, and put each image the pass
    /// uses in its layout.
    ///
    /// # Panics
    ///
    /// If the pass draws over, samples or copies from a target that no pass has drawn into or
    /// written since it was made, or since its swapchain's image was acquired.
    fn open_pass(&mut self, pass: PassId) {
        let graph = self.graph;
        let decl = &graph.passes[pass.0 as usize];
        // This check comes before anything is recorded, so a refusal records nothing. A storage
        // image's first write finds it undefined, as it says, and so does a depth image's first
        // copy.
        for &(image, use_) in graph.uses(pass) {
            if let ImageDecl::Target(target) = graph.images[image.0 as usize] {
                let tracked = self.frames.images[target]
                    .as_ref()
                    .expect("a pass that records has its targets' images");
                assert!(
                    use_.access().discards
                        || matches!(use_, Use::Storage { .. } | Use::CopyDestination)
                        || tracked.layout != vk::ImageLayout::UNDEFINED,
                    "pass {:?} uses target {target} as {use_:?}, but no pass has drawn into it \
                     or written it since it was made, or since its swapchain's image was acquired",
                    decl.label
                );
            }
        }
        let commands = self.commands();
        let device = &self.frames.device;
        let timer = &mut self.frames.timers[self.queue.index()];
        let draws = matches!(decl.kind, graph::PassKind::Render);
        let flushed = timer.begin(device, commands, self.slot, decl.label, decl.stage, draws);
        if let Some(marks) = &mut self.frames.marks {
            marks.begin(draws || flushed);
        }
        // SAFETY: the commands are recording outside a pass.
        unsafe { device.begin_label(commands, decl.label.name()) };
        for &(buffer, _) in graph.buffer_uses(pass) {
            if let Some(raw) = self.frames.transients.fill(buffer, self.queue) {
                // SAFETY: the commands are recording outside a pass. The buffer was made to be
                // filled, and it lives until the frame has finished.
                unsafe {
                    (self.frames.device.raw()).cmd_fill_buffer(commands, raw, 0, vk::WHOLE_SIZE, 0)
                };
            }
        }
        let mut barriers = std::mem::take(&mut self.frames.barriers);
        barriers.clear();
        for &(image, use_) in graph.uses(pass) {
            let access = use_.access();
            let (raw, range) = match graph.images[image.0 as usize] {
                ImageDecl::Target(target) => {
                    let tracked = self.frames.images[target]
                        .as_mut()
                        .expect("a pass that records has its targets' images");
                    if let Some(barrier) = tracked.hazard.follow(&mut tracked.layout, access) {
                        let found = &self.targets[target];
                        let (raw, ..) = target_parts(found, tracked.index);
                        barriers.push(barrier.on(raw, target_range(found)));
                    }
                    continue;
                }
                ImageDecl::Transient { kind, .. } => {
                    (self.frames.transients.image(image).raw, kind.range())
                }
            };
            if let Some(barrier) = self.frames.transients.follow(image, access) {
                barriers.push(barrier.on(raw, range));
            }
        }
        let mut buffer_barriers = std::mem::take(&mut self.frames.buffer_barriers);
        buffer_barriers.clear();
        let micromaps = self.frames.device.micromaps();
        for &(buffer, use_) in graph.buffer_uses(pass) {
            let transients = &mut self.frames.transients;
            if let Some(barrier) =
                transients.follow_buffer(buffer, self.queue, use_.access(micromaps))
            {
                buffer_barriers.push(
                    vk::BufferMemoryBarrier2::default()
                        .src_stage_mask(barrier.src_stages)
                        .src_access_mask(barrier.src_access)
                        .dst_stage_mask(barrier.dst_stages)
                        .dst_access_mask(barrier.dst_access)
                        .buffer(transients.buffer(buffer).raw())
                        .size(vk::WHOLE_SIZE),
                );
            }
        }
        if !barriers.is_empty() || !buffer_barriers.is_empty() {
            // SAFETY: the commands are recording outside a pass, and the images and buffers live
            // until the frame has finished.
            unsafe {
                self.frames.device.raw().cmd_pipeline_barrier2(
                    commands,
                    &vk::DependencyInfo::default()
                        .image_memory_barriers(&barriers)
                        .buffer_memory_barriers(&buffer_barriers),
                );
            }
        }
        self.frames.barriers = barriers;
        self.frames.buffer_barriers = buffer_barriers;
    }

    fn close_pass(&mut self) {
        let commands = self.commands();
        let device = &self.frames.device;
        // SAFETY: the commands are recording outside a pass, with the pass's label open.
        unsafe { device.end_label(commands) };
        let timer = &mut self.frames.timers[self.queue.index()];
        timer.end(device, commands, self.slot);
        if let Some(marks) = &mut self.frames.marks {
            let decl = &self.graph.passes[self.next - 1];
            marks.mark(device, commands, self.slot, decl.label, decl.kind);
        }
    }

    /// `image`'s image, view and size, for recording commands that use it. For a target, they're
    /// those of the image the frame acquired.
    ///
    /// # Panics
    ///
    /// If `image` is a swapchain's target that had no image ready.
    fn parts(&self, image: ImageId) -> (vk::Image, vk::ImageView, vk::Extent2D) {
        match self.graph.images[image.0 as usize] {
            ImageDecl::Target(target) => {
                let tracked = self.frames.images[target].expect("the target has an image");
                target_parts(&self.targets[target], tracked.index)
            }
            ImageDecl::Transient { size, .. } => {
                let made = self.frames.transients.image(image);
                let [width, height] = size;
                (made.raw, made.view, vk::Extent2D { width, height })
            }
        }
    }

    fn commands(&self) -> vk::CommandBuffer {
        self.commands
    }

    /// Sets the push constants, from offset 0, on the active pass's command buffer.
    ///
    /// # Panics
    ///
    /// - `bytes` is longer than 128 bytes or isn't a whole number of 4-byte words.
    pub(super) fn push_constants(&self, bytes: &[u8]) {
        assert!(
            bytes.len() <= PUSH_CONSTANTS as usize && bytes.len().is_multiple_of(4),
            "push constants are up to {PUSH_CONSTANTS} bytes, in 4-byte words; got {}",
            bytes.len()
        );
        let device = &self.frames.device;
        // SAFETY: the commands are recording, and the range lies within the layout's.
        unsafe {
            device.raw().cmd_push_constants(
                self.commands(),
                device.bindless().pipeline_layout(),
                vk::ShaderStageFlags::ALL,
                0,
                bytes,
            );
        }
    }

    /// The format of `image`, which the frame has.
    fn format_of(&self, image: ImageId) -> vk::Format {
        match self.graph.images[image.0 as usize] {
            ImageDecl::Target(target) => match &self.targets[target] {
                Target::Swapchain(swapchain) => swapchain.format().color,
                Target::Image(image) => image.format().color,
                Target::Storage(image) => image.format().vk(),
                Target::Depth(_) => ImageKind::Depth.format(),
            },
            ImageDecl::Transient { kind, .. } => kind.format(),
        }
    }

    fn sampled_index(&self, image: ImageId) -> u32 {
        match self.graph.images[image.0 as usize] {
            ImageDecl::Target(target) => match &self.targets[target] {
                Target::Image(image) => image.index(),
                Target::Storage(image) => image.index(),
                Target::Depth(image) => image.index(),
                Target::Swapchain(_) => unreachable!("only offscreen targets are sampled"),
            },
            ImageDecl::Transient { .. } => (self.frames.transients.image(image).index)
                .expect("only kinds that shaders sample are sampled"),
        }
    }

    /// Records `pass`, which must be the graph's next pass to record and must read an image back.
    ///
    /// It reads the image as the passes before left it. [`Frames::image_read`] gives the image
    /// once the frame has finished. The slot's first read makes the buffer it reads into, and so
    /// does a read of a larger image than before. The read fails if the buffer can't be made.
    ///
    /// # Panics
    ///
    /// - A forgotten pass is still open.
    /// - `pass` isn't the graph's next, or doesn't read an image back.
    /// - It reads back a target no pass has drawn into since it was made.
    pub fn read_image(&mut self, pass: PassId) -> Result<()> {
        self.read_image_at(pass, None)
    }

    /// Like [`Self::read_image`], copying only the pixel at a column and row from the top left.
    ///
    /// # Panics
    ///
    /// - As [`Self::read_image`] does.
    /// - The pixel lies outside the image.
    pub fn read_pixel(&mut self, pass: PassId, at: [u32; 2]) -> Result<()> {
        self.read_image_at(pass, Some(at))
    }

    fn read_image_at(&mut self, pass: PassId, at: Option<[u32; 2]>) -> Result<()> {
        self.take_pass(pass, PassKind::ReadImage);
        let [(image, _)] = *self.graph.uses(pass) else {
            unreachable!("a read uses its image alone");
        };
        let number = self.number();
        let (raw_image, _, extent) = self.parts(image);
        let pixel = texel_bytes(self.format_of(image));
        let (origin, size) = match at {
            Some([x, y]) => {
                assert!(
                    x < extent.width && y < extent.height,
                    "pixel outside the image"
                );
                ([x, y], [1, 1])
            }
            None => ([0, 0], [extent.width, extent.height]),
        };
        let bytes = u64::from(size[0]) * u64::from(size[1]) * pixel;
        let reads = &mut self.frames.image_reads[self.slot];
        if reads
            .buffer
            .as_ref()
            .is_none_or(|buffer| buffer.size() < bytes)
        {
            // The slot's last frame has finished, and so has its read.
            let name = format!("frame {} image read", self.slot);
            let usage = vk::BufferUsageFlags::TRANSFER_DST;
            let device = &self.frames.device;
            reads.buffer = Some(Buffer::new(device, bytes, usage, Memory::Readback, name)?);
        }
        self.open_pass(pass);
        let reads = &mut self.frames.image_reads[self.slot];
        let buffer = (reads.buffer.as_ref())
            .map(Buffer::raw)
            .expect("the buffer was just made");
        let to_host = vk::BufferMemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::COPY)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)
            .buffer(buffer)
            .size(bytes);
        let region = copy_region(0, origin, size, 0);
        let commands = self.commands;
        let raw = self.frames.device.raw();
        // SAFETY: the commands are recording outside a pass, with the image in the layout copies
        // read it in. The region is the whole image or one pixel checked against its extent.
        // The buffer holds at least that region. Both live until the frame has finished.
        // The image retires until then.
        // The buffer is replaced only once the slot's next frame begins, and that frame waits for
        // this one.
        unsafe {
            raw.cmd_copy_image_to_buffer(
                commands,
                raw_image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                buffer,
                &[region],
            );
            raw.cmd_pipeline_barrier2(
                commands,
                &vk::DependencyInfo::default().buffer_memory_barriers(slice::from_ref(&to_host)),
            );
        }
        reads.frame = number;
        reads.size = size;
        reads.bytes = bytes;
        self.close_pass();
        Ok(())
    }

    /// Records `pass`, which must be the graph's next pass to record and must read IDs back.
    ///
    /// It reads the IDs at `pixels` as the passes before left them. Each pixel is a column and row
    /// from the top left. It reads the first pixels in order, up to [`MAX_READS`] a frame less
    /// those this frame has read already, and returns how many it read.
    ///
    /// The IDs are read once the frame has finished. The frame that next uses its resources, two
    /// later, waits for that as it begins, and [`Frame::ids_read`] gives the IDs there. The first
    /// read makes the buffer the frames read into, of a kibibyte. The read fails if that buffer
    /// can't be made.
    ///
    /// # Panics
    ///
    /// - A forgotten pass is still open.
    /// - `pass` isn't the graph's next, or doesn't read IDs back.
    /// - A pixel is outside the IDs.
    pub fn read_ids(&mut self, pass: PassId, pixels: &[[u32; 2]]) -> Result<usize> {
        let [(ids, _)] = *self.graph.uses(pass) else {
            panic!("pass {} reads IDs back from an image alone", pass.0);
        };
        // This check comes before the pass is taken, so a refusal records nothing.
        if let ImageDecl::Transient { size, .. } = self.graph.images[ids.0 as usize] {
            let [width, height] = size;
            if let Some(pixel) = pixels.iter().find(|&&[x, y]| x >= width || y >= height) {
                panic!("pixel {pixel:?} is outside the {width}x{height} IDs read");
            }
        }
        self.take_pass(pass, PassKind::ReadIds);
        let (image, _, _) = self.parts(ids);
        let read = self.frames.slots[self.slot].reads.1;
        let count = pixels.len().min(MAX_READS - read);
        if count > 0 && self.frames.reads.is_none() {
            let (device, memory) = (&self.frames.device, Memory::Readback);
            let size = read_offset(FRAMES_IN_FLIGHT as usize, 0);
            let usage = vk::BufferUsageFlags::TRANSFER_DST;
            let reads = Buffer::new(device, size, usage, memory, "ids read")?;
            self.frames.reads = Some(reads);
        }
        // The pass opens whether it reads any IDs or not, so the passes after find the IDs where
        // it leaves them.
        self.open_pass(pass);
        if count > 0 {
            let buffer = (self.frames.reads.as_ref())
                .map(Buffer::raw)
                .expect("the buffer was just made");
            let mut regions = [vk::BufferImageCopy::default(); MAX_READS];
            for (i, (region, &[x, y])) in regions.iter_mut().zip(&pixels[..count]).enumerate() {
                *region = copy_region(read_offset(self.slot, read + i), [x, y], [1, 1], 0);
            }
            let to_host = vk::BufferMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COPY)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                .dst_access_mask(vk::AccessFlags2::HOST_READ)
                .buffer(buffer)
                .offset(read_offset(self.slot, read))
                .size((count * ID_BYTES) as u64);
            let commands = self.commands();
            let raw = self.frames.device.raw();
            // SAFETY: the commands are recording outside a pass, with the IDs in the layout copies
            // read them in. The regions lie within the image and the slot's part of the buffer,
            // past what the frame read before. Both live until the frame has finished. The image
            // retires until then. The buffer lives as long as the frames, and the frames wait for
            // theirs before they go.
            unsafe {
                raw.cmd_copy_image_to_buffer(
                    commands,
                    image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    buffer,
                    &regions[..count],
                );
                raw.cmd_pipeline_barrier2(
                    commands,
                    &vk::DependencyInfo::default()
                        .buffer_memory_barriers(slice::from_ref(&to_host)),
                );
            }
            self.frames.slots[self.slot].reads.1 += count;
        }
        self.close_pass();
        Ok(count)
    }

    /// Records `pass`, which must be the graph's next pass to record and must read a buffer back.
    ///
    /// It reads the buffer as the passes before left it, once the frame has finished. The frame
    /// that next uses its resources, two later, waits for that as it begins.
    /// [`Frame::buffer_read`] gives the buffer there, by its name. A frame reads up to
    /// [`MAX_BUFFER_READS`] buffers back, each into its own part. The first read makes the buffer
    /// the frames read into. The read fails if that buffer can't be made.
    ///
    /// # Panics
    ///
    /// If a forgotten pass is still open, or `pass` isn't the graph's next or doesn't read a
    /// buffer back.
    pub fn read_back(&mut self, pass: PassId) -> Result<()> {
        self.take_pass(pass, PassKind::ReadBack);
        let [(buffer, _)] = *self.graph.buffer_uses(pass) else {
            unreachable!("a read back uses its buffer alone");
        };
        if self.frames.buffer_reads.is_none() {
            let (device, memory) = (&self.frames.device, Memory::Readback);
            let size = MAX_BUFFER_READ * MAX_BUFFER_READS as u64 * FRAMES_IN_FLIGHT;
            let usage = vk::BufferUsageFlags::TRANSFER_DST;
            let reads = Buffer::new(device, size, usage, memory, "buffers read")?;
            self.frames.buffer_reads = Some(reads);
        }
        self.open_pass(pass);
        let BufferDecl { name, size } = self.graph.buffers[buffer.0 as usize];
        // The graph checked that it reads back no more buffers than that.
        let read = &mut self.frames.slots[self.slot].buffer_reads;
        let offset = buffer_read_offset(self.slot, read.count);
        read.reads[read.count] = (name, size as usize);
        read.count += 1;
        let source = self.frames.transients.buffer(buffer).raw();
        let read = (self.frames.buffer_reads.as_ref())
            .map(Buffer::raw)
            .expect("the buffer was just made");
        let region = vk::BufferCopy {
            src_offset: 0,
            dst_offset: offset,
            size,
        };
        let to_host = vk::BufferMemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::COPY)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)
            .buffer(read)
            .offset(offset)
            .size(size);
        let commands = self.commands();
        let raw = self.frames.device.raw();
        // SAFETY: the commands are recording outside a pass, after the barrier that lets the copy
        // read the buffer. The region lies within the graph's buffer, which the graph checked
        // holds at most `MAX_BUFFER_READ` bytes. The region also lies within the read's part of
        // the slot's part of what it reads into. Both live until the frame has finished. The
        // graph's buffer retires until then. What it reads into lives as long as the frames, and
        // the frames wait for theirs before they go.
        unsafe {
            raw.cmd_copy_buffer(commands, source, read, slice::from_ref(&region));
            raw.cmd_pipeline_barrier2(
                commands,
                &vk::DependencyInfo::default().buffer_memory_barriers(slice::from_ref(&to_host)),
            );
        }
        self.close_pass();
        Ok(())
    }

    /// Records pass `pass`'s copies of depth. Texels of its target outside every region keep what
    /// they held.
    ///
    /// `pass` must be the graph's next pass to record, and a copy of depth
    /// ([`Graph::copy_depth`]). Each region copies texels from the image it copies from, as the
    /// passes before left it, into the depth target. Regions whose destinations overlap are the
    /// caller's to avoid: what such texels hold is undefined. Texels of a target that neither a
    /// copy nor a pass has written since it was made are undefined too. With no regions, the pass
    /// copies nothing, but leaves both images as later passes expect.
    ///
    /// # Panics
    ///
    /// - A forgotten pass is still open.
    /// - `pass` isn't the graph's next, or doesn't copy depth.
    /// - A region has a side of 0, or reaches past either image.
    pub fn copy_depth(&mut self, pass: PassId, regions: &[CopyRegion]) {
        let graph = self.graph;
        let decl = (graph.passes.get(pass.0 as usize)).expect("a pass of the frame's graph");
        let [(from, Use::CopySource), (to, Use::CopyDestination)] = *graph.uses(pass) else {
            panic!("pass {:?} doesn't copy depth", decl.label);
        };
        // These checks come before the pass is taken, so a refusal records nothing.
        let (_, _, from_extent) = self.parts(from);
        let (_, _, to_extent) = self.parts(to);
        let within = |corner: [u32; 2], size: [u32; 2], extent: vk::Extent2D| {
            u64::from(corner[0]) + u64::from(size[0]) <= u64::from(extent.width)
                && u64::from(corner[1]) + u64::from(size[1]) <= u64::from(extent.height)
        };
        for region in regions {
            let CopyRegion {
                from: at,
                to: into,
                size,
            } = *region;
            assert!(
                size[0] > 0
                    && size[1] > 0
                    && within(at, size, from_extent)
                    && within(into, size, to_extent),
                "pass {:?} copies {region:?}, but a region has an area and lies within the \
                 {}x{} image copied from and the {}x{} image copied into",
                decl.label,
                from_extent.width,
                from_extent.height,
                to_extent.width,
                to_extent.height
            );
        }
        self.take_pass(pass, PassKind::CopyDepth);
        let (source, _, _) = self.parts(from);
        let (destination, _, _) = self.parts(to);
        self.open_pass(pass);
        let commands = self.commands();
        let raw = self.frames.device.raw();
        let layers = vk::ImageSubresourceLayers {
            aspect_mask: vk::ImageAspectFlags::DEPTH,
            mip_level: 0,
            base_array_layer: 0,
            layer_count: 1,
        };
        let offset = |[x, y]: [u32; 2]| vk::Offset3D {
            x: x as i32,
            y: y as i32,
            z: 0,
        };
        for chunk in regions.chunks(COPIES) {
            let mut copies = [vk::ImageCopy::default(); COPIES];
            for (copy, region) in copies.iter_mut().zip(chunk) {
                *copy = vk::ImageCopy {
                    src_subresource: layers,
                    src_offset: offset(region.from),
                    dst_subresource: layers,
                    dst_offset: offset(region.to),
                    extent: vk::Extent3D {
                        width: region.size[0],
                        height: region.size[1],
                        depth: 1,
                    },
                };
            }
            // SAFETY: the commands are recording outside a pass, with the source in the layout
            // copies read it in and the destination in the one they write it in. Both are depth
            // images of one format, and the regions lie within them, as checked above. Both live
            // until the frame has finished: a graph image and a target retire until then.
            unsafe {
                raw.cmd_copy_image(
                    commands,
                    source,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    destination,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &copies[..chunk.len()],
                );
            }
        }
        self.close_pass();
    }

    /// The address shaders reach `buffer`, one of the graph's own, through during the frame.
    ///
    /// It's for data written before the passes that points into the buffer, such as a table of what
    /// rays hit. Elsewhere, take the address from the pass, by [`Pass::address`] or
    /// [`Compute::address`]: those check that it declared the buffer. This can't, and validation
    /// doesn't see what shaders reach by address.
    ///
    /// # Panics
    ///
    /// If `buffer` isn't the graph's.
    pub fn address(&self, buffer: BufferId) -> u64 {
        self.buffer_parts(buffer).0
    }

    /// Reserves a shared dispatch header and two float4s per ray for Metal.
    ///
    /// # Panics
    ///
    /// - Called inside a pass or outside the planned ray generation batch.
    #[cfg(target_os = "macos")]
    pub fn metal_rays(&mut self, count: u64) -> Option<u64> {
        self.outside_pass();
        let after = self
            .graph
            .after_metal
            .expect("a planned Metal intersection");
        assert!(self.next > 0 && self.next < after && self.queue == Queue::Graphics);
        if !self.frames.device.metal_memory {
            return None;
        }
        let bytes = count.checked_mul(32)?.checked_add(16)?;
        let held = &mut self.frames.packets;
        if held.as_ref().is_none_or(|buffer| buffer.bytes < bytes) {
            match crate::metal::Packets::new(&self.frames.device, bytes) {
                Ok(buffer) => *held = Some(buffer),
                Err(error) => {
                    tracing::warn!(code = codes::GPU_METAL.as_str(), %error, bytes,
                        "Can't share rays with Metal, walking hierarchies");
                    return None;
                }
            }
        }
        // Finish reading the last frame's hits before overwriting them with new rays.
        let compute = vk::PipelineStageFlags2::COMPUTE_SHADER;
        let barriers = [vk::MemoryBarrier2::default()
            .src_stage_mask(compute)
            .dst_stage_mask(compute)];
        let info = vk::DependencyInfo::default().memory_barriers(&barriers);
        // SAFETY: generation follows the previous graphics pass, outside rendering.
        unsafe {
            self.frames
                .device
                .raw()
                .cmd_pipeline_barrier2(self.commands, &info)
        };
        held.as_ref().map(|buffer| buffer.address)
    }

    /// Hands generated rays to Metal between graphics batches. Each hit replaces its ray's origin.
    ///
    /// # Panics
    ///
    /// - Called outside the planned boundary, without rays or instances, or with another device.
    #[cfg(target_os = "macos")]
    pub fn intersect_metal(&mut self, metal: &crate::Metal) {
        self.outside_pass();
        assert_eq!(self.graph.after_metal, Some(self.next));
        assert!(self.next > 0 && self.intersection.is_none() && self.queue == Queue::Graphics);
        let packets = self.frames.packets.as_ref().expect("shared ray buffer");
        let before = self.frames.plan.of_pass[self.next - 1];
        let after = self.frames.plan.of_pass[self.next];
        self.intersection = Some(
            metal
                .job(&self.frames.device, before)
                .expect("built Metal instances"),
        );
        packets.transfer(self.commands, true);
        packets.transfer(self.frames.batch_commands[after], false);
    }

    /// Whether the frame's `buffer` holds zeros rather than what the last frame left.
    ///
    /// Ask before the first pass that uses it. Frames make a buffer anew as [`Graph::buffer`] says,
    /// so work that adds to what earlier frames left starts over when they do.
    pub fn is_new(&self, buffer: BufferId) -> bool {
        self.frames.transients.is_new(buffer)
    }

    fn buffer_parts(&self, buffer: BufferId) -> (u64, u64) {
        let address = self.frames.transients.buffer(buffer).address();
        (address, self.graph.buffers[buffer.0 as usize].size)
    }

    /// Sends the frame's commands to the GPU and presents its swapchains' images.
    ///
    /// # Panics
    ///
    /// If a forgotten pass is still open, or a pass of the frame's graph wasn't recorded.
    pub fn submit(mut self) -> Result<()> {
        self.outside_pass();
        assert!(
            self.next == self.graph.passes.len(),
            "a frame records every pass of its graph, but pass {} ({:?}) wasn't",
            self.next,
            self.graph.passes.get(self.next).map(|pass| pass.label)
        );
        self.finish()
    }

    /// Ends the frame: submits and presents it, unless a forgotten pass is still open.
    ///
    /// A forgotten pass's rendering never ended, so the frame's commands can't end either, and its
    /// images go unpresented. That's an error rather than a panic, because a drop may already be
    /// unwinding. After a failure to submit, or the device's loss, no frame begins again. A
    /// present that fails otherwise fails only its swapchain, as [`Frame::present`] says. That's
    /// because the submission waited on what the frame's acquires signaled.
    fn finish(&mut self) -> Result<()> {
        // Set first, so dropping the frame after a failure doesn't submit it again.
        self.submitted = true;
        self.frames.recording = false;
        if !self.rendering {
            self.finish_builds();
        }
        let sent = if self.rendering {
            Err(Error::new(
                codes::GPU_PASS_FORGOTTEN,
                "a pass was forgotten rather than dropped, so its rendering never ended and the \
                 frame can't be submitted; its images go unpresented",
            ))
        } else {
            self.send()
        };
        if sent.is_err() {
            self.frames.failed = true;
            return sent;
        }
        let presented = self.present();
        self.frames.failed |= fails_frames(&presented);
        presented
    }

    fn send(&mut self) -> Result<()> {
        let Frames {
            submitted,
            arenas,
            staging,
            scratch,
            ..
        } = &mut *self.frames;
        arenas[self.slot].flush()?;
        staging.flush()?;
        // Staging's buffers retire with this frame and the copies being recorded, so they last
        // until the GPU has finished both.
        staging.clear();
        let frame = *submitted + 1;
        scratch.waits.clear();
        scratch.signals.clear();
        scratch.commands.clear();
        scratch.batches.clear();
        scratch.rendered.clear();
        scratch.swapchains.clear();
        scratch.images.clear();
        scratch.fences.clear();
        self.submit_uploads(frame)?;
        // The presents' barriers end the graphics queue's last batch. That batch signals what the
        // presents wait on after every command, layout changes included. So the barriers need no
        // second scope.
        let last = self.frames.plan.last_graphics();
        self.ready_presents(last);
        self.plan_submissions(frame, last);
        self.end_batches(frame)?;
        self.submit_batches(frame)?;
        self.frames.submitted = frame;
        let slot = &mut self.frames.slots[self.slot];
        slot.compaction_submitted = slot.compaction_used > 0;
        for (target, image) in self.targets.iter_mut().zip(self.frames.images.iter()) {
            match (target, image) {
                (Target::Image(target), Some(tracked)) => {
                    target.keep(tracked.layout, tracked.hazard);
                }
                (Target::Storage(target), Some(tracked)) => {
                    target.keep(tracked.layout, tracked.hazard);
                }
                (Target::Depth(target), Some(tracked)) => {
                    target.keep(tracked.layout, tracked.hazard);
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn submit_uploads(&mut self, frame: u64) -> Result<()> {
        let Frames {
            device,
            transfer_timeline,
            transfers_submitted,
            transfers,
            ..
        } = &mut *self.frames;
        let raw = device.raw();
        if let Some(i) = self.transfers {
            let transfer = &mut transfers[i];
            // SAFETY: the transfer commands are recording.
            unsafe { raw.end_command_buffer(transfer.commands) }.map_err(vk_failed(
                "vkEndCommandBuffer",
                format_args!("command buffer {:?}", transfer.name),
            ))?;
            let command_infos =
                [vk::CommandBufferSubmitInfo::default().command_buffer(transfer.commands)];
            let number = *transfers_submitted + 1;
            let copied = vk::SemaphoreSubmitInfo::default()
                .semaphore(*transfer_timeline)
                .value(number)
                .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS);
            let submit = vk::SubmitInfo2::default()
                .command_buffer_infos(&command_infos)
                .signal_semaphore_infos(slice::from_ref(&copied));
            {
                let _zone = gg_core::zone!("submit uploads");
                let work = format_args!("frame {frame}'s uploads");
                // SAFETY: what the copies use lives until they finish. The command buffer is
                // reused only once the timeline has passed this submission. Staging and the
                // resources retire until then.
                unsafe { device.submit_transfers(slice::from_ref(&submit), work) }?;
            }
            transfer.submitted = number;
            *transfers_submitted = number;
            device.transfer_submitted(number);
        }
        Ok(())
    }

    /// Ends the graphics queue's `last` batch with each swapchain image's barrier to present, and
    /// lists what the present waits on and shows.
    ///
    /// A lagging swapchain's image first takes a blit of the stand-in frames drew into
    /// ([`Swapchain::stretch`]).
    fn ready_presents(&mut self, last: usize) {
        let Frames {
            device,
            images,
            scratch,
            batch_commands,
            barriers,
            ..
        } = &mut *self.frames;
        let raw = device.raw();
        for (target, image) in self.targets.iter_mut().zip(images.iter_mut()) {
            let (
                Target::Swapchain(swapchain),
                Some(Tracked {
                    index,
                    layout,
                    hazard,
                }),
            ) = (target, image)
            else {
                continue;
            };
            let image = match swapchain.stretch(*index) {
                None => swapchain.image(*index).0,
                Some(stretch) => {
                    // The blit is the acquired image's first use, so it waits for the acquire as
                    // a pass would. The stand-in's state goes on to the next frame.
                    let mut acquired = (vk::ImageLayout::UNDEFINED, Hazard::ACQUIRED);
                    // SAFETY: the commands are recording outside a pass, and both images live
                    // until the frame has finished.
                    unsafe {
                        record_stretch(
                            device,
                            batch_commands[last],
                            barriers,
                            &stretch,
                            (layout, hazard),
                            (&mut acquired.0, &mut acquired.1),
                        );
                    }
                    swapchain.keep_stand_in(*hazard);
                    (*layout, *hazard) = acquired;
                    stretch.image
                }
            };
            let (src_stages, src_access) = hazard.last();
            let barrier = vk::ImageMemoryBarrier2::default()
                .src_stage_mask(src_stages)
                .src_access_mask(src_access)
                .old_layout(*layout)
                .new_layout(vk::ImageLayout::PRESENT_SRC_KHR)
                .image(image)
                .subresource_range(COLOR_RANGE);
            // SAFETY: the commands are recording, and the image is live.
            unsafe {
                raw.cmd_pipeline_barrier2(
                    batch_commands[last],
                    &vk::DependencyInfo::default().image_memory_barriers(slice::from_ref(&barrier)),
                );
            }
            *layout = vk::ImageLayout::PRESENT_SRC_KHR;
            scratch.rendered.push(swapchain.rendered(*index));
            scratch.swapchains.push(swapchain.raw());
            scratch.images.push(*index);
            if let Some(fence) = swapchain.present_fence(*index) {
                scratch.fences.push(fence);
            }
        }
    }

    /// `last` is the batch that signals frame `frame`'s timeline.
    fn plan_submissions(&mut self, frame: u64, last: usize) {
        let Frames {
            timeline,
            slots,
            transfer_timeline,
            transfer_wait,
            images,
            scratch,
            queue_timelines,
            timelines,
            plan,
            batch_commands,
            buffers_written,
            written,
            ..
        } = &mut *self.frames;
        written.frame(*buffers_written, plan.batches[0].value, *transfer_wait);
        let acquired = &slots[self.slot].acquired;
        // Each batch's waits and signals. A semaphore's wait covers all the other queue did
        // before the signal. The wait makes that visible to all its own queue does after, through
        // every stage.
        let all = vk::PipelineStageFlags2::ALL_COMMANDS;
        let first_compute = (plan.batches.iter()).position(|batch| batch.queue == Queue::Compute);
        for (i, batch) in plan.batches.iter().enumerate() {
            let (own, other) = (batch.queue.index(), batch.queue.other().index());
            let (waits, signals) = (scratch.waits.len(), scratch.signals.len());
            let mut waits_on = batch.waits;
            let mut transfer = if i == 0 { *transfer_wait } else { 0 };
            if Some(i) == first_compute {
                // This waits for what this frame or an earlier one wrote outside its passes, in a
                // first batch, the graphics queue's, and for the copies they took over. A
                // compute-queue pass may read them.
                let (graphics, copies) =
                    written.compute_waits(plan.compute_waited_before, batch.waits, timelines);
                waits_on = waits_on.max(graphics);
                transfer = copies;
            }
            if waits_on > 0 {
                let semaphore = queue_timelines[other];
                let wait = vk::SemaphoreSubmitInfo::default().semaphore(semaphore);
                scratch.waits.push(wait.value(waits_on).stage_mask(all));
            }
            if transfer > 0 {
                // This waits for what the frame takes over from the transfer queue. Its copies
                // have finished already, but a texture's ownership transfer still needs the
                // semaphore between its halves. Without maintenance8, a wait for an ownership
                // transfer's release is for all commands. ash's headers predate maintenance8.
                let wait = vk::SemaphoreSubmitInfo::default().semaphore(*transfer_timeline);
                scratch.waits.push(wait.value(transfer).stage_mask(all));
            }
            if i == 0 {
                for (&semaphore, (target, image)) in
                    acquired.iter().zip(self.targets.iter().zip(images.iter()))
                {
                    if let (Target::Swapchain(_), Some(_)) = (target, image) {
                        let stage = vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT;
                        let wait = vk::SemaphoreSubmitInfo::default().semaphore(semaphore);
                        scratch.waits.push(wait.stage_mask(stage));
                    }
                }
            }
            if queue_timelines[own] != vk::Semaphore::null() {
                let signal = vk::SemaphoreSubmitInfo::default().semaphore(queue_timelines[own]);
                scratch
                    .signals
                    .push(signal.value(batch.value).stage_mask(all));
            }
            if i == last {
                let signal = vk::SemaphoreSubmitInfo::default().semaphore(*timeline);
                scratch.signals.push(signal.value(frame).stage_mask(all));
                for &rendered in &scratch.rendered {
                    let signal = vk::SemaphoreSubmitInfo::default().semaphore(rendered);
                    scratch.signals.push(signal.stage_mask(all));
                }
            }
            let commands = vk::CommandBufferSubmitInfo::default().command_buffer(batch_commands[i]);
            scratch.commands.push(commands);
            scratch.batches.push(Submission {
                waits: waits..scratch.waits.len(),
                signals: signals..scratch.signals.len(),
                waits_on,
            });
        }
        // Any `PassKind::Build` pass on the graphics queue is already waited for by later
        // compute-queue passes in this frame (`Plan::make`). Record it after `first_compute` so
        // earlier compute-queue batches in this frame don't wait on a later graphics batch (which
        // would cycle), while later frames' compute-queue passes wait for it.
        if plan.last_build > 0 {
            written.frame(true, plan.last_build, 0);
        }
    }

    fn end_batches(&self, frame: u64) -> Result<()> {
        let Frames {
            device,
            batch_commands,
            ..
        } = &*self.frames;
        let raw = device.raw();
        for (i, &commands) in batch_commands.iter().enumerate() {
            // SAFETY: the commands are recording, outside a pass.
            unsafe { raw.end_command_buffer(commands) }.map_err(vk_failed(
                "vkEndCommandBuffer",
                format_args!("frame {frame}'s batch {i}"),
            ))?;
        }
        Ok(())
    }

    fn submit_batches(&mut self, frame: u64) -> Result<()> {
        let Frames {
            device,
            scratch,
            timelines,
            plan,
            marks,
            #[cfg(target_os = "macos")]
            packets,
            ..
        } = &mut *self.frames;
        // Submits runs of one queue's batches. Each run goes after the other queue's batches it
        // waits for, which were planned before it. The compute queue's runs go first where they
        // can, so its work begins as soon as it can. Each queue's batches up to the frame's are
        // submitted.
        let mut done = [Queue::Graphics, Queue::Compute].map(|queue| {
            let first = plan.batches.iter().find(|batch| batch.queue == queue);
            first.map_or(timelines.made[queue.index()], |batch| batch.value - 1)
        });
        let mut next = [0; 2];
        let mut left = plan.batches.len();
        let mut submits = emptied(std::mem::take(&mut scratch.submits));
        let mut sent = Ok(());
        while left > 0 && sent.is_ok() {
            let ready = [Queue::Compute, Queue::Graphics]
                .into_iter()
                .find(|&queue| {
                    let (own, other) = (queue.index(), queue.other().index());
                    submits.clear();
                    let mut at = next[own];
                    while let Some(i) =
                        (at..plan.batches.len()).find(|&i| plan.batches[i].queue == queue)
                    {
                        let Submission {
                            waits,
                            signals,
                            waits_on,
                        } = &scratch.batches[i];
                        if *waits_on > done[other] {
                            break;
                        }
                        submits.push(
                            vk::SubmitInfo2::default()
                                .wait_semaphore_infos(&scratch.waits[waits.clone()])
                                .command_buffer_infos(slice::from_ref(&scratch.commands[i]))
                                .signal_semaphore_infos(&scratch.signals[signals.clone()]),
                        );
                        done[own] = plan.batches[i].value;
                        at = i + 1;
                        #[cfg(target_os = "macos")]
                        if self.intersection.as_ref().is_some_and(|job| job.batch == i) {
                            break;
                        }
                    }
                    next[own] = at;
                    !submits.is_empty()
                });
            let queue = ready.expect("a frame's batches each wait for batches planned before it");
            left -= submits.len();
            let _zone = gg_core::zone!("submit");
            let work = format_args!("frame {frame}{}", Marks::progress(marks.as_ref()));
            #[cfg(target_os = "macos")]
            if let Some(job) = &self.intersection
                && queue == Queue::Graphics
                && next[queue.index()] == job.batch + 1
            {
                // SAFETY: as below. Submission stops at the release, before any consumer of hits.
                sent = unsafe { device.release_to_metal(&submits) }
                    .and_then(|()| job.trace(packets.as_ref().expect("shared ray buffer")));
                continue;
            }
            // SAFETY: what the submissions use lives until the frame's timeline reaches `frame`,
            // and that follows every batch. The slot and its arena are reused only after waiting
            // for the timeline. Resources retire until then.
            sent = unsafe {
                match queue {
                    Queue::Graphics => device.submit(&submits, work),
                    Queue::Compute => device.submit_compute(&submits, work),
                }
            };
        }
        scratch.submits = emptied(submits);
        // The frame's copies, if any, run on regardless, because the frames' drop waits for them.
        sent
    }

    /// Presents the frame's swapchains' images, which its submission readied.
    ///
    /// Each swapchain's result says how its own present went. After a failure, each swapchain
    /// tries again at its next acquire, or is lost for good, as [`Failure`] says. Returns the
    /// device's loss, whether a swapchain's result or the whole present's said it. Otherwise
    /// returns the first target's failure that lost its swapchain for good. The other failures are
    /// logged, as [`heard`] sorts them.
    fn present(&mut self) -> Result<()> {
        let Frames {
            device,
            submitted,
            images,
            scratch,
            ..
        } = &mut *self.frames;
        let frame = *submitted;
        if scratch.swapchains.is_empty() {
            return Ok(());
        }

        scratch.results.clear();
        scratch
            .results
            .resize(scratch.swapchains.len(), vk::Result::SUCCESS);
        // Presents signal fences only if every swapchain gave one.
        let fenced = scratch.fences.len() == scratch.swapchains.len();
        let mut fences = vk::SwapchainPresentFenceInfoEXT::default().fences(&scratch.fences);
        let mut info = vk::PresentInfoKHR::default()
            .wait_semaphores(&scratch.rendered)
            .swapchains(&scratch.swapchains)
            .image_indices(&scratch.images)
            .results(&mut scratch.results);
        if fenced {
            info = info.push_next(&mut fences);
        }
        let presented = {
            let _zone = gg_core::zone!("present");
            // SAFETY: each image was acquired for this frame, and the frame's submission signals
            // the image's semaphore.
            unsafe { device.present(&info) }
        };
        // A present that failed for lack of memory enqueued nothing, and it may not have said so
        // of each swapchain. Each swapchain left as presented takes the failure, so none goes on
        // with an image it never presented.
        if let Err(
            e @ (vk::Result::ERROR_OUT_OF_HOST_MEMORY | vk::Result::ERROR_OUT_OF_DEVICE_MEMORY),
        ) = presented
        {
            for result in &mut scratch.results {
                if *result == vk::Result::SUCCESS {
                    *result = e;
                }
            }
        }
        let (mut device_lost, mut first) = (None, None);
        // The device's loss, which no swapchain's own result needs to say.
        if let Err(e @ vk::Result::ERROR_DEVICE_LOST) = presented {
            let swapchains = scratch.swapchains.len();
            let subject = format_args!("frame {frame}'s presents to {swapchains} swapchain(s)");
            device_lost = Some(vk_error("vkQueuePresentKHR", subject, e));
        }
        let mut results = scratch.results.iter();
        for (i, (target, image)) in self.targets.iter_mut().zip(images.iter()).enumerate() {
            if let (Target::Swapchain(swapchain), Some(tracked)) = (target, image) {
                let result = results
                    .next()
                    .expect("a result for each swapchain presented");
                // Every swapchain hears how its present went, whatever another's did.
                let Err(error) = swapchain.presented(tracked.index, fenced, *result) else {
                    continue;
                };
                match heard(i, &error, swapchain.lost()) {
                    Heard::Device => drop(device_lost.get_or_insert(error)),
                    Heard::Returned => drop(first.get_or_insert(error)),
                    Heard::Logged => gg_core::log_warn!(
                        error,
                        target = i,
                        "{error:#}; the frames go on without the swapchain until it's made again"
                    ),
                }
            }
        }
        outcome(device_lost, first)
    }
}

/// How a frame's present takes the failure of target `target`'s swapchain. `lost` says whether the
/// swapchain is lost for good after the failure.
#[derive(Debug, PartialEq, Eq)]
enum Heard {
    /// The device's loss. The present returns it before any other failure, and it fails every
    /// frame after.
    Device,
    /// The first target's swapchain lost for good. The present returns it unless the device was
    /// lost.
    Returned,
    /// Logged: another target's failure, or one the swapchain tries again from at its next
    /// acquire.
    Logged,
}

fn heard(target: usize, error: &Error, lost: bool) -> Heard {
    match failure(error) {
        Failure::Device => Heard::Device,
        _ if target == 0 && lost => Heard::Returned,
        _ => Heard::Logged,
    }
}

/// What a frame's present returns, given the device's loss and the first target's failure it
/// heard ([`heard`]), if any.
///
/// The device's loss wins, and fails the frames after as [`fails_frames`] says. The first target's
/// failure is then logged.
fn outcome(device_lost: Option<Error>, first: Option<Error>) -> Result<()> {
    match (device_lost, first) {
        (Some(device_lost), first) => {
            if let Some(error) = first {
                gg_core::log_warn!(error);
            }
            Err(device_lost)
        }
        (None, Some(error)) => Err(error),
        (None, None) => Ok(()),
    }
}

/// Whether a frame's present that went as `presented` keeps frames from beginning.
///
/// Only the device's loss does, because the frame's submission waited on what its acquires
/// signaled. A swapchain's other failure affects only that swapchain.
fn fails_frames(presented: &Result<()>) -> bool {
    presented
        .as_ref()
        .is_err_and(|error| failure(error) == Failure::Device)
}

impl Drop for Frame<'_> {
    fn drop(&mut self) {
        // An acquired swapchain image must be presented, or its semaphore stays signaled.
        if !self.submitted
            && let Err(error) = self.finish()
        {
            gg_core::log_error!(error);
        }
        self.frames.spare_targets = emptied(std::mem::take(&mut self.targets));
    }
}

/// A command pool of `family`'s, named `name`. Its errors give the name. Its command buffers are
/// each recorded for one submission at a time.
fn command_pool(device: &Device, family: u32, name: &str) -> Result<vk::CommandPool> {
    let pool_info = vk::CommandPoolCreateInfo::default()
        .flags(vk::CommandPoolCreateFlags::TRANSIENT)
        .queue_family_index(family);
    // SAFETY: the device is live.
    let pool = unsafe { device.raw().create_command_pool(&pool_info, None) }.map_err(vk_failed(
        "vkCreateCommandPool",
        format_args!("command pool {name:?}"),
    ))?;
    // SAFETY: the pool is live.
    unsafe { device.set_name(pool, name) };
    Ok(pool)
}

/// A command buffer made from `pool`, a pool of the device's, named `name`.
///
/// Its errors give the name. The name comes back as a C string, to name the commands again as
/// they're begun, without allocating.
fn allocate_commands(
    device: &Device,
    pool: vk::CommandPool,
    name: String,
) -> Result<(vk::CommandBuffer, CString)> {
    let name = CString::new(name).expect("names have no nul");
    let allocate_info = vk::CommandBufferAllocateInfo::default()
        .command_pool(pool)
        .level(vk::CommandBufferLevel::PRIMARY)
        .command_buffer_count(1);
    // SAFETY: the pool is live, and the caller's to allocate from.
    let commands =
        unsafe { device.raw().allocate_command_buffers(&allocate_info) }.map_err(vk_failed(
            "vkAllocateCommandBuffers",
            format_args!("command buffer {name:?}"),
        ))?[0];
    // SAFETY: the command buffer is live.
    unsafe { device.set_c_name(commands, &name) };
    Ok((commands, name))
}

/// A command pool of `family`'s and its one command buffer, both named `name`.
///
/// The command buffer is for one submission at a time. They're made like [`command_pool`] and
/// [`allocate_commands`] make them.
fn command_buffer(
    device: &Device,
    family: u32,
    name: String,
) -> Result<(vk::CommandPool, vk::CommandBuffer, CString)> {
    let pool = command_pool(device, family, &name)?;
    match allocate_commands(device, pool, name) {
        Ok((commands, name)) => Ok((pool, commands, name)),
        Err(error) => {
            // SAFETY: the pool is live, and nothing was made from it.
            unsafe { device.raw().destroy_command_pool(pool, None) };
            Err(error)
        }
    }
}

/// Resets `pool` and begins recording `commands`, its command buffer, for one submission, like
/// [`begin_commands`] does. Both are named `name`, and their errors give it.
///
/// # Safety
///
/// `pool` must be the device's, `commands` one of its command buffers, and the GPU done with them.
unsafe fn begin_recording(
    device: &Device,
    pool: vk::CommandPool,
    commands: vk::CommandBuffer,
    name: &CStr,
) -> Result<()> {
    // SAFETY: the caller guarantees it.
    unsafe {
        (device
            .raw()
            .reset_command_pool(pool, vk::CommandPoolResetFlags::empty()))
        .map_err(vk_failed(
            "vkResetCommandPool",
            format_args!("command pool {name:?}"),
        ))?;
        begin_commands(device, commands, name)
    }
}

/// Begins recording `commands` for one submission, and names it `name` for captures.
///
/// The pool of `commands` was reset since its last recording. Its errors give the name.
///
/// # Safety
///
/// `commands` must be the device's, its pool reset since the GPU last ran it.
unsafe fn begin_commands(device: &Device, commands: vk::CommandBuffer, name: &CStr) -> Result<()> {
    let begin_info =
        vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
    // SAFETY: the caller guarantees it.
    unsafe {
        (device.raw().begin_command_buffer(commands, &begin_info)).map_err(vk_failed(
            "vkBeginCommandBuffer",
            format_args!("command buffer {name:?}"),
        ))?;
        device.name_begun(commands, name);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A list emptied for another lifetime keeps its memory, like frames keep their lists of
    /// targets and submissions. A list never filled stays without memory.
    #[test]
    fn emptied_lists_keep_their_memory() {
        let borrowed = String::from("a target");
        let mut list: Vec<&str> = Vec::with_capacity(3);
        list.push(&borrowed);
        let (memory, capacity) = (list.as_ptr().addr(), list.capacity());
        let next: Vec<&'static str> = emptied(list);
        assert!(next.is_empty());
        assert_eq!((next.as_ptr().addr(), next.capacity()), (memory, capacity));
        let never_filled: Vec<&'static str> = emptied(Vec::<&str>::new());
        assert_eq!(never_filled.capacity(), 0);
    }

    /// A swapchain after the first that's lost is left out, and the frame goes on with the images
    /// acquired before it. The first target's loss, or the device's, fails the frame.
    #[test]
    fn a_swapchain_lost_alone_is_left_out_unless_its_the_first_target() {
        let failed = |result| vk_error("vkAcquireNextImageKHR", "a swapchain", result);
        let surface_lost = || Err(failed(vk::Result::ERROR_SURFACE_LOST_KHR));
        assert_eq!(skip_lost(surface_lost(), 1).ok(), Some(None));
        assert_eq!(skip_lost(surface_lost(), 2).ok(), Some(None));
        let memory = Err(failed(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY));
        assert_eq!(skip_lost(memory, 1).ok(), Some(None));
        let first = skip_lost(surface_lost(), 0).expect_err("the frame fails");
        assert_eq!(first.code(), codes::GPU_SURFACE_LOST);
        let device_lost = Err(failed(vk::Result::ERROR_DEVICE_LOST));
        let device = skip_lost(device_lost, 1).expect_err("the frame fails");
        assert_eq!(device.code(), codes::GPU_DEVICE_LOST);
        assert_eq!(skip_lost(Ok(Some(3)), 1).ok(), Some(Some(3)));
        assert_eq!(skip_lost(Ok(None), 0).ok(), Some(None));
    }

    /// The device's loss in a present wins over the first target's failure, in any order of
    /// targets, so the frames after fail.
    ///
    /// Otherwise the first target's swapchain lost for good is returned. The rest are logged, and
    /// their swapchains try again from them.
    #[test]
    fn a_presents_device_loss_wins_over_a_surface_lost() {
        let failed = |result| vk_error("vkQueuePresentKHR", "a swapchain", result);
        let surface = failed(vk::Result::ERROR_SURFACE_LOST_KHR);
        let device = failed(vk::Result::ERROR_DEVICE_LOST);
        assert_eq!(heard(0, &surface, true), Heard::Returned);
        assert_eq!(heard(0, &surface, false), Heard::Logged);
        assert_eq!(heard(1, &surface, true), Heard::Logged);
        assert_eq!(heard(1, &device, false), Heard::Device);
        assert_eq!(heard(0, &device, false), Heard::Device);
        // Target 0's surface lost for good, then target 1's device lost.
        let presented = outcome(Some(device), Some(surface));
        assert_eq!(
            presented.as_ref().err().map(Error::code),
            Some(codes::GPU_DEVICE_LOST)
        );
        assert!(fails_frames(&presented));
        let first = outcome(None, Some(failed(vk::Result::ERROR_SURFACE_LOST_KHR)));
        assert_eq!(
            first.as_ref().err().map(Error::code),
            Some(codes::GPU_SURFACE_LOST)
        );
        assert!(!fails_frames(&first));
        assert!(outcome(None, None).is_ok());
    }

    /// Only the device's loss in a frame's present keeps frames from beginning. A swapchain whose
    /// present fails otherwise is the only one lost.
    #[test]
    fn only_the_devices_loss_in_a_present_fails_the_frames_after() {
        let failed = |result| Err(vk_error("vkQueuePresentKHR", "a swapchain", result));
        assert!(fails_frames(&failed(vk::Result::ERROR_DEVICE_LOST)));
        assert!(!fails_frames(&failed(vk::Result::ERROR_SURFACE_LOST_KHR)));
        assert!(!fails_frames(&failed(vk::Result::ERROR_OUT_OF_HOST_MEMORY)));
        assert!(!fails_frames(&Ok(())));
    }

    /// Image read-back sizes texels by their format, from 8-bit channels up to 32-bit float RGBA.
    #[test]
    fn image_read_sizes_texels_by_format() {
        use crate::ColorSpace;

        assert_eq!(texel_bytes(ColorSpace::Srgb.image_format().color), 4);
        assert_eq!(texel_bytes(ColorSpace::Hdr10.image_format().color), 4);
        assert_eq!(texel_bytes(ColorSpace::ScRgb.image_format().color), 8);
        assert_eq!(texel_bytes(vk::Format::B8G8R8A8_SRGB), 4);
        assert_eq!(texel_bytes(vk::Format::R32G32_UINT), 8);
        assert_eq!(texel_bytes(vk::Format::R32G32B32A32_SFLOAT), 16);
    }

    /// Compressed and unknown formats are refused for per-pixel image read-back.
    #[test]
    #[should_panic(expected = "image read-back doesn't support format")]
    fn image_read_refuses_compressed_formats() {
        let _ = texel_bytes(vk::Format::BC7_SRGB_BLOCK);
    }
}
