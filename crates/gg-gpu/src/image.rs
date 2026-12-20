//! Offscreen color and depth images, and the helpers that make images.
//!
//! Frames render into color images as targets, as headless runs do. Later passes sample them and
//! the CPU reads them back. Depth images keep depth from frame to frame, as cached shadow maps do.
//! A graph's own images share the helpers that make an image.

use std::sync::Arc;

use ash::vk;
use gg_core::{Error, Result};

use crate::buffer::Buffer;
use crate::codes;
use crate::device::Retired;
use crate::frame::graph::Hazard;
use crate::vma::{Allocation, Memory};
use crate::{
    COLOR_RANGE, ColorSpace, DEPTH_RANGE, Device, Format, ImageKind, copy_region, vk_failed,
};

/// A color image in GPU memory. Dropping it retires it and its slot until the GPU is done with it.
///
/// Frames render into it, their later passes sample it through its bindless slot, and the CPU can
/// read it back.
pub struct ColorImage {
    device: Arc<Device>,
    raw: vk::Image,
    view: vk::ImageView,
    /// Taken when the image is dropped.
    allocation: Option<Allocation>,
    extent: vk::Extent2D,
    color_space: ColorSpace,
    /// The layout the work submitted so far leaves the image in.
    layout: vk::ImageLayout,
    /// What that work's last uses left for a later frame's first use to wait for, on the
    /// graphics queue, which alone uses images. [`Hazard::ANYTHING`] before any work.
    hazard: Hazard,
    /// Its slot in the bindless set, past the placed ones.
    index: u32,
    /// Its debug name; its read-backs and their errors are named after it.
    name: String,
}

impl ColorImage {
    /// The format of every color image but one made [`in_color_space`](Self::in_color_space):
    /// 8-bit sRGB.
    ///
    /// Windows usually present in it, so read-backs match what a window would show. The game's
    /// view is a color image, so games' pipelines are made for this format.
    pub const FORMAT: Format = Format::new(vk::Format::R8G8B8A8_SRGB);

    /// An image of `width` by `height` pixels, with `name` as its debug name.
    ///
    /// It takes a free bindless slot past the placed ones. Fails with `gpu.image_too_large` if a
    /// side is past the device's most for an image rendered into.
    ///
    /// # Panics
    ///
    /// If a side is 0.
    pub fn new(device: &Arc<Device>, width: u32, height: u32, name: &str) -> Result<Self> {
        Self::in_color_space(device, width, height, ColorSpace::Srgb, name)
    }

    /// [`new`](Self::new), whose pixels stand for light as `color_space` says.
    ///
    /// The GPU tests use it to read back what an HDR window would be given.
    pub fn in_color_space(
        device: &Arc<Device>,
        width: u32,
        height: u32,
        color_space: ColorSpace,
        name: &str,
    ) -> Result<Self> {
        assert!(
            width > 0 && height > 0,
            "a {width}x{height} image, but an image has an area"
        );
        let format = color_space.image_format().color;
        let usage = vk::ImageUsageFlags::COLOR_ATTACHMENT
            | vk::ImageUsageFlags::SAMPLED
            | vk::ImageUsageFlags::TRANSFER_SRC;
        check_size(device, [width, height], usage, name)?;
        let info = image_info([width, height], format, usage);
        let (raw, allocation) = device.allocator().create_image(&info, Memory::Gpu, name)?;
        // SAFETY: the image is live.
        unsafe { device.set_name(raw, name) };
        let shape = vk::ImageViewType::TYPE_2D;
        let view = match image_view(device, raw, shape, format, COLOR_RANGE, name) {
            Ok(view) => view,
            Err(error) => {
                device.retire(Retired::Image(raw, vk::ImageView::null(), allocation));
                return Err(error);
            }
        };
        // SAFETY: the view is of a live sampled image of the device. Shaders sample the image only
        // through a pass that samples it, once its barrier has put it in the shader-read-only
        // layout.
        let index = match unsafe { device.bindless().add(device.raw(), view, None, name) } {
            Ok(index) => index,
            Err(error) => {
                device.retire(Retired::Image(raw, view, allocation));
                return Err(error);
            }
        };
        Ok(Self {
            device: device.clone(),
            raw,
            view,
            allocation: Some(allocation),
            extent: vk::Extent2D { width, height },
            color_space,
            layout: vk::ImageLayout::UNDEFINED,
            hazard: Hazard::ANYTHING,
            index,
            name: name.to_owned(),
        })
    }

    /// Copies the image to the CPU as tightly packed rows of pixels, top row first. Waits for the
    /// GPU to finish everything submitted so far.
    ///
    /// A pixel is sRGB RGBA8, or as its color space has it: four 16-bit floats in scRGB, and in
    /// HDR10 a 32-bit word of red's 10 bits, the lowest, then green's, blue's and alpha's 2.
    pub fn read_back(&mut self) -> Result<Vec<u8>> {
        let pixel = match self.color_space {
            ColorSpace::Srgb | ColorSpace::Hdr10 => 4,
            ColorSpace::ScRgb => 8,
        };
        let size = u64::from(self.extent.width) * u64::from(self.extent.height) * pixel;
        // The buffer and the commands that copy into it.
        let name = format!("{} read-back", self.name);
        let buffer = Buffer::new(
            &self.device,
            size,
            vk::BufferUsageFlags::TRANSFER_DST,
            Memory::Readback,
            name.clone(),
        )?;
        let raw = self.device.raw();
        let to_source = vk::ImageMemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::COPY)
            .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
            .old_layout(self.layout)
            .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
            .image(self.raw)
            .subresource_range(COLOR_RANGE);
        let region = copy_region(0, [0, 0], self.size(), 0);
        let to_host = vk::BufferMemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::COPY)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)
            .buffer(buffer.raw())
            .size(vk::WHOLE_SIZE);
        // SAFETY: the image and buffer are live, and the barriers make the copy wait for earlier
        // work on the image and the host read wait for the copy.
        unsafe {
            self.device.run_once(&name, |commands| {
                let image_barriers = [to_source];
                let buffer_barriers = [to_host];
                raw.cmd_pipeline_barrier2(
                    commands,
                    &vk::DependencyInfo::default().image_memory_barriers(&image_barriers),
                );
                raw.cmd_copy_image_to_buffer(
                    commands,
                    self.raw,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    buffer.raw(),
                    &[region],
                );
                raw.cmd_pipeline_barrier2(
                    commands,
                    &vk::DependencyInfo::default().buffer_memory_barriers(&buffer_barriers),
                );
            })?;
        }
        self.layout = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
        buffer.read()
    }

    /// The format pipelines that draw into it are made for.
    pub fn format(&self) -> Format {
        self.color_space.image_format()
    }

    /// How its pixels stand for light.
    pub fn color_space(&self) -> ColorSpace {
        self.color_space
    }

    /// The width and height in pixels.
    pub fn size(&self) -> [u32; 2] {
        [self.extent.width, self.extent.height]
    }

    /// The image's handle, for code that breaks the safe API's rules on purpose.
    ///
    /// An example is a test of validation catching mistakes.
    pub fn raw(&self) -> vk::Image {
        self.raw
    }

    /// The image, its view and its size, for recording commands that use it.
    pub(crate) fn parts(&self) -> (vk::Image, vk::ImageView, vk::Extent2D) {
        (self.raw, self.view, self.extent)
    }

    pub(crate) fn device(&self) -> vk::Device {
        self.device.handle()
    }

    /// The layout submitted work leaves the image in, and what its last uses left for the next
    /// to wait for.
    pub(crate) fn kept(&self) -> (vk::ImageLayout, Hazard) {
        (self.layout, self.hazard)
    }

    /// Records the layout that submitted work leaves the image in, and what its last uses left.
    pub(crate) fn keep(&mut self, layout: vk::ImageLayout, hazard: Hazard) {
        (self.layout, self.hazard) = (layout, hazard);
    }

    /// Its slot in the bindless set, which shaders may sample only in a pass that samples it.
    pub(crate) fn index(&self) -> u32 {
        self.index
    }
}

impl Drop for ColorImage {
    fn drop(&mut self) {
        if let Some(allocation) = self.allocation.take() {
            self.device.retire(Retired::Texture(
                self.raw, self.view, allocation, self.index,
            ));
        }
    }
}

/// An image of depth in GPU memory that lasts from frame to frame. Dropping it retires it and its
/// slot until the GPU is done with it.
///
/// Frames take it as a target ([`Target::Depth`](crate::Target::Depth)). Their passes draw depth
/// into it, sample it through its bindless slot, and copy depth into it and from it
/// ([`Graph::copy_depth`](crate::Graph::copy_depth)). A frame that doesn't use it leaves what it
/// holds. Its texels are undefined until a pass writes them.
pub struct DepthImage {
    device: Arc<Device>,
    raw: vk::Image,
    view: vk::ImageView,
    /// Taken when the image is dropped.
    allocation: Option<Allocation>,
    extent: vk::Extent2D,
    /// The layout the work submitted so far leaves the image in.
    layout: vk::ImageLayout,
    /// What that work's last uses left for a later frame's first use to wait for, on the
    /// graphics queue, which alone uses images. [`Hazard::ANYTHING`] before any work.
    hazard: Hazard,
    /// Its slot in the bindless set, past the placed ones.
    index: u32,
}

impl DepthImage {
    /// An image of depth named `name`, `size` pixels, in the format of
    /// [`ImageKind::Depth`]: 32-bit floats.
    ///
    /// The pipelines that draw into a graph's own depth draw into it alike. It takes a free
    /// bindless slot past the placed ones. Fails with `gpu.image_too_large` if a side is past the
    /// device's most for an image rendered into.
    ///
    /// # Panics
    ///
    /// If a side is 0.
    pub fn new(device: &Arc<Device>, name: &str, size: [u32; 2]) -> Result<Self> {
        let [width, height] = size;
        assert!(
            width > 0 && height > 0,
            "depth image {name:?} is {width}x{height}, but an image has an area"
        );
        let format = ImageKind::Depth.format();
        let usage = vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT
            | vk::ImageUsageFlags::SAMPLED
            | vk::ImageUsageFlags::TRANSFER_SRC
            | vk::ImageUsageFlags::TRANSFER_DST;
        check_size(device, size, usage, name)?;
        let info = image_info(size, format, usage);
        let (raw, allocation) = device.allocator().create_image(&info, Memory::Gpu, name)?;
        // SAFETY: the image is live.
        unsafe { device.set_name(raw, name) };
        let shape = vk::ImageViewType::TYPE_2D;
        let view = match image_view(device, raw, shape, format, DEPTH_RANGE, name) {
            Ok(view) => view,
            Err(error) => {
                device.retire(Retired::Image(raw, vk::ImageView::null(), allocation));
                return Err(error);
            }
        };
        // SAFETY: the view is of a live sampled image of the device. Shaders sample the image only
        // through a pass that samples it, once its barrier has put it in the shader-read-only
        // layout.
        let index = match unsafe { device.bindless().add(device.raw(), view, None, name) } {
            Ok(index) => index,
            Err(error) => {
                device.retire(Retired::Image(raw, view, allocation));
                return Err(error);
            }
        };
        Ok(Self {
            device: device.clone(),
            raw,
            view,
            allocation: Some(allocation),
            extent: vk::Extent2D { width, height },
            layout: vk::ImageLayout::UNDEFINED,
            hazard: Hazard::ANYTHING,
            index,
        })
    }

    /// The width and height in pixels.
    pub fn size(&self) -> [u32; 2] {
        [self.extent.width, self.extent.height]
    }

    /// The image, its view and its size, for recording commands that use it.
    pub(crate) fn parts(&self) -> (vk::Image, vk::ImageView, vk::Extent2D) {
        (self.raw, self.view, self.extent)
    }

    pub(crate) fn device(&self) -> vk::Device {
        self.device.handle()
    }

    /// The layout submitted work leaves the image in, and what its last uses left for the next
    /// to wait for.
    pub(crate) fn kept(&self) -> (vk::ImageLayout, Hazard) {
        (self.layout, self.hazard)
    }

    /// Records the layout that submitted work leaves the image in, and what its last uses left.
    pub(crate) fn keep(&mut self, layout: vk::ImageLayout, hazard: Hazard) {
        (self.layout, self.hazard) = (layout, hazard);
    }

    /// Its slot in the bindless set, which shaders may sample only in a pass that samples it.
    pub(crate) fn index(&self) -> u32 {
        self.index
    }
}

impl Drop for DepthImage {
    fn drop(&mut self) {
        if let Some(allocation) = self.allocation.take() {
            self.device.retire(Retired::Texture(
                self.raw, self.view, allocation, self.index,
            ));
        }
    }
}

/// Checks that a one-layer 2D image `name` of `size` pixels, made for `usage`, fits `device`'s
/// limits.
///
/// It fails with `gpu.image_too_large` before Vulkan is asked to make the image. The limits are
/// [`most_size`]'s.
pub(crate) fn check_size(
    device: &Device,
    size: [u32; 2],
    usage: vk::ImageUsageFlags,
    name: &str,
) -> Result<()> {
    let [width, height] = size;
    let limits = device.limits();
    let [most_width, most_height] = most_size(limits, usage);
    if width <= most_width && height <= most_height {
        return Ok(());
    }
    let gpu = device.name();
    let most = limits.max_image_dimension2_d;
    let message = if [most_width, most_height] == [most; 2] {
        format!(
            "image {name:?} is {width}x{height}, but device {gpu:?} makes 2D images of at most \
             {most} pixels a side"
        )
    } else {
        format!(
            "image {name:?} is {width}x{height}, but device {gpu:?} renders into images of at most \
             {most_width}x{most_height} pixels"
        )
    };
    Err(Error::new(codes::GPU_IMAGE_TOO_LARGE, message))
}

/// The largest one-layer 2D image made for `usage` on a device of `limits`, in pixels across and
/// down.
///
/// - Every image: `maxImageDimension2D` a side (VUID-VkImageCreateInfo-extent-02252 and -02253).
/// - An image rendered into: also `maxFramebufferWidth` across and `maxFramebufferHeight` down
///   (VUID-VkImageCreateInfo-usage-00964 and -00965).
pub(crate) fn most_size(limits: &vk::PhysicalDeviceLimits, usage: vk::ImageUsageFlags) -> [u32; 2] {
    let most = limits.max_image_dimension2_d;
    let rendered_into = vk::ImageUsageFlags::COLOR_ATTACHMENT
        | vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT
        | vk::ImageUsageFlags::INPUT_ATTACHMENT
        | vk::ImageUsageFlags::TRANSIENT_ATTACHMENT;
    if usage.intersects(rendered_into) {
        [
            most.min(limits.max_framebuffer_width),
            most.min(limits.max_framebuffer_height),
        ]
    } else {
        [most; 2]
    }
}

/// The create info of an image of `size` pixels, `format` and `usage`.
///
/// The image has one level, one layer and one sample per pixel, in the GPU's optimal tiling.
pub(crate) fn image_info(
    size: [u32; 2],
    format: vk::Format,
    usage: vk::ImageUsageFlags,
) -> vk::ImageCreateInfo<'static> {
    let [width, height] = size;
    vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(format)
        .extent(vk::Extent3D {
            width,
            height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(usage)
}

/// Makes a view `name` of `range` of `image`, shaped as `shape`, in `format`.
pub(crate) fn image_view(
    device: &Device,
    image: vk::Image,
    shape: vk::ImageViewType,
    format: vk::Format,
    range: vk::ImageSubresourceRange,
    name: &str,
) -> Result<vk::ImageView> {
    image_view_swizzled(
        device,
        image,
        shape,
        format,
        range,
        vk::ComponentMapping::default(),
        name,
    )
}

/// Makes a view `name` of `range` of `image`, shaped as `shape`, in `format` with channel mapping
/// `components`.
pub(crate) fn image_view_swizzled(
    device: &Device,
    image: vk::Image,
    shape: vk::ImageViewType,
    format: vk::Format,
    range: vk::ImageSubresourceRange,
    components: vk::ComponentMapping,
    name: &str,
) -> Result<vk::ImageView> {
    let view_info = vk::ImageViewCreateInfo::default()
        .image(image)
        .view_type(shape)
        .format(format)
        .components(components)
        .subresource_range(range);
    // SAFETY: the image is live and bound to memory.
    let view = unsafe { device.raw().create_image_view(&view_info, None) }.map_err(vk_failed(
        "vkCreateImageView",
        format_args!("image view {name:?}"),
    ))?;
    // SAFETY: the view is live.
    unsafe { device.set_name(view, name) };
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An image rendered into is held to the framebuffer's limits too, each side to its own.
    #[test]
    fn images_rendered_into_fit_the_framebuffer_too() {
        let limits = vk::PhysicalDeviceLimits {
            max_image_dimension2_d: 16384,
            max_framebuffer_width: 8192,
            max_framebuffer_height: 4096,
            ..vk::PhysicalDeviceLimits::default()
        };
        let sampled = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::STORAGE;
        assert_eq!(most_size(&limits, sampled), [16384; 2]);
        for attachment in [
            vk::ImageUsageFlags::COLOR_ATTACHMENT,
            vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT,
            vk::ImageUsageFlags::INPUT_ATTACHMENT,
            vk::ImageUsageFlags::TRANSIENT_ATTACHMENT,
        ] {
            let usage = sampled | attachment;
            assert_eq!(most_size(&limits, usage), [8192, 4096], "{attachment:?}");
        }
        let larger = vk::PhysicalDeviceLimits {
            max_framebuffer_width: 32768,
            max_framebuffer_height: 32768,
            ..limits
        };
        let color = vk::ImageUsageFlags::COLOR_ATTACHMENT;
        assert_eq!(
            most_size(&larger, color),
            [16384; 2],
            "the image's own limit holds"
        );
    }
}
