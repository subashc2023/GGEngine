//! Storage images: images that compute passes write and shaders then sample.
//!
//! Compute passes write them a mip level at a time, through storage slots in the bindless sets.
//! Shaders then sample them whole, as a 2D image, a cube or a volume, through a texture slot.
//! Frames take them as targets, and they keep the layout frames leave them in.

use std::sync::Arc;

use ash::vk;
use gg_core::Result;

use crate::Device;
use crate::device::Retired;
use crate::frame::graph::Hazard;
use crate::image::image_view;
use crate::texture::mip_sizes;
use crate::vma::{Allocation, Memory};

/// Storage image pixel formats supported in Vulkan 1.4 core without extended storage formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageFormat {
    /// `VK_FORMAT_R16G16B16A16_SFLOAT` (8 B/texel; storage and linear sampled).
    Rgba16f,
    /// `VK_FORMAT_R8G8B8A8_UNORM` (4 B/texel; mandatory core storage and linear sampled).
    Rgba8,
    /// `VK_FORMAT_R32_SFLOAT` (4 B/texel; mandatory core storage, unfiltered `.Load`).
    R32f,
    /// `VK_FORMAT_R32G32_SFLOAT` (8 B/texel; mandatory core storage, unfiltered `.Load`).
    Rg32f,
    /// `VK_FORMAT_R32G32B32A32_UINT` (16 B/texel; mandatory core storage, unfiltered).
    Rgba32ui,
}

impl StorageFormat {
    pub(crate) fn vk(self) -> vk::Format {
        match self {
            Self::Rgba16f => vk::Format::R16G16B16A16_SFLOAT,
            Self::Rgba8 => vk::Format::R8G8B8A8_UNORM,
            Self::R32f => vk::Format::R32_SFLOAT,
            Self::Rg32f => vk::Format::R32G32_SFLOAT,
            Self::Rgba32ui => vk::Format::R32G32B32A32_UINT,
        }
    }
}

/// An image that compute passes write and shaders sample, in GPU memory.
///
/// It has [`StorageFormat::Rgba16f`] ([`StorageImage::FORMAT`]) unless made with
/// [`StorageImage::with_format`]: one layer for a 2D image or six for a cube, with mip levels, or
/// a volume of one level. Its contents are undefined until a pass writes them. Dropping it retires
/// it and its slots until the GPU is done with it.
pub struct StorageImage {
    device: Arc<Device>,
    raw: vk::Image,
    /// What shaders sample: every level, as a 2D image, a cube or a volume.
    view: vk::ImageView,
    /// Each level's view of every layer, with its storage slot. Compute shaders write and read
    /// these views.
    levels: Vec<(vk::ImageView, u32)>,
    /// Taken when the image is dropped.
    allocation: Option<Allocation>,
    size: [u32; 2],
    /// Texels deep: 1 except for a volume.
    depth: u32,
    shape: Shape,
    format: StorageFormat,
    /// The layout the work submitted so far leaves the image in.
    layout: vk::ImageLayout,
    /// What that work's last uses left for a later frame's first use to wait for, on the
    /// graphics queue, which alone uses images. [`Hazard::ANYTHING`] before any work.
    hazard: Hazard,
    /// Its texture slot in the bindless sets, past the placed ones.
    index: u32,
    name: String,
}

impl StorageImage {
    /// The default format of a storage image: 16-bit floats in linear RGBA.
    ///
    /// Vulkan requires every device to store to this format from shaders, and to sample and filter
    /// it.
    pub const FORMAT: vk::Format = vk::Format::R16G16B16A16_SFLOAT;

    /// An image of `size` pixels with the first `levels` of the chain [`mip_sizes`] gives.
    ///
    /// It is a cube of six faces that size if `cube`, else a 2D image, in
    /// [`StorageFormat::Rgba16f`]. It takes a free texture slot in the bindless sets past the
    /// placed ones, and a storage slot per level. `name` is its debug name.
    ///
    /// # Panics
    ///
    /// - A side is 0 or more than [`MAX_TEXTURE_SIZE`](crate::MAX_TEXTURE_SIZE).
    /// - `levels` is 0 or more than its chain has.
    /// - A cube's sides differ.
    pub fn new(
        device: &Arc<Device>,
        size: [u32; 2],
        levels: u32,
        cube: bool,
        name: &str,
    ) -> Result<Self> {
        let _zone = gg_core::zone!();
        Self::make_2d(device, size, levels, cube, StorageFormat::Rgba16f, name)
    }

    /// A 2D image of `size` pixels in `format` with the first `levels` of [`mip_sizes`].
    ///
    /// It takes a free texture slot in the bindless sets past the placed ones, and a storage slot
    /// per level. `name` is its debug name.
    ///
    /// # Panics
    ///
    /// - A side is 0 or more than [`MAX_TEXTURE_SIZE`](crate::MAX_TEXTURE_SIZE).
    /// - `levels` is 0 or more than its chain has.
    pub fn with_format(
        device: &Arc<Device>,
        size: [u32; 2],
        levels: u32,
        format: StorageFormat,
        name: &str,
    ) -> Result<Self> {
        let _zone = gg_core::zone!();
        Self::make_2d(device, size, levels, false, format, name)
    }

    /// A 2D image or cube of `size` pixels in `format` with `levels` levels.
    fn make_2d(
        device: &Arc<Device>,
        size: [u32; 2],
        levels: u32,
        cube: bool,
        format: StorageFormat,
        name: &str,
    ) -> Result<Self> {
        let [width, height] = size;
        let sides = 1..=crate::MAX_TEXTURE_SIZE;
        assert!(
            sides.contains(&width) && sides.contains(&height),
            "storage image {name:?} is {width}x{height}, but images are 1 to {} pixels a side",
            crate::MAX_TEXTURE_SIZE
        );
        let chain = mip_sizes(width, height).count() as u32;
        assert!(
            (1..=chain).contains(&levels),
            "storage image {name:?} has {levels} levels, but its chain has 1 to {chain}"
        );
        assert!(
            !cube || width == height,
            "storage image {name:?} is a cube, whose faces are square, but it's {width}x{height}"
        );
        let shape = if cube { Shape::Cube } else { Shape::Flat };
        Self::make(device, [width, height, 1], levels, shape, format, name)
    }

    /// A volume of `size` texels across, down and deep, with one level.
    ///
    /// Compute passes write it as a `RWTexture3D` through its storage slot. Shaders sample it as a
    /// `Texture3D` through its texture slot, filtered between slices. It takes a slot of each kind
    /// like [`StorageImage::new`]'s images do.
    ///
    /// # Panics
    ///
    /// - A side is 0 or more than the device's `maxImageDimension3D`.
    pub fn volume(device: &Arc<Device>, size: [u32; 3], name: &str) -> Result<Self> {
        let _zone = gg_core::zone!();
        let most = device.limits().max_image_dimension3_d;
        let [width, height, depth] = size;
        assert!(
            size.iter().all(|side| (1..=most).contains(side)),
            "storage volume {name:?} is {width}x{height}x{depth}, but device {:?} makes volumes of \
             1 to {most} texels a side",
            device.name()
        );
        Self::make(device, size, 1, Shape::Volume, StorageFormat::Rgba16f, name)
    }

    /// An image of `shape` and `size` texels in `format` with `levels` levels, checked as its
    /// maker says.
    fn make(
        device: &Arc<Device>,
        size: [u32; 3],
        levels: u32,
        shape: Shape,
        format: StorageFormat,
        name: &str,
    ) -> Result<Self> {
        let [width, height, depth] = size;
        let vk_format = format.vk();
        let (image_type, flags, sampled, layers) = match shape {
            Shape::Flat => (
                vk::ImageType::TYPE_2D,
                vk::ImageCreateFlags::empty(),
                vk::ImageViewType::TYPE_2D,
                1,
            ),
            Shape::Cube => (
                vk::ImageType::TYPE_2D,
                vk::ImageCreateFlags::CUBE_COMPATIBLE,
                vk::ImageViewType::CUBE,
                6,
            ),
            Shape::Volume => (
                vk::ImageType::TYPE_3D,
                vk::ImageCreateFlags::empty(),
                vk::ImageViewType::TYPE_3D,
                1,
            ),
        };
        let info = vk::ImageCreateInfo::default()
            .flags(flags)
            .image_type(image_type)
            .format(vk_format)
            .extent(vk::Extent3D {
                width,
                height,
                depth,
            })
            .mip_levels(levels)
            .array_layers(layers)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::STORAGE);
        let (raw, allocation) = device.allocator().create_image(&info, Memory::Gpu, name)?;
        // SAFETY: the image is live.
        unsafe { device.set_name(raw, name) };
        let all = range(layers);
        let view = match image_view(device, raw, sampled, vk_format, all, name) {
            Ok(view) => view,
            Err(error) => {
                device.retire(Retired::Image(raw, vk::ImageView::null(), allocation));
                return Err(error);
            }
        };
        // SAFETY: the view is of a live sampled image of the device. Shaders sample the image only
        // once a frame has left it in the shader-read-only layout, as `sampled` says.
        let index = match unsafe { device.bindless().add(device.raw(), view, None, name) } {
            Ok(index) => index,
            Err(error) => {
                device.retire(Retired::Image(raw, view, allocation));
                return Err(error);
            }
        };
        // From here on, dropping `image` retires what's made so far.
        let mut image = Self {
            device: device.clone(),
            raw,
            view,
            levels: Vec::new(),
            allocation: Some(allocation),
            size: [width, height],
            depth,
            shape,
            format,
            layout: vk::ImageLayout::UNDEFINED,
            hazard: Hazard::ANYTHING,
            index,
            name: name.to_owned(),
        };
        for level in 0..levels {
            let range = vk::ImageSubresourceRange {
                base_mip_level: level,
                level_count: 1,
                ..all
            };
            let name = format!("{name} level {level}");
            let written = if shape == Shape::Volume {
                vk::ImageViewType::TYPE_3D
            } else {
                vk::ImageViewType::TYPE_2D_ARRAY
            };
            let level_view = image_view(device, raw, written, vk_format, range, &name)?;
            // SAFETY: the view is of one level of a live storage image of the device. Shaders write
            // the image only in a pass that declares it, and that pass puts it in the general
            // layout.
            let slot = unsafe {
                device
                    .bindless()
                    .add_storage(device.raw(), level_view, &name)
            };
            match slot {
                Ok(slot) => image.levels.push((level_view, slot)),
                Err(error) => {
                    // SAFETY: nothing has used the view, and no slot holds it.
                    unsafe { device.raw().destroy_image_view(level_view, None) };
                    return Err(error);
                }
            }
        }
        Ok(image)
    }

    /// Its pixel format.
    pub fn format(&self) -> StorageFormat {
        self.format
    }

    /// Its first level's width and height in pixels; a face's for a cube.
    pub fn size(&self) -> [u32; 2] {
        self.size
    }

    /// Its texels deep: a volume's slices, and 1 for the rest.
    pub fn depth(&self) -> u32 {
        self.depth
    }

    /// How many mip levels it has.
    pub fn levels(&self) -> u32 {
        self.levels.len() as u32
    }

    /// Its slot in the bindless sets, for fragment shaders in any pass to sample.
    ///
    /// Shaders sample it as a `Texture2D`, a `TextureCube` for a cube, or a `Texture3D` for a
    /// volume. It is `Some` once the frames submitted have left it in the shader-read-only layout,
    /// as a last use that sampled it does. It is `None` until then, for example while its last use
    /// wrote it. A pass that declares it gets its slot from the pass.
    pub fn sampled(&self) -> Option<u32> {
        (self.layout == vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL).then_some(self.index)
    }

    /// The image, its sampled view and its size, for recording commands that use it.
    pub(crate) fn parts(&self) -> (vk::Image, vk::ImageView, vk::Extent2D) {
        let [width, height] = self.size;
        (self.raw, self.view, vk::Extent2D { width, height })
    }

    /// Every level of every layer: what its barriers cover.
    pub(crate) fn range(&self) -> vk::ImageSubresourceRange {
        range(if self.shape == Shape::Cube { 6 } else { 1 })
    }

    /// Its texture slot.
    ///
    /// Shaders may sample it only in a pass that samples it, or once a frame has left it in the
    /// shader-read-only layout.
    pub(crate) fn index(&self) -> u32 {
        self.index
    }

    /// Level `level`'s storage slot.
    ///
    /// # Panics
    ///
    /// If it hasn't that level.
    pub(crate) fn storage(&self, level: u32) -> u32 {
        let Some(&(_, slot)) = self.levels.get(level as usize) else {
            panic!(
                "storage image {:?} has {} levels, not a level {level}",
                self.name,
                self.levels.len()
            );
        };
        slot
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
}

impl Drop for StorageImage {
    fn drop(&mut self) {
        // The levels' views retire before the image they're of.
        for &(view, slot) in &self.levels {
            self.device.retire(Retired::StorageView(view, slot));
        }
        if let Some(allocation) = self.allocation.take() {
            self.device.retire(Retired::Texture(
                self.raw, self.view, allocation, self.index,
            ));
        }
    }
}

/// What a storage image is shaped as.
#[derive(Clone, Copy, PartialEq)]
enum Shape {
    Flat,
    Cube,
    /// 3D: written as a `RWTexture3D`, sampled as a `Texture3D`.
    Volume,
}

/// Every level of `layers` layers of a color image.
fn range(layers: u32) -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: 0,
        level_count: vk::REMAINING_MIP_LEVELS,
        base_array_layer: 0,
        layer_count: layers,
    }
}
