//! The logical device with its queues.

mod candidate;

use std::ffi::{CStr, CString};
use std::fmt;
use std::mem::ManuallyDrop;
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use ash::prelude::VkResult;
use ash::{ext, khr, vk};
use gg_core::{Error, Result};
use tracing::{debug, error, info, warn};

use crate::bindless::Bindless;
use crate::capture::{self, Capture, RenderDoc};
use crate::codes;
use crate::image::image_view;
use crate::pipeline_cache::{self, Identity, Refusal};
use crate::vma::{Allocation, Allocator, Memory};
use crate::wait::{self, Waited, Watch};
use crate::{COLOR_RANGE, Instance, Surface, Version, loader, vk_error, vk_failed};
pub use candidate::GpuChoice;
use candidate::{Candidate, pick, ranked};

/// A resource dropped while frames, or copies on the transfer queue, that may use it could still
/// be running on the GPU.
pub(crate) enum Retired {
    Buffer(vk::Buffer, Allocation),
    /// A structure that Metal's rays trace.
    #[cfg(target_os = "macos")]
    MetalStructure(crate::metal::Object),
    #[cfg(target_os = "macos")]
    Semaphore(vk::Semaphore),
    Image(vk::Image, vk::ImageView, Allocation),
    /// An image with a slot in the bindless sets.
    Texture(vk::Image, vk::ImageView, Allocation, u32),
    /// An image made in memory that others share, with its bindless slot, if it has one.
    Alias(vk::Image, vk::ImageView, Option<u32>),
    /// A view of a level of a storage image, with its storage slot in the bindless sets. It's
    /// retired before its image, so it goes first.
    StorageView(vk::ImageView, u32),
    /// Memory that images were made in. It goes once the images are done with.
    Memory(Allocation),
    /// A texture's slot in the bindless sets. It goes apart from the images it showed, which go
    /// once nothing holds them.
    Slot(u32),
    Pipeline(vk::Pipeline),
    /// An acceleration structure. It's retired before the buffer it lives in, so it goes first.
    AccelerationStructure(vk::AccelerationStructureKHR),
    /// A micromap, likewise.
    Micromap(vk::MicromapEXT),
}

/// Frames an unfenced swapchain present semaphore waits before the device drains the graphics
/// queue and destroys it.
const PRESENT_RETIRE_FRAMES: u64 = 4;

/// Retired resources and how far frames and copies have got.
///
/// Each resource comes with the last frame and the last submission of copies that may use it.
#[derive(Default)]
struct Retirement {
    /// Whether a [`Frames`](crate::Frames) has claimed the device's frames. It is set while one
    /// has, or if one that began a frame did.
    claimed: bool,
    /// The last frame that began recording.
    begun: u64,
    /// The last frame the GPU finished. The frames before it finished first.
    finished: u64,
    /// The submission of copies on the transfer queue being recorded, numbered from 1; 0 for
    /// none.
    transfer_recording: u64,
    /// The last submission of copies made, and the last one the GPU finished. The submissions
    /// before it finished first.
    transfers_submitted: u64,
    transfers_finished: u64,
    /// The resources, each with the last frame and the last submission of copies that may use it.
    resources: Vec<(u64, u64, Retired)>,
    /// Swapchain render semaphores retired after unfenced presents, paired with the frame number
    /// after which the graphics queue can be drained to destroy them.
    present_semaphores: Vec<(vk::Semaphore, u64)>,
}

impl Retirement {
    /// The last submission of copies that may use a resource dropped now. It is the one being
    /// recorded, else the last made.
    fn transfer_mark(&self) -> u64 {
        if self.transfer_recording > 0 {
            self.transfer_recording
        } else {
            self.transfers_submitted
        }
    }

    /// Whether the frames and copies up to `frame` and `transfer` have finished.
    fn done(&self, frame: u64, transfer: u64) -> bool {
        frame <= self.finished && transfer <= self.transfers_finished
    }

    /// Keeps `resource` until the last frame begun and the last submission of copies that may use
    /// it have finished. If they have already finished, gives it back to destroy at once.
    fn retire(&mut self, resource: Retired) -> Option<Retired> {
        let (frame, transfer) = (self.begun, self.transfer_mark());
        if self.done(frame, transfer) {
            Some(resource)
        } else {
            self.resources.push((frame, transfer, resource));
            None
        }
    }

    /// Notes that the frame after `frame` began but recorded nothing, so `frame` is again the last
    /// begun.
    ///
    /// The resources retired since can't be used in a frame that recorded nothing, so they retire
    /// with `frame` instead.
    fn unbegin(&mut self, frame: u64) {
        self.begun = frame;
        for (last, _, _) in &mut self.resources {
            *last = (*last).min(frame);
        }
    }

    /// Takes the resources whose frames and copies have all finished, to destroy.
    fn sweep(&mut self) -> impl Iterator<Item = Retired> + '_ {
        let (finished, transfers_finished) = (self.finished, self.transfers_finished);
        let done = move |&mut (frame, transfer, _): &mut (u64, u64, Retired)| {
            frame <= finished && transfer <= transfers_finished
        };
        (self.resources.extract_if(.., done)).map(|(_, _, resource)| resource)
    }
}

/// How meshes and textures reach the GPU's memory.
///
/// It is the GPU's best way, or one a test or measurement asks for. Frames copy meshes and
/// textures a part at a time, within a budget, and draw them once every part is there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UploadPath {
    /// Copied by a queue apart from graphics, beside the frames the GPU renders.
    ///
    /// The frames don't wait for the copies. GPUs with a queue family for transfers, or for
    /// compute, apart from graphics use this way.
    TransferQueue,
    /// Textures written by the CPU straight into their images (host image copy), and buffers
    /// copied by the graphics queue. GPUs without such a family use this way if their drivers say
    /// it costs the GPU nothing in reading the images.
    HostImageCopy,
    /// Copied by the graphics queue, at the start of the frames that take their parts. The other
    /// GPUs use this way.
    GraphicsQueue,
}

/// How much of the GPU's own memory is in use, and how much the driver gives the process before
/// it starts paging. [`Device::memory_budget`] gives it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryBudget {
    pub usage: u64,
    pub budget: u64,
    /// The bytes the engine's own allocations take, as VMA counts them. It leaves out what VMA's
    /// blocks hold free, so it falls as soon as a resource is destroyed.
    pub allocated: u64,
}

impl UploadPath {
    /// Every way, for tests that try each.
    pub const ALL: [Self; 3] = [
        Self::TransferQueue,
        Self::HostImageCopy,
        Self::GraphicsQueue,
    ];
}

impl fmt::Display for UploadPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TransferQueue => "transfer queue",
            Self::HostImageCopy => "host image copy",
            Self::GraphicsQueue => "graphics queue",
        })
    }
}

/// A GPU opened for rendering, with its queues and its memory allocator.
pub struct Device {
    /// The instance, which must outlive the device.
    instance: Arc<Instance>,
    physical: vk::PhysicalDevice,
    raw: ash::Device,
    name: String,
    /// [`Device::gpus`].
    gpus: Vec<String>,
    limits: vk::PhysicalDeviceLimits,
    /// The most bytes a buffer holds ([`Device::buffer_limit`]). Only the GPU tests lower it
    /// ([`Device::limit_buffers`]).
    buffer_limit: AtomicU64,
    /// The GPU and driver the device's pipeline cache data is for.
    identity: Identity,
    /// The cache pipelines are made through, once [`Device::load_pipeline_cache`] has made it.
    /// Destroyed by hand, before the device is.
    pipeline_cache: OnceLock<vk::PipelineCache>,
    /// Whether a pipeline was made that the cache didn't hold.
    pipeline_cache_missed: AtomicBool,
    /// Dropped by hand, before the device is destroyed.
    allocator: ManuallyDrop<Allocator>,
    /// Destroyed by hand, before the device is.
    bindless: Bindless,
    /// The image texture slots show while no texture holds them, with its view and memory: a
    /// texel of transparent black. Destroyed by hand, after the bindless sets.
    stand_in: Option<(vk::Image, vk::ImageView, Allocation)>,
    /// The 4-byte `[0u32]` buffer binding 3 points to before a renderer installs its slot table.
    /// Destroyed by hand, after the bindless sets.
    texture_slots_stand_in: Option<(vk::Buffer, Allocation)>,
    retirement: Mutex<Retirement>,
    /// Last frame known finished on the GPU, mirroring `Retirement::finished` for fast-path checks.
    frames_finished: AtomicU64,
    /// Last transfer submission known finished on the GPU, mirroring
    /// `Retirement::transfers_finished`.
    transfers_finished: AtomicU64,
    /// Set once a wait for the GPU's work passed its deadline ([`Device::hung`]).
    hung: AtomicBool,
    debug_utils: Option<ext::debug_utils::Device>,
    swapchain_fn: Option<khr::swapchain::Device>,
    hdr_metadata_fn: Option<ext::hdr_metadata::Device>,
    /// Whether presents signal fences once done with their semaphores (swapchain maintenance).
    present_fences: bool,
    graphics: Queue,
    /// The queue uploads are copied on, for a device that uploads through a transfer queue.
    transfer: Option<Queue>,
    /// The queue compute passes run on beside the graphics queue. Only a device with a family for
    /// compute apart from graphics and from uploads has it. Otherwise compute passes run on the
    /// graphics queue.
    compute: Option<Queue>,
    /// The families of the queues above, each once.
    ///
    /// Every buffer is shared by all the families, so any queue reads what another wrote once it
    /// has waited for that queue, without a handover. Images belong only to the graphics queue,
    /// except textures the transfer queue fills.
    families: Vec<u32>,
    /// The host image copy functions, for a device that uploads by host image copy.
    host_image_copy_fn: Option<ext::host_image_copy::Device>,
    uploads: UploadPath,
    /// The least a copy to an image moves on the queue that copies textures. It is in texels, or
    /// in blocks of a compressed image.
    copy_granularity: vk::Extent3D,
    /// How many bits of the graphics queue's timestamps count, and of the compute queue's; 0 for
    /// a queue that writes none.
    timestamp_bits: u32,
    compute_timestamp_bits: u32,
    driver_id: vk::DriverId,
    /// Reads the GPU's clock at once, for Tracy's timelines: `vkGetCalibratedTimestampsKHR`, or
    /// its EXT twin. Present with gg-core's `tracy` feature, on a device whose driver can do it.
    calibrated: Option<vk::PFN_vkGetCalibratedTimestampsKHR>,
    /// Which memory heaps are the GPU's own, by their indices' bits.
    device_local_heaps: u32,
    /// RenderDoc, for a device it can capture: a device its layer is active on.
    renderdoc: Option<&'static RenderDoc>,
    mesh_shader_fn: Option<ext::mesh_shader::Device>,
    /// The acceleration structures' functions, for a device that traces rays.
    acceleration_structure_fn: Option<khr::acceleration_structure::Device>,
    #[cfg(target_os = "macos")]
    pub(crate) metal: Option<crate::metal::Tracer>,
    /// Waited for as this drops, after the device is destroyed.
    #[cfg(target_os = "macos")]
    queues: Option<crate::metal::Queues>,
    /// Whether shaders trace by Metal's rays ([`Device::metal_rays`]).
    metal_rays: AtomicBool,
    /// `minAccelerationStructureScratchOffsetAlignment`, for a device that traces rays; else 0.
    scratch_alignment: u64,
    /// The opacity micromaps' functions, for a device whose BLASes take them, and the most
    /// subdivision level of their 4-state micromaps; else 0.
    micromap_fn: Option<ext::opacity_micromap::Device>,
    micromap_level: u32,
    ignores_anisotropic_bias: bool,
}

/// A device queue. Vulkan lets one thread at a time use a queue, hence the lock.
struct Queue {
    family: u32,
    raw: Mutex<Submitted>,
    /// A timeline that each submission to the queue signals after its work.
    ///
    /// Its signal follows all the queue's work before it, so waiting for the queue to idle is a
    /// semaphore wait, which has a timeout. `vkQueueWaitIdle` and `vkDeviceWaitIdle` have none.
    /// Null until [`Device::new`] makes it, and destroyed by hand.
    idle: vk::Semaphore,
}

/// A queue, and the value its last submission signals on the queue's idle timeline.
struct Submitted {
    raw: vk::Queue,
    value: u64,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, Submitted> {
        // A panic while the lock was held leaves the handle and value intact: the value changes
        // only after a submission signals it.
        self.raw.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The most submissions [`Device::submit_to`] makes in one call with the idle timeline's signal.
/// More go in calls of their own before it.
const MOST_SUBMITS: usize = 16;

impl Device {
    /// Opens the GPU `gpu` says among those that support Vulkan 1.4 and, given a surface, can
    /// present to it ([`GpuChoice`]).
    ///
    /// The best is a discrete GPU before an integrated one. Among equals, the one with the most
    /// memory wins.
    ///
    /// - It uploads by `uploads` if given, else by the GPU's best way.
    /// - It draws through mesh shaders as `mesh_shaders` says if given, else if the GPU has them.
    /// - It traces rays from compute shaders as `ray_query` says if given, else if the GPU can.
    /// - It builds BLASes over opacity micromaps as `micromaps` says if given, else if the GPU can
    ///   and traces rays.
    ///
    /// Fails with:
    ///
    /// - `gpu.no_device` if no GPU can run the engine.
    /// - `gpu.no_upload_path` if the GPU hasn't the upload path asked for.
    /// - `gpu.no_mesh_shaders` if it hasn't the mesh shaders asked for.
    /// - `gpu.no_ray_query` if it hasn't the ray queries asked for.
    /// - `gpu.no_micromaps` if it hasn't the micromaps asked for, or traces no rays.
    ///
    /// # Panics
    ///
    /// If `surface` was made by another instance.
    pub fn new(
        instance: &Arc<Instance>,
        gpu: GpuChoice<'_>,
        surface: Option<&Surface>,
        uploads: Option<UploadPath>,
        mesh_shaders: Option<bool>,
        ray_query: Option<bool>,
        micromaps: Option<bool>,
    ) -> Result<Arc<Self>> {
        let _zone = gg_core::zone!();
        if let Some(surface) = surface {
            surface.check_instance(instance);
        }
        // The instance's first enumeration unloads the drivers that found no GPU (`loader`).
        // SAFETY: the instance is live.
        let physicals =
            loader::changing(|| unsafe { instance.raw().enumerate_physical_devices() }).map_err(
                vk_failed("vkEnumeratePhysicalDevices", "the instance's GPUs"),
            )?;
        let candidates: Vec<Candidate> = physicals
            .iter()
            .enumerate()
            .map(|(index, &physical)| Candidate::new(instance, index, physical, surface))
            .collect();
        for candidate in &candidates {
            debug!(
                index = candidate.index,
                name = candidate.name,
                kind = candidate.kind(),
                vulkan = %Version(candidate.api),
                driver = candidate.driver,
                vram_mib = candidate.vram_mib,
                transfer = candidate.transfer,
                compute = candidate.compute,
                host_image_copy = candidate.host_copy.name(),
                ray_query = candidate.ray_query,
                micromap_level = candidate.micromap_level,
                problem = candidate.problem.as_deref(),
                "GPU found"
            );
        }
        let chosen = pick(&candidates, gpu)?;
        let uploads = chosen.upload_path(uploads)?;
        let mesh_shaders = chosen.mesh_shaders(mesh_shaders)?;
        // A Mac's hardware for rays may do in their place, which the device's making shows.
        let wanted_rays = ray_query;
        let asks_metal = cfg!(target_os = "macos") && !chosen.ray_query;
        let ray_query = chosen.ray_query(ray_query.filter(|_| !asks_metal))?;
        let micromaps = chosen.micromaps(micromaps, ray_query)?;
        let physical = chosen.physical;
        let graphics = chosen
            .graphics
            .expect("a GPU without problems has a graphics queue");
        let transfer = chosen
            .transfer
            .filter(|_| uploads == UploadPath::TransferQueue);
        let compute = chosen.compute;
        // A transfer or compute family has no graphics, and the compute family isn't the transfer
        // family, so each is another family.
        let families: Vec<u32> = [Some(graphics), transfer, compute]
            .into_iter()
            .flatten()
            .collect();

        let priorities = [1.0];
        let queue_infos: Vec<_> = (families.iter())
            .map(|&family| {
                vk::DeviceQueueCreateInfo::default()
                    .queue_family_index(family)
                    .queue_priorities(&priorities)
            })
            .collect();
        let calibrated = chosen.calibrated.filter(|_| gg_core::profile::ENABLED);
        let mut extensions = Vec::new();
        if let Some(calibrated) = calibrated {
            extensions.push(calibrated.as_ptr());
        }
        let present_fences = chosen.present_fences.filter(|_| surface.is_some());
        if surface.is_some() {
            extensions.push(vk::KHR_SWAPCHAIN_NAME.as_ptr());
        }
        if let Some(name) = present_fences {
            extensions.push(name.as_ptr());
        }
        let hdr_metadata = chosen.hdr_metadata && surface.is_some();
        if hdr_metadata {
            extensions.push(vk::EXT_HDR_METADATA_NAME.as_ptr());
        }
        if uploads == UploadPath::HostImageCopy {
            extensions.push(vk::EXT_HOST_IMAGE_COPY_NAME.as_ptr());
        }
        // For the memory budget, where the driver reports one.
        if chosen.memory_budget {
            extensions.push(vk::EXT_MEMORY_BUDGET_NAME.as_ptr());
        }
        if mesh_shaders {
            extensions.push(vk::EXT_MESH_SHADER_NAME.as_ptr());
        }
        // Acceleration structures require deferred host operations, though builds here don't
        // defer.
        if ray_query {
            extensions.extend([
                vk::KHR_ACCELERATION_STRUCTURE_NAME.as_ptr(),
                vk::KHR_RAY_QUERY_NAME.as_ptr(),
                vk::KHR_DEFERRED_HOST_OPERATIONS_NAME.as_ptr(),
            ]);
            // The ray tracing pipeline extension is enabled where the GPU has it, without its
            // features. Slang 2025.23.2, the Vulkan SDK 1.4.335's, declares SPV_KHR_ray_tracing in
            // every shader with ray queries. Validation refuses such a shader without the extension
            // (VUID-VkShaderModuleCreateInfo-pCode-08742). This lasts until Slang 2026.11 is
            // required; see docs/PLAN.md's row.
            if chosen.ray_tracing_pipeline {
                extensions.push(vk::KHR_RAY_TRACING_PIPELINE_NAME.as_ptr());
            }
        }
        if micromaps {
            extensions.push(vk::EXT_OPACITY_MICROMAP_NAME.as_ptr());
        }
        // Scalar block layout lets shaders read vertices laid out like `#[repr(C)]` lays them out.
        let mut vulkan12 = bindless_features()
            .timeline_semaphore(true)
            .buffer_device_address(true)
            .scalar_block_layout(true);
        let mut vulkan13 = vk::PhysicalDeviceVulkan13Features::default()
            .dynamic_rendering(true)
            .synchronization2(true);
        let mut host_image_copy =
            vk::PhysicalDeviceHostImageCopyFeaturesEXT::default().host_image_copy(true);
        let mut mesh_shader = vk::PhysicalDeviceMeshShaderFeaturesEXT::default().mesh_shader(true);
        let mut acceleration_structure =
            vk::PhysicalDeviceAccelerationStructureFeaturesKHR::default()
                .acceleration_structure(true);
        let mut ray_query_features =
            vk::PhysicalDeviceRayQueryFeaturesKHR::default().ray_query(true);
        let mut swapchain_maintenance =
            vk::PhysicalDeviceSwapchainMaintenance1FeaturesEXT::default()
                .swapchain_maintenance1(true);
        let mut micromap = vk::PhysicalDeviceOpacityMicromapFeaturesEXT::default().micromap(true);
        // The features below are for, in order: models' textures, which recede from the camera.
        // Passes that render IDs beside colors, whose targets blend apart because integers don't
        // blend. Games' cooked textures, compressed as BC7. Compute shaders that pick storage
        // images from the bindless set by a pushed index. Shadow maps, whose casters between the
        // light and the near plane still cast. Indirect draws whose instances start where their
        // commands say, and a mesh's levels of detail drawn by one call. With mesh shaders, the
        // fragment shaders behind them that read primitives' IDs. With ray queries, shaders that
        // take a TLAS by its 64-bit address.
        let features = vk::PhysicalDeviceFeatures::default()
            .sampler_anisotropy(true)
            .independent_blend(true)
            .texture_compression_bc(true)
            .shader_storage_image_array_dynamic_indexing(true)
            .depth_clamp(true)
            .draw_indirect_first_instance(true)
            .multi_draw_indirect(true)
            .geometry_shader(mesh_shaders)
            .shader_int64(ray_query);
        let mut create_info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queue_infos)
            .enabled_extension_names(&extensions)
            .enabled_features(&features)
            .push_next(&mut vulkan12)
            .push_next(&mut vulkan13);
        if uploads == UploadPath::HostImageCopy {
            create_info = create_info.push_next(&mut host_image_copy);
        }
        if mesh_shaders {
            create_info = create_info.push_next(&mut mesh_shader);
        }
        if ray_query {
            create_info = create_info
                .push_next(&mut acceleration_structure)
                .push_next(&mut ray_query_features);
        }
        if present_fences.is_some() {
            create_info = create_info.push_next(&mut swapchain_maintenance);
        }
        if micromaps {
            create_info = create_info.push_next(&mut micromap);
        }
        let create = || {
            // SAFETY: the physical device came from this instance. Every Vulkan 1.4 device has
            // these features, except some that `Candidate::new` checked: the bindless ones, BC
            // texture compression, depth clamp, host image copy, mesh and geometry shaders, ray
            // queries, acceleration structures, micromaps and 64-bit integers in shaders. Vulkan
            // 1.4 requires sampler anisotropy, independent blending, dynamic indexing of storage
            // images and indirect draws' first instance, and the extensions their features
            // (vk.xml's feature requirements). The create info's pointers outlive the call.
            loader::changing(|| unsafe {
                instance.raw().create_device(physical, &create_info, None)
            })
        };
        // Where making the rest fails, the queues are waited for once the device is destroyed.
        #[cfg(target_os = "macos")]
        let (made, queues, metal) =
            crate::metal::Queues::of(asks_metal && wanted_rays != Some(false), create);
        #[cfg(not(target_os = "macos"))]
        let made = create();
        let raw = made.map_err(vk_failed(
            "vkCreateDevice",
            format_args!("device {:?}, uploading by {uploads}", chosen.name),
        ))?;
        // Finding the functions of the device's extensions walks the loader's lists, here and in
        // the fields below.
        let debug_utils = instance
            .has_debug_utils()
            .then(|| loader::walking(|| ext::debug_utils::Device::new(instance.raw(), &raw)));
        // SAFETY: the device was just made from this physical device, with buffer device
        // addresses and, if the GPU has it, the memory budget extension. `Device` keeps the
        // instance alive and drops the allocator first. The debug utils are the device's.
        let allocator = unsafe {
            Allocator::new(
                instance.entry(),
                instance.raw(),
                physical,
                &raw,
                debug_utils.as_ref(),
                chosen.memory_budget,
                &chosen.name,
            )
        };
        let allocator = match allocator {
            Ok(allocator) => allocator,
            Err(error) => {
                // SAFETY: nothing has been made from the device yet.
                loader::changing(|| unsafe { raw.destroy_device(None) });
                return Err(error);
            }
        };
        // SAFETY: the device has the bindless features, and `Device` destroys the set first.
        let bindless = match unsafe { Bindless::new(&raw, chosen.anisotropy) } {
            Ok(bindless) => bindless,
            Err(error) => {
                drop(allocator);
                // SAFETY: nothing else has been made from the device.
                loader::changing(|| unsafe { raw.destroy_device(None) });
                return Err(error);
            }
        };

        let renderdoc = renderdoc_on(instance, physical);
        let device_local_heaps = (chosen.memory.memory_heaps_as_slice().iter())
            .zip(0..)
            .filter(|(heap, _)| heap.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL))
            .fold(0, |heaps, (_, i)| heaps | 1 << i);
        let copy_granularity = if uploads == UploadPath::TransferQueue {
            chosen.transfer_granularity
        } else {
            chosen.graphics_granularity
        };
        let queue = |family| Queue {
            family,
            raw: Mutex::new(Submitted {
                // SAFETY: the device was created with one queue in each of its families.
                raw: unsafe { raw.get_device_queue(family, 0) },
                value: 0,
            }),
            idle: vk::Semaphore::null(),
        };
        let mut device = Self {
            graphics: queue(graphics),
            transfer: transfer.map(queue),
            compute: compute.map(queue),
            families,
            host_image_copy_fn: (uploads == UploadPath::HostImageCopy).then(|| {
                loader::walking(|| ext::host_image_copy::Device::new(instance.raw(), &raw))
            }),
            uploads,
            copy_granularity,
            timestamp_bits: chosen.timestamp_bits,
            compute_timestamp_bits: chosen.compute_timestamp_bits,
            driver_id: chosen.driver_id,
            calibrated: calibrated.map(|name| {
                loader::walking(|| {
                    if name == vk::KHR_CALIBRATED_TIMESTAMPS_NAME {
                        let functions =
                            khr::calibrated_timestamps::Device::new(instance.raw(), &raw);
                        functions.fp().get_calibrated_timestamps_khr
                    } else {
                        let functions =
                            ext::calibrated_timestamps::Device::new(instance.raw(), &raw);
                        functions.fp().get_calibrated_timestamps_ext
                    }
                })
            }),
            device_local_heaps,
            renderdoc,
            mesh_shader_fn: mesh_shaders
                .then(|| loader::walking(|| ext::mesh_shader::Device::new(instance.raw(), &raw))),
            #[cfg(target_os = "macos")]
            metal,
            #[cfg(target_os = "macos")]
            queues,
            metal_rays: AtomicBool::new(false),
            acceleration_structure_fn: ray_query.then(|| {
                loader::walking(|| khr::acceleration_structure::Device::new(instance.raw(), &raw))
            }),
            scratch_alignment: if ray_query {
                scratch_alignment(instance, physical)
            } else {
                0
            },
            micromap_fn: micromaps.then(|| {
                loader::walking(|| ext::opacity_micromap::Device::new(instance.raw(), &raw))
            }),
            micromap_level: if micromaps { chosen.micromap_level } else { 0 },
            debug_utils,
            swapchain_fn: surface
                .map(|_| loader::walking(|| khr::swapchain::Device::new(instance.raw(), &raw))),
            hdr_metadata_fn: hdr_metadata
                .then(|| loader::walking(|| ext::hdr_metadata::Device::new(instance.raw(), &raw))),
            present_fences: present_fences.is_some(),
            instance: instance.clone(),
            physical,
            name: chosen.name.clone(),
            gpus: ranked(&candidates),
            limits: chosen.limits,
            buffer_limit: AtomicU64::new(chosen.buffer_limit),
            identity: chosen.identity,
            ignores_anisotropic_bias: chosen.ignores_anisotropic_bias(),
            pipeline_cache: OnceLock::new(),
            pipeline_cache_missed: AtomicBool::new(false),
            allocator: ManuallyDrop::new(allocator),
            bindless,
            stand_in: None,
            texture_slots_stand_in: None,
            retirement: Mutex::default(),
            frames_finished: AtomicU64::new(0),
            transfers_finished: AtomicU64::new(0),
            hung: AtomicBool::new(false),
            raw,
        };
        // SAFETY: the device, its queues and the bindless set are live. The set is the device's.
        unsafe {
            device.set_name(device.raw.handle(), &device.name);
            device.set_name(device.graphics.lock().raw, "graphics queue");
            if let Some(transfer) = &device.transfer {
                device.set_name(transfer.lock().raw, "transfer queue");
            }
            if let Some(compute) = &device.compute {
                device.set_name(compute.lock().raw, "compute queue");
            }
            device.bindless.set_names(&device);
        }
        instance.name_through(&device);
        // On failure, the device's drop destroys what was made.
        device.make_idle_timelines()?;
        device.place_stand_in()?;
        let device = Arc::new(device);
        #[cfg(target_os = "macos")]
        (device.metal_rays).store(crate::metal::rewrites(&device), Ordering::Relaxed);
        if !device.metal_rays() {
            // Fails if hardware for rays was asked for, and there's none.
            chosen.ray_query(wanted_rays)?;
        }
        info!(
            name = chosen.name,
            kind = chosen.kind(),
            vulkan = %Version(chosen.api),
            driver = chosen.driver,
            vram_mib = chosen.vram_mib,
            uploads = %uploads,
            compute_queue = compute.is_some(),
            mesh_shaders,
            ray_query,
            metal_rays = device.metal_rays(),
            micromaps,
            memory_budget = chosen.memory_budget,
            present_fences = present_fences.is_some(),
            "GPU selected"
        );
        debug!(graphics, transfer, compute, "Queue families");
        Ok(device)
    }

    /// The GPU's name, such as `NVIDIA GeForce RTX 4090`. The device has it as its debug name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The names of the GPUs a player may choose, as the device opened: the best first.
    ///
    /// They are those that can run the engine, of the best kind among them. So a discrete GPU
    /// hides integrated ones, which `--gpu` can still name.
    pub fn gpus(&self) -> &[String] {
        &self.gpus
    }

    /// How the device uploads meshes and textures.
    pub fn upload_path(&self) -> UploadPath {
        self.uploads
    }

    /// Whether the device draws through mesh shaders. Pipelines whose geometry is a mesh shader
    /// need them.
    pub fn mesh_shaders(&self) -> bool {
        self.mesh_shader_fn.is_some()
    }

    /// Whether its anisotropic samplers ([`Wrap::anisotropic`](crate::Wrap::anisotropic)) ignore a
    /// level's bias
    /// (`SampleBias`), as Apple's GPUs do.
    ///
    /// A shader keeping a scaled view's textures as sharp as at its own size scales the
    /// derivatives there instead (`SampleGrad`).
    pub fn ignores_anisotropic_bias(&self) -> bool {
        self.ignores_anisotropic_bias
    }

    /// The mesh shaders' functions, for a device that draws through them.
    pub(crate) fn mesh_shader_fn(&self) -> Option<&ext::mesh_shader::Device> {
        self.mesh_shader_fn.as_ref()
    }

    /// Whether compute shaders trace rays through acceleration structures (`VK_KHR_ray_query`).
    /// [`Blas`](crate::Blas) and [`Tlas`](crate::Tlas) need it.
    pub fn ray_query(&self) -> bool {
        self.acceleration_structure_fn.is_some()
    }

    /// Whether compute shaders without ray queries trace rays by a Mac's own hardware, in shaders
    /// that mark a ray's steps (`METAL_RAYS` in gg-renderer's `shaders/trace.slang`).
    pub fn metal_rays(&self) -> bool {
        self.metal_rays.load(Ordering::Relaxed)
    }

    /// The acceleration structures' functions.
    ///
    /// # Panics
    ///
    /// If the device has no ray queries.
    pub(crate) fn acceleration_structure_fn(&self) -> &khr::acceleration_structure::Device {
        (self.acceleration_structure_fn.as_ref())
            .expect("only a device with ray queries has acceleration structures")
    }

    /// Whether BLASes take opacity micromaps (`VK_EXT_opacity_micromap`, 4-state): only where
    /// [`Device::ray_query`].
    pub fn micromaps(&self) -> bool {
        self.micromap_fn.is_some()
    }

    /// The most subdivision level of a micromap's triangles: at least 3 where
    /// [`Device::micromaps`], else 0.
    pub fn most_micromap_level(&self) -> u32 {
        self.micromap_level
    }

    /// The micromaps' functions.
    ///
    /// # Panics
    ///
    /// If the device has no micromaps.
    pub(crate) fn micromap_fn(&self) -> &ext::opacity_micromap::Device {
        (self.micromap_fn.as_ref()).expect("only a device with micromaps has micromaps")
    }

    /// What builds' scratch addresses are multiples of; 0 without ray queries.
    pub(crate) fn scratch_alignment(&self) -> u64 {
        self.scratch_alignment
    }

    /// How much of the GPU's own memory is in use, and how much the driver gives this process
    /// before it starts paging.
    ///
    /// The GPU's own memory is its device-local heaps. Usage counts this process and others. The
    /// figures are what the driver reports (`VK_EXT_memory_budget`) as of the frame being
    /// recorded. For a driver that reports none, they are VMA's estimate: 80% of the heaps, and
    /// what VMA allocated itself. An allocation that takes usage past the budget may still
    /// succeed, slowly.
    pub fn memory_budget(&self) -> MemoryBudget {
        let heaps = self.allocator.heap_budgets();
        let mut total = MemoryBudget::default();
        for (i, (usage, budget, allocated)) in heaps.into_iter().enumerate() {
            if self.device_local_heaps & 1 << i != 0 {
                total.usage += usage;
                total.budget += budget;
                total.allocated += allocated;
            }
        }
        total
    }

    /// The least a copy to an image moves on the queue that copies textures
    /// (`minImageTransferGranularity`).
    ///
    /// A copy's offset and size are multiples of it, in texels or compressed blocks, on each axis
    /// except where the copy reaches the image's edge. It is (1, 1, 1) on most queues and on the
    /// host. The host image copy path's textures take the host's. AMD's transfer queues have 16
    /// by 16 by 8.
    pub(crate) fn copy_granularity(&self) -> vk::Extent3D {
        self.copy_granularity
    }

    /// Whether the device can capture its work through RenderDoc. It can if RenderDoc's layer is
    /// active on the GPU, such as in an app run through `renderdoccmd capture`.
    pub fn can_capture(&self) -> bool {
        self.renderdoc.is_some()
    }

    /// Starts capturing the device's work through RenderDoc.
    ///
    /// The capture lasts until it ends, which writes a file, or drops, which discards it. Fails
    /// with `gpu.no_renderdoc` unless the device [can capture](Device::can_capture). Fails with
    /// `gpu.capture_busy` while another capture is under way, such as one F12 started.
    pub fn start_capture(&self) -> Result<Capture<'_>> {
        let Some(renderdoc) = self.renderdoc else {
            let message = format!(
                "device {:?} can't capture: RenderDoc's layer isn't active on it",
                self.name
            );
            return Err(Error::new(codes::GPU_NO_RENDERDOC, message));
        };
        renderdoc.start(self)
    }

    /// Gives the device a pipeline cache and returns whether the cache holds `data`.
    ///
    /// Every pipeline made from then on goes through the cache. The cache holds `data` only if
    /// `data` is what [`Device::pipeline_cache`] gave on a device of the same GPU and driver,
    /// whole. Other data starts the cache empty:
    ///
    /// - Data of another GPU, driver or engine is logged at debug.
    /// - Damaged data gets a `gpu.pipeline_cache` warning. No driver is given damaged data, since
    ///   drivers needn't survive it.
    /// - Data the driver fails to load, such as when out of memory, gets the same warning.
    ///
    /// The warning names `file`, where `data` was read from.
    ///
    /// # Panics
    ///
    /// If the device has a pipeline cache already.
    pub fn load_pipeline_cache(&self, data: &[u8], file: Option<&Path>) -> Result<bool> {
        let _zone = gg_core::zone!();
        assert!(
            self.pipeline_cache.get().is_none(),
            "a device loads its pipeline cache once"
        );
        let mut payload = match pipeline_cache::open(&self.identity, data) {
            Ok(payload) => Some(payload),
            Err(Refusal::Empty) => None,
            Err(Refusal::Foreign(why)) => {
                debug!(gpu = self.name, "Pipeline cache not loaded: {why}");
                None
            }
            Err(Refusal::Damaged(why)) => {
                warn!(
                    code = codes::GPU_PIPELINE_CACHE.as_str(),
                    gpu = self.name,
                    path = shown(file).as_deref(),
                    "{} is damaged: {why}; pipelines are made anew",
                    saved(file)
                );
                None
            }
        };
        let make = |data: &[u8]| {
            let info = vk::PipelineCacheCreateInfo::default().initial_data(data);
            // SAFETY: the device is live. The data, if any, is what vkGetPipelineCacheData gave
            // for this GPU and driver, whole, as its header shows.
            unsafe { self.raw.create_pipeline_cache(&info, None) }
        };
        let cache = match payload.map(make) {
            Some(Ok(cache)) => cache,
            made => {
                if let Some(Err(e)) = made {
                    let cache = format_args!("device {:?}'s pipeline cache", self.name);
                    let error = vk_error("vkCreatePipelineCache", cache, e);
                    warn!(
                        code = codes::GPU_PIPELINE_CACHE.as_str(),
                        gpu = self.name,
                        path = shown(file).as_deref(),
                        "{} can't be loaded: {error:#}; pipelines are made anew",
                        saved(file)
                    );
                    payload = None;
                }
                make(&[]).map_err(vk_failed(
                    "vkCreatePipelineCache",
                    format_args!("device {:?}'s pipeline cache", self.name),
                ))?
            }
        };
        // SAFETY: the cache is live.
        unsafe { self.set_name(cache, "pipeline cache") };
        if self.pipeline_cache.set(cache).is_err() {
            // SAFETY: the cache was just made, and nothing has used it.
            unsafe { self.raw.destroy_pipeline_cache(cache, None) };
            panic!("a device loads its pipeline cache once");
        }
        let loaded_bytes = payload.map_or(0, <[u8]>::len);
        debug!(gpu = self.name, loaded_bytes, "Pipeline cache made");
        Ok(payload.is_some())
    }

    /// What the device's pipeline cache holds, for [`Device::load_pipeline_cache`] in a later run.
    /// `None` if the device has no cache.
    pub fn pipeline_cache(&self) -> Result<Option<Vec<u8>>> {
        let _zone = gg_core::zone!();
        let Some(&cache) = self.pipeline_cache.get() else {
            return Ok(None);
        };
        // SAFETY: the cache is live and the device's. Reading its data needs no exclusive access.
        let payload = unsafe { self.raw.get_pipeline_cache_data(cache) }.map_err(vk_failed(
            "vkGetPipelineCacheData",
            format_args!("device {:?}'s pipeline cache", self.name),
        ))?;
        Ok(Some(pipeline_cache::seal(&self.identity, &payload)))
    }

    /// Whether the device makes pipelines through a cache ([`Device::load_pipeline_cache`]).
    pub fn has_pipeline_cache(&self) -> bool {
        self.pipeline_cache.get().is_some()
    }

    /// Whether the device's pipeline cache may hold more than was loaded into it: a pipeline was
    /// made that the driver doesn't say it held. `false` if the device has no cache.
    pub fn pipeline_cache_grew(&self) -> bool {
        self.has_pipeline_cache() && self.pipeline_cache_missed.load(Ordering::Relaxed)
    }

    /// Notes that a pipeline was made that the driver doesn't say the cache held.
    pub(crate) fn pipeline_cache_missed(&self) {
        self.pipeline_cache_missed.store(true, Ordering::Relaxed);
    }

    /// The pipeline cache pipelines are made through, or null until one is loaded.
    ///
    /// Making pipelines through it needs no lock. The device doesn't enable pipeline cache
    /// control, and without it, caches are synchronized internally.
    pub(crate) fn raw_pipeline_cache(&self) -> vk::PipelineCache {
        self.pipeline_cache.get().copied().unwrap_or_default()
    }

    /// The ash device, for code that breaks the safe API's rules on purpose. Tests that check
    /// validation catches mistakes are one such use. Every call through it is unsafe.
    pub fn raw(&self) -> &ash::Device {
        &self.raw
    }

    /// The device's handle, by which objects tell the device that made them.
    pub(crate) fn handle(&self) -> vk::Device {
        self.raw.handle()
    }

    /// Checks that this device made the object `what` names.
    ///
    /// `made_by` is the handle of the device that made the object. Vulkan lets an object be used
    /// only with the device that made it, and drivers check nothing.
    ///
    /// # Panics
    ///
    /// If another device made it.
    pub(crate) fn check_made(&self, what: &str, made_by: vk::Device) {
        assert!(
            made_by == self.raw.handle(),
            "{what} was made by another device ({made_by:?}) than {} ({:?}), which it's used \
             with; an object is used only with the device that made it",
            self.name,
            self.raw.handle(),
        );
    }

    pub(crate) fn instance(&self) -> &Instance {
        &self.instance
    }

    /// The GPU's limits. What's recorded keeps within them.
    pub(crate) fn limits(&self) -> &vk::PhysicalDeviceLimits {
        &self.limits
    }

    /// The most bytes a buffer holds: the smaller of `maxBufferSize` and
    /// `maxMemoryAllocationSize`, in whole 64 KiB. It's at least 1 GiB, which Vulkan promises of
    /// each.
    pub(crate) fn buffer_limit(&self) -> u64 {
        self.buffer_limit.load(Ordering::Relaxed)
    }

    /// Lowers [`Device::buffer_limit`] to `bytes`, as a GPU of smaller limits has it. It never
    /// raises it.
    pub(crate) fn limit_buffers(&self, bytes: u64) {
        self.buffer_limit.fetch_min(bytes, Ordering::Relaxed);
    }

    /// Waits until the GPU has finished all the work submitted to it, presents aside.
    ///
    /// It waits as [`Watch::WORK`] says: past the deadline, it fails with `gpu.hang`.
    pub(crate) fn wait_idle(&self) -> Result<()> {
        let (mut semaphores, mut values) = ([vk::Semaphore::null(); 3], [0; 3]);
        let mut count = 0;
        let queues = [
            Some(&self.graphics),
            self.transfer.as_ref(),
            self.compute.as_ref(),
        ];
        // A device whose making failed may lack the timelines, and then submitted nothing.
        let made = |queue: &&Queue| queue.idle != vk::Semaphore::null();
        for queue in queues.into_iter().flatten().filter(made) {
            semaphores[count] = queue.idle;
            values[count] = queue.lock().value;
            count += 1;
        }
        if count == 0 {
            return Ok(());
        }
        let subject = format_args!("device {:?}'s queues to idle", self.name);
        self.wait_semaphores(&semaphores[..count], &values[..count], subject)
    }

    /// Waits until each of `semaphores`, timelines, reaches its value of `values`.
    ///
    /// It waits as [`Watch::WORK`] says. `subject` names what's waited for, in messages.
    pub(crate) fn wait_semaphores(
        &self,
        semaphores: &[vk::Semaphore],
        values: &[u64],
        subject: impl fmt::Display,
    ) -> Result<()> {
        self.wait_semaphores_by(Watch::WORK, semaphores, values, subject)
    }

    /// [`Device::wait_semaphores`], waiting as `watch` says.
    pub(crate) fn wait_semaphores_by(
        &self,
        watch: Watch<'_>,
        semaphores: &[vk::Semaphore],
        values: &[u64],
        subject: impl fmt::Display,
    ) -> Result<()> {
        let info = vk::SemaphoreWaitInfo::default()
            .semaphores(semaphores)
            .values(values);
        self.wait(watch, "vkWaitSemaphores", subject, |timeout| {
            // SAFETY: the semaphores are live timelines of the device.
            wait::timed_out(unsafe { self.raw.wait_semaphores(&info, timeout) })
        })
    }

    /// Waits through `wait` in slices, as `watch` says, for the Vulkan call `call`.
    ///
    /// `wait` is as [`wait::sliced`] takes it. A wait still waiting after a slice warns
    /// `gpu.slow_wait`. Past the deadline a work watch fails with `gpu.hang` and marks the device
    /// hung ([`Device::hung`]), while a shown display watch fails with `gpu.display_timeout`
    /// without hanging the device. A work wait on a hung device fails at once.
    pub(crate) fn wait(
        &self,
        watch: Watch<'_>,
        call: &str,
        subject: impl fmt::Display,
        wait: impl FnMut(u64) -> std::result::Result<bool, vk::Result>,
    ) -> Result<()> {
        if watch.fails_device() && self.hung() {
            return Err(Error::new(
                codes::GPU_HANG,
                format!(
                    "{call} for {subject} wasn't tried, because device {:?} hung before",
                    self.name
                ),
            ));
        }
        let slow = |waited: Duration| {
            warn!(
                code = codes::GPU_SLOW_WAIT.as_str(),
                gpu = self.name,
                waited_s = waited.as_secs_f32(),
                "{call} has waited {:.1} s for {subject}",
                waited.as_secs_f32()
            );
        };
        match wait::sliced(watch, wait, slow) {
            Waited::Done => Ok(()),
            Waited::Failed(result) => Err(vk_error(call, &subject, result)),
            Waited::Hung(waited) => {
                if watch.hangs_device {
                    self.hung.store(true, Ordering::Relaxed);
                    Err(Error::new(
                        codes::GPU_HANG,
                        format!(
                            "{call} waited {} s for {subject}, past the deadline: device {:?} hung \
                             without a watchdog to lose it, so what it may still use is leaked",
                            waited.as_secs(),
                            self.name
                        ),
                    ))
                } else {
                    Err(Error::new(
                        codes::GPU_DISPLAY_TIMEOUT,
                        format!(
                            "{call} waited {} s for {subject}, past the deadline while the window \
                             is shown",
                            waited.as_secs()
                        ),
                    ))
                }
            }
        }
    }

    /// Waits as `watch` says for a timeline signal that never comes, for tests of hangs.
    pub(crate) fn miss_a_signal(&self, watch: Watch<'_>) -> Result<()> {
        let mut timeline = vk::SemaphoreTypeCreateInfo::default()
            .semaphore_type(vk::SemaphoreType::TIMELINE)
            .initial_value(0);
        let info = vk::SemaphoreCreateInfo::default().push_next(&mut timeline);
        // SAFETY: the device is live.
        let missed = unsafe { self.raw.create_semaphore(&info, None) }
            .map_err(vk_failed("vkCreateSemaphore", "\"missed signal\""))?;
        // SAFETY: the semaphore is live.
        unsafe { self.set_name(missed, "missed signal") };
        let semaphores = [missed];
        let wait_info = vk::SemaphoreWaitInfo::default()
            .semaphores(&semaphores)
            .values(&[1]);
        let waited = self.wait(watch, "vkWaitSemaphores", "\"missed signal\"", |timeout| {
            // SAFETY: the semaphore is a live timeline.
            wait::timed_out(unsafe { self.raw.wait_semaphores(&wait_info, timeout) })
        });
        // SAFETY: nothing waits on the semaphore any more, and no queue signals it.
        unsafe { self.raw.destroy_semaphore(missed, None) };
        waited
    }

    /// Whether a wait for the GPU's work passed its deadline. Drops then leak what the GPU may
    /// still use, and waits for its work fail at once.
    pub(crate) fn hung(&self) -> bool {
        self.hung.load(Ordering::Relaxed)
    }

    /// Makes each queue's idle timeline.
    fn make_idle_timelines(&mut self) -> Result<()> {
        let queues = [
            (Some(&mut self.graphics), "graphics queue idle"),
            (self.transfer.as_mut(), "transfer queue idle"),
            (self.compute.as_mut(), "compute queue idle"),
        ];
        for (queue, name) in queues {
            let Some(queue) = queue else { continue };
            let mut timeline = vk::SemaphoreTypeCreateInfo::default()
                .semaphore_type(vk::SemaphoreType::TIMELINE)
                .initial_value(0);
            let info = vk::SemaphoreCreateInfo::default().push_next(&mut timeline);
            // SAFETY: the device is live.
            queue.idle = unsafe { self.raw.create_semaphore(&info, None) }
                .map_err(vk_failed("vkCreateSemaphore", format_args!("{name:?}")))?;
            if let Some(debug_utils) = &self.debug_utils
                && let Ok(name) = CString::new(name)
            {
                let info = vk::DebugUtilsObjectNameInfoEXT::default()
                    .object_handle(queue.idle)
                    .object_name(&name);
                #[expect(clippy::let_underscore_must_use, reason = "a name only aids debugging")]
                // SAFETY: the semaphore is live. A name is a debugging aid, so a failure is
                // ignored.
                let _ =
                    loader::walking(|| unsafe { debug_utils.set_debug_utils_object_name(&info) });
            }
        }
        Ok(())
    }

    pub(crate) fn physical(&self) -> vk::PhysicalDevice {
        self.physical
    }

    pub(crate) fn allocator(&self) -> &Allocator {
        &self.allocator
    }

    /// Destroys `resource` once the GPU has finished every frame and every submission of copies
    /// that may use it. If none is running, destroys it at once.
    pub(crate) fn retire(&self, resource: Retired) {
        let retiring_buffer = match &resource {
            Retired::Buffer(buffer, _) => Some(*buffer),
            _ => None,
        };
        let immediate = {
            let mut retirement = self.lock_retirement();
            retirement.finished = retirement
                .finished
                .max(self.frames_finished.load(Ordering::Acquire));
            retirement.transfers_finished = retirement
                .transfers_finished
                .max(self.transfers_finished.load(Ordering::Acquire));
            retirement.retire(resource)
        };
        if let Some(resource) = immediate {
            // SAFETY: every frame that began and every submission of copies has finished. A
            // resource dropped now can't be used in the frames and submissions after them.
            unsafe { self.destroy(resource) };
        } else if let (Some(buffer), Some(&(stand_in, _))) =
            (retiring_buffer, self.texture_slots_stand_in.as_ref())
        {
            self.bindless.retire_texture_slots_if(buffer, stand_in, 4);
        }
    }

    /// Retires a swapchain render semaphore whose unfenced present may still wait on it.
    ///
    /// It is destroyed once [`PRESENT_RETIRE_FRAMES`] later frames finish (or as the device drops),
    /// after draining the graphics queue.
    pub(crate) fn retire_present_semaphore(&self, semaphore: vk::Semaphore) {
        let mut retirement = self.lock_retirement();
        let due = retirement.begun.saturating_add(PRESENT_RETIRE_FRAMES);
        retirement.present_semaphores.push((semaphore, due));
    }

    /// Creates a live semaphore and retires it as an unfenced present semaphore, for GPU tests.
    #[doc(hidden)]
    pub fn retire_test_present_semaphore(&self) -> Result<()> {
        let name = "test retired present semaphore";
        // SAFETY: the device is live.
        let semaphore = unsafe {
            self.raw
                .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
        }
        .map_err(vk_failed("vkCreateSemaphore", format_args!("{name:?}")))?;
        // SAFETY: the semaphore is live.
        unsafe { self.set_name(semaphore, name) };
        self.retire_present_semaphore(semaphore);
        Ok(())
    }

    /// Returns how many retired present semaphores are waiting to be destroyed, for GPU tests.
    #[doc(hidden)]
    pub fn retired_present_semaphores(&self) -> usize {
        self.lock_retirement().present_semaphores.len()
    }

    /// Notes that a [`Frames`](crate::Frames) numbers the device's frames, from 1.
    ///
    /// # Panics
    ///
    /// If a `Frames` already numbers them, or one that began a frame did. Frame numbers would
    /// repeat, and resources retired by them would be destroyed while the GPU may still use them.
    pub(crate) fn claim_frames(&self) {
        let mut retirement = self.lock_retirement();
        assert!(
            !retirement.claimed,
            "a device has one Frames for its whole life"
        );
        retirement.claimed = true;
    }

    /// Notes that the [`Frames`](crate::Frames) that claimed the device's frames is gone.
    ///
    /// A `Frames` that began no frame, such as one whose making failed, numbered none. Another may
    /// then claim the frames.
    pub(crate) fn release_frames(&self) {
        let mut retirement = self.lock_retirement();
        retirement.claimed &= retirement.begun > 0;
    }

    /// Notes that `frame` is beginning, so resources retired from now on may be used in it.
    ///
    /// The one [`Frames`](crate::Frames) that claimed the frames numbers them from 1.
    pub(crate) fn frame_begun(&self, frame: u64) {
        self.lock_retirement().begun = frame;
        self.allocator.set_frame(frame as u32);
    }

    /// Notes that the frame begun after `frame` recorded nothing and won't be submitted, so
    /// `frame` is again the last begun, and the next frame begins under the same number.
    ///
    /// The resources retired since retire with `frame` instead. Those whose frames and copies have
    /// finished are destroyed.
    pub(crate) fn frame_unbegun(&self, frame: u64) {
        let mut retirement = self.lock_retirement();
        retirement.unbegin(frame);
        self.allocator.set_frame(frame as u32);
        self.sweep(&mut retirement);
    }

    /// Notes that the GPU has finished `frame` and the frames before it. Destroys the resources
    /// those frames were the last to use, if the resources' copies have finished too.
    pub(crate) fn frames_finished(&self, frame: u64) {
        let due_semaphores = {
            let mut retirement = self.lock_retirement();
            retirement.finished = retirement.finished.max(frame);
            self.frames_finished
                .store(retirement.finished, Ordering::Release);
            self.sweep(&mut retirement);
            let finished = retirement.finished;
            if retirement.present_semaphores.is_empty()
                || !retirement
                    .present_semaphores
                    .iter()
                    .any(|&(_, due)| due <= finished)
            {
                return;
            }
            retirement
                .present_semaphores
                .extract_if(.., |&mut (_, due)| due <= finished)
                .map(|(semaphore, _)| semaphore)
                .collect::<Vec<_>>()
        };
        self.destroy_present_semaphores(&due_semaphores);
    }

    /// Drains the graphics queue and destroys retired present semaphores, or leaks them with a
    /// warning if the wait fails.
    ///
    /// Waits on the graphics queue's idle timeline under [`Watch::WORK`] before entering
    /// `vkQueueWaitIdle` so a wedged GPU obeys the anti-hang deadline instead of hanging forever.
    /// Callers must drop `self.retirement` before calling this, because it locks `self.graphics`.
    fn destroy_present_semaphores(&self, semaphores: &[vk::Semaphore]) {
        if semaphores.is_empty() || self.hung() {
            return;
        }
        let waited = loop {
            let target = if self.graphics.idle != vk::Semaphore::null() {
                self.graphics.lock().value
            } else {
                0
            };
            if target > 0 {
                let subject = format_args!("device {:?}'s graphics queue to idle", self.name);
                if let Err(error) = self.wait_semaphores(&[self.graphics.idle], &[target], subject)
                {
                    warn!(
                        code = codes::GPU_SEMAPHORES_LEAKED.as_str(),
                        gpu = self.name,
                        count = semaphores.len(),
                        "{error:#}; retired present semaphores are left undestroyed"
                    );
                    return;
                }
            }
            let queue = self.graphics.lock();
            if self.graphics.idle != vk::Semaphore::null() && queue.value != target {
                continue;
            }
            // SAFETY: the device and graphics queue are live, the queue lock is held, and every
            // submission up to `queue.value` has already completed under `Watch::WORK`.
            // `vkQueueWaitIdle` waits for presents submitted to the graphics queue, unlike the
            // timeline semaphore wait in `wait_idle`.
            break unsafe { self.raw.queue_wait_idle(queue.raw) };
        };
        match waited {
            Ok(()) => {
                for &semaphore in semaphores {
                    // SAFETY: `vkQueueWaitIdle` succeeded on the graphics queue, so every present
                    // submitted to it that waited on `semaphore` has finished.
                    unsafe { self.raw.destroy_semaphore(semaphore, None) };
                }
            }
            Err(result) => {
                let error = vk_error(
                    "vkQueueWaitIdle",
                    format_args!("device {:?}'s graphics queue", self.name),
                    result,
                );
                warn!(
                    code = codes::GPU_SEMAPHORES_LEAKED.as_str(),
                    gpu = self.name,
                    count = semaphores.len(),
                    "{error:#}; retired present semaphores are left undestroyed"
                );
            }
        }
    }

    /// Notes that submission `transfer` of copies on the transfer queue began recording, so
    /// resources retired from now on may be used in it. The one [`Frames`](crate::Frames) that
    /// makes the submissions numbers them from 1.
    pub(crate) fn transfer_begun(&self, transfer: u64) {
        self.lock_retirement().transfer_recording = transfer;
    }

    /// Notes that submission `transfer` of copies was made, so resources dropped from now on
    /// can't be used in it, unless another begins.
    pub(crate) fn transfer_submitted(&self, transfer: u64) {
        let mut retirement = self.lock_retirement();
        retirement.transfers_submitted = transfer;
        retirement.transfer_recording = 0;
    }

    /// Notes that the GPU has finished submission `transfer` of copies and the ones before it.
    ///
    /// Destroys the resources those submissions were the last to use, if the resources' frames
    /// have finished too.
    pub(crate) fn transfers_finished(&self, transfer: u64) {
        let mut retirement = self.lock_retirement();
        retirement.transfers_finished = retirement.transfers_finished.max(transfer);
        self.transfers_finished
            .store(retirement.transfers_finished, Ordering::Release);
        self.sweep(&mut retirement);
    }

    /// Destroys the retired resources whose frames and copies have all finished.
    fn sweep(&self, retirement: &mut Retirement) {
        for resource in retirement.sweep() {
            // SAFETY: the frames and copies that may use it have finished.
            unsafe { self.destroy(resource) };
        }
    }

    fn lock_retirement(&self) -> MutexGuard<'_, Retirement> {
        // Destroying a resource doesn't panic midway, so the list is intact after a panic.
        self.retirement
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// # Safety
    ///
    /// The GPU must be done with the resource.
    unsafe fn destroy(&self, resource: Retired) {
        // SAFETY: the caller guarantees the GPU is done with it. Each resource's parts were made
        // together.
        unsafe {
            match resource {
                Retired::Buffer(buffer, allocation) => {
                    if let Some(&(stand_in, _)) = self.texture_slots_stand_in.as_ref() {
                        self.bindless
                            .release_texture_slots_if(&self.raw, buffer, stand_in, 4);
                    }
                    self.allocator.destroy_buffer(buffer, allocation);
                }
                #[cfg(target_os = "macos")]
                Retired::MetalStructure(object) => drop(object),
                #[cfg(target_os = "macos")]
                Retired::Semaphore(semaphore) => self.raw.destroy_semaphore(semaphore, None),
                Retired::Image(image, view, allocation) => {
                    self.raw.destroy_image_view(view, None);
                    self.allocator.destroy_image(image, allocation);
                }
                Retired::Texture(image, view, allocation, slot) => {
                    self.raw.destroy_image_view(view, None);
                    self.allocator.destroy_image(image, allocation);
                    self.bindless.remove(&self.raw, slot);
                }
                Retired::Alias(image, view, slot) => {
                    self.raw.destroy_image_view(view, None);
                    self.raw.destroy_image(image, None);
                    if let Some(slot) = slot {
                        self.bindless.remove(&self.raw, slot);
                    }
                }
                Retired::StorageView(view, slot) => {
                    self.raw.destroy_image_view(view, None);
                    self.bindless.remove_storage(slot);
                }
                Retired::Memory(allocation) => self.allocator.free_memory(allocation),
                Retired::Slot(slot) => self.bindless.remove(&self.raw, slot),
                Retired::Pipeline(pipeline) => self.raw.destroy_pipeline(pipeline, None),
                Retired::AccelerationStructure(structure) => self
                    .acceleration_structure_fn()
                    .destroy_acceleration_structure(structure, None),
                Retired::Micromap(micromap) => {
                    let functions = self.micromap_fn();
                    (functions.fp().destroy_micromap_ext)(
                        functions.device(),
                        micromap,
                        ptr::null(),
                    );
                }
            }
        }
    }

    /// Makes the bindless stand-in, clears it to transparent black and puts it in every texture
    /// slot. It runs once, before any frame.
    fn place_stand_in(&mut self) -> Result<()> {
        let name = "bindless stand-in";
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk::Format::R8G8B8A8_UNORM)
            .extent(vk::Extent3D {
                width: 1,
                height: 1,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST);
        let (image, allocation) = self.allocator.create_image(&info, Memory::Gpu, name)?;
        self.stand_in = Some((image, vk::ImageView::null(), allocation));
        // SAFETY: the image is live.
        unsafe { self.set_name(image, name) };
        let (shape, format) = (vk::ImageViewType::TYPE_2D, vk::Format::R8G8B8A8_UNORM);
        let view = image_view(self, image, shape, format, COLOR_RANGE, name)?;
        if let Some((_, stand_in, _)) = &mut self.stand_in {
            *stand_in = view;
        }
        let slots_name = "texture slots stand-in";
        let families = self.families();
        let slots_info = vk::BufferCreateInfo::default()
            .size(4)
            .usage(vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST);
        let slots_info = if families.len() > 1 {
            slots_info
                .sharing_mode(vk::SharingMode::CONCURRENT)
                .queue_family_indices(families)
        } else {
            slots_info.sharing_mode(vk::SharingMode::EXCLUSIVE)
        };
        let (slots_buffer, slots_alloc) =
            (self.allocator).create_buffer(&slots_info, Memory::Gpu, 1, slots_name)?;
        self.texture_slots_stand_in = Some((slots_buffer, slots_alloc));
        // SAFETY: the buffer is live.
        unsafe { self.set_name(slots_buffer, slots_name) };
        let barrier = |from, to, src: (_, _), dst: (_, _)| {
            vk::ImageMemoryBarrier2::default()
                .src_stage_mask(src.0)
                .src_access_mask(src.1)
                .dst_stage_mask(dst.0)
                .dst_access_mask(dst.1)
                .old_layout(from)
                .new_layout(to)
                .image(image)
                .subresource_range(COLOR_RANGE)
        };
        let none = (vk::PipelineStageFlags2::NONE, vk::AccessFlags2::NONE);
        let cleared = (
            vk::PipelineStageFlags2::CLEAR,
            vk::AccessFlags2::TRANSFER_WRITE,
        );
        let to_clear = [barrier(
            vk::ImageLayout::UNDEFINED,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            none,
            cleared,
        )];
        // Only the graphics queue's passes sample images, and they come later in its submission
        // order.
        let sampled = (
            vk::PipelineStageFlags2::ALL_COMMANDS,
            vk::AccessFlags2::SHADER_SAMPLED_READ,
        );
        let to_sample = [barrier(
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            cleared,
            sampled,
        )];
        let slots_to_read = [vk::BufferMemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::CLEAR)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .dst_access_mask(vk::AccessFlags2::SHADER_STORAGE_READ)
            .buffer(slots_buffer)
            .offset(0)
            .size(4)];
        // SAFETY: the commands move the live image and stand-in buffer to the layouts and states
        // shaders read them in.
        unsafe {
            self.run_once(name, |commands| {
                let raw = &self.raw;
                let dependency = vk::DependencyInfo::default().image_memory_barriers(&to_clear);
                raw.cmd_pipeline_barrier2(commands, &dependency);
                raw.cmd_clear_color_image(
                    commands,
                    image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &vk::ClearColorValue::default(),
                    &[COLOR_RANGE],
                );
                raw.cmd_fill_buffer(commands, slots_buffer, 0, 4, 0);
                let dependency = vk::DependencyInfo::default()
                    .image_memory_barriers(&to_sample)
                    .buffer_memory_barriers(&slots_to_read);
                raw.cmd_pipeline_barrier2(commands, &dependency);
            })?;
        }
        // SAFETY: no frame has been submitted. The view is of a 2D sampled image in the
        // shader-read-only layout, the buffer is a 4-byte zeroed storage buffer, and the device
        // destroys both after the sets.
        unsafe {
            self.bindless.place_stand_in(&self.raw, view);
            self.bindless
                .place_texture_slots(&self.raw, slots_buffer, 4);
        }
        Ok(())
    }

    /// Whether placed bindless texture slot `slot` is free to be reserved again.
    ///
    /// A retired placed slot returns to the bindless pool only after both its last graphics frame
    /// and any in-flight transfer-queue submission have finished.
    pub fn is_placed_slot_free(&self, slot: u32) -> bool {
        self.bindless.is_placed_slot_free(slot)
    }

    pub(crate) fn bindless(&self) -> &Bindless {
        &self.bindless
    }

    pub(crate) fn graphics_family(&self) -> u32 {
        self.graphics.family
    }

    /// How many bits of the graphics queue's timestamps count; 0 for a queue that writes none.
    pub(crate) fn timestamp_bits(&self) -> u32 {
        self.timestamp_bits
    }

    /// How many bits of the compute queue's timestamps count. It is 0 for a queue that writes
    /// none, and without a compute queue.
    pub(crate) fn compute_timestamp_bits(&self) -> u32 {
        self.compute_timestamp_bits
    }

    /// Whether `vkCmdWriteTimestamp2` only latches at render pass boundaries (KosmicKrisp).
    ///
    /// Frames that begin or end with compute work need an empty render pass to latch that
    /// timestamp before or after the work runs.
    pub(crate) fn timestamps_need_render_pass(&self) -> bool {
        // `VK_DRIVER_ID_MESA_KOSMICKRISP` (28, ash 0.38 predates the constant).
        self.driver_id == vk::DriverId::from_raw(28)
    }

    /// Whether a query pool can still have Metal callbacks after its frame timeline signals.
    ///
    /// MoltenVK 1.4.1's `MVKCommandEncoder::finishQueries` keeps raw pool pointers in a Metal
    /// completion handler. The GPU can signal the timeline before that handler runs.
    pub(crate) fn queries_finish_late(&self) -> bool {
        self.driver_id == vk::DriverId::MOLTENVK
    }

    /// Waits for outstanding Metal callbacks before freeing query pools.
    ///
    /// MoltenVK signals a fence on the same queue from a later completion handler
    /// (`MVKQueueCommandBufferSubmission::finish`). If the wait fails, keep the device and
    /// its pools alive. A submitted fence might still be in use too.
    pub(crate) fn finish_queries(&self) -> Result<()> {
        if !self.queries_finish_late() {
            return Ok(());
        }
        let _zone = gg_core::zone!("wait for Metal query callbacks");
        self.wait_for_queue_callbacks(&self.graphics, "graphics")?;
        if let Some(compute) = &self.compute {
            self.wait_for_queue_callbacks(compute, "compute")?;
        }
        Ok(())
    }

    /// A fence-only submission lets the wait obey the work deadline, unlike `vkQueueWaitIdle`.
    fn wait_for_queue_callbacks(&self, queue: &Queue, name: &str) -> Result<()> {
        let subject = format_args!("device {:?}'s {name} queue query callbacks", self.name);
        // SAFETY: the device is live. The new fence is unsignaled.
        let fence = unsafe { self.raw.create_fence(&vk::FenceCreateInfo::default(), None) }
            .map_err(vk_failed("vkCreateFence", subject))?;
        // SAFETY: the fence is live and unused, and the queue lock spans the submission.
        unsafe {
            self.set_c_name(fence, c"query callbacks");
            self.raw.queue_submit2(queue.lock().raw, &[], fence)
        }
        .map_err(vk_failed("vkQueueSubmit2", subject))?;
        self.wait(Watch::WORK, "vkWaitForFences", subject, |timeout| {
            // SAFETY: the submitted fence stays live throughout the wait.
            wait::timed_out(unsafe { self.raw.wait_for_fences(&[fence], true, timeout) })
        })?;
        // SAFETY: the wait succeeded, so the queue has signaled the fence.
        unsafe { self.raw.destroy_fence(fence, None) };
        Ok(())
    }

    /// The transfer queue's family, for a device that uploads through one.
    pub(crate) fn transfer_family(&self) -> Option<u32> {
        self.transfer.as_ref().map(|queue| queue.family)
    }

    /// The compute queue's family, for a device with a compute queue apart from graphics.
    pub(crate) fn compute_family(&self) -> Option<u32> {
        self.compute.as_ref().map(|queue| queue.family)
    }

    /// The families of the device's queues, each once. Every buffer is shared by them.
    pub(crate) fn families(&self) -> &[u32] {
        &self.families
    }

    /// What the GPU's clock reads now, in timestamp ticks, read at once through
    /// `VK_KHR_calibrated_timestamps` or `VK_EXT_calibrated_timestamps`.
    ///
    /// `None` for a device whose driver can't read it so, or without gg-core's `tracy` feature.
    /// Only that feature reads it so. Allocates nothing.
    pub(crate) fn read_clock(&self) -> Option<u64> {
        let calibrated = self.calibrated?;
        let info = vk::CalibratedTimestampInfoKHR::default().time_domain(vk::TimeDomainKHR::DEVICE);
        let (mut timestamp, mut deviation) = (0, 0);
        // SAFETY: the device is live with the extension enabled. Choosing the device checked that
        // its driver calibrates the device's own time domain. The pointers are to one info and
        // one timestamp, as the count says. ash's wrapper would allocate.
        let read =
            unsafe { calibrated(self.raw.handle(), 1, &info, &mut timestamp, &mut deviation) };
        (read == vk::Result::SUCCESS).then_some(timestamp)
    }

    /// The host image copy functions. Only a device that uploads by host image copy has them.
    pub(crate) fn host_image_copy_fn(&self) -> Option<&ext::host_image_copy::Device> {
        self.host_image_copy_fn.as_ref()
    }

    /// The swapchain functions. Only a device opened for a surface has them.
    pub(crate) fn swapchain_fn(&self) -> Option<&khr::swapchain::Device> {
        self.swapchain_fn.as_ref()
    }

    /// What tells a display what HDR frames hold, on a device that can.
    pub(crate) fn hdr_metadata_fn(&self) -> Option<&ext::hdr_metadata::Device> {
        self.hdr_metadata_fn.as_ref()
    }

    /// Whether presents can signal fences once done with their semaphores
    /// (`VkSwapchainPresentFenceInfoEXT`), so a swapchain knows when it may destroy them.
    pub(crate) fn present_fences(&self) -> bool {
        self.present_fences
    }

    /// Submits work to the graphics queue. Its errors call the work `work`.
    ///
    /// # Safety
    ///
    /// The submissions must be valid, and what they use must live until they finish.
    pub(crate) unsafe fn submit(
        &self,
        submits: &[vk::SubmitInfo2<'_>],
        work: impl fmt::Display,
    ) -> Result<()> {
        let work = format_args!("{work} on device {:?}'s graphics queue", self.name);
        // SAFETY: the caller guarantees the submissions.
        unsafe { self.submit_to(&self.graphics, submits, work) }.map(drop)
    }

    /// Submits work to the compute queue. Its errors call the work `work`.
    ///
    /// # Safety
    ///
    /// As for [`Device::submit`].
    ///
    /// # Panics
    ///
    /// If the device has no compute queue.
    pub(crate) unsafe fn submit_compute(
        &self,
        submits: &[vk::SubmitInfo2<'_>],
        work: impl fmt::Display,
    ) -> Result<()> {
        let compute = self.compute.as_ref();
        let queue = compute.expect("only a device with a compute queue submits to one");
        let work = format_args!("{work} on device {:?}'s compute queue", self.name);
        // SAFETY: the caller guarantees the submissions.
        unsafe { self.submit_to(queue, submits, work) }.map(drop)
    }

    /// Submits work to the transfer queue. Its errors call the work `work`.
    ///
    /// # Safety
    ///
    /// As for [`Device::submit`].
    ///
    /// # Panics
    ///
    /// If the device doesn't upload through a transfer queue.
    pub(crate) unsafe fn submit_transfers(
        &self,
        submits: &[vk::SubmitInfo2<'_>],
        work: impl fmt::Display,
    ) -> Result<()> {
        let transfer = self.transfer.as_ref();
        let queue =
            transfer.expect("only a device that uploads through a transfer queue submits to one");
        let work = format_args!("{work} on device {:?}'s transfer queue", self.name);
        // SAFETY: the caller guarantees the submissions.
        unsafe { self.submit_to(queue, submits, work) }.map(drop)
    }

    /// Submits `submits` to `queue`, then a signal of the queue's idle timeline after them.
    /// Returns the value signaled. Its errors call the work `work`.
    ///
    /// After a failed submission, the signal is still submitted, if the queue takes it. So a wait
    /// for the queue to idle covers what was submitted before the failure. It allocates nothing.
    ///
    /// # Safety
    ///
    /// As for [`Device::submit`].
    unsafe fn submit_to(
        &self,
        queue: &Queue,
        submits: &[vk::SubmitInfo2<'_>],
        work: impl fmt::Display,
    ) -> Result<u64> {
        let mut submitted = queue.lock();
        let value = submitted.value + 1;
        let signal = [vk::SemaphoreSubmitInfo::default()
            .semaphore(queue.idle)
            .value(value)
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
        let idle = vk::SubmitInfo2::default().signal_semaphore_infos(&signal);
        // The signal goes in the same call as the last submissions, so the call is one.
        let (first, last) = submits.split_at(submits.len().saturating_sub(MOST_SUBMITS - 1));
        let mut batch = [vk::SubmitInfo2::default(); MOST_SUBMITS];
        batch[..last.len()].copy_from_slice(last);
        batch[last.len()] = idle;
        let raw = submitted.raw;
        // SAFETY: the caller guarantees the submissions. The signal waits for nothing, and its
        // timeline's values rise by one a submission. The lock is held.
        let sent = unsafe {
            if first.is_empty() {
                Ok(())
            } else {
                self.raw.queue_submit2(raw, first, vk::Fence::null())
            }
            .and_then(|()| (self.raw).queue_submit2(raw, &batch[..=last.len()], vk::Fence::null()))
        };
        match sent {
            Ok(()) => {
                submitted.value = value;
                Ok(value)
            }
            Err(e) => {
                // SAFETY: as above.
                if unsafe { self.raw.queue_submit2(raw, &[idle], vk::Fence::null()) }.is_ok() {
                    submitted.value = value;
                }
                Err(vk_error("vkQueueSubmit2", work, e))
            }
        }
    }

    /// Presents through the graphics queue. Each swapchain checked that it can present to that
    /// queue. Returns whether a swapchain is suboptimal.
    ///
    /// # Safety
    ///
    /// The present info must be valid.
    pub(crate) unsafe fn present(&self, info: &vk::PresentInfoKHR<'_>) -> VkResult<bool> {
        let swapchain_fn = self
            .swapchain_fn()
            .expect("only a device opened for a surface presents");
        let queue = self.graphics.lock();
        // SAFETY: the caller guarantees the info; the lock is held.
        unsafe { swapchain_fn.queue_present(queue.raw, info) }
    }

    /// Records commands with `record`, runs them on the graphics queue and waits for them to
    /// finish.
    ///
    /// It is for rare work outside frames, such as reading an image back. The commands and their
    /// errors are named `name`.
    ///
    /// # Safety
    ///
    /// `record` must record valid commands into the command buffer it's given.
    pub(crate) unsafe fn run_once(
        &self,
        name: &str,
        record: impl FnOnce(vk::CommandBuffer),
    ) -> Result<()> {
        let pool_info = vk::CommandPoolCreateInfo::default()
            .flags(vk::CommandPoolCreateFlags::TRANSIENT)
            .queue_family_index(self.graphics.family);
        // SAFETY: the device is live.
        let pool = unsafe { self.raw.create_command_pool(&pool_info, None) }.map_err(vk_failed(
            "vkCreateCommandPool",
            format_args!("command pool {name:?}"),
        ))?;
        let label = self.debug_utils.is_some().then(|| sanitized_c_name(name));
        if let Some(label) = &label {
            // SAFETY: the pool is live.
            unsafe { self.set_c_name(pool, label) };
        }
        let ran = (|| {
            let allocate_info = vk::CommandBufferAllocateInfo::default()
                .command_pool(pool)
                .level(vk::CommandBufferLevel::PRIMARY)
                .command_buffer_count(1);
            let commands_named = format_args!("command buffer {name:?}");
            // SAFETY: the pool is live, and the command buffer is recorded, submitted and waited
            // on in turn. Any debug label opened while recording closes before ending. The caller
            // guarantees what's recorded.
            unsafe {
                let commands = self
                    .raw
                    .allocate_command_buffers(&allocate_info)
                    .map_err(vk_failed("vkAllocateCommandBuffers", commands_named))?[0];
                let begin_info = vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
                self.raw
                    .begin_command_buffer(commands, &begin_info)
                    .map_err(vk_failed("vkBeginCommandBuffer", commands_named))?;
                // Named once begun: RenderDoc forgets a command buffer's name as it's begun.
                if let Some(label) = &label {
                    self.set_c_name(commands, label);
                    self.begin_label(commands, label);
                }
                record(commands);
                if label.is_some() {
                    self.end_label(commands);
                }
                self.raw
                    .end_command_buffer(commands)
                    .map_err(vk_failed("vkEndCommandBuffer", commands_named))?;
                let command_infos =
                    [vk::CommandBufferSubmitInfo::default().command_buffer(commands)];
                let submit = vk::SubmitInfo2::default().command_buffer_infos(&command_infos);
                let submitted = format_args!(
                    "{commands_named} on device {:?}'s graphics queue",
                    self.name
                );
                let value = self.submit_to(&self.graphics, &[submit], submitted)?;
                let idle = [self.graphics.idle];
                self.wait_semaphores(&idle, &[value], submitted)
            }
        })();
        // A hung GPU may still run the commands, so their pool is leaked.
        if !self.hung() {
            // SAFETY: the commands have run, or never started, so the pool is unused.
            unsafe { self.raw.destroy_command_pool(pool, None) };
        }
        ran
    }

    /// Names a Vulkan object, for validation messages and for capture tools such as RenderDoc.
    ///
    /// Uses a stack buffer for names shorter than 128 bytes so naming steady-state or shrinking
    /// objects allocates nothing.
    ///
    /// # Safety
    ///
    /// `handle` must be a live object of this device or its instance.
    pub(crate) unsafe fn set_name(&self, handle: impl vk::Handle, name: &str) {
        if self.debug_utils.is_some() {
            if name.len() < 128 {
                let mut buf = [0u8; 128];
                for (dst, src) in buf.iter_mut().zip(name.bytes()) {
                    *dst = if src == 0 { b'?' } else { src };
                }
                let c_name = CStr::from_bytes_with_nul(&buf[..=name.len()])
                    .expect("NUL bytes were replaced with '?' and terminated with NUL");
                // SAFETY: the caller guarantees the handle.
                unsafe { self.set_c_name(handle, c_name) };
            } else {
                let name = sanitized_c_name(name);
                // SAFETY: the caller guarantees the handle.
                unsafe { self.set_c_name(handle, &name) };
            }
        }
    }

    /// [`Device::set_name`] with a name that's a C string already. It allocates nothing.
    ///
    /// # Safety
    ///
    /// As for [`Device::set_name`].
    pub(crate) unsafe fn set_c_name(&self, handle: impl vk::Handle, name: &CStr) {
        let Some(debug_utils) = &self.debug_utils else {
            return;
        };
        let info = vk::DebugUtilsObjectNameInfoEXT::default()
            .object_handle(handle)
            .object_name(name);
        #[expect(clippy::let_underscore_must_use, reason = "a name only aids debugging")]
        // SAFETY: the caller guarantees the handle. Names are a debugging aid, so a failure to
        // set one is ignored.
        let _ = loader::walking(|| unsafe { debug_utils.set_debug_utils_object_name(&info) });
    }

    /// Names `commands` again, just begun, while the device can capture. RenderDoc forgets a
    /// command buffer's name as it's begun.
    ///
    /// # Safety
    ///
    /// `commands` must be a live command buffer of this device.
    pub(crate) unsafe fn name_begun(&self, commands: vk::CommandBuffer, name: &CStr) {
        if self.can_capture() {
            // SAFETY: the caller guarantees it.
            unsafe { self.set_c_name(commands, name) };
        }
    }

    /// Opens a debug label. Captures and validation messages show it around the commands recorded
    /// inside it.
    ///
    /// # Safety
    ///
    /// `commands` must be recording.
    pub(crate) unsafe fn begin_label(&self, commands: vk::CommandBuffer, name: &CStr) {
        if let Some(debug_utils) = &self.debug_utils {
            let label = vk::DebugUtilsLabelEXT::default().label_name(name);
            // SAFETY: the caller guarantees the command buffer is recording.
            unsafe { debug_utils.cmd_begin_debug_utils_label(commands, &label) };
        }
    }

    /// Closes the debug label [`Device::begin_label`] opened.
    ///
    /// # Safety
    ///
    /// `commands` must be recording, with a label open.
    pub(crate) unsafe fn end_label(&self, commands: vk::CommandBuffer) {
        if let Some(debug_utils) = &self.debug_utils {
            // SAFETY: the caller guarantees it.
            unsafe { debug_utils.cmd_end_debug_utils_label(commands) };
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // Waiting first lets the GPU finish. A device that hung may still use anything made from
        // it, so all of it is leaked, the instance included: destroying the instance before the
        // device breaks Vulkan's rules.
        let waited = self.wait_idle();
        if self.hung() {
            error!(
                code = codes::GPU_HANG_LEAKED.as_str(),
                gpu = self.name,
                "Device {:?} hung, so it and its instance are left undestroyed",
                self.name
            );
            std::mem::forget(self.instance.clone());
            #[cfg(target_os = "macos")]
            std::mem::forget(self.queues.take());
            return;
        }
        if let Err(error) = waited {
            gg_core::log_debug!(error);
        }
        let present_semaphores: Vec<vk::Semaphore> = {
            let mut retirement = self.lock_retirement();
            retirement
                .present_semaphores
                .drain(..)
                .map(|(semaphore, _)| semaphore)
                .collect()
        };
        self.destroy_present_semaphores(&present_semaphores);
        // SAFETY: everything made from the device holds an Arc to it. So only the device, its
        // allocator, its pipeline cache, its bindless set, the queues' idle timelines and retired
        // resources are left. The wait let the GPU finish, unless the device was lost. The set
        // and the allocator go before the device they were made for. Pipelines don't need the
        // cache they were made through.
        unsafe {
            let retired = std::mem::take(&mut self.lock_retirement().resources);
            for (_, _, resource) in retired {
                self.destroy(resource);
            }
            if let Some(&cache) = self.pipeline_cache.get() {
                self.raw.destroy_pipeline_cache(cache, None);
            }
            self.bindless.destroy(&self.raw);
            if let Some((image, view, allocation)) = self.stand_in.take() {
                self.raw.destroy_image_view(view, None);
                self.allocator.destroy_image(image, allocation);
            }
            if let Some((buffer, allocation)) = self.texture_slots_stand_in.take() {
                self.allocator.destroy_buffer(buffer, allocation);
            }
            ManuallyDrop::drop(&mut self.allocator);
            let queues = [
                Some(&self.graphics),
                self.transfer.as_ref(),
                self.compute.as_ref(),
            ];
            for queue in queues.into_iter().flatten() {
                self.raw.destroy_semaphore(queue.idle, None);
            }
            #[cfg(target_os = "macos")]
            if let Some(queues) = &mut self.queues {
                queues.end();
            }
            loader::changing(|| self.raw.destroy_device(None));
        }
    }
}

/// The SPIR-V capabilities a shader may declare on the devices the engine makes.
///
/// They are the capabilities Vulkan 1.4 gives without a feature, and those of the features
/// [`Device::new`] enables on every device. The Vulkan SDK 1.4.335's vk.xml lists them under
/// `spirvcapabilities`. They change with those features.
///
/// A shader that declares another capability needs a feature some device hasn't enabled.
/// Validation reports that in debug builds, and a driver may crash on it in others. The engine's
/// own mesh shaders and the fragment shaders behind them are such shaders.
pub const SHADER_CAPABILITIES: [u32; 17] = [
    0,    // Matrix
    1,    // Shader
    40,   // InputAttachment
    43,   // Sampled1D
    44,   // Image1D
    46,   // SampledBuffer
    47,   // ImageBuffer
    49,   // StorageImageExtendedFormats
    50,   // ImageQuery
    51,   // DerivativeControl
    55,   // StorageImageReadWithoutFormat
    56,   // StorageImageWriteWithoutFormat
    4437, // DeviceGroup
    5301, // ShaderNonUniform
    5302, // RuntimeDescriptorArray, by runtimeDescriptorArray
    5307, // SampledImageArrayNonUniformIndexing, by shaderSampledImageArrayNonUniformIndexing
    5347, // PhysicalStorageBufferAddresses, by bufferDeviceAddress
];

/// The descriptor indexing features that the bindless set needs.
///
/// Vulkan 1.4 doesn't require them, but every desktop driver has them. A device that has
/// `descriptorIndexing` can hold at least 500,000 update-after-bind sampled images, and as many
/// storage images.
fn bindless_features() -> vk::PhysicalDeviceVulkan12Features<'static> {
    vk::PhysicalDeviceVulkan12Features::default()
        .runtime_descriptor_array(true)
        .descriptor_binding_partially_bound(true)
        .descriptor_binding_sampled_image_update_after_bind(true)
        .descriptor_binding_storage_image_update_after_bind(true)
        .descriptor_binding_storage_buffer_update_after_bind(true)
        .descriptor_binding_update_unused_while_pending(true)
        .shader_sampled_image_array_non_uniform_indexing(true)
}

/// Whether a device has `descriptorIndexing` and each feature [`bindless_features`] enables.
fn has_bindless(features: &vk::PhysicalDeviceVulkan12Features<'_>) -> bool {
    [
        features.descriptor_indexing,
        features.runtime_descriptor_array,
        features.descriptor_binding_partially_bound,
        features.descriptor_binding_sampled_image_update_after_bind,
        features.descriptor_binding_storage_image_update_after_bind,
        features.descriptor_binding_storage_buffer_update_after_bind,
        features.descriptor_binding_update_unused_while_pending,
        features.shader_sampled_image_array_non_uniform_indexing,
    ]
    .iter()
    .all(|&feature| feature == vk::TRUE)
}

/// What a GPU with acceleration structures aligns builds' scratch to.
fn scratch_alignment(instance: &Instance, physical: vk::PhysicalDevice) -> u64 {
    let mut structures = vk::PhysicalDeviceAccelerationStructurePropertiesKHR::default();
    let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut structures);
    // SAFETY: the physical device came from this instance and has the extension whose properties
    // these are. The properties outlive the call.
    unsafe {
        (instance.raw()).get_physical_device_properties2(physical, &mut properties);
    }
    u64::from(structures.min_acceleration_structure_scratch_offset_alignment)
}

/// Returns RenderDoc, if its layer is active on the GPU.
///
/// It asks the GPU which tools are active, and logs them at debug. The loader's list of layers
/// can't tell, because it lists RenderDoc's layer whether or not it's active. RenderDoc's library
/// can also be in the process with the layer off.
fn renderdoc_on(instance: &Instance, physical: vk::PhysicalDevice) -> Option<&'static RenderDoc> {
    let raw = instance.raw();
    // SAFETY: the physical device came from this instance and supports Vulkan 1.4, which has the
    // query. The list has room for as many tools as the query counted.
    let tools = unsafe {
        raw.get_physical_device_tool_properties_len(physical)
            .and_then(|len| {
                let mut tools = vec![vk::PhysicalDeviceToolProperties::default(); len];
                raw.get_physical_device_tool_properties(physical, &mut tools)
                    .map(|()| tools)
            })
    }
    .unwrap_or_default();
    let mut active = false;
    for tool in &tools {
        let [name, version, layer] = [
            tool.name_as_c_str(),
            tool.version_as_c_str(),
            tool.layer_as_c_str(),
        ]
        .map(|text| text.map(CStr::to_string_lossy).unwrap_or_default());
        debug!(
            name = %name,
            version = %version,
            layer = %layer,
            purposes = ?tool.purposes,
            "Tool active"
        );
        // RenderDoc 1.45 names itself, but not its layer.
        active |= tool.name_as_c_str() == Ok(c"RenderDoc");
    }
    active.then(capture::renderdoc).flatten()
}

/// Turns `name` into a C string for Vulkan debug names and labels.
///
/// Any embedded NUL byte becomes `?` so debug names are kept instead of dropped.
fn sanitized_c_name(name: &str) -> CString {
    CString::new(name).unwrap_or_else(|_| {
        let bytes: Vec<u8> = name
            .bytes()
            .map(|byte| if byte == 0 { b'?' } else { byte })
            .collect();
        CString::new(bytes).expect("NUL bytes were replaced with '?'")
    })
}

/// `file` as a pipeline cache's warnings name it.
fn shown(file: Option<&Path>) -> Option<String> {
    file.map(|file| file.display().to_string())
}

/// What a pipeline cache's warning calls the cache: the file it was read from, if known.
fn saved(file: Option<&Path>) -> String {
    match file {
        Some(file) => format!("The pipeline cache saved at {}", file.display()),
        None => "The saved pipeline cache".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use ash::vk::Handle;

    use super::*;

    /// The numbers of `resources`, which are pipelines made from those numbers.
    fn numbers(resources: impl Iterator<Item = Retired>) -> Vec<u64> {
        let mut numbers: Vec<u64> = resources
            .map(|resource| match resource {
                Retired::Pipeline(pipeline) => pipeline.as_raw(),
                _ => unreachable!("pipelines alone"),
            })
            .collect();
        numbers.sort_unstable();
        numbers
    }

    /// A resource dropped while nothing runs goes at once.
    ///
    /// A resource dropped while a frame records waits for the frame and for copies, if copies are
    /// recording or were made since the GPU last finished some. A resource dropped with no copies
    /// made since the last finished waits only for the frame.
    #[test]
    fn a_resource_retires_until_both_its_frames_and_its_copies_have_finished() {
        let pipeline = |n: u64| Retired::Pipeline(vk::Pipeline::from_raw(n));
        let mut retirement = Retirement::default();
        assert!(retirement.retire(pipeline(1)).is_some(), "nothing runs");
        // Frame 5 is recording and frame 4 finished; copies submission 3 is recording, 2 was made
        // and 1 finished.
        retirement.begun = 5;
        retirement.finished = 4;
        retirement.transfer_recording = 3;
        retirement.transfers_submitted = 2;
        retirement.transfers_finished = 1;
        assert!(retirement.retire(pipeline(2)).is_none());
        // Submission 3 made: a resource dropped now may still be used in it.
        retirement.transfers_submitted = 3;
        retirement.transfer_recording = 0;
        assert!(retirement.retire(pipeline(3)).is_none());
        // The frame finished, but not the copies: both stay.
        retirement.finished = 5;
        assert!(numbers(retirement.sweep()).is_empty(), "the copies run");
        retirement.transfers_finished = 2;
        assert!(numbers(retirement.sweep()).is_empty(), "submission 3 runs");
        retirement.transfers_finished = 3;
        assert_eq!(numbers(retirement.sweep()), [2, 3]);
        // With submission 3 finished and none made since, a resource waits only for its frame. A
        // resource dropped while copies are recording again waits for those too, even after its
        // frame has finished.
        retirement.begun = 6;
        assert!(retirement.retire(pipeline(4)).is_none());
        retirement.transfer_recording = 4;
        assert!(retirement.retire(pipeline(5)).is_none());
        retirement.finished = 6;
        assert_eq!(numbers(retirement.sweep()), [4]);
        retirement.transfers_submitted = 4;
        retirement.transfer_recording = 0;
        retirement.transfers_finished = 4;
        assert_eq!(numbers(retirement.sweep()), [5]);
        assert!(retirement.resources.is_empty());
    }

    /// What a frame that began but recorded nothing let go of waits only for the frame before.
    #[test]
    fn a_frame_that_recorded_nothing_holds_nothing_it_let_go_of() {
        let pipeline = |n: u64| Retired::Pipeline(vk::Pipeline::from_raw(n));
        let mut retirement = Retirement::default();
        // Frame 4 was submitted and frame 3 finished. Frame 5 begins, lets go of two pipelines,
        // then fails before it records.
        (retirement.begun, retirement.finished) = (4, 3);
        assert!(retirement.retire(pipeline(1)).is_none());
        retirement.begun = 5;
        assert!(retirement.retire(pipeline(2)).is_none());
        retirement.unbegin(4);
        assert_eq!(retirement.begun, 4);
        retirement.finished = 4;
        assert_eq!(numbers(retirement.sweep()), [1, 2]);
        // A resource let go of now goes at once.
        assert!(retirement.retire(pipeline(3)).is_some());
    }

    #[test]
    fn sanitized_c_name_replaces_embedded_nuls_with_question_marks() {
        assert_eq!(sanitized_c_name("").as_c_str(), c"");
        assert_eq!(
            sanitized_c_name("pipeline cache").as_c_str(),
            c"pipeline cache"
        );
        assert_eq!(sanitized_c_name("a\0b").as_c_str(), c"a?b");
        assert_eq!(sanitized_c_name("\0a\0\0b\0").as_c_str(), c"?a??b?");
    }

    #[test]
    fn present_semaphores_retire_after_present_retire_frames() {
        let mut retirement = Retirement {
            begun: 3,
            finished: 3,
            ..Retirement::default()
        };
        let sem = vk::Semaphore::from_raw(42);
        let due = retirement.begun.saturating_add(PRESENT_RETIRE_FRAMES);
        retirement.present_semaphores.push((sem, due));
        assert_eq!(due, 3 + PRESENT_RETIRE_FRAMES);
        // Before `due`, nothing is ready to drain.
        for finished in 3..due {
            assert!(
                !retirement
                    .present_semaphores
                    .iter()
                    .any(|&(_, target)| target <= finished)
            );
        }
        // Once `due` finishes, the semaphore drains cleanly.
        let drained: Vec<_> = retirement
            .present_semaphores
            .extract_if(.., |&mut (_, target)| target <= due)
            .map(|(semaphore, _)| semaphore)
            .collect();
        assert_eq!(drained, [sem]);
        assert!(retirement.present_semaphores.is_empty());
    }
}
