//! Streaming meshes, textures and materials to the GPU, within a frame's budget.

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
/// - Its texture.
/// - Its kind, which picks its stand-in.
/// - Whether removed. A removed slot shows the stand-in for good, because stale handles may sample
///   it.
/// - How many times its pixels have changed: each image it switched to, and each frame's writes.
/// - A written texture's size and format, until its first write gives it an image
///   ([`Textures::reserve_written`](crate::Textures::reserve_written)).
pub(super) struct TextureSlot {
    texture: GpuTexture,
    kind: texture::Kind,
    removed: bool,
    shown: u64,
    unmade: Option<([u32; 2], TextureFormat)>,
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

/// The materials table, by handle, in GPU memory.
///
/// It is written in the frame's commands before its passes. It grows to twice the size from the
/// CPU's copy. The old table retires until the GPU is done with it.
pub(super) struct MaterialTable {
    /// The table, and how many materials it holds.
    pub(super) table: Option<(GpuBuffer, usize)>,
    pub(super) entries: Vec<model::Entry>,
}

impl MaterialTable {
    /// The fewest materials a table holds.
    const LEAST: usize = 64;

    /// Writes `changes` (each a material's index and entry) into the table, making or growing it as
    /// needed.
    ///
    /// It makes one copy from the first changed entry to the last, or one copy of all entries into
    /// a grown table.
    ///
    /// # Panics
    ///
    /// - If a material's index skips past those before it, such as one from another `Materials`.
    fn write(
        &mut self,
        device: &Arc<Device>,
        frame: &mut Frame<'_>,
        changes: &mut Vec<(u32, model::Entry)>,
    ) -> Result<()> {
        if changes.is_empty() {
            return Ok(());
        }
        // The first entry that changed, and the one past the last.
        let (mut first, mut end) = (usize::MAX, 0);
        for (index, entry) in changes.drain(..) {
            let index = index as usize;
            match index.cmp(&self.entries.len()) {
                std::cmp::Ordering::Less => self.entries[index] = entry,
                std::cmp::Ordering::Equal => self.entries.push(entry),
                std::cmp::Ordering::Greater => {
                    panic!("a renderer draws with the materials of one `Materials`")
                }
            }
            (first, end) = (first.min(index), end.max(index + 1));
        }
        let size = size_of::<model::Entry>();
        let len = self.entries.len();
        if self.table.as_ref().is_none_or(|&(_, room)| room < len) {
            let room = len.next_power_of_two().max(Self::LEAST);
            // The old table retires until the GPU is done with the frames reading it.
            let table = GpuBuffer::new(device, (room * size) as u64, "materials")?;
            self.table = Some((table, room));
            (first, end) = (0, len);
        }
        let (table, _) = self.table.as_mut().expect("just made");
        let bytes = bytemuck::cast_slice(&self.entries[first..end]);
        frame.write_buffer(table, (first * size) as u64, bytes)
    }

    /// Shaders read the materials through it. 0 before any is added.
    fn address(&self) -> u64 {
        self.table.as_ref().map_or(0, |(table, _)| table.address())
    }
}

/// Every mesh's meshlet bounds, as one GPU table at one address.
///
/// It has one address because `shaders/meshlets.slang` takes addresses from push constants. It is
/// written in the frame's commands before its passes. It grows to twice the size from the CPU's
/// copy, and the old table retires. A removed or replaced mesh's run stays unused, like texture
/// slots, so the table grows with every mesh. Reuse runs once a game streams levels in and out.
pub(super) struct MeshletTable {
    /// The table, and how many entries it has room for.
    pub(super) table: Option<(GpuBuffer, usize)>,
    pub(super) entries: Vec<MeshletBounds>,
    /// How many of `entries` the table holds.
    pub(super) written: usize,
}

impl MeshletTable {
    /// The fewest entries a table holds.
    const LEAST: usize = 1024;

    /// Adds a mesh's meshlets' `bounds`. Returns where they start.
    fn add(&mut self, bounds: &[MeshletBounds]) -> u32 {
        let first = self.entries.len();
        self.entries.extend_from_slice(bounds);
        u32::try_from(first).expect("fewer than 2^32 meshlets")
    }

    /// Writes the entries added since last time, making or growing the table as needed.
    ///
    /// It makes one copy of the new entries, or one copy of all entries into a grown table.
    fn write(&mut self, device: &Arc<Device>, frame: &mut Frame<'_>) -> Result<()> {
        let len = self.entries.len();
        if self.written == len {
            return Ok(());
        }
        let size = size_of::<MeshletBounds>();
        if self.table.as_ref().is_none_or(|&(_, room)| room < len) {
            let room = len.next_power_of_two().max(Self::LEAST);
            let table = GpuBuffer::new(device, (room * size) as u64, "meshlet bounds")?;
            self.table = Some((table, room));
            self.written = 0;
        }
        let (table, _) = self.table.as_mut().expect("just made");
        let bytes = bytemuck::cast_slice(&self.entries[self.written..]);
        frame.write_buffer(table, (self.written * size) as u64, bytes)?;
        self.written = len;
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
        let changes = !(uploads.meshes.is_empty()
            && uploads.textures.is_empty()
            && uploads.materials.is_empty());
        self.stand_ins.write(frame)?;
        for change in uploads.meshes.drain(..) {
            self.mesh_changed(change);
        }
        for change in uploads.textures.drain(..) {
            self.texture_changed(frame, change)?;
        }
        self.write_textures(frame, uploads)?;
        (self.materials).write(&self.device, frame, &mut uploads.materials)?;
        self.coat.write(frame)?;
        self.scene.write(&self.device, frame)?;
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
    fn mesh_changed(&mut self, change: Change) {
        let added = match change {
            Change::Added(added) => added,
            Change::Removed(index) => {
                let held = self.meshes.get_mut(index as usize);
                let held = held.expect("a renderer draws the meshes of one `Meshes`");
                // The buffers retire until the GPU is done with the frames that draw them.
                *held = Held::Removed;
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
            // A written texture reserved gets its image with its first write, which counts it.
            if let Some((size, format)) = slot.unmade.take() {
                frame.show_cleared(&mut slot.texture, size, format)?;
            }
            self.regions.clear();
            (self.regions).extend(run.iter().map(|write| (write.origin, write.size)));
            // A run's pixels follow each other, as its `Textures` wrote them.
            let start = run[0].start;
            let pixels = &bytes[start..][..run.iter().map(texture::Write::bytes).sum::<usize>()];
            frame.write_texture_regions(&mut slot.texture, &self.regions, pixels)?;
            slot.shown += 1;
        }
        uploads.writes.clear();
        uploads.write_bytes.clear();
        Ok(())
    }

    /// Makes a slot's texture, queues an image, or removes a texture.
    fn texture_changed(&mut self, frame: &mut Frame<'_>, change: texture::Change) -> Result<()> {
        let Self {
            device,
            textures,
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
                assert_eq!(
                    index as usize,
                    textures.len(),
                    "a renderer samples the textures of one `Textures`"
                );
                // In the slot of its handle's index. Shaders sample it by that index.
                let texture = GpuTexture::placed(device, index, stand_ins.of(kind), &name)?;
                let format = match kind {
                    texture::Kind::Data => Texels::Data,
                    _ => Texels::Color(texture::Mipmaps::None),
                };
                textures.push(TextureSlot {
                    texture,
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
                slot.texture.discard();
                let (format, mipmapped) = (added.texels.format(), added.texels.mipmapped());
                streaming.push_back(Item {
                    index: added.index,
                    name: added.name,
                    total: format.bytes(added.size, mipmapped),
                    warned: false,
                    queued: Instant::now(),
                    asset: Asset::Texture {
                        size: added.size,
                        texels: added.texels,
                        pixels: added.pixels,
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
                let mut texture = GpuTexture::placed_with_image(
                    device,
                    added.index,
                    added.size,
                    format,
                    &added.name,
                )?;
                // Before any pass samples it, so it's never seen undefined.
                frame.write_texture(&mut texture, [0, 0], added.size, &added.pixels)?;
                textures.push(TextureSlot {
                    texture,
                    kind: added.texels.kind(),
                    removed: false,
                    shown: 1,
                    unmade: None,
                });
            }
            texture::Change::Removed(index) => {
                let slot = textures.get_mut(index as usize);
                let slot = slot.expect("a renderer samples the textures of one `Textures`");
                debug_assert!(!slot.removed, "its `Textures` removes a texture once");
                streaming.retain(|item| !item.is(Kind::Texture, index));
                frame.hide_texture(&mut slot.texture, stand_ins.of(slot.kind));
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
                // Old buffers retire until the GPU is done with the frames drawing them.
                *held = Held::Ready(mesh);
                Ok(Advanced::Drawable)
            }
            Asset::Texture {
                size,
                texels,
                pixels,
                made,
            } => {
                let slot = &mut textures[item.index as usize];
                let texture = &mut slot.texture;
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
        let size = slot.texture.size();
        (size != [0, 0]).then_some((size, slot.shown))
    }

    /// How many bytes of `item` are copied.
    fn copied(&self, item: &Item) -> u64 {
        match &item.asset {
            Asset::Mesh { buffers, .. } => buffers
                .as_ref()
                .map_or(0, |buffers| buffers.0.streamed() + buffers.1.streamed()),
            Asset::Texture { .. } => self.textures[item.index as usize].texture.streamed(),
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
