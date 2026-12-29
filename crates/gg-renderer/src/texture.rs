//! Textures shaders sample: games' textures and the engine's white one.
//!
//! Handles are strictly monotonic; the renderer maps each handle to its physical bindless slot
//! (or its kind's stand-in once removed) through the bindless texture-slot table.

use std::array;
use std::borrow::Cow;

use gg_core::math::srgb_to_linear;
use gg_core::{Error, Result};
use gg_gpu::{MAX_TEXTURE_SIZE, PLACED_TEXTURES, TextureFormat, mip_sizes};

use crate::sky::{SkySunData, find_sky_sun};
use crate::{ShaderData, codes};

/// A handle [`Textures::add`] handed out, or the engine's white texture. In shader parameters it's
/// a `uint` handle, mapped to its physical bindless slot when sampled.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, ShaderData)]
pub struct Texture {
    pub(crate) index: u32,
}

impl Texture {
    /// The engine's white texture, a pixel across: what a color-only sprite shows.
    pub const WHITE: Self = Self { index: 0 };

    /// The order [`Textures::add`] handed it out in, from 0 (the white texture's). It finds the
    /// texture's name where the handle is the renderer's own.
    pub fn index(self) -> u32 {
        self.index
    }
}

/// Whether a texture has smaller mip levels, and how a frame makes them as it copies the texture
/// to the GPU.
///
/// Smaller levels are sampled where the texture is drawn smaller, rather than shimmering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mipmaps {
    /// One level, like sprites' textures: a sheet's cells would mix in smaller levels.
    None,
    /// Each level averages the last level's colors in linear space, and its alpha.
    ///
    /// It suits textures whose alpha nothing reads, like an opaque material's. Such a texture's
    /// transparent pixels' colors still show.
    Averaged,
    /// Each level averages the last level's colors weighted by alpha, and its alpha.
    ///
    /// The weighting keeps transparent pixels' colors from bleeding. It suits textures whose alpha
    /// is coverage, like masked or blended materials'.
    AlphaWeighted,
    /// Like `AlphaWeighted`, with each level's alpha scaled.
    ///
    /// The scale brings the share of the level's texels at or above `cutoff` (an alpha byte)
    /// nearest the first level's. It suits a masked material's colors. Their thin parts would
    /// otherwise fall under the cutoff and vanish at a distance.
    Coverage { cutoff: u8 },
}

/// What a texture's texels are.
///
/// It is one of:
///
/// - sRGB colors with [`Mipmaps`] (which converts to one) or with levels made;
/// - data, like a font's distance field, read as stored bytes from 0 to 1, one level;
/// - BC7 colors, as packages hold them;
/// - a material's map ([`Map`]) with its full chain, stored or compressed;
/// - HDR colors, like a sky's, one level, stored or compressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Texels {
    Color(Mipmaps),
    /// Colors like [`Color`](Self::Color)'s, with [`mip_sizes`]' full chain made already.
    ///
    /// Each level's RGBA8 rows follow the last's, largest first, as [`add_levels`] makes them
    /// (the engine's loader, off the main thread). A frame makes none.
    ColorLevels,
    Data,
    /// Single-channel alpha mask, 1 byte a texel, read in shaders as `(1, 1, 1, alpha)`.
    ///
    /// A frame makes the rest of the mip chain by area-averaging ([`add_mask_mipmaps`]).
    Mask,
    /// Single-channel alpha mask like [`Mask`](Self::Mask)'s, with its full mip chain made already.
    MaskLevels,
    /// [`Color`](Self::Color)'s colors as BC7: 4 by 4 blocks of 16 bytes, rows top first, per
    /// level, largest first.
    ///
    /// Edge blocks cover a side that isn't a multiple of 4. There's one level, or if `mipmapped`,
    /// the cooker's full [`mip_sizes`] chain. A frame makes none.
    Bc7 {
        mipmapped: bool,
    },
    /// A material's map, read as stored, each channel a byte from 0 to 1: its first level's RGBA8
    /// rows.
    ///
    /// A frame makes the rest of the chain. Each level averages the last's values by area
    /// ([`add_map_mipmaps`]).
    Map(Map),
    /// A map like [`Map`](Self::Map)'s, with its full chain made already by the engine's loader,
    /// off the main thread.
    ///
    /// A metallic-roughness map's chain may be widened by its normal map's spread
    /// ([`widen_by_normals`]). A frame makes none.
    MapLevels(Map),
    /// A compressed map, with blocks like [`Bc7`](Self::Bc7)'s.
    ///
    /// It's BC5 if `bc5` (a [`Map::Normal`]'s X and Y, as the cooker makes them). Otherwise it's
    /// BC7 (the cooker's [`Map::MetallicRoughness`], or any map in a model's DDS). There's one
    /// level, or if `mipmapped`, the full chain. A frame makes none.
    CompressedMap {
        map: Map,
        bc5: bool,
        mipmapped: bool,
    },
    /// Linear HDR colors, as a `.hdr` image holds them.
    ///
    /// They are RGBA rows of 16-bit floats, 8 bytes a texel, tightly packed, top row first, one
    /// level, read as they are.
    Hdr,
    /// HDR colors compressed as unsigned BC6H, as a game's package holds a sky.
    ///
    /// They are one level's 4 by 4 blocks of 16 bytes, laid out like [`Bc7`](Self::Bc7)'s. They
    /// are read like [`Hdr`](Self::Hdr)'s, with alpha 1.
    Bc6h,
}

/// What a material's map holds. It picks the map's stand-in and how the cooker compresses it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Map {
    /// A value per channel, like glTF's metallic-roughness map: roughness in green and metallic in
    /// blue. An occlusion map is one too, with occlusion in red. White stands in, leaving a
    /// material's factors as they are. Compressed as BC7.
    MetallicRoughness,
    /// A normal map: the tangent-space normal's X and Y in red and green, 0 to 1 for -1 to 1.
    ///
    /// Shaders make Z and ignore blue. A flat normal stands in. The cooker compresses it as BC5,
    /// which holds only the two. A model's DDS image may hold it as BC7.
    Normal,
}

/// What a texture's texels stand for.
///
/// Replacements keep to it. It picks the stand-in the texture's slot shows until its image arrives:
/// white for colors and metallic-roughness maps, zeros for data, a flat normal for normal maps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Color,
    Data,
    Map(Map),
}

impl From<Mipmaps> for Texels {
    fn from(mipmaps: Mipmaps) -> Self {
        Self::Color(mipmaps)
    }
}

impl Texels {
    pub(crate) fn kind(self) -> Kind {
        match self {
            Self::Color(_) | Self::ColorLevels | Self::Bc7 { .. } | Self::Hdr | Self::Bc6h => {
                Kind::Color
            }
            Self::Data | Self::Mask | Self::MaskLevels => Kind::Data,
            Self::Map(map) | Self::MapLevels(map) | Self::CompressedMap { map, .. } => {
                Kind::Map(map)
            }
        }
    }

    /// These texels once their levels are made from the first ([`add_levels`]).
    ///
    /// Colors' and maps' texels gain levels. Others stay as they are.
    pub fn with_levels(self) -> Self {
        match self {
            Self::Color(mipmaps) if mipmaps != Mipmaps::None => Self::ColorLevels,
            Self::Map(map) => Self::MapLevels(map),
            Self::Mask => Self::MaskLevels,
            texels => texels,
        }
    }

    /// Whether the texture has the full mip chain, made by a frame or come with the texels.
    pub(crate) fn mipmapped(self) -> bool {
        match self {
            Self::Color(mipmaps) => mipmaps != Mipmaps::None,
            Self::ColorLevels
            | Self::Map(_)
            | Self::MapLevels(_)
            | Self::Mask
            | Self::MaskLevels => true,
            Self::Data | Self::Hdr | Self::Bc6h => false,
            Self::Bc7 { mipmapped } | Self::CompressedMap { mipmapped, .. } => mipmapped,
        }
    }

    /// The texture's GPU image format.
    pub(crate) fn format(self) -> TextureFormat {
        match self {
            Self::Color(_) | Self::ColorLevels => TextureFormat::Rgba8Srgb,
            Self::Data | Self::Map(_) | Self::MapLevels(_) => TextureFormat::Rgba8Unorm,
            Self::Mask | Self::MaskLevels => TextureFormat::R8Unorm,
            Self::Bc7 { .. } => TextureFormat::Bc7Srgb,
            Self::CompressedMap { bc5: false, .. } => TextureFormat::Bc7Unorm,
            Self::CompressedMap { bc5: true, .. } => TextureFormat::Bc5Unorm,
            Self::Hdr => TextureFormat::Rgba16Float,
            Self::Bc6h => TextureFormat::Bc6hUfloat,
        }
    }

    /// Bytes a `size` texture of these texels takes.
    ///
    /// For colors, data and maps a frame makes levels for, it's the first level's RGBA8. For texels
    /// that come with their levels, compressed or HDR, it's every level's.
    fn bytes(self, size: [u32; 2]) -> u64 {
        match self {
            Self::Color(_) | Self::Data | Self::Map(_) | Self::Mask => {
                self.format().bytes(size, false)
            }
            Self::ColorLevels
            | Self::MapLevels(_)
            | Self::MaskLevels
            | Self::Bc7 { .. }
            | Self::CompressedMap { .. }
            | Self::Hdr
            | Self::Bc6h => self.format().bytes(size, self.mipmapped()),
        }
    }
}

/// The textures a renderer's shaders sample, the engine's white one first.
///
/// Handles come at once. [`Uploads::take`](crate::Uploads::take) takes pixels for frames to stream
/// within budget, and slots show stand-ins until then. Replacements and removals follow in order. A
/// renderer samples only one `Textures`' textures.
pub struct Textures {
    /// Added, filled, replaced or removed since last taken, in order.
    pub(crate) changes: Vec<Change>,
    /// Writes into written textures since last taken, in order, after the changes.
    pub(crate) writes: Vec<Write>,
    /// The writes' pixels, each write's in turn.
    pub(crate) write_bytes: Vec<u8>,
    /// By monotonic handle.
    entries: Vec<Entry>,
    /// Live (non-removed) textures, including [`Texture::WHITE`]. Bounded by [`PLACED_TEXTURES`].
    live: u32,
}

/// A write of a region of a written texture ([`Textures::write`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Write {
    pub(crate) index: u32,
    pub(crate) origin: [u32; 2],
    pub(crate) size: [u32; 2],
    /// Where its pixels start in the bytes beside the writes.
    pub(crate) start: usize,
    /// Whether the texture holds data ([`Texels::Data`]), which no shadow's caster reads.
    pub(crate) data: bool,
}

impl Write {
    /// Its pixels' bytes, RGBA8.
    pub(crate) fn bytes(&self) -> usize {
        self.size[0] as usize * self.size[1] as usize * 4
    }
}

/// A texture handed out.
struct Entry {
    /// What its texels stand for, which replacements keep to.
    kind: Kind,
    /// Its name, size and texels, until its pixels come ([`Textures::fill`]).
    reserved: Option<(String, [u32; 2], Texels)>,
    /// Removed for good.
    removed: bool,
    /// A written texture's size ([`Textures::add_written`]).
    written: Option<[u32; 2]>,
}

/// A change [`Uploads::take`](crate::Uploads::take) carries to a renderer.
pub(crate) enum Change {
    /// A texture added: its slot, showing `kind`'s stand-in until an image arrives.
    ///
    /// A written texture's ([`Textures::reserve_written`]) has its size, and its image comes with
    /// its first write, cleared.
    Reserved {
        index: u32,
        name: String,
        kind: Kind,
        written: Option<[u32; 2]>,
    },
    /// A texture's first image, or a replacement.
    Image(Added),
    /// A written texture added, with its first image: its slot shows it from the frame taking it.
    Written(Added),
    /// By index.
    Removed(u32),
}

pub(crate) struct Added {
    pub(crate) index: u32,
    pub(crate) name: String,
    pub(crate) size: [u32; 2],
    pub(crate) pixels: Vec<u8>,
    pub(crate) texels: Texels,
    /// CPU-detected sun for HDR/BC6H skies, or `None` for other formats or sunless skies.
    pub(crate) sun: Option<SkySunData>,
}

impl Change {
    /// Whether it's of a texture of data, like a page of glyphs, which no shadow's caster reads.
    pub(crate) fn of_data(&self) -> bool {
        match self {
            Self::Reserved { kind, .. } => *kind == Kind::Data,
            Self::Image(added) | Self::Written(added) => added.texels.kind() == Kind::Data,
            Self::Removed(_) => false,
        }
    }
}

impl Textures {
    /// Adds a texture of `size` pixels from `pixels`.
    ///
    /// `pixels` are RGBA8 rows, tightly packed, top first. For compressed texels they are the
    /// levels' blocks ([`Texels::Bc7`]). Colors are sRGB with straight alpha, sampled as linear.
    /// Data and maps are read as stored. Levels are made as the texture streams if `texels` say so,
    /// or come made ([`Texels::ColorLevels`]). A `Vec` is kept, and borrowed pixels are copied.
    ///
    /// Coordinates run from (0, 0) top left to (1, 1) bottom right. Until the texture streams,
    /// shaders sample its stand-in. `name` names it in errors and GPU captures. It's
    /// [`reserve`](Self::reserve), then [`fill`](Self::fill).
    ///
    /// Fails with `renderer.bad_texture` if a side is 0 or over 8,192 pixels (the most every Vulkan
    /// 1.4 device takes), or if `pixels` doesn't fill it exactly. Fails with
    /// `renderer.too_many_textures` past 61,440 textures, the white one included
    /// ([`room`](Self::room)).
    pub fn add<'a>(
        &mut self,
        name: &str,
        size: [u32; 2],
        pixels: impl Into<Cow<'a, [u8]>>,
        texels: impl Into<Texels>,
    ) -> Result<Texture> {
        let (pixels, texels) = (pixels.into(), texels.into());
        // Before the handle, so a texture that fails takes none.
        check_pixels(name, size, &pixels, texels)?;
        let texture = self.reserve(name, size, texels)?;
        self.fill(texture, pixels)?;
        Ok(texture)
    }

    /// Checks that another live texture fits within [`PLACED_TEXTURES`] and returns its monotonic
    /// handle without mutating state.
    fn check_room(&self, name: &str) -> Result<u32> {
        if self.live == PLACED_TEXTURES || self.entries.len() == u32::MAX as usize {
            return Err(Error::new(
                codes::RENDERER_TOO_MANY_TEXTURES,
                format!(
                    "texture {name:?} is one more than the {PLACED_TEXTURES} a renderer holds, \
                     the engine's white one among them"
                ),
            ));
        }
        Ok(self.count())
    }

    /// Hands out a handle for a `size`-pixel texture of `texels` whose pixels come later through
    /// [`fill`](Self::fill).
    ///
    /// Pixels decoded off the main thread come this way. The slot shows its stand-in until then.
    /// `name` names it in errors and GPU captures.
    ///
    /// Fails with `renderer.bad_texture` if a side is 0 or over 8,192 pixels, and with
    /// `renderer.too_many_textures` like [`add`](Self::add).
    pub fn reserve(
        &mut self,
        name: &str,
        size: [u32; 2],
        texels: impl Into<Texels>,
    ) -> Result<Texture> {
        let texels = texels.into();
        check_size(name, size)?;
        let index = self.check_room(name)?;
        let kind = texels.kind();
        self.entries.push(Entry {
            kind,
            reserved: Some((name.to_owned(), size, texels)),
            removed: false,
            written: None,
        });
        self.live += 1;
        self.changes.push(Change::Reserved {
            index,
            name: name.to_owned(),
            kind,
            written: None,
        });
        Ok(Texture { index })
    }

    /// Fills `texture`, from [`reserve`](Self::reserve), with `pixels`.
    ///
    /// `pixels` are as [`add`](Self::add) takes them, for the reserved size and texels. A removed
    /// texture stays removed.
    ///
    /// Fails with `renderer.bad_texture` if `pixels` doesn't fill it exactly, leaving it unfilled.
    ///
    /// # Panics
    ///
    /// - If `texture` isn't one of these textures (another `Textures`' handles can be past them).
    /// - If it wasn't reserved, or is filled. Another image goes through
    ///   [`replace`](Self::replace).
    pub fn fill<'a>(&mut self, texture: Texture, pixels: impl Into<Cow<'a, [u8]>>) -> Result<()> {
        self.fill_inner(texture, pixels, None)
    }

    /// Fills `texture`, from [`reserve`](Self::reserve), with `pixels` and a precomputed sky sun.
    ///
    /// Behaves like [`fill`](Self::fill), using `sun` (from [`find_sky_sun`])
    /// instead of scanning HDR or BC6H pixels on the calling thread.
    ///
    /// # Errors
    ///
    /// - `renderer.bad_texture` if `pixels` doesn't fill the reserved size and texels exactly.
    ///
    /// # Panics
    ///
    /// - If `texture` isn't one of these textures (another `Textures`' handles can be past them).
    /// - If it wasn't reserved, or is filled. Another image goes through
    ///   [`replace`](Self::replace).
    pub fn fill_with_sun<'a>(
        &mut self,
        texture: Texture,
        pixels: impl Into<Cow<'a, [u8]>>,
        sun: Option<SkySunData>,
    ) -> Result<()> {
        self.fill_inner(texture, pixels, Some(sun))
    }

    fn fill_inner<'a>(
        &mut self,
        texture: Texture,
        pixels: impl Into<Cow<'a, [u8]>>,
        sun: Option<Option<SkySunData>>,
    ) -> Result<()> {
        let Some(entry) = self.entries.get_mut(texture.index as usize) else {
            panic!("texture {} is one of another `Textures`", texture.index);
        };
        if entry.removed {
            return Ok(());
        }
        let Some((name, size, texels)) = &entry.reserved else {
            panic!(
                "texture {} is filled already, or wasn't reserved; another image for it goes \
                 through `replace`",
                texture.index
            );
        };
        let pixels = pixels.into();
        check_pixels(name, *size, &pixels, *texels)?;
        let (name, size, texels) = entry.reserved.take().expect("just there");
        let sun = match sun {
            Some(precomputed) => precomputed,
            None => find_sky_sun(size, &pixels, texels),
        };
        self.changes.push(Change::Image(Added {
            index: texture.index,
            name,
            size,
            pixels: pixels.into_owned(),
            texels,
            sun,
        }));
        Ok(())
    }

    /// Replaces `texture`'s image, of any `size`, keeping its handle.
    ///
    /// `pixels` and `texels` are as [`add`](Self::add) takes them. Samplers see the old image until
    /// the new one streams. It also replaces pixels still waiting, or fills a
    /// [reserved](Self::reserve) texture, so a later [`fill`](Self::fill) panics. `name` names it
    /// in errors. A removed texture stays removed.
    ///
    /// Fails with `renderer.bad_texture` like `add`, leaving the texture as it was.
    ///
    /// # Panics
    ///
    /// - If `texture` isn't one of these textures (another `Textures`' handles can be past them).
    /// - If `texels` change its kind, like data for colors or a normal map for a metallic-roughness
    ///   map.
    pub fn replace<'a>(
        &mut self,
        name: &str,
        texture: Texture,
        size: [u32; 2],
        pixels: impl Into<Cow<'a, [u8]>>,
        texels: impl Into<Texels>,
    ) -> Result<()> {
        let Some(entry) = self.entries.get_mut(texture.index as usize) else {
            panic!("texture {name:?} replaces one of another `Textures`");
        };
        let texels = texels.into();
        assert_eq!(
            texels.kind(),
            entry.kind,
            "texture {name:?} is replaced by texels of another kind"
        );
        assert!(
            entry.written.is_none(),
            "texture {name:?} is written, so frames write its pixels rather than replace them"
        );
        let pixels = pixels.into();
        check_pixels(name, size, &pixels, texels)?;
        if entry.removed {
            return Ok(());
        }
        entry.reserved = None;
        let sun = find_sky_sun(size, &pixels, texels);
        let pixels = pixels.into_owned();
        let waiting = (self.changes.iter_mut()).find_map(|change| match change {
            Change::Image(added) if added.index == texture.index => Some(added),
            _ => None,
        });
        match waiting {
            Some(waiting) => {
                waiting.size = size;
                waiting.pixels = pixels;
                waiting.texels = texels;
                waiting.sun = sun;
            }
            None => self.changes.push(Change::Image(Added {
                index: texture.index,
                name: name.to_owned(),
                size,
                pixels,
                texels,
                sun,
            })),
        }
        Ok(())
    }

    /// Adds a texture of `size` pixels from `pixels` whose pixels frames write in parts
    /// ([`write`](Self::write)).
    ///
    /// `pixels` are sRGB RGBA8 rows with straight alpha, tightly packed, top first, as
    /// [`add`](Self::add) takes them, one level. Its slot shows them from the frame that takes
    /// them, without streaming. It suits pixels the CPU changes as the game runs, such as a grid's
    /// cells. `name` names it in errors and GPU captures. It can't be
    /// [replaced](Self::replace).
    ///
    /// Fails like `add`.
    pub fn add_written(&mut self, name: &str, size: [u32; 2], pixels: &[u8]) -> Result<Texture> {
        let texels = Texels::Color(Mipmaps::None);
        check_pixels(name, size, pixels, texels)?;
        let index = self.check_room(name)?;
        self.entries.push(Entry {
            kind: Kind::Color,
            reserved: None,
            removed: false,
            written: Some(size),
        });
        self.live += 1;
        self.changes.push(Change::Written(Added {
            index,
            name: name.to_owned(),
            size,
            pixels: pixels.to_vec(),
            texels,
            sun: None,
        }));
        Ok(Texture { index })
    }

    /// Hands out a handle for a written texture of `size` pixels of `texels` whose image comes with
    /// its first [`write`](Self::write), cleared to zeros.
    ///
    /// Until then its slot shows the stand-in, and the texture takes none of the GPU's memory. It
    /// suits textures a run may never need but whose handles are fixed at its start, so that no
    /// other texture's index depends on when they're first wanted, such as fonts' pages of glyphs.
    /// `name` names it in errors and GPU captures. It can't be [replaced](Self::replace).
    ///
    /// Fails like [`reserve`](Self::reserve).
    ///
    /// # Panics
    ///
    /// If `texels` aren't data or colors without mip levels, which are what frames write.
    pub fn reserve_written(
        &mut self,
        name: &str,
        size: [u32; 2],
        texels: impl Into<Texels>,
    ) -> Result<Texture> {
        let texels = texels.into();
        assert!(
            matches!(texels, Texels::Data | Texels::Color(Mipmaps::None)),
            "texture {name:?} is written, so its texels are data or colors without levels"
        );
        check_size(name, size)?;
        let index = self.check_room(name)?;
        let kind = texels.kind();
        self.entries.push(Entry {
            kind,
            reserved: None,
            removed: false,
            written: Some(size),
        });
        self.live += 1;
        self.changes.push(Change::Reserved {
            index,
            name: name.to_owned(),
            kind,
            written: Some(size),
        });
        Ok(Texture { index })
    }

    /// Writes `pixels` into the `size` pixels of written `texture` at `origin`, from the frame
    /// that takes them.
    ///
    /// `pixels` are RGBA8 rows as [`add_written`](Self::add_written) takes them. The texture's
    /// other pixels keep what they have. The pixels go through the frame's own memory and the
    /// graphics queue, so a write allocates nothing once its buffers have grown. A removed
    /// texture stays removed.
    ///
    /// # Panics
    ///
    /// - If `texture` isn't one of these textures, or wasn't added written.
    /// - If the region doesn't fit in the texture, or `pixels` doesn't fill it.
    pub fn write(&mut self, texture: Texture, origin: [u32; 2], size: [u32; 2], pixels: &[u8]) {
        let Some(entry) = self.entries.get(texture.index as usize) else {
            panic!("texture {} is one of another `Textures`", texture.index);
        };
        let Some([width, height]) = entry.written else {
            panic!(
                "texture {} wasn't added by `add_written`, so it isn't written",
                texture.index
            );
        };
        assert!(
            origin[0].checked_add(size[0]).is_some_and(|x| x <= width)
                && origin[1].checked_add(size[1]).is_some_and(|y| y <= height),
            "a {}x{} region at {origin:?} overflows a {width}x{height} texture",
            size[0],
            size[1],
        );
        let write = Write {
            index: texture.index,
            origin,
            size,
            start: self.write_bytes.len(),
            data: entry.kind == Kind::Data,
        };
        assert_eq!(
            pixels.len(),
            write.bytes(),
            "the pixels don't fill a {}x{} region",
            size[0],
            size[1],
        );
        if entry.removed || pixels.is_empty() {
            return;
        }
        self.write_bytes.extend_from_slice(pixels);
        self.writes.push(write);
    }

    /// Removes `texture`.
    ///
    /// From the frame taking the removal, its slot shows its stand-in for good, because stale
    /// handles (in worlds or snapshots) may sample it. Unstreamed pixels are dropped. Its image
    /// goes once the GPU is done with it. Its handle is never reused. Removing it again does
    /// nothing.
    ///
    /// # Panics
    ///
    /// - If `texture` isn't one of these textures (another `Textures`' handles can be past them).
    pub fn remove(&mut self, texture: Texture) {
        let Some(entry) = self.entries.get_mut(texture.index as usize) else {
            panic!("texture {} is one of another `Textures`", texture.index);
        };
        if texture == Texture::WHITE || entry.removed {
            return;
        }
        entry.removed = true;
        entry.reserved = None;
        self.live -= 1;
        self.changes.push(Change::Removed(texture.index));
    }

    /// The map `texture` was added as, or `None` for colors and data.
    ///
    /// A [`replace`](Self::replace) keeps to it, so a caller whose texels may have changed kind
    /// checks this first.
    ///
    /// # Panics
    ///
    /// - If `texture` isn't one of these textures (another `Textures`' handles can be past them).
    pub fn map(&self, texture: Texture) -> Option<Map> {
        let Some(entry) = self.entries.get(texture.index as usize) else {
            panic!("texture {} is one of another `Textures`", texture.index);
        };
        match entry.kind {
            Kind::Map(map) => Some(map),
            Kind::Color | Kind::Data => None,
        }
    }

    /// How many more live textures it holds, so a caller adding several can check they fit first.
    pub fn room(&self) -> u32 {
        PLACED_TEXTURES - self.live
    }

    /// How many it has handed out, the white texture among them: the next index.
    pub fn count(&self) -> u32 {
        self.entries.len() as u32
    }
}

/// The error for texture `name`, with `problem` a phrase following its name.
fn bad_texture(name: &str, problem: String) -> Error {
    Error::new(
        codes::RENDERER_BAD_TEXTURE,
        format!("texture {name:?} {problem}"),
    )
}

/// Checks `size` is one every Vulkan 1.4 device takes ([`Textures::add`]).
fn check_size(name: &str, size: [u32; 2]) -> Result<()> {
    let [width, height] = size;
    let sides = 1..=MAX_TEXTURE_SIZE;
    if !sides.contains(&width) || !sides.contains(&height) {
        return Err(bad_texture(
            name,
            format!(
                "is {width}x{height} pixels, but textures are 1 to {MAX_TEXTURE_SIZE} pixels a side"
            ),
        ));
    }
    Ok(())
}

/// Checks `pixels` fill a texture of `texels` and `size` that every Vulkan 1.4 device takes
/// ([`Textures::add`]).
fn check_pixels(name: &str, size: [u32; 2], pixels: &[u8], texels: Texels) -> Result<()> {
    check_size(name, size)?;
    let [width, height] = size;
    let bytes = texels.bytes(size);
    if pixels.len() as u64 != bytes {
        let of = match texels {
            Texels::Color(_) | Texels::Data | Texels::Map(_) => "RGBA8",
            Texels::ColorLevels | Texels::MapLevels(_) => "RGBA8 in its levels",
            Texels::Mask => "R8",
            Texels::MaskLevels => "R8 in its levels",
            Texels::Bc7 { mipmapped: false }
            | Texels::CompressedMap {
                bc5: false,
                mipmapped: false,
                ..
            } => "BC7 blocks",
            Texels::Bc7 { mipmapped: true }
            | Texels::CompressedMap {
                bc5: false,
                mipmapped: true,
                ..
            } => "BC7 blocks in its levels",
            Texels::CompressedMap {
                bc5: true,
                mipmapped: false,
                ..
            } => "BC5 blocks",
            Texels::CompressedMap {
                bc5: true,
                mipmapped: true,
                ..
            } => "BC5 blocks in its levels",
            Texels::Hdr => "RGBA of 16-bit floats",
            Texels::Bc6h => "BC6H blocks",
        };
        return Err(bad_texture(
            name,
            format!(
                "is {width}x{height} pixels, {bytes} bytes of {of}, but has {} bytes",
                pixels.len()
            ),
        ));
    }
    Ok(())
}

/// Appends to `pixels` the rest of its mip chain as `mipmaps` says, smallest last.
///
/// `pixels` is a `size` texture's RGBA8, sRGB, straight alpha. Each level area-averages the last in
/// linear space, like shaders filter. Levels stay floats until encoded, so each comes from the
/// first's exact colors. The first level stays bytes, because floats take four times the memory
/// (16 MiB for a 2,048 by 2,048 texture's second level).
fn add_mipmaps(pixels: &mut Vec<u8>, size: [u32; 2], mipmaps: Mipmaps) {
    let (weighted, cutoff) = match mipmaps {
        Mipmaps::None => return,
        Mipmaps::Averaged => (false, None),
        Mipmaps::AlphaWeighted => (true, None),
        // At 0 every texel is covered, whatever its alpha.
        Mipmaps::Coverage { cutoff } => (true, Some(cutoff).filter(|&cutoff| cutoff > 0)),
    };
    let _zone = gg_core::zone!();
    let decode: [f32; 256] = array::from_fn(|byte| srgb_to_linear(byte as f32 / 255.0));
    let encoder = Encoder::new();
    let encode = |linear| encoder.encode(linear);
    let mut sizes = mip_sizes(size[0], size[1]);
    let first_size = sizes.next().expect("a chain has its first level");
    let Some(mut from) = sizes.next() else {
        // A pixel across and down: the whole chain.
        return;
    };
    let coverage = cutoff.map(|cutoff| {
        let first = pixels.as_chunks::<4>().0;
        let covered = first.iter().filter(|texel| texel[3] >= cutoff).count();
        (cutoff, covered as f64 / first.len() as f64)
    });
    // Levels stay unscaled, each made from the last's averages. Only what's stored is scaled.
    let append = |pixels: &mut Vec<u8>, level: &[[f32; 4]]| {
        let scale = coverage.map_or(1.0, |(cutoff, coverage)| {
            coverage_scale(level, cutoff, coverage)
        });
        for &[r, g, b, a] in level {
            let alpha = (a * scale * 255.0).round() as u8;
            pixels.extend_from_slice(&[encode(r), encode(g), encode(b), alpha]);
        }
    };
    reserve_levels(pixels, from);
    let first = pixels.as_chunks::<4>().0;
    let texel = |i| {
        let [r, g, b, a]: [u8; 4] = first[i];
        let alpha = f32::from(a) / 255.0;
        [
            decode[usize::from(r)],
            decode[usize::from(g)],
            decode[usize::from(b)],
            alpha,
        ]
    };
    let mut level = shrink(texel, first_size, from, weighted);
    append(pixels, &level);
    for to in sizes {
        level = shrink(|i| level[i], from, to, weighted);
        append(pixels, &level);
        from = to;
    }
}

/// Like [`add_mipmaps`], for a `size` map's RGBA8, but averaging channels as stored, not decoded
/// from sRGB.
///
/// Alpha is averaged alike. A normal map's averaged X and Y shorten the normal where the normals
/// below differ, as filtering does. Shaders make it whole again.
#[doc(hidden)]
pub fn add_map_mipmaps(pixels: &mut Vec<u8>, size: [u32; 2]) {
    let _zone = gg_core::zone!();
    // Channels written out, because arrays' `map` takes several times as long in debug builds.
    let append = |pixels: &mut Vec<u8>, level: &[[f32; 4]]| {
        let byte = |value: f32| (value * 255.0).round() as u8;
        for &[r, g, b, a] in level {
            pixels.extend_from_slice(&[byte(r), byte(g), byte(b), byte(a)]);
        }
    };
    let mut sizes = mip_sizes(size[0], size[1]);
    let first_size = sizes.next().expect("a chain has its first level");
    let Some(mut from) = sizes.next() else {
        return;
    };
    reserve_levels(pixels, from);
    let first = pixels.as_chunks::<4>().0;
    let texel = |i: usize| {
        let [r, g, b, a] = first[i];
        let value = |byte| f32::from(byte) / 255.0;
        [value(r), value(g), value(b), value(a)]
    };
    let mut level = shrink(texel, first_size, from, false);
    append(pixels, &level);
    for to in sizes {
        level = shrink(|i| level[i], from, to, false);
        append(pixels, &level);
        from = to;
    }
}

/// Appends to `pixels` the rest of a `size` single-channel mask's mip chain, smallest last.
///
/// Each level area-averages the last's alpha values as stored, keeping floats between levels so
/// rounding never compounds across the chain.
#[doc(hidden)]
pub fn add_mask_mipmaps(pixels: &mut Vec<u8>, size: [u32; 2]) {
    let _zone = gg_core::zone!();
    let append = |pixels: &mut Vec<u8>, level: &[f32]| {
        for &value in level {
            pixels.push((value * 255.0).round() as u8);
        }
    };
    let mut sizes = mip_sizes(size[0], size[1]);
    let first_size = sizes.next().expect("a chain has its first level");
    let Some(mut from) = sizes.next() else {
        return;
    };
    let rest: usize = mip_sizes(from[0], from[1])
        .map(|[width, height]| width as usize * height as usize)
        .sum();
    pixels.reserve_exact(rest);
    let mut level = shrink_mask(|i| f32::from(pixels[i]) / 255.0, first_size, from);
    append(pixels, &level);
    for to in sizes {
        level = shrink_mask(|i| level[i], from, to);
        append(pixels, &level);
        from = to;
    }
}

/// Halves a `size` single-channel mask `pixels` via area-averaging until its width is at most
/// `max_width`.
#[doc(hidden)]
pub fn downsample_mask(pixels: &[u8], size: [u32; 2], max_width: u32) -> ([u32; 2], Vec<u8>) {
    let _zone = gg_core::zone!();
    if size[0] <= max_width {
        return (size, pixels.to_vec());
    }
    let mut sizes = mip_sizes(size[0], size[1]);
    let first_size = sizes.next().expect("a chain has its first level");
    let Some(mut from) = sizes.next() else {
        return (size, pixels.to_vec());
    };
    let mut level = shrink_mask(|i| f32::from(pixels[i]) / 255.0, first_size, from);
    while from[0] > max_width {
        let Some(to) = sizes.next() else {
            break;
        };
        level = shrink_mask(|i| level[i], from, to);
        from = to;
    }
    let bytes = level
        .into_iter()
        .map(|value| (value * 255.0).round() as u8)
        .collect();
    (from, bytes)
}

/// Widens the roughness (green) of `pixels` by the spread of the normals under each texel.
///
/// `pixels` is a `size` metallic-roughness map's full chain, as [`add_map_mipmaps`] makes it. The
/// normals are those of `normals`, a `normals_size` normal map's RGBA8 first level, with X and Y
/// times `normal_scale`, built like shaders build them. Returns false, changing nothing, unless the
/// sizes have one aspect and are equal or a power of two apart.
///
/// The spread is the length r of the normals' mean (Toksvig). A von Mises-Fisher lobe of
/// κ = (3r - r³) / (1 - r²) fits them. That lobe adds 2 / κ to GGX's alpha squared (Neubelt and
/// Pettineo, "Crafting a Next-Gen Material Pipeline for The Order: 1886", 2013). So roughness g,
/// alpha's square root, becomes (g⁴ + 2 / κ)^¼, at most 1. A texel over a single normal keeps its
/// own.
///
/// # Panics
///
/// - If `pixels` isn't the chain's RGBA8, or `normals` holds less than its first level.
#[doc(hidden)]
pub fn widen_by_normals(
    pixels: &mut [u8],
    size: [u32; 2],
    normals: &[u8],
    normals_size: [u32; 2],
    normal_scale: f32,
) -> bool {
    let Some(first) = paired_level(size, normals_size) else {
        return false;
    };
    let _zone = gg_core::zone!();
    let mut levels = Vec::new();
    let mut at = 0;
    for [width, height] in mip_sizes(size[0], size[1]) {
        let bytes = width as usize * height as usize * 4;
        levels.push(at..at + bytes);
        at += bytes;
    }
    assert_eq!(pixels.len(), at, "a {size:?} map's full chain");
    let built = built_normals(normal_scale);
    let first_normals = normals.as_chunks::<4>().0;
    let normal = |i: usize| {
        let [x, y, ..] = first_normals[i];
        let [x, y, z] = built[usize::from(u16::from_be_bytes([x, y]))];
        [x, y, z, 0.0]
    };
    // Each level's mean normals, from the second. The first level's texels each hold one normal.
    let mut sizes = mip_sizes(normals_size[0], normals_size[1]);
    let mut from = sizes.next().expect("a chain has its first level");
    let mut means = Vec::new();
    for (level, to) in (1..).zip(sizes) {
        means = if level == 1 {
            shrink(normal, from, to, false)
        } else {
            shrink(|i| means[i], from, to, false)
        };
        from = to;
        let Ok(surface) = usize::try_from(level - first) else {
            continue;
        };
        let texels = pixels[levels[surface].clone()].as_chunks_mut::<4>().0;
        for (texel, &mean) in texels.iter_mut().zip(&means) {
            texel[1] = widened(texel[1], mean);
        }
    }
    true
}

/// The level of a `normals_size` normal map as large as a `size` metallic-roughness map's first,
/// negative if its own first is smaller.
///
/// It's `None` unless the sizes have one aspect and are equal or a power of two apart, as
/// [`widen_by_normals`] needs them.
#[doc(hidden)]
pub fn paired_level(size: [u32; 2], normals_size: [u32; 2]) -> Option<i64> {
    // How many levels `larger` is above `[width, height]`, if `larger` is a power of two times it.
    let above = |[width, height]: [u32; 2], larger: [u32; 2]| {
        (0..u32::BITS)
            .find(|&up| [u64::from(width) << up, u64::from(height) << up] == larger.map(u64::from))
    };
    match (above(size, normals_size), above(normals_size, size)) {
        (Some(up), _) => Some(i64::from(up)),
        (None, Some(down)) => Some(-i64::from(down)),
        (None, None) => None,
    }
}

/// The unit normal of each X and Y byte pair of a normal map, X's the high byte, with X and Y times
/// `normal_scale`, built like shaders build it.
///
/// It's a table because building one per texel is slow in debug builds.
fn built_normals(normal_scale: f32) -> Vec<[f32; 3]> {
    (0..=u16::MAX)
        .map(|bytes| {
            let [x, y] = bytes
                .to_be_bytes()
                .map(|byte| f32::from(byte) / 255.0 * 2.0 - 1.0);
            let z = (1.0 - x * x - y * y).clamp(0.0, 1.0).sqrt();
            let [x, y] = [x * normal_scale, y * normal_scale];
            let length = (x * x + y * y + z * z).sqrt();
            if length > 0.0 {
                [x / length, y / length, z / length]
            } else {
                [0.0, 0.0, 1.0]
            }
        })
        .collect()
}

/// The size of [`normal_spread`]'s texture for a normal map of `size`: its third level's.
#[doc(hidden)]
pub fn normal_spread_size(size: [u32; 2]) -> [u32; 2] {
    size.map(|side| (side / 4).max(1))
}

/// The spread of the normals under a normal map's texels, as a texture of its own
/// ([`Material::normal_spread`](crate::Material::normal_spread)).
///
/// It's for a map whose spread no metallic-roughness map's levels hold ([`widen_by_normals`]).
/// `pixels` starts with the first level of a `size` normal map of `texels`: RGBA8, BC7 or BC5. Its
/// other levels aren't read, because a file's may be normalized, or made from another map. X and Y
/// are times `normal_scale`.
///
/// Gives the full chain of [`Texels::MaskLevels`] of [`normal_spread_size`]. Its first level is the
/// normal map's third, so a texel is a compressed block's. A byte is the square root of what the
/// normals add to GGX's alpha squared, at most 1, which keeps small spreads' steps small.
///
/// # Panics
///
/// - If `texels` aren't a normal map's, or `pixels` holds less than its first level.
#[doc(hidden)]
pub fn normal_spread(size: [u32; 2], pixels: &[u8], texels: Texels, normal_scale: f32) -> Vec<u8> {
    let _zone = gg_core::zone!();
    let bc5 = match texels {
        Texels::Map(Map::Normal) | Texels::MapLevels(Map::Normal) => None,
        Texels::CompressedMap {
            map: Map::Normal,
            bc5,
            ..
        } => Some(bc5),
        _ => panic!("{texels:?} aren't a normal map's"),
    };
    let built = built_normals(normal_scale);
    let [width, height] = size.map(|side| side as usize);
    let first = normal_spread_size(size);
    let [across, down] = first.map(|side| side as usize);
    let mut means = Vec::with_capacity(across * down);
    // A block's texels, and the bytes of one.
    let mut block = [0; 64];
    let bytes = if bc5 == Some(true) { 2 } else { 4 };
    for y in 0..down {
        for x in 0..across {
            let (columns, rows) = (width.min(4), height.min(4));
            match bc5 {
                None => {
                    for row in 0..rows {
                        let at = ((y * 4 + row) * width + x * 4) * 4;
                        block[row * 16..][..columns * 4]
                            .copy_from_slice(&pixels[at..at + columns * 4]);
                    }
                }
                Some(bc5) => {
                    let at = (y * width.div_ceil(4) + x) * 16;
                    let packed = &pixels[at..at + 16];
                    if bc5 {
                        bcdec_rs::bc5(packed, &mut block, 8, false);
                    } else {
                        bcdec_rs::bc7(packed, &mut block, 16);
                    }
                }
            }
            // Written out, because it's three times as slow by ranges and arrays in debug builds.
            let (mut sum_x, mut sum_y, mut sum_z) = (0.0, 0.0, 0.0);
            for row in 0..rows {
                let mut at = row * 4 * bytes;
                let end = at + columns * bytes;
                while at < end {
                    let [x, y, z] = built[usize::from(block[at]) << 8 | usize::from(block[at + 1])];
                    sum_x += x;
                    sum_y += y;
                    sum_z += z;
                    at += bytes;
                }
            }
            let share = 1.0 / (rows * columns) as f32;
            means.push([sum_x * share, sum_y * share, sum_z * share, 0.0]);
        }
    }
    let mut levels = Vec::new();
    let mut sizes = mip_sizes(first[0], first[1]);
    let mut from = sizes.next().expect("a chain has its first level");
    let append = |levels: &mut Vec<u8>, means: &[[f32; 4]]| {
        for &[x, y, z, _] in means {
            levels.push((spread_of([x, y, z]).min(1.0).sqrt() * 255.0).round() as u8);
        }
    };
    append(&mut levels, &means);
    for to in sizes {
        means = shrink(|i| means[i], from, to, false);
        append(&mut levels, &means);
        from = to;
    }
    levels
}

/// Widens linear `roughness` (0 to 1) by the spread of unit normals whose mean is `mean`
/// ([`widen_by_normals`]).
///
/// The spread is Toksvig's von Mises-Fisher lobe of κ = (3r - r³) / (1 - r²), adding 2 / κ to
/// GGX's alpha squared. A mean of unit length leaves `roughness` unchanged; normals that cancel
/// yield 1.
#[doc(hidden)]
pub fn widen_roughness(roughness: f32, mean: [f32; 3]) -> f32 {
    let g = roughness.clamp(0.0, 1.0);
    (g * g * g * g + spread_of(mean)).sqrt().sqrt().min(1.0)
}

/// What unit normals whose mean is `[x, y, z]` add to GGX's alpha squared ([`widen_roughness`]).
fn spread_of([x, y, z]: [f32; 3]) -> f32 {
    let r2 = (x * x + y * y + z * z).min(1.0);
    // 2 / κ, infinite where the normals cancel. There's none for 1 - r² under 1e-6. That's
    // rounding's error for normals all alike, well under the 1.5e-5 of two normals a byte apart.
    if 1.0 - r2 < 1e-6 {
        0.0
    } else if r2 <= 0.0 {
        1.0
    } else {
        2.0 * (1.0 - r2) / (r2.sqrt() * (3.0 - r2))
    }
}

/// `roughness`, a byte, widened by the spread of normals whose mean is `mean`
/// ([`widen_by_normals`]).
fn widened(roughness: u8, [x, y, z, _]: [f32; 4]) -> u8 {
    (widen_roughness(f32::from(roughness) / 255.0, [x, y, z]) * 255.0).round() as u8
}

/// Reserves `pixels`' RGBA8 for every level from one of `from` texels on, at once.
///
/// Growing level by level would double the first's room: a 4,096 by 4,096 texture's 64 MiB to 128,
/// rather than the 85 its chain takes.
fn reserve_levels(pixels: &mut Vec<u8>, [width, height]: [u32; 2]) {
    let levels = mip_sizes(width, height);
    pixels.reserve_exact(
        levels
            .map(|[width, height]| width as usize * height as usize * 4)
            .sum(),
    );
}

/// Appends to `pixels` the levels a frame would make.
///
/// `pixels` is a `size` texture's RGBA8 of `texels`. A color's levels come from [`add_mipmaps`] and
/// a map's from [`add_map_mipmaps`]. Texels that come with levels, or have none, get none. The
/// pixels are then [`Texels::with_levels`]'.
#[doc(hidden)]
pub fn add_levels(pixels: &mut Vec<u8>, size: [u32; 2], texels: Texels) {
    match texels {
        Texels::Color(mipmaps) => add_mipmaps(pixels, size, mipmaps),
        Texels::Map(_) => add_map_mipmaps(pixels, size),
        Texels::Mask => add_mask_mipmaps(pixels, size),
        Texels::ColorLevels
        | Texels::Data
        | Texels::MaskLevels
        | Texels::Bc7 { .. }
        | Texels::MapLevels(_)
        | Texels::CompressedMap { .. }
        | Texels::Hdr
        | Texels::Bc6h => {}
    }
}

/// How many texels past an edge [`clear_rims`] gives colors: a side of BC7's blocks. So no block
/// that a filter reads at an edge mixes the edge's colors with what lay past it.
const RIM: usize = 4;

/// Gives transparent texels near visible ones the visible ones' colors, up to [`RIM`] texels out,
/// in each level that `pixels` holds of a `size` texture's sRGB RGBA8, largest first.
///
/// A linear filter mixes texels' colors before their alpha weighs them. So the black or white that
/// art tools leave where nothing shows would rim a soft edge. Alpha stays as it was, and so does
/// each texel that has any.
///
/// It suits colors whose alpha is coverage. Others may mean what they hold at an alpha of 0.
#[doc(hidden)]
pub fn clear_rims(pixels: &mut [u8], size: [u32; 2]) {
    let _zone = gg_core::zone!();
    let mut rest = pixels.as_chunks_mut::<4>().0;
    for [width, height] in mip_sizes(size[0], size[1]) {
        let texels = width as usize * height as usize;
        let Some((level, smaller)) = rest.split_at_mut_checked(texels) else {
            return;
        };
        clear_level_rims(level, width as usize);
        rest = smaller;
    }
}

/// [`clear_rims`] in one level, of rows of `width` texels.
///
/// It finds edges 64 texels at a time, a bit each, and its loops are written out, because a texel at
/// a time through iterators takes seconds for a 4,096 by 4,096 image in debug builds.
fn clear_level_rims(level: &mut [[u8; 4]], width: usize) {
    const BESIDE: [[isize; 2]; 8] = [
        [-1, 0],
        [1, 0],
        [0, -1],
        [0, 1],
        [-1, -1],
        [1, -1],
        [-1, 1],
        [1, 1],
    ];
    let words = width.div_ceil(64);
    // The texels with a color to give: the visible ones, then each ring round them.
    let mut colored = Vec::with_capacity(words * (level.len() / width));
    for row in level.chunks_exact(width) {
        for texels in row.chunks(64) {
            let (mut word, mut bit) = (0, 1_u64);
            for texel in texels {
                if texel[3] != 0 {
                    word |= bit;
                }
                bit <<= 1;
            }
            colored.push(word);
        }
    }
    // The bits of a row's last word that are texels.
    let last = u64::MAX >> (words * 64 - width);
    let mut ring = vec![0; colored.len()];
    for out in 0..RIM {
        for (at, ring) in ring.iter_mut().enumerate() {
            *ring = 0;
            let (x, y) = (at % words, at / words);
            let mut clear = !colored[at] & if x + 1 == words { last } else { u64::MAX };
            let first = y * width + x * 64;
            for [right, down] in BESIDE {
                if clear == 0 {
                    break;
                }
                let mut near = clear & beside(&colored, words, at, [right, down]);
                clear &= !near;
                *ring |= near;
                while near != 0 {
                    let i = first + near.trailing_zeros() as usize;
                    near &= near - 1;
                    // Only at the edge do filters weigh the colors: past it, any beside does.
                    level[i] = if out == 0 {
                        mean_beside(level, width, i)
                    } else {
                        level[i.wrapping_add_signed(down * width as isize + right)]
                    };
                }
            }
        }
        for (colored, ring) in colored.iter_mut().zip(&ring) {
            *colored |= ring;
        }
    }
}

/// `at`'s texels, a bit each as [`clear_level_rims`] holds rows of `words`, whose neighbor `right`
/// and `down` of them is `colored`.
fn beside(colored: &[u64], words: usize, at: usize, [right, down]: [isize; 2]) -> u64 {
    let row = at.wrapping_add_signed(down * words as isize);
    if row >= colored.len() {
        return 0;
    }
    let x = at % words;
    match right {
        -1 if x > 0 => colored[row] << 1 | colored[row - 1] >> 63,
        -1 => colored[row] << 1,
        1 if x + 1 < words => colored[row] >> 1 | colored[row + 1] << 63,
        1 => colored[row] >> 1,
        _ => colored[row],
    }
}

/// Transparent texel `i` in the mean color of those round it, each weighed by its alpha. One of them
/// at least is visible.
fn mean_beside(level: &[[u8; 4]], width: usize, i: usize) -> [u8; 4] {
    let (x, y) = (i % width, i / width);
    let (end_x, end_y) = ((x + 1).min(width - 1), (y + 1).min(level.len() / width - 1));
    let (mut red, mut green, mut blue, mut weights) = (0, 0, 0, 0);
    let mut near_y = y.saturating_sub(1);
    while near_y <= end_y {
        let mut near_x = x.saturating_sub(1);
        while near_x <= end_x {
            let [r, g, b, a] = level[near_y * width + near_x];
            let weight = u32::from(a);
            red += u32::from(r) * weight;
            green += u32::from(g) * weight;
            blue += u32::from(b) * weight;
            weights += weight;
            near_x += 1;
        }
        near_y += 1;
    }
    let mean = |sum: u32| ((sum + weights / 2) / weights) as u8;
    [mean(red), mean(green), mean(blue), 0]
}

/// The next mip level, `to` texels, of a `from`-texel level whose `i`th texel is `texel(i)`.
///
/// A texel is linear straight RGB, then alpha. Each new texel area-averages those it covers. Colors
/// are weighted by alpha if `weighted`, and averaged plainly if all are transparent. Loops are
/// written out because, through iterators, a 2,048 by 2,048 texture's levels took seconds in debug
/// builds.
fn shrink(
    texel: impl Fn(usize) -> [f32; 4],
    [width, height]: [u32; 2],
    [to_width, to_height]: [u32; 2],
    weighted: bool,
) -> Vec<[f32; 4]> {
    let columns: Vec<_> = (0..to_width).map(|x| taps(width, x)).collect();
    let mut level = Vec::with_capacity(to_width as usize * to_height as usize);
    for y in 0..to_height {
        let (rows, row_count) = taps(height, y);
        for &(columns, column_count) in &columns {
            let (mut color, mut plain, mut weights, mut alpha) = ([0.0; 3], [0.0; 3], 0.0, 0.0);
            for &(row, below) in &rows[..row_count] {
                let row = row * width as usize;
                for &(column, across) in &columns[..column_count] {
                    let area = below * across;
                    let [r, g, b, a] = texel(row + column);
                    let weight = if weighted { area * a } else { area };
                    color[0] += weight * r;
                    color[1] += weight * g;
                    color[2] += weight * b;
                    plain[0] += area * r;
                    plain[1] += area * g;
                    plain[2] += area * b;
                    weights += weight;
                    alpha += area * a;
                }
            }
            let [r, g, b] = if weights > 0.0 {
                [color[0] / weights, color[1] / weights, color[2] / weights]
            } else {
                plain
            };
            level.push([r, g, b, alpha]);
        }
    }
    level
}

/// The next mip level, `to` texels, of a `from`-texel single-channel mask whose `i`th texel is
/// `texel(i)`.
fn shrink_mask(
    texel: impl Fn(usize) -> f32,
    [width, height]: [u32; 2],
    [to_width, to_height]: [u32; 2],
) -> Vec<f32> {
    let columns: Vec<_> = (0..to_width).map(|x| taps(width, x)).collect();
    let mut level = Vec::with_capacity(to_width as usize * to_height as usize);
    for y in 0..to_height {
        let (rows, row_count) = taps(height, y);
        for &(columns, column_count) in &columns {
            let mut sum = 0.0_f32;
            for &(row, below) in &rows[..row_count] {
                let row = row * width as usize;
                for &(column, across) in &columns[..column_count] {
                    sum += below * across * texel(row + column);
                }
            }
            level.push(sum);
        }
    }
    level
}

/// The scale for `level`'s alphas that brings the share of its texels stored at or above `cutoff`
/// nearest `coverage`.
///
/// `cutoff` is a byte, 1 or more. Among the scales that do, it's the one nearest 1. It follows
/// Castaño's "Computing alpha mipmaps" (2010), by a histogram rather than a search. A texel stored
/// as byte `t` unscaled is at least `t - 0.5` over 255. So scaling by `(cutoff - 0.5) / (t - 0.5)`
/// stores every texel from `t` up at `cutoff` or more, and every one below under it.
fn coverage_scale(level: &[[f32; 4]], cutoff: u8, coverage: f64) -> f32 {
    let mut counts = [0; 256];
    for &[.., alpha] in level {
        counts[usize::from((alpha * 255.0).round() as u8)] += 1;
    }
    // For each `t`, the texels stored at `t` or more. 256 has none.
    let mut from = [0_usize; 257];
    for t in (0..256).rev() {
        from[t] = from[t + 1] + counts[t];
    }
    let wanted = (coverage * level.len() as f64).round() as usize;
    let cutoff = usize::from(cutoff);
    let t = (1..=256)
        .min_by_key(|&t| (from[t].abs_diff(wanted), t.abs_diff(cutoff)))
        .expect("a byte from 1");
    (cutoff as f32 - 0.5) / (t as f32 - 0.5)
}

/// The texels along a side of `from` that the next level's texel `i` covers, with weights adding to
/// 1, then how many there are.
///
/// - Even `from`: two halves.
/// - Odd `2m + 1`: the next level has `m` texels, each covering `from / m` texels. So there are
///   three, the outer two in part.
/// - 1: one, because the next level is 1 too.
fn taps(from: u32, i: u32) -> ([(usize, f32); 3], usize) {
    let at = 2 * i as usize;
    if from == 1 {
        ([(0, 1.0); 3], 1)
    } else if from.is_multiple_of(2) {
        ([(at, 0.5), (at + 1, 0.5), (at, 0.5)], 2)
    } else {
        let (m, n, i) = ((from / 2) as f32, from as f32, i as f32);
        (
            [(at, (m - i) / n), (at + 1, m / n), (at + 2, (i + 1.0) / n)],
            3,
        )
    }
}

/// Encodes linear channels, 0 to 1, as sRGB bytes, without a power per channel.
///
/// It rounds like GPUs do, to the byte nearest once encoded.
struct Encoder {
    /// The linear values where encoding rounds up to each byte from the one below, then NaN, which
    /// no value reaches.
    rounding: [f32; 256],
    /// The byte at the start of each [`STEPS`](Self::STEPS)th of the way from 0 to 1.
    below: [u8; Self::STEPS + 1],
}

impl Encoder {
    /// How finely `below` divides 0 to 1.
    ///
    /// The steps are finer than bytes come at their closest, at 0 (12.92 × 255, about 3,295 over
    /// the way). So each step holds at most one rounding point, and one comparison finds it, like a
    /// search of `rounding` would. The comparison avoids the search's mispredicting branches and is
    /// far faster in debug builds.
    const STEPS: usize = 4096;

    fn new() -> Self {
        let rounding = array::from_fn(|byte| {
            if byte < 255 {
                srgb_to_linear((byte as f32 + 0.5) / 255.0)
            } else {
                f32::NAN
            }
        });
        let mut below = [0; Self::STEPS + 1];
        let mut byte = 0;
        for (step, below) in below.iter_mut().enumerate() {
            while rounding[byte] <= step as f32 / Self::STEPS as f32 {
                byte += 1;
            }
            *below = byte as u8;
        }
        Self { rounding, below }
    }

    /// `linear`, encoded: past 1 as 1, below 0 or NaN as 0.
    fn encode(&self, linear: f32) -> u8 {
        // Exact, as scaling by a power of two is, and saturating.
        let step = ((linear * Self::STEPS as f32) as usize).min(Self::STEPS);
        let byte = self.below[step];
        byte + u8::from(self.rounding[usize::from(byte)] <= linear)
    }
}

impl Default for Textures {
    fn default() -> Self {
        let mut textures = Self {
            changes: Vec::new(),
            writes: Vec::new(),
            write_bytes: Vec::new(),
            entries: Vec::new(),
            live: 0,
        };
        let white = textures
            .add("white", [1, 1], &[255; 4], Mipmaps::None)
            .expect("a texture a pixel across");
        assert_eq!(white, Texture::WHITE, "the white texture comes first");
        textures
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_texture_is_filled_by_its_pixels_and_fits_every_gpu() {
        let mut textures = Textures::default();
        let past = MAX_TEXTURE_SIZE + 1;
        let bad = [
            ([0, 1], 0),
            ([past, 1], past as usize * 4),
            ([2, 2], 15),
            ([2, 2], 17),
        ];
        for (size, bytes) in bad {
            let error = textures
                .add("broken", size, vec![0; bytes], Mipmaps::None)
                .expect_err("a broken texture");
            assert_eq!(
                error.code(),
                codes::RENDERER_BAD_TEXTURE,
                "{size:?}, {bytes} bytes"
            );
            assert!(error.to_string().contains("\"broken\""), "{error}");
        }
        let mut add = || {
            textures
                .add("a", [2, 1], &[0; 8], Mipmaps::Averaged)
                .map(|texture| texture.index)
        };
        // After the engine's white texture.
        assert_eq!(add().ok(), Some(1));
        assert_eq!(add().ok(), Some(2));
    }

    #[test]
    fn a_renderer_holds_as_many_textures_as_the_placed_slots() {
        let mut textures = Textures::default();
        // The engine's white texture takes the first.
        assert_eq!(textures.room(), PLACED_TEXTURES - 1);
        let mut handles = Vec::new();
        for _ in 1..PLACED_TEXTURES {
            let added = textures
                .add("a", [1, 1], &[0; 4], Mipmaps::None)
                .expect("a slot for it");
            handles.push(added);
        }
        assert_eq!(textures.room(), 0);
        let error = textures
            .add("one more", [1, 1], &[0; 4], Mipmaps::None)
            .expect_err("no slot left");
        assert_eq!(error.code(), codes::RENDERER_TOO_MANY_TEXTURES);

        // Removing `Texture::WHITE` is a no-op.
        textures.remove(Texture::WHITE);
        assert_eq!(textures.room(), 0);

        // Removing user textures restores room idempotently and lets cumulative handles exceed
        // `PLACED_TEXTURES` while keeping live count bounded.
        textures.remove(handles[0]);
        textures.remove(handles[0]);
        textures.remove(handles[1]);
        textures.remove(handles[2]);
        assert_eq!(textures.room(), 3);
        assert_eq!(textures.count(), PLACED_TEXTURES);

        let a = textures
            .reserve("res", [1, 1], Mipmaps::None)
            .expect("room restored");
        let b = textures
            .add_written("wr", [1, 1], &[0; 4])
            .expect("room restored");
        let c = textures
            .reserve_written("rw", [1, 1], Texels::Data)
            .expect("room restored");
        assert_eq!(
            [a.index(), b.index(), c.index()],
            [PLACED_TEXTURES, PLACED_TEXTURES + 1, PLACED_TEXTURES + 2]
        );
        assert_eq!(textures.count(), PLACED_TEXTURES + 3);
        assert_eq!(textures.room(), 0);
        let error = textures
            .reserve("full again", [1, 1], Mipmaps::None)
            .expect_err("live cap reached again");
        assert_eq!(error.code(), codes::RENDERER_TOO_MANY_TEXTURES);
    }

    #[derive(Debug, PartialEq)]
    enum Waiting<'a> {
        Slot(u32, Kind),
        Image(u32, [u32; 2], Texels, &'a [u8]),
        Removed(u32),
    }

    fn waiting(textures: &Textures) -> Vec<Waiting<'_>> {
        textures
            .changes
            .iter()
            .map(|change| match change {
                Change::Reserved { index, kind, .. } => Waiting::Slot(*index, *kind),
                Change::Image(a) => Waiting::Image(a.index, a.size, a.texels, &a.pixels),
                Change::Written(_) => panic!("streaming textures must wait for upload"),
                Change::Removed(index) => Waiting::Removed(*index),
            })
            .collect()
    }

    /// Writes over skipped frames replace only the same region of the same texture.
    /// A font's data page changes no caster's shadow. A color texture can.
    #[test]
    fn a_written_texture_reserved_takes_a_slot_and_is_written() {
        use crate::{Materials, Meshes, Shaders, Uploads};

        let mut meshes = Meshes::default();
        let mut shaders = Shaders::default();
        let mut materials = Materials::default();
        let mut textures = Textures::default();
        let mut take = |uploads: &mut Uploads, textures: &mut Textures| {
            uploads.take(&mut meshes, &mut shaders, textures, &mut materials);
            assert!(textures.writes.is_empty() && textures.write_bytes.is_empty());
        };
        let sand = textures
            .add_written("sand", [2, 1], &[3; 8])
            .expect("color");
        let mut initial = Uploads::default();
        take(&mut initial, &mut textures);
        assert!(
            matches!(initial.textures.last(), Some(Change::Written(image))
            if image.index == sand.index && image.pixels == [3; 8])
        );

        let page = textures
            .reserve_written("page", [4, 4], Texels::Data)
            .expect("data");
        let mut uploads = Uploads::default();
        textures.write(page, [2, 3], [2, 1], &[7; 8]);
        take(&mut uploads, &mut textures);
        assert!(matches!(uploads.textures.as_slice(), [Change::Reserved {
            index, kind: Kind::Data, written: Some([4, 4]), ..
        }] if *index == page.index));
        assert_eq!(uploads.write_bytes, [7; 8]);
        textures.write(page, [2, 3], [2, 1], &[8; 8]);
        textures.write(page, [0, 0], [2, 1], &[4; 8]);
        take(&mut uploads, &mut textures);
        assert!(!uploads.changes_casters());
        textures.write(sand, [0, 0], [2, 1], &[9; 8]);
        take(&mut uploads, &mut textures);
        assert!(!uploads.changes_casters(), "only what it cuts out");
        let writes: Vec<_> = uploads
            .writes
            .iter()
            .map(|w| (w.index, w.origin, w.size, w.start))
            .collect();
        assert_eq!(
            writes,
            [
                (page.index, [2, 3], [2, 1], 0),
                (page.index, [0, 0], [2, 1], 8),
                (sand.index, [0, 0], [2, 1], 16),
            ]
        );
        assert_eq!(uploads.write_bytes, [[8; 8], [4; 8], [9; 8]].concat());
        textures.write(page, [4, 4], [0, 0], &[]);
        textures.remove(page);
        textures.write(page, [0, 0], [2, 1], &[5; 8]);
        assert!(textures.writes.is_empty() && textures.write_bytes.is_empty());
    }

    #[test]
    fn a_texture_replaced_keeps_its_handle_and_the_place_of_pixels_waiting() {
        use Waiting::{Image, Slot};
        let mut textures = Textures::default();
        let a = textures
            .add("a", [1, 1], &[0; 4], Mipmaps::None)
            .expect("a");
        let field = textures
            .add("field", [1, 1], &[0; 4], Texels::Data)
            .expect("data");

        // Each replacement takes its image's place, even with later uploads waiting.
        textures
            .replace("a", a, [2, 1], &[9; 8], Mipmaps::Averaged)
            .expect("color");
        textures
            .replace("field", field, [2, 1], &[1; 8], Texels::Data)
            .expect("data");
        let none = Texels::Color(Mipmaps::None);
        assert_eq!(
            waiting(&textures),
            [
                Slot(0, Kind::Color),
                Image(0, [1, 1], none, &[255; 4]),
                Slot(1, Kind::Color),
                Image(1, [2, 1], Texels::Color(Mipmaps::Averaged), &[9; 8]),
                Slot(2, Kind::Data),
                Image(2, [2, 1], Texels::Data, &[1; 8]),
            ]
        );

        // Once a frame has taken it, replace the renderer's image. An invalid save leaves it alone.
        textures.changes.clear();
        textures
            .replace("a", a, [1, 2], &[7; 8], Mipmaps::None)
            .expect("another image");
        let expected = [Image(1, [1, 2], none, &[7; 8])];
        assert_eq!(waiting(&textures), expected);
        let error = textures
            .replace("a", a, [2, 2], &[0; 4], Mipmaps::None)
            .expect_err("a broken image");
        assert_eq!(error.code(), codes::RENDERER_BAD_TEXTURE);
        assert_eq!(waiting(&textures), expected);
    }

    fn already_filled(textures: &mut Textures, texture: Texture, bytes: &[u8]) {
        let late = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = textures.fill(texture, bytes);
        }));
        assert!(late.is_err(), "{texture:?} should reject another fill");
    }

    /// A reserved texture has its slot at once and its image once filled, checked as `add` checks.
    ///
    /// Filling it twice, or after `add`, is a bug: replace instead. A removal follows earlier
    /// changes once, however often it's made. Its handle isn't reused. A late fill is dropped
    /// and a replacement is checked before dropping it.
    #[test]
    fn a_texture_reserved_is_filled_once_and_one_removed_stays_removed_in_order() {
        use Waiting::{Image, Removed, Slot};
        let mut textures = Textures::default();
        textures.changes.clear();
        let field = textures
            .reserve("field", [2, 1], Texels::Data)
            .expect("a handle");
        assert_eq!(field.index, 1);
        assert_eq!(waiting(&textures), [Slot(1, Kind::Data)]);
        let error = textures.fill(field, &[0; 4]).expect_err("too few pixels");
        assert_eq!(error.code(), codes::RENDERER_BAD_TEXTURE);
        assert!(error.to_string().contains("\"field\""), "{error}");
        textures.fill(field, &[0; 8]).expect("its pixels");
        assert_eq!(
            waiting(&textures),
            [Slot(1, Kind::Data), Image(1, [2, 1], Texels::Data, &[0; 8])]
        );
        let error = textures.reserve("huge", [MAX_TEXTURE_SIZE + 1, 1], Mipmaps::None);
        assert_eq!(
            error.expect_err("too wide").code(),
            codes::RENDERER_BAD_TEXTURE
        );
        already_filled(&mut textures, field, &[0; 8]);
        already_filled(&mut textures, Texture::WHITE, &[0; 4]);

        textures.changes.clear();
        let a = textures
            .reserve("a", [1, 1], Mipmaps::None)
            .expect("a handle");
        textures.remove(a);
        textures.remove(a);
        textures.fill(a, &[0; 4]).expect("dropped");
        let b = textures
            .add("b", [1, 1], &[0; 4], Mipmaps::None)
            .expect("b");
        assert_eq!((a.index, b.index), (2, 3));
        let none = Texels::Color(Mipmaps::None);
        let expected = [
            Slot(2, Kind::Color),
            Removed(2),
            Slot(3, Kind::Color),
            Image(3, [1, 1], none, &[0; 4]),
        ];
        assert_eq!(waiting(&textures), expected);
        textures.changes.clear();
        textures
            .replace("a", a, [1, 1], &[0; 4], Mipmaps::None)
            .expect("checked");
        assert!(textures.changes.is_empty(), "dropped");
        let error = textures.replace("a", a, [1, 1], &[0; 3], Mipmaps::None);
        assert_eq!(
            error.expect_err("too few pixels").code(),
            codes::RENDERER_BAD_TEXTURE
        );
        assert_eq!(textures.count(), 4);
        assert_eq!(textures.room(), PLACED_TEXTURES - 3);
    }

    #[test]
    #[should_panic(expected = "is one of another `Textures`")]
    fn another_textures_texture_cant_be_removed() {
        Textures::default().remove(Texture { index: 5 });
    }

    /// A replacement before a reserved texture's pixels come fills it, so the pixels coming after
    /// are a bug. Colors with levels made already are filled by every level's RGBA8.
    #[test]
    fn a_reserved_texture_replaced_is_filled_and_one_with_levels_takes_them_all() {
        use Waiting::{Image, Slot};
        let mut textures = Textures::default();
        textures.changes.clear();
        let a = textures.reserve("a", [2, 2], Texels::ColorLevels);
        let a = a.expect("a handle");
        let replaced = textures.replace("a", a, [1, 1], &[0; 4], Mipmaps::None);
        replaced.expect("another image");
        let none = Texels::Color(Mipmaps::None);
        assert_eq!(
            waiting(&textures),
            [Slot(1, Kind::Color), Image(1, [1, 1], none, &[0; 4])]
        );
        already_filled(&mut textures, a, &[0; 20]);
        textures.changes.clear();
        // 2x2 texels, then its 1x1 level.
        let b = textures.reserve("b", [2, 2], Texels::ColorLevels);
        let b = b.expect("a handle");
        let error = textures
            .fill(b, &[0; 16])
            .expect_err("its first level alone");
        assert!(error.to_string().contains("RGBA8 in its levels"), "{error}");
        let pixels = [[1; 16].as_slice(), &[2; 4]].concat();
        textures.fill(b, pixels.as_slice()).expect("every level");
        assert_eq!(
            waiting(&textures),
            [
                Slot(2, Kind::Color),
                Image(2, [2, 2], Texels::ColorLevels, &pixels),
            ]
        );
    }

    #[test]
    fn a_bc7_texture_is_filled_by_its_levels_blocks() {
        let mut textures = Textures::default();
        // 13x5 texels are 4x2 blocks. Its chain's 6x2, 3x1 and 1x1 levels take a block or two each.
        let (one, chain) = (
            Texels::Bc7 { mipmapped: false },
            Texels::Bc7 { mipmapped: true },
        );
        let blocks = |count: usize| vec![0; count * 16];
        let texture = textures.add("one", [13, 5], blocks(8), one);
        let texture = texture.expect("a level's blocks");
        textures
            .add("chain", [13, 5], blocks(12), chain)
            .expect("every level's blocks");
        for (texels, count) in [(one, 12), (chain, 8), (one, 7)] {
            let error = (textures.add("short", [13, 5], blocks(count), texels))
                .expect_err("blocks that don't fill it");
            assert_eq!(
                error.code(),
                codes::RENDERER_BAD_TEXTURE,
                "{texels:?}, {count}"
            );
        }
        // Colors take compressed colors in their place, and back.
        let replaced = textures.replace("one", texture, [2, 2], &[0; 16], Mipmaps::None);
        replaced.expect("RGBA8 in place of BC7");
        let replaced = textures.replace("one", texture, [1, 1], blocks(1), chain);
        replaced.expect("BC7 in place of RGBA8");
        // And HDR colors, stored or compressed, a level each.
        let replaced = textures.replace("one", texture, [2, 1], &[0; 16], Texels::Hdr);
        replaced.expect("16-bit floats in place of BC7");
        let replaced = textures.replace("one", texture, [5, 5], blocks(4), Texels::Bc6h);
        replaced.expect("BC6H in place of 16-bit floats");
        let error = (textures.add("short", [2, 1], &[0; 8], Texels::Hdr))
            .expect_err("RGBA8's bytes where 16-bit floats are twice them");
        assert!(error.to_string().contains("16-bit floats"), "{error}");
    }

    #[test]
    #[should_panic(expected = "replaced by texels of another kind")]
    fn a_texture_keeps_its_kind_of_texels() {
        let mut textures = Textures::default();
        let field = textures.add("field", [1, 1], &[0; 4], Texels::Data);
        let field = field.expect("data");
        let _ = textures.replace("field", field, [1, 1], &[0; 4], Mipmaps::None);
    }

    #[test]
    #[should_panic(expected = "replaced by texels of another kind")]
    fn a_normal_map_stays_a_normal_map() {
        let mut textures = Textures::default();
        let normals = textures.add("n", [1, 1], &[0; 4], Texels::Map(Map::Normal));
        let normals = normals.expect("a normal map");
        let surface = Texels::Map(Map::MetallicRoughness);
        let _ = textures.replace("n", normals, [1, 1], &[0; 4], surface);
    }

    /// A map's levels average values as stored, and a color's average them decoded from sRGB.
    ///
    /// So halfway between 0 and 255 is 128, not 188. Once the levels are made, a map's texels say
    /// that its levels are there.
    #[test]
    fn a_maps_levels_average_its_values_as_stored() {
        let pixels = [0, 0, 0, 0, 255, 255, 255, 255];
        let mut map = pixels.to_vec();
        add_levels(&mut map, [2, 1], Texels::Map(Map::Normal));
        assert_eq!(map.split_off(8), [128; 4]);
        let color = levels(&pixels, [2, 1], Mipmaps::Averaged);
        assert_eq!(color, [188, 188, 188, 128]);
        assert_eq!(
            Texels::Map(Map::MetallicRoughness).with_levels(),
            Texels::MapLevels(Map::MetallicRoughness)
        );
        let surface = Texels::CompressedMap {
            map: Map::MetallicRoughness,
            bc5: false,
            mipmapped: true,
        };
        assert_eq!(surface.with_levels(), surface);
        assert_eq!(surface.format(), TextureFormat::Bc7Unorm);
        let normals = Texels::CompressedMap {
            map: Map::Normal,
            bc5: true,
            mipmapped: false,
        };
        assert_eq!(normals.format(), TextureFormat::Bc5Unorm);
        assert_eq!(normals.bytes([5, 5]), 4 * 16, "four blocks");
        // A DDS image holds a normal map, X, Y and Z, as BC7.
        let bc7_normals = Texels::CompressedMap {
            map: Map::Normal,
            bc5: false,
            mipmapped: false,
        };
        assert_eq!(bc7_normals.format(), TextureFormat::Bc7Unorm);
        assert_eq!(bc7_normals.kind(), Kind::Map(Map::Normal));
    }

    /// The levels after the first that `pixels`, of `size`, gets.
    fn levels(pixels: &[u8], size: [u32; 2], mipmaps: Mipmaps) -> Vec<u8> {
        let mut levels = pixels.to_vec();
        add_mipmaps(&mut levels, size, mipmaps);
        levels.split_off(pixels.len())
    }

    #[test]
    fn levels_average_in_linear_space_by_area() {
        use Mipmaps::{AlphaWeighted, Averaged};
        let (white, black) = ([255; 4], [0, 0, 0, 255]);
        // Half white light is 188 encoded; averaging encoded bytes would give 128.
        let checker = [white, black, black, white].concat();
        assert_eq!(levels(&checker, [2, 2], Averaged), [188, 188, 188, 255]);
        // Three texels into one: a third each, none skipped.
        let row = [white, black, black].concat();
        assert_eq!(levels(&row, [3, 1], Averaged), [156, 156, 156, 255]);
        // Five into two, the middle texel half in each: 0.8 of white light, then none, then 0.4.
        let row = [white, white, black, black, black].concat();
        let expected = [[231, 231, 231, 255], black, [170, 170, 170, 255]].concat();
        assert_eq!(levels(&row, [5, 1], Averaged), expected);
        assert_eq!(levels(&row, [5, 1], AlphaWeighted), expected);
        // The last level from the first's colors: averaging the second's bytes would give 137.
        let gray = |value| [value, value, value, 255];
        let row = [gray(0), gray(0), gray(26), gray(255)].concat();
        let expected = [gray(0), gray(188), gray(138)].concat();
        assert_eq!(levels(&row, [4, 1], Averaged), expected);
    }

    /// Each byte's decoded value encodes as that byte.
    ///
    /// Encoding rounds up to each byte exactly halfway from the byte below, like a search would,
    /// not a float before. Past 1, below 0 or NaN takes the nearest end.
    #[test]
    fn colors_encode_as_the_nearest_byte() {
        let encoder = Encoder::new();
        for byte in 0..=255 {
            let linear = srgb_to_linear(f32::from(byte) / 255.0);
            assert_eq!(encoder.encode(linear), byte, "byte {byte}");
        }
        for byte in 0..255 {
            let up = encoder.rounding[usize::from(byte)];
            assert_eq!(encoder.encode(up), byte + 1, "at {up}");
            assert_eq!(encoder.encode(up.next_down()), byte, "just below {up}");
        }
        for (linear, byte) in [(2.0, 255), (f32::INFINITY, 255), (-1.0, 0), (f32::NAN, 0)] {
            assert_eq!(encoder.encode(linear), byte, "{linear}");
        }
    }

    #[test]
    fn alpha_weighted_levels_keep_transparent_colors_out() {
        use Mipmaps::{AlphaWeighted, Averaged};
        let (red, clear_green) = ([255, 0, 0, 255], [0, 255, 0, 0]);
        let pair = [red, clear_green].concat();
        assert_eq!(levels(&pair, [2, 1], AlphaWeighted), [255, 0, 0, 128]);
        assert_eq!(levels(&pair, [2, 1], Averaged), [188, 188, 0, 128]);
        // All transparent: colors average plainly rather than dividing by 0.
        let clear = [[255, 0, 0, 0], [0, 0, 255, 0]].concat();
        assert_eq!(levels(&clear, [2, 1], AlphaWeighted), [188, 0, 188, 0]);
    }

    /// Each level's transparent texels take the color of a visible one up to 4 texels off, whichever
    /// side it's on and across the words of 64 that rows are read in. Nothing else changes.
    #[test]
    fn rims_take_the_colors_beside_them_in_every_level() {
        const WIDTH: usize = 70;
        let (red, faint) = ([200, 40, 30, 255], [200, 40, 30, 1]);
        let mut made = [0; 4].repeat(WIDTH * 12);
        for ([x, y], texel) in [
            ([63, 6], red),
            ([64, 6], faint),
            ([20, 0], red),
            ([0, 11], red),
        ] {
            made[(y * WIDTH + x) * 4..][..4].copy_from_slice(&texel);
        }
        add_levels(&mut made, [70, 12], Mipmaps::AlphaWeighted.into());
        let mut cleared = made.clone();
        clear_rims(&mut cleared, [70, 12]);
        let (mut made, mut cleared) = (made.as_chunks::<4>().0, cleared.as_chunks::<4>().0);
        for [width, height] in mip_sizes(70, 12) {
            let [width, height] = [width as usize, height as usize];
            let visible = |i: usize| made[i][3] > 0;
            for i in 0..width * height {
                let near = (0..width * height).any(|j| {
                    let apart = (i % width)
                        .abs_diff(j % width)
                        .max((i / width).abs_diff(j / width));
                    visible(j) && apart <= RIM
                });
                let expected = match made[i] {
                    [.., 0] if near => [200, 40, 30, 0],
                    texel => texel,
                };
                assert_eq!(
                    cleared[i],
                    expected,
                    "{width}x{height}: {}, {}",
                    i % width,
                    i / width
                );
            }
            (made, cleared) = (&made[width * height..], &cleared[width * height..]);
        }

        // Between two colors, each weighs its alpha.
        let mut between = [[255, 0, 0, 255], [0; 4], [0, 0, 255, 85]].concat();
        clear_rims(&mut between, [3, 1]);
        assert_eq!(between[4..8], [191, 0, 64, 0]);
    }

    /// A masked texture's levels keep its share of texels at the cutoff, as near as each level's
    /// texels allow, where averaged alpha falls under it. Colors are `AlphaWeighted`'s.
    #[test]
    fn coverage_levels_keep_the_share_at_the_cutoff() {
        // Leaves: three texels in ten opaque, scattered by a hash (lowbias32).
        let hash = gg_core::math::lowbias32;
        let pixels: Vec<u8> = (0..64 * 64)
            .flat_map(|i| [40, 160, 40, if hash(i) % 10 < 3 { 255 } else { 0 }])
            .collect();
        let cutoff = 128;
        // Each level's share of texels at the cutoff, and its colors, largest first.
        let made = |mipmaps| {
            let chain = [pixels.clone(), levels(&pixels, [64, 64], mipmaps)].concat();
            let mut texels = chain.as_chunks::<4>().0;
            let mut shares = Vec::new();
            for [width, height] in mip_sizes(64, 64) {
                let level;
                (level, texels) = texels.split_at((width * height) as usize);
                let covered = level.iter().filter(|texel| texel[3] >= cutoff).count();
                shares.push(covered as f64 / level.len() as f64);
            }
            let colors: Vec<_> = chain.chunks(4).map(|texel| &texel[..3]).collect();
            (shares, colors.concat())
        };
        let (kept, kept_colors) = made(Mipmaps::Coverage { cutoff });
        let (plain, plain_colors) = made(Mipmaps::AlphaWeighted);
        // Down to 4 by 4: smaller levels' few texels can't come near a share of 0.3.
        let (larger, _) = kept.split_at(kept.len() - 2);
        assert!(
            larger.iter().all(|share| (share - kept[0]).abs() < 0.1),
            "{kept:?}"
        );
        // Averaged, 8 by 8's texels each hold under half, a third on average.
        assert!(plain[3] < 0.05, "{plain:?}");
        assert_eq!(kept_colors, plain_colors);
    }

    /// A metallic-roughness map's roughness widens by the spread of the normals under each texel.
    ///
    /// Under normals tilted ±30° in a checker, 0.2 becomes 0.71 where a texel covers both: (0.2⁴ +
    /// 2 / κ)^¼ for r = cos 30°. A flat normal map changes nothing, nor does one whose size doesn't
    /// pair.
    #[test]
    fn metallic_roughness_levels_widen_by_their_normals_spread() {
        let surface = |roughness: u8| {
            let mut pixels = [255, roughness, 0, 128].repeat(16);
            add_map_mipmaps(&mut pixels, [4, 4]);
            pixels
        };
        // X 0.498 and -0.498, as bytes hold them.
        let checker = |side: u32| -> Vec<u8> {
            let tilted = |i: u32| {
                if (i % side + i / side).is_multiple_of(2) {
                    191
                } else {
                    64
                }
            };
            (0..side * side)
                .flat_map(|i| [tilted(i), 128, 255, 255])
                .collect()
        };
        // Level by level, 4 by 4 to 1, under normals of each size.
        for (side, levels) in [(2, [51, 51, 181]), (4, [51, 181, 181]), (8, [181; 3])] {
            let mut pixels = surface(51);
            assert!(widen_by_normals(
                &mut pixels,
                [4, 4],
                &checker(side),
                [side, side],
                1.0
            ));
            let expected = [16, 4, 1].into_iter().zip(levels);
            let expected: Vec<_> = expected
                .flat_map(|(n, g)| vec![[255, g, 0, 128]; n])
                .collect();
            assert_eq!(
                pixels.as_chunks::<4>().0,
                expected,
                "under {side} by {side}"
            );
        }
        // Rough or smooth, flat normals spread none.
        for roughness in [0, 51] {
            let mut pixels = surface(roughness);
            let flat = [128, 128, 255, 255].repeat(16);
            assert!(widen_by_normals(&mut pixels, [4, 4], &flat, [4, 4], 1.0));
            assert_eq!(pixels, surface(roughness));
        }
        for unpaired in [[4, 2], [6, 6], [2, 4]] {
            let mut pixels = surface(51);
            let normals = vec![0; (unpaired[0] * unpaired[1] * 4) as usize];
            assert!(!widen_by_normals(
                &mut pixels,
                [4, 4],
                &normals,
                unpaired,
                1.0
            ));
            assert_eq!(pixels, surface(51));
        }
    }

    /// A normal map's spread is the same from its RGBA8 as from its BC5 or BC7 blocks.
    ///
    /// Under normals tilted ±30° in a checker, a texel adds 2 / κ = 0.26 to alpha squared, for r =
    /// cos 30°, and its byte is that's root. A flat map's texels add none.
    #[test]
    fn normals_spread_alike_from_any_format() {
        // X 0.498 and -0.498, as bytes hold them.
        let tilted = |i: usize| (i % 4 + i / 4).is_multiple_of(2);
        let rgba8: Vec<u8> = (0..64)
            .flat_map(|i| {
                [
                    if tilted(i % 8 + i / 8 * 4) { 191 } else { 64 },
                    128,
                    255,
                    255,
                ]
            })
            .collect();
        // A block of BC4 holds two values, then 3 bits a texel that pick one.
        let bc4 = |ends: [u8; 2]| {
            let picks = (0..16).fold(0_u64, |picks, i| picks | u64::from(!tilted(i)) << (3 * i));
            let mut block = ends.to_vec();
            block.extend_from_slice(&picks.to_le_bytes()[..6]);
            block
        };
        let bc5 = [bc4([191, 64]), bc4([128, 128])].concat().repeat(4);
        // BC7's mode 6: a one after six zeros, two ends' RGBA of 7 bits each, their shared lowest
        // bits, then 4 bits a texel, the first's 3, that mix the ends.
        let fields = [95, 32, 64, 64, 127, 127, 127, 127].map(|end| (end, 7));
        let fields = [(1 << 6, 7)]
            .into_iter()
            .chain(fields)
            .chain([(1, 1), (0, 1)]);
        let picks = (0..16).map(|i| (if tilted(i) { 0 } else { 15 }, if i == 0 { 3 } else { 4 }));
        let (block, bits) = fields
            .chain(picks)
            .fold((0_u128, 0), |(block, at), (bits, count)| {
                (block | u128::from(bits as u32) << at, at + count)
            });
        assert_eq!(bits, 128);
        let bc7 = block.to_le_bytes().repeat(4);
        let compressed = |bc5| Texels::CompressedMap {
            map: Map::Normal,
            bc5,
            mipmapped: false,
        };
        assert_eq!(normal_spread_size([8, 8]), [2, 2]);
        for (texels, pixels) in [
            (Texels::Map(Map::Normal), rgba8),
            (compressed(true), bc5),
            (compressed(false), bc7),
        ] {
            let levels = normal_spread([8, 8], &pixels, texels, 1.0);
            assert_eq!(levels, [129; 5], "of {texels:?}");
            assert_eq!(normal_spread([8, 8], &pixels, texels, 0.0), [0; 5]);
        }
        // Past the last whole block, and in a map smaller than one.
        for (size, texels) in [([10, 9], 2 * 2 + 1), ([2, 1], 1)] {
            let flat = [128, 128, 255, 255].repeat((size[0] * size[1]) as usize);
            let levels = normal_spread(size, &flat, Texels::Map(Map::Normal), 1.0);
            assert_eq!(levels, vec![0; texels], "{size:?}");
        }
    }

    #[test]
    fn every_level_of_the_chain_follows() {
        // 211×5 halves to 105×2, then a single row from 52 texels down to one.
        let color = [200, 100, 40, 137];
        let pixels = color.repeat(211 * 5);
        let expected = color.repeat(105 * 2 + 52 + 26 + 13 + 6 + 3 + 1);
        for size in [[211, 5], [5, 211]] {
            assert_eq!(levels(&pixels, size, Mipmaps::AlphaWeighted), expected);
            assert!(levels(&pixels, size, Mipmaps::None).is_empty());
        }
    }

    #[test]
    fn mask_mipmaps_average_single_channel_and_downsample() {
        assert_eq!(Texels::Mask.kind(), Kind::Data);
        assert_eq!(Texels::Mask.with_levels(), Texels::MaskLevels);
        assert!(Texels::Mask.mipmapped());
        assert!(Texels::MaskLevels.mipmapped());
        assert_eq!(Texels::Mask.format(), TextureFormat::R8Unorm);
        assert_eq!(Texels::MaskLevels.format(), TextureFormat::R8Unorm);
        assert_eq!(Texels::Mask.bytes([4, 2]), 8);
        assert_eq!(Texels::MaskLevels.bytes([4, 2]), 8 + 2 + 1);

        // Even 2x2 checker averages to 128 in 1 byte.
        let mut checker = vec![0, 255, 255, 0];
        add_levels(&mut checker, [2, 2], Texels::Mask);
        assert_eq!(checker, [0, 255, 255, 0, 128]);
        // MaskLevels adds no more bytes.
        let mut kept = checker.clone();
        add_levels(&mut kept, [2, 2], Texels::MaskLevels);
        assert_eq!(kept, checker);

        // Odd 3x1 row averages by 1/3 each.
        let mut odd = vec![255, 0, 0];
        add_mask_mipmaps(&mut odd, [3, 1]);
        assert_eq!(odd, [255, 0, 0, 85]);

        // Downsampling halves via `mip_sizes` until width <= max_width, matching the mip chain.
        let size = [13, 5];
        let src: Vec<u8> = (0..13 * 5).map(|i| ((i * 37) % 256) as u8).collect();
        let (unchanged_size, unchanged) = downsample_mask(&src, size, 16);
        assert_eq!((unchanged_size, unchanged), (size, src.clone()));
        let (small_size, small) = downsample_mask(&src, size, 4);
        assert_eq!(small_size, [3, 1]);
        let mut full = src.clone();
        add_mask_mipmaps(&mut full, size);
        // Level 0 is 13x5 (65), level 1 is 6x2 (12), level 2 is 3x1 (3) starting at offset 77.
        assert_eq!(small, &full[65 + 12..65 + 12 + 3]);

        // 16x8 mask downsampled to max_width=4 yields 4x2 of 4x4 block averages.
        let mut stripes = vec![0u8; 16 * 8];
        for y in 0..8 {
            for x in 0..16 {
                stripes[y * 16 + x] = if x < 8 { 255 } else { 0 };
            }
        }
        let (down_size, down) = downsample_mask(&stripes, [16, 8], 4);
        assert_eq!(down_size, [4, 2]);
        assert_eq!(down, [255, 255, 0, 0, 255, 255, 0, 0]);
    }
}
