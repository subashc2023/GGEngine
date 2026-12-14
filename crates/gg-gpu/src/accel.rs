//! Acceleration structures, for compute shaders' ray queries to traverse.
//!
//! Frames build them ([`Frame::build_blas`], [`Frame::build_tlas`]) before their passes. Only a
//! device with [ray queries](Device::ray_query) has them. On one with
//! [micromaps](Device::micromaps), build passes ([`Build::blas`]) also build BLASes over opacity
//! micromaps, from an [`Opacity`] a pass wrote.
//!
//! [`Frame::build_blas`]: crate::Frame::build_blas
//! [`Frame::build_tlas`]: crate::Frame::build_tlas
//! [`Build::blas`]: crate::Build::blas

use std::ptr;
use std::sync::Arc;

use ash::vk;
use bytemuck::{Pod, Zeroable};
use gg_core::Result;

use crate::buffer::Buffer;
use crate::device::Retired;
use crate::frame::BufferId;
use crate::vma::Memory;
use crate::{Device, GpuBuffer, vk_failed};

/// A bottom-level acceleration structure: a mesh's triangles as rays find them, built once.
///
/// Dropping it retires it until the GPU is done with it.
pub struct Blas {
    pub(crate) structure: Structure,
    /// What it was built over, if anything, which it uses as long as it lives.
    pub(crate) _micromap: Option<Micromap>,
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
    /// Whether rays treat every triangle as opaque. Otherwise each triangle is a candidate that
    /// shaders accept or not, once a ray, except in instances that are [`TlasInstance::OPAQUE`].
    pub opaque: bool,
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
/// - From [`Opacity::indices_at`], a `u32` for each of the BLAS's triangles: the micromap's
///   triangle it takes, its own index.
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

    /// Where the BLAS's triangles' indices into the micromap's start: past the
    /// `VkMicromapTriangleEXT`s.
    pub const fn indices_at(triangles: u32, level: u32) -> u64 {
        Self::triangles_at(triangles, level) + triangles as u64 * 8
    }

    /// The bytes they take from `offset`.
    pub const fn bytes(triangles: u32, level: u32) -> u64 {
        Self::indices_at(triangles, level) + triangles as u64 * 4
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
        let buffer = Buffer::new(device, size, usage, Memory::Gpu, name)?;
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
