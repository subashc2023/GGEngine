//! Light by tile: a tile map or tile world lit by the sky down its open columns, by glowing tiles
//! and by lamps, flooding from tile to tile, as each frame draws it.

use gg_core::math::Vec3;

use crate::{Component, Reflect};

/// Light by tile on the [`TileMap`](crate::TileMap) or [`TileWorld`](crate::TileWorld) of its
/// entity, as a frame draws it: tiles darken by the light that reaches them, and sprites over the
/// map by the light where they stand.
///
/// - **Sources.** The sky lights each column from the map's top down to its first tile that takes
///   light (an `opacity` above 0). A tile world has no top: its sky comes from above its
///   generator's surface and its highest edit. A character of `tiles` gives off its `emission`. A
///   [`TileLamp`] gives off its color.
/// - **Spread.** Light floods to the four neighbors of each tile, each channel apart, losing
///   `falloff` a tile, and the tile's opacity besides as it enters it. A solid tile's opacity is
///   `solid` unless `tiles` says otherwise; another tile's is 0. So light reaches `1 / falloff`
///   tiles through caves, and a little way into rock.
/// - **Drawing.** Each tile's colors are times its light, blended between its corners, so light
///   falls off smoothly. A glowing tile ([`Tile::glow`](crate::Tile::glow)) shows its own colors.
///   A sprite over the map takes the light at its origin, and so does a
///   [lit](crate::Sprite::lit) sprite, before the frame's lights shade it.
/// - **Cost.** Each frame computes it for the tiles in view and as many round them as light
///   reaches, so a light out of view still shows. A view that isn't straight down and
///   orthographic sees a map of at most 262,144 tiles lit whole; a larger one draws unlit. It
///   sees a tile world's tiles within 96 of the frame's origin lit, as many as it draws. A frame
///   lights at most 524,288 of a tile world's tiles, and a world it would light more of draws
///   unlit. Each lamp floods again over the tiles it reaches: four times, or once at a tile's
///   middle.
///
/// It isn't in the tick or the world's hash: a frame computes it from the world as drawn.
#[derive(Clone, Debug, PartialEq, Component)]
pub struct TileLight {
    /// The sky's light, linear RGB: 1 is full light. The world's [`Clock`](crate::Clock) colors
    /// it by its daylight, so a day's cycle darkens the surface at night.
    #[reflect(color, default = Vec3::ONE)]
    pub sky: Vec3,
    /// The least light of any tile, linear RGB, so the deepest cave isn't quite black.
    #[reflect(color, default = Vec3::splat(0.01))]
    pub ambient: Vec3,
    /// Light lost from tile to tile: 0.08 of full light reaches 12 tiles.
    #[reflect(min = 0.005, max = 1.0, default = 0.08)]
    pub falloff: f32,
    /// Light lost entering a solid tile, on top of `falloff`, unless `tiles` says otherwise.
    #[reflect(min = 0.0, default = 0.25)]
    pub solid: f32,
    /// What characters give off and how much light they take, the first for a character counting.
    pub tiles: Vec<TileShine>,
}

impl Default for TileLight {
    fn default() -> Self {
        Self {
            sky: Vec3::ONE,
            ambient: Vec3::splat(0.01),
            falloff: 0.08,
            solid: 0.25,
            tiles: Vec::new(),
        }
    }
}

/// What a character of a [`TileLight`]'s map gives off, and how much light it takes.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct TileShine {
    /// The character. A string of another length matches no tile.
    pub symbol: String,
    /// The light it gives off, linear RGB: 1 is as bright as the sky, reaching as far.
    #[reflect(color, min = 0.0)]
    pub emission: Vec3,
    /// Light lost entering it, on top of the map's `falloff`. Above 0, it stops the sky's light.
    #[reflect(min = 0.0)]
    pub opacity: f32,
}

impl Default for TileShine {
    fn default() -> Self {
        Self {
            symbol: String::new(),
            emission: Vec3::ZERO,
            opacity: 0.0,
        }
    }
}

impl TileShine {
    /// `symbol`, giving off `emission` and taking `opacity`.
    pub fn new(symbol: char, emission: Vec3, opacity: f32) -> Self {
        Self {
            symbol: symbol.into(),
            emission,
            opacity,
        }
    }
}

/// A light its entity carries over the [`TileLight`] maps, such as a held torch or a lantern.
///
/// It gives off `color` times `radius` times the map's `falloff`, so its light reaches `radius`
/// tiles through open tiles, each channel as far as its share of `color`. It lights as if it stood
/// at the middles of the four tiles round it, blended by how near it is to each. So its light
/// moves with it smoothly, not a tile at a time. It's where the frame draws its entity.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct TileLamp {
    /// Linear RGB.
    #[reflect(color, min = 0.0, default = Vec3::new(1.0, 0.75, 0.45))]
    pub color: Vec3,
    /// Tiles its light reaches.
    #[reflect(min = 0.0, default = 8.0)]
    pub radius: f32,
}

impl Default for TileLamp {
    fn default() -> Self {
        Self {
            color: Vec3::new(1.0, 0.75, 0.45),
            radius: 8.0,
        }
    }
}
