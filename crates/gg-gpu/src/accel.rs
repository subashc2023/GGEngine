//! Acceleration structures, for compute shaders' ray queries to traverse.
//!
//! Frames build static BLASes and TLASes ([`Frame::build_blas`], [`Frame::build_tlas`],
//! [`Frame::update_tlas`]) before their passes. Only a device with [ray queries](Device::ray_query)
//! has them. Build passes ([`Build`]) compact BLASes, update or rebuild [`DynamicBlas`]es from
//! graph buffers, update TLASes, and—on devices with [micromaps](Device::micromaps)—build BLASes
//! over opacity micromaps from an [`Opacity`] a pass wrote.
//!
//! [`Frame::build_blas`]: crate::Frame::build_blas
//! [`Frame::build_tlas`]: crate::Frame::build_tlas
//! [`Frame::update_tlas`]: crate::Frame::update_tlas
//! [`Build`]: crate::Build

use std::ptr;
use std::sync::Arc;

use ash::vk;
use bytemuck::{Pod, Zeroable};
use gg_core::Result;

use crate::buffer::Buffer;
use crate::device::Retired;
use crate::frame::{BufferId, PassId};
use crate::vma::Memory;
use crate::{Device, GpuBuffer, vk_failed};

/// A bottom-level acceleration structure: a mesh's triangles as rays find them, built once.
///
/// Dropping it retires it until the GPU is done with it.
pub struct Blas {
    pub(crate) structure: Structure,
    /// What it was built over, if anything, which it uses as long as it lives. Shared with a
    /// compacted copy made by [`Build::compact_blas`](crate::Build::compact_blas).
    pub(crate) _micromap: Option<Arc<Micromap>>,
    /// Whether it was built with `ALLOW_COMPACTION` and hasn't been compacted yet.
    pub(crate) compactable: bool,
}

impl Blas {
    /// The BLAS's address, for [`TlasInstance::blas`].
    pub fn address(&self) -> u64 {
        self.structure.address
    }

    /// The bytes the BLAS's storage takes in GPU memory.
    pub fn size(&self) -> u64 {
        self.structure.size
    }
}

/// A bottom-level acceleration structure whose vertices move from frame to frame, such as a
/// skinned mesh's.
///
/// It keeps its own scratch memory, sized for both full builds and in-place updates, so
/// [`Build::update_dynamic_blas`] and [`Build::rebuild_dynamic_blas`] allocate nothing. Dropping
/// it retires both until the GPU is done with them.
///
/// [`Build::update_dynamic_blas`]: crate::Build::update_dynamic_blas
/// [`Build::rebuild_dynamic_blas`]: crate::Build::rebuild_dynamic_blas
pub struct DynamicBlas {
    pub(crate) structure: Structure,
    pub(crate) scratch: Scratch,
    pub(crate) vertices: u32,
    pub(crate) triangles: u32,
    pub(crate) opaque: bool,
    /// The number of the last frame that built it, and the build pass.
    pub(crate) built_in: (u64, PassId),
}

impl DynamicBlas {
    /// The BLAS's address, for [`TlasInstance::blas`].
    pub fn address(&self) -> u64 {
        self.structure.address
    }

    /// The bytes the BLAS's storage takes in GPU memory.
    pub fn size(&self) -> u64 {
        self.structure.size
    }

    /// How many vertices the BLAS was built for.
    pub fn vertices(&self) -> u32 {
        self.vertices
    }

    /// How many triangles the BLAS was built for.
    pub fn triangles(&self) -> u32 {
        self.triangles
    }

    /// Whether the BLAS was built as opaque.
    pub fn opaque(&self) -> bool {
        self.opaque
    }
}

/// The triangles a [`Blas`] is built from: packed vertices, read in place.
///
/// A position is four 16-bit unsigned counts. The BLAS holds the first three, read as UNORM, each
/// 0 to 1. Its instances' transforms take them into the world. The BLAS has no transform of its
/// own, because lavapipe (Mesa 25.0) multiplies a BLAS transform's offset by the fourth count.
/// Models fill the fourth count with the bitangent's sign.
#[derive(Clone, Copy)]
pub struct Triangles<'a> {
    /// The vertices: their buffer, where the first one's position starts in bytes, the bytes from
    /// one vertex to the next, and how many there are.
    pub vertices: &'a GpuBuffer,
    pub first_vertex: u64,
    pub vertex_stride: u64,
    pub vertex_count: u32,
    /// The indices (32-bit): their buffer, where they start in bytes, and how many triangles.
    pub indices: &'a GpuBuffer,
    pub first_index: u64,
    pub triangles: u32,
    /// Whether rays treat every triangle as opaque. Otherwise each triangle is a candidate that
    /// shaders accept or not, once a ray, except in instances that are [`TlasInstance::OPAQUE`].
    pub opaque: bool,
}

/// Triangles whose packed vertices live in a graph buffer, as [`Triangles`] lays them out.
///
/// Used with [`Build::build_dynamic_blas`], [`Build::rebuild_dynamic_blas`] and
/// [`Build::update_dynamic_blas`] when an earlier compute pass writes the vertices, such as
/// skinning. The build pass must declare `vertices` through [`BuildPass::read_buffer`].
///
/// [`Build::build_dynamic_blas`]: crate::Build::build_dynamic_blas
/// [`Build::rebuild_dynamic_blas`]: crate::Build::rebuild_dynamic_blas
/// [`Build::update_dynamic_blas`]: crate::Build::update_dynamic_blas
/// [`BuildPass::read_buffer`]: crate::BuildPass::read_buffer
#[derive(Clone, Copy)]
pub struct GraphTriangles<'a> {
    /// The graph buffer holding the vertices, where the first one's position starts in bytes, the
    /// bytes from one vertex to the next, and how many there are.
    pub vertices: BufferId,
    pub first_vertex: u64,
    pub vertex_stride: u64,
    pub vertex_count: u32,
    /// The indices (32-bit): their buffer, where they start in bytes, and how many triangles.
    pub indices: &'a GpuBuffer,
    pub first_index: u64,
    pub triangles: u32,
    /// Whether rays treat every triangle as opaque. Otherwise each triangle is a candidate that
    /// shaders accept or not, once a ray, except in instances that are [`TlasInstance::OPAQUE`].
    pub opaque: bool,
}

/// Geometry for a [`DynamicBlas`] build or update: from a [`GpuBuffer`] ([`Triangles`]) or from a
/// graph buffer ([`GraphTriangles`]).
#[derive(Clone, Copy)]
pub enum TrianglesInput<'a> {
    /// Packed vertices in a [`GpuBuffer`].
    Buffer(Triangles<'a>),
    /// Packed vertices in a graph buffer ([`BufferId`]) that the build pass reads.
    Graph(GraphTriangles<'a>),
}

impl<'a> From<Triangles<'a>> for TrianglesInput<'a> {
    fn from(triangles: Triangles<'a>) -> Self {
        Self::Buffer(triangles)
    }
}

impl<'a, 'b: 'a> From<&'a Triangles<'b>> for TrianglesInput<'a> {
    fn from(triangles: &'a Triangles<'b>) -> Self {
        Self::Buffer(*triangles)
    }
}

impl<'a> From<GraphTriangles<'a>> for TrianglesInput<'a> {
    fn from(triangles: GraphTriangles<'a>) -> Self {
        Self::Graph(triangles)
    }
}

impl<'a, 'b: 'a> From<&'a GraphTriangles<'b>> for TrianglesInput<'a> {
    fn from(triangles: &'a GraphTriangles<'b>) -> Self {
        Self::Graph(*triangles)
    }
}

/// What a pass wrote of a BLAS's triangles' opacity, for [`Build::blas`].
///
/// It's in graph buffer `buffer` from byte `offset`, a multiple of 256: `triangles` triangles, each
/// cut into 4^`level` micro-triangles, each of 4 states (2 bits):
///
/// - 0: transparent. Rays ignore it.
/// - 1: opaque. Rays take it as opaque triangles are taken.
/// - 2 and 3: unknown. A candidate for shaders to accept or not, as a triangle not opaque is.
///
/// `buffer` holds them in `VK_EXT_opacity_micromap`'s layout, from `offset` past its start, which is
/// a multiple of 256 bytes on a device with micromaps:
///
/// - Each triangle's states, [`Opacity::state_bytes`] each, in the spec's space-filling order,
///   from the low bits of each byte up.
/// - From [`Opacity::triangles_at`], each triangle's `VkMicromapTriangleEXT`: a `u32` of where its
///   states start, then `u16`s of `level` and the format, 2 for 4 states.
///
/// [`Build::blas`]: crate::Build::blas
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opacity {
    pub buffer: BufferId,
    pub offset: u64,
    pub triangles: u32,
    pub level: u32,
}

impl Opacity {
    /// The bytes a triangle's states take at subdivision `level`: 4^`level` states of 2 bits, at
    /// least a byte.
    pub const fn state_bytes(level: u32) -> u64 {
        (1u64 << (2 * level + 1)).div_ceil(8)
    }

    /// Where the triangles' `VkMicromapTriangleEXT`s start: past their states, at a multiple of 256
    /// bytes, as builds read them.
    pub const fn triangles_at(triangles: u32, level: u32) -> u64 {
        (triangles as u64 * Self::state_bytes(level)).next_multiple_of(256)
    }

    /// The bytes they take from `offset`.
    pub const fn bytes(triangles: u32, level: u32) -> u64 {
        Self::triangles_at(triangles, level) + triangles as u64 * 8
    }
}

/// An opacity micromap and the buffer it lives in, which a BLAS built over it keeps.
pub(crate) struct Micromap {
    device: Arc<Device>,
    pub(crate) raw: vk::MicromapEXT,
    /// Retired after the micromap, which its drop retires first, so it goes after.
    _buffer: Buffer,
}

impl Micromap {
    /// An opacity micromap of `size` bytes, named `name`.
    pub(crate) fn new(device: &Arc<Device>, size: u64, name: &str) -> Result<Self> {
        let functions = device.micromap_fn();
        let usage = vk::BufferUsageFlags::MICROMAP_STORAGE_EXT;
        let buffer = Buffer::new(device, size, usage, Memory::Gpu, name.to_owned())?;
        let info = vk::MicromapCreateInfoEXT::default()
            .buffer(buffer.raw())
            .size(size)
            .ty(vk::MicromapTypeEXT::OPACITY_MICROMAP);
        let mut raw = vk::MicromapEXT::null();
        // SAFETY: the device has micromaps, and the buffer is live, made for their storage, and
        // holds `size` bytes from offset 0, which is a multiple of 256; the info outlives the call.
        let result = unsafe {
            (functions.fp().create_micromap_ext)(functions.device(), &info, ptr::null(), &mut raw)
        };
        result.result().map_err(vk_failed(
            "vkCreateMicromapEXT",
            format_args!("micromap {name:?} of {size} bytes"),
        ))?;
        // SAFETY: the micromap is live; the name is a debugging aid.
        unsafe { device.set_name(raw, name) };
        Ok(Self {
            device: device.clone(),
            raw,
            _buffer: buffer,
        })
    }
}

impl Drop for Micromap {
    fn drop(&mut self) {
        self.device.retire(Retired::Micromap(self.raw));
    }
}

/// A top-level acceleration structure: the instances of [`Blas`]es that rays find.
///
/// It is rebuilt as the instances move. Dropping it retires it until the GPU is done with it.
pub struct Tlas {
    pub(crate) device: Arc<Device>,
    /// The TLAS's debug name. Its structure and scratch take it too.
    pub(crate) name: String,
    /// What the last build made, if any.
    pub(crate) built: Option<Built>,
}

/// A [`Tlas`]'s structure and scratch, with room for `room` instances.
pub(crate) struct Built {
    pub(crate) structure: Structure,
    pub(crate) scratch: Scratch,
    pub(crate) room: u32,
    /// How many instances the last build or update wrote into `structure`.
    pub(crate) built_count: u32,
}

impl Tlas {
    /// Makes a TLAS named `name`. It holds nothing until a frame builds it.
    ///
    /// # Panics
    ///
    /// If the device has no ray queries.
    pub fn new(device: &Arc<Device>, name: &str) -> Result<Self> {
        assert!(
            device.ray_query(),
            "only a device with ray queries has acceleration structures"
        );
        Ok(Self {
            device: device.clone(),
            name: name.to_owned(),
            built: None,
        })
    }

    /// The TLAS's address, for `RaytracingAccelerationStructure(address)` in shaders. It is 0
    /// before a build.
    pub fn address(&self) -> u64 {
        self.built
            .as_ref()
            .map_or(0, |built| built.structure.address)
    }
}

/// An instance of a [`Blas`]: `VkAccelerationStructureInstanceKHR`, field for field.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct TlasInstance {
    /// The transform from the instance's space to the TLAS's, row-major 3x4.
    pub transform: [[f32; 4]; 3],
    /// Low 24 bits: what shaders read as `CommittedInstanceID`. High 8: the mask. A mask of 0
    /// hides the instance.
    pub index_and_mask: u32,
    /// Low 24 bits: unused here, 0. High 8: `VkGeometryInstanceFlagsKHR`.
    pub offset_and_flags: u32,
    /// The [`Blas::address`].
    pub blas: u64,
}

impl TlasInstance {
    /// In `offset_and_flags`: rays that cull back faces find this instance's back faces too
    /// (`VK_GEOMETRY_INSTANCE_TRIANGLE_FACING_CULL_DISABLE_BIT_KHR`).
    ///
    /// Without this flag, the instance's front faces are the triangles wound counterclockwise in
    /// its BLAS's right-handed space, like glTF winds them. This holds at any transform: rays find
    /// the BLAS's facing, as the RTX 4090 shows.
    pub const BOTH_FACES: u32 = 0x1 << 24;
    /// In `offset_and_flags`: rays take its triangles as opaque, whatever its BLAS says
    /// (`VK_GEOMETRY_INSTANCE_FORCE_OPAQUE_BIT_KHR`), its micromap's unknown states too.
    pub const OPAQUE: u32 = 0x4 << 24;
}

/// An acceleration structure and the buffer it lives in.
pub(crate) struct Structure {
    device: Arc<Device>,
    pub(crate) raw: vk::AccelerationStructureKHR,
    pub(crate) address: u64,
    pub(crate) size: u64,
    /// Retired after the structure: the structure's drop retires the structure first, so the
    /// buffer goes after.
    _buffer: Buffer,
}

impl Structure {
    /// Makes a structure of `ty`, `size` bytes, named `name`.
    pub(crate) fn new(
        device: &Arc<Device>,
        ty: vk::AccelerationStructureTypeKHR,
        size: u64,
        name: &str,
    ) -> Result<Self> {
        let functions = device.acceleration_structure_fn();
        let usage = vk::BufferUsageFlags::ACCELERATION_STRUCTURE_STORAGE_KHR
            | vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS;
        let buffer = Buffer::new(device, size, usage, Memory::Gpu, name.to_owned())?;
        let info = vk::AccelerationStructureCreateInfoKHR::default()
            .buffer(buffer.raw())
            .size(size)
            .ty(ty);
        // SAFETY: the device has acceleration structures. The buffer is live, made for their
        // storage, and holds `size` bytes from offset 0. Offset 0 is a multiple of 256.
        let raw =
            unsafe { functions.create_acceleration_structure(&info, None) }.map_err(vk_failed(
                "vkCreateAccelerationStructureKHR",
                format_args!("acceleration structure {name:?} of {size} bytes"),
            ))?;
        let info =
            vk::AccelerationStructureDeviceAddressInfoKHR::default().acceleration_structure(raw);
        // SAFETY: the structure is live and the device has its features. The name is only a
        // debugging aid.
        let address = unsafe {
            device.set_name(raw, name);
            functions.get_acceleration_structure_device_address(&info)
        };
        Ok(Self {
            device: device.clone(),
            raw,
            address,
            size,
            _buffer: buffer,
        })
    }

    pub(crate) fn device(&self) -> vk::Device {
        self.device.handle()
    }
}

impl Drop for Structure {
    fn drop(&mut self) {
        self.device.retire(Retired::AccelerationStructure(self.raw));
    }
}

/// The memory a build works in. Its `address` is a multiple of the device's scratch alignment.
pub(crate) struct Scratch {
    _buffer: Buffer,
    pub(crate) address: u64,
}

impl Scratch {
    /// Makes scratch of `size` bytes, named `name`. Its buffer holds an alignment more, because
    /// VMA aligns buffers to less than some GPUs' builds need (128 bytes on NVIDIA's).
    pub(crate) fn new(device: &Arc<Device>, size: u64, name: &str) -> Result<Self> {
        let alignment = device.scratch_alignment();
        let usage =
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS;
        let buffer = Buffer::new(
            device,
            size + alignment,
            usage,
            Memory::Gpu,
            name.to_owned(),
        )?;
        let address = buffer.address().next_multiple_of(alignment);
        Ok(Self {
            _buffer: buffer,
            address,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::Opacity;

    #[test]
    fn opacity_layout_holds_states_and_triangles_without_indices() {
        assert_eq!(Opacity::state_bytes(1), 1);
        assert_eq!(Opacity::state_bytes(5), 256);
        assert_eq!(Opacity::triangles_at(2, 1), 256);
        assert_eq!(Opacity::bytes(2, 1), 256 + 2 * 8);
        assert_eq!(Opacity::triangles_at(1, 5), 256);
        assert_eq!(Opacity::bytes(1, 5), 264);
    }
}
