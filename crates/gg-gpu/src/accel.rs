//! Acceleration structures, for compute shaders' ray queries to traverse.
//!
//! Frames build them ([`Frame::build_blas`], [`Frame::build_tlas`]) before their passes. Only a
//! device with [ray queries](Device::ray_query) has them.
//!
//! [`Frame::build_blas`]: crate::Frame::build_blas
//! [`Frame::build_tlas`]: crate::Frame::build_tlas

use std::sync::Arc;

use ash::vk;
use bytemuck::{Pod, Zeroable};
use gg_core::Result;

use crate::buffer::Buffer;
use crate::device::Retired;
use crate::vma::Memory;
use crate::{Device, GpuBuffer, vk_failed};

/// A bottom-level acceleration structure: a mesh's triangles as rays find them, built once.
///
/// Dropping it retires it until the GPU is done with it.
pub struct Blas {
    pub(crate) structure: Structure,
}

impl Blas {
    /// The BLAS's address, for [`TlasInstance::blas`].
    pub fn address(&self) -> u64 {
        self.structure.address
    }
}

/// The triangles a [`Blas`] is built from: packed vertices, read in place.
///
/// A position is four 16-bit unsigned counts. The BLAS holds the first three, read as UNORM, each
/// 0 to 1. Its instances' transforms take them into the world. The BLAS has no transform of its
/// own, because lavapipe (Mesa 25.0) multiplies a BLAS transform's offset by the fourth count.
/// Models fill the fourth count with the bitangent's sign.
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
    /// Whether rays treat every triangle as opaque. Otherwise each triangle is a candidate that the
    /// shader accepts or not, once. Masked materials need that.
    pub opaque: bool,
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
    /// In `offset_and_flags`: the instance's triangles are candidates that shaders accept or not,
    /// no matter what its BLAS says (`VK_GEOMETRY_INSTANCE_FORCE_NO_OPAQUE_BIT_KHR`). Masked
    /// materials need this.
    pub const NOT_OPAQUE: u32 = 0x8 << 24;
}

/// An acceleration structure and the buffer it lives in.
pub(crate) struct Structure {
    device: Arc<Device>,
    pub(crate) raw: vk::AccelerationStructureKHR,
    pub(crate) address: u64,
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
        let buffer = Buffer::new(device, size, usage, Memory::Gpu, name)?;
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
            _buffer: buffer,
        })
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
        let buffer = Buffer::new(device, size + alignment, usage, Memory::Gpu, name)?;
        let address = buffer.address().next_multiple_of(alignment);
        Ok(Self {
            _buffer: buffer,
            address,
        })
    }
}
