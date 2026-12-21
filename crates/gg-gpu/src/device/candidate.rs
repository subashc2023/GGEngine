//! Choosing a GPU.

use std::ffi::CStr;

use ash::vk;
use gg_core::{Error, Result};
use tracing::warn;

use super::{UploadPath, has_bindless};
use crate::capture;
use crate::codes;
use crate::frame::graph::ImageKind;
use crate::pipeline_cache::Identity;
use crate::{
    Instance, MAX_TEXTURE_SIZE, REQUIRED_VERSION, Surface, Texture, TextureFormat, Version,
};

/// A GPU the loader found, and what keeps the engine from using it, if anything.
pub(super) struct Candidate {
    pub(super) index: usize,
    pub(super) physical: vk::PhysicalDevice,
    pub(super) name: String,
    kind: vk::PhysicalDeviceType,
    pub(super) api: u32,
    pub(super) driver: String,
    pub(super) vram_mib: u64,
    pub(super) limits: vk::PhysicalDeviceLimits,
    /// The most bytes a buffer holds ([`buffer_limit`]).
    pub(super) buffer_limit: u64,
    pub(super) identity: Identity,
    /// A queue family with graphics that can also present to the surface.
    pub(super) graphics: Option<u32>,
    /// A queue family for uploads apart from graphics.
    pub(super) transfer: Option<u32>,
    /// A queue family for compute apart from graphics and `transfer`.
    pub(super) compute: Option<u32>,
    /// The least a copy to or from an image moves on the graphics and transfer families' queues
    /// (`minImageTransferGranularity`). It is in texels, or blocks of a compressed image.
    pub(super) graphics_granularity: vk::Extent3D,
    pub(super) transfer_granularity: vk::Extent3D,
    /// How many bits of the graphics and compute families' timestamps count
    /// (`timestampValidBits`); 0 for none.
    pub(super) timestamp_bits: u32,
    pub(super) compute_timestamp_bits: u32,
    /// The extension through which the driver reads the GPU's clock without a submission, in
    /// the device's own time domain: `VK_KHR_calibrated_timestamps`, else
    /// `VK_EXT_calibrated_timestamps`. `None` for neither.
    pub(super) calibrated: Option<&'static CStr>,
    pub(super) host_copy: HostCopy,
    pub(super) memory: vk::PhysicalDeviceMemoryProperties,
    /// Whether the driver reports each heap's budget (`VK_EXT_memory_budget`).
    pub(super) memory_budget: bool,
    /// Whether swapchains can tell a display what HDR frames hold (`VK_EXT_hdr_metadata`).
    ///
    /// Never on macOS. KosmicKrisp hands the metadata to Core Animation with an optical output
    /// scale of 1, which says scRGB's 1 is 1 nit rather than the desktop's white. Core Animation
    /// would tone map the frame by it.
    pub(super) hdr_metadata: bool,
    /// The extension through which presents signal fences once done with their semaphores:
    /// `VK_KHR_swapchain_maintenance1`, else `VK_EXT_swapchain_maintenance1`, with its feature.
    /// `None` for neither, or without a surface whose instance has surface maintenance.
    pub(super) present_fences: Option<&'static CStr>,
    /// Whether the GPU draws through mesh shaders (`VK_EXT_mesh_shader`), with `geometryShader`.
    pub(super) mesh_shaders: bool,
    /// Whether compute shaders trace rays: `VK_KHR_ray_query` and `VK_KHR_acceleration_structure`,
    /// with `shaderInt64` and packed vertices as builds' input.
    pub(super) ray_query: bool,
    #[cfg(target_os = "macos")]
    pub(super) metal_memory: bool,
    /// Whether the GPU lists `VK_KHR_ray_tracing_pipeline`. Slang before 2026.11 declares that
    /// extension's SPIR-V extension beside ray queries.
    pub(super) ray_tracing_pipeline: bool,
    /// The most subdivision level of its 4-state opacity micromaps (`VK_EXT_opacity_micromap`'s
    /// `maxOpacity4StateSubdivisionLevel`, at least 3), where it has them and ray queries; else 0.
    pub(super) micromap_level: u32,
    /// Whether the GPU's samplers filter anisotropically: every GPU except lavapipe (llvmpipe),
    /// Mesa's CPU driver.
    ///
    /// lavapipe's anisotropic filter returns NaN where a texture coordinate's derivatives are 0.
    /// That happens across triangles whose corners share their coordinates, such as in
    /// flat-colored and palette-textured models. Mesa 25.0, Debian 13's, does this, and CI's GPU
    /// tests run on it: the skinned-mesh test's strips, whose coordinates are all 0, drew black.
    /// Remove once a Mesa release filters them, Debian's among them.
    pub(super) anisotropy: bool,
    /// Whether `vkCmdWriteTimestamp2` only latches at render pass boundaries (KosmicKrisp).
    ///
    /// Frames that begin or end with non-render passes (such as `PathTraced` with raster skipped)
    /// need an empty render pass to latch their start or end timestamp before or after compute
    /// work runs.
    pub(super) timestamps_need_render_pass: bool,
    pub(super) problem: Option<String>,
}

/// Whether a GPU can write the engine's textures from the CPU (host image copy). If it can, also
/// whether its driver says that slows the GPU's reads, such as by turning compression off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HostCopy {
    Unsupported,
    Costly,
    Free,
}

impl HostCopy {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::Costly => "costly",
            Self::Free => "free",
        }
    }
}

impl Candidate {
    pub(super) fn new(
        instance: &Instance,
        index: usize,
        physical: vk::PhysicalDevice,
        surface: Option<&Surface>,
    ) -> Self {
        let raw = instance.raw();
        // SAFETY: the physical device came from this instance.
        let (properties, memory, families, core) = unsafe {
            (
                raw.get_physical_device_properties(physical),
                raw.get_physical_device_memory_properties(physical),
                raw.get_physical_device_queue_family_properties(physical),
                raw.get_physical_device_features(physical),
            )
        };
        let vulkan12 = (properties.api_version >= vk::API_VERSION_1_2).then(|| {
            let mut vulkan12 = vk::PhysicalDeviceVulkan12Features::default();
            let mut features = vk::PhysicalDeviceFeatures2::default().push_next(&mut vulkan12);
            // SAFETY: as above. The 1.2 features are core in Vulkan 1.2.
            unsafe { raw.get_physical_device_features2(physical, &mut features) };
            vulkan12
        });
        let bindless = vulkan12.as_ref().is_some_and(has_bindless);
        let name = properties.device_name_as_c_str().map_or_else(
            |_| format!("GPU {index}"),
            |name| name.to_string_lossy().into_owned(),
        );
        let (driver, driver_id) = if properties.api_version >= vk::API_VERSION_1_2 {
            let mut driver = vk::PhysicalDeviceDriverProperties::default();
            let mut properties2 = vk::PhysicalDeviceProperties2::default().push_next(&mut driver);
            // SAFETY: as above. The driver properties are core in Vulkan 1.2.
            unsafe { raw.get_physical_device_properties2(physical, &mut properties2) };
            let name = driver.driver_name_as_c_str().map(CStr::to_string_lossy);
            let info = driver.driver_info_as_c_str().map(CStr::to_string_lossy);
            let text = format!("{} {}", name.unwrap_or_default(), info.unwrap_or_default());
            (text, driver.driver_id)
        } else {
            let text = format!("{:#x}", properties.driver_version);
            (text, vk::DriverId::default())
        };
        let vram_mib = memory
            .memory_heaps_as_slice()
            .iter()
            .filter(|heap| heap.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL))
            .map(|heap| heap.size)
            .sum::<u64>()
            / (1024 * 1024);
        let presents = |family: u32| {
            surface.is_none_or(|surface| {
                // SAFETY: the physical device and the surface came from this instance.
                unsafe {
                    surface.surface_fn().get_physical_device_surface_support(
                        physical,
                        family,
                        surface.raw(),
                    )
                }
                .unwrap_or(false)
            })
        };
        let graphics = families
            .iter()
            .zip(0u32..)
            .find(|&(family, index)| {
                family.queue_flags.contains(vk::QueueFlags::GRAPHICS) && presents(index)
            })
            .map(|(_, index)| index);
        let transfer = transfer_family(&families);
        let compute = compute_family(&families, transfer);
        let bits = |family: Option<u32>| {
            (family.and_then(|family| families.get(family as usize)))
                .map_or(0, |family| family.timestamp_valid_bits)
        };
        let granularity = |family: Option<u32>| {
            family
                .and_then(|family| families.get(family as usize))
                .map_or(vk::Extent3D::default(), |family| {
                    family.min_image_transfer_granularity
                })
        };
        let extensions = device_extensions(instance, physical);
        // Host image copy's queries use Vulkan 1.3's queries. A device without 1.4 is refused
        // anyway.
        let host_copy = if properties.api_version >= REQUIRED_VERSION {
            host_copy_support(instance, physical, &extensions)
        } else {
            HostCopy::Unsupported
        };
        let problem = if properties.api_version < REQUIRED_VERSION {
            let version = Version(properties.api_version);
            // RenderDoc reports Vulkan 1.2 for a GPU whose buffer addresses it can't capture.
            // Vulkan 1.3 requires buffer addresses.
            let hidden = vulkan12
                .is_some_and(|features| features.buffer_device_address_capture_replay != vk::TRUE)
                && capture::renderdoc().is_some();
            Some(if hidden {
                format!(
                    "reports Vulkan {version} under RenderDoc, which needs \
                     bufferDeviceAddressCaptureReplay to capture buffer addresses, which this GPU \
                     lacks"
                )
            } else {
                format!("supports Vulkan {version}, not 1.4; a newer driver may add it")
            })
        } else if graphics.is_none() && surface.is_some() {
            Some("has no graphics queue that can present to the window".to_owned())
        } else if graphics.is_none() {
            Some("has no graphics queue".to_owned())
        } else if surface.is_some() && !has_extension(&extensions, vk::KHR_SWAPCHAIN_NAME) {
            Some("doesn't support VK_KHR_swapchain".to_owned())
        } else if !bindless {
            Some("doesn't support the descriptor indexing that bindless textures need".to_owned())
        } else if !has_depth(instance, physical) {
            Some(
                "can't render depth into D32_SFLOAT images, sample them by comparison and copy \
                 them, as shadow maps are"
                    .to_owned(),
            )
        } else if core.depth_clamp != vk::TRUE {
            Some("doesn't support depth clamp (depthClamp), which shadow maps need".to_owned())
        } else if core.multi_draw_indirect != vk::TRUE {
            Some(
                "doesn't support several indirect draws in a call (multiDrawIndirect), which a \
                 mesh's levels of detail are drawn by"
                    .to_owned(),
            )
        } else if core.texture_compression_bc != vk::TRUE {
            // Cooked textures are BC7 and BC5. Unlike depth, they need no format query. The feature
            // requires every BC format's images to support sampling, linear filtering and copies
            // into them (Features chapter's textureCompressionBC; Formats chapter's required
            // format support).
            Some(
                "doesn't support BC texture compression (textureCompressionBC), which games' \
                 cooked textures need"
                    .to_owned(),
            )
        } else {
            None
        };
        // Like mesh shaders, the extensions require their features (`accelerationStructure`
        // and `rayQuery`), so those aren't queried. Shaders that take a TLAS by address declare
        // SPIR-V's Int64, which `shaderInt64` gives.
        let ray_query = properties.api_version >= REQUIRED_VERSION
            && [
                vk::KHR_ACCELERATION_STRUCTURE_NAME,
                vk::KHR_RAY_QUERY_NAME,
                vk::KHR_DEFERRED_HOST_OPERATIONS_NAME,
            ]
            .iter()
            .all(|name| has_extension(&extensions, name))
            && core.shader_int64 == vk::TRUE
            && builds_from_packed_vertices(instance, physical);
        // Likewise, the extension requires its `micromap` feature.
        let micromap_level =
            if ray_query && has_extension(&extensions, vk::EXT_OPACITY_MICROMAP_NAME) {
                most_micromap_level(instance, physical)
            } else {
                0
            };
        Self {
            index,
            physical,
            name,
            kind: properties.device_type,
            api: properties.api_version,
            driver,
            vram_mib,
            limits: properties.limits,
            // The queries are Vulkan 1.3's. A device without 1.4 is refused anyway.
            buffer_limit: if properties.api_version >= REQUIRED_VERSION {
                buffer_limit(instance, physical)
            } else {
                MIN_BUFFER_LIMIT
            },
            identity: Identity::new(&properties),
            graphics,
            transfer,
            compute,
            graphics_granularity: granularity(graphics),
            transfer_granularity: granularity(transfer),
            timestamp_bits: bits(graphics),
            compute_timestamp_bits: bits(compute),
            calibrated: calibration(instance, physical, &extensions),
            host_copy,
            memory,
            memory_budget: has_extension(&extensions, vk::EXT_MEMORY_BUDGET_NAME),
            hdr_metadata: !cfg!(target_os = "macos")
                && has_extension(&extensions, vk::EXT_HDR_METADATA_NAME),
            present_fences: surface
                .filter(|_| instance.surface_maintenance())
                .and_then(|_| present_fences(instance, physical, &extensions)),
            // The extension requires its `meshShader` feature (vk.xml's `<feature>` among its
            // requirements), so the feature isn't queried. Under Vulkan SDK 1.4.335's validation
            // layer, the query crashed test runs that open dozens of devices, well after it.
            // A fragment shader behind a mesh shader reads the primitive's ID through SPIR-V's
            // Geometry capability, which `geometryShader` gives.
            mesh_shaders: properties.api_version >= REQUIRED_VERSION
                && has_extension(&extensions, vk::EXT_MESH_SHADER_NAME)
                && core.geometry_shader == vk::TRUE,
            ray_query,
            #[cfg(target_os = "macos")]
            metal_memory: has_extension(&extensions, crate::metal::EXTENSION),
            ray_tracing_pipeline: has_extension(&extensions, vk::KHR_RAY_TRACING_PIPELINE_NAME),
            micromap_level,
            anisotropy: driver_id != vk::DriverId::MESA_LLVMPIPE,
            // `VK_DRIVER_ID_MESA_KOSMICKRISP` (28; ash 0.38 predates the constant).
            timestamps_need_render_pass: driver_id == vk::DriverId::from_raw(28),
            problem,
        }
    }

    pub(super) fn kind(&self) -> &'static str {
        match self.kind {
            vk::PhysicalDeviceType::DISCRETE_GPU => "discrete",
            vk::PhysicalDeviceType::INTEGRATED_GPU => "integrated",
            vk::PhysicalDeviceType::VIRTUAL_GPU => "virtual",
            vk::PhysicalDeviceType::CPU => "cpu",
            _ => "other",
        }
    }

    /// Whether the GPU draws through mesh shaders: as `wanted` says if given, else if it can.
    ///
    /// Fails with `gpu.no_mesh_shaders` if they're wanted and the GPU has none.
    pub(super) fn mesh_shaders(&self, wanted: Option<bool>) -> Result<bool> {
        match wanted {
            Some(true) if !self.mesh_shaders => {
                let message = format!(
                    "mesh shaders were asked for, but {} has none (VK_EXT_mesh_shader), or no \
                     geometryShader, by which their fragments read their primitives' IDs",
                    self.name
                );
                Err(Error::new(codes::GPU_NO_MESH_SHADERS, message))
            }
            Some(wanted) => Ok(wanted),
            None => Ok(self.mesh_shaders),
        }
    }

    /// Whether the GPU's anisotropic samplers ignore a level's bias, as Apple's do. Samplers that
    /// don't filter anisotropically ([`anisotropy`](Self::anisotropy)) take it.
    pub(super) fn ignores_anisotropic_bias(&self) -> bool {
        self.anisotropy && self.identity.vendor == APPLE
    }

    /// Whether compute shaders trace rays: as `wanted` says if given, else if the GPU can.
    ///
    /// Fails with `gpu.no_ray_query` if they're wanted and the GPU can't.
    pub(super) fn ray_query(&self, wanted: Option<bool>) -> Result<bool> {
        match wanted {
            Some(true) if !self.ray_query => {
                let message = format!(
                    "ray queries were asked for, but {} hasn't them (VK_KHR_ray_query and \
                     VK_KHR_acceleration_structure), shaderInt64, or R16G16B16A16_UNORM as \
                     acceleration-structure vertices",
                    self.name
                );
                Err(Error::new(codes::GPU_NO_RAY_QUERY, message))
            }
            Some(wanted) => Ok(wanted),
            None => Ok(self.ray_query),
        }
    }

    /// Whether BLASes take opacity micromaps: as `wanted` says, else if the GPU can; never where
    /// the device traces no rays, as `ray_query` says.
    ///
    /// Fails with `gpu.no_micromaps` if they're wanted and the GPU hasn't them or traces no rays.
    pub(super) fn micromaps(&self, wanted: Option<bool>, ray_query: bool) -> Result<bool> {
        let can = ray_query && self.micromap_level > 0;
        match wanted {
            Some(true) if !can => {
                let message = if ray_query {
                    format!(
                        "opacity micromaps were asked for, but {} hasn't them \
                         (VK_EXT_opacity_micromap)",
                        self.name
                    )
                } else {
                    "opacity micromaps were asked for without ray queries, which they need"
                        .to_owned()
                };
                Err(Error::new(codes::GPU_NO_MICROMAPS, message))
            }
            Some(wanted) => Ok(wanted),
            None => Ok(can),
        }
    }

    /// How strongly the GPU's kind is preferred: discrete, integrated, virtual, then the rest.
    fn rank(&self) -> u8 {
        match self.kind {
            vk::PhysicalDeviceType::DISCRETE_GPU => 3,
            vk::PhysicalDeviceType::INTEGRATED_GPU => 2,
            vk::PhysicalDeviceType::VIRTUAL_GPU => 1,
            _ => 0,
        }
    }

    /// How the GPU uploads.
    ///
    /// It uploads by `wanted` if given. Otherwise it uploads through a transfer queue if it has
    /// one, else by host image copy if that's free, else through the graphics queue.
    pub(super) fn upload_path(&self, wanted: Option<UploadPath>) -> Result<UploadPath> {
        let Some(wanted) = wanted else {
            return Ok(if self.transfer.is_some() {
                UploadPath::TransferQueue
            } else if self.host_copy == HostCopy::Free {
                UploadPath::HostImageCopy
            } else {
                UploadPath::GraphicsQueue
            });
        };
        let missing = match wanted {
            UploadPath::TransferQueue if self.transfer.is_none() => {
                "has no queue family for transfers apart from graphics"
            }
            UploadPath::HostImageCopy if self.host_copy == HostCopy::Unsupported => {
                "can't write every texture format from the CPU"
            }
            _ => return Ok(wanted),
        };
        let message = format!(
            "uploads by {wanted} were asked for, but {} {missing}",
            self.name
        );
        Err(Error::new(codes::GPU_NO_UPLOAD_PATH, message))
    }
}

/// Whether a device renders depth into D32_SFLOAT, samples it by comparison, like shadow maps do,
/// and copies it, as cached shadow maps are.
///
/// D32_SFLOAT is the depth images' format. Vulkan requires rendering depth into D32_SFLOAT or
/// X8_D24_UNORM_PACK32, and requires comparison sampling of no format. Nearly every device has
/// both anyway: AMD's have no 24-bit depth, and Apple's GPUs have 32-bit float depth everywhere.
/// Called for Vulkan 1.3 or later, whose format properties tell the comparison.
fn has_depth(instance: &Instance, physical: vk::PhysicalDevice) -> bool {
    let mut features3 = vk::FormatProperties3::default();
    let mut properties = vk::FormatProperties2::default().push_next(&mut features3);
    // SAFETY: the physical device came from this instance, whose Vulkan 1.3 has format properties
    // 3, and the properties outlive the call.
    unsafe {
        instance.raw().get_physical_device_format_properties2(
            physical,
            ImageKind::Depth.format(),
            &mut properties,
        );
    }
    let needed = vk::FormatFeatureFlags2::DEPTH_STENCIL_ATTACHMENT
        | vk::FormatFeatureFlags2::SAMPLED_IMAGE
        | vk::FormatFeatureFlags2::SAMPLED_IMAGE_DEPTH_COMPARISON
        | vk::FormatFeatureFlags2::TRANSFER_SRC
        | vk::FormatFeatureFlags2::TRANSFER_DST;
    features3.optimal_tiling_features.contains(needed)
}

/// Apple's PCI vendor ID, which KosmicKrisp gives Apple's GPUs.
const APPLE: u32 = 0x106B;

/// The least `maxBufferSize` and `maxMemoryAllocationSize` Vulkan allows: 1 GiB.
const MIN_BUFFER_LIMIT: u64 = 1 << 30;

/// What a buffer limit is a multiple of: more than any buffer's memory alignment.
///
/// VMA allocates a buffer's memory requirements, its size rounded up to that alignment. In whole
/// 64 KiB, a buffer within the limit stays within `maxMemoryAllocationSize` once rounded, though
/// that needn't be a power of two (RADV's is 0xFFFFFFFC).
const BUFFER_LIMIT_ALIGN: u64 = 64 << 10;

/// The most bytes a buffer holds on a device of Vulkan 1.3 or later ([`buffer_limit_of`]).
fn buffer_limit(instance: &Instance, physical: vk::PhysicalDevice) -> u64 {
    let mut maintenance3 = vk::PhysicalDeviceMaintenance3Properties::default();
    let mut maintenance4 = vk::PhysicalDeviceMaintenance4Properties::default();
    let mut properties = vk::PhysicalDeviceProperties2::default()
        .push_next(&mut maintenance3)
        .push_next(&mut maintenance4);
    // SAFETY: the physical device came from this instance. It has Vulkan 1.3, where both
    // properties are core (since 1.1 and 1.3), and they outlive the call.
    unsafe { (instance.raw()).get_physical_device_properties2(physical, &mut properties) };
    let allocation = maintenance3.max_memory_allocation_size;
    buffer_limit_of(allocation, maintenance4.max_buffer_size)
}

/// The most bytes a buffer holds, given a device's `maxMemoryAllocationSize` and `maxBufferSize`.
///
/// It's the smaller, in whole [`BUFFER_LIMIT_ALIGN`], and at least [`MIN_BUFFER_LIMIT`], which
/// Vulkan promises of each. Vulkan leaves both to the caller. A buffer past `maxBufferSize` breaks
/// a valid-usage rule (VUID-VkBufferCreateInfo-size-06409), and memory past
/// `maxMemoryAllocationSize` may fail to allocate.
fn buffer_limit_of(max_allocation: u64, max_buffer: u64) -> u64 {
    max_allocation.min(max_buffer).max(MIN_BUFFER_LIMIT) & !(BUFFER_LIMIT_ALIGN - 1)
}

/// Whether acceleration structures build from R16G16B16A16_UNORM vertices.
///
/// Models pack their positions so, and BLASes read them in place. Called for Vulkan 1.3 or later,
/// whose format properties tell it.
fn builds_from_packed_vertices(instance: &Instance, physical: vk::PhysicalDevice) -> bool {
    let mut features3 = vk::FormatProperties3::default();
    let mut properties = vk::FormatProperties2::default().push_next(&mut features3);
    // SAFETY: the physical device came from this instance, whose Vulkan 1.3 has format properties
    // 3, and the properties outlive the call.
    unsafe {
        instance.raw().get_physical_device_format_properties2(
            physical,
            vk::Format::R16G16B16A16_UNORM,
            &mut properties,
        );
    }
    (features3.buffer_features)
        .contains(vk::FormatFeatureFlags2::ACCELERATION_STRUCTURE_VERTEX_BUFFER_KHR)
}

/// `VK_KHR_swapchain_maintenance1`'s name, which ash 0.38's headers predate. Its structures alias
/// the EXT extension's.
const KHR_SWAPCHAIN_MAINTENANCE1_NAME: &CStr = c"VK_KHR_swapchain_maintenance1";

/// The swapchain maintenance extension the device lists with its `swapchainMaintenance1`
/// feature, KHR's before EXT's; `None` for neither.
fn present_fences(
    instance: &Instance,
    physical: vk::PhysicalDevice,
    extensions: &[vk::ExtensionProperties],
) -> Option<&'static CStr> {
    let name = [
        KHR_SWAPCHAIN_MAINTENANCE1_NAME,
        vk::EXT_SWAPCHAIN_MAINTENANCE1_NAME,
    ]
    .into_iter()
    .find(|&name| has_extension(extensions, name))?;
    let mut feature = vk::PhysicalDeviceSwapchainMaintenance1FeaturesEXT::default();
    let mut features = vk::PhysicalDeviceFeatures2::default().push_next(&mut feature);
    // SAFETY: the physical device came from this instance, and lists an extension whose features
    // these are.
    unsafe { (instance.raw()).get_physical_device_features2(physical, &mut features) };
    (feature.swapchain_maintenance1 == vk::TRUE).then_some(name)
}

/// The most subdivision level of a GPU's 4-state opacity micromaps. Called for one with
/// `VK_EXT_opacity_micromap`, whose properties these are.
fn most_micromap_level(instance: &Instance, physical: vk::PhysicalDevice) -> u32 {
    let mut micromaps = vk::PhysicalDeviceOpacityMicromapPropertiesEXT::default();
    let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut micromaps);
    // SAFETY: the physical device came from this instance and has the extension whose properties
    // these are; they outlive the call.
    unsafe {
        (instance.raw()).get_physical_device_properties2(physical, &mut properties);
    }
    micromaps.max_opacity4_state_subdivision_level
}

/// The device's extensions; none, if they can't be listed.
fn device_extensions(
    instance: &Instance,
    physical: vk::PhysicalDevice,
) -> Vec<vk::ExtensionProperties> {
    // SAFETY: the physical device came from this instance.
    unsafe {
        instance
            .raw()
            .enumerate_device_extension_properties(physical)
    }
    .unwrap_or_default()
}

fn has_extension(extensions: &[vk::ExtensionProperties], name: &CStr) -> bool {
    extensions
        .iter()
        .any(|extension| extension.extension_name_as_c_str() == Ok(name))
}

/// The queue family uploads go through apart from graphics.
///
/// It is chosen among the families without graphics that can copy. Compute families can copy
/// without saying so. The one doing the fewest other kinds of work wins, then the first.
///
/// - A transfer-only family is the GPU's copy engine.
/// - Sparse binding and protected memory are features, not work, and don't count.
/// - A family whose least image transfer granularity is (0, 0, 0) copies images only whole, a
///   level at a time. It takes no uploads, because textures stream by rows within a frame's budget
///   (VUID-vkCmdCopyBufferToImage-imageOffset-07738). Refusing it leaves [`compute_family`]'s
///   choice for compute passes, so uploads use free host image copies or the graphics queue.
fn transfer_family(families: &[vk::QueueFamilyProperties]) -> Option<u32> {
    let copies = vk::QueueFlags::TRANSFER | vk::QueueFlags::COMPUTE;
    let features = vk::QueueFlags::SPARSE_BINDING | vk::QueueFlags::PROTECTED;
    let whole_only = families.iter().any(|family| {
        let vk::Extent3D {
            width,
            height,
            depth,
        } = family.min_image_transfer_granularity;
        family.queue_count > 0
            && family.queue_flags.intersects(copies)
            && !family.queue_flags.contains(vk::QueueFlags::GRAPHICS)
            && (width == 0 || height == 0 || depth == 0)
    });
    let reserved = whole_only.then(|| compute_family(families, None)).flatten();
    families
        .iter()
        .zip(0u32..)
        .filter(|&(family, index)| {
            let vk::Extent3D {
                width,
                height,
                depth,
            } = family.min_image_transfer_granularity;
            family.queue_count > 0
                && family.queue_flags.intersects(copies)
                && !family.queue_flags.contains(vk::QueueFlags::GRAPHICS)
                && width > 0
                && height > 0
                && depth > 0
                && Some(index) != reserved
        })
        .min_by_key(|&(family, index)| {
            let mut work = family.queue_flags & !features;
            if work.contains(vk::QueueFlags::COMPUTE) {
                work |= vk::QueueFlags::TRANSFER;
            }
            (work.as_raw().count_ones(), index)
        })
        .map(|(_, index)| index)
}

/// The queue family compute passes run on beside the graphics queue.
///
/// It is chosen among the families with compute and without graphics, other than `transfer`'s.
/// The one doing the fewest other kinds of work wins, then the first.
fn compute_family(families: &[vk::QueueFamilyProperties], transfer: Option<u32>) -> Option<u32> {
    let features = vk::QueueFlags::SPARSE_BINDING | vk::QueueFlags::PROTECTED;
    families
        .iter()
        .zip(0u32..)
        .filter(|&(family, index)| {
            family.queue_count > 0
                && family.queue_flags.contains(vk::QueueFlags::COMPUTE)
                && !family.queue_flags.contains(vk::QueueFlags::GRAPHICS)
                && Some(index) != transfer
        })
        .min_by_key(|&(family, index)| {
            let work = family.queue_flags & !features;
            (work.as_raw().count_ones(), index)
        })
        .map(|(_, index)| index)
}

/// The extension through which the driver reads its clock in the device's own time domain:
/// `VK_KHR_calibrated_timestamps` if the device lists it, else `VK_EXT_calibrated_timestamps`.
///
/// The two extensions' functions are the same. `None` if the device lists neither, or its driver
/// can't read the device's time domain.
fn calibration(
    instance: &Instance,
    physical: vk::PhysicalDevice,
    extensions: &[vk::ExtensionProperties],
) -> Option<&'static CStr> {
    let (entry, raw) = (instance.entry(), instance.raw());
    let domains = if has_extension(extensions, vk::KHR_CALIBRATED_TIMESTAMPS_NAME) {
        let functions = ash::khr::calibrated_timestamps::Instance::new(entry, raw);
        // SAFETY: the physical device came from this instance and lists the extension. So the
        // extension's physical-device functions may be called for it.
        let domains = unsafe { functions.get_physical_device_calibrateable_time_domains(physical) };
        (vk::KHR_CALIBRATED_TIMESTAMPS_NAME, domains)
    } else if has_extension(extensions, vk::EXT_CALIBRATED_TIMESTAMPS_NAME) {
        let functions = ash::ext::calibrated_timestamps::Instance::new(entry, raw);
        // SAFETY: as above, for this extension.
        let domains = unsafe { functions.get_physical_device_calibrateable_time_domains(physical) };
        (vk::EXT_CALIBRATED_TIMESTAMPS_NAME, domains)
    } else {
        return None;
    };
    let (name, domains) = domains;
    domains
        .is_ok_and(|domains| domains.contains(&vk::TimeDomainKHR::DEVICE))
        .then_some(name)
}

/// Whether the device can write the engine's textures from the CPU, and at what cost.
///
/// Writing them takes host image copy for every texture format (BC7 and BC5 among them) at every
/// texture size. It must copy into the shader-read-only layout the bindless set declares textures
/// in. Nothing is queried past the extension's name unless the device lists the extension.
fn host_copy_support(
    instance: &Instance,
    physical: vk::PhysicalDevice,
    extensions: &[vk::ExtensionProperties],
) -> HostCopy {
    if !has_extension(extensions, vk::EXT_HOST_IMAGE_COPY_NAME) {
        return HostCopy::Unsupported;
    }
    let raw = instance.raw();
    let mut feature = vk::PhysicalDeviceHostImageCopyFeaturesEXT::default();
    let mut features = vk::PhysicalDeviceFeatures2::default().push_next(&mut feature);
    // SAFETY: the physical device came from this instance, and lists the extension whose
    // features these are.
    unsafe { raw.get_physical_device_features2(physical, &mut features) };
    if feature.host_image_copy != vk::TRUE {
        return HostCopy::Unsupported;
    }
    let mut counted = vk::PhysicalDeviceHostImageCopyPropertiesEXT::default();
    let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut counted);
    // SAFETY: as above. Given no arrays, the call counts the layouts.
    unsafe { raw.get_physical_device_properties2(physical, &mut properties) };
    let mut layouts = vec![vk::ImageLayout::UNDEFINED; counted.copy_dst_layout_count as usize];
    let mut listed =
        vk::PhysicalDeviceHostImageCopyPropertiesEXT::default().copy_dst_layouts(&mut layouts);
    let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut listed);
    // SAFETY: as above. The array has room for as many layouts as the device counted.
    unsafe { raw.get_physical_device_properties2(physical, &mut properties) };
    if !layouts.contains(&vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL) {
        return HostCopy::Unsupported;
    }
    let mut free = true;
    for format in TextureFormat::ALL.map(TextureFormat::raw) {
        let mut format_features = vk::FormatProperties3::default();
        let mut properties = vk::FormatProperties2::default().push_next(&mut format_features);
        // SAFETY: as above. The third format properties are core in Vulkan 1.3.
        unsafe { raw.get_physical_device_format_properties2(physical, format, &mut properties) };
        let host_transfer = vk::FormatFeatureFlags2::HOST_IMAGE_TRANSFER_EXT;
        if !format_features
            .optimal_tiling_features
            .contains(host_transfer)
        {
            return HostCopy::Unsupported;
        }
        let info = vk::PhysicalDeviceImageFormatInfo2::default()
            .format(format)
            .ty(vk::ImageType::TYPE_2D)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(Texture::USAGE | vk::ImageUsageFlags::HOST_TRANSFER_EXT);
        let mut performance = vk::HostImageCopyDevicePerformanceQueryEXT::default();
        let mut properties = vk::ImageFormatProperties2::default().push_next(&mut performance);
        // SAFETY: as above.
        let supported = unsafe {
            raw.get_physical_device_image_format_properties2(physical, &info, &mut properties)
        };
        let largest = properties.image_format_properties.max_extent;
        if supported.is_err()
            || largest.width < MAX_TEXTURE_SIZE
            || largest.height < MAX_TEXTURE_SIZE
        {
            return HostCopy::Unsupported;
        }
        free &= performance.optimal_device_access == vk::TRUE;
    }
    if free {
        HostCopy::Free
    } else {
        HostCopy::Costly
    }
}

/// Which GPU a device opens on ([`Device::new`](super::Device::new)).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpuChoice<'a> {
    /// The best of those that can run the engine.
    #[default]
    Best,
    /// The best of those whose names contain this, ignoring case. If none can run the engine, the
    /// device can't open.
    Named(&'a str),
    /// The one of this name if [`Device::gpus`](super::Device::gpus) lists it. Else the best,
    /// warning `gpu.missing`: a player's choice of an earlier run.
    Preferred(&'a str),
}

/// How a candidate ranks against another: the best-ranked kind, then the most memory, then the
/// first the loader listed.
fn ranking(a: &Candidate, b: &Candidate) -> std::cmp::Ordering {
    (a.rank(), a.vram_mib, b.index).cmp(&(b.rank(), b.vram_mib, a.index))
}

/// The GPUs a player may choose, the best first: those that can run the engine, of the best kind
/// among them.
///
/// So a PC with a discrete GPU offers no integrated one, and one with a GPU offers no CPU
/// renderer, because those run games far slower.
fn offered(candidates: &[Candidate]) -> Vec<&Candidate> {
    let usable = || (candidates.iter()).filter(|candidate| candidate.problem.is_none());
    let best = usable().map(Candidate::rank).max();
    let mut offered: Vec<&Candidate> = usable()
        .filter(|candidate| Some(candidate.rank()) == best)
        .collect();
    offered.sort_by(|a, b| ranking(b, a));
    offered
}

/// The names of the GPUs a player may choose ([`offered`]), the best first.
pub(super) fn ranked(candidates: &[Candidate]) -> Vec<String> {
    (offered(candidates).into_iter())
        .map(|candidate| candidate.name.clone())
        .collect()
}

/// Picks the GPU `choice` says among those without a problem: the best-ranked ([`ranking`]) of
/// those whose names contain the name it gives, or the one it prefers among those [`offered`].
pub(super) fn pick<'a>(
    candidates: &'a [Candidate],
    choice: GpuChoice<'_>,
) -> Result<&'a Candidate> {
    let gpu = match choice {
        GpuChoice::Best => None,
        GpuChoice::Named(gpu) => Some(gpu),
        GpuChoice::Preferred(name) => {
            let named = (offered(candidates).into_iter()).find(|candidate| candidate.name == name);
            if let Some(named) = named {
                return Ok(named);
            }
            warn!(
                code = codes::GPU_MISSING.as_str(),
                gpu = name,
                "The GPU {name:?} that the player chose isn't offered: it's gone, can't run the \
                 engine, or a better kind is there; the engine picks another"
            );
            None
        }
    };
    let wanted = gpu.map(str::to_lowercase);
    let named: Vec<&Candidate> = candidates
        .iter()
        .filter(|candidate| {
            wanted
                .as_deref()
                .is_none_or(|wanted| candidate.name.to_lowercase().contains(wanted))
        })
        .collect();
    let best = named
        .iter()
        .filter(|candidate| candidate.problem.is_none())
        .max_by(|a, b| ranking(a, b));
    if let Some(best) = best {
        return Ok(best);
    }
    let found = || {
        candidates
            .iter()
            .map(|candidate| candidate.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let message = if candidates.is_empty() {
        "the Vulkan loader found no GPU; install a GPU driver that supports Vulkan 1.4".to_owned()
    } else if let (Some(gpu), true) = (gpu, named.is_empty()) {
        format!("no GPU's name contains `{gpu}`; the GPUs are {}", found())
    } else {
        let problems: Vec<String> = named
            .iter()
            .map(|candidate| {
                let problem = candidate.problem.as_deref().unwrap_or_default();
                format!("{} {problem}", candidate.name)
            })
            .collect();
        format!("no GPU can run the engine: {}", problems.join("; "))
    };
    Err(Error::new(codes::GPU_NO_DEVICE, message))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(
        index: usize,
        name: &str,
        kind: vk::PhysicalDeviceType,
        vram_mib: u64,
    ) -> Candidate {
        Candidate {
            index,
            physical: vk::PhysicalDevice::null(),
            name: name.to_owned(),
            kind,
            api: REQUIRED_VERSION,
            driver: String::new(),
            vram_mib,
            limits: vk::PhysicalDeviceLimits::default(),
            buffer_limit: MIN_BUFFER_LIMIT,
            identity: Identity::new(&vk::PhysicalDeviceProperties::default()),
            graphics: Some(0),
            transfer: None,
            compute: None,
            graphics_granularity: vk::Extent3D::default(),
            transfer_granularity: vk::Extent3D::default(),
            timestamp_bits: 64,
            compute_timestamp_bits: 0,
            calibrated: None,
            host_copy: HostCopy::Unsupported,
            memory: vk::PhysicalDeviceMemoryProperties::default(),
            memory_budget: false,
            hdr_metadata: false,
            present_fences: None,
            mesh_shaders: false,
            ray_query: false,
            #[cfg(target_os = "macos")]
            metal_memory: false,
            ray_tracing_pipeline: false,
            micromap_level: 0,
            anisotropy: true,
            timestamps_need_render_pass: false,
            problem: None,
        }
    }

    #[test]
    fn prefers_discrete_then_memory_and_honors_the_name_filter() {
        use vk::PhysicalDeviceType as Kind;
        let mut old = candidate(0, "Old Discrete", Kind::DISCRETE_GPU, 32768);
        old.problem = Some("supports Vulkan 1.3.0, not 1.4".to_owned());
        // The smaller discrete GPU comes first, so that only memory puts the larger ahead of it.
        let candidates = [
            old,
            candidate(1, "NVIDIA GeForce RTX 3050", Kind::DISCRETE_GPU, 8192),
            candidate(2, "AMD Radeon(TM) Graphics", Kind::INTEGRATED_GPU, 512),
            candidate(3, "NVIDIA GeForce RTX 4090", Kind::DISCRETE_GPU, 24000),
            candidate(4, "llvmpipe", Kind::CPU, 0),
        ];
        assert_eq!(pick(&candidates, GpuChoice::Best).unwrap().index, 3);
        assert_eq!(pick(&candidates, GpuChoice::Named("amd")).unwrap().index, 2);
        assert_eq!(
            pick(&candidates, GpuChoice::Named("LLVMPIPE"))
                .unwrap()
                .index,
            4
        );
    }

    /// The GPUs offered are those of the best kind that can run the engine, the best first. A
    /// player's GPU is picked by its whole name where it's offered, else the best.
    #[test]
    fn a_preferred_gpu_is_picked_where_it_is_offered() {
        use vk::PhysicalDeviceType as Kind;
        let mut old = candidate(0, "Old Discrete", Kind::DISCRETE_GPU, 32768);
        old.problem = Some("supports Vulkan 1.3.0, not 1.4".to_owned());
        let mut candidates = vec![
            old,
            candidate(1, "AMD Radeon(TM) Graphics", Kind::INTEGRATED_GPU, 512),
            candidate(2, "llvmpipe", Kind::CPU, 0),
        ];
        let preferred = |candidates: &[Candidate], name| {
            pick(candidates, GpuChoice::Preferred(name)).unwrap().index
        };
        // Without a discrete GPU, the integrated one is offered, and no CPU renderer beside it.
        assert_eq!(ranked(&candidates), ["AMD Radeon(TM) Graphics"]);
        assert_eq!(preferred(&candidates, "llvmpipe"), 1);
        // A discrete GPU hides the others.
        let discrete = |index, name, vram_mib| candidate(index, name, Kind::DISCRETE_GPU, vram_mib);
        candidates.push(discrete(3, "NVIDIA GeForce RTX 4090", 24000));
        candidates.push(discrete(4, "NVIDIA GeForce RTX 3050", 8192));
        let offered = ["NVIDIA GeForce RTX 4090", "NVIDIA GeForce RTX 3050"];
        assert_eq!(ranked(&candidates), offered);
        assert_eq!(preferred(&candidates, "NVIDIA GeForce RTX 3050"), 4);
        assert_eq!(preferred(&candidates, "AMD Radeon(TM) Graphics"), 3);
        // It can't run the engine.
        assert_eq!(preferred(&candidates, "Old Discrete"), 3);
        assert_eq!(preferred(&candidates, "NVIDIA"), 3, "by its whole name");
        assert_eq!(preferred(&candidates, "Gone GPU"), 3);
        // `--gpu` still names a GPU that isn't offered.
        assert_eq!(pick(&candidates, GpuChoice::Named("amd")).unwrap().index, 1);
    }

    #[test]
    fn only_apples_anisotropic_samplers_ignore_a_bias() {
        let mut gpu = candidate(0, "Apple M5 Max", vk::PhysicalDeviceType::INTEGRATED_GPU, 0);
        assert!(!gpu.ignores_anisotropic_bias(), "another vendor's");
        gpu.identity.vendor = APPLE;
        assert!(gpu.ignores_anisotropic_bias());
        gpu.anisotropy = false;
        assert!(
            !gpu.ignores_anisotropic_bias(),
            "without anisotropic filtering"
        );
    }

    #[test]
    fn says_why_no_gpu_fits() {
        let mut old = candidate(0, "Old GPU", vk::PhysicalDeviceType::DISCRETE_GPU, 4096);
        old.problem = Some("supports Vulkan 1.3.0, not 1.4".to_owned());
        let candidates = [old];
        let error = pick(&candidates, GpuChoice::Best)
            .err()
            .expect("no GPU fits");
        assert_eq!(error.code(), codes::GPU_NO_DEVICE);
        assert!(
            error.to_string().contains("Old GPU supports Vulkan 1.3.0"),
            "{error}"
        );
        let error = pick(&candidates, GpuChoice::Named("nvidia"))
            .err()
            .expect("no GPU fits");
        assert!(
            error
                .to_string()
                .contains("no GPU's name contains `nvidia`"),
            "{error}"
        );
    }

    #[test]
    fn transfers_and_compute_take_the_families_apart_from_graphics_with_the_fewest_flags() {
        use vk::QueueFlags as Q;
        let families = |flags: &[Q]| {
            flags
                .iter()
                .map(|&queue_flags| vk::QueueFamilyProperties {
                    queue_flags,
                    queue_count: 1,
                    min_image_transfer_granularity: vk::Extent3D {
                        width: 1,
                        height: 1,
                        depth: 1,
                    },
                    ..Default::default()
                })
                .collect::<Vec<_>>()
        };
        let all = Q::GRAPHICS | Q::COMPUTE | Q::TRANSFER | Q::SPARSE_BINDING;
        // An RTX 4090's: transfers only, then compute, then video and optical flow.
        let nvidia = families(&[
            all,
            Q::TRANSFER | Q::SPARSE_BINDING,
            Q::COMPUTE | Q::TRANSFER | Q::SPARSE_BINDING,
            Q::TRANSFER | Q::VIDEO_DECODE_KHR,
            Q::TRANSFER | Q::VIDEO_ENCODE_KHR,
            Q::TRANSFER | Q::OPTICAL_FLOW_NV,
        ]);
        assert_eq!(transfer_family(&nvidia), Some(1));
        assert_eq!(compute_family(&nvidia, Some(1)), Some(2));
        // An AMD iGPU's: compute before transfers only, and video that can't copy.
        let amd = families(&[
            all,
            Q::COMPUTE | Q::TRANSFER | Q::SPARSE_BINDING,
            Q::TRANSFER | Q::SPARSE_BINDING,
            Q::VIDEO_DECODE_KHR,
            Q::VIDEO_ENCODE_KHR,
        ]);
        assert_eq!(transfer_family(&amd), Some(2));
        assert_eq!(compute_family(&amd, Some(2)), Some(1));
        // lavapipe's one family has graphics, so compute passes run on the graphics queue there.
        assert_eq!(transfer_family(&families(&[all])), None);
        assert_eq!(compute_family(&families(&[all]), None), None);
        // A compute family without the transfer bit it implies, like RADV may have. It copies,
        // but a transfer-only family after it does less other work.
        let compute = families(&[Q::GRAPHICS | Q::COMPUTE | Q::TRANSFER, Q::COMPUTE]);
        assert_eq!(transfer_family(&compute), Some(1));
        // The one family apart from graphics takes the uploads, and not compute passes too.
        assert_eq!(compute_family(&compute, Some(1)), None);
        let both = families(&[all, Q::COMPUTE, Q::TRANSFER]);
        assert_eq!(transfer_family(&both), Some(2));
        assert_eq!(compute_family(&both, Some(2)), Some(1));
        // Video before transfers only.
        let video = families(&[all, Q::TRANSFER | Q::VIDEO_DECODE_KHR, Q::TRANSFER]);
        assert_eq!(transfer_family(&video), Some(2));
        // Two spare compute families serve uploads and compute passes apart.
        let two_compute = families(&[all, Q::COMPUTE, Q::COMPUTE]);
        assert_eq!(transfer_family(&two_compute), Some(1));
        assert_eq!(compute_family(&two_compute, Some(1)), Some(2));
        // A whole-image-only family takes no uploads, because uploads stream by rows. Refusing it
        // leaves a lone compute family for compute passes; a second compute family still serves
        // uploads.
        let mut whole = families(&[all, Q::TRANSFER, Q::COMPUTE]);
        whole[1].min_image_transfer_granularity = vk::Extent3D::default();
        assert_eq!(transfer_family(&whole), None);
        assert_eq!(compute_family(&whole, None), Some(2));
        let mut whole_with_spare = families(&[all, Q::TRANSFER, Q::COMPUTE, Q::COMPUTE]);
        whole_with_spare[1].min_image_transfer_granularity = vk::Extent3D::default();
        assert_eq!(transfer_family(&whole_with_spare), Some(3));
        assert_eq!(compute_family(&whole_with_spare, Some(3)), Some(2));
    }

    #[test]
    fn uploads_take_the_best_path_or_the_one_asked_for() {
        use UploadPath::{GraphicsQueue, HostImageCopy, TransferQueue};
        let gpu = |transfer, host_copy| Candidate {
            transfer,
            host_copy,
            ..candidate(0, "Some GPU", vk::PhysicalDeviceType::DISCRETE_GPU, 8192)
        };
        let path = |gpu: &Candidate, wanted| gpu.upload_path(wanted).expect("a path");
        let everything = gpu(Some(1), HostCopy::Free);
        assert_eq!(path(&everything, None), TransferQueue);
        assert_eq!(path(&everything, Some(TransferQueue)), TransferQueue);
        assert_eq!(path(&everything, Some(HostImageCopy)), HostImageCopy);
        assert_eq!(path(&everything, Some(GraphicsQueue)), GraphicsQueue);
        let free = gpu(None, HostCopy::Free);
        assert_eq!(path(&free, None), HostImageCopy);
        // A forced path doesn't need host copies to be free, only to work.
        let costly = gpu(None, HostCopy::Costly);
        assert_eq!(path(&costly, None), GraphicsQueue);
        assert_eq!(path(&costly, Some(HostImageCopy)), HostImageCopy);
        assert_eq!(path(&gpu(None, HostCopy::Unsupported), None), GraphicsQueue);

        let error = free
            .upload_path(Some(TransferQueue))
            .expect_err("no transfer family");
        assert_eq!(error.code(), codes::GPU_NO_UPLOAD_PATH);
        assert!(
            error
                .to_string()
                .contains("Some GPU has no queue family for transfers"),
            "{error}"
        );
        let unsupported = gpu(Some(1), HostCopy::Unsupported);
        let error = unsupported
            .upload_path(Some(HostImageCopy))
            .expect_err("no host image copy");
        assert_eq!(error.code(), codes::GPU_NO_UPLOAD_PATH);
    }

    #[test]
    fn mesh_shaders_are_used_where_the_gpu_has_them_unless_asked_otherwise() {
        let gpu = |mesh_shaders| Candidate {
            mesh_shaders,
            ..candidate(0, "Some GPU", vk::PhysicalDeviceType::DISCRETE_GPU, 8192)
        };
        let (with, without) = (gpu(true), gpu(false));
        let used = |gpu: &Candidate, wanted| gpu.mesh_shaders(wanted).expect("a choice");
        assert!(used(&with, None) && used(&with, Some(true)));
        assert!(!used(&with, Some(false)));
        assert!(!used(&without, None) && !used(&without, Some(false)));
        let error = without.mesh_shaders(Some(true)).expect_err("none");
        assert_eq!(error.code(), codes::GPU_NO_MESH_SHADERS);
        assert!(error.to_string().contains("Some GPU has none"), "{error}");
    }

    #[test]
    fn ray_queries_are_used_where_the_gpu_has_them_unless_asked_otherwise() {
        let gpu = |ray_query| Candidate {
            ray_query,
            ..candidate(0, "Some GPU", vk::PhysicalDeviceType::DISCRETE_GPU, 8192)
        };
        let (with, without) = (gpu(true), gpu(false));
        let used = |gpu: &Candidate, wanted| gpu.ray_query(wanted).expect("a choice");
        assert!(used(&with, None) && used(&with, Some(true)));
        assert!(!used(&with, Some(false)));
        assert!(!used(&without, None) && !used(&without, Some(false)));
        let error = without.ray_query(Some(true)).expect_err("none");
        assert_eq!(error.code(), codes::GPU_NO_RAY_QUERY);
        assert!(
            error.to_string().contains("Some GPU hasn't them"),
            "{error}"
        );
    }

    /// A buffer limit is the smaller of a device's two, in whole 64 KiB, and never below the 1 GiB
    /// Vulkan promises of each.
    #[test]
    fn buffer_limits_are_the_smaller_in_whole_64_kib() {
        assert_eq!(buffer_limit_of(1 << 32, 1 << 31), 1 << 31);
        assert_eq!(buffer_limit_of(u64::MAX, 3 << 30), 3 << 30);
        // RADV's `maxMemoryAllocationSize`: a buffer that large would round past it.
        assert_eq!(buffer_limit_of(0xFFFF_FFFC, u64::MAX), 0xFFFF_0000);
        // A driver that leaves them unset.
        assert_eq!(buffer_limit_of(0, 0), MIN_BUFFER_LIMIT);
        assert_eq!(buffer_limit_of(u64::MAX, 1 << 20), MIN_BUFFER_LIMIT);
    }

    #[test]
    fn micromaps_are_used_where_the_gpu_has_them_and_traces_rays_unless_asked_otherwise() {
        let gpu = |micromap_level| Candidate {
            ray_query: true,
            micromap_level,
            ..candidate(0, "Some GPU", vk::PhysicalDeviceType::DISCRETE_GPU, 8192)
        };
        let (with, without) = (gpu(12), gpu(0));
        let used = |gpu: &Candidate, wanted, rays| gpu.micromaps(wanted, rays).expect("a choice");
        assert!(used(&with, None, true) && used(&with, Some(true), true));
        assert!(!used(&with, Some(false), true));
        assert!(!used(&with, None, false) && !used(&with, Some(false), false));
        assert!(!used(&without, None, true) && !used(&without, Some(false), true));
        let error = without.micromaps(Some(true), true).expect_err("none");
        assert_eq!(error.code(), codes::GPU_NO_MICROMAPS);
        assert!(
            error.to_string().contains("Some GPU hasn't them"),
            "{error}"
        );
        let error = with.micromaps(Some(true), false).expect_err("no rays");
        assert_eq!(error.code(), codes::GPU_NO_MICROMAPS);
        assert!(error.to_string().contains("without ray queries"), "{error}");
    }
}
