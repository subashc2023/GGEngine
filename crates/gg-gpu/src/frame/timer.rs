//! A frame's time on the GPU, from timestamps read back once the frame has finished.
//!
//! Each queue's timer gives the span from the frame's first pass's start on it to its last pass's
//! end. [`Frames::gpu_time`](crate::Frames::gpu_time) makes the frame's time of them. With
//! gg-core's `tracy` feature, each pass's begin and end are timed too, and Tracy shows one GPU
//! timeline per queue.
//!
//! Without the feature, a queue writes two timestamps a frame, not two a pass. On an M3 under
//! KosmicKrisp at 1280×720, timestamps for each pass left the GPU idle 3.8 ms of the 16 Bistros'
//! 18 ms. Where the frames time their stages ([`Frames::time_stages`](crate::Frames::time_stages)),
//! it writes one more as each stage begins, and a stage lasts until the next begins.
//!
//! KosmicKrisp latches a timestamp only as the next render pass begins, and doesn't hold it back
//! for the fragment work before. So a barrier comes before a stage's timestamp, and an empty render
//! pass after it where the stage begins by computing. On an M5 Max, a Bistro frame's stages are
//! then within 3% of what Metal System Trace says. Without the barrier, antialiasing's 3.2 ms came
//! out as 5.5.
//!
//! Each timestamp is written once everything before it on the queue has run through every stage.
//! So a pass's time includes its barriers' waits. A queue's passes follow one another on its
//! timeline: none begins before the one before it ended.
//!
//! Tracy places a timeline against its CPU's clock by pairing a reading of the GPU's clock with its
//! own. It pairs them as the timeline starts and again each second, so the timeline doesn't drift.
//! Where the driver has `VK_KHR_calibrated_timestamps` or `VK_EXT_calibrated_timestamps`, the
//! reading is immediate. Otherwise it's a timestamp the graphics queue writes, waited for.
//!
//! - The wait's latency puts that reading behind, by its wake-up.
//! - The wait also waits for the queue's work before it: once a second, a frame's begin waits for
//!   the GPU to finish every frame in flight. Tracy shows that wait as `read the GPU's clock`.

use std::slice;
use std::time::{Duration, Instant};

use ash::vk;
use gg_core::Result;
use gg_core::profile::{self, GpuTimeline, Label};

use super::FRAMES_IN_FLIGHT;
use super::graph::Queue;
use crate::{Device, vk_error, vk_failed};

/// The most timestamps a frame writes on a queue, two per pass.
///
/// Tracy numbers a timeline's timestamps with 16 bits, and each frame in flight takes half.
const MOST_TIMESTAMPS: u32 = 1 << 15;

/// How often Tracy's timelines are given the GPU's clock again.
const SYNC_EVERY: Duration = Duration::from_secs(1);

/// The most stages a frame times on a queue. Passes past them count under the last.
///
/// With the frame's end, their timestamps fit the least pool. So a frame that begins more stages
/// than those before it makes no pool and allocates nothing.
pub(crate) const MOST_STAGES: usize = 31;

/// The timestamps the frames write on a queue, and what they come to.
pub(crate) struct Timer {
    /// Names the queue's timeline and pools.
    name: &'static str,
    /// Each slot's query pool, null until a frame needs one, and how many timestamps it holds.
    pools: Vec<(vk::QueryPool, u32)>,
    /// MoltenVK may still be finishing queries when Tracy needs a larger pool. Keep the old
    /// pools until shutdown. Capacities double, so their sum is less than the new capacity.
    replaced: Vec<vk::QueryPool>,
    /// How many timestamps each slot's last frame wrote, until they're read.
    written: Vec<u32>,
    /// How many of each slot's frame's passes on the queue are yet to end. Without Tracy's
    /// timeline, the last pass to end writes the frame's last timestamp.
    left: Vec<usize>,
    /// What a slot's timestamps are read into.
    results: Vec<u64>,
    /// Whether each stage is timed, rather than the frame alone.
    pub(crate) stages: bool,
    /// For each slot, the stage begun at each of its timestamps except the last. A frame that
    /// times no stages has one, unnamed. Empty with Tracy's timeline.
    begun: Vec<Vec<&'static str>>,
    /// The stages of the last frame whose timestamps came back, in order, each with its ticks.
    staged: Vec<(&'static str, u64)>,
    /// The bits of the queue's timestamps that count: the bits both queues' timestamps count.
    /// `None` for a queue that writes no timestamps, or that the device doesn't have. That queue's
    /// passes go untimed.
    mask: Option<u64>,
    /// Tracy's timeline, with the feature, and when it was last given the GPU's clock.
    timeline: Option<(GpuTimeline, Instant)>,
    /// The first and the last timestamp of the last frame whose timestamps came back.
    span: Option<(u64, u64)>,
    /// Whether frame boundary timestamps on non-render passes need an empty render pass to latch
    /// (KosmicKrisp on the graphics queue).
    flush_with_render_pass: bool,
    /// Whether the pass currently open on this queue is a render pass.
    in_render: bool,
}

impl Timer {
    /// Makes a timer for the passes of `device`'s frames on `queue`. With gg-core's `tracy`
    /// feature, it reads the GPU's clock for Tracy's timeline.
    pub(crate) fn new(device: &Device, queue: Queue) -> Result<Self> {
        let graphics = device.timestamp_bits();
        let compute = device.compute_timestamp_bits();
        let (bits, name) = match queue {
            Queue::Graphics => (graphics, "graphics queue"),
            Queue::Compute => (compute, "compute queue"),
        };
        let both = if device.compute_family().is_some() {
            graphics.min(compute)
        } else {
            graphics
        };
        let mask = (bits > 0 && both > 0).then(|| u64::MAX >> (64 - both.min(64)));
        let timeline = match mask {
            Some(mask) if profile::ENABLED => {
                let now = match device.read_clock() {
                    Some(now) => now,
                    None => read_clock(device)?,
                };
                let period = device.limits().timestamp_period;
                let timeline = GpuTimeline::new(name, (now & mask) as i64, period);
                timeline.map(|timeline| (timeline, Instant::now()))
            }
            _ => None,
        };
        Ok(Self {
            name,
            pools: vec![(vk::QueryPool::null(), 0); FRAMES_IN_FLIGHT as usize],
            replaced: Vec::new(),
            written: vec![0; FRAMES_IN_FLIGHT as usize],
            left: vec![0; FRAMES_IN_FLIGHT as usize],
            results: Vec::with_capacity(MOST_STAGES + 1),
            stages: false,
            begun: (0..FRAMES_IN_FLIGHT)
                .map(|_| Vec::with_capacity(MOST_STAGES))
                .collect(),
            staged: Vec::with_capacity(MOST_STAGES),
            mask,
            timeline,
            span: None,
            flush_with_render_pass: queue == Queue::Graphics
                && device.timestamps_need_render_pass(),
            in_render: false,
        })
    }

    /// The first and last timestamp of the last frame whose timestamps came back.
    ///
    /// The first is in the bits that count. The last is as many ticks after the first as passed.
    /// `None` before any frame's timestamps came back, after a frame of no passes on the queue,
    /// and for a queue that writes no timestamps.
    pub(crate) fn span(&self) -> Option<(u64, u64)> {
        self.span
    }

    /// The stages of the last frame whose timestamps came back, in order, each with its ticks. A
    /// stage the frame came back to is there again.
    pub(crate) fn staged(&self) -> &[(&'static str, u64)] {
        &self.staged
    }

    /// The bits of the queue's timestamps that count, `None` for a queue that writes none.
    pub(crate) fn mask(&self) -> Option<u64> {
        self.mask
    }

    /// Reads the timestamps slot `slot`'s last frame wrote, once that frame has finished.
    ///
    /// Gives the timestamps to Tracy's timeline and takes the frame's span from them. Also gives
    /// Tracy the GPU's clock again, once a second. `clock` holds the clock as a frame's begin
    /// first read it, so the begin's timers share one reading.
    pub(crate) fn finished(
        &mut self,
        device: &Device,
        slot: usize,
        clock: &mut Option<u64>,
    ) -> Result<()> {
        let written = std::mem::take(&mut self.written[slot]);
        self.staged.clear();
        let Some(mask) = self.mask else {
            return Ok(());
        };
        if let Some((timeline, synced)) = &mut self.timeline
            && synced.elapsed() >= SYNC_EVERY
        {
            let now = match *clock {
                Some(now) => now,
                None => *clock.insert(match device.read_clock() {
                    Some(now) => now,
                    None => read_clock(device)?,
                }),
            };
            timeline.sync((now & mask) as i64);
            *synced = Instant::now();
        }
        if written == 0 {
            self.span = None;
            return Ok(());
        }
        let (pool, _) = self.pools[slot];
        self.results.clear();
        self.results.resize(written as usize, 0);
        // SAFETY: the pool is live, and its first `written` queries were reset and written by the
        // slot's last frame, which has finished.
        let read = unsafe {
            device.raw().get_query_pool_results(
                pool,
                0,
                &mut self.results,
                vk::QueryResultFlags::TYPE_64,
            )
        };
        match read {
            Ok(()) => {}
            // A frame that wasn't submitted, such as one that failed, wrote no timestamps.
            Err(vk::Result::NOT_READY) => {
                self.span = None;
                return Ok(());
            }
            Err(e) => {
                let pool = format_args!("frame {slot}'s timestamps");
                return Err(vk_error("vkGetQueryPoolResults", pool, e));
            }
        }
        if let Some((timeline, _)) = &self.timeline {
            for (query, &timestamp) in (0..).zip(&self.results) {
                timeline.time(id(slot, query), (timestamp & mask) as i64);
            }
        }
        // The ticks are counted past a wrap of the bits that count, if a wrap came between.
        let ticks = self.results[self.results.len() - 1].wrapping_sub(self.results[0]) & mask;
        let first = self.results[0] & mask;
        self.span = Some((first, first.wrapping_add(ticks)));
        let begun = self.begun[slot].iter().zip(self.results.windows(2));
        (self.staged).extend(
            begun
                .filter(|(stage, _)| !stage.is_empty())
                .map(|(&stage, times)| (stage, times[1].wrapping_sub(times[0]) & mask)),
        );
        Ok(())
    }

    /// Readies and resets slot `slot`'s pool for a frame of `passes` passes on the queue.
    ///
    /// Makes a larger pool if needed. `commands` are the queue's first batch's, and have begun
    /// recording.
    ///
    /// # Panics
    ///
    /// If the frame has more passes than [`MOST_TIMESTAMPS`] allows.
    pub(crate) fn begin_frame(
        &mut self,
        device: &Device,
        commands: vk::CommandBuffer,
        slot: usize,
        passes: usize,
    ) -> Result<()> {
        self.written[slot] = 0;
        self.left[slot] = passes;
        self.begun[slot].clear();
        if self.mask.is_none() {
            return Ok(());
        }
        let needed = u32::try_from(2 * passes)
            .ok()
            .filter(|&needed| needed <= MOST_TIMESTAMPS)
            .unwrap_or_else(|| {
                panic!(
                    "a frame of {passes} passes on a queue, but frames time at most {} passes",
                    MOST_TIMESTAMPS / 2
                )
            });
        let needed = if self.each_pass() {
            needed
        } else if self.stages {
            needed.min(MOST_STAGES as u32 + 1)
        } else {
            needed.min(2)
        };
        let (pool, capacity) = &mut self.pools[slot];
        if needed > *capacity {
            let grown = needed.next_power_of_two().max(32);
            let info = vk::QueryPoolCreateInfo::default()
                .query_type(vk::QueryType::TIMESTAMP)
                .query_count(grown);
            let raw = device.raw();
            if !device.queries_finish_late() {
                // SAFETY: the slot's last frame has finished and no callbacks use its pool.
                unsafe { raw.destroy_query_pool(*pool, None) };
                *pool = vk::QueryPool::null();
                *capacity = 0;
            }
            let name = format!("frame {slot} {} timestamps", self.name);
            // SAFETY: the device is live.
            let made = unsafe { raw.create_query_pool(&info, None) }
                .map_err(vk_failed("vkCreateQueryPool", format_args!("{name:?}")))?;
            if *pool != vk::QueryPool::null() {
                self.replaced.push(*pool);
            }
            *pool = made;
            *capacity = grown;
            // SAFETY: the pool is live.
            unsafe { device.set_name(*pool, &name) };
        }
        if *capacity > 0 {
            // SAFETY: the commands are recording, outside a pass, and the pool is live.
            unsafe {
                device
                    .raw()
                    .cmd_reset_query_pool(commands, *pool, 0, *capacity)
            };
        }
        Ok(())
    }

    /// Writes the timestamp a pass of stage `stage` named `label` begins at, into slot `slot`'s
    /// pool.
    ///
    /// [`Timer::begin_frame`] readied the pool. The timestamp is written in `commands`, which run
    /// on the timer's queue after the commands the pool was readied in. Without Tracy's timeline,
    /// only the frame's first pass on the queue writes it, and each that begins a timed stage.
    ///
    /// Returns whether it recorded an empty render pass to latch the timestamp.
    pub(crate) fn begin(
        &mut self,
        device: &Device,
        commands: vk::CommandBuffer,
        slot: usize,
        label: Label,
        stage: &'static str,
        is_render: bool,
    ) -> bool {
        self.in_render = is_render;
        let stage = if self.stages { stage } else { "" };
        let staged = !self.each_pass();
        let begun = &self.begun[slot];
        if staged && (begun.last() == Some(&stage) || begun.len() == MOST_STAGES) {
            return false;
        }
        if staged && self.flush_with_render_pass && self.written[slot] > 0 {
            finish_stages(device, commands);
        }
        let mut flushed = false;
        if let Some(query) = self.write(device, commands, slot) {
            if self.flush_with_render_pass && !is_render && (staged || query == 0) {
                flush_render_pass(device, commands);
                flushed = true;
            }
            if staged {
                self.begun[slot].push(stage);
            }
            if let Some((timeline, _)) = &self.timeline {
                timeline.begin(label, id(slot, query));
            }
        }
        flushed
    }

    /// Writes the timestamp the pass begun last ends at. Without Tracy's timeline, it writes it
    /// only if that pass is the frame's last on the queue.
    pub(crate) fn end(&mut self, device: &Device, commands: vk::CommandBuffer, slot: usize) {
        self.left[slot] = self.left[slot].saturating_sub(1);
        if !self.each_pass() && self.left[slot] > 0 {
            return;
        }
        if let Some(query) = self.write(device, commands, slot) {
            if self.flush_with_render_pass && !self.in_render && self.left[slot] == 0 {
                flush_render_pass(device, commands);
            }
            if let Some((timeline, _)) = &self.timeline {
                timeline.end(id(slot, query));
            }
        }
    }

    /// Whether each pass is timed, for Tracy's timeline, rather than only the frame.
    fn each_pass(&self) -> bool {
        self.timeline.is_some()
    }

    /// Writes the slot's next timestamp and returns its index. Returns `None` where nothing is
    /// timed.
    fn write(&mut self, device: &Device, commands: vk::CommandBuffer, slot: usize) -> Option<u32> {
        self.mask?;
        let query = self.written[slot];
        let (pool, capacity) = self.pools[slot];
        assert!(
            query < capacity,
            "a frame writes the timestamps its passes were counted for"
        );
        // SAFETY: the commands are recording, and the query was reset this frame, earlier on the
        // same queue, and lies within the pool.
        unsafe {
            device.raw().cmd_write_timestamp2(
                commands,
                vk::PipelineStageFlags2::ALL_COMMANDS,
                pool,
                query,
            );
        }
        self.written[slot] += 1;
        Some(query)
    }

    /// Destroys the pools.
    ///
    /// # Safety
    ///
    /// The GPU and any query callbacks must have finished every frame.
    pub(crate) unsafe fn destroy(&self, device: &Device) {
        let current = self.pools.iter().map(|&(pool, _)| pool);
        for pool in current.chain(self.replaced.iter().copied()) {
            // SAFETY: the caller guarantees nothing uses it; null pools are allowed.
            unsafe { device.raw().destroy_query_pool(pool, None) };
        }
    }
}

/// Has `commands` run nothing after this until all before it has finished.
fn finish_stages(device: &Device, commands: vk::CommandBuffer) {
    let all = vk::MemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
        .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS);
    // SAFETY: the commands are recording outside a render pass.
    unsafe {
        device.raw().cmd_pipeline_barrier2(
            commands,
            &vk::DependencyInfo::default().memory_barriers(slice::from_ref(&all)),
        );
    }
}

/// Begins and immediately ends a zero-attachment 1×1 dynamic render pass so KosmicKrisp latches a
/// preceding `vkCmdWriteTimestamp2` before or after compute-only stretches of a frame.
fn flush_render_pass(device: &Device, commands: vk::CommandBuffer) {
    let info = vk::RenderingInfo::default()
        .render_area(vk::Rect2D {
            offset: vk::Offset2D { x: 0, y: 0 },
            extent: vk::Extent2D {
                width: 1,
                height: 1,
            },
        })
        .layer_count(1);
    // SAFETY: commands are recording on the graphics queue outside a render pass; Vulkan 1.3+
    // dynamic rendering permits zero attachments with `layer_count >= 1`.
    unsafe {
        device.raw().cmd_begin_rendering(commands, &info);
        device.raw().cmd_end_rendering(commands);
    }
}

/// The ticks a frame took on the GPU: from its `first` timestamp, or from `before` if that's later,
/// to its `last`.
///
/// `before` is the end of the frame timed before it, which a compute-queue pass of this frame can
/// begin beside: that time is the frame before's. `first` and `before` are in the bits `mask`
/// keeps, and `last` is as many ticks after `first` as passed.
pub(crate) fn frame_ticks(first: u64, last: u64, before: Option<u64>, mask: u64) -> u64 {
    let ticks = last.saturating_sub(first);
    // How far past `first` the frame before ended, counted past a wrap of the bits. An end before
    // `first` wraps to past the frame's ticks.
    let into = before.map_or(0, |end| end.wrapping_sub(first) & mask);
    if into < ticks { ticks - into } else { ticks }
}

/// The number Tracy's timeline knows slot `slot`'s `query`th timestamp by.
fn id(slot: usize, query: u32) -> u16 {
    (slot as u32 * MOST_TIMESTAMPS + query) as u16
}

/// Reads the GPU's clock once the graphics queue has run a timestamp's write. It waits for that
/// write, and so for the queue's work before it.
fn read_clock(device: &Device) -> Result<u64> {
    let _zone = gg_core::zone!("read the GPU's clock");
    let info = vk::QueryPoolCreateInfo::default()
        .query_type(vk::QueryType::TIMESTAMP)
        .query_count(1);
    // SAFETY: the device is live.
    let pool = unsafe { device.raw().create_query_pool(&info, None) }
        .map_err(vk_failed("vkCreateQueryPool", "\"clock\""))?;
    // SAFETY: the pool is live.
    unsafe { device.set_c_name(pool, c"clock") };
    let mut timestamp = 0;
    // SAFETY: the pool is live; the commands reset its query before writing it, and the query is
    // read once they've run, after which nothing uses the pool.
    let read = unsafe {
        device
            .run_once("read the GPU's clock", |commands| {
                let raw = device.raw();
                raw.cmd_reset_query_pool(commands, pool, 0, 1);
                raw.cmd_write_timestamp2(commands, vk::PipelineStageFlags2::ALL_COMMANDS, pool, 0);
                if device.timestamps_need_render_pass() {
                    flush_render_pass(device, commands);
                }
            })
            .and_then(|()| {
                let flags = vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT;
                let results = slice::from_mut(&mut timestamp);
                (device.raw().get_query_pool_results(pool, 0, results, flags))
                    .map_err(vk_failed("vkGetQueryPoolResults", "\"clock\""))
            })
    };
    // A hung device may still write the timestamp.
    if !device.hung() {
        // SAFETY: as above. WAIT reads the timestamp once the driver has made it available.
        unsafe { device.raw().destroy_query_pool(pool, None) };
    }
    read.map(|()| timestamp)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame's time leaves out what ran before the frame before ended, past a wrap of the bits
    /// too, and keeps the whole span where the frame before ended before it began.
    #[test]
    fn a_frame_takes_only_its_time_past_the_frame_before() {
        let mask = u64::MAX >> (64 - 36);
        // A first timestamp 10 ticks short of the wrap.
        let wrapping = mask - 9;
        // Each frame is 100 ticks long: its first timestamp, the frame before's end, its ticks.
        let frames = [
            ("none before", 1_000, None, 100),
            ("ended before", 1_000, Some(990), 100),
            ("ended 30 in", 1_000, Some(1_030), 70),
            ("ended past the wrap", wrapping, Some(10), 80),
            ("ended before the wrap", wrapping, Some(mask - 20), 100),
            ("ended before, across it", 5, Some(mask - 5), 100),
        ];
        for (what, first, before, ticks) in frames {
            let took = frame_ticks(first, first + 100, before, mask);
            assert_eq!(took, ticks, "{what}");
        }
    }
}
