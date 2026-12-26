//! The Vulkan layer, built on `ash`.
//!
//! It owns instance and device setup, memory, buffers and images, bindless descriptors,
//! pipelines, acceleration structures and opacity micromaps, swapchains, synchronization and
//! submission, and RenderDoc captures. It also owns the render graph, which places a frame's
//! barriers and makes its own images and buffers.
//!
//! `gg-renderer` is its only client. The engine reaches the GPU through the renderer.

#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]

// Vulkan through ash and OS display/window APIs are unsafe; only the modules below opt in.
#[allow(unsafe_code)]
mod accel;
#[allow(unsafe_code)]
mod bindless;
#[allow(unsafe_code)]
mod buffer;
#[allow(unsafe_code)]
mod capture;
/// The codes of gg-gpu's errors and log events.
pub mod codes;
mod color_space;
#[allow(unsafe_code)]
mod device;
#[allow(unsafe_code)]
mod display_light;
mod driver;
#[allow(unsafe_code)]
mod frame;
// Public only for the GPU tests' mains, gg-gpu's and gg-renderer's. A feature would have to be on
// for gg-gpu's own tests, and Cargo does that only by skipping the tests while it's off.
#[allow(unsafe_code)]
#[doc(hidden)]
pub mod harness;
#[allow(unsafe_code)]
mod image;
#[allow(unsafe_code)]
mod instance;
// Public only for a test of gg-renderer's.
#[doc(hidden)]
pub mod kernels;
mod loader;
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod metal;
#[cfg(target_os = "macos")]
pub use metal::{MetalInstance, MetalRays};
#[allow(unsafe_code)]
mod pipeline;
mod pipeline_cache;
#[allow(unsafe_code)]
mod storage;
#[allow(unsafe_code)]
mod surface;
#[allow(unsafe_code)]
mod swapchain;
#[allow(unsafe_code)]
mod texture;
#[allow(unsafe_code)]
mod vma;
mod wait;
#[allow(unsafe_code)]
mod window_system;

use std::fmt;

use ash::vk;
use gg_core::Error;

pub use accel::{
    Blas, DynamicBlas, GraphTriangles, Opacity, Tlas, TlasInstance, Triangles, TrianglesInput,
};
pub use bindless::{COMPARISON_SAMPLER, PLACED_TEXTURES, SAMPLERS, Sampler, TEXTURES, Wrap};
pub use buffer::GpuBuffer;
pub use capture::Capture;
pub use color_space::{ColorSpace, HdrLight};
pub use device::{Device, GpuChoice, MemoryBudget, SHADER_CAPABILITIES, UploadPath};
pub use display_light::DisplayLight;
pub use driver::QUICK_LOADS;
pub use frame::{
    Arenas, BUFFER_SHRINK_WINDOW, BufferId, Build, BuildPass, Compute, ComputePass, CopyRegion,
    Frame, Frames, Graph, ImageId, ImageKind, ImageRead, Indices, MAX_BUFFER_READ,
    MAX_BUFFER_READS, MAX_COMPACTION_QUERIES, MAX_READS, Pass, PassId, RenderPass,
    SKIP_EVICT_FRAMES, Target, UNDECLARED_FRAMES, Upload,
};
pub use image::{ColorImage, DepthImage};
pub use instance::{Instance, InstanceDesc, Validation};
pub use pipeline::{Blend, ComputePipeline, Faces, Format, GraphicsDesc, Pipeline};
pub use storage::{StorageFormat, StorageImage};
pub use surface::{Surface, Window};
pub use swapchain::Swapchain;
pub use texture::{MAX_TEXTURE_SIZE, Texture, TextureFormat, mip_sizes};

/// The Vulkan version a device must support.
const REQUIRED_VERSION: u32 = vk::make_api_version(0, 1, 4, 0);

/// The whole of a color image: every mip level, and its one layer.
const COLOR_RANGE: vk::ImageSubresourceRange = vk::ImageSubresourceRange {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    base_mip_level: 0,
    level_count: vk::REMAINING_MIP_LEVELS,
    base_array_layer: 0,
    layer_count: 1,
};

/// Mip level `level` of a color image, in its one layer, as a copy writes or reads it.
const fn color_layers(level: u32) -> vk::ImageSubresourceLayers {
    vk::ImageSubresourceLayers {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        mip_level: level,
        base_array_layer: 0,
        layer_count: 1,
    }
}

/// A copy of `size` pixels between `offset` in a buffer and mip level `level` of a color image.
///
/// The copy is at `origin` in the image. The buffer's rows are tightly packed (row length and
/// image height 0), in whole blocks for a compressed image.
fn copy_region(offset: u64, origin: [u32; 2], size: [u32; 2], level: u32) -> vk::BufferImageCopy {
    vk::BufferImageCopy::default()
        .buffer_offset(offset)
        .image_subresource(color_layers(level))
        .image_offset(vk::Offset3D {
            x: origin[0] as i32,
            y: origin[1] as i32,
            z: 0,
        })
        .image_extent(vk::Extent3D {
            width: size[0],
            height: size[1],
            depth: 1,
        })
}

/// The whole of a depth image, like [`COLOR_RANGE`] for a color one.
const DEPTH_RANGE: vk::ImageSubresourceRange = vk::ImageSubresourceRange {
    aspect_mask: vk::ImageAspectFlags::DEPTH,
    ..COLOR_RANGE
};

/// The engine error for a failed Vulkan `call` for `subject`.
///
/// `subject` is the object's debug name and what was asked of it. Failures that callers react to
/// have codes of their own.
fn vk_error(call: &str, subject: impl fmt::Display, result: vk::Result) -> Error {
    let code = match result {
        vk::Result::ERROR_DEVICE_LOST => codes::GPU_DEVICE_LOST,
        vk::Result::ERROR_OUT_OF_HOST_MEMORY | vk::Result::ERROR_OUT_OF_DEVICE_MEMORY => {
            codes::GPU_OUT_OF_MEMORY
        }
        vk::Result::ERROR_SURFACE_LOST_KHR => codes::GPU_SURFACE_LOST,
        _ => codes::GPU_VULKAN,
    };
    // The message gives the result only by its name, not also as the error's source. ash 0.38
    // describes only Vulkan 1.0's results and ERROR_UNKNOWN, and names the rest. As a source, the
    // name of the rest would show twice.
    let message = format!("{call} failed with {result:?} for {subject}");
    Error::new(code, message)
}

/// [`vk_error`] of `call` for `subject`, for `map_err`.
fn vk_failed(call: &str, subject: impl fmt::Display) -> impl FnOnce(vk::Result) -> Error {
    move |result| vk_error(call, subject, result)
}

/// Shows a packed Vulkan version as `1.4.341`.
struct Version(u32);

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let version = self.0;
        write!(
            f,
            "{}.{}.{}",
            vk::api_version_major(version),
            vk::api_version_minor(version),
            vk::api_version_patch(version)
        )
    }
}
