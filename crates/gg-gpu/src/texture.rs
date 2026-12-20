//! Textures: images that shaders sample, each through a bindless slot.
//!
//! A slot shows its texture's own image. Until the texture has one, the slot shows another
//! texture's image as a stand-in.

use std::iter;
use std::sync::Arc;

use ash::vk;
use gg_core::Result;

use crate::device::Retired;
use crate::image::image_view_swizzled;
use crate::vma::{Allocation, Memory};
use crate::{COLOR_RANGE, Device, UploadPath};

/// The most pixels a texture has on a side.
///
/// Every Vulkan 1.4 device, the required version, supports this size.
pub const MAX_TEXTURE_SIZE: u32 = 8192;

/// The most mip levels a texture has: a full chain of [`MAX_TEXTURE_SIZE`] pixels a side.
pub(crate) const MAX_LEVELS: usize = MAX_TEXTURE_SIZE.ilog2() as usize + 1;

/// The level sizes of a full mip chain of a `width` by `height` image, largest first.
///
/// Each level is half the one before, rounded down, with at least a pixel a side. The chain ends
/// at a single pixel. A mipmapped texture has these levels.
pub fn mip_sizes(width: u32, height: u32) -> impl Iterator<Item = [u32; 2]> {
    iter::successors(Some([width, height]), |&[width, height]| {
        (width > 1 || height > 1).then(|| [(width / 2).max(1), (height / 2).max(1)])
    })
}

/// The sizes and offsets of the first `count` levels of a `width` by `height` image's mip chain.
///
/// The levels' pixels are stored in `format` and packed in order. Each offset says where a
/// level's pixels start among all of them.
fn levels(
    format: TextureFormat,
    width: u32,
    height: u32,
    count: u32,
) -> impl Iterator<Item = ([u32; 2], u64)> {
    let mut offset = 0;
    mip_sizes(width, height)
        .take(count as usize)
        .map(move |size| {
            let at = offset;
            offset += format.level_bytes(size);
            (size, at)
        })
}

/// How a texture's pixels are stored, and how they read in shaders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextureFormat {
    /// 8-bit RGBA channels, read as they are, scaled to 0 to 1.
    ///
    /// For data, and for color that a shader decodes itself.
    Rgba8Unorm,
    /// 8-bit RGBA channels, read as color decoded from sRGB to linear before filtering.
    ///
    /// Alpha reads as it is. For color as images store it.
    Rgba8Srgb,
    /// Single 8-bit normalized channel, 1 byte a pixel, swizzled as `(1, 1, 1, R)` in shaders.
    ///
    /// For alpha masks, taking a quarter of RGBA8's memory.
    R8Unorm,
    /// Color compressed as BC7, in blocks of 4 by 4 pixels of 16 bytes each.
    ///
    /// It is sRGB-encoded like [`TextureFormat::Rgba8Srgb`]: color reads decoded to linear before
    /// filtering, and alpha reads as it is. Games' cooked textures store color this way. A side
    /// that isn't a multiple of 4, like a mip level's may not be, still ends in a whole block.
    Bc7Srgb,
    /// Data compressed as BC7, in the same blocks as [`TextureFormat::Bc7Srgb`].
    ///
    /// It reads like [`TextureFormat::Rgba8Unorm`]. Cooked materials' data maps store it.
    Bc7Unorm,
    /// Two channels of data compressed as BC5, in blocks of 4 by 4 pixels of 16 bytes each.
    ///
    /// Each channel takes 8 bytes of a block. It reads as red and green from 0 to 1, blue 0 and
    /// alpha 1. Cooked normal maps store their X and Y this way.
    Bc5Unorm,
    /// 16-bit floats in linear RGBA, 8 bytes a pixel, read as they are.
    ///
    /// For high-dynamic-range colors, like a sky's.
    Rgba16Float,
    /// High-dynamic-range colors compressed as BC6H, unsigned, in blocks of 4 by 4 pixels.
    ///
    /// Each block is 16 bytes. It reads like [`TextureFormat::Rgba16Float`], with alpha 1. Cooked
    /// skies store their colors this way.
    Bc6hUfloat,
}

impl TextureFormat {
    /// Every format.
    pub const ALL: [Self; 8] = [
        Self::Rgba8Unorm,
        Self::Rgba8Srgb,
        Self::R8Unorm,
        Self::Bc7Srgb,
        Self::Bc7Unorm,
        Self::Bc5Unorm,
        Self::Rgba16Float,
        Self::Bc6hUfloat,
    ];

    pub(crate) fn raw(self) -> vk::Format {
        match self {
            Self::Rgba8Unorm => vk::Format::R8G8B8A8_UNORM,
            Self::Rgba8Srgb => vk::Format::R8G8B8A8_SRGB,
            Self::R8Unorm => vk::Format::R8_UNORM,
            Self::Bc7Srgb => vk::Format::BC7_SRGB_BLOCK,
            Self::Bc7Unorm => vk::Format::BC7_UNORM_BLOCK,
            Self::Bc5Unorm => vk::Format::BC5_UNORM_BLOCK,
            Self::Rgba16Float => vk::Format::R16G16B16A16_SFLOAT,
            Self::Bc6hUfloat => vk::Format::BC6H_UFLOAT_BLOCK,
        }
    }

    /// Channel mapping for views of this format.
    pub(crate) fn components(self) -> vk::ComponentMapping {
        match self {
            Self::R8Unorm => vk::ComponentMapping {
                r: vk::ComponentSwizzle::ONE,
                g: vk::ComponentSwizzle::ONE,
                b: vk::ComponentSwizzle::ONE,
                a: vk::ComponentSwizzle::R,
            },
            Self::Rgba8Unorm
            | Self::Rgba8Srgb
            | Self::Bc7Srgb
            | Self::Bc7Unorm
            | Self::Bc5Unorm
            | Self::Rgba16Float
            | Self::Bc6hUfloat => vk::ComponentMapping::default(),
        }
    }

    /// Whether the format is compressed, in blocks of 4 by 4 pixels.
    ///
    /// Copies move a block whole, so a compressed texture is streamed, never written a pixel at a
    /// time.
    pub fn compressed(self) -> bool {
        self.block_size() != [1, 1]
    }

    /// How many bytes fill a texture of `size` pixels in this format.
    ///
    /// The bytes are laid out like [`Frame::stream_texture`] takes them: levels packed largest
    /// first. Without `mipmapped` there is only the first level; with it, every level
    /// [`mip_sizes`] gives.
    ///
    /// - A level of R8 has 1 byte a pixel, RGBA8 has 4, and 16-bit floats 8.
    /// - A level of BC7, BC5 or BC6H has 16 bytes per block of 4 by 4 pixels. Its sides round up
    ///   to whole blocks, so a one-pixel level has a block.
    ///
    /// A level's bytes are a multiple of a pixel's or block's. So each level starts as aligned as
    /// the first, which copies need.
    ///
    /// [`Frame::stream_texture`]: crate::Frame::stream_texture
    pub fn bytes(self, size: [u32; 2], mipmapped: bool) -> u64 {
        let levels = if mipmapped { usize::MAX } else { 1 };
        (mip_sizes(size[0], size[1]).take(levels))
            .map(|level| self.level_bytes(level))
            .sum()
    }

    /// How many bytes fill one mip level of `size` pixels.
    fn level_bytes(self, [width, height]: [u32; 2]) -> u64 {
        let [bw, bh] = self.block_size();
        u64::from(width.div_ceil(bw)) * u64::from(height.div_ceil(bh)) * self.block_bytes()
    }

    /// The pixels across and down of a texel block, which copies move whole.
    ///
    /// A block is 1 by 1 for R8, RGBA8 and 16-bit floats, and 4 by 4 for BC7, BC5 and BC6H.
    fn block_size(self) -> [u32; 2] {
        match self {
            Self::Rgba8Unorm | Self::Rgba8Srgb | Self::R8Unorm | Self::Rgba16Float => [1, 1],
            Self::Bc7Srgb | Self::Bc7Unorm | Self::Bc5Unorm | Self::Bc6hUfloat => [4, 4],
        }
    }

    /// The bytes of a texel block.
    ///
    /// Each level's and each copy's pixels start a multiple of this after the first's.
    pub(crate) fn block_bytes(self) -> u64 {
        match self {
            Self::R8Unorm => 1,
            Self::Rgba8Unorm | Self::Rgba8Srgb => 4,
            Self::Rgba16Float => 8,
            Self::Bc7Srgb | Self::Bc7Unorm | Self::Bc5Unorm | Self::Bc6hUfloat => 16,
        }
    }
}

/// An image shaders sample, in one of the [`TextureFormat`]s, through a bindless slot.
///
/// - Made with [`Texture::new`], it has an image of its own at once: one mip level or a full
///   chain. The pixels are undefined until a frame writes them
///   ([`Frame::write_texture`](crate::Frame::write_texture)). The UI's textures are made this way.
/// - Made with [`Texture::placed`], its slot shows another texture's image as a stand-in. An image
///   is streamed into it a part at a time ([`Texture::refill`], then
///   [`Frame::stream_texture`](crate::Frame::stream_texture)). Once the last part is there, that
///   image is shown in the stand-in's place
///   ([`Frame::finish_texture`](crate::Frame::finish_texture)). Another refill streams another
///   image, shown when it's there; the image before shows until then. The slot can show a
///   stand-in again ([`Frame::hide_texture`](crate::Frame::hide_texture)).
///
/// Dropping it retires its images and slot until the GPU is done with them. An image that other
/// textures' slots show as their stand-in retires only once no slot shows it.
pub struct Texture {
    device: Arc<Device>,
    index: u32,
    /// Its own image, which its slot shows: none while the slot shows a stand-in.
    shown: Option<Image>,
    /// The stand-in's image, which its slot shows while it has none of its own.
    ///
    /// It is held so the image lives while the slot shows it, however long the stand-in itself
    /// lives.
    stood_in: Option<Arc<Owned>>,
    /// The image being streamed into it, shown once the last part is copied.
    pending: Option<Pending>,
    /// Its debug name, which its errors use.
    name: String,
}

/// A texture's image in GPU memory, with its view.
pub(crate) struct Image {
    pub(crate) raw: vk::Image,
    pub(crate) view: vk::ImageView,
    /// The image, view and memory. Slots showing the image as a stand-in hold them too.
    owned: Arc<Owned>,
    pub(crate) extent: vk::Extent2D,
    pub(crate) levels: u32,
    pub(crate) format: TextureFormat,
    /// Whether a frame has filled or written it. Either leaves it in the shader-read-only layout.
    pub(crate) written: bool,
}

/// A texture's image and view in GPU memory.
///
/// Its texture holds it, and so do the textures whose slots show it as their stand-in. Once none
/// holds it, it retires until the GPU is done with the frames and copies that may use it. A slot
/// that stops showing it gets the new view in the recording frame's set at once. Each other set
/// gets the new view as its next frame begins. Retiring by frames covers that delay, like it does
/// for a texture's own image.
pub(crate) struct Owned {
    device: Arc<Device>,
    raw: vk::Image,
    view: vk::ImageView,
    /// Taken as it retires.
    allocation: Option<Allocation>,
}

impl Drop for Owned {
    fn drop(&mut self) {
        if let Some(allocation) = self.allocation.take() {
            (self.device).retire(Retired::Image(self.raw, self.view, allocation));
        }
    }
}

/// An image being streamed into a texture.
pub(crate) struct Pending {
    pub(crate) image: Image,
    /// How many bytes of its pixels have been copied, from the first.
    pub(crate) copied: u64,
    /// The submission of transfer-queue copies that hands it over to the graphics queue.
    ///
    /// It is set once the last part is recorded, and is 0 before.
    pub(crate) released: u64,
}

impl Texture {
    /// What every texture is made for: shaders sample it, and copies write it.
    pub(crate) const USAGE: vk::ImageUsageFlags = vk::ImageUsageFlags::from_raw(
        vk::ImageUsageFlags::SAMPLED.as_raw() | vk::ImageUsageFlags::TRANSFER_DST.as_raw(),
    );

    /// Makes a texture `name` of `width` by `height` pixels, in a free unplaced bindless slot.
    ///
    /// It has the full [`mip_sizes`] chain if `mipmapped`, else one level. It has an image of its
    /// own at once. The image's pixels are undefined until a frame writes them.
    ///
    /// # Panics
    ///
    /// If a side is 0, or more than [`MAX_TEXTURE_SIZE`].
    pub fn new(
        device: &Arc<Device>,
        width: u32,
        height: u32,
        format: TextureFormat,
        mipmapped: bool,
        name: &str,
    ) -> Result<Self> {
        Self::with_image(device, None, [width, height], (format, mipmapped), name)
    }

    /// Makes a texture `name` of `width` by `height` pixels of `format`, one level, in placed slot
    /// `slot`, with an image of its own at once.
    ///
    /// It is [`Texture::new`]'s texture at a known index, so a frame writes it
    /// ([`Frame::write_texture`](crate::Frame::write_texture)) before any shader samples it.
    ///
    /// # Panics
    ///
    /// - If a side is 0, or more than [`MAX_TEXTURE_SIZE`].
    /// - If `slot` isn't placed, or is in use: by a texture, or by one dropped while the GPU may
    ///   still sample it.
    pub fn placed_with_image(
        device: &Arc<Device>,
        slot: u32,
        [width, height]: [u32; 2],
        format: TextureFormat,
        name: &str,
    ) -> Result<Self> {
        Self::with_image(device, Some(slot), [width, height], (format, false), name)
    }

    /// [`Texture::new`] in `slot`, or in a free unplaced slot for `None`.
    fn with_image(
        device: &Arc<Device>,
        slot: Option<u32>,
        [width, height]: [u32; 2],
        (format, mipmapped): (TextureFormat, bool),
        name: &str,
    ) -> Result<Self> {
        // The slot first: a refused one leaves no image behind.
        let bindless = device.bindless();
        let index = bindless.reserve(slot, name)?;
        let image = match Image::new(device, width, height, format, mipmapped, name) {
            Ok(image) => image,
            Err(error) => {
                // SAFETY: the slot was free when it was reserved, and nothing wrote it since.
                unsafe { bindless.remove(device.raw(), index) };
                return Err(error);
            }
        };
        // SAFETY: the view is of a live sampled image. The image is in the shader-read-only layout
        // before any shader can sample it, because frames write it first. No frame uses the slot,
        // because it was free when it was reserved.
        unsafe { bindless.write(device.raw(), image.view, index) };
        Ok(Self {
            device: device.clone(),
            index,
            shown: Some(image),
            stood_in: None,
            pending: None,
            name: name.to_owned(),
        })
    }

    /// Makes a texture `name` in placed slot `slot`, with no image of its own.
    ///
    /// `slot` is one of the first [`PLACED_TEXTURES`](crate::PLACED_TEXTURES), so its index is
    /// known before the texture is made. Its slot shows the image `stand_in` shows, like a
    /// [`Texture::new`] texture does, until an image streamed into it is shown. The texture holds
    /// the stand-in's image while its slot shows it. So the stand-in may be dropped, refilled or
    /// hidden meanwhile. The image retires once neither the stand-in nor a slot
    /// showing it holds it.
    ///
    /// # Panics
    ///
    /// - If `slot` isn't placed.
    /// - If `slot` is in use: by a texture, or by one dropped while the GPU may still sample it.
    /// - If `stand_in` has no image of its own, or another device made it.
    pub fn placed(device: &Arc<Device>, slot: u32, stand_in: &Texture, name: &str) -> Result<Self> {
        device.check_made("the stand-in", stand_in.device());
        let stood_in = stand_in.image_shown("a stand-in");
        let bindless = device.bindless();
        let index = bindless.reserve(Some(slot), name)?;
        // SAFETY: the view is of a live sampled image. Frames write the image before any shader
        // samples it, like for the texture it's of. The texture holds the image while its slot
        // shows it. No frame uses the slot, because it was free when it was reserved.
        unsafe { bindless.write(device.raw(), stood_in.view, index) };
        Ok(Self {
            device: device.clone(),
            index,
            shown: None,
            stood_in: Some(stood_in.owned.clone()),
            pending: None,
            name: name.to_owned(),
        })
    }

    /// Makes an image for the texture to stream pixels into.
    ///
    /// The image is `width` by `height` in `format`, with the full [`mip_sizes`] chain if
    /// `mipmapped`, else one level. Frames then copy its pixels a part at a time
    /// ([`Frame::stream_texture`](crate::Frame::stream_texture)). Once the last part is there, a
    /// frame shows the image in the texture's slot
    /// ([`Frame::finish_texture`](crate::Frame::finish_texture)), replacing what the slot showed.
    /// An earlier image not yet shown retires, with whatever was copied into it. If this fails,
    /// the texture is as it was.
    ///
    /// # Panics
    ///
    /// If a side is 0, or more than [`MAX_TEXTURE_SIZE`].
    pub fn refill(
        &mut self,
        width: u32,
        height: u32,
        format: TextureFormat,
        mipmapped: bool,
    ) -> Result<()> {
        let image = Image::new(&self.device, width, height, format, mipmapped, &self.name)?;
        let pending = Pending {
            image,
            copied: 0,
            released: 0,
        };
        if let Some(old) = self.pending.replace(pending) {
            old.image.retire();
        }
        Ok(())
    }

    /// An image of `size` pixels in `format`, one level, named as the texture is, for a frame to
    /// show in its slot ([`Frame::show_cleared`](crate::Frame::show_cleared)).
    ///
    /// # Panics
    ///
    /// If a side is 0, or more than [`MAX_TEXTURE_SIZE`].
    pub(crate) fn new_image(
        &self,
        [width, height]: [u32; 2],
        format: TextureFormat,
    ) -> Result<Image> {
        Image::new(&self.device, width, height, format, false, &self.name)
    }

    /// Drops the image being streamed into the texture, if any.
    ///
    /// The image retires, with whatever was copied into it, once the frames and copies that may
    /// use it have finished. The slot keeps showing what it shows. Use it for an image given up on
    /// before it's shown, like a replaced one.
    pub fn discard(&mut self) {
        if let Some(pending) = self.pending.take() {
            pending.image.retire();
        }
    }

    /// How many bytes frames have copied into the image being streamed, from the first.
    ///
    /// It is 0 without such an image.
    pub fn streamed(&self) -> u64 {
        self.pending.as_ref().map_or(0, |pending| pending.copied)
    }

    /// Updates the debug name used for newly allocated images when this placed texture slot is
    /// reused.
    pub fn set_name(&mut self, name: &str) {
        self.name.clear();
        self.name.push_str(name);
    }

    /// Where shaders find the texture in the bindless sets' texture array.
    pub fn index(&self) -> u32 {
        self.index
    }

    /// The width and height in pixels of the first, largest level of the image it shows.
    ///
    /// It is `[0, 0]` while its slot shows a stand-in.
    pub fn size(&self) -> [u32; 2] {
        self.shown.as_ref().map_or([0, 0], Image::size)
    }

    /// The handle of the device that made it.
    pub(crate) fn device(&self) -> vk::Device {
        self.device.handle()
    }

    /// The image it shows, if it has one of its own.
    pub(crate) fn shown(&self) -> Option<&Image> {
        self.shown.as_ref()
    }

    /// The image it shows.
    ///
    /// # Panics
    ///
    /// If its slot shows a stand-in. `what` names the image in the message.
    pub(crate) fn image_shown(&self, what: &str) -> &Image {
        self.shown.as_ref().unwrap_or_else(|| {
            panic!(
                "{what} is a texture with an image of its own, but texture {:?}'s slot shows a \
                 stand-in: one `Texture::new` made, or one streamed into it and shown",
                self.name
            )
        })
    }

    /// Like [`Texture::image_shown`], to write.
    pub(crate) fn image_shown_mut(&mut self, what: &str) -> &mut Image {
        self.image_shown(what);
        self.shown.as_mut().expect("just checked")
    }

    /// The image being streamed into it, if one is.
    pub(crate) fn pending_mut(&mut self) -> Option<&mut Pending> {
        self.pending.as_mut()
    }

    /// Shows `image` in the texture's own state, not the slot.
    ///
    /// The frame rewrites the slot, and comes first. Returns the image the texture showed, which
    /// the caller retires. Lets go of the stand-in's image, which retires once nothing else holds
    /// it.
    pub(crate) fn show(&mut self, image: Image) -> Option<Image> {
        self.stood_in = None;
        self.shown.replace(image)
    }

    /// Shows `stand_in`'s image in the texture's own state, not the slot.
    ///
    /// The frame rewrites the slot, and comes first. The texture holds the image while the slot
    /// shows it, and lets go of any earlier stand-in's. The caller takes and retires the image of
    /// its own that the texture showed.
    pub(crate) fn stand_in(&mut self, stand_in: &Image) {
        self.stood_in = Some(stand_in.owned.clone());
    }

    /// Takes the image being streamed into it, if one is: to show, or to retire.
    pub(crate) fn take_pending(&mut self) -> Option<Pending> {
        self.pending.take()
    }

    /// Takes the image it shows, if it has one of its own, to retire. Its slot shows a stand-in.
    pub(crate) fn take_shown(&mut self) -> Option<Image> {
        self.shown.take()
    }
}

impl Image {
    /// Makes an image of `width` by `height` pixels in `format`, in GPU memory, for a texture on
    /// `device`.
    ///
    /// It has the full [`mip_sizes`] chain if `mipmapped`, else one level. The image and its view
    /// are named `name`.
    ///
    /// # Panics
    ///
    /// If a side is 0, or more than [`MAX_TEXTURE_SIZE`].
    fn new(
        device: &Arc<Device>,
        width: u32,
        height: u32,
        format: TextureFormat,
        mipmapped: bool,
        name: &str,
    ) -> Result<Self> {
        let sides = 1..=MAX_TEXTURE_SIZE;
        assert!(
            sides.contains(&width) && sides.contains(&height),
            "a {width}x{height} texture, but textures are 1 to {MAX_TEXTURE_SIZE} pixels a side"
        );
        let levels = if mipmapped {
            mip_sizes(width, height).count() as u32
        } else {
            1
        };
        // Host copies need this usage. Only devices whose drivers say it's free upload that way,
        // unless a test asks.
        let usage = if device.upload_path() == UploadPath::HostImageCopy {
            Texture::USAGE | vk::ImageUsageFlags::HOST_TRANSFER_EXT
        } else {
            Texture::USAGE
        };
        let extent = vk::Extent2D { width, height };
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format.raw())
            .extent(extent.into())
            .mip_levels(levels)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage);
        let (raw, allocation) = device.allocator().create_image(&info, Memory::Gpu, name)?;
        // SAFETY: the image is live.
        unsafe { device.set_name(raw, name) };
        let shape = vk::ImageViewType::TYPE_2D;
        let view = match image_view_swizzled(
            device,
            raw,
            shape,
            info.format,
            COLOR_RANGE,
            format.components(),
            name,
        ) {
            Ok(view) => view,
            Err(error) => {
                device.retire(Retired::Image(raw, vk::ImageView::null(), allocation));
                return Err(error);
            }
        };
        Ok(Self {
            raw,
            view,
            owned: Arc::new(Owned {
                device: device.clone(),
                raw,
                view,
                allocation: Some(allocation),
            }),
            extent,
            levels,
            format,
            written: false,
        })
    }

    /// The width and height in pixels, of its first and largest level.
    pub(crate) fn size(&self) -> [u32; 2] {
        [self.extent.width, self.extent.height]
    }

    /// Its mip levels' sizes, largest first, and where each level's pixels start.
    ///
    /// The offsets count among all levels' pixels, packed in order. A level's bytes are a multiple
    /// of its format's pixel's or block's, so each level starts as aligned as the first.
    pub(crate) fn levels(&self) -> impl Iterator<Item = ([u32; 2], u64)> {
        levels(
            self.format,
            self.extent.width,
            self.extent.height,
            self.levels,
        )
    }

    /// How many bytes of its format fill all its levels.
    pub(crate) fn bytes(&self) -> u64 {
        self.format.bytes(self.size(), self.levels > 1)
    }

    /// Retires the image until the GPU is done with the frames and copies that may use it.
    ///
    /// It retires only once no slot showing it as a stand-in holds it.
    pub(crate) fn retire(self) {
        drop(self);
    }
}

impl Drop for Texture {
    fn drop(&mut self) {
        // The slot retires first, by the same frames as the images it may show. The images go
        // once nothing else holds them.
        self.device.retire(Retired::Slot(self.index));
        if let Some(pending) = self.pending.take() {
            pending.image.retire();
        }
        if let Some(image) = self.shown.take() {
            image.retire();
        }
        self.stood_in = None;
    }
}

/// The part of a texture's pixels that one copy takes, as the image regions it fills.
///
/// A part is whole rows of texel blocks of one level. When what's left of the texture fits a
/// copy, a part is every level from one on instead, so a mip tail's small levels go together.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Part {
    pub(crate) regions: [Region; MAX_LEVELS],
    /// How many of `regions` there are.
    pub(crate) count: usize,
    /// Where its bytes start among the texture's, and how many. They are the regions' bytes, in
    /// order.
    pub(crate) offset: u64,
    pub(crate) bytes: u64,
}

/// A region of a part: rows of one level, from the top texel row `y` down.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Region {
    pub(crate) level: u32,
    /// Where its bytes start among the texture's pixels, and how many.
    pub(crate) offset: u64,
    pub(crate) bytes: u64,
    pub(crate) y: u32,
    /// Its texels across (the level's) and down.
    pub(crate) size: [u32; 2],
}

impl Part {
    pub(crate) fn regions(&self) -> &[Region] {
        &self.regions[..self.count]
    }
}

/// The next part of a texture's pixels to copy, after the first `copied` bytes.
///
/// The pixels are in `format`, in the levels `levels` gives like [`Image::levels`] does. A part
/// is as many bytes as fit `budget`, but at least the smallest whole part, so each copy makes
/// progress. A part is either:
///
/// - Whole rows of blocks of one level. Their count is a multiple of `unit`, the copying queue's
///   transfer granularity down, in blocks, unless the rows reach the level's bottom. There Vulkan
///   lets a copy's extent be unaligned, and a compressed image's copy end inside a block
///   (VUID-vkCmdCopyBufferToImage-imageOffset-07738 and -dstImage-00207 and -00208).
/// - Every level left, from the start of a level, when they all fit. So a mip tail of small
///   levels goes in one copy.
///
/// A part's bytes start where a level's or row's do. That is a multiple of the texel block's bytes
/// after the first (VUID-vkCmdCopyBufferToImage-dstImage-07975).
///
/// # Panics
///
/// If every byte is copied already.
pub(crate) fn next_part(
    format: TextureFormat,
    levels: impl Iterator<Item = ([u32; 2], u64)>,
    unit: u32,
    copied: u64,
    budget: u64,
) -> Part {
    let [bw, bh] = format.block_size();
    let unit = unit.max(1);
    let mut all = [([0; 2], 0); MAX_LEVELS];
    let mut count = 0;
    for (slot, level) in all.iter_mut().zip(levels) {
        *slot = level;
        count += 1;
    }
    let all = &all[..count];
    let total = all
        .last()
        .map_or(0, |&(size, at)| at + format.level_bytes(size));
    assert!(
        copied < total,
        "every part of the texture is copied already"
    );
    let level = (all.iter())
        .rposition(|&(_, at)| at <= copied)
        .expect("a level holds the next byte");
    let ([width, height], at) = all[level];
    let row_bytes = u64::from(width.div_ceil(bw)) * format.block_bytes();
    let rows = height.div_ceil(bh);
    debug_assert!(
        (copied - at).is_multiple_of(row_bytes),
        "a part ends at a row"
    );
    let row = ((copied - at) / row_bytes) as u32;
    let left = rows - row;
    let mut part = Part {
        regions: [Region::default(); MAX_LEVELS],
        count: 0,
        offset: copied,
        bytes: 0,
    };
    let smallest = u64::from(unit.min(left)) * row_bytes;
    if row == 0 && total - at <= budget.max(smallest) {
        for (i, &(size, offset)) in all.iter().enumerate().skip(level) {
            // Transfer queues require each region's buffer offset to be a multiple of 4
            // (VUID-vkCmdCopyBufferToImage-commandBuffer-07737). Staging starts 16-byte aligned,
            // so stop batching before any level whose offset relative to the part isn't.
            if i > level && !(offset - at).is_multiple_of(4) {
                break;
            }
            let bytes = format.level_bytes(size);
            part.regions[part.count] = Region {
                level: i as u32,
                offset,
                bytes,
                y: 0,
                size,
            };
            part.count += 1;
            part.bytes += bytes;
        }
        return part;
    }
    let want = (budget / row_bytes).min(u64::from(u32::MAX)) as u32;
    let mut take = want / unit * unit;
    if take == 0 {
        take = unit;
    }
    let take = take.min(left);
    let y = row * bh;
    part.regions[0] = Region {
        level: level as u32,
        offset: at + u64::from(row) * row_bytes,
        bytes: u64::from(take) * row_bytes,
        y,
        size: [width, (take * bh).min(height - y)],
    };
    part.count = 1;
    part.bytes = part.regions[0].bytes;
    part
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_chain_halves_each_side_down_to_a_pixel() {
        let sizes: Vec<_> = mip_sizes(211, 5).collect();
        let expected = [
            [211, 5],
            [105, 2],
            [52, 1],
            [26, 1],
            [13, 1],
            [6, 1],
            [3, 1],
            [1, 1],
        ];
        assert_eq!(sizes, expected);
        assert_eq!(mip_sizes(1, 1).collect::<Vec<_>>(), [[1, 1]]);
        assert_eq!(mip_sizes(1, MAX_TEXTURE_SIZE).count(), MAX_LEVELS);
    }

    #[test]
    fn each_levels_pixels_start_after_the_ones_before() {
        let at: Vec<_> = levels(TextureFormat::Rgba8Srgb, 5, 3, 3).collect();
        assert_eq!(at, [([5, 3], 0), ([2, 1], 60), ([1, 1], 68)]);
        // One level of a texture that isn't mipmapped.
        let first = levels(TextureFormat::Rgba8Unorm, 5, 3, 1);
        assert_eq!(first.collect::<Vec<_>>(), [([5, 3], 0)]);
    }

    #[test]
    fn bc7_levels_are_whole_blocks_whatever_their_sides() {
        let bc7 = TextureFormat::Bc7Srgb;
        // 13x5 is 4 by 2 blocks, 6x2 is 2 by 1, and 3x1 and 1x1 are a block each.
        let at: Vec<_> = levels(bc7, 13, 5, 4).collect();
        assert_eq!(
            at,
            [([13, 5], 0), ([6, 2], 128), ([3, 1], 160), ([1, 1], 176)]
        );
        assert_eq!(bc7.bytes([13, 5], true), 192);
        assert_eq!(bc7.bytes([13, 5], false), 128);
        // A pixel, and a block's sides and one past them.
        assert_eq!(levels(bc7, 1, 1, 1).collect::<Vec<_>>(), [([1, 1], 0)]);
        assert_eq!(bc7.bytes([1, 1], false), 16);
        assert_eq!(bc7.bytes([1, 1], true), 16);
        assert_eq!(bc7.bytes([4, 4], false), 16);
        assert_eq!(bc7.bytes([5, 4], false), 32);
        assert_eq!(bc7.bytes([5, 5], false), 64);
        assert_eq!(bc7.bytes([8192, 8192], false), 8192 * 8192);
        // BC6H's blocks are BC7's size; a pixel of 16-bit floats is twice RGBA8's.
        let bc6h = TextureFormat::Bc6hUfloat;
        assert_eq!(bc6h.bytes([13, 5], true), bc7.bytes([13, 5], true));
        assert_eq!(TextureFormat::Rgba16Float.bytes([3, 2], true), (6 + 1) * 8);
    }

    #[test]
    fn bytes_fill_the_last_level_and_start_every_level_aligned() {
        for format in TextureFormat::ALL {
            // Copies need each level aligned to the format's texel block size.
            let alignment = format.block_bytes();
            for size in [[1, 1], [2, 2], [3, 7], [4, 4], [13, 5], [64, 1], [211, 5]] {
                let count = mip_sizes(size[0], size[1]).count() as u32;
                let all: Vec<_> = levels(format, size[0], size[1], count).collect();
                let ([width, height], at) = *all.last().expect("a level");
                let last = format.bytes([width, height], false);
                assert_eq!(at + last, format.bytes(size, true), "{format:?} {size:?}");
                // The second level's pixels start right after only the first level's.
                let first = all.get(1).map_or(at + last, |&(_, second)| second);
                assert_eq!(first, format.bytes(size, false), "{format:?} {size:?}");
                assert!(all.iter().all(|&(_, at)| at % alignment == 0), "{all:?}");
            }
        }
    }

    /// The regions and bytes of the parts that copy a `size` texture in `format`, one per call.
    ///
    /// Each part is within `budget`, except the smallest whole part, with rows in multiples of
    /// `unit`.
    fn parts(
        format: TextureFormat,
        size: [u32; 2],
        mipmapped: bool,
        unit: u32,
        budget: u64,
    ) -> Vec<(Vec<Region>, u64)> {
        let count = if mipmapped {
            mip_sizes(size[0], size[1]).count() as u32
        } else {
            1
        };
        let total = format.bytes(size, mipmapped);
        let mut copied = 0;
        let mut parts = Vec::new();
        while copied < total {
            let levels = levels(format, size[0], size[1], count);
            let part = next_part(format, levels, unit, copied, budget);
            assert_eq!(part.offset, copied, "a part follows the one before");
            let bytes: u64 = part.regions().iter().map(|region| region.bytes).sum();
            assert_eq!(bytes, part.bytes, "a part's bytes are its regions'");
            parts.push((part.regions().to_vec(), part.bytes));
            copied += part.bytes;
        }
        assert_eq!(copied, total, "the parts cover the texture exactly");
        parts
    }

    /// The first level goes in four parts: rows of 256 bytes, 16 to a 4 KiB budget.
    ///
    /// The second level, 4 KiB, goes whole. Then the tail of five levels, 1,364 bytes, goes at
    /// once.
    #[test]
    fn parts_are_whole_rows_within_the_budget_and_a_mip_tail_at_once() {
        let rgba8 = TextureFormat::Rgba8Srgb;
        let parts = parts(rgba8, [64, 64], true, 1, 4096);
        let rows = |y, height| Region {
            level: 0,
            offset: u64::from(y) * 256,
            bytes: u64::from(height) * 256,
            y,
            size: [64, height],
        };
        assert_eq!(parts[0], (vec![rows(0, 16)], 4096));
        assert_eq!(parts[3], (vec![rows(48, 16)], 4096));
        assert_eq!(parts[4].0[0].level, 1);
        assert_eq!(parts[4].1, 4096);
        let (tail, bytes) = &parts[5];
        assert_eq!(bytes, &1364);
        let levels: Vec<_> = tail.iter().map(|region| region.level).collect();
        assert_eq!(levels, [2, 3, 4, 5, 6]);
        assert_eq!(tail[0].offset, 4096 * 5);
        assert_eq!(
            tail[4],
            Region {
                level: 6,
                offset: 4096 * 5 + 1024 + 256 + 64 + 16,
                bytes: 4,
                y: 0,
                size: [1, 1],
            }
        );
        assert_eq!(parts.len(), 6);
        // A budget that holds the whole texture takes it at once.
        let whole = self::parts(rgba8, [64, 64], true, 1, 1 << 20);
        assert_eq!(whole.len(), 1);
        assert_eq!(whole[0].0.len(), 7);
    }

    /// With a granularity of 8 rows, a part is 8 rows when the budget holds 3, and 16 when it
    /// holds 19.
    ///
    /// The rows left at a level's bottom go at any count.
    #[test]
    fn parts_rows_are_multiples_of_the_granularity_unless_they_reach_the_bottom() {
        let rgba8 = TextureFormat::Rgba8Unorm;
        let parts = parts(rgba8, [64, 36], false, 8, 3 * 256);
        let heights: Vec<_> = parts
            .iter()
            .map(|(regions, _)| regions[0].size[1])
            .collect();
        assert_eq!(heights, [8, 8, 8, 8, 4]);
        let ys: Vec<_> = parts.iter().map(|(regions, _)| regions[0].y).collect();
        assert_eq!(ys, [0, 8, 16, 24, 32]);
        let parts = self::parts(rgba8, [64, 36], false, 8, 19 * 256);
        let heights: Vec<_> = parts
            .iter()
            .map(|(regions, _)| regions[0].size[1])
            .collect();
        assert_eq!(heights, [16, 16, 4]);
    }

    /// BC7's rows are rows of blocks, 4 texels down.
    ///
    /// A part's extent can reach the level's bottom inside a block. A 13x5 chain's first level is
    /// two block rows of 64 bytes. It goes in one part under a granularity of 2 blocks, though the
    /// budget holds one row. Its tail goes together.
    #[test]
    fn bc7_parts_are_rows_of_blocks() {
        let bc7 = TextureFormat::Bc7Srgb;
        let parts = parts(bc7, [13, 5], true, 2, 64);
        assert_eq!(parts.len(), 2);
        assert_eq!(
            parts[0].0,
            [Region {
                level: 0,
                offset: 0,
                bytes: 128,
                y: 0,
                size: [13, 5],
            }]
        );
        let levels: Vec<_> = parts[1].0.iter().map(|region| region.level).collect();
        assert_eq!((levels, parts[1].1), (vec![1, 2, 3], 64));
        // A row of blocks at a time, the last reaching the bottom 1 texel down.
        let parts = self::parts(bc7, [8, 9], false, 1, 32);
        let rows: Vec<_> = parts
            .iter()
            .map(|(regions, _)| (regions[0].y, regions[0].size[1], regions[0].offset))
            .collect();
        assert_eq!(rows, [(0, 4, 0), (4, 4, 32), (8, 1, 64)]);
        // Every part's bytes start a multiple of a block's bytes in.
        for format in TextureFormat::ALL {
            for (regions, _) in self::parts(format, [37, 21], true, 3, 500) {
                for region in regions {
                    assert!(
                        region.offset.is_multiple_of(format.block_bytes()),
                        "{region:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn r8_unorm_mip_tail_parts_keep_four_byte_relative_offsets() {
        let r8 = TextureFormat::R8Unorm;
        let swizzle = r8.components();
        assert_eq!(
            (swizzle.r, swizzle.g, swizzle.b, swizzle.a),
            (
                vk::ComponentSwizzle::ONE,
                vk::ComponentSwizzle::ONE,
                vk::ComponentSwizzle::ONE,
                vk::ComponentSwizzle::R,
            )
        );
        for size in [[5, 3], [13, 5], [211, 5], [512, 341]] {
            assert_eq!(
                r8.bytes(size, true) * 4,
                TextureFormat::Rgba8Unorm.bytes(size, true),
                "{size:?} takes a quarter of RGBA8's bytes"
            );
            for (unit, budget) in [(1, 1 << 20), (1, 64), (4, 256)] {
                let parts = parts(r8, size, true, unit, budget);
                for (regions, _) in parts {
                    let part_offset = regions[0].offset;
                    for region in regions {
                        assert!(
                            (region.offset - part_offset).is_multiple_of(4),
                            "{size:?} unit={unit} budget={budget}: region {region:?} relative to \
                             part {part_offset} isn't 4-byte aligned"
                        );
                    }
                }
            }
        }
    }

    #[test]
    #[should_panic(expected = "copied already")]
    fn a_texture_copied_whole_has_no_next_part() {
        let rgba8 = TextureFormat::Rgba8Srgb;
        let _ = next_part(rgba8, levels(rgba8, 2, 2, 1), 1, 16, 16);
    }
}
