//! An optional Metal intersector for Vulkan devices without ray queries.
//!
//! The exported heap selects the Metal device. No system default device or CPU copy of the
//! ray batch is involved. Only the two graphics batches around the intersector exchange ownership.

use std::ffi::{CStr, c_void};
use std::ptr::{self, NonNull};
use std::sync::Arc;

use ash::vk;
use gg_core::{Error, Result};
use tracing::{info, warn};

use crate::device::Retired;
use crate::{Device, codes, loader, vk_failed, wait::Watch};

// ash 0.38 predates VK_EXT_external_memory_metal. See vulkan_metal.h and vulkan_core.h.
pub(crate) const EXTENSION: &CStr = c"VK_EXT_external_memory_metal";
const HEAP: vk::ExternalMemoryHandleTypeFlags =
    vk::ExternalMemoryHandleTypeFlags::from_raw(0x40000);
const USAGE: vk::BufferUsageFlags = vk::BufferUsageFlags::from_raw(
    vk::BufferUsageFlags::STORAGE_BUFFER.as_raw()
        | vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS.as_raw(),
);

#[repr(C)]
struct MetalHandleInfo {
    kind: vk::StructureType,
    next: *const c_void,
    memory: vk::DeviceMemory,
    handle_type: vk::ExternalMemoryHandleTypeFlags,
}

type GetMetalHandle =
    unsafe extern "system" fn(vk::Device, *const MetalHandleInfo, *mut *mut c_void) -> vk::Result;

#[repr(C)]
struct Placement {
    geometry: usize,
    columns: [[f32; 3]; 4],
}

type Handle = *mut c_void;

unsafe extern "C" {
    fn gg_metal_retain(handle: Handle);
    fn gg_metal_drop(handle: Handle);
    fn gg_metal_buffer(heap: Handle, bytes: usize) -> Handle;
    fn gg_metal_open(buffer: Handle) -> Handle;
    fn gg_metal_triangles(
        tracer: Handle,
        xyz: *const [u16; 3],
        vertices: usize,
        indices: *const u32,
        count: usize,
    ) -> Handle;
    fn gg_metal_instances(
        tracer: Handle,
        placements: *const Placement,
        count: usize,
        work: *mut Handle,
    ) -> Handle;
    fn gg_metal_trace(scene: Handle, buffer: Handle) -> Handle;
    fn gg_metal_wait(work: Handle, ns: i64) -> i32;
}

/// One retained object from metal.mm. The caller of each function fixes the handle's type.
struct Object(NonNull<c_void>);

// SAFETY: Metal objects can be used and released on any thread. Only Metal::build mutates
// triangle descriptors, under an exclusive borrow. Shared instance structures are immutable.
unsafe impl Send for Object {}
// SAFETY: shared references only submit to a thread-safe queue or read immutable handles.
unsafe impl Sync for Object {}

impl Object {
    fn new(raw: Handle, what: &'static str) -> Result<Self> {
        NonNull::new(raw)
            .map(Self)
            .ok_or_else(|| Error::new(codes::GPU_METAL, what))
    }

    fn raw(&self) -> Handle {
        self.0.as_ptr()
    }

    fn wait(self, device: &Device, what: &'static str) -> Result<()> {
        let mut status = 0;
        device.wait(Watch::WORK, "Metal completion", what, |ns| {
            // SAFETY: only a live GGSubmission takes this wait, once up to completion.
            status = unsafe { gg_metal_wait(self.raw(), ns as i64) };
            Ok(status != 0)
        })?;
        if status < 0 {
            return Err(Error::new(
                codes::GPU_METAL,
                format!("Metal failed to {what}"),
            ));
        }
        Ok(())
    }
}

impl Drop for Object {
    fn drop(&mut self) {
        // SAFETY: every non-null handle returned by the bridge transfers one retain.
        unsafe { gg_metal_drop(self.raw()) };
    }
}

/// Indexed triangle structures and the current instance structure on the Vulkan GPU.
pub struct Metal {
    device: Arc<Device>,
    tracer: Object,
    geometry: Vec<Option<Object>>,
    placements: Vec<Placement>,
    instances: Option<Object>,
}

impl Metal {
    /// Opens the intersector only when requested by GG_METAL_REFLECTIONS on a compatible device.
    pub fn open(device: &Arc<Device>) -> Option<Self> {
        if !device.metal_memory {
            return None;
        }
        let _zone = gg_core::zone!("open Metal intersector");
        let tracer = Packets::new(device, 256).and_then(|probe| {
            // SAFETY: the exported buffer is live. The queue retains its device.
            Object::new(
                unsafe { gg_metal_open(probe.metal.raw()) },
                "Metal ray tracing unavailable",
            )
        });
        match tracer {
            Ok(tracer) => {
                info!(gpu = device.name(), "Metal ray intersections enabled");
                Some(Self {
                    device: device.clone(),
                    tracer,
                    geometry: Vec::new(),
                    placements: Vec::new(),
                    instances: None,
                })
            }
            Err(error) => {
                warn!(code = codes::GPU_METAL.as_str(), %error, gpu = device.name(),
                    "Metal unavailable, walking hierarchies");
                None
            }
        }
    }

    /// Stages indexed triangles in counts, keeping primitive IDs in input order.
    ///
    /// # Errors
    ///
    /// - The indices are invalid or Metal can't allocate the inputs.
    pub fn triangles(&mut self, index: u32, xyz: &[[u16; 3]], indices: &[u32]) -> Result<()> {
        let _zone = gg_core::zone!("stage Metal triangles");
        if indices.is_empty()
            || !indices.len().is_multiple_of(3)
            || indices.iter().any(|&i| i as usize >= xyz.len())
        {
            return Err(Error::new(
                codes::GPU_METAL,
                "invalid Metal triangle indices",
            ));
        }
        // SAFETY: both slices cover the specified counts and are copied before return.
        let raw = unsafe {
            gg_metal_triangles(
                self.tracer.raw(),
                xyz.as_ptr(),
                xyz.len(),
                indices.as_ptr(),
                indices.len(),
            )
        };
        let geometry = Object::new(raw, "can't stage Metal triangles")?;
        let at = index as usize;
        if at >= self.geometry.len() {
            self.geometry.resize_with(at + 1, || None);
        }
        self.geometry[at] = Some(geometry);
        Ok(())
    }

    /// Releases a triangle structure. Already built instance structures retain their children.
    pub fn remove(&mut self, index: u32) {
        if let Some(slot) = self.geometry.get_mut(index as usize) {
            *slot = None;
        }
    }

    /// Builds instances in hit order, each from a triangle index and four transform columns.
    ///
    /// # Errors
    ///
    /// - An index has no triangles, or the GPU can't build the structures.
    pub fn build(&mut self, instances: impl Iterator<Item = (u32, [[f32; 3]; 4])>) -> Result<()> {
        let _zone = gg_core::zone!("build Metal instances");
        self.instances = None;
        self.placements.clear();
        for (index, columns) in instances {
            let Some(Some(geometry)) = self.geometry.get(index as usize) else {
                return Err(Error::new(codes::GPU_METAL, "missing Metal triangles"));
            };
            self.placements.push(Placement {
                geometry: geometry.raw().expose_provenance(),
                columns,
            });
        }
        if self.placements.is_empty() {
            return Ok(());
        }
        let mut work = ptr::null_mut();
        // SAFETY: every placement references a live triangle object in geometry. The call copies
        // the placements and retains all children. Only this build can change the descriptors.
        let raw = unsafe {
            gg_metal_instances(
                self.tracer.raw(),
                self.placements.as_ptr(),
                self.placements.len(),
                &mut work,
            )
        };
        let built = Object::new(raw, "can't encode Metal acceleration structures")?;
        Object::new(work, "can't submit Metal acceleration structures")?
            .wait(&self.device, "build Metal acceleration structures")?;
        self.instances = Some(built);
        Ok(())
    }

    /// Discards an obsolete instance structure while keeping the triangles.
    pub fn invalidate(&mut self) {
        self.instances = None;
    }

    /// Whether a batch can intersect the last successful build.
    pub fn ready(&self) -> bool {
        self.instances.is_some()
    }

    pub(crate) fn job(&self, device: &Device, batch: usize) -> Option<Job> {
        device.check_made("Metal instances", self.device.raw().handle());
        let instances = self.instances.as_ref()?;
        // SAFETY: retain the immutable instance structure for this submission. It in turn
        // retains the queue, pipeline and all child structures.
        unsafe { gg_metal_retain(instances.raw()) };
        Some(Job {
            instances: Object(instances.0),
            batch,
        })
    }
}

pub(crate) struct Job {
    instances: Object,
    pub(crate) batch: usize,
}

impl Job {
    pub(crate) fn trace(&self, packets: &Packets) -> Result<()> {
        let _zone = gg_core::zone!("Metal intersections");
        tracing::debug!(bytes = packets.bytes, "Intersecting rays in Metal");
        // SAFETY: the Vulkan release has completed. Both objects belong to this device and
        // remain live until the command buffer finishes, before the Vulkan acquire.
        let raw = unsafe { gg_metal_trace(self.instances.raw(), packets.metal.raw()) };
        Object::new(raw, "can't encode Metal intersections")?
            .wait(&packets.buffer.device, "intersect rays")
    }
}

struct Export {
    device: Arc<Device>,
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
}

impl Drop for Export {
    fn drop(&mut self) {
        self.device
            .retire(Retired::External(self.buffer, self.memory));
    }
}

pub(crate) struct Packets {
    metal: Object,
    buffer: Export,
    pub(crate) address: u64,
    pub(crate) bytes: u64,
}

impl Packets {
    pub(crate) fn new(device: &Arc<Device>, bytes: u64) -> Result<Self> {
        let _zone = gg_core::zone!("export Metal ray buffer");
        let raw = device.raw();
        let instance = device.instance().raw();
        let query = vk::PhysicalDeviceExternalBufferInfo::default()
            .usage(USAGE)
            .handle_type(HEAP);
        let mut props = vk::ExternalBufferProperties::default();
        // SAFETY: the physical device belongs to this instance. Metal memory was enabled.
        unsafe {
            instance.get_physical_device_external_buffer_properties(
                device.physical(),
                &query,
                &mut props,
            )
        };
        let features = props.external_memory_properties.external_memory_features;
        if !features.contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE)
            || features.contains(vk::ExternalMemoryFeatureFlags::DEDICATED_ONLY)
            || bytes > device.buffer_limit()
        {
            return Err(Error::new(
                codes::GPU_METAL,
                "can't export a Metal heap for rays",
            ));
        }
        // SAFETY: the live device enabled VK_EXT_external_memory_metal.
        let get = loader::walking(|| unsafe {
            instance.get_device_proc_addr(raw.handle(), c"vkGetMemoryMetalHandleEXT".as_ptr())
        })
        .ok_or_else(|| Error::new(codes::GPU_METAL, "no vkGetMemoryMetalHandleEXT"))?;
        // SAFETY: GetMetalHandle matches PFN_vkGetMemoryMetalHandleEXT.
        let get: GetMetalHandle = unsafe { std::mem::transmute(get) };
        let mut external = vk::ExternalMemoryBufferCreateInfo::default().handle_types(HEAP);
        let info = vk::BufferCreateInfo::default()
            .size(bytes)
            .usage(USAGE)
            .push_next(&mut external);
        // SAFETY: the flags and handle type are the ones just queried.
        let buffer = unsafe { raw.create_buffer(&info, None) }
            .map_err(vk_failed("vkCreateBuffer", "Metal rays"))?;
        let mut allocation = Export {
            device: device.clone(),
            buffer,
            memory: vk::DeviceMemory::null(),
        };
        // SAFETY: the buffer is live and the physical device belongs to this instance.
        let (requirements, memory) = unsafe {
            device.set_name(buffer, "Metal rays");
            (
                raw.get_buffer_memory_requirements(buffer),
                instance.get_physical_device_memory_properties(device.physical()),
            )
        };
        let index = memory
            .memory_types_as_slice()
            .iter()
            .enumerate()
            .find(|(i, ty)| {
                requirements.memory_type_bits & (1 << i) != 0
                    && ty
                        .property_flags
                        .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
            })
            .ok_or_else(|| Error::new(codes::GPU_METAL, "no device memory for Metal rays"))?
            .0;
        let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(HEAP);
        let mut flags =
            vk::MemoryAllocateFlagsInfo::default().flags(vk::MemoryAllocateFlags::DEVICE_ADDRESS);
        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(index as u32)
            .push_next(&mut export)
            .push_next(&mut flags);
        // SAFETY: size and memory type satisfy the buffer requirements and offset zero is aligned.
        let address = unsafe {
            allocation.memory = raw
                .allocate_memory(&info, None)
                .map_err(vk_failed("vkAllocateMemory", "Metal heap"))?;
            device.set_name(allocation.memory, "Metal heap");
            raw.bind_buffer_memory(buffer, allocation.memory, 0)
                .map_err(vk_failed("vkBindBufferMemory", "Metal rays"))?;
            raw.get_buffer_device_address(&vk::BufferDeviceAddressInfo::default().buffer(buffer))
        };
        let handle = MetalHandleInfo {
            kind: vk::StructureType::from_raw(1_000_602_002),
            next: ptr::null(),
            memory: allocation.memory,
            handle_type: HEAP,
        };
        let mut heap = ptr::null_mut();
        // SAFETY: the allocation was exported for this handle type. Vulkan lends the heap
        // until the allocation goes. The Metal buffer drops first.
        unsafe { get(raw.handle(), &handle, &mut heap) }
            .result()
            .map_err(vk_failed("vkGetMemoryMetalHandleEXT", "Metal heap"))?;
        // SAFETY: the heap is live and the Metal placement matches the Vulkan binding.
        let metal = Object::new(
            unsafe { gg_metal_buffer(heap, bytes as usize) },
            "can't bind Metal rays",
        )?;
        Ok(Self {
            metal,
            buffer: allocation,
            address,
            bytes,
        })
    }

    pub(crate) fn transfer(&self, commands: vk::CommandBuffer, release: bool) {
        let device = &self.buffer.device;
        let compute = vk::PipelineStageFlags2::COMPUTE_SHADER;
        let barrier = vk::BufferMemoryBarrier2::default()
            .buffer(self.buffer.buffer)
            .size(vk::WHOLE_SIZE);
        let barrier = if release {
            barrier
                .src_stage_mask(compute)
                .src_access_mask(vk::AccessFlags2::SHADER_WRITE)
                .src_queue_family_index(device.graphics_family())
                .dst_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
        } else {
            barrier
                .dst_stage_mask(compute)
                .dst_access_mask(vk::AccessFlags2::SHADER_READ)
                .src_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
                .dst_queue_family_index(device.graphics_family())
        };
        let barriers = [barrier];
        let info = vk::DependencyInfo::default().buffer_memory_barriers(&barriers);
        // SAFETY: both command buffers record outside rendering on the graphics family.
        unsafe { device.raw().cmd_pipeline_barrier2(commands, &info) };
    }
}
