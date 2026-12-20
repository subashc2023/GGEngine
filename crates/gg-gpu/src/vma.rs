//! GPU memory through VMA, the Vulkan Memory Allocator.
//!
//! `build.rs` compiles VMA's C++ and `bindings.rs` declares it. VMA suballocates resources from
//! large blocks of device memory. It keeps to the device's block limit (4,096 on KosmicKrisp).
//! Past three quarters of the limit, large resources get no blocks of their own. VMA refuses to
//! go beyond the limit.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::fmt;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};

use ash::{ext, vk};
use gg_core::Result;
use tracing::error;

use crate::codes;
use crate::{loader, vk_error};

// bindgen's output keeps VMA's C names, and the engine calls only part of its API. Clippy's
// pedantic and nursery groups aren't for generated code. They are allowed, because the gates run
// neither.
#[allow(
    non_camel_case_types,
    non_snake_case,
    dead_code,
    clippy::pedantic,
    clippy::nursery
)]
mod bindings;

use bindings::*;

/// Vulkan's types under the C names the bindings use.
///
/// Function pointers are optional, because C's can be null. The `KHR` ones are the core functions
/// they were promoted to.
#[allow(non_camel_case_types)]
mod vulkan {
    use ash::vk;

    pub type VkAllocationCallbacks = vk::AllocationCallbacks<'static>;
    pub type VkBool32 = vk::Bool32;
    pub type VkBuffer = vk::Buffer;
    pub type VkBufferCreateInfo = vk::BufferCreateInfo<'static>;
    pub type VkDevice = vk::Device;
    pub type VkDeviceMemory = vk::DeviceMemory;
    pub type VkDeviceSize = vk::DeviceSize;
    pub type VkExternalMemoryHandleTypeFlagsKHR = vk::ExternalMemoryHandleTypeFlags;
    pub type VkFlags = vk::Flags;
    pub type VkImage = vk::Image;
    pub type VkImageCreateInfo = vk::ImageCreateInfo<'static>;
    pub type VkInstance = vk::Instance;
    pub type VkMemoryPropertyFlags = vk::MemoryPropertyFlags;
    pub type VkMemoryRequirements = vk::MemoryRequirements;
    pub type VkPhysicalDevice = vk::PhysicalDevice;
    pub type VkPhysicalDeviceMemoryProperties = vk::PhysicalDeviceMemoryProperties;
    pub type VkPhysicalDeviceProperties = vk::PhysicalDeviceProperties;
    pub type VkResult = vk::Result;

    pub type PFN_vkAllocateMemory = Option<vk::PFN_vkAllocateMemory>;
    pub type PFN_vkBindBufferMemory = Option<vk::PFN_vkBindBufferMemory>;
    pub type PFN_vkBindBufferMemory2KHR = Option<vk::PFN_vkBindBufferMemory2>;
    pub type PFN_vkBindImageMemory = Option<vk::PFN_vkBindImageMemory>;
    pub type PFN_vkBindImageMemory2KHR = Option<vk::PFN_vkBindImageMemory2>;
    pub type PFN_vkCmdCopyBuffer = Option<vk::PFN_vkCmdCopyBuffer>;
    pub type PFN_vkCreateBuffer = Option<vk::PFN_vkCreateBuffer>;
    pub type PFN_vkCreateImage = Option<vk::PFN_vkCreateImage>;
    pub type PFN_vkDestroyBuffer = Option<vk::PFN_vkDestroyBuffer>;
    pub type PFN_vkDestroyImage = Option<vk::PFN_vkDestroyImage>;
    pub type PFN_vkFlushMappedMemoryRanges = Option<vk::PFN_vkFlushMappedMemoryRanges>;
    pub type PFN_vkFreeMemory = Option<vk::PFN_vkFreeMemory>;
    pub type PFN_vkGetBufferMemoryRequirements = Option<vk::PFN_vkGetBufferMemoryRequirements>;
    pub type PFN_vkGetBufferMemoryRequirements2KHR = Option<vk::PFN_vkGetBufferMemoryRequirements2>;
    pub type PFN_vkGetDeviceBufferMemoryRequirementsKHR =
        Option<vk::PFN_vkGetDeviceBufferMemoryRequirements>;
    pub type PFN_vkGetDeviceImageMemoryRequirementsKHR =
        Option<vk::PFN_vkGetDeviceImageMemoryRequirements>;
    pub type PFN_vkGetDeviceProcAddr = Option<vk::PFN_vkGetDeviceProcAddr>;
    pub type PFN_vkGetImageMemoryRequirements = Option<vk::PFN_vkGetImageMemoryRequirements>;
    pub type PFN_vkGetImageMemoryRequirements2KHR = Option<vk::PFN_vkGetImageMemoryRequirements2>;
    pub type PFN_vkGetInstanceProcAddr = Option<vk::PFN_vkGetInstanceProcAddr>;
    pub type PFN_vkGetPhysicalDeviceMemoryProperties =
        Option<vk::PFN_vkGetPhysicalDeviceMemoryProperties>;
    pub type PFN_vkGetPhysicalDeviceMemoryProperties2KHR =
        Option<vk::PFN_vkGetPhysicalDeviceMemoryProperties2>;
    pub type PFN_vkGetPhysicalDeviceProperties = Option<vk::PFN_vkGetPhysicalDeviceProperties>;
    pub type PFN_vkGetPhysicalDeviceProperties2KHR = Option<vk::PFN_vkGetPhysicalDeviceProperties2>;
    pub type PFN_vkInvalidateMappedMemoryRanges = Option<vk::PFN_vkInvalidateMappedMemoryRanges>;
    pub type PFN_vkMapMemory = Option<vk::PFN_vkMapMemory>;
    pub type PFN_vkUnmapMemory = Option<vk::PFN_vkUnmapMemory>;
}

/// Who reads and writes a resource's memory, which decides where it lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Memory {
    /// Only the GPU: render targets, textures, and buffers the GPU fills.
    Gpu,
    /// The CPU writes it in order, and the GPU reads it: per-frame data.
    ///
    /// It stays mapped, and lives where VMA finds best, such as GPU memory the CPU can write
    /// directly.
    Upload,
    /// The CPU writes it once, in order, and the GPU copies from it: staging for uploads.
    ///
    /// It stays mapped in the CPU's memory. It has memory of its own, so freeing it returns the
    /// memory.
    Staging,
    /// The GPU writes it and the CPU reads it back. It stays mapped, and has memory of its own.
    Readback,
}

/// VMA's allocator for one device.
pub(crate) struct Allocator {
    raw: VmaAllocator,
    /// The functions [`name_memory`] names memory through. VMA borrows them until the allocator is
    /// destroyed.
    _debug_utils: Option<Box<ext::debug_utils::Device>>,
    /// The most bytes its allocations may hold together ([`Allocator::limit`]). Only the GPU
    /// tests lower it, from `u64::MAX`.
    limit: AtomicU64,
}

// SAFETY: VMA synchronizes the allocator itself, because it isn't made externally synchronized.
// The functions that name its memory are only read.
unsafe impl Send for Allocator {}
// SAFETY: as above.
unsafe impl Sync for Allocator {}

/// Memory VMA handed out for one buffer or image.
pub(crate) struct Allocation {
    raw: VmaAllocation,
    /// Where the CPU sees the memory, for memory that stays mapped. Null otherwise.
    mapped: *mut u8,
}

// SAFETY: an allocation is a handle VMA lets any thread use. Its mapping is written only through
// `&mut` to the resource that owns it.
unsafe impl Send for Allocation {}
// SAFETY: as above.
unsafe impl Sync for Allocation {}

impl Allocation {
    pub(crate) fn mapped(&self) -> *mut u8 {
        self.mapped
    }
}

impl Allocator {
    /// Makes an allocator for the device named `name`.
    ///
    /// With `debug_utils`, it names each block it allocates through them. With `memory_budget`, it
    /// reads each heap's budget and usage from the driver (`VK_EXT_memory_budget`) as each frame
    /// begins. Without `memory_budget`, it estimates the budget as 80% of each heap, and the usage
    /// as what it allocated itself.
    ///
    /// # Safety
    ///
    /// - The instance and device must be live and outlive the allocator.
    /// - `physical` must be the device's.
    /// - The device must have buffer device addresses enabled, and `VK_EXT_memory_budget` if
    ///   `memory_budget`.
    /// - `debug_utils` must be the device's.
    pub(crate) unsafe fn new(
        entry: &ash::Entry,
        instance: &ash::Instance,
        physical: vk::PhysicalDevice,
        device: &ash::Device,
        debug_utils: Option<&ext::debug_utils::Device>,
        memory_budget: bool,
        name: &str,
    ) -> Result<Self> {
        // SAFETY: every field is a nullable pointer, for which zero is null. VMA fetches the
        // functions left null through the two it's given.
        let mut functions: VmaVulkanFunctions = unsafe { std::mem::zeroed() };
        functions.vkGetInstanceProcAddr = Some(entry.static_fn().get_instance_proc_addr);
        functions.vkGetDeviceProcAddr = Some(instance.fp_v1_0().get_device_proc_addr);
        // Boxed, so the callback's pointer to it stays valid when the allocator moves.
        let debug_utils = debug_utils.cloned().map(Box::new);
        let callbacks = VmaDeviceMemoryCallbacks {
            pfnAllocate: Some(name_memory),
            pfnFree: None,
            pUserData: debug_utils
                .as_deref()
                .map_or(ptr::null_mut(), |debug_utils| {
                    ptr::from_ref(debug_utils).cast_mut().cast()
                }),
        };
        let mut flags = VmaAllocatorCreateFlagBits::VMA_ALLOCATOR_CREATE_BUFFER_DEVICE_ADDRESS_BIT;
        if memory_budget {
            flags |= VmaAllocatorCreateFlagBits::VMA_ALLOCATOR_CREATE_EXT_MEMORY_BUDGET_BIT;
        }
        let info = VmaAllocatorCreateInfo {
            flags: flags.0 as u32,
            physicalDevice: physical,
            device: device.handle(),
            preferredLargeHeapBlockSize: 0,
            pAllocationCallbacks: ptr::null(),
            pDeviceMemoryCallbacks: &callbacks,
            pHeapSizeLimit: ptr::null(),
            pVulkanFunctions: &functions,
            instance: instance.handle(),
            // The instance's version; see `Instance::new`.
            vulkanApiVersion: vk::API_VERSION_1_3,
            pTypeExternalMemoryHandleTypes: ptr::null(),
        };
        let mut raw = ptr::null_mut();
        // VMA finds the device's functions as it starts, which walks the loader's lists. It
        // allocates no memory, so `name_memory` doesn't walk them within.
        // SAFETY: the caller guarantees the handles. The info, functions and callbacks outlive the
        // call, and the call copies the callbacks. The callbacks' user data lives as long as the
        // allocator.
        let result = loader::walking(|| unsafe { vmaCreateAllocator(&info, &mut raw) });
        check(
            "vmaCreateAllocator",
            format_args!("device {name:?}"),
            result,
        )?;
        Ok(Self {
            raw,
            _debug_utils: debug_utils,
            limit: AtomicU64::new(u64::MAX),
        })
    }

    /// Has later buffers, and memory for images to share ([`Allocator::allocate_memory`]), fail
    /// with `gpu.out_of_memory` past `headroom` bytes more than its allocations hold now. So it
    /// acts as a GPU whose memory runs out there would.
    pub(crate) fn limit(&self, headroom: u64) {
        let held = self.allocated();
        self.limit
            .store(held.saturating_add(headroom), Ordering::Relaxed);
    }

    /// The bytes its allocations hold, in every heap.
    fn allocated(&self) -> u64 {
        (self.heap_budgets().iter())
            .map(|&(_, _, allocated)| allocated)
            .sum()
    }

    /// Fails `call` for `subject` as Vulkan does for want of memory, if `bytes` more would pass
    /// [`Allocator::limit`]. The subject is made only for the failure.
    fn within_limit(&self, bytes: u64, call: &str, subject: impl FnOnce() -> String) -> Result<()> {
        let limit = self.limit.load(Ordering::Relaxed);
        if limit != u64::MAX && self.allocated().saturating_add(bytes) > limit {
            return check(call, subject(), vk::Result::ERROR_OUT_OF_DEVICE_MEMORY);
        }
        Ok(())
    }

    /// Makes the buffer `name` and binds memory to it, from a multiple of `alignment` bytes at
    /// least.
    pub(crate) fn create_buffer(
        &self,
        info: &vk::BufferCreateInfo<'_>,
        memory: Memory,
        alignment: u64,
        name: &str,
    ) -> Result<(vk::Buffer, Allocation)> {
        let size = info.size;
        let subject = || format!("buffer {name:?} of {size} bytes in {memory:?} memory");
        self.within_limit(size, "vmaCreateBufferWithAlignment", subject)?;
        let mut buffer = vk::Buffer::null();
        let mut raw = ptr::null_mut();
        // SAFETY: zero is valid for every field of this plain-data struct, which VMA fills.
        let mut allocation_info: VmaAllocationInfo = unsafe { std::mem::zeroed() };
        // SAFETY: the allocator is live, and the infos outlive the call. The buffer info's
        // lifetime only constrains its pointers, and VMA reads them during the call.
        let result = unsafe {
            vmaCreateBufferWithAlignment(
                self.raw,
                ptr::from_ref(info).cast(),
                &creation(memory),
                alignment,
                &mut buffer,
                &mut raw,
                &mut allocation_info,
            )
        };
        check(
            "vmaCreateBufferWithAlignment",
            format_args!("buffer {name:?} of {size} bytes in {memory:?} memory"),
            result,
        )?;
        Ok((buffer, allocation(raw, &allocation_info)))
    }

    /// Makes the image `name` and binds memory to it.
    pub(crate) fn create_image(
        &self,
        info: &vk::ImageCreateInfo<'_>,
        memory: Memory,
        name: &str,
    ) -> Result<(vk::Image, Allocation)> {
        let vk::Extent3D { width, height, .. } = info.extent;
        let (format, levels) = (info.format, info.mip_levels);
        let subject = || {
            format!(
                "image {name:?} of {width}x{height} {format:?} pixels in {levels} level(s), in \
                 {memory:?} memory"
            )
        };
        self.within_limit(image_estimate_bytes(info), "vmaCreateImage", subject)?;
        let mut image = vk::Image::null();
        let mut raw = ptr::null_mut();
        // SAFETY: as in `create_buffer`.
        let mut allocation_info: VmaAllocationInfo = unsafe { std::mem::zeroed() };
        // SAFETY: as in `create_buffer`.
        let result = unsafe {
            vmaCreateImage(
                self.raw,
                ptr::from_ref(info).cast(),
                &creation(memory),
                &mut image,
                &mut raw,
                &mut allocation_info,
            )
        };
        check(
            "vmaCreateImage",
            format_args!(
                "image {name:?} of {width}x{height} {format:?} pixels in {levels} level(s), in \
                 {memory:?} memory"
            ),
            result,
        )?;
        Ok((image, allocation(raw, &allocation_info)))
    }

    /// Allocates memory of its own for images [`Allocator::create_aliasing_image`] makes in it.
    ///
    /// Images used at different times share this memory. It is in GPU memory where `requirements`
    /// allow. `name` names it in errors.
    pub(crate) fn allocate_memory(
        &self,
        requirements: &vk::MemoryRequirements,
        name: &str,
    ) -> Result<Allocation> {
        let size = requirements.size;
        let subject = || format!("{name:?}, {size} bytes");
        self.within_limit(size, "vmaAllocateMemory", subject)?;
        // Its own memory, so freeing it gives the memory back when the images' sizes change.
        let info = VmaAllocationCreateInfo {
            flags: VmaAllocationCreateFlagBits::VMA_ALLOCATION_CREATE_DEDICATED_MEMORY_BIT.0 as u32,
            usage: VmaMemoryUsage::VMA_MEMORY_USAGE_UNKNOWN,
            requiredFlags: vk::MemoryPropertyFlags::empty(),
            preferredFlags: vk::MemoryPropertyFlags::DEVICE_LOCAL,
            ..creation(Memory::Gpu)
        };
        let mut raw = ptr::null_mut();
        // SAFETY: as in `create_buffer`.
        let mut allocation_info: VmaAllocationInfo = unsafe { std::mem::zeroed() };
        // SAFETY: the allocator is live, and the requirements and info outlive the call.
        let result = unsafe {
            vmaAllocateMemory(
                self.raw,
                ptr::from_ref(requirements).cast(),
                &info,
                &mut raw,
                &mut allocation_info,
            )
        };
        check(
            "vmaAllocateMemory",
            format_args!("{name:?}, {size} bytes"),
            result,
        )?;
        Ok(allocation(raw, &allocation_info))
    }

    /// Makes the image `name` from `info` at the start of `allocation`.
    ///
    /// `allocation` comes from [`Allocator::allocate_memory`]. Destroy the image with
    /// `vkDestroyImage`, before or after the memory is freed.
    ///
    /// # Safety
    ///
    /// The allocation must be live, and meet the image's memory requirements.
    pub(crate) unsafe fn create_aliasing_image(
        &self,
        allocation: &Allocation,
        info: &vk::ImageCreateInfo<'_>,
        name: &str,
    ) -> Result<vk::Image> {
        let mut image = vk::Image::null();
        // SAFETY: the caller guarantees the allocation. The info outlives the call. Its lifetime
        // only constrains its pointers, and VMA reads them during the call.
        let result = unsafe {
            vmaCreateAliasingImage(
                self.raw,
                allocation.raw,
                ptr::from_ref(info).cast(),
                &mut image,
            )
        };
        let vk::Extent3D { width, height, .. } = info.extent;
        let format = info.format;
        check(
            "vmaCreateAliasingImage",
            format_args!("image {name:?} of {width}x{height} {format:?} pixels"),
            result,
        )?;
        Ok(image)
    }

    /// # Safety
    ///
    /// The allocation must have come from `allocate_memory`, and the GPU must be done with the
    /// images made in it.
    pub(crate) unsafe fn free_memory(&self, allocation: Allocation) {
        // SAFETY: the caller guarantees it.
        unsafe { vmaFreeMemory(self.raw, allocation.raw) };
    }

    /// # Safety
    ///
    /// The buffer and allocation must have come from `create_buffer` together, and the GPU
    /// must be done with the buffer.
    pub(crate) unsafe fn destroy_buffer(&self, buffer: vk::Buffer, allocation: Allocation) {
        // SAFETY: the caller guarantees it.
        unsafe { vmaDestroyBuffer(self.raw, buffer, allocation.raw) };
    }

    /// # Safety
    ///
    /// The image and allocation must have come from `create_image` together, and the GPU must
    /// be done with the image.
    pub(crate) unsafe fn destroy_image(&self, image: vk::Image, allocation: Allocation) {
        // SAFETY: the caller guarantees it.
        unsafe { vmaDestroyImage(self.raw, image, allocation.raw) };
    }

    /// Makes the CPU's writes to the allocation of the resource `name` visible to the GPU.
    ///
    /// Memory that isn't coherent needs this before the GPU reads it.
    pub(crate) fn flush(&self, allocation: &Allocation, name: &str) -> Result<()> {
        // SAFETY: the allocator and allocation are live. The range is the whole allocation: from
        // 0, and to its end for `WHOLE_SIZE`.
        let result = unsafe { vmaFlushAllocation(self.raw, allocation.raw, 0, vk::WHOLE_SIZE) };
        check(
            "vmaFlushAllocation",
            format_args!("{name:?}'s memory"),
            result,
        )
    }

    /// Makes the GPU's writes to the allocation of the resource `name` visible to the CPU's
    /// reads, for memory that isn't coherent.
    pub(crate) fn invalidate(&self, allocation: &Allocation, name: &str) -> Result<()> {
        // SAFETY: as in `flush`.
        let result =
            unsafe { vmaInvalidateAllocation(self.raw, allocation.raw, 0, vk::WHOLE_SIZE) };
        check(
            "vmaInvalidateAllocation",
            format_args!("{name:?}'s memory"),
            result,
        )
    }

    /// Tells VMA that frame `frame` begins.
    ///
    /// VMA then rereads the heaps' budgets from the driver, if it reads them from there.
    pub(crate) fn set_frame(&self, frame: u32) {
        // SAFETY: the allocator is live.
        unsafe { vmaSetCurrentFrameIndex(self.raw, frame) };
    }

    /// Each heap's usage and budget in bytes, by heap index.
    ///
    /// They are the driver's, where it reports them, else VMA's estimate.
    pub(crate) fn heap_budgets(&self) -> [(u64, u64, u64); vk::MAX_MEMORY_HEAPS] {
        // SAFETY: zero is valid for every field of this plain-data struct, which VMA fills.
        let mut budgets: [VmaBudget; vk::MAX_MEMORY_HEAPS] = unsafe { std::mem::zeroed() };
        // SAFETY: the allocator is live, and the array has an entry for every heap Vulkan allows.
        unsafe { vmaGetHeapBudgets(self.raw, budgets.as_mut_ptr()) };
        budgets.map(|budget| {
            (
                budget.usage,
                budget.budget,
                budget.statistics.allocationBytes,
            )
        })
    }
}

impl Drop for Allocator {
    fn drop(&mut self) {
        // SAFETY: the device destroys the allocator last, after every resource. VMA asserts,
        // through `gg_vma_assert_failed`, that no resource was leaked.
        unsafe { vmaDestroyAllocator(self.raw) };
    }
}

/// How VMA should allocate for `memory`.
fn creation(memory: Memory) -> VmaAllocationCreateInfo {
    let (usage, flags) = match memory {
        Memory::Gpu => (
            VmaMemoryUsage::VMA_MEMORY_USAGE_AUTO_PREFER_DEVICE,
            VmaAllocationCreateFlagBits(0),
        ),
        Memory::Upload => (
            VmaMemoryUsage::VMA_MEMORY_USAGE_AUTO,
            VmaAllocationCreateFlagBits::VMA_ALLOCATION_CREATE_HOST_ACCESS_SEQUENTIAL_WRITE_BIT
                | VmaAllocationCreateFlagBits::VMA_ALLOCATION_CREATE_MAPPED_BIT,
        ),
        // Dedicated, because VMA keeps an emptied block. That block would hold the largest
        // upload's memory for good.
        Memory::Staging => (
            VmaMemoryUsage::VMA_MEMORY_USAGE_AUTO_PREFER_HOST,
            VmaAllocationCreateFlagBits::VMA_ALLOCATION_CREATE_HOST_ACCESS_SEQUENTIAL_WRITE_BIT
                | VmaAllocationCreateFlagBits::VMA_ALLOCATION_CREATE_MAPPED_BIT
                | VmaAllocationCreateFlagBits::VMA_ALLOCATION_CREATE_DEDICATED_MEMORY_BIT,
        ),
        // Dedicated, like staging. Read-back often has a cached memory type to itself: on an RTX
        // 4090 and AMD's integrated Radeon, but not lavapipe, whose one type holds everything.
        // Without this, the kibibyte the frames read IDs into would hold a 32 MiB VMA block for
        // the run.
        Memory::Readback => (
            VmaMemoryUsage::VMA_MEMORY_USAGE_AUTO,
            VmaAllocationCreateFlagBits::VMA_ALLOCATION_CREATE_HOST_ACCESS_RANDOM_BIT
                | VmaAllocationCreateFlagBits::VMA_ALLOCATION_CREATE_MAPPED_BIT
                | VmaAllocationCreateFlagBits::VMA_ALLOCATION_CREATE_DEDICATED_MEMORY_BIT,
        ),
    };
    VmaAllocationCreateInfo {
        flags: flags.0 as u32,
        usage,
        requiredFlags: vk::MemoryPropertyFlags::empty(),
        preferredFlags: vk::MemoryPropertyFlags::empty(),
        memoryTypeBits: 0,
        pool: ptr::null_mut(),
        pUserData: ptr::null_mut(),
        priority: 0.0,
        minAlignment: 0,
    }
}

fn allocation(raw: VmaAllocation, info: &VmaAllocationInfo) -> Allocation {
    Allocation {
        raw,
        mapped: info.pMappedData.cast(),
    }
}

/// Estimates GPU memory bytes for `info` so synthetic [`Allocator::limit`] checks cover dedicated
/// and pooled image creations (`StorageImage`, `Texture`, `ColorImage`).
fn image_estimate_bytes(info: &vk::ImageCreateInfo<'_>) -> u64 {
    let w = u64::from(info.extent.width.max(1));
    let h = u64::from(info.extent.height.max(1));
    let d = u64::from(info.extent.depth.max(1));
    let layers = u64::from(info.array_layers.max(1));
    let samples = u64::from(info.samples.as_raw().max(1));
    let slice_bytes = match info.format {
        vk::Format::BC5_UNORM_BLOCK
        | vk::Format::BC6H_UFLOAT_BLOCK
        | vk::Format::BC7_SRGB_BLOCK
        | vk::Format::BC7_UNORM_BLOCK => w
            .div_ceil(4)
            .saturating_mul(h.div_ceil(4))
            .saturating_mul(16),
        vk::Format::R8_UNORM => w.saturating_mul(h),
        vk::Format::R16_SFLOAT | vk::Format::R16_UNORM | vk::Format::R8G8_UNORM => {
            w.saturating_mul(h).saturating_mul(2)
        }
        vk::Format::R16G16B16A16_SFLOAT | vk::Format::R32G32_UINT | vk::Format::R32G32_SFLOAT => {
            w.saturating_mul(h).saturating_mul(8)
        }
        vk::Format::R32G32B32A32_SFLOAT | vk::Format::R32G32B32A32_UINT => {
            w.saturating_mul(h).saturating_mul(16)
        }
        _ => w.saturating_mul(h).saturating_mul(4),
    };
    let base = slice_bytes
        .saturating_mul(d)
        .saturating_mul(layers)
        .saturating_mul(samples);
    if info.mip_levels > 1 {
        let mips = if info.image_type == vk::ImageType::TYPE_3D {
            base / 7
        } else {
            base / 3
        };
        base.saturating_add(mips)
    } else {
        base
    }
}

fn check(call: &str, subject: impl fmt::Display, result: vk::Result) -> Result<()> {
    if result == vk::Result::SUCCESS {
        Ok(())
    } else {
        Err(vk_error(call, subject, result))
    }
}

/// Names each block VMA allocates, by memory type and size.
///
/// The names let captures and validation messages say what a block is. VMA calls this after each
/// `vkAllocateMemory`, with the allocator's user data.
///
/// # Safety
///
/// `debug_utils` must be null or point to the device's debug utils functions, and `memory` must
/// have just been allocated from the device.
unsafe extern "C" fn name_memory(
    _: VmaAllocator,
    memory_type: u32,
    memory: vk::DeviceMemory,
    size: vk::DeviceSize,
    debug_utils: *mut c_void,
) {
    // SAFETY: the caller guarantees the pointer. The allocator's `_debug_utils` keeps it alive.
    let Some(debug_utils) = (unsafe { debug_utils.cast::<ext::debug_utils::Device>().as_ref() })
    else {
        return;
    };
    let mut buf = [0u8; 96];
    let mut cursor = std::io::Cursor::new(&mut buf[..95]);
    if std::io::Write::write_fmt(
        &mut cursor,
        format_args!("VMA memory, type {memory_type}, {size} bytes"),
    )
    .is_err()
    {
        return;
    }
    let len = cursor.position() as usize;
    let Ok(name) = std::ffi::CStr::from_bytes_with_nul(&buf[..=len]) else {
        return;
    };
    let info = vk::DebugUtilsObjectNameInfoEXT::default()
        .object_handle(memory)
        .object_name(name);
    #[expect(clippy::let_underscore_must_use, reason = "a name only aids debugging")]
    // SAFETY: the memory was just allocated, so no other thread uses it yet. A failed name is
    // ignored: names only aid debugging.
    let _ = loader::walking(|| unsafe { debug_utils.set_debug_utils_object_name(&info) });
}

/// Where VMA reports a failed assert. `vma.cpp` routes asserts here.
#[unsafe(no_mangle)]
extern "C" fn gg_vma_assert_failed(
    expression: *const c_char,
    file: *const c_char,
    line: c_int,
) -> ! {
    // SAFETY: VMA passes string literals, which end in a nul and live forever.
    let (expression, file) = unsafe { (literal(expression), literal(file)) };
    error!(
        code = codes::GPU_VMA_ASSERT.as_str(),
        %expression,
        %file,
        line,
        "VMA found a broken invariant; aborting"
    );
    std::process::abort()
}

/// A C string VMA passes, as text. Empty for null.
///
/// # Safety
///
/// `text` must be null, or point to a nul-terminated string that lives through the call.
unsafe fn literal(text: *const c_char) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: the caller guarantees the string.
    unsafe { CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_estimate_bytes_handles_samples_3d_mips_and_saturation() {
        let base_2d = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk::Format::R8G8B8A8_UNORM)
            .extent(vk::Extent3D {
                width: 64,
                height: 64,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1);
        assert_eq!(image_estimate_bytes(&base_2d), 64 * 64 * 4);

        let msaa_4x = vk::ImageCreateInfo {
            samples: vk::SampleCountFlags::TYPE_4,
            ..base_2d
        };
        assert_eq!(image_estimate_bytes(&msaa_4x), 64 * 64 * 4 * 4);

        let mipped_2d = vk::ImageCreateInfo {
            mip_levels: 7,
            ..base_2d
        };
        let bytes_2d = 64 * 64 * 4;
        assert_eq!(image_estimate_bytes(&mipped_2d), bytes_2d + bytes_2d / 3);

        let mipped_3d = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_3D)
            .format(vk::Format::R8G8B8A8_UNORM)
            .extent(vk::Extent3D {
                width: 16,
                height: 16,
                depth: 16,
            })
            .mip_levels(5)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1);
        let bytes_3d = 16 * 16 * 16 * 4;
        assert_eq!(image_estimate_bytes(&mipped_3d), bytes_3d + bytes_3d / 7);

        let huge = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_3D)
            .format(vk::Format::R32G32B32A32_SFLOAT)
            .extent(vk::Extent3D {
                width: u32::MAX,
                height: u32::MAX,
                depth: u32::MAX,
            })
            .mip_levels(32)
            .array_layers(u32::MAX)
            .samples(vk::SampleCountFlags::TYPE_64);
        assert_eq!(image_estimate_bytes(&huge), u64::MAX);
    }
}
