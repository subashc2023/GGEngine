//! Streaming meshes, textures and materials to the GPU, within a frame's budget.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;
use std::time::Instant;

use gg_core::{Error, Result};
use gg_gpu::{Device, Frame, GpuBuffer, MemoryBudget, Texture as GpuTexture, TextureFormat};
use tracing::{debug, warn};

use super::registry::{MeshletParts, Positions};
use super::{Change, GpuMesh, Held, Lods, MeshPass};
use crate::packed::MeshletBounds;
use crate::texture::{self, Map, Texels};
use crate::traced::Source;
use crate::{Streaming, Uploads, codes, model};

/// A texture's slot.
///
/// - Its live GPU texture (`None` once removed, when its placed bindless slot moves to the free
///   list and the handle's slot-table entry points to its kind's stand-in).
/// - Its kind, which picks its stand-in.
/// - Whether removed. A removed handle shows its kind's stand-in for good, because stale handles
///   may sample it.
/// - How many times its pixels have changed: each image it switched to, and each frame's writes.
/// - A written texture's size and format, until its first write gives it an image
///   ([`Textures::reserve_written`](crate::Textures::reserve_written)).
pub(super) struct TextureSlot {
    texture: Option<GpuTexture>,
    kind: texture::Kind,
    removed: bool,
    shown: u64,
    unmade: Option<([u32; 2], TextureFormat)>,
}

/// Maps monotonic [`Texture`](crate::Texture) handles to physical bindless texture slots in GPU
/// memory (set 0, binding 3).
///
/// Entries `[0..entries.len()]` hold each handle's current physical bindless slot (a placed slot
/// while live, or its kind's stand-in slot once removed). Any unused tail entries up to the GPU
/// buffer's capacity are zero-filled so out-of-range handles fall back to slot 0 (`WHITE`).
pub(super) struct TextureSlotTable {
    /// The GPU buffer and how many `u32` entries it holds.
    table: Option<(GpuBuffer, usize)>,
    /// CPU mirror indexed by monotonic handle.
    entries: Vec<u32>,
    /// Per-handle dirty flag deduplicating `dirty_handles`.
    dirty: Vec<bool>,
    /// Monotonic handles waiting to be written to the GPU buffer.
    dirty_handles: Vec<u32>,
    /// Reusable byte offsets for [`Frame::write_buffer_pieces`].
    offsets: Vec<u64>,
    /// Reusable packed bytes for [`Frame::write_buffer`] / [`Frame::write_buffer_pieces`].
    bytes: Vec<u8>,
    /// Whether the entire buffer must be written (before first write or after buffer growth).
    write_all: bool,
    /// Whether the current GPU buffer has been bound on set 0, binding 3.
    bound: bool,
}

impl TextureSlotTable {
    /// The fewest handle entries a table holds.
    const LEAST: usize = 64;

    /// Initializes the table with handle `0` (`Texture::WHITE`) mapped to slot `0`.
    pub(super) fn new() -> Self {
        Self {
            table: None,
            entries: vec![0],
            dirty: vec![false],
            dirty_handles: Vec::new(),
            offsets: Vec::new(),
            bytes: Vec::new(),
            write_all: true,
            bound: false,
        }
    }

    /// Maps monotonic `handle` to physical bindless `slot`.
    pub(super) fn set(&mut self, handle: u32, slot: u32) {
        let at = handle as usize;
        if self.entries.len() <= at {
            let old_len = self.entries.len();
            self.entries.resize(at + 1, 0);
            self.dirty.resize(at + 1, false);
            for gap in old_len..at {
                self.dirty[gap] = true;
                self.dirty_handles.push(gap as u32);
            }
            self.entries[at] = slot;
            self.dirty[at] = true;
            self.dirty_handles.push(handle);
            return;
        }
        if self.entries[at] != slot {
            self.entries[at] = slot;
            if !self.dirty[at] {
                self.dirty[at] = true;
                self.dirty_handles.push(handle);
            }
        }
    }

    /// Writes dirty handle entries (or the whole zero-padded table after creation/growth) and
    /// updates binding 3 when the underlying buffer changes.
    pub(super) fn write(&mut self, device: &Arc<Device>, frame: &mut Frame<'_>) -> Result<()> {
        if self.dirty_handles.is_empty() && !self.write_all && self.bound {
            return Ok(());
        }
        let size = size_of::<u32>();
        let len = self.entries.len().max(1);
        if self.table.as_ref().is_none_or(|&(_, room)| room < len) {
            let room = len.next_power_of_two().max(Self::LEAST);
            let mut table = GpuBuffer::new(device, (room * size) as u64, "texture slots")?;
            self.bytes.clear();
            self.bytes
                .extend_from_slice(bytemuck::cast_slice(&self.entries));
            self.bytes.resize(room * size, 0);
            frame.write_buffer(&mut table, 0, &self.bytes)?;
            frame.set_texture_slots(&table);
            // Replace only after upload and binding succeed so an upload failure keeps any
            // previously bound buffer live and untouched. The old buffer retires until the GPU is
            // done with the frames reading it.
            self.table = Some((table, room));
            self.bound = true;
            self.write_all = false;
        } else {
            let (table, room) = self.table.as_mut().expect("exists with enough room");
            if self.write_all {
                self.bytes.clear();
                self.bytes
                    .extend_from_slice(bytemuck::cast_slice(&self.entries));
                self.bytes.resize(*room * size, 0);
                frame.write_buffer(table, 0, &self.bytes)?;
            } else if !self.dirty_handles.is_empty() {
                self.offsets.clear();
                self.bytes.clear();
                for &handle in &self.dirty_handles {
                    self.offsets.push((handle as usize * size) as u64);
                    self.bytes
                        .extend_from_slice(&self.entries[handle as usize].to_ne_bytes());
                }
                frame.write_buffer_pieces(table, size as u64, &self.offsets, &self.bytes)?;
            }
            if !self.bound {
                frame.set_texture_slots(table);
                self.bound = true;
            }
            self.write_all = false;
        }
        for handle in self.dirty_handles.drain(..) {
            self.dirty[handle as usize] = false;
        }
        Ok(())
    }
}

/// Shown until images arrive.
///
/// - White for colors (sprites show their tint) and metallic-roughness maps (materials show their
///   factors).
/// - Zeros for data (text draws nothing).
/// - A flat normal for normal maps.
///
/// They are written in the first frame.
pub(super) struct StandIns {
    white: GpuTexture,
    zeros: GpuTexture,
    flat: GpuTexture,
    written: bool,
}

impl StandIns {
    pub(super) fn new(device: &Arc<Device>) -> Result<Self> {
        let white = TextureFormat::Rgba8Srgb;
        let data = TextureFormat::Rgba8Unorm;
        Ok(Self {
            white: GpuTexture::new(device, 1, 1, white, false, "white stand-in")?,
            zeros: GpuTexture::new(device, 1, 1, data, false, "zero stand-in")?,
            flat: GpuTexture::new(device, 1, 1, data, false, "flat normal stand-in")?,
            written: false,
        })
    }

    fn of(&self, kind: texture::Kind) -> &GpuTexture {
        match kind {
            texture::Kind::Color | texture::Kind::Map(Map::MetallicRoughness) => &self.white,
            texture::Kind::Data => &self.zeros,
            texture::Kind::Map(Map::Normal) => &self.flat,
        }
    }

    fn write(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        if self.written {
            return Ok(());
        }
        frame.write_texture(&mut self.white, [0, 0], [1, 1], &[255; 4])?;
        frame.write_texture(&mut self.zeros, [0, 0], [1, 1], &[0; 4])?;
        // X and Y of 0. 128 is as near to 0 as a byte holds.
        frame.write_texture(&mut self.flat, [0, 0], [1, 1], &[128, 128, 255, 255])?;
        self.written = true;
        Ok(())
    }
}

/// The materials table, mapped from monotonic handles to reusable rows in GPU memory.
///
/// Row 0 holds the immutable default material once any material exists, serving removed or missing
/// handles. Live materials occupy rows `1..`; removed rows return to the free list once the GPU
/// finishes the last frame that could read them.
#[derive(Default)]
pub(super) struct MaterialTable {
    /// The table, and how many materials it holds.
    pub(super) table: Option<(GpuBuffer, usize)>,
    /// CPU mirror of GPU rows: row 0 is the default material once populated, live entries at `1..`.
    pub(super) entries: Vec<model::Entry>,
    /// By monotonic material handle: its live GPU row (`>= 1`), or `None` if removed.
    handle_to_row: Vec<Option<u32>>,
    /// `(last_used_frame, row)` retired on removal until the GPU passes `last_used_frame`.
    pending_free: VecDeque<(u64, u32)>,
    /// Reusable GPU rows (`>= 1`) whose last-using frame has finished.
    free: Vec<u32>,
    /// Per-row dirty flag deduplicating `dirty_rows`.
    dirty: Vec<bool>,
    /// Rows waiting to be written to the GPU table.
    dirty_rows: Vec<u32>,
    /// Reusable byte offsets for [`Frame::write_buffer_pieces`].
    offsets: Vec<u64>,
    /// Reusable packed entry bytes for [`Frame::write_buffer_pieces`].
    bytes: Vec<u8>,
    /// Whether the entire table must be written (after buffer creation or growth).
    write_all: bool,
}

impl MaterialTable {
    /// The fewest materials a table holds.
    const LEAST: usize = 64;

    /// Returns the GPU table row for `handle`, or row 0 (the default material) if removed or
    /// missing.
    pub(super) fn row(&self, handle: u32) -> u32 {
        self.handle_to_row
            .get(handle as usize)
            .and_then(|&row| row)
            .unwrap_or(0)
    }

    /// Returns the live material entry for `handle`, or `None` if removed or missing.
    pub(super) fn entry(&self, handle: u32) -> Option<&model::Entry> {
        let row = (*self.handle_to_row.get(handle as usize)?)?;
        self.entries.get(row as usize)
    }

    /// Moves retired rows whose last-using frame has finished (`<= finished`) onto the free list.
    pub(super) fn reclaim(&mut self, finished: u64) {
        while let Some(&(last_used, row)) = self.pending_free.front() {
            if last_used > finished {
                break;
            }
            self.pending_free.pop_front();
            debug_assert!(row > 0, "row 0 is reserved for the default material");
            self.free.push(row);
        }
    }

    fn mark_dirty(&mut self, row: u32) {
        let at = row as usize;
        if self.dirty.len() <= at {
            self.dirty.resize(at + 1, false);
        }
        if !self.dirty[at] {
            self.dirty[at] = true;
            self.dirty_rows.push(row);
        }
    }

    /// Applies `changes` for frame `frame_number`, recording removed live handles into
    /// `removed_handles`.
    pub(super) fn apply(
        &mut self,
        changes: &mut Vec<model::Change>,
        frame_number: u64,
        removed_handles: &mut Vec<u32>,
    ) {
        removed_handles.clear();
        if changes.is_empty() {
            return;
        }
        for change in changes.drain(..) {
            match change {
                model::Change::Set(index, entry) => {
                    let at = index as usize;
                    if self.handle_to_row.len() <= at {
                        self.handle_to_row.resize(at + 1, None);
                    }
                    if let Some(row) = self.handle_to_row[at] {
                        self.entries[row as usize] = entry;
                        self.mark_dirty(row);
                    } else {
                        if self.entries.is_empty() {
                            self.entries
                                .push(model::Entry::new(&model::Material::default()));
                            self.dirty.push(true);
                            self.dirty_rows.push(0);
                        }
                        let row = if let Some(row) = self.free.pop() {
                            self.entries[row as usize] = entry;
                            row
                        } else {
                            let row = u32::try_from(self.entries.len())
                                .expect("fewer than 2^32 materials");
                            self.entries.push(entry);
                            self.dirty.push(false);
                            row
                        };
                        self.handle_to_row[at] = Some(row);
                        self.mark_dirty(row);
                    }
                }
                model::Change::Removed(index) => {
                    let at = index as usize;
                    if self.handle_to_row.len() <= at {
                        self.handle_to_row.resize(at + 1, None);
                    }
                    if let Some(row) = self.handle_to_row[at].take() {
                        debug_assert!(row > 0, "row 0 is reserved for the default material");
                        self.pending_free
                            .push_back((frame_number.saturating_sub(1), row));
                        removed_handles.push(index);
                    }
                }
            }
        }
    }

    /// Writes dirty rows (or the whole table after growth) to the GPU, clearing dirty flags only
    /// after the write succeeds.
    pub(super) fn write(&mut self, device: &Arc<Device>, frame: &mut Frame<'_>) -> Result<()> {
        if self.dirty_rows.is_empty() && !self.write_all {
            return Ok(());
        }
        if self.entries.is_empty() {
            self.dirty_rows.clear();
            self.write_all = false;
            return Ok(());
        }
        let size = size_of::<model::Entry>();
        let len = self.entries.len();
        if self.table.as_ref().is_none_or(|&(_, room)| room < len) {
            let room = len.next_power_of_two().max(Self::LEAST);
            // The old table retires until the GPU is done with the frames reading it.
            let table = GpuBuffer::new(device, (room * size) as u64, "materials")?;
            self.table = Some((table, room));
            self.write_all = true;
        }
        let (table, _) = self.table.as_mut().expect("just made");
        if self.write_all {
            let bytes = bytemuck::cast_slice(&self.entries);
            frame.write_buffer(table, 0, bytes)?;
        } else {
            self.offsets.clear();
            self.bytes.clear();
            for &row in &self.dirty_rows {
                self.offsets.push((row as usize * size) as u64);
                self.bytes
                    .extend_from_slice(bytemuck::bytes_of(&self.entries[row as usize]));
            }
            frame.write_buffer_pieces(table, size as u64, &self.offsets, &self.bytes)?;
        }
        for row in self.dirty_rows.drain(..) {
            self.dirty[row as usize] = false;
        }
        self.write_all = false;
        Ok(())
    }

    /// Shaders read the materials through it. 0 before any is added.
    fn address(&self) -> u64 {
        self.table.as_ref().map_or(0, |(table, _)| table.address())
    }
}

/// Every mesh's meshlet bounds, as one GPU table at one address.
///
/// It has one address because `shaders/meshlets.slang` takes addresses from push constants. It is
/// written in the frame's commands before its passes. Removed or replaced meshes retire their
/// ranges until the GPU finishes the last frame that could read them, after which ranges coalesce
/// in a sorted free list and are reused by best-fit allocation (or truncated at the tail).
#[derive(Default)]
pub(super) struct MeshletTable {
    /// The table, and how many entries it has room for.
    pub(super) table: Option<(GpuBuffer, usize)>,
    pub(super) entries: Vec<MeshletBounds>,
    /// `(last_used_frame, first, count)` retired ranges waiting for GPU completion.
    pending_free: VecDeque<(u64, u32, u32)>,
    /// Coalesced sorted non-touching `(first, count)` free ranges.
    free: Vec<(u32, u32)>,
    /// Dirty entry ranges waiting to be uploaded to the GPU buffer.
    dirty: Vec<Range<usize>>,
    /// Whether the entire table must be uploaded (after buffer creation or growth).
    write_all: bool,
}

impl MeshletTable {
    /// The fewest entries a table holds.
    const LEAST: usize = 1024;

    /// Reclaims retired ranges whose last-using frame has finished (`<= finished`), coalescing
    /// neighbors and truncating any trailing free range off `entries`.
    pub(super) fn reclaim(&mut self, finished: u64) {
        while let Some(&(last_used, first, count)) = self.pending_free.front() {
            if last_used > finished {
                break;
            }
            self.pending_free.pop_front();
            let end = first + count;
            let pos = self.free.partition_point(|&(start, _)| start < first);
            debug_assert!(pos == 0 || self.free[pos - 1].0 + self.free[pos - 1].1 <= first);
            debug_assert!(pos == self.free.len() || end <= self.free[pos].0);
            let merge_left = pos > 0 && self.free[pos - 1].0 + self.free[pos - 1].1 == first;
            let merge_right = pos < self.free.len() && end == self.free[pos].0;
            match (merge_left, merge_right) {
                (true, true) => {
                    let right_count = self.free.remove(pos).1;
                    self.free[pos - 1].1 += count + right_count;
                }
                (true, false) => {
                    self.free[pos - 1].1 += count;
                }
                (false, true) => {
                    self.free[pos].0 = first;
                    self.free[pos].1 += count;
                }
                (false, false) => {
                    self.free.insert(pos, (first, count));
                }
            }
        }
        if let Some(&(first, count)) = self.free.last()
            && first + count == self.entries.len() as u32
        {
            self.free.pop();
            self.entries.truncate(first as usize);
        }
    }

    /// Defers freeing `[first, first + count)` until the GPU finishes frame `frame - 1`.
    pub(super) fn retire(&mut self, first: u32, count: u32, frame: u64) {
        if count > 0 {
            self.pending_free
                .push_back((frame.saturating_sub(1), first, count));
        }
    }

    /// Adds a mesh's meshlets' `bounds` using best-fit free-range reuse or append. Returns where
    /// they start.
    fn add(&mut self, bounds: &[MeshletBounds]) -> u32 {
        if bounds.is_empty() {
            return 0;
        }
        let need = u32::try_from(bounds.len()).expect("fewer than 2^32 meshlets");
        let best = self
            .free
            .iter()
            .enumerate()
            .filter(|&(_, &(_, count))| count >= need)
            .min_by_key(|&(_, &(first, count))| (count, first))
            .map(|(i, _)| i);
        let first = if let Some(i) = best {
            let (start, count) = self.free[i];
            if count == need {
                self.free.remove(i);
            } else {
                self.free[i] = (start + need, count - need);
            }
            let at = start as usize;
            self.entries[at..at + bounds.len()].copy_from_slice(bounds);
            start
        } else {
            let start = u32::try_from(self.entries.len()).expect("fewer than 2^32 meshlets");
            self.entries.extend_from_slice(bounds);
            let _ = u32::try_from(self.entries.len()).expect("fewer than 2^32 meshlets");
            start
        };
        let start = first as usize;
        self.dirty.push(start..start + bounds.len());
        first
    }

    /// Clamps `dirty` ranges to `self.entries.len()`, sorts them, and merges overlapping or
    /// adjacent ranges in place.
    fn merge_dirty(&mut self) {
        let len = self.entries.len();
        self.dirty.retain_mut(|range| {
            range.start = range.start.min(len);
            range.end = range.end.min(len);
            range.start < range.end
        });
        if self.dirty.len() <= 1 {
            return;
        }
        self.dirty.sort_unstable_by_key(|range| range.start);
        let mut write = 0;
        for read in 1..self.dirty.len() {
            let next = self.dirty[read].clone();
            if next.start <= self.dirty[write].end {
                self.dirty[write].end = self.dirty[write].end.max(next.end);
            } else {
                write += 1;
                self.dirty[write] = next;
            }
        }
        self.dirty.truncate(write + 1);
    }

    /// Writes dirty ranges (or all entries after growth) into the table, clearing dirty state only
    /// after all writes succeed.
    fn write(&mut self, device: &Arc<Device>, frame: &mut Frame<'_>) -> Result<()> {
        if self.dirty.is_empty() && !self.write_all {
            return Ok(());
        }
        if self.entries.is_empty() {
            self.dirty.clear();
            self.write_all = false;
            return Ok(());
        }
        let size = size_of::<MeshletBounds>();
        let len = self.entries.len();
        if self.table.as_ref().is_none_or(|&(_, room)| room < len) {
            let room = len.next_power_of_two().max(Self::LEAST);
            let table = GpuBuffer::new(device, (room * size) as u64, "meshlet bounds")?;
            self.table = Some((table, room));
            self.write_all = true;
        }
        if self.write_all {
            let (table, _) = self.table.as_mut().expect("just made");
            let bytes = bytemuck::cast_slice(&self.entries);
            frame.write_buffer(table, 0, bytes)?;
        } else {
            self.merge_dirty();
            let (table, _) = self.table.as_mut().expect("just made");
            for range in &self.dirty {
                let bytes = bytemuck::cast_slice(&self.entries[range.clone()]);
                frame.write_buffer(table, (range.start * size) as u64, bytes)?;
            }
        }
        self.dirty.clear();
        self.write_all = false;
        Ok(())
    }

    /// 0 before any meshlet is added.
    pub(super) fn address(&self) -> u64 {
        self.table.as_ref().map_or(0, |(table, _)| table.address())
    }
}

/// Where a mesh's meshlets are in the [`MeshletTable`], and each level's.
pub(crate) struct PlacedMeshlets {
    pub(crate) first: u32,
    /// Each level's first meshlet among the mesh's, and count.
    pub(crate) levels: Vec<[u32; 2]>,
    /// The most meshlets a level has.
    pub(crate) most: u32,
    /// The most triangle indices a level has across its meshlets.
    pub(crate) most_indices: u32,
}

/// An asset streaming to the GPU.
pub(super) struct Item {
    index: u32,
    name: String,
    /// Its bytes on the GPU, which the parts copy.
    total: u64,
    /// Whether it has warned that it waits for GPU memory.
    warned: bool,
    queued: Instant,
    asset: Asset,
}

enum Asset {
    Mesh {
        /// Kept until the last part is copied.
        vertices: Vec<u8>,
        indices: Vec<u32>,
        /// Its vertices' bytes, the first of `total`. Its indices are the rest.
        vertex_bytes: u64,
        vertex_size: usize,
        lods: Lods,
        meshlets: Option<MeshletParts>,
        skinned: Option<u32>,
        positions: Option<Box<Positions>>,
        /// What the path tracer builds its hierarchy from, if the pass keeps them.
        source: Option<Box<Source>>,
        /// Once there's room. Boxed to keep the queue's items small.
        buffers: Option<Box<(GpuBuffer, GpuBuffer)>>,
    },
    Texture {
        size: [u32; 2],
        texels: Texels,
        /// Kept until the last part is copied. The mip levels are added once its image is made.
        pixels: Vec<u8>,
        /// Whether its image is made, once there's room.
        made: bool,
    },
}

impl Item {
    fn is(&self, kind: Kind, index: u32) -> bool {
        let is_mesh = matches!(self.asset, Asset::Mesh { .. });
        self.index == index && is_mesh == (kind == Kind::Mesh)
    }

    /// Whether its buffers or image are made: it's copying, or copied and waiting to be drawable.
    fn made(&self) -> bool {
        match &self.asset {
            Asset::Mesh { buffers, .. } => buffers.is_some(),
            Asset::Texture { made, .. } => *made,
        }
    }

    /// Logs that it is drawable: `renderer.mesh_streamed` or `renderer.texture_streamed`.
    ///
    /// It logs at debug, because there may be many. It logs its bytes on the GPU and the time since
    /// queued. That time covers waiting, copying, and making a texture's levels if its loader
    /// didn't.
    fn streamed(&self) {
        let ms = gg_core::log::millis(self.queued.elapsed());
        match &self.asset {
            Asset::Mesh { .. } => debug!(
                code = codes::RENDERER_MESH_STREAMED.as_str(),
                mesh = &*self.name,
                bytes = self.total,
                ms,
                "Mesh streamed"
            ),
            Asset::Texture { size, .. } => debug!(
                code = codes::RENDERER_TEXTURE_STREAMED.as_str(),
                texture = &*self.name,
                ?size,
                bytes = self.total,
                ms,
                "Texture streamed"
            ),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Mesh,
    Texture,
}

/// Where advancing a queued asset left it ([`MeshPass::advance`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Advanced {
    /// It waits for room or for parts.
    Waits,
    /// It's drawable, and so done.
    Drawable,
    /// It's refused for good ([`too_large`]), and so done.
    Refused,
}

/// Unfinished transfer submissions at a frame's start past which it copies nothing
/// ([`Frame::uploads_behind`]).
///
/// With two frames in flight, a copy engine that keeps up leaves at most one. Two means it's
/// behind (a slow link, contention). Holding off bounds what's in flight to two frames' parts,
/// staging and command buffers, plus the frame recording, at any frame rate.
const MAX_UPLOADS_BEHIND: u64 = 2;

/// The bytes a frame may copy of `budget` with `behind` copies unfinished.
///
/// None at [`MAX_UPLOADS_BEHIND`]. Then the frame neither copies nor makes buffers or images, but
/// takes what's drawable.
pub(super) fn budget_behind(behind: u64, budget: u64) -> u64 {
    if behind >= MAX_UPLOADS_BEHIND {
        0
    } else {
        budget
    }
}

/// Whether an asset of `bytes` would take GPU memory `usage` past `budget`.
pub(super) fn exceeds(usage: u64, budget: u64, bytes: u64) -> bool {
    usage.saturating_add(bytes) > budget
}

/// Whether an asset of `bytes` waits for GPU memory.
///
/// It waits while it would take `usage` past `budget`, unless nothing is `copying`. Then it goes
/// ahead alone. So a game starts, an asset at a time, on a GPU already past budget from other
/// processes.
pub(super) fn waits(usage: u64, budget: u64, bytes: u64, copying: bool) -> bool {
    exceeds(usage, budget, bytes) && copying
}

/// Whether asset `name`, of `bytes`, waits for GPU memory, as [`waits`] decides from `device`'s
/// report.
///
/// Warns the first time it's past the budget, whether it waits or goes ahead. `warned` keeps
/// whether it has warned.
fn waits_for_room(
    device: &Device,
    name: &str,
    bytes: u64,
    copying: bool,
    warned: &mut bool,
) -> bool {
    let MemoryBudget { usage, budget, .. } = device.memory_budget();
    if !exceeds(usage, budget, bytes) {
        return false;
    }
    let waits = waits(usage, budget, bytes, copying);
    if !*warned {
        let goes = if waits {
            "waits for room, until removals make some or nothing else is being copied"
        } else {
            "goes ahead alone, as nothing else is being copied"
        };
        warn!(
            code = codes::RENDERER_OVER_BUDGET.as_str(),
            asset = name,
            bytes,
            usage,
            budget,
            "{name:?}'s {bytes} bytes would take the {usage} in use in the GPU's memory past the \
             budget of {budget}: it {goes}"
        );
        *warned = true;
    }
    waits
}

/// Whether making a buffer or image failed for want of memory.
///
/// [`room_for`] waits this out rather than ending the renderer, because its budget gate is an
/// estimate.
fn out_of_memory(error: &Error) -> bool {
    error.code() == gg_gpu::codes::GPU_OUT_OF_MEMORY
}

/// Whether mesh `name`'s buffers, of `bytes` together, failed with `error` because one would pass
/// the device's buffer limit. Then it warns `renderer.mesh_too_large`.
///
/// The limit never changes, so such a mesh is refused for good rather than tried again each frame.
/// A mesh it replaces draws on.
pub(super) fn too_large(error: &Error, name: &str, bytes: u64) -> bool {
    let refused = error.code() == gg_gpu::codes::GPU_BUFFER_TOO_LARGE;
    if refused {
        warn!(
            code = codes::RENDERER_MESH_TOO_LARGE.as_str(),
            mesh = name,
            bytes,
            "Mesh {name:?} of {bytes} bytes never draws: {error:#}"
        );
    }
    refused
}

/// What `made` gave: asset `name`'s buffers or image of `bytes`.
///
/// `None` if GPU memory had no room. Then it warns once, keeping that it warned in `warned`, and
/// leaves the asset to retry as room comes. Any other error passes as is.
pub(super) fn room_for<T>(
    made: Result<T>,
    name: &str,
    bytes: u64,
    warned: &mut bool,
) -> Result<Option<T>> {
    match made {
        Ok(made) => Ok(Some(made)),
        Err(error) if out_of_memory(&error) => {
            if !*warned {
                warn!(
                    code = codes::RENDERER_OUT_OF_MEMORY.as_str(),
                    asset = name,
                    bytes,
                    "{name:?}'s {bytes} bytes don't fit the GPU's memory: {error:#}; it waits, \
                     and is tried again as room comes"
                );
                *warned = true;
            }
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Mesh `name`'s buffers: `vertex_bytes` of vertices and `index_bytes` of indices.
fn mesh_buffers(
    device: &Arc<Device>,
    name: &str,
    vertex_bytes: u64,
    index_bytes: u64,
) -> Result<(GpuBuffer, GpuBuffer)> {
    let vertices = GpuBuffer::new(device, vertex_bytes, &format!("{name} vertices"))?;
    // If the indices don't fit, the vertices' buffer retires with the error.
    let indices = GpuBuffer::new(device, index_bytes, &format!("{name} indices"))?;
    Ok((vertices, indices))
}

impl MeshPass {
    /// Takes `uploads`' changes to meshes, textures and materials, and streams the queue, before
    /// the frame's passes.
    ///
    /// - It writes materials and the scene's changes to their tables, and GGX's tables in the first
    ///   frame.
    /// - Assets queue in order. Each frame copies parts, within the frame's budget.
    /// - An asset's buffers or image are made in its turn if memory has room ([`waits`],
    ///   [`room_for`]). Else it waits, warning once, while later ones go on. A mesh whose buffer
    ///   would pass the device's limit leaves the queue undrawn ([`too_large`]).
    /// - A frame whose transfer queue is behind copies nothing ([`budget_behind`]).
    /// - Until an asset is there, its slot shows a stand-in. A replaced asset's slot shows its old
    ///   data.
    /// - Removals take effect this frame, dropping what was queued.
    ///
    /// # Panics
    ///
    /// - If they come from another `Meshes` or `Textures` than earlier ones.
    pub(crate) fn upload(&mut self, frame: &mut Frame<'_>, uploads: &mut Uploads) -> Result<()> {
        let _zone = gg_core::zone!();
        let finished = frame.finished();
        let frame_number = frame.number();
        self.meshlet_table.reclaim(finished);
        self.materials.reclaim(finished);
        let changes = !(uploads.meshes.is_empty()
            && uploads.textures.is_empty()
            && uploads.materials.is_empty());
        self.stand_ins.write(frame)?;
        for change in uploads.meshes.drain(..) {
            self.mesh_changed(change, frame_number);
        }
        let mut done = 0;
        let mut texture_error = None;
        for change in &mut uploads.textures {
            if let Err(error) = self.texture_changed(frame, change) {
                texture_error = Some(error);
                break;
            }
            done += 1;
        }
        uploads.textures.drain(..done);
        if let Some(error) = texture_error {
            return Err(error);
        }
        self.texture_slots.write(&self.device, frame)?;
        self.write_textures(frame, uploads)?;
        self.materials.apply(
            &mut uploads.materials,
            frame_number,
            &mut self.removed_materials,
        );
        if !self.removed_materials.is_empty() {
            self.removed_materials.sort_unstable();
            let shaders = &self.shaders;
            self.scene.remap_removed_materials(
                |shader| {
                    shaders
                        .get(shader as usize)
                        .and_then(|s| s.as_ref())
                        .is_some_and(|s| s.model)
                },
                &self.removed_materials,
            );
        }
        self.materials.write(&self.device, frame)?;
        self.coat.write(frame)?;
        let shaders = &self.shaders;
        let materials = &self.materials;
        let is_model = |shader: u32| {
            shaders
                .get(shader as usize)
                .and_then(|s| s.as_ref())
                .is_some_and(|s| s.model)
        };
        self.scene.write(&self.device, frame, |shader, word0| {
            if is_model(shader) {
                materials.row(word0)
            } else {
                word0
            }
        })?;
        self.kept_sprites.apply(&mut uploads.kept_sprites);
        self.kept_sprites.write(&self.device, frame)?;
        let queued = self.streaming.len();
        self.stream(frame)?;
        // What's drawable leaves the queue.
        self.uploaded = changes || self.streaming.len() < queued;
        self.changes += u64::from(self.uploaded);
        // The meshlets of meshes that became drawable.
        self.meshlet_table.write(&self.device, frame)
    }

    /// Makes the scene's GPU tables anew where its slots or order outgrew them, before the frame
    /// begins. A table that fails to be made stays as it was, and one made waits beside the old
    /// until a frame begins.
    pub(crate) fn grow_scene(&mut self) -> Result<()> {
        self.scene.grow(&self.device)
    }

    /// The most bytes [`MeshPass::upload`] takes of the frame's arena for what the world can
    /// grow: the scene's changes and `uploads`' texture writes.
    pub(crate) fn upload_bytes(&self, uploads: &Uploads) -> u64 {
        let writes = uploads.write_bytes.len() + 16 * uploads.writes.len();
        self.scene.pending_bytes() + writes as u64
    }

    /// The materials table's address, which the frame's data carries. 0 before any is added.
    pub(crate) fn materials_address(&self) -> u64 {
        self.materials.address()
    }

    /// GGX's tables' address, which the frame's data and the path tracer carry.
    pub(crate) fn coat_address(&self) -> u64 {
        self.coat.address()
    }

    /// Queues what was added, or removes a mesh.
    fn mesh_changed(&mut self, change: Change, frame_number: u64) {
        let added = match change {
            Change::Added(added) => added,
            Change::Removed(index) => {
                let held = self.meshes.get_mut(index as usize);
                let held = held.expect("a renderer draws the meshes of one `Meshes`");
                // The buffers and meshlets retire until the GPU is done with the frames drawing
                // them.
                if let Held::Ready(old) = std::mem::replace(held, Held::Removed)
                    && let Some(placed) = old.meshlets
                {
                    self.meshlet_table
                        .retire(placed.first, old.meshlet_count, frame_number);
                }
                self.streaming.retain(|item| !item.is(Kind::Mesh, index));
                return;
            }
        };
        let index = added.index as usize;
        // A replaced mesh is one the pass has. Any other mesh is its `Meshes`' next.
        let follows = if added.replacement {
            index < self.meshes.len()
        } else {
            index == self.meshes.len()
        };
        assert!(follows, "a renderer draws the meshes of one `Meshes`");
        if !added.replacement {
            self.meshes.push(Held::Waiting);
        }
        debug_assert!(
            !matches!(self.meshes[index], Held::Removed),
            "its `Meshes` drops a removed mesh's replacement"
        );
        // It replaces any of the mesh still queued. That item's buffers go with it.
        self.streaming
            .retain(|item| !item.is(Kind::Mesh, added.index));
        let vertex_bytes = added.vertices.len() as u64;
        let total = vertex_bytes + (added.indices.len() * size_of::<u32>()) as u64;
        // Taken now, while the pass has the mesh's bytes: they go once the GPU has them.
        let source = (added.positions.as_deref())
            .filter(|_| self.keeps_sources && added.skinned.is_none())
            .and_then(|positions| {
                let level = added.lods.levels.first()?;
                let indices = &added.indices[level.start as usize..][..level.count as usize];
                Some(Box::new(Source::new(
                    &added.vertices,
                    positions.count,
                    indices,
                )))
            });
        self.streaming.push_back(Item {
            index: added.index,
            name: added.name,
            total,
            warned: false,
            queued: Instant::now(),
            asset: Asset::Mesh {
                vertices: added.vertices,
                indices: added.indices,
                vertex_bytes,
                vertex_size: added.vertex_size,
                lods: added.lods,
                meshlets: added.meshlets,
                skinned: added.skinned,
                positions: added.positions,
                source,
                buffers: None,
            },
        });
    }

    /// Writes `uploads`' writes into their written textures, each run of one texture's writes in
    /// one copy. A removed texture's are dropped.
    fn write_textures(&mut self, frame: &mut Frame<'_>, uploads: &mut Uploads) -> Result<()> {
        if uploads.writes.is_empty() {
            return Ok(());
        }
        let _zone = gg_core::zone!();
        let (writes, bytes) = (&uploads.writes, &uploads.write_bytes);
        let mut first = 0;
        while first < writes.len() {
            let index = writes[first].index;
            let end = (writes[first..].iter())
                .position(|write| write.index != index)
                .map_or(writes.len(), |run| first + run);
            let run = &writes[first..end];
            first = end;
            let slot = self.textures.get_mut(index as usize);
            let slot = slot.expect("a renderer samples the textures of one `Textures`");
            if slot.removed {
                continue;
            }
            let texture = slot
                .texture
                .as_mut()
                .expect("live texture holds its GPU slot");
            // A written texture reserved gets its image with its first write, which counts it.
            if let Some((size, format)) = slot.unmade.take() {
                frame.show_cleared(texture, size, format)?;
            }
            self.regions.clear();
            (self.regions).extend(run.iter().map(|write| (write.origin, write.size)));
            // A run's pixels follow each other, as its `Textures` wrote them.
            let start = run[0].start;
            let pixels = &bytes[start..][..run.iter().map(texture::Write::bytes).sum::<usize>()];
            frame.write_texture_regions(texture, &self.regions, pixels)?;
            slot.shown += 1;
        }
        uploads.writes.clear();
        uploads.write_bytes.clear();
        Ok(())
    }

    /// Makes a slot's texture, queues an image, or removes a texture.
    ///
    /// Performs every fallible GPU operation before committing mutations to `self.textures`,
    /// `self.texture_slots`, or `change` so a failure leaves the failed change intact for retry
    /// and keeps `self.textures.len()` synchronized with `Textures`.
    fn texture_changed(
        &mut self,
        frame: &mut Frame<'_>,
        change: &mut texture::Change,
    ) -> Result<()> {
        let Self {
            device,
            textures,
            free_gpu_textures,
            next_placed_slot,
            texture_slots,
            stand_ins,
            streaming,
            ..
        } = self;
        match change {
            texture::Change::Reserved {
                index,
                name,
                kind,
                written,
            } => {
                let (index, kind, written) = (*index, *kind, *written);
                assert_eq!(
                    index as usize,
                    textures.len(),
                    "a renderer samples the textures of one `Textures`"
                );
                let texture = if let Some(mut recycled) = free_gpu_textures.pop() {
                    recycled.set_name(name);
                    frame.hide_texture(&mut recycled, stand_ins.of(kind));
                    recycled
                } else {
                    let placed =
                        GpuTexture::placed(device, *next_placed_slot, stand_ins.of(kind), name)?;
                    *next_placed_slot += 1;
                    placed
                };
                texture_slots.set(index, texture.index());
                let format = match kind {
                    texture::Kind::Data => Texels::Data,
                    _ => Texels::Color(texture::Mipmaps::None),
                };
                textures.push(TextureSlot {
                    texture: Some(texture),
                    kind,
                    removed: false,
                    shown: 0,
                    unmade: written.map(|size| (size, format.format())),
                });
            }
            texture::Change::Image(added) => {
                let slot = textures.get_mut(added.index as usize);
                let slot = slot.expect("a renderer samples the textures of one `Textures`");
                debug_assert!(
                    !slot.removed,
                    "its `Textures` drops a removed texture's images"
                );
                // It replaces any of the texture's image still queued. If made, that image retires
                // with what was copied in.
                streaming.retain(|item| !item.is(Kind::Texture, added.index));
                slot.texture
                    .as_mut()
                    .expect("live texture holds its GPU slot")
                    .discard();
                let (format, mipmapped) = (added.texels.format(), added.texels.mipmapped());
                streaming.push_back(Item {
                    index: added.index,
                    name: std::mem::take(&mut added.name),
                    total: format.bytes(added.size, mipmapped),
                    warned: false,
                    queued: Instant::now(),
                    asset: Asset::Texture {
                        size: added.size,
                        texels: added.texels,
                        pixels: std::mem::take(&mut added.pixels),
                        made: false,
                    },
                });
            }
            texture::Change::Written(added) => {
                assert_eq!(
                    added.index as usize,
                    textures.len(),
                    "a renderer samples the textures of one `Textures`"
                );
                let format = added.texels.format();
                let kind = added.texels.kind();
                let texture = if let Some(mut recycled) = free_gpu_textures.pop() {
                    recycled.set_name(&added.name);
                    if let Err(error) =
                        frame.replace_written(&mut recycled, added.size, format, &added.pixels)
                    {
                        free_gpu_textures.push(recycled);
                        return Err(error);
                    }
                    recycled
                } else {
                    let mut placed = GpuTexture::placed_with_image(
                        device,
                        *next_placed_slot,
                        added.size,
                        format,
                        &added.name,
                    )?;
                    // Before any pass samples it, so it's never seen undefined.
                    if let Err(error) =
                        frame.write_texture(&mut placed, [0, 0], added.size, &added.pixels)
                    {
                        // The placed slot is already reserved in `Bindless`, so keep it hidden on
                        // the free list and advance `*next_placed_slot` rather than retiring and
                        // colliding on retry.
                        *next_placed_slot += 1;
                        frame.hide_texture(&mut placed, stand_ins.of(kind));
                        free_gpu_textures.push(placed);
                        return Err(error);
                    }
                    *next_placed_slot += 1;
                    placed
                };
                texture_slots.set(added.index, texture.index());
                textures.push(TextureSlot {
                    texture: Some(texture),
                    kind,
                    removed: false,
                    shown: 1,
                    unmade: None,
                });
            }
            texture::Change::Removed(index) => {
                let index = *index;
                let slot = textures.get_mut(index as usize);
                let slot = slot.expect("a renderer samples the textures of one `Textures`");
                debug_assert!(!slot.removed, "its `Textures` removes a texture once");
                streaming.retain(|item| !item.is(Kind::Texture, index));
                let mut texture = slot
                    .texture
                    .take()
                    .expect("live texture holds its GPU slot");
                let stand_in = stand_ins.of(slot.kind);
                frame.hide_texture(&mut texture, stand_in);
                free_gpu_textures.push(texture);
                texture_slots.set(index, stand_in.index());
                slot.removed = true;
                slot.shown += 1;
            }
        }
        Ok(())
    }

    /// Copies the queue's next parts in order within the frame's budget, and moves what's drawable
    /// into place. It copies none if the transfer queue is behind.
    fn stream(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        if self.streaming.is_empty() {
            return Ok(());
        }
        let _zone = gg_core::zone!();
        let budget = budget_behind(frame.uploads_behind(), self.budget);
        let mut copying = self.streaming.iter().any(Item::made);
        let mut spent = 0;
        let mut i = 0;
        while i < self.streaming.len() {
            match self.advance(frame, i, budget, &mut spent, &mut copying)? {
                Advanced::Waits => i += 1,
                done => {
                    if let Some(item) = self.streaming.remove(i)
                        && done == Advanced::Drawable
                    {
                        item.streamed();
                    }
                }
            }
        }
        Ok(())
    }

    /// Advances the `i`th queued asset, and says where that left it.
    ///
    /// - Makes its buffers or image if there's room, setting `copying`.
    /// - Copies parts while `spent` is under `budget`.
    /// - Once all parts are there, takes it for drawing.
    fn advance(
        &mut self,
        frame: &mut Frame<'_>,
        i: usize,
        budget: u64,
        spent: &mut u64,
        copying: &mut bool,
    ) -> Result<Advanced> {
        let Self {
            device,
            meshes,
            textures,
            streaming,
            meshlet_table,
            ..
        } = self;
        let item = &mut streaming[i];
        match &mut item.asset {
            Asset::Mesh {
                vertices,
                indices,
                vertex_bytes,
                vertex_size,
                lods,
                meshlets,
                skinned,
                positions,
                source,
                buffers,
            } => {
                if buffers.is_none() {
                    if *spent >= budget
                        || waits_for_room(
                            device,
                            &item.name,
                            item.total,
                            *copying,
                            &mut item.warned,
                        )
                    {
                        return Ok(Advanced::Waits);
                    }
                    let index_bytes = item.total - *vertex_bytes;
                    let made = mesh_buffers(device, &item.name, *vertex_bytes, index_bytes);
                    if let Err(error) = &made
                        && too_large(error, &item.name, item.total)
                    {
                        return Ok(Advanced::Refused);
                    }
                    let Some(made) = room_for(made, &item.name, item.total, &mut item.warned)?
                    else {
                        return Ok(Advanced::Waits);
                    };
                    *buffers = Some(Box::new(made));
                    *copying = true;
                }
                let (vertex_buffer, index_buffer) = &mut **buffers.as_mut().expect("just made");
                let copied = |vertices: &GpuBuffer, indices: &GpuBuffer| {
                    vertices.streamed() + indices.streamed()
                };
                while *spent < budget && copied(vertex_buffer, index_buffer) < item.total {
                    let part = if vertex_buffer.streamed() < *vertex_bytes {
                        frame.stream_buffer(vertex_buffer, vertices, budget - *spent)?
                    } else {
                        let bytes: &[u8] = bytemuck::cast_slice(indices);
                        frame.stream_buffer(index_buffer, bytes, budget - *spent)?
                    };
                    *spent += part;
                }
                if copied(vertex_buffer, index_buffer) < item.total {
                    return Ok(Advanced::Waits);
                }
                // The last part is copied, so the bytes go, even if something else waits.
                *vertices = Vec::new();
                *indices = Vec::new();
                let vertices_ready = frame.finish_buffer(vertex_buffer)?;
                let indices_ready = frame.finish_buffer(index_buffer)?;
                if !(vertices_ready && indices_ready) {
                    return Ok(Advanced::Waits);
                }
                let (vertices, indices) = *buffers.take().expect("just there");
                let meshlet_count = meshlets.as_ref().map_or(0, |parts| {
                    u32::try_from(parts.bounds.len()).expect("fewer than 2^32 meshlets")
                });
                let mesh = GpuMesh {
                    vertices,
                    indices,
                    lods: std::mem::replace(lods, Lods::whole(0)),
                    vertex_size: *vertex_size,
                    meshlets: meshlets.take().map(|parts| {
                        let most_indices = (parts.levels.iter())
                            .map(|&[first, count]| {
                                parts.bounds[first as usize..][..count as usize]
                                    .iter()
                                    .map(|b| 3 * b.triangles)
                                    .sum()
                            })
                            .max()
                            .unwrap_or(0);
                        PlacedMeshlets {
                            first: meshlet_table.add(&parts.bounds),
                            most: (parts.levels.iter())
                                .map(|&[_, count]| count)
                                .max()
                                .unwrap_or(0),
                            most_indices,
                            levels: parts.levels,
                        }
                    }),
                    meshlet_count,
                    skinned: *skinned,
                    positions: positions.take().map(|positions| *positions),
                    source: source.take(),
                };
                let held = &mut meshes[item.index as usize];
                // Draws' sizes are checked against it, so a replacement keeps its own type. That
                // holds because only the `Meshes` that added it replaces it.
                if let Some(old) = held.ready() {
                    assert_eq!(
                        old.vertex_size, mesh.vertex_size,
                        "mesh {:?} is replaced by vertices of another type; a renderer draws the \
                         meshes of one `Meshes`",
                        item.name
                    );
                }
                // Old buffers and meshlets retire until the GPU is done with the frames drawing
                // them.
                if let Held::Ready(old) = std::mem::replace(held, Held::Ready(mesh))
                    && let Some(placed) = old.meshlets
                {
                    meshlet_table.retire(placed.first, old.meshlet_count, frame.number());
                }
                Ok(Advanced::Drawable)
            }
            Asset::Texture {
                size,
                texels,
                pixels,
                made,
            } => {
                let slot = &mut textures[item.index as usize];
                let texture = slot.texture.as_mut().expect("queued texture is live");
                if !*made {
                    if *spent >= budget
                        || waits_for_room(
                            device,
                            &item.name,
                            item.total,
                            *copying,
                            &mut item.warned,
                        )
                    {
                        return Ok(Advanced::Waits);
                    }
                    let [width, height] = *size;
                    // A replacement may be compressed where the old image wasn't, or the other way
                    // round, because its `Textures` keeps only its kind.
                    let refilled =
                        texture.refill(width, height, texels.format(), texels.mipmapped());
                    if room_for(refilled, &item.name, item.total, &mut item.warned)?.is_none() {
                        return Ok(Advanced::Waits);
                    }
                    // Levels are added once the image is there, so a retried refill doesn't make
                    // them again.
                    texture::add_levels(pixels, *size, *texels);
                    *made = true;
                    *copying = true;
                }
                while *spent < budget && texture.streamed() < item.total {
                    let part = frame.stream_texture(texture, pixels, budget - *spent)?;
                    *spent += part;
                }
                if texture.streamed() < item.total {
                    return Ok(Advanced::Waits);
                }
                // The last part is copied, so the pixels go, even if something else waits.
                *pixels = Vec::new();
                let finished = frame.finish_texture(texture)?;
                slot.shown += u64::from(finished);
                Ok(if finished {
                    Advanced::Drawable
                } else {
                    Advanced::Waits
                })
            }
        }
    }

    /// What `texture`'s slot shows, if its own image rather than a stand-in.
    ///
    /// It gives the image's size, and how many times the slot's pixels have changed: images it
    /// switched to, and frames' writes. The count tells these pixels from earlier ones, so a sky
    /// prefilters its light again. `None` for a texture that isn't the pass's.
    pub(crate) fn texture_shown(&self, texture: crate::Texture) -> Option<([u32; 2], u64)> {
        let slot = self.textures.get(texture.index as usize)?;
        let size = slot.texture.as_ref()?.size();
        (size != [0, 0]).then_some((size, slot.shown))
    }

    /// How many bytes of `item` are copied.
    fn copied(&self, item: &Item) -> u64 {
        match &item.asset {
            Asset::Mesh { buffers, .. } => buffers
                .as_ref()
                .map_or(0, |buffers| buffers.0.streamed() + buffers.1.streamed()),
            Asset::Texture { .. } => self.textures[item.index as usize]
                .texture
                .as_ref()
                .map_or(0, GpuTexture::streamed),
        }
    }

    pub(crate) fn streaming(&self) -> Streaming {
        Streaming {
            assets: self.streaming.len(),
            bytes: (self.streaming.iter())
                .map(|item| item.total - self.copied(item))
                .sum(),
        }
    }
}

#[cfg(test)]
mod tests {
    use gg_core::math::{Vec2, Vec3, Vec4};

    use super::*;
    use crate::model::{Change as MaterialChange, Entry, Material, ModelVertex};
    use crate::packed::{Meshlet, Meshlets, ModelMesh};

    fn bounds(tag: u32, count: usize) -> Vec<MeshletBounds> {
        let corner = ModelVertex {
            position: Vec3::ZERO,
            uv: Vec2::ZERO,
            color: Vec4::ONE,
            normal: Vec3::Z,
            tangent: Vec4::X,
        };
        let mut model = ModelMesh::pack("t", &[corner; 3], vec![0, 1, 2], Vec::new()).unwrap();
        model.meshlets = Meshlets {
            meshlets: (0..count)
                .map(|i| Meshlet {
                    vertices: 0,
                    vertex_count: 3,
                    triangles: 0,
                    triangle_count: tag,
                    center: Vec3::new(tag as f32, i as f32, 0.0),
                    radius: 1.0,
                    cone: [0, 0, 0, 127],
                })
                .collect(),
            vertices: Vec::new(),
            triangles: Vec::new(),
            levels: Vec::new(),
        };
        model.meshlet_bounds()
    }

    fn material_entry(r: f32) -> Entry {
        Entry::new(&Material {
            base_color: Vec4::new(r, 0.0, 0.0, 1.0),
            ..Material::default()
        })
    }

    /// Reclaiming adjacent meshlet ranges coalesces left, right, and bridging neighbors, and pops
    /// a trailing free range to truncate `entries`.
    #[test]
    fn meshlet_table_coalesces_left_right_both_and_truncates_tail() {
        let mut table = MeshletTable::default();
        // Five contiguous blocks of 4: [0..4], [4..8], [8..12], [12..16], [16..20].
        let starts = [0, 1, 2, 3, 4].map(|tag| table.add(&bounds(tag, 4)));
        assert_eq!(starts, [0, 4, 8, 12, 16]);
        assert_eq!(table.entries.len(), 20);

        // Retire block 0 [0..4] and block 2 [8..12] (non-adjacent).
        table.retire(0, 4, 2);
        table.retire(8, 4, 2);
        table.reclaim(1);
        assert_eq!(table.free, [(0, 4), (8, 4)]);
        assert_eq!(table.entries.len(), 20);

        // Retire block 3 [12..16]: coalesces left with [8..12] -> [8..16].
        table.retire(12, 4, 3);
        table.reclaim(2);
        assert_eq!(table.free, [(0, 4), (8, 8)]);

        // Retire block 1 [4..8]: bridges left [0..4] and right [8..16] -> [0..16].
        table.retire(4, 4, 4);
        table.reclaim(3);
        assert_eq!(table.free, [(0, 16)]);

        // Add block [0..4] back, then test right-only coalesce: free [4..16], retire [0..4] ->
        // coalesces right with [4..16] -> [0..16].
        let reused = table.add(&bounds(9, 4));
        assert_eq!(reused, 0);
        assert_eq!(table.free, [(4, 12)]);
        table.retire(0, 4, 5);
        table.reclaim(4);
        assert_eq!(table.free, [(0, 16)]);

        // Retire tail block 4 [16..20]: bridges with [0..16] -> [0..20] == entries.len(), truncates
        // entire table back to 0!
        table.retire(16, 4, 6);
        table.reclaim(5);
        assert!(table.free.is_empty());
        assert!(table.entries.is_empty());
    }

    /// Best-fit chooses the smallest free range that fits, breaking ties by lowest offset, and
    /// splits larger holes while appending when no hole fits.
    #[test]
    fn meshlet_table_best_fit_tie_breaks_by_lowest_offset() {
        let mut table = MeshletTable::default();
        // Layout: [A:6][guard:1][B:4][guard:1][C:4][guard:1][D:5][guard:1]
        let a = table.add(&bounds(1, 6));
        let _g0 = table.add(&bounds(0, 1));
        let b = table.add(&bounds(2, 4));
        let _g1 = table.add(&bounds(0, 1));
        let c = table.add(&bounds(3, 4));
        let _g2 = table.add(&bounds(0, 1));
        let d = table.add(&bounds(4, 5));
        let _g3 = table.add(&bounds(0, 1));

        for (first, count) in [(a, 6), (b, 4), (c, 4), (d, 5)] {
            table.retire(first, count, 2);
        }
        table.reclaim(1);
        assert_eq!(table.free, [(a, 6), (b, 4), (c, 4), (d, 5)]);

        // Request 4: tie between B (size 4, lower offset) and C (size 4) -> picks B.
        let p1 = table.add(&bounds(10, 4));
        assert_eq!(p1, b);
        assert_eq!(table.free, [(a, 6), (c, 4), (d, 5)]);

        // Request 3: smallest hole >= 3 is C (size 4) -> splits to [c + 3, 1].
        let p2 = table.add(&bounds(11, 3));
        assert_eq!(p2, c);
        assert_eq!(table.free, [(a, 6), (c + 3, 1), (d, 5)]);
        assert_eq!(table.entries[p2 as usize].triangles, 11);

        // Request 5: D (size 5) beats A (size 6).
        let p3 = table.add(&bounds(12, 5));
        assert_eq!(p3, d);
        assert_eq!(table.free, [(a, 6), (c + 3, 1)]);

        // Request 7: no hole fits -> appends at end.
        let end_before = table.entries.len() as u32;
        let p4 = table.add(&bounds(13, 7));
        assert_eq!(p4, end_before);

        // Empty add returns 0 and leaves dirty unchanged.
        let dirty_before = table.dirty.len();
        assert_eq!(table.add(&[]), 0);
        assert_eq!(table.dirty.len(), dirty_before);
    }

    /// Retired ranges stay pending until `finished >= frame - 1`, and replacing a mesh retires its
    /// old range without corrupting in-flight frames.
    #[test]
    fn meshlet_table_defers_retirement_and_handles_replacement() {
        let mut table = MeshletTable::default();
        let old = table.add(&bounds(1, 5));
        let guard = table.add(&bounds(2, 2));
        assert_eq!((old, guard), (0, 5));

        // Frame 4 replaces mesh 1: allocates new range first, then retires old range (last_used=3).
        let replacement = table.add(&bounds(3, 5));
        assert_eq!(replacement, 7, "cannot reuse old range in same frame");
        table.retire(old, 5, 4);

        // Frames 0..=2 finished: still pending.
        table.reclaim(2);
        assert!(table.free.is_empty());
        assert_eq!(table.pending_free.len(), 1);

        // Frame 3 finished: reclaimed and reusable on next add.
        table.reclaim(3);
        assert_eq!(table.free, [(0, 5)]);
        assert!(table.pending_free.is_empty());
        let reused = table.add(&bounds(4, 5));
        assert_eq!(reused, 0);
        assert_eq!(table.entries[0].triangles, 4);

        // Dirty ranges merge adjacent/overlapping spans and clamp after tail truncation.
        table.dirty = vec![10..15, 0..5, 4..8, 8..10];
        table.entries.truncate(12);
        table.merge_dirty();
        assert_eq!(table.dirty, vec![0..12]);
    }

    /// Live materials occupy rows `1..`, removed/missing handles fall back to row 0, and freed
    /// rows reuse only after their last-using frame finishes.
    #[test]
    fn material_table_reserves_row_zero_and_reuses_retired_rows_after_finished() {
        let mut table = MaterialTable::default();
        let mut removed = Vec::new();
        assert_eq!(table.row(0), 0);
        assert_eq!(table.entry(0), None);

        // Frame 1: add handles 0 and 1 -> rows 1 and 2, with default material at row 0.
        let red = material_entry(1.0);
        let green = material_entry(0.5);
        let blue = material_entry(0.25);
        let mut changes = vec![MaterialChange::Set(0, red), MaterialChange::Set(1, green)];
        table.apply(&mut changes, 1, &mut removed);
        assert!(removed.is_empty());
        assert_eq!(table.entries.len(), 3);
        assert_eq!(table.entries[0], Entry::new(&Material::default()));
        assert_eq!(table.row(0), 1);
        assert_eq!(table.row(1), 2);
        assert_eq!(table.entry(0), Some(&red));
        assert_eq!(table.entry(1), Some(&green));

        // Frame 2: replace handle 1 in place (no new row).
        let mut changes = vec![MaterialChange::Set(1, blue)];
        table.apply(&mut changes, 2, &mut removed);
        assert_eq!(table.entries.len(), 3);
        assert_eq!(table.row(1), 2);
        assert_eq!(table.entry(1), Some(&blue));

        // Frame 3: remove handle 0 -> maps to row 0, retires row 1 with last_used = 2.
        let mut changes = vec![MaterialChange::Removed(0)];
        table.apply(&mut changes, 3, &mut removed);
        assert_eq!(removed, [0]);
        assert_eq!(table.row(0), 0);
        assert_eq!(table.entry(0), None);

        // Not yet finished frame 2: new material handle 2 takes row 3, not row 1.
        table.reclaim(1);
        let mut changes = vec![MaterialChange::Set(2, red)];
        table.apply(&mut changes, 3, &mut removed);
        assert!(removed.is_empty());
        assert_eq!(table.row(2), 3);

        // Once frame 2 finishes, row 1 is reclaimed and reused by handle 3.
        table.reclaim(2);
        let mut changes = vec![MaterialChange::Set(3, green)];
        table.apply(&mut changes, 4, &mut removed);
        assert_eq!(table.row(3), 1);
        assert_eq!(table.entry(3), Some(&green));
        assert_eq!(table.entries.len(), 4, "reused row 1 without growing");
        assert_eq!(table.row(0), 0, "removed handle stays on fallback row 0");
        assert_eq!(table.entries[0], Entry::new(&Material::default()));
    }

    /// Same-frame add+remove (where `Materials::remove` strips `Set` leaving `Removed` alone or
    /// after later `Set`s) handles sparse handle arrival without allocating or leaking rows.
    #[test]
    fn material_table_handles_same_frame_add_and_remove() {
        let mut table = MaterialTable::default();
        let mut removed = Vec::new();
        let blue = material_entry(0.2);

        // Handle 0 added and removed before upload: only `Removed(0)` arrives.
        let mut changes = vec![MaterialChange::Removed(0)];
        table.apply(&mut changes, 1, &mut removed);
        assert!(table.entries.is_empty());
        assert!(removed.is_empty());
        assert_eq!(table.row(0), 0);

        // Handle 1 added, handle 2 added, handle 1 removed in same batch: `[Set(2, blue), Removed(1)]`.
        let mut changes = vec![MaterialChange::Set(2, blue), MaterialChange::Removed(1)];
        table.apply(&mut changes, 2, &mut removed);
        assert!(removed.is_empty());
        assert_eq!(table.row(1), 0);
        assert_eq!(table.row(2), 1);
        assert_eq!(table.entry(2), Some(&blue));
        assert_eq!(table.entries.len(), 2, "row 0 default + row 1 for handle 2");
    }

    /// `TextureSlotTable` initializes handle 0 to slot 0, deduplicates dirty handle writes, maps
    /// removed handles to their stand-in slot, and allows later handles to reuse freed physical
    /// slots cleanly.
    #[test]
    fn texture_slot_table_tracks_dirty_handles_stand_ins_and_reused_slots() {
        let mut table = TextureSlotTable::new();
        assert_eq!(table.entries, [0]);
        assert!(table.write_all);
        assert!(!table.bound);
        assert!(table.dirty_handles.is_empty());

        // Handle 1 -> physical slot 1, handle 2 -> physical slot 2.
        table.set(1, 1);
        table.set(2, 2);
        assert_eq!(table.entries, [0, 1, 2]);
        assert_eq!(table.dirty_handles, [1, 2]);

        // Re-setting handle 1 to its current slot is a no-op; changing it to stand-in 61_440 does
        // not duplicate handle 1 in `dirty_handles`.
        table.set(1, 1);
        table.set(1, 61_440);
        assert_eq!(table.entries, [0, 61_440, 2]);
        assert_eq!(table.dirty_handles, [1, 2]);

        // New handle 3 reuses physical slot 1 while stale handle 1 stays on stand-in 61_440.
        table.set(3, 1);
        assert_eq!(table.entries, [0, 61_440, 2, 1]);
        assert_eq!(table.dirty_handles, [1, 2, 3]);

        // Sparse handle fills gaps with 0 (WHITE) and marks them dirty too.
        table.set(5, 3);
        assert_eq!(table.entries, [0, 61_440, 2, 1, 0, 3]);
        assert_eq!(table.dirty_handles, [1, 2, 3, 4, 5]);
    }
}
