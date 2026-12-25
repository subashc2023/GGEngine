//! Sprites, and the sprite sheets whose cells they show.
//!
//! A sprite is a tinted rectangle of a texture, drawn on the engine's quad by its own shader.

use std::mem::offset_of;

use bytemuck::NoUninit;
use gg_core::math::{Mat4, Vec2, Vec3, Vec4};

use crate::{Mesh, Sampler, Shader, Texture};

/// `shaders/sprite.slang`, compiled by the build.
pub(crate) static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/sprite.spv"));

/// The same for the canvas's pass ([`Added::canvas`](crate::shader::Added::canvas)).
pub(crate) static CANVAS_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/sprite_canvas.spv"));

/// `shaders/sprite_cut.slang`, compiled by the build: the cut sprite shader.
pub(crate) static CUT_SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/sprite_cut.spv"));
/// The kept sprite shader, `shaders/sprite_kept.slang`.
pub(crate) static KEPT_SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/sprite_kept.spv"));

/// The cut sprite shader's shadows, cut out like it.
pub(crate) static CUT_SHADOW_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/sprite_cut_shadow.spv"));

/// A tinted rectangle of a texture, on a unit square centered on its origin in its XY plane, facing
/// +Z.
///
/// `rect`'s top left is at the sprite's top left (+Y up). The draw's transform places, sizes and
/// turns the sprite. It blends by straight alpha over what's drawn before it. It tests depth
/// without writing it. `Sprite::default()` shows the engine's white texture untinted and unlit, so
/// a plain color is `Sprite { color, ..Sprite::default() }`.
///
/// A [`lit`](Self::lit) sprite shades by the frame's lights, as a model's surface does: a sprite
/// baked from a model, with its normal and surface maps, lights as the model would. It takes the
/// shadow-casting light's shadows.
///
/// A sprite with a [`cutoff`](Self::cutoff) drawn by [`Draws::extend_cut_sprites`] is opaque: it
/// writes depth, so it meets models where they cross, and casts shadows.
///
/// [`Draws::extend_cut_sprites`]: crate::Draws::extend_cut_sprites
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sprite {
    /// Linear RGBA, alpha not premultiplied. It multiplies the texture's colors and alpha. White by
    /// default.
    pub color: Vec4,
    /// `None` (the default) is the engine's white texture, a pixel across.
    pub texture: Option<Texture>,
    /// The part of `texture` shown, top left then bottom right, in texture coordinates.
    ///
    /// (0, 0) is the texture's top left and (1, 1) its bottom right. The default is the whole
    /// texture. [`SpriteSheet::sprite`] gives a sheet's cells. Past 0 or 1, a repeating sampler
    /// tiles the texture. A left past its right, or a top below its bottom, flips it.
    ///
    /// The sprite samples only texels the rectangle covers, never nearer its edges than the texels'
    /// centers. So under either sampler:
    ///
    /// - Cells packed edge to edge show nothing of each other.
    /// - A tiled sprite's edges don't blend with what they'd wrap to.
    /// - Only [`Draws::fill_tiles`](crate::Draws::fill_tiles) blends adjacent sprites.
    pub rect: [Vec2; 2],
    /// [`Sampler::LinearClamp`] by default.
    pub sampler: Sampler,
    /// Whether the frame's lights shade it, as a model's surface of its texture's color. False by
    /// default: it shows its color as it is.
    ///
    /// - It faces out of its square, along its transform's +Z, bent by `normal_map`.
    /// - Its roughness, metalness and occlusion are `surface_map`'s, else rough, not metallic and
    ///   unoccluded.
    /// - Where the frame has no lights or sky, it shows its color, as unlit.
    /// - It takes the shadow-casting light's shadows. It takes no reflections, and only a cut
    ///   sprite takes the view's ambient occlusion.
    pub lit: bool,
    /// A lit sprite's normals, in its own space: red from -1 to 1 across to the right, green up,
    /// blue out of its face toward the view. Sampled where the texture is, by its sampler, so it
    /// has the texture's size, as a baked sheet's maps do.
    ///
    /// Only red and green count, as a model's normal map's: blue is what makes the normal a unit
    /// long. Loaded as UNORM values ([`Texels::Map(Map::Normal)`](crate::Texels::Map)), read as
    /// stored.
    pub normal_map: Option<Texture>,
    /// A lit sprite's surface, as a glTF model's occlusion and metallic-roughness maps hold it: red
    /// its occlusion, green its roughness, blue its metalness, each 0 to 1. Loaded as UNORM values
    /// ([`Texels::Map(Map::MetallicRoughness)`](crate::Texels::Map)), read as stored.
    pub surface_map: Option<Texture>,
    /// The alpha, 0 to 1, below which it shows nothing and at which it shows its color whole, as
    /// a masked material's cutoff. `None` (the default) blends by its alpha.
    ///
    /// [`Draws::extend_cut_sprites`](crate::Draws::extend_cut_sprites) draws it opaque: it writes
    /// depth and its motion, and casts the shadow-casting light's shadows, cut out alike. Drawn by
    /// another of [`Draws`](crate::Draws)' calls, it's cut out but still blends. The cutoff is held
    /// to 1/65,535.
    pub cutoff: Option<f32>,
    /// Whether its origin moves to whole texels of its texture along its own X and Y. A texel
    /// along an axis is the axis's length over the texels `rect` spans along it. False by default.
    ///
    /// Pixel art moving through the world then steps a texel at a time, and lines up with still
    /// pixel art of its scale. It snaps where the frame's origin puts it, which a large world moves
    /// in steps.
    pub snap: bool,
}

impl Default for Sprite {
    fn default() -> Self {
        Self {
            color: Vec4::ONE,
            texture: None,
            rect: [Vec2::ZERO, Vec2::ONE],
            sampler: Sampler::LinearClamp,
            lit: false,
            normal_map: None,
            surface_map: None,
            cutoff: None,
            snap: false,
        }
    }
}

/// What a cut sprite's frame before drew, for its motion and TAA, as
/// [`Draws::extend_cut_sprites`](crate::Draws::extend_cut_sprites) takes it.
///
/// TAA follows the sprite by its motion and settles its pixels as a model's. Only its pixels whose
/// texel differs from `shown`'s take each frame fast, as what blends does. So a flipbook's new cell
/// leaves no trail, and pixel art that doesn't change stops shimmering at the view's offsets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CutBefore {
    /// The transform the frame before drew it by, from this frame's origin.
    pub transform: Mat4,
    /// A texture and rectangle it showed lately, else its own `texture` and `rect`.
    pub shown: (Option<Texture>, [Vec2; 2]),
}

/// A texture cut into `cell`-pixel cells packed edge to edge from its top left.
///
/// Tile sets and animation frames come as sprite sheets. Cells a pixel across allow any rectangle
/// of pixels, like an atlas of images of different sizes. `size` is the texture's size, in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpriteSheet {
    pub texture: Texture,
    /// Across, then down.
    pub size: [u32; 2],
    /// Across, then down.
    pub cell: [u32; 2],
}

impl SpriteSheet {
    /// A sprite of `span` cells across and down from `at` (column, row from the top left).
    ///
    /// `[1, 1]` is one cell. The rest is `Sprite::default()`'s: untinted and filtered linearly.
    /// Pixel art wants [`Sampler::NearestClamp`].
    ///
    /// # Panics
    ///
    /// - The cells reach past the sheet's edges.
    /// - `span` or `cell` has a side of 0.
    pub fn sprite(&self, at: [u32; 2], span: [u32; 2]) -> Sprite {
        // The cells' start and end on an axis, as fractions of the sheet. Pixels count in u64,
        // where only the end can overflow. An overflow fails the check.
        let fractions = |axis: usize| {
            let (cell, size) = (u64::from(self.cell[axis]), u64::from(self.size[axis]));
            let start = u64::from(at[axis]) * cell;
            let end = (u64::from(at[axis]) + u64::from(span[axis])).checked_mul(cell);
            let Some(end) = end.filter(|&end| start < end && end <= size) else {
                panic!(
                    "cells from {at:?}, {span:?} across and down, of {:?} pixels, don't fit a \
                     sprite sheet of {:?} pixels",
                    self.cell, self.size
                );
            };
            [start as f32 / size as f32, end as f32 / size as f32]
        };
        let [left, right] = fractions(0);
        let [top, bottom] = fractions(1);
        Sprite {
            texture: Some(self.texture),
            rect: [Vec2::new(left, top), Vec2::new(right, bottom)],
            ..Sprite::default()
        }
    }
}

impl Sprite {
    pub(crate) fn params(&self) -> Params {
        let mut flags = 0;
        if self.lit {
            flags |= LIT;
            flags |= if self.normal_map.is_some() {
                NORMAL_MAPPED
            } else {
                0
            };
            flags |= if self.surface_map.is_some() {
                SURFACE_MAPPED
            } else {
                0
            };
        }
        if let Some(cutoff) = self.cutoff {
            // NaN is 0, as a cast takes it.
            let held = (cutoff.clamp(0.0, 1.0) * 65535.0).round() as u32;
            flags |= CUT_OUT | held << 16;
        }
        if self.snap {
            flags |= SNAP;
        }
        Params {
            color: self.color.to_array(),
            rect: self.rect,
            texture: self.texture.unwrap_or(Texture::WHITE),
            sampler: self.sampler.index(),
            normal_map: self.normal_map.unwrap_or(Texture::WHITE),
            surface_map: self.surface_map.unwrap_or(Texture::WHITE),
            flags,
        }
    }

    /// Its parameters for the cut sprite shader, drawn by `transform` with `before` its frame
    /// before, if drawn then. Without a cutoff, it's cut at 0.
    pub(crate) fn cut_params(&self, transform: Mat4, before: Option<CutBefore>) -> CutParams {
        let cut = Sprite {
            cutoff: Some(self.cutoff.unwrap_or(0.0)),
            ..*self
        };
        let mut params = cut.params();
        let own = (self.texture, self.rect);
        let (before, (texture, rect)) = match before {
            Some(before) => (before.transform, before.shown),
            None => {
                params.flags |= UNTRACKED;
                (transform, own)
            }
        };
        CutParams {
            params,
            before_texture: texture.unwrap_or(Texture::WHITE),
            unused: [0; 2],
            before: before.to_cols_array(),
            before_rect: rect,
        }
    }

    /// Its parameters, its colors times a light that blends smoothly between `corners`' values:
    /// linear RGB at its bottom left, bottom right, top right and top left, each 0 to 1.
    ///
    /// A sprite without maps carries each corner's light in their places and past its sampler's
    /// bits. Each channel's square root takes 7 bits, so dark light keeps its steps small, and gray
    /// light stays gray. A lit sprite with maps has no room: its color takes the corners' mean.
    pub(crate) fn params_in(&self, corners: [Vec3; 4]) -> Params {
        let mapped = self.normal_map.is_some() || self.surface_map.is_some();
        // The same light at every corner needs no blend, and the color holds it exactly.
        let even = corners.iter().all(|light| *light == corners[0]);
        if self.lit && (mapped || even) {
            let mean = corners.iter().sum::<Vec3>() / 4.0;
            let color = self.color * mean.clamp(Vec3::ZERO, Vec3::ONE).extend(1.0);
            return Sprite { color, ..*self }.params();
        }
        let packed = corners.map(|light| {
            let light = light.clamp(Vec3::ZERO, Vec3::ONE).to_array();
            let [r, g, b] = light.map(|channel| (channel.sqrt() * 127.0).round() as u32);
            r << 14 | g << 7 | b
        });
        // Two corners' low 16 bits fill a map's place, and the sampler's word holds the other 5 of
        // each.
        let low = |[a, b]: [u32; 2]| Texture {
            index: a & 0xffff | b << 16,
        };
        let [a, b, c, d] = packed;
        let high = packed.iter().rev().fold(0, |high, of| high << 5 | of >> 16);
        let params = self.params();
        Params {
            sampler: params.sampler | high << SAMPLER_BITS,
            normal_map: low([a, b]),
            surface_map: low([c, d]),
            flags: CORNER_LIGHT | params.flags & !(NORMAL_MAPPED | SURFACE_MAPPED),
            ..params
        }
    }
}

/// A corner of the quad: `Corner` in `shaders/mesh.slang`.
///
/// The sprite, circle and line shaders read it. It holds its position in the quad's space, and its
/// place in the sprite's rectangle, from (0, 0) top left to (1, 1) bottom right.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
pub(crate) struct Corner {
    pub(crate) position: Vec3,
    uv: Vec2,
}

const _: () = {
    assert!(size_of::<Corner>() == 20);
    assert!(offset_of!(Corner, position) == 0);
    assert!(offset_of!(Corner, uv) == 12);
};

/// A unit square centered on the origin, facing +Z, its rectangle upright.
pub(crate) const CORNERS: [Corner; 4] = [
    Corner {
        position: Vec3::new(-0.5, -0.5, 0.0),
        uv: Vec2::new(0.0, 1.0),
    },
    Corner {
        position: Vec3::new(0.5, -0.5, 0.0),
        uv: Vec2::new(1.0, 1.0),
    },
    Corner {
        position: Vec3::new(0.5, 0.5, 0.0),
        uv: Vec2::new(1.0, 0.0),
    },
    Corner {
        position: Vec3::new(-0.5, 0.5, 0.0),
        uv: Vec2::new(0.0, 0.0),
    },
];
pub(crate) const INDICES: [u32; 6] = [0, 1, 2, 2, 3, 0];

/// What `shaders/sprite.slang` takes per sprite, an instance of its draw.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
pub(crate) struct Params {
    color: [f32; 4],
    rect: [Vec2; 2],
    texture: Texture,
    /// The [sampler](Sampler::index) in its low [`SAMPLER_BITS`], and past them a part of a
    /// [`CORNER_LIGHT`] sprite's light.
    sampler: u32,
    normal_map: Texture,
    surface_map: Texture,
    /// [`LIT`], [`NORMAL_MAPPED`], [`SURFACE_MAPPED`], [`CORNER_LIGHT`], [`CUT_OUT`], [`SNAP`]
    /// and [`UNTRACKED`] in its low bits, as `shaders/sprite.slang` has them. A cut sprite holds
    /// its cutoff, 0 to 1 as 0 to 65,535, in the high 16. [`TILE`] uses those bits for neighbors.
    flags: u32,
}

const _: () = {
    assert!(size_of::<Params>() == 52);
    assert!(offset_of!(Params, color) == 0);
    assert!(offset_of!(Params, rect) == 16);
    assert!(offset_of!(Params, texture) == 32);
    assert!(offset_of!(Params, sampler) == 36);
    assert!(offset_of!(Params, normal_map) == 40);
    assert!(offset_of!(Params, surface_map) == 44);
    assert!(offset_of!(Params, flags) == 48);
};

/// What `shaders/sprite_cut.slang` takes per sprite: `Sprite` with `CUT` defined, byte for byte.
///
/// `before` and `before_rect` start 16-byte aligned, as a matrix and vectors in any layout.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
pub(crate) struct CutParams {
    params: Params,
    /// [`CutBefore::shown`]'s texture, the engine's white for none.
    before_texture: Texture,
    unused: [u32; 2],
    /// [`CutBefore::transform`], column by column; the sprite's own transform if [`UNTRACKED`].
    before: [f32; 16],
    /// [`CutBefore::shown`]'s rectangle.
    before_rect: [Vec2; 2],
}

const _: () = {
    assert!(size_of::<CutParams>() == 144);
    assert!(offset_of!(CutParams, params) == 0);
    assert!(offset_of!(CutParams, before_texture) == 52);
    assert!(offset_of!(CutParams, unused) == 56);
    assert!(offset_of!(CutParams, before) == 64);
    assert!(offset_of!(CutParams, before_rect) == 128);
};

impl Params {
    /// Its words, as the shader reads them.
    pub(crate) fn words(&self) -> [u32; 13] {
        bytemuck::pod_read_unaligned(bytemuck::bytes_of(self))
    }
}

/// Whether any of the sprites whose [`Params`] are `params`, one after another, is lit.
pub(crate) fn any_lit(params: &[u8]) -> bool {
    let at = offset_of!(Params, flags);
    let (sprites, _) = params.as_chunks::<{ size_of::<Params>() }>();
    (sprites.iter())
        .any(|sprite| bytemuck::pod_read_unaligned::<u32>(&sprite[at..at + 4]) & LIT != 0)
}

/// `Params::flags`: the sprite is lit.
const LIT: u32 = 1;
/// `Params::flags`: a lit sprite samples its normal map.
const NORMAL_MAPPED: u32 = 2;
/// `Params::flags`: a lit sprite samples its surface map.
const SURFACE_MAPPED: u32 = 4;
/// `Params::flags`: the places of the maps it hasn't hold its corners' light
/// ([`Sprite::params_in`]).
const CORNER_LIGHT: u32 = 8;
/// The bits of [`Params::sampler`] that hold the sampler: `sampler_of` in `shaders/sprite.slang`.
const SAMPLER_BITS: u32 = 12;
/// `Params::flags`: the sprite is cut out below its cutoff, in the flags' high 16 bits.
const CUT_OUT: u32 = 16;
/// `Params::flags`: the sprite's origin snaps to its texels.
const SNAP: u32 = 32;
/// `Params::flags`: a cut sprite has no frame before ([`CutBefore`]). It moves only with the view,
/// and its pixels take each frame fast under TAA.
const UNTRACKED: u32 = 64;
/// Distances in slots to neighbors left, right, above and below occupy bits 8..10, 10..12,
/// 12..22 and 22..32. Zero means no neighbor. See `tile_color` in sprite.slang.
const TILE: u32 = 128;

/// Merge each row with the row above it in one forward scan, including across chunk boundaries.
/// Rows too far apart for a link still filter along their length.
pub(crate) fn link_tiles(transforms: &[Mat4], params: &mut [u8]) {
    let Some(first) = transforms.first() else {
        return;
    };
    let (width, height) = (first.x_axis.x, first.y_axis.y);
    if width <= 0.0
        || height <= 0.0
        || first.x_axis != Vec4::X * width
        || first.y_axis != Vec4::Y * height
    {
        return;
    }
    let _zone = gg_core::zone!();
    // The bytes of a sprite run need not be aligned for u32.
    const FLAGS: usize = offset_of!(Params, flags) / 4;
    const SAMPLER: usize = offset_of!(Params, sampler) / 4;
    let (words, _) = params.as_chunks_mut::<4>();
    let (sprites, _) = words.as_chunks_mut::<{ size_of::<Params>() / 4 }>();
    // Rows meet after each chunk's transform has rounded to f32.
    let (dx, dy) = (width * 0.0001, height * 0.0001);
    let (mut left, mut above) = (0, 0);
    for (i, at) in transforms.iter().enumerate() {
        let here = at.w_axis;
        let mut bits = u32::from_ne_bytes(sprites[i][FLAGS]);
        if at.x_axis != first.x_axis
            || at.y_axis != first.y_axis
            || at.w_axis.z != first.w_axis.z
            || bits & (CUT_OUT | SNAP) != 0
            || u32::from_ne_bytes(sprites[i][SAMPLER]) & ((1 << SAMPLER_BITS) - 1)
                != Sampler::LinearClamp.index()
        {
            continue;
        }
        // An object over a tile still filters its own texels. Only the base joins the row.
        if i > 0 && here == transforms[i - 1].w_axis {
            sprites[i][FLAGS] = (bits | TILE).to_ne_bytes();
            continue;
        }
        let mut link = |previous: usize, back: u32, forward: u32| {
            let old = u32::from_ne_bytes(sprites[previous][FLAGS]);
            if old & TILE != 0 {
                let stride = (i - previous) as u32;
                sprites[previous][FLAGS] = (old | stride << forward).to_ne_bytes();
                bits |= stride << back;
            }
        };
        let step = here - transforms[left].w_axis;
        if (step.x - width).abs() < dx && step.y.abs() < dy && i - left < 4 {
            link(left, 8, 10);
        }
        left = i;
        while above < i {
            let step = transforms[above].w_axis - here;
            if step.y > height + dy || ((step.y - height).abs() < dy && step.x < -dx) {
                above += 1;
                continue;
            }
            if (step.y - height).abs() < dy && step.x.abs() < dx && i - above < 1024 {
                link(above, 12, 22);
                above += 1;
            }
            break;
        }
        sprites[i][FLAGS] = (bits | TILE).to_ne_bytes();
    }
}

/// The quad, every `Meshes`' first mesh.
pub(crate) const QUAD: Mesh<Corner> = Mesh::new(0);

/// The sprite shader, every `Shaders`' first shader.
pub(crate) const SHADER: Shader<Corner, Params> = Shader::new(0, false);

#[cfg(test)]
mod tests {
    use super::*;

    /// The Cherno's example: 128-pixel cells on a sheet 2,560 pixels across.
    const SHEET: SpriteSheet = SpriteSheet {
        texture: Texture::WHITE,
        size: [2560, 1664],
        cell: [128, 128],
    };

    /// A lit tile without maps blends its corners' light, as an unlit one does. With a map, it
    /// takes their mean.
    #[test]
    fn a_lit_sprite_without_maps_carries_its_corners_light() {
        let corners = [Vec3::ZERO, Vec3::ONE, Vec3::ONE, Vec3::ZERO];
        let lit = Sprite {
            lit: true,
            ..Sprite::default()
        };
        let params = lit.params_in(corners);
        assert_eq!(params.flags, LIT | CORNER_LIGHT);
        assert_eq!(params.normal_map.index, 0xffff_0000);
        assert_eq!(params.surface_map.index, 0x0000_ffff);
        let sampler = lit.sampler.index();
        assert_eq!(params.sampler, sampler | 0x3ff << (SAMPLER_BITS + 5));
        assert_eq!(params.color, lit.color.to_array());
        let mapped = Sprite {
            normal_map: Some(Texture::WHITE),
            ..lit
        };
        let params = mapped.params_in(corners);
        assert_eq!(params.flags, LIT | NORMAL_MAPPED);
        assert_eq!(params.color[..3], [0.5; 3]);
        let even = lit.params_in([Vec3::splat(0.3); 4]);
        assert_eq!((even.flags, &even.color[..3]), (LIT, &[0.3_f32; 3][..]));
    }

    #[test]
    fn a_sheets_cells_are_its_pixels_over_its_size_from_its_top_left() {
        // The third column and the fourth row: from 256 pixels in and 384 down.
        let cell = SHEET.sprite([2, 3], [1, 1]);
        let top_left = Vec2::new(0.1, 384.0 / 1664.0);
        assert_eq!(cell.rect, [top_left, Vec2::new(0.15, 512.0 / 1664.0)]);
        // A tree two cells tall.
        let tree = SHEET.sprite([2, 3], [1, 2]);
        assert_eq!(tree.rect, [top_left, Vec2::new(0.15, 640.0 / 1664.0)]);
        assert_eq!(
            tree,
            Sprite {
                texture: Some(SHEET.texture),
                rect: tree.rect,
                ..Sprite::default()
            }
        );
        // With cells a pixel across, any rectangle of pixels.
        let pixels = SpriteSheet {
            cell: [1, 1],
            ..SHEET
        };
        assert_eq!(pixels.sprite([256, 384], [128, 256]).rect, tree.rect);
    }

    #[test]
    #[should_panic(expected = "don't fit a sprite sheet")]
    fn cells_past_the_sheet_are_a_bug() {
        // The sheet is 20 cells across.
        SHEET.sprite([19, 0], [2, 1]);
    }

    #[test]
    #[should_panic(expected = "don't fit a sprite sheet")]
    fn a_span_of_no_cells_is_a_bug() {
        SHEET.sprite([2, 3], [1, 0]);
    }

    #[test]
    #[should_panic(expected = "don't fit a sprite sheet")]
    fn cells_whose_pixels_overflow_are_a_bug() {
        let huge = SpriteSheet {
            size: [u32::MAX, 1664],
            cell: [u32::MAX, 128],
            ..SHEET
        };
        // Their right edge is past 2 to the 64th pixels.
        huge.sprite([u32::MAX, 0], [3, 1]);
    }
}
