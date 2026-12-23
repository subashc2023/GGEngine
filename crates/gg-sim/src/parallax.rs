//! Parallax: what an entity draws scrolls by a share of the view's movement, so far layers drift
//! slower than the world and near ones faster.

use gg_core::math::Vec2;

use crate::Component;

/// Draws an entity, and what it carries, shifted so it scrolls by `scroll` of the view's movement.
///
/// The view is the game's camera, or the viewpoint a layer sets. A `scroll` of 1 scrolls with the
/// world, 0 stays put on screen like a sky, and 0.5 drifts at half speed like far hills. Above 1
/// scrolls faster, like a foreground. Each axis scrolls apart, so a layer can scroll only across.
///
/// - The entity draws where it is while the view's center is on `anchor`. So a scene whose
///   layers anchor where its camera starts looks as placed until the camera moves.
/// - A `repeat` above 0 wraps that axis. The entity draws moved by whole repeats to stay within
///   half a repeat of the view's center. Two ways then cover the view endlessly:
///   - `fill` draws it again each repeat, so a picture a repeat wide is enough, such as a cell of
///     a sheet.
///   - A sprite a repeat wider than the view, whose texture tiles by the repeat ([`Sprite::rect`]
///     past 1, a repeating sampler), is a single draw. A sheet's cell can't: its gutter would show.
/// - Only drawing moves. Transforms, physics, hashes and snapshots are as without it. Picks find
///   the entity where it draws. Overlays (colliders, bounds) draw where it is.
/// - The nearest `Parallax` up the hierarchy shifts an entity. One under another shifts by its
///   own alone.
/// - An emitter's particles are born where it draws, and those in flight don't follow it.
/// - Without a camera or a set viewpoint, nothing shifts. The editor's own view shows layers as
///   the game's camera sees them.
///
/// [`Sprite::rect`]: crate::Sprite::rect
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct Parallax {
    /// The share of the view's movement it scrolls by, across then up.
    #[reflect(default = Vec2::splat(0.5))]
    pub scroll: Vec2,
    /// The distance it wraps by, across then up, in world units. 0 doesn't wrap.
    pub repeat: Vec2,
    /// Where in the world the view's center sees the entity where it is.
    pub anchor: Vec2,
    /// Whether it draws again each `repeat`, as far as the view reaches: its sprites, circles,
    /// texts and tile maps, and those it carries, within a repeat of it. A view that is tilted or
    /// in perspective draws it once, and any other at most 16 repeats each way.
    #[reflect(default = false, hashed_when_set)]
    pub fill: bool,
}

impl Default for Parallax {
    /// Half the view's movement from the world's origin, without wrapping.
    fn default() -> Self {
        Self {
            scroll: Vec2::splat(0.5),
            repeat: Vec2::ZERO,
            anchor: Vec2::ZERO,
            fill: false,
        }
    }
}
