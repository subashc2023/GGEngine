//! Shadows: a directional light's cascades of shadow maps, fitted to the view and steadied against
//! its moves, and their GPU form.
//!
//! The view's depth, from its near plane to the shadows' reach, splits into [`CASCADES`] slices.
//! The nearest slice is the shortest. The split follows the practical split scheme (Zhang, Sun, Xu
//! and Lo, "Parallel-Split Shadow Maps on Programmable GPUs", GPU Gems 3, ch. 10).
//!
//! Each cascade shadows the light-space box round the smallest sphere holding its slice, like in
//! Valient's stable cascades ("Stable Rendering of Cascaded Shadow Maps", ShaderX6). The sphere's
//! size depends only on the projection, not on the view's heading. Its center moves in whole texels
//! in the light's space. So texels stay put in the world as the view moves, and edges don't
//! shimmer. Casters between the light and a box's near plane still cast, with their depth clamped
//! there.
//!
//! One more map takes over past the cascades, to [`PAST`] times as far, on texels as much wider. It
//! holds only what holds still and is large enough for them, so far streets and hillsides are shaded
//! at the cost of a map drawn once, and of its tiles as the view crosses them. It's fitted, kept and
//! drawn as a cascade's map is. A view that ends within the cascades' reach neither draws nor reads
//! it.
//!
//! Each map's slice starts a [`BORDER`] before the end of the one before, where both hold the view,
//! and the shader takes a share of each (`shadowed` in `shaders/shading.slang`).
//!
//! A cascade's map holds a box a tile wider than its sphere, which starts on a tile's edge
//! ([`TILES`]). So the map's box moves a whole tile at a time, once its sphere has moved a tile's
//! width, and a kept map takes new texels only then.
//!
//! A box holds much the view doesn't see: past the shadows' reach, beside the view, behind it. So a
//! cascade draws only casters whose shadows can fall on what the view sees within the reach. Those
//! casters are inside the outline of that part of the view, seen from the light, grown by
//! [`MARGIN`] texels, or by [`SOFT_MARGIN`] for a light of a size, whose penumbrae's filter reaches
//! farther.
//!
//! The maps last from frame to frame, and a frame draws only the tiles of each that the view needs
//! and the map doesn't hold. What moves is drawn over a copy of them, in maps of its own. [`cache`]
//! says which tiles a frame draws and copies.
//!
//! Glass casts what it lets through, colored, into maps of their own: one per cascade, half its
//! shadow map's texels each way, drawn afresh each frame that glass casts, after the shadow maps.
//! Each texel sums the optical depth of the glass nearer the light than what its shadow map holds
//! there, and keeps the nearest glass's depth (`passing_main` in `shaders/model.slang`). A point
//! behind that glass takes the light it lets through (`passed_through` in
//! `shaders/shading.slang`).

use std::mem::offset_of;
use std::sync::Arc;

use bytemuck::NoUninit;
use gg_core::Result;
use gg_core::math::camera::rh::view;
use gg_core::math::{Mat4, Vec2, Vec3, Vec4, libm};
use gg_gpu::{DepthImage, Device, Target};

use crate::{Projection, Viewpoint};

mod cache;

pub(crate) use cache::{
    Cache, Copy, Moved, Moving, Piece, Redraw, Step, TILES, Tiles, bounds, copies, pieces, rects,
};

/// Cascades per light, each its own shadow map.
pub(crate) const CASCADES: usize = 4;

/// Shadow maps of what holds still per light: the cascades', nearest first, then the one past their
/// reach. `MAPS` in `shaders/mesh.slang`.
pub(crate) const MAPS: usize = CASCADES + 1;

/// The most sides of the view's outline seen from the light. A hexahedron's outline has at most 6.
pub(crate) const OUTLINE: usize = 6;

/// How finely the light that casts shadows casts them.
///
/// Most of shadows' cost is drawing what casts them, once for each of the five maps that it's in:
/// four cascades', and one past their reach, of what holds still and is large. So `Low` leaves out
/// what's too small to see cast, and the maps' size matters mostly to their memory. Every quality
/// reaches as far as the light says
/// ([`RenderLight::shadow_distance`](crate::RenderLight::shadow_distance)),
/// because a camera far from what it shows would lose all its shadows with the reach.
///
/// The memory given is the five maps of what holds still. Once something that casts moves, four
/// more maps hold the cascades' with it drawn over. A frame that draws part of a map takes a map's
/// worth more, for the scratch map it draws into.
///
/// Point and spot lights that cast take four maps' worth, for tiles of their own in one atlas, twice
/// that once something moves in their light, and a quarter more in frames that draw tiles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShadowQuality {
    /// In maps of 1,024 texels a side, which take 20 MiB. What reaches fewer than 4 of a map's
    /// texels from its middle casts no shadow there, such as a bottle far off.
    Low,
    /// In maps of 2,048 texels a side, which take 80 MiB.
    #[default]
    High,
    /// In maps of 4,096 texels a side, so edges are twice as sharp. They take 320 MiB.
    VeryHigh,
}

impl ShadowQuality {
    /// Each map's texels across and down.
    fn map_size(self) -> u32 {
        match self {
            Self::Low => 1024,
            Self::High => 2048,
            Self::VeryHigh => 4096,
        }
    }

    /// The least radius of what casts, in a map's texels. 0 for all.
    fn least(self) -> f32 {
        match self {
            Self::Low => LEAST,
            Self::High | Self::VeryHigh => 0.0,
        }
    }
}

/// [`ShadowQuality::least`] of `Low`. The filter, 3 texels each way, already fades what's smaller.
const LEAST: f32 = 4.0;

/// How far a map's depths sit behind their casters, in multiples of the caster's depth slope per
/// texel, as [`GraphicsDesc::depth_bias`] says. A texel of slope beyond the receivers' normal
/// offset covers surfaces that curve between interpolated normals. At a quarter of it, a floor under
/// a wide spot shades itself.
///
/// [`GraphicsDesc::depth_bias`]: gg_gpu::GraphicsDesc::depth_bias
pub(crate) const DEPTH_BIAS: f32 = 1.0;

/// The practical split scheme's lambda: the logarithmic share of each split, the rest uniform. A
/// fully logarithmic split gives each slice the same texels per pixel, but its nearest slices are
/// so short that the far ones run out of texels.
const LOGARITHMIC: f32 = 0.75;

/// The texels inside its sphere's sides where each cascade keeps the points it shadows.
///
/// These texels grow the cascade's sphere. They're the filter's reach, 3, the normal offset, at
/// most 3, and 2 to spare. Equals `MARGIN` in `shaders/shading.slang`.
const MARGIN: f32 = 8.0;

/// [`MARGIN`] for a light of a size: its penumbrae's filter reaches 32 texels, `SUN_REACH` in
/// `shaders/shading.slang`, which has this too. A cascade's texels are 3% wider for it.
const SOFT_MARGIN: f32 = 40.0;

/// The last share of each map's way ahead of the view, where its shadows give way to the next
/// map's, or past the last to none. So a map holds that much before its slice too. Equals `BORDER`
/// in `shaders/shading.slang`.
const BORDER: f32 = 0.1;

/// How many times as far as the cascades the map past them reaches. Its texels are then about 10
/// times the last cascade's: 0.7 units, for a reach of 100 and a view of 36 degrees.
const PAST: f32 = 10.0;

/// The least radius of what casts past the cascades' reach, in that map's texels. The filter fades
/// what's smaller to a smudge.
const PAST_LEAST: f32 = 2.0;

/// The brightest shadow caster among `lights`: its index, its unit direction and its shadow
/// distance.
///
/// The first among equals wins. A caster is directional, has some light, shines some way, and has a
/// finite, positive shadow distance.
#[cfg(test)]
pub(crate) fn caster(lights: &[crate::RenderLight]) -> Option<(usize, Vec3, f32)> {
    crate::light::LightSummary::scan(lights).shadow_caster
}

/// The maps' names, nearest first: what a frame's image list and captures call each map that the
/// view reads.
pub(crate) const NAMES: [&str; MAPS] = [
    "shadow cascade 0",
    "shadow cascade 1",
    "shadow cascade 2",
    "shadow cascade 3",
    "shadow past cascades",
];

/// The moving maps' names in the GPU's memory, nearest cascade first.
const MOVING_NAMES: [&str; CASCADES] = [
    "shadow cascade 0 moving",
    "shadow cascade 1 moving",
    "shadow cascade 2 moving",
    "shadow cascade 3 moving",
];

/// The name of the map that a frame draws the tiles it copies into its still maps in.
pub(crate) const SCRATCH: &str = "shadow scratch";

/// The names of the cascades' maps of what glass lets through, nearest cascade first.
pub(crate) const PASSING_NAMES: [&str; CASCADES] = [
    "shadow cascade 0 passing",
    "shadow cascade 1 passing",
    "shadow cascade 2 passing",
    "shadow cascade 3 passing",
];

/// A renderer's shadow maps, kept from frame to frame, and what they hold.
#[derive(Default)]
pub(crate) struct Maps {
    /// The still maps, nearest first. `None` until a frame casts shadows, and once let go.
    active: Option<[DepthImage; MAPS]>,
    /// Replacement still maps staged before `Frames::begin`.
    staged: Option<[DepthImage; MAPS]>,
    /// The moving maps, likewise. `None` until a frame draws what moves over the still maps.
    moving: Option<[DepthImage; CASCADES]>,
    /// Replacement moving maps staged before `Frames::begin`.
    staged_moving: Option<[DepthImage; CASCADES]>,
    pub(crate) cache: Cache,
    /// What the last frame submitted with shadows did with each map.
    drawn: Option<[Step; MAPS]>,
}

/// What a frame drew of a shadow map of what holds still, which a renderer keeps from frame to frame
/// ([`Renderer::shadows_drawn`](crate::Renderer::shadows_drawn)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShadowDrawn {
    /// Nothing: the map held all the view's shadows are read from.
    Held,
    /// The whole map, as a frame with nothing kept draws it: what casts on what the view sees,
    /// moving or still.
    Afresh,
    /// The whole map, to keep: this many of its 1,024 tiles, those the view's shadows are read
    /// from and those within a tile of them.
    Whole(u32),
    /// This many tiles, where the view came to see past what the map held, or what holds still
    /// came or went, and those within a tile of them that the map lacked.
    Part(u32),
}

/// What a frame did with a cascade's shadow map of what moves
/// ([`Renderer::shadows_moved`](crate::Renderer::shadows_moved)): the map of what holds still,
/// with what moves drawn over it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShadowMoved {
    /// The tiles it copied from the map of what holds still: those that map drew, and those under
    /// what moved.
    pub copied: u32,
    /// The tiles among them it drew what moves over.
    pub drawn: u32,
}

/// How many tiles `tiles` has.
fn count(tiles: &Tiles) -> u32 {
    tiles.iter().map(|row| row.count_ones()).sum()
}

impl Maps {
    /// Stages new still maps at `size` if none exist or their size differs, keeping `active`,
    /// `moving`, and `cache` intact until `Frames::begin` succeeds.
    ///
    /// Returns whether new still maps were staged (`fresh = true`), in which case the caller plans
    /// `cache.plan` with `moved = None` so every cascade draws afresh without mutating `cache.kept`.
    pub(crate) fn prepare(&mut self, device: &Arc<Device>, size: [u32; 2]) -> Result<bool> {
        self.staged = None;
        self.staged_moving = None;
        if (self.active.as_ref()).is_some_and(|images| images[0].size() == size) {
            return Ok(false);
        }
        self.staged = Some(made(device, NAMES, size)?);
        Ok(true)
    }

    /// Stages moving maps at the still maps' size unless matching moving maps already exist.
    ///
    /// # Panics
    ///
    /// - If no [`Maps::prepare`] made the still maps.
    pub(crate) fn prepare_moving(&mut self, device: &Arc<Device>) -> Result<()> {
        self.staged_moving = None;
        let size = self
            .staged
            .as_ref()
            .or(self.active.as_ref())
            .expect("the still maps are made first")[0]
            .size();
        if self.staged.is_none()
            && self
                .moving
                .as_ref()
                .is_some_and(|images| images[0].size() == size)
        {
            return Ok(());
        }
        self.staged_moving = Some(made(device, MOVING_NAMES, size)?);
        Ok(())
    }

    /// Promotes staged shadow maps into `active`/`moving` after `Frames::begin` succeeds.
    ///
    /// Leaves `cache.planned` intact so [`Maps::commit`] installs it after `frame.submit()`.
    pub(crate) fn commit_staged(&mut self) {
        if let Some(staged) = self.staged.take() {
            self.active = Some(staged);
            self.moving = self.staged_moving.take();
            self.drawn = None;
        } else if let Some(moving) = self.staged_moving.take() {
            self.moving = Some(moving);
        }
    }

    /// Drops staged shadow maps without disturbing `active`, `moving`, or `cache`.
    pub(crate) fn rollback(&mut self) {
        self.staged = None;
        self.staged_moving = None;
    }

    /// Lets the maps go, with what they hold.
    pub(crate) fn release(&mut self) {
        (self.active, self.staged, self.moving, self.staged_moving) = (None, None, None, None);
        self.cache.forget();
        self.drawn = None;
    }

    /// Notes that a frame that did `steps` with the maps was submitted: the maps hold what it
    /// planned.
    pub(crate) fn commit(&mut self, steps: [Step; MAPS]) {
        self.cache.commit();
        self.drawn = Some(steps);
    }

    /// What the last frame submitted with shadows drew of each still map, nearest first. `None`
    /// before any, and once the maps are let go.
    pub(crate) fn drawn(&self) -> Option<[ShadowDrawn; MAPS]> {
        Some(self.drawn?.map(|step| match step.still {
            Redraw::Hold => ShadowDrawn::Held,
            Redraw::Fresh => ShadowDrawn::Afresh,
            Redraw::Whole(tiles) => ShadowDrawn::Whole(count(&tiles)),
            Redraw::Part(tiles) => ShadowDrawn::Part(count(&tiles)),
        }))
    }

    /// What that frame did with each moving map, nearest cascade first: `None` for a cascade whose
    /// shadows it read from its still map.
    pub(crate) fn moved(&self) -> Option<[Option<ShadowMoved>; CASCADES]> {
        let steps = self.drawn?;
        Some(std::array::from_fn(|i| {
            let Moving { copied, drawn } = steps[i].moving?;
            Some(ShadowMoved {
                copied: count(&copied),
                drawn: count(&drawn),
            })
        }))
    }

    /// The still maps as a frame's targets, nearest first, then the moving maps if `moving`.
    ///
    /// # Panics
    ///
    /// - If no [`Maps::prepare`] made the still maps, or no [`Maps::prepare_moving`] the moving
    ///   maps asked for.
    pub(crate) fn targets(
        &mut self,
        moving: bool,
    ) -> ([Target<'_>; MAPS], Option<[Target<'_>; CASCADES]>) {
        let images = self
            .staged
            .as_mut()
            .or(self.active.as_mut())
            .expect("a frame binding the shadow maps prepared them");
        let moving = moving.then(|| {
            self.staged_moving
                .as_mut()
                .or(self.moving.as_mut())
                .expect("a frame binding the moving shadow maps prepared them")
        });
        (
            images.each_mut().map(Target::Depth),
            moving.map(|maps| maps.each_mut().map(Target::Depth)),
        )
    }
}

/// A map of each of `names`, `size` texels each.
fn made<const N: usize>(
    device: &Arc<Device>,
    names: [&str; N],
    size: [u32; 2],
) -> Result<[DepthImage; N]> {
    let maps: Vec<_> = (names.into_iter())
        .map(|name| DepthImage::new(device, name, size))
        .collect::<Result<_>>()?;
    Ok(maps
        .try_into()
        .unwrap_or_else(|_| unreachable!("a map a name")))
}

/// A light's shadow cascades, fitted to the view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Cascades {
    /// The light's index as shaders read the lights.
    light: u32,
    /// Turns only with the light. Its -Z is the way the light shines.
    light_from_world: Mat4,
    /// How many of the [`MAPS`] the view reads: all, or only the cascades' where it ends within
    /// their reach.
    maps: usize,
    /// Each map's sphere, nearest first: its center in the light's space, X and Y in whole
    /// texels, and its radius. The map shadows the points in the box round it, which spans a
    /// tile fewer texels than the map ([`Cascades::span`]).
    spheres: [Vec4; MAPS],
    /// The first texel of the box each cascade's map holds, across and down, among the texels its
    /// sphere's center moves by. They tile the light's space's XY from its origin, across along X
    /// and down along -Y. The box starts a whole number of tiles in, at or before its sphere's
    /// first texel, so it holds the sphere.
    at: [[i64; 2]; MAPS],
    /// The texel of each cascade's box whose first corner its sphere's center is at, across and
    /// down: half the sphere's span in, and less than a tile more.
    middle: [[u32; 2]; MAPS],
    /// Where each cascade's box is in its map, and what its depth runs between.
    placed: [Place; MAPS],
    /// The sides of the outline of the view within the cascades' reach, and of what it sees from
    /// where they start to fade to the end of the map past them, in the light's space's XY: a
    /// point is inside where its dot product with XY, plus Z, is at least 0. XY is a unit normal.
    /// [`Vec3::Z`] for a side it lacks.
    outlines: [[Vec3; OUTLINE]; 2],
    /// A point's distance past the view's near side: its dot product with XYZ, plus W.
    view_depth: Vec4,
    /// That distance where each map's slice ends. The last cascade's is the shadows' reach.
    ends: [f32; MAPS],
    /// Each map's texels across and down.
    map_size: u32,
    /// The least radius of what casts, in texels.
    least: f32,
    /// The texels inside its sphere's sides each cascade keeps its points to: [`MARGIN`], or
    /// [`SOFT_MARGIN`].
    margin: f32,
}

/// Where a cascade's box is in its map, and the depths the map holds.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    /// The map's texel holding the box's first, across and down. The box goes on from there, round
    /// the map's edges.
    origin: [u32; 2],
    /// The light-space Z at depth 0 and at depth 1.
    depth: [f32; 2],
}

impl Place {
    /// The box round `sphere`, which fills its map from the map's first texel, with the depths a
    /// kept map holds: how a map is drawn afresh, or whole.
    fn first(sphere: Vec4) -> Self {
        Self {
            origin: [0; 2],
            depth: cache::depths(sphere),
        }
    }
}

impl Cascades {
    /// The cascades of a light that casts, fitted to `viewpoint` at `aspect` (width over height).
    /// `None` if the view sees nothing within the distance.
    ///
    /// The light is [`LightSummary::shadow_caster`](crate::light::LightSummary::shadow_caster)'s,
    /// given as its index as shaders read the lights, its unit direction and its shadow distance,
    /// and `sized` whether it has a size. Each cascade's box fills its map from the map's first
    /// texel until a [`Cache`] places it.
    pub(crate) fn fit(
        caster: (u32, Vec3, f32),
        sized: bool,
        viewpoint: &Viewpoint,
        aspect: f32,
        quality: ShadowQuality,
    ) -> Option<Self> {
        Self::fit_sized(
            caster,
            viewpoint,
            aspect,
            quality.map_size(),
            quality.least(),
            if sized { SOFT_MARGIN } else { MARGIN },
        )
    }

    /// [`Cascades::fit`] for maps of `map_size` texels a side, [`TILES`] tiles of an even count
    /// each, leaving out casters of radius below `least` texels, and keeping points `margin`
    /// texels inside.
    fn fit_sized(
        (light, direction, distance): (u32, Vec3, f32),
        viewpoint: &Viewpoint,
        aspect: f32,
        map_size: u32,
        least: f32,
        margin: f32,
    ) -> Option<Self> {
        // Any up but one along the light.
        let up = if direction.y.abs() > 0.99 {
            Vec3::Z
        } else {
            Vec3::Y
        };
        let light_from_world = view::look_to_mat4(Vec3::ZERO, direction, up);
        // How far the view sees, and how far it reaches off its axis at a distance. The reach is in
        // proportion to the distance under perspective, and the same everywhere without.
        let diagonal = (1.0 + aspect * aspect).sqrt();
        if !(aspect > 0.0 && diagonal.is_finite()) {
            return None;
        }
        let (near, far, sees, across, logarithmic) = match viewpoint.projection {
            Projection::Perspective { fov, near } => {
                if !(near > 0.0 && near.is_finite() && fov > 0.0 && fov < std::f32::consts::PI) {
                    return None;
                }
                let tan = libm::tanf(fov / 2.0) * diagonal;
                if !(tan > 0.0 && tan.is_finite()) {
                    return None;
                }
                let sees = f32::INFINITY;
                (near, distance, sees, Across::Perspective(tan), LOGARITHMIC)
            }
            Projection::Orthographic { height, near, far } => {
                if !(near.is_finite() && far.is_finite()) {
                    return None;
                }
                let (near, far) = (near.min(far), near.max(far));
                let half = height / 2.0 * diagonal;
                if !(half > 0.0 && half.is_finite()) {
                    return None;
                }
                // Without perspective, every split gives each slice the same texels per pixel.
                (
                    near,
                    far.min(near + distance),
                    far,
                    Across::Orthographic(half),
                    0.0,
                )
            }
        };
        if !(far > near && far.is_finite()) {
            return None;
        }
        let splits = splits(near, far, logarithmic);
        let past = sees.min(near + PAST * (far - near));
        // What each map holds of the view's depth: its slice, and the end of the one before.
        let slices: [[f32; 2]; MAPS] = std::array::from_fn(|i| {
            let from = splits[i];
            let to = match i {
                CASCADES => past,
                _ if i + 1 == CASCADES => far,
                _ => splits[i + 1],
            };
            [from - if i == 0 { 0.0 } else { BORDER * (from - near) }, to]
        });
        let forward = viewpoint.rotation * Vec3::NEG_Z;
        let (right, up) = (viewpoint.rotation * Vec3::X, viewpoint.rotation * Vec3::Y);
        let eye = viewpoint.position.as_vec3();
        // The view's corners `from` and `to` ahead, seen from the light.
        let corners = |[from, to]: [f32; 2]| -> Option<[Vec2; 8]> {
            let corners = std::array::from_fn(|i| {
                let ahead = if i < 4 { from } else { to };
                let high = across.off_axis(ahead) / diagonal;
                let x = if i & 1 == 0 { -aspect } else { aspect };
                let y = if i & 2 == 0 { -1.0 } else { 1.0 };
                let corner = eye + forward * ahead + (right * x + up * y) * high;
                light_from_world.transform_point3(corner).truncate()
            });
            (corners.iter().all(|corner| corner.is_finite())).then_some(corners)
        };
        let tile = i64::from(map_size / TILES as u32);
        let span = map_size - map_size / TILES as u32;
        let half = i64::from(span / 2);
        // A slice's sphere, the first texel of its box and the texel of its center there.
        let fitted = |[from, to]: [f32; 2]| -> Option<(Vec4, [i64; 2], [u32; 2])> {
            let (center, radius) = across.sphere(from, to);
            // Grown so the slice keeps `margin` texels inside its sphere's sides.
            let radius = radius / (1.0 - 2.0 * margin / span as f32);
            let center = light_from_world.transform_point3(eye + forward * center);
            let texel = 2.0 * radius / span as f32;
            if !(texel > 0.0 && texel.is_finite()) {
                return None;
            }
            let texels = (center.truncate() / texel).round();
            let snapped = texels * texel;
            let scale = 1.0 / radius;
            let sphere = snapped.extend(center.z).extend(radius);
            if !(sphere.is_finite() && scale.is_finite() && (sphere.truncate() * scale).is_finite())
            {
                return None;
            }
            // The sphere starts half its span before its center, and its rows run down from its
            // top. The box starts on the tile's edge at or before that.
            let first = [texels.x as i64 - half, -(texels.y as i64) - half];
            let at = first.map(|first| first.div_euclid(tile) * tile);
            let middle = [0, 1].map(|axis| (first[axis] - at[axis] + half) as u32);
            Some((sphere, at, middle))
        };
        let within = outline(corners([near, far])?);
        let mut boxes = [(Vec4::ZERO, [0; 2], [0; 2]); MAPS];
        for (placed, &slice) in boxes.iter_mut().zip(&slices).take(CASCADES) {
            *placed = fitted(slice)?;
        }
        // None past the cascades where the view ends within their reach, or as far as no map can.
        let farther = (past > far && past.is_finite())
            .then(|| {
                Some((
                    fitted(slices[CASCADES])?,
                    outline(corners(slices[CASCADES])?),
                ))
            })
            .flatten();
        let (last, beyond) = farther.unwrap_or((boxes[CASCADES - 1], within));
        boxes[CASCADES] = last;
        let spheres = boxes.map(|(sphere, _, _)| sphere);
        let view_depth = forward.extend(-forward.dot(eye) - near);
        let maps = if farther.is_some() { MAPS } else { CASCADES };
        let ends = std::array::from_fn(|i| slices[i.min(maps - 1)][1] - near);
        if !(view_depth.is_finite() && light_from_world.is_finite()) {
            return None;
        }
        Some(Self {
            light,
            light_from_world,
            maps,
            spheres,
            at: boxes.map(|(_, at, _)| at),
            middle: boxes.map(|(_, _, middle)| middle),
            placed: spheres.map(Place::first),
            outlines: [within, beyond],
            view_depth,
            ends,
            map_size,
            least,
            margin,
        })
    }

    /// Each map's size in texels.
    pub(crate) fn map_size(&self) -> [u32; 2] {
        [self.map_size; 2]
    }

    /// The names of the maps the view reads.
    pub(crate) fn names(&self) -> &'static [&'static str] {
        &NAMES[..self.maps]
    }

    /// The least radius of what casts in map `i`, in its texels: what's smaller is left out of it.
    pub(crate) fn least(&self, i: usize) -> f32 {
        if i < CASCADES {
            self.least
        } else {
            self.least.max(PAST_LEAST)
        }
    }

    /// The outline of what the view reads map `i` for ([`Cascades::outlines`]).
    fn outline(&self, i: usize) -> &[Vec3; OUTLINE] {
        &self.outlines[usize::from(i >= CASCADES)]
    }

    /// Texels across a cascade's sphere: a tile fewer than across its map. `SPAN` in
    /// `shaders/shading.slang` is its share of the map.
    fn span(&self) -> u32 {
        self.map_size - self.map_size / TILES as u32
    }

    /// The side of a texel of cascade `i`'s map, in the world's units.
    fn texel(&self, i: usize) -> f32 {
        2.0 * self.spheres[i].w / self.span() as f32
    }

    /// The light-space X of the left side of cascade `i`'s box, and the Y of its top.
    fn corner(&self, i: usize) -> Vec2 {
        let (sphere, texel) = (self.spheres[i], self.texel(i));
        let [across, down] = self.middle[i].map(|middle| middle as f32 * texel);
        Vec2::new(sphere.x - across, sphere.y + down)
    }

    /// The world to Vulkan clip space matrix cascade `i` is drawn with.
    ///
    /// It maps the box the cascade's map holds, seen from the light, onto clip space, whose first
    /// pixel is the box's first texel. Depth runs from 1 at the light's side to 0 at the far side,
    /// like the renderer's cameras project, between the depths the cascade's map keeps ([`Cache`]).
    pub(crate) fn clip_from_world(&self, i: usize) -> Mat4 {
        let sphere = self.spheres[i];
        let (center, size) = (sphere.truncate(), self.map_size as f32);
        // A light-space point `p` is `(p - center) / texel` texels from the sphere's center, to the
        // right and up. The center is at the box's texel `middle`, and clip space runs from -1 to
        // 1 over the box's texels, its Y down.
        let scale = 2.0 / (size * self.texel(i));
        let [x, y] = self.middle[i].map(|middle| 2.0 * middle as f32 / size - 1.0);
        let [far, near] = self.placed[i].depth;
        let depth = 1.0 / (near - far);
        let into_box = Mat4::from_cols(
            Vec4::new(scale, 0.0, 0.0, 0.0),
            Vec4::new(0.0, -scale, 0.0, 0.0),
            Vec4::new(0.0, 0.0, depth, 0.0),
            Vec4::new(
                x - center.x * scale,
                y + center.y * scale,
                -far * depth,
                1.0,
            ),
        );
        into_box * self.light_from_world
    }

    /// The world planes that cascade `i`'s casters reach inside, besides its box's.
    ///
    /// They're the sides of the view's outline, along the light, grown by the margin of the
    /// cascade's texels. A point is inside where its dot product with XYZ, plus W, is at least 0.
    /// [`Vec4::W`] holds all points.
    pub(crate) fn casters(&self, i: usize) -> [Vec4; OUTLINE] {
        let grow = self.margin * self.texel(i);
        let (x, y) = (self.light_from_world.row(0), self.light_from_world.row(1));
        self.outline(i).map(|side| {
            if side == Vec3::Z {
                Vec4::W
            } else {
                x * side.x + y * side.y + Vec4::W * (side.z + grow)
            }
        })
    }

    /// The tiles of cascade `i`'s map within `beside` texels of where the view's shadows are read
    /// from, with the box's first texel at the map's texel `origin`, a tile's first.
    ///
    /// The shadows are read from the box's texels that reach inside the view's outline, grown as
    /// [`Cascades::casters`] grows it.
    fn needed(&self, i: usize, origin: [u32; 2], beside: u32) -> Tiles {
        let tile = self.map_size / TILES as u32;
        debug_assert!(
            origin.iter().all(|origin| origin % tile == 0),
            "a box starts on a tile's edge of its map, not at {origin:?}"
        );
        let stretch = |k: u32| [k * tile, (k + 1) * tile];
        let mut tiles = [0; TILES];
        for down in 0..TILES as u32 {
            let rows = stretch(down);
            if self.outside(i, [0, self.map_size], rows, beside) {
                continue;
            }
            // The outline is convex, so a row's tiles inside it are one stretch: those from the
            // first to the last that isn't outside.
            let inside = |&across: &u32| !self.outside(i, stretch(across), rows, beside);
            let mut columns = 0..TILES as u32;
            let Some(first) = columns.find(inside) else {
                continue;
            };
            let last = columns.rfind(inside).unwrap_or(first);
            let bits = u32::MAX >> (TILES as u32 - 1 - (last - first)) << first;
            let row = (down + origin[1] / tile) % TILES as u32;
            tiles[row as usize] |= bits.rotate_left(origin[0] / tile);
        }
        tiles
    }

    /// Whether the texels of cascade `i`'s box in `columns` and `rows`, each from its first to
    /// past its last, are wholly more than `beside` texels outside the view's outline, grown as
    /// [`Cascades::casters`] grows it and a texel more against rounding.
    fn outside(&self, i: usize, columns: [u32; 2], rows: [u32; 2], beside: u32) -> bool {
        let texel = self.texel(i);
        let grow = (self.margin + 1.0 + beside as f32) * texel;
        let corner = self.corner(i);
        let (left, top) = (corner.x, corner.y);
        let [x0, x1] = columns.map(|column| left + column as f32 * texel);
        let [y1, y0] = rows.map(|row| top - row as f32 * texel);
        let center = Vec2::new(x0 + x1, y0 + y1) / 2.0;
        let half = Vec2::new(x1 - x0, y1 - y0) / 2.0;
        self.outline(i).iter().any(|side| {
            let normal = side.truncate();
            normal.dot(center) + side.z + grow + normal.abs().dot(half) < 0.0
        })
    }

    /// The tiles of cascade `i`'s map over which the world sphere `caster` (center and radius)
    /// casts, with the box's first texel at the map's texel `origin`: the first and the last,
    /// across then down. The last counts on past the map's edge where the box goes round it.
    ///
    /// `None` if it casts outside the box, or wholly past `far`, the light-space Z where the
    /// map's depth ends. A sphere that isn't finite casts over every tile.
    fn tiles_under(
        &self,
        i: usize,
        origin: [u32; 2],
        far: f32,
        caster: Vec4,
    ) -> Option<[[u32; 2]; 2]> {
        let size = self.map_size as f32;
        let (texel, corner) = (self.texel(i), self.corner(i));
        let center = self.light_from_world.transform_point3(caster.truncate());
        // In the box's texels, across and down, a texel more each way against rounding.
        let at = Vec2::new(center.x - corner.x, corner.y - center.y) / texel;
        let radius = caster.w / texel + 1.0;
        if !(at.is_finite() && radius.is_finite() && center.z.is_finite()) {
            return Some([[0; 2], [2 * TILES as u32 - 1; 2]]);
        }
        let (least, most) = (at - radius, at + radius);
        let misses = most.cmplt(Vec2::ZERO).any() || least.cmpge(Vec2::splat(size)).any();
        if misses || center.z + caster.w < far {
            return None;
        }
        let tile = self.map_size / TILES as u32;
        let first = least.max(Vec2::ZERO);
        let last = most.min(Vec2::splat(size - 1.0));
        let tiles = |texels: Vec2| {
            [
                (texels.x as u32 + origin[0]) / tile,
                (texels.y as u32 + origin[1]) / tile,
            ]
        };
        Some([tiles(first), tiles(last)])
    }

    /// Where each cascade's box is in its map, as shaders take it: `Frame::shadow_places` in
    /// `shaders/mesh.slang`.
    ///
    /// X and Y are the map's U and V at the sphere's center. A point's are those plus its radii
    /// from the center, right and down, times half the sphere's share of the map, and they wrap
    /// round the map. A point `z` radii toward the light from the center is at depth `z` times Z,
    /// plus W.
    pub(crate) fn places(&self) -> [Vec4; MAPS] {
        let size = self.map_size as f32;
        std::array::from_fn(|i| {
            let Place { origin, depth } = self.placed[i];
            let (sphere, middle) = (self.spheres[i], self.middle[i]);
            let [far, near] = depth;
            let depth = 1.0 / (near - far);
            Vec4::new(
                (middle[0] + origin[0]) as f32 / size,
                (middle[1] + origin[1]) as f32 / size,
                sphere.w * depth,
                (sphere.z - far) * depth,
            )
        })
    }

    /// The map's texel holding the first texel of cascade `i`'s box, across and down.
    pub(crate) fn origin(&self, i: usize) -> [u32; 2] {
        self.placed[i].origin
    }

    /// The texels across and down each cascade's map of what glass lets through: half its shadow
    /// map's, as `passed_through` in `shaders/shading.slang` takes them.
    pub(crate) fn passing_size(&self) -> [u32; 2] {
        [self.map_size / 2; 2]
    }

    /// The world to Vulkan clip space matrix cascade `i`'s map of what glass lets through is drawn
    /// with: [`Cascades::clip_from_world`]'s, its depth a constant 1/2. So no glass nearer the
    /// light than the box, or past it, is cut off, without a depth to clamp. `passing_main` in
    /// `shaders/model.slang` finds each point's depth from where it is.
    pub(crate) fn passing_clip(&self, i: usize) -> Mat4 {
        let mut clip = self.clip_from_world(i);
        // Row 2, of a matrix glam keeps by columns: depth 1/2 wherever a point is.
        (clip.x_axis.z, clip.y_axis.z, clip.z_axis.z, clip.w_axis.z) = (0.0, 0.0, 0.0, 0.5);
        clip
    }

    /// The world to Vulkan clip space matrix of the box round all the cascades' boxes, seen from
    /// the light, and its size in the nearest cascade's texels: where the culling keeps what glass
    /// casts into the cascades' maps of what it lets through. Depth runs as in
    /// [`Cascades::clip_from_world`].
    pub(crate) fn passing_box(&self) -> (Mat4, [u32; 2]) {
        let size = self.map_size as f32;
        let (mut least, mut most) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
        for i in 0..CASCADES {
            let (corner, side) = (self.corner(i), size * self.texel(i));
            let [far, near] = self.placed[i].depth;
            least = least.min(Vec3::new(corner.x, corner.y - side, far));
            most = most.max(Vec3::new(corner.x + side, corner.y, near));
        }
        let extent = most - least;
        let into_box = Mat4::from_cols(
            Vec4::new(2.0 / extent.x, 0.0, 0.0, 0.0),
            Vec4::new(0.0, -2.0 / extent.y, 0.0, 0.0),
            Vec4::new(0.0, 0.0, 1.0 / extent.z, 0.0),
            Vec4::new(
                -1.0 - 2.0 * least.x / extent.x,
                1.0 + 2.0 * least.y / extent.y,
                -least.z / extent.z,
                1.0,
            ),
        );
        let texels = (extent.truncate() / self.texel(0)).ceil();
        let texels = [texels.x, texels.y].map(|side| (side as u32).max(1));
        (into_box * self.light_from_world, texels)
    }

    /// The shadows' GPU form, with the maps at slots `maps` of the bindless set, and the maps of
    /// what glass lets through at `passing`, if glass casts.
    pub(crate) fn data(&self, maps: [u32; MAPS], passing: Option<[u32; CASCADES]>) -> ShadowData {
        let size = self.map_size as f32;
        let at = |i: usize| self.middle[i].map(|middle| middle as f32 / size);
        let pair = |i: usize| {
            let ([u0, v0], [u1, v1]) = (at(i), at(i + 1));
            Vec4::new(u0, v0, u1, v1)
        };
        ShadowData {
            light_from_world: self.light_from_world,
            cascades: std::array::from_fn(|i| {
                if i < self.maps {
                    let sphere = self.spheres[i];
                    sphere.truncate().extend(1.0 / sphere.w)
                } else {
                    Vec4::new(f32::MAX, 0.0, 0.0, 1.0)
                }
            }),
            view_depth: self.view_depth,
            passing_at: [pair(0), pair(2)],
            maps,
            light: self.light,
            ends: self.ends,
            map_size: size,
            passing: passing.unwrap_or([NO_PASSING; CASCADES]),
        }
    }
}

/// The cascades' split distances from `near` to `far`. Each is a `logarithmic` blend of the same
/// ratio from the one before and the same distance from it.
fn splits(near: f32, far: f32, logarithmic: f32) -> [f32; CASCADES + 1] {
    std::array::from_fn(|i| {
        let t = i as f32 / CASCADES as f32;
        let uniform = near + (far - near) * t;
        if logarithmic == 0.0 {
            return uniform;
        }
        let log = near * libm::powf(far / near, t);
        logarithmic * log + (1.0 - logarithmic) * uniform
    })
}

/// The sides of `points`' convex hull, like [`Cascades::outline`] has them, by Andrew's monotone
/// chain. Sides past [`OUTLINE`] are left out, so the outline holds more.
fn outline(mut points: [Vec2; 8]) -> [Vec3; OUTLINE] {
    points.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
    // Turning left from `o` to `a` to `b`.
    let left = |o: Vec2, a: Vec2, b: Vec2| (a - o).perp_dot(b - o) > 0.0;
    let mut hull = [Vec2::ZERO; 16];
    let mut len = 0;
    // Adds `p` to the chain past `hull[..start]`, dropping points it doesn't turn left at.
    let mut add = |p: Vec2, start: usize, len: &mut usize| {
        while *len >= start + 2 && !left(hull[*len - 2], hull[*len - 1], p) {
            *len -= 1;
        }
        hull[*len] = p;
        *len += 1;
    };
    // The lower chain left to right, then the upper chain right to left from the lower's end. Both
    // run anticlockwise.
    for &p in &points {
        add(p, 0, &mut len);
    }
    let lower = len - 1;
    for &p in points.iter().rev().skip(1) {
        add(p, lower, &mut len);
    }
    // The upper chain ends where the lower began.
    let hull = &hull[..len - 1];
    let mut sides = [Vec3::Z; OUTLINE];
    let edges = (0..hull.len()).map(|i| (hull[i], hull[(i + 1) % hull.len()]));
    // Anticlockwise, the inside is to each side's left.
    let normals = edges.filter_map(|(a, b)| Some(((b - a).perp().try_normalize()?, a)));
    for (side, (normal, a)) in sides.iter_mut().zip(normals) {
        *side = normal.extend(-normal.dot(a));
    }
    sides
}

/// How far the view reaches off its axis, to its corners, at a distance ahead.
#[derive(Clone, Copy)]
enum Across {
    /// This share of the distance.
    Perspective(f32),
    /// This much at any distance.
    Orthographic(f32),
}

impl Across {
    /// How far off its axis the view reaches to a corner, `ahead` of it.
    fn off_axis(self, ahead: f32) -> f32 {
        match self {
            Self::Perspective(tan) => ahead * tan,
            Self::Orthographic(half) => half,
        }
    }

    /// The smallest sphere holding the view's slice from `from` to `to` ahead: its center's
    /// distance ahead on the axis, and its radius.
    ///
    /// The slice's corners are `from` or `to` ahead, and `a` or `b` off the axis. A sphere centered
    /// `c` ahead holds the near ones within `(c - from)² + a²` and the far ones within `(to - c)² +
    /// b²`. These are equal at `c = (from + to) / 2 + (b² - a²) / (2 (to - from))`, where the
    /// sphere is smallest. If that's past the slice's end, the center is the end, where only the
    /// far corners reach it.
    fn sphere(self, from: f32, to: f32) -> (f32, f32) {
        let (a, b) = (self.off_axis(from), self.off_axis(to));
        if to <= from {
            return (from, a.max(b));
        }
        let center = (from + to) / 2.0 + (b * b - a * a) / (2.0 * (to - from));
        if center.is_nan() {
            return (from, f32::INFINITY);
        }
        let center = center.clamp(from, to);
        let (ahead, behind) = (center - from, to - center);
        let near = ahead * ahead + a * a;
        let far = behind * behind + b * b;
        (center, near.max(far).sqrt())
    }
}

/// `Shadows` in `shaders/mesh.slang`, field for field. Fields shared with [`Cascades`] mean the
/// same.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, NoUninit)]
pub(crate) struct ShadowData {
    light_from_world: Mat4,
    /// Each cascade's light-space center and 1 over its radius, nearest first. A point `p` is at
    /// `(p - center) / radius` in its box, -1 to 1 each way. A map the view doesn't read is centered
    /// as far off as floats go, so it holds no point.
    cascades: [Vec4; MAPS],
    view_depth: Vec4,
    /// The U and V of each of [`ShadowData::passing`]'s maps at its cascade's sphere's center: two
    /// cascades to a vector. A map holds its cascade's box from its first texel.
    passing_at: [Vec4; 2],
    /// Each map's slot in the bindless set.
    maps: [u32; MAPS],
    /// Like [`Cascades::light`]. `u32::MAX` for none.
    light: u32,
    ends: [f32; MAPS],
    /// Each map's texels across and down.
    map_size: f32,
    /// Each cascade's map of what glass lets through, in the bindless set. [`NO_PASSING`] where
    /// glass doesn't cast.
    passing: [u32; CASCADES],
}

const _: () = {
    assert!(size_of::<ShadowData>() == 256);
    assert!(offset_of!(ShadowData, light_from_world) == 0);
    assert!(offset_of!(ShadowData, cascades) == 64);
    assert!(offset_of!(ShadowData, view_depth) == 144);
    assert!(offset_of!(ShadowData, passing_at) == 160);
    assert!(offset_of!(ShadowData, maps) == 192);
    assert!(offset_of!(ShadowData, light) == 212);
    assert!(offset_of!(ShadowData, ends) == 216);
    assert!(offset_of!(ShadowData, map_size) == 236);
    assert!(offset_of!(ShadowData, passing) == 240);
};

/// [`ShadowData::passing`] where glass doesn't cast: `NO_PASSING` in `shaders/shading.slang`.
const NO_PASSING: u32 = u32::MAX;

impl Default for ShadowData {
    /// No light's shadows.
    fn default() -> Self {
        Self {
            light_from_world: Mat4::IDENTITY,
            cascades: [Vec4::ZERO; MAPS],
            view_depth: Vec4::ZERO,
            passing_at: [Vec4::ZERO; 2],
            maps: [0; MAPS],
            light: u32::MAX,
            ends: [0.0; MAPS],
            map_size: 0.0,
            passing: [NO_PASSING; CASCADES],
        }
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::FRAC_PI_3;

    use gg_core::math::Quat;

    use super::*;
    use crate::{RenderLight, RenderLightKind};

    /// A directional light along `direction`, `brightness` times white, casting shadows to
    /// `distance`.
    fn sun(direction: Vec3, distance: Option<f32>, brightness: f32) -> RenderLight {
        RenderLight {
            kind: RenderLightKind::Directional,
            position: Vec3::ZERO,
            direction,
            color: Vec3::splat(brightness),
            range: None,
            shadow_distance: distance,
            size: 0.0,
        }
    }

    /// The cascades of [`caster`]'s light among `lights`, all of which shaders read, fitted to
    /// `viewpoint` at `aspect`.
    fn fitted(lights: &[RenderLight], viewpoint: &Viewpoint, aspect: f32) -> Option<Cascades> {
        let (i, direction, distance) = caster(lights)?;
        let light = crate::light::shader_index(lights, i);
        let caster = (light, direction, distance);
        Cascades::fit(caster, false, viewpoint, aspect, ShadowQuality::High)
    }

    /// Every quality reaches as far. Low ones' texels are twice as wide, and very high ones' half.
    #[test]
    fn qualities_trade_sharpness_for_cost() {
        let viewpoint = looking(Vec3::ZERO, Quat::IDENTITY);
        let fit = |quality| {
            let caster = (0, Vec3::NEG_Y, 80.0);
            Cascades::fit(caster, false, &viewpoint, 16.0 / 9.0, quality).expect("it sees them")
        };
        let [low, high, highest] = [
            ShadowQuality::Low,
            ShadowQuality::High,
            ShadowQuality::VeryHigh,
        ]
        .map(fit);
        let reaches = [&low, &high, &highest].map(|cascades| cascades.ends[CASCADES - 1]);
        assert_eq!(reaches, [80.0 - 0.1; 3]);
        let sizes = [&low, &high, &highest].map(|cascades| cascades.map_size());
        assert_eq!(sizes, [[1024; 2], [2048; 2], [4096; 2]]);
        let texel = |cascades: &Cascades, i: usize| cascades.texel(i);
        for i in 0..CASCADES {
            for (coarse, fine) in [(&low, &high), (&high, &highest)] {
                let finer = texel(coarse, i) / texel(fine, i);
                assert!((finer - 2.0).abs() < 0.04, "{finer}");
            }
        }
    }

    /// With perspective, seeing a third of a turn from bottom to top, from 0.1 ahead.
    fn looking(position: Vec3, rotation: Quat) -> Viewpoint {
        Viewpoint {
            position: position.as_dvec3(),
            rotation,
            projection: Projection::Perspective {
                fov: FRAC_PI_3,
                near: 0.1,
            },
        }
    }

    /// The first among equals casts. These don't: point lights, and directional lights without a
    /// distance, with a distance of 0 or infinity, shining no way, or of no light.
    #[test]
    fn the_brightest_directional_light_with_a_distance_casts() {
        let view = looking(Vec3::ZERO, Quat::IDENTITY);
        let down = Vec3::NEG_Y;
        let lights = [
            RenderLight {
                kind: RenderLightKind::Point,
                ..sun(down, Some(50.0), 9.0)
            },
            sun(down, None, 8.0),
            sun(down, Some(0.0), 7.0),
            sun(down, Some(f32::INFINITY), 7.0),
            sun(Vec3::ZERO, Some(50.0), 6.0),
            sun(down, Some(50.0), 1.0),
            sun(down, Some(50.0), 2.0),
            sun(down, Some(50.0), 2.0),
        ];
        let fit = |lights| fitted(lights, &view, 1.5).map(|cascades| cascades.light);
        assert_eq!(
            fit(&lights),
            Some(6),
            "past the brighter one that shines no way"
        );
        assert_eq!(fit(&lights[..5]), None);
        assert_eq!(fit(&[sun(down, Some(50.0), 0.0)]), None, "one of no light");
    }

    /// Every corner is inside its sphere's box by `MARGIN` texels, except the half texel the center
    /// snaps by. The sphere's size is the same wherever the view is and however it turns. The
    /// map's box starts on a tile's edge and holds the sphere's, and the matrix takes the center
    /// to its texel of the box.
    #[test]
    fn cascades_hold_their_slices_keep_their_size_and_stay_on_their_texels() {
        let lights = [sun(Vec3::new(0.3, -1.0, 0.2).normalize(), Some(80.0), 1.0)];
        let aspect = 16.0 / 9.0;
        let tan = libm::tanf(FRAC_PI_3 / 2.0);
        let splits = splits(0.1, 80.0, LOGARITHMIC);
        // Each from a tenth before the end of the one before, and one past them.
        let slices: [[f32; 2]; MAPS] = std::array::from_fn(|i| {
            let from = splits[i] - 0.1 * (splits[i] - 0.1);
            [from, splits.get(i + 1).copied().unwrap_or(799.0)]
        });
        let (size, tile) = (2048, 2048 / TILES as u32);
        let span = size - tile;
        let inside = 1.0 - 2.0 * (MARGIN - 0.5) / span as f32;
        let mut sizes = None;
        let turns = [
            Quat::IDENTITY,
            Quat::from_rotation_y(1.0) * Quat::from_rotation_x(-0.4),
            Quat::from_rotation_y(-2.5) * Quat::from_rotation_x(0.9) * Quat::from_rotation_z(0.3),
        ];
        for rotation in turns {
            for position in [
                Vec3::ZERO,
                Vec3::new(10.3, 2.0, -7.7),
                Vec3::new(-0.01, 0.0, 0.0),
            ] {
                let view = looking(position, rotation);
                let cascades = fitted(&lights, &view, aspect).expect("a light casts");
                assert_eq!(cascades.span(), span);
                let radii = cascades.spheres.map(|sphere| sphere.w);
                assert_eq!(
                    *sizes.get_or_insert(radii),
                    radii,
                    "{rotation} at {position}"
                );
                for (i, sphere) in cascades.spheres.iter().enumerate() {
                    let texel = cascades.texel(i);
                    let texels = sphere.truncate().truncate() / texel;
                    let off = (texels - texels.round()).abs().max_element();
                    assert!(off < 1e-3, "cascade {i}'s center is {off} off its texels");
                    let (at, middle) = (cascades.at[i], cascades.middle[i]);
                    assert!(
                        at.iter().all(|at| at.rem_euclid(i64::from(tile)) == 0),
                        "cascade {i}'s box starts at {at:?}"
                    );
                    assert!(
                        (middle.iter())
                            .all(|&middle| (span / 2..span / 2 + tile).contains(&middle)),
                        "cascade {i}'s center is at {middle:?} of its box"
                    );
                    let clip = cascades.clip_from_world(i);
                    let center =
                        cascades.light_from_world.inverse() * sphere.truncate().extend(1.0);
                    let at_center = clip.project_point3(center.truncate());
                    let [x, y] = middle.map(|middle| 2.0 * middle as f32 / size as f32 - 1.0);
                    assert!(
                        at_center.abs_diff_eq(Vec3::new(x, y, 0.3), 1e-4),
                        "{at_center}"
                    );
                    for ahead in slices[i] {
                        for [x, y] in [[-1.0, -1.0], [1.0, -1.0], [-1.0, 1.0], [1.0, 1.0]] {
                            let corner = Vec3::new(x * tan * aspect, y * tan, -1.0) * ahead;
                            let world = position + rotation * corner;
                            let light = cascades.light_from_world.transform_point3(world);
                            let reach = ((light - sphere.truncate()) / sphere.w).abs();
                            assert!(
                                reach.max_element() <= inside,
                                "cascade {i}'s corner is {reach} radii from its center"
                            );
                            let at = clip.project_point3(world);
                            assert!(
                                at.x.abs().max(at.y.abs()) <= 1.0 && (0.0..=1.0).contains(&at.z),
                                "cascade {i}'s corner at {at}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// The outline of a square's corners and points inside it is the square, anticlockwise.
    #[test]
    fn an_outline_leaves_out_points_inside() {
        let points = [
            Vec2::new(1.0, 1.0),
            Vec2::new(0.5, 0.2),
            Vec2::new(-1.0, 1.0),
            Vec2::new(0.0, 0.0),
            Vec2::new(-1.0, -1.0),
            Vec2::new(1.0, 0.0),
            Vec2::new(1.0, -1.0),
            Vec2::new(-0.3, 0.9),
        ];
        let sides = outline(points);
        let inside = |p: Vec2| {
            sides
                .iter()
                .all(|side| side.truncate().dot(p) + side.z >= -1e-6)
        };
        assert_eq!(sides[4..], [Vec3::Z; 2], "{sides:?}");
        for side in &sides[..4] {
            assert!(
                (side.truncate().length() - 1.0).abs() < 1e-6 && side.z == 1.0,
                "{side}"
            );
        }
        assert!(points.iter().all(|&p| inside(p)));
        assert!(!inside(Vec2::new(1.1, 0.0)) && !inside(Vec2::new(0.0, -1.1)));
    }

    /// Under a sun straight down, the far cascade's box reaches past the shadows' reach and behind
    /// the view, but its casters don't. At any light, every point the view sees within the reach is
    /// inside each cascade's casters by `MARGIN` texels, except a little for rounding. So is every
    /// point it sees past there inside those of the map past them.
    #[test]
    fn cascades_cast_from_over_what_the_view_sees() {
        let rotation = Quat::from_rotation_y(0.6) * Quat::from_rotation_x(-0.2);
        let view = looking(Vec3::new(4.0, 2.0, -3.0), rotation);
        let forward = rotation * Vec3::NEG_Z;
        let aspect = 16.0 / 9.0;
        let reaches = |planes: &[Vec4], p: Vec3, by: f32| {
            planes
                .iter()
                .all(|plane| plane.truncate().dot(p) + plane.w >= by)
        };
        let down = [sun(Vec3::NEG_Y, Some(50.0), 1.0)];
        let cascades = fitted(&down, &view, aspect).expect("a light casts");
        let last = CASCADES - 1;
        let in_box = |p: Vec3| {
            let at = cascades.clip_from_world(last).project_point3(p);
            at.x.abs() <= 1.0 && at.y.abs() <= 1.0
        };
        let casters = cascades.casters(last);
        for p in [
            Vec3::new(4.0, 2.0, -3.0) + forward * 70.0,
            Vec3::new(4.0, 2.0, -3.0) - forward * 5.0,
        ] {
            assert!(in_box(p), "{p} is outside the box");
            assert!(!reaches(&casters, p, 0.0), "{p} casts");
        }
        let tan = libm::tanf(FRAC_PI_3 / 2.0);
        for direction in [
            Vec3::NEG_Y,
            Vec3::new(0.3, -1.0, 0.2),
            Vec3::new(-1.0, -0.1, 0.4),
        ] {
            let lights = [sun(direction.normalize(), Some(50.0), 1.0)];
            let cascades = fitted(&lights, &view, aspect).expect("a light casts");
            for i in 0..MAPS {
                let texel = cascades.texel(i);
                let casters = cascades.casters(i);
                let seen = if i < CASCADES {
                    [0.1, 20.0, 50.0]
                } else {
                    [45.1, 200.0, 499.0]
                };
                for ahead in seen {
                    for [x, y] in [
                        [-1.0, -1.0],
                        [1.0, -1.0],
                        [-1.0, 1.0],
                        [1.0, 1.0],
                        [0.0, 0.0],
                    ] {
                        let corner = Vec3::new(x * tan * aspect, y * tan, -1.0) * ahead;
                        let world = Vec3::new(4.0, 2.0, -3.0) + rotation * corner;
                        let by = (MARGIN - 0.01) * texel;
                        assert!(reaches(&casters, world, by), "cascade {i}, {world}");
                    }
                }
            }
        }
    }

    /// With perspective, shadows reach their distance in ever longer slices. Without, they reach as
    /// far as the view sees if that's nearer, in even slices. The map past them reaches 10 times as
    /// far, or as far as the view sees, and is there only if it sees past them.
    #[test]
    fn shadows_reach_their_distance_or_the_end_of_the_view() {
        let near = splits(0.1, 80.0, LOGARITHMIC);
        let lengths: Vec<f32> = near.windows(2).map(|pair| pair[1] - pair[0]).collect();
        assert!(lengths.is_sorted(), "{near:?}");
        assert_eq!(near[0], 0.1);
        assert!((near[CASCADES] - 80.0).abs() < 1e-3, "{near:?}");
        let lights = [sun(Vec3::NEG_Y, Some(100.0), 1.0)];
        let flat = |near, far| Viewpoint {
            projection: Projection::Orthographic {
                height: 8.0,
                near,
                far,
            },
            ..looking(Vec3::ZERO, Quat::IDENTITY)
        };
        let reach = |view| {
            let cascades = fitted(&lights, &view, 1.0).expect("a light casts");
            (cascades.maps, [cascades.ends[3], cascades.ends[4]])
        };
        for (view, maps, expected) in [
            (flat(21.0, 1.0), CASCADES, [20.0, 20.0]),
            (flat(-10.0, 500.0), MAPS, [100.0, 510.0]),
            (looking(Vec3::ZERO, Quat::IDENTITY), MAPS, [99.9, 999.0]),
        ] {
            let (found, ends) = reach(view);
            assert_eq!(found, maps, "{view:?}");
            assert!(
                ends.iter()
                    .zip(expected)
                    .all(|(end, to)| (end - to).abs() < 1e-3),
                "{view:?}: {ends:?}"
            );
        }
        assert_eq!(splits(-10.0, 30.0, 0.0), [-10.0, 0.0, 10.0, 20.0, 30.0]);
    }

    /// Equal rounded splits (a shadow distance one ULP wide) and degenerate or subnormal views
    /// never put `NaN` or infinity into a cascade's matrices or GPU data.
    #[test]
    fn degenerate_or_single_ulp_views_never_produce_non_finite_cascades() {
        let finite = |cascades: &Cascades| {
            let data = cascades.data([0, 1, 2, 3, 4], None);
            data.light_from_world.is_finite()
                && data.cascades.iter().all(|c| c.is_finite())
                && data.view_depth.is_finite()
                && data.ends.iter().all(|end| end.is_finite())
                && (0..MAPS).all(|i| {
                    cascades.clip_from_world(i).is_finite()
                        && cascades.casters(i).iter().all(|plane| plane.is_finite())
                })
        };
        let tiny = [sun(Vec3::NEG_Y, Some(1.0e-6), 1.0)];
        let ortho = Viewpoint {
            projection: Projection::Orthographic {
                height: 8.0,
                near: 10.0,
                far: 100.0,
            },
            ..looking(Vec3::ZERO, Quat::IDENTITY)
        };
        let cascades = fitted(&tiny, &ortho, 1.0).expect("orthographic 1-ULP slice fits");
        assert!(finite(&cascades), "{cascades:?}");

        let persp_ulp = [sun(Vec3::NEG_Y, Some(10.000_001), 1.0)];
        let persp = Viewpoint {
            projection: Projection::Perspective {
                fov: FRAC_PI_3,
                near: 10.0,
            },
            ..looking(Vec3::ZERO, Quat::IDENTITY)
        };
        let cascades = fitted(&persp_ulp, &persp, 16.0 / 9.0).expect("perspective 1-ULP fits");
        assert!(finite(&cascades), "{cascades:?}");

        for (distance, projection) in [
            (
                2.0e-45,
                Projection::Perspective {
                    fov: FRAC_PI_3,
                    near: 1.0e-45,
                },
            ),
            (
                50.0,
                Projection::Perspective {
                    fov: FRAC_PI_3,
                    near: 0.0,
                },
            ),
            (
                50.0,
                Projection::Perspective {
                    fov: FRAC_PI_3,
                    near: -1.0,
                },
            ),
            (
                50.0,
                Projection::Orthographic {
                    height: 0.0,
                    near: 0.1,
                    far: 100.0,
                },
            ),
        ] {
            let lights = [sun(Vec3::NEG_Y, Some(distance), 1.0)];
            let view = Viewpoint {
                projection,
                ..looking(Vec3::ZERO, Quat::IDENTITY)
            };
            assert!(
                fitted(&lights, &view, 1.0).is_none_or(|c| finite(&c)),
                "{projection:?} at {distance}"
            );
        }
    }
}
