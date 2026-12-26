//! Lamps' shadows: maps of point and spot lights, in tiles of one atlas, kept from frame to frame.
//!
//! A point light takes six tiles, the faces of a cube along the world's axes. A spot takes one,
//! or six where its cone is wider than [`WIDEST`]. A tile holds [`GUARD`] texels past its face's
//! sides, drawn as the face's plane goes on. So a point's filter and offset read the tile its face
//! is in, whichever side of an edge they fall.
//!
//! What a frame does:
//!
//! - **Ranks** the lights that cast by the light they send the view ([`Wanted::score`]). Each
//!   lamp's tiles are as fine as its reach is large on screen: as far as it shows at the view's
//!   exposure, as last adapted. Where the atlas can't hold them all,
//!   those of lamps out of view get coarser first, then the rest, each as fine on screen as the
//!   others ([`Lamps::side`]). Lamps past that shade unshadowed, the last ranked first. A tile's
//!   size, and which lamps have tiles, hold against small changes, and a lamp that gains or loses
//!   its shadow in view fades over [`FADE`] frames.
//! - **Keeps** each tile while its lamp and what holds still over it hold still. The atlas of what
//!   holds still is drawn only where something changed. What moves is drawn over a copy of the
//!   tile, at its place in a second atlas, which the view reads instead. A view that moves draws
//!   only the lamps whose tiles take another size: the tiles' levels of detail are picked by their
//!   own texels, and the shader's offset covers a receiver a pixel coarser.
//! - **Draws** at most [`MOST_FACES`] tiles of what holds still, or at a cut as many as a scratch
//!   map holds, and copies them into the atlas. A lamp that moved has all its tiles drawn at once.
//!   Where they don't all fit, lamps take turns, the more urgent more often ([`Why`]). A lamp shows
//!   its shadow once all its tiles are drawn, and until its turn comes again, the shadow last drawn,
//!   from where it was then ([`GpuFace::place`]). [`LampShadows::settling`] says whether some wait.
//!
//! Nothing inside a light's sphere shades it ([`RenderLight::size`](crate::RenderLight::size)): a
//! caster wholly inside isn't drawn, and one partly inside is cut there (`lamp_main` in
//! `shaders/model.slang`).

use std::sync::Arc;

use bytemuck::NoUninit;
use gg_core::Result;
use gg_core::math::{DVec3, Mat4, Vec3, Vec4, libm};
use gg_gpu::{CopyRegion, DepthImage, Device, Target};

use crate::ShadowQuality;
use crate::light::{GpuLight, LUMINANCE};
use crate::mesh::{LodView, STILL_AFTER};
use crate::shadow::Moved;

/// A point light's tiles.
pub(crate) const FACES: usize = 6;
/// The atlas's tiles' names in the GPU's memory, the still ones' then the moving ones'.
pub(crate) const NAMES: [&str; 2] = ["lamp shadows", "lamp shadows moving"];
/// The name of the map a frame draws tiles in, to copy into the atlas.
pub(crate) const SCRATCH: &str = "lamp shadow scratch";
/// The targets a frame binds for each atlas.
pub(crate) const TARGETS: usize = 1;

/// Texels a tile holds past each of its face's sides: the filter's 3, a spot's offset's 3, and two
/// for a pixel of the view.
const GUARD: f32 = 8.0;
/// The atlas's grain, in texels, and the least side of a tile. `LAMP_CELL` in
/// `shaders/mesh.slang`.
const CELL: u32 = 64;
/// The least side of a tile, in texels, where the atlas has room for all.
const LEAST: f32 = 128.0;
/// The cosine of the widest cone, from its axis to its edge, that one tile holds: 50 degrees.
const WIDEST: f32 = 0.642_787_6;
/// The most lamps with tiles.
const MOST: usize = 256;
/// The most tiles of what holds still that a frame draws. A cut draws all that a scratch map
/// holds.
const MOST_FACES: usize = 48;
/// The steps in which tiles get coarser until all fit. At the last, every one has the least side.
const COARSEST: u32 = 32;
/// The frames a shadow takes to fade in or out.
const FADE: f32 = 16.0;
/// The most frames in a row without a lamp that casts that the atlases are kept for.
const MOST_IDLE: u32 = 600;
/// The most tests of a lamp against what moves that a frame makes.
const MOST_TESTS: usize = 1 << 18;
/// Clip Z of every point a tile draws, so that depth is this over the distance along its axis.
/// What's nearer the light than this casts from there. `LAMP_NEAR` in `shaders/model.slang`.
const NEAR: f32 = 1.0 / 256.0;
/// Screen pixels a tile's texel spans half way to its lamp's reach, where nothing limits it.
const PIXELS_PER_TEXEL: f32 = 2.0;
/// How far a lamp may be from where its tiles were drawn before they're drawn again, in world
/// units.
const STILL_WITHIN: f64 = 1.0e-3;
/// The light, times the exposure, below which a lamp's farther reach doesn't count toward its
/// tiles' size and rank.
const DARK: f32 = 0.05;
/// `Light::shadow` of a light that casts none here: `NO_LAMP_SHADOW` in `shaders/shading.slang`.
pub(crate) const NONE: u32 = u32::MAX;
/// The bit of `Light::shadow` set for six faces: `LAMP_CUBE` in `shaders/shading.slang`.
const CUBE: u32 = 1 << 31;

impl ShadowQuality {
    /// The atlas's texels a side: as many bytes as the cascades' four maps.
    fn lamp_atlas(self) -> u32 {
        match self {
            Self::Low => 2048,
            Self::High => 4096,
            Self::VeryHigh => 8192,
        }
    }
}

/// `LampFace` in `shaders/mesh.slang`, field for field: a tile, as shaders read it.
///
/// A point `off` from `place` falls at `(dot(right, off), dot(down, off)) / (dot(ahead, off) *
/// spread)` in the tile, from -1 to 1, at depth `NEAR / dot(ahead, off)`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, NoUninit)]
pub(crate) struct GpuFace {
    right: Vec3,
    /// World units a texel spans, per unit along the face's axis.
    texel: f32,
    down: Vec3,
    /// How much of the shadow shows, 0 to 1.
    strength: f32,
    ahead: Vec3,
    /// The tile's first cell of the atlas, across then down, and its side in cells, a byte each.
    /// Then 1 to read the moving atlas, else 0.
    tile: u32,
    /// Where the light was as the tile was drawn. A lamp that moves may wait for its turn, and its
    /// shadow stays whole and where it was till then.
    place: Vec3,
    /// The tangent of half the angle the tile spans, its guard included.
    spread: f32,
}

const _: () = assert!(size_of::<GpuFace>() == 64);

/// What a frame's lamps are ranked and sized by.
#[derive(Clone, Copy)]
pub(crate) struct Seen {
    pub(crate) clip_from_world: Mat4,
    pub(crate) lod: LodView,
    pub(crate) eye: Vec3,
    pub(crate) origin: DVec3,
    pub(crate) exposure: f32,
    pub(crate) quality: ShadowQuality,
    /// Whether the view shows nothing of the frame before, so nothing fades.
    pub(crate) cut: bool,
}

/// A lamp as its tiles are drawn.
#[derive(Clone, Copy, Debug)]
struct Shape {
    /// In the world, from no frame's origin.
    position: DVec3,
    /// The way a spot in one tile shines. Zero for six tiles.
    direction: Vec3,
    /// The tangent of half the angle a tile spans, inside its guard. 1 for six tiles.
    tan: f32,
    /// Infinite for a light without a range.
    range: f32,
    size: f32,
}

impl Shape {
    fn of(light: &GpuLight, origin: DVec3) -> Self {
        let cone = light.cone().filter(|&(cosine, _)| cosine >= WIDEST);
        let (direction, tan) = cone.map_or((Vec3::ZERO, 1.0), |(cosine, direction)| {
            let cosine = cosine.min(0.9999);
            (direction, (1.0 - cosine * cosine).sqrt() / cosine)
        });
        Self {
            position: origin + light.position().as_dvec3(),
            direction,
            tan,
            range: light.range().unwrap_or(f32::INFINITY),
            size: light.size(),
        }
    }

    fn faces(&self) -> usize {
        if self.direction == Vec3::ZERO {
            FACES
        } else {
            1
        }
    }

    /// Whether tiles drawn from `self` are `other`'s.
    fn same(&self, other: &Self) -> bool {
        self.position.distance_squared(other.position) <= STILL_WITHIN * STILL_WITHIN
            && self.direction.distance_squared(other.direction) <= 1.0e-8
            && (self.tan - other.tan).abs() <= 1.0e-4
            && self.range == other.range
            && self.size == other.size
    }

    /// Face `face`'s axes: right, up and ahead. A cube's are +X, -X, +Y, -Y, +Z, -Z, as
    /// `cube_face` in `shaders/shading.slang` picks them.
    fn axes(&self, face: usize) -> [Vec3; 3] {
        let (ahead, up) = if self.direction == Vec3::ZERO {
            let axis = face / 2;
            let sign = if face.is_multiple_of(2) { 1.0 } else { -1.0 };
            (Vec3::AXES[axis] * sign, Vec3::AXES[(axis + 2) % 3])
        } else if self.direction.y.abs() > 0.99 {
            (self.direction, Vec3::Z)
        } else {
            (self.direction, Vec3::Y)
        };
        let right = ahead.cross(up).normalize_or_zero();
        [right, right.cross(ahead), ahead]
    }

    /// The tangent of half the angle a tile of `side` texels spans, its guard included.
    fn spread(&self, side: u32) -> f32 {
        let side = side as f32;
        self.tan * side / (side - 2.0 * GUARD)
    }

    /// The world to clip space matrix of face `face` in a tile of `side` texels.
    fn clip(&self, face: usize, side: u32, origin: DVec3) -> Mat4 {
        let [right, up, ahead] = self.axes(face);
        let at = self.place(origin);
        let spread = 1.0 / self.spread(side);
        let row = |way: Vec3| way.extend(-way.dot(at));
        Mat4::from_cols(
            row(right * spread),
            row(up * -spread),
            Vec4::new(0.0, 0.0, 0.0, NEAR),
            row(ahead),
        )
        .transpose()
    }

    fn place(&self, origin: DVec3) -> Vec3 {
        (self.position - origin).as_vec3()
    }

    /// Whether the world sphere `caster` reaches what the light at `place` lights, from outside its
    /// own sphere.
    fn near(&self, place: Vec3, caster: Vec4) -> bool {
        let distance = caster.truncate().distance(place);
        !(distance - caster.w > self.range || distance + caster.w <= self.size)
    }

    /// Whether the world sphere `caster`, [near](Self::near), casts into face `face`, of tiles of
    /// `side` texels.
    fn over(&self, face: usize, side: u32, origin: DVec3, caster: Vec4) -> bool {
        let rel = caster.truncate() - self.place(origin);
        let radius = caster.w;
        let [right, up, ahead] = self.axes(face);
        let spread = self.spread(side);
        let along = ahead.dot(rel);
        let slack = radius * (1.0 + spread * spread).sqrt();
        along > -radius
            && along * spread - right.dot(rel).abs() >= -slack
            && along * spread - up.dot(rel).abs() >= -slack
    }
}

/// A lamp with tiles.
#[derive(Clone, Copy, Debug)]
struct Held {
    /// What its tiles were last drawn from.
    shape: Shape,
    /// Its light as last found, and where among a frame's.
    last: Shape,
    light: u32,
    side: u32,
    /// The side it was to have, where the atlas had no room for tiles that fine.
    wish: u32,
    /// Each tile's first cell of the atlas, across and down.
    at: [[u8; 2]; FACES],
    /// By face, a bit each: the tiles that hold all that holds still over them; those among the
    /// rest that something is known to have come to or left; and those read from the moving atlas.
    fresh: u8,
    urgent: u8,
    moving: u8,
    /// Whether every tile was drawn once, so the view reads them.
    shown: bool,
    /// How far its shadow has faded in.
    ramp: f32,
    /// The frames that last wanted it, and that last found it off its tiles' place.
    used: u64,
    moved: u64,
    /// The frame since which it has had tiles to draw, or 0 for none.
    asked: u64,
}

impl Held {
    fn all(&self) -> u8 {
        (1 << self.shape.faces()) - 1
    }
}

/// A light that may cast, in a frame.
#[derive(Clone, Copy, Debug)]
struct Wanted {
    light: u32,
    /// Its light at the eye, by the square of its distance, less what it lights outside the view.
    score: f32,
    /// The side its tiles would have inside their guard, if nothing limited them.
    side: f32,
    /// How much of its shadow shows for its distance ([`RenderLight::shadow_distance`]).
    ///
    /// [`RenderLight::shadow_distance`]: crate::RenderLight::shadow_distance
    strength: f32,
    /// Whether what it lights reaches into the view.
    seen: bool,
    /// Whether the atlas has room for it.
    fits: bool,
    shape: Shape,
    /// Its lamp whose tiles the view reads, and one of another size still to be drawn.
    held: Option<u32>,
    next: Option<u32>,
    /// Whether its lamps are where they last were.
    still: bool,
}

/// Why a lamp has tiles to draw, by what's urgent first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Why {
    /// The lamp moved. All its tiles are drawn at once.
    Moved,
    /// Something that holds still is known to have come to a tile or left it.
    Changed,
    /// It has none yet.
    New,
    /// Its tiles take another size.
    Resized,
    /// Anything may have changed.
    Unsure,
}

impl Why {
    /// How much a frame's wait counts. A lamp that waits goes ahead of a more urgent one in the
    /// end, so none waits for good, however many move each frame.
    fn weight(self) -> u64 {
        match self {
            Self::Moved | Self::Changed => 4,
            Self::New | Self::Resized => 2,
            Self::Unsure => 1,
        }
    }
}

/// Tiles to draw: a lamp's index among those planned, its tiles, and whether only all together.
#[derive(Clone, Copy, Debug)]
struct Job {
    /// The frames it has waited, by [`Why::weight`].
    due: u64,
    why: Why,
    score: f32,
    held: u32,
    faces: u8,
    whole: bool,
    shape: Shape,
}

/// A tile a frame draws.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FaceDraw {
    pub(crate) clip: Mat4,
    /// The light's place and size.
    pub(crate) light: Vec4,
    pub(crate) range: f32,
    pub(crate) side: u32,
    /// World units a texel spans, per unit along the tile's axis.
    pub(crate) texel: f32,
    /// The target's texel it starts at, across and down.
    pub(crate) at: [u32; 2],
}

/// What a frame draws of the lamps' maps, and the tiles as its shaders read them.
#[derive(Default)]
pub(crate) struct Work {
    /// Of what holds still, into the scratch map.
    pub(crate) still: Vec<FaceDraw>,
    /// Those tiles' copies from the scratch map into the atlas.
    pub(crate) tiles: Vec<CopyRegion>,
    /// Tiles' copies from the atlas into the moving atlas, then what moves over those.
    pub(crate) copies: Vec<CopyRegion>,
    pub(crate) moving: Vec<FaceDraw>,
    pub(crate) faces: Vec<GpuFace>,
    /// Whether a lamp has a size, so that casters may be cut.
    pub(crate) cuts: bool,
}

impl Work {
    fn clear(&mut self) {
        self.still.clear();
        self.tiles.clear();
        self.copies.clear();
        self.moving.clear();
        self.faces.clear();
        self.cuts = false;
    }
}

/// The texels round `draws`' tiles: the first, and how many across and down.
pub(crate) fn extent(draws: &[FaceDraw]) -> ([u32; 2], [u32; 2]) {
    let mut least = [u32::MAX; 2];
    let mut most = [0; 2];
    for draw in draws {
        for axis in 0..2 {
            least[axis] = least[axis].min(draw.at[axis]);
            most[axis] = most[axis].max(draw.at[axis] + draw.side);
        }
    }
    (
        least,
        [0, 1].map(|axis| most[axis].saturating_sub(least[axis])),
    )
}

/// What a frame did with the lamps' shadow maps ([`Renderer::lamp_shadows`]).
///
/// [`Renderer::lamp_shadows`]: crate::Renderer::lamp_shadows
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LampShadows {
    /// The lights that cast shadows, of those that would.
    pub casting: u32,
    pub wanted: u32,
    /// The tiles it drew of what holds still. A point light has six, a spot one, or six past 50
    /// degrees from its axis.
    pub drawn: u32,
    /// The tiles it drew what moves over.
    pub moving: u32,
    /// Whether some lights' tiles were still to be drawn, or a shadow was fading. It may stay so
    /// where many lights move each frame.
    pub settling: bool,
}

/// Which cells of a square map tiles take: a bit each, a word a row.
struct Cells {
    rows: [u128; 128],
    side: u32,
}

impl Cells {
    fn new(side: u32) -> Self {
        Self {
            rows: [0; 128],
            side: side / CELL,
        }
    }

    fn bits([across, _]: [u8; 2], cells: u32) -> u128 {
        (u128::MAX >> (128 - cells)) << across
    }

    fn set(&mut self, at: [u8; 2], side: u32, taken: bool) {
        let cells = side / CELL;
        let bits = Self::bits(at, cells);
        for row in &mut self.rows[usize::from(at[1])..][..cells as usize] {
            *row = if taken { *row | bits } else { *row & !bits };
        }
    }

    /// Takes a free tile of `side` texels, at a multiple of its side: from the map's start, or
    /// from its end for the smaller, so that they leave the larger ones' room whole.
    fn take(&mut self, side: u32) -> Option<[u8; 2]> {
        let cells = side / CELL;
        let places = self.side / cells;
        for i in 0..places * places {
            let i = if cells <= 2 {
                places * places - 1 - i
            } else {
                i
            };
            let at = [i % places, i / places].map(|place| (place * cells) as u8);
            let bits = Self::bits(at, cells);
            let rows = &self.rows[usize::from(at[1])..][..cells as usize];
            if rows.iter().all(|row| row & bits == 0) {
                self.set(at, side, true);
                return Some(at);
            }
        }
        None
    }

    /// Takes `count` tiles, or none.
    fn take_all(&mut self, count: usize, side: u32) -> Option<[[u8; 2]; FACES]> {
        let mut tiles = [[0; 2]; FACES];
        for i in 0..count {
            let Some(at) = self.take(side) else {
                for &at in &tiles[..i] {
                    self.set(at, side, false);
                }
                return None;
            };
            tiles[i] = at;
        }
        Some(tiles)
    }
}

/// A renderer's lamps' shadow maps, and what they hold.
#[derive(Default)]
pub(crate) struct Lamps {
    /// The atlas of what holds still, and that with what moves drawn over it. Each is `None` until
    /// a frame needs it.
    atlases: [Option<DepthImage>; 2],
    /// Those made for a frame that hasn't begun.
    staged: [Option<DepthImage>; 2],
    /// The side of the atlas that `held`'s tiles are in, and `planned`'s.
    sides: [u32; 2],
    held: Vec<Held>,
    /// What's held once the frame last planned is submitted.
    planned: Vec<Held>,
    /// Where lights in view shone without the shadow they'd cast, in the frame last submitted and
    /// the one last planned.
    bare: [Vec<DVec3>; 2],
    wanted: Vec<Wanted>,
    /// By light, its index in `wanted`, or [`NONE`].
    of_light: Vec<u32>,
    /// `wanted` by [`along`], where a lamp isn't found by its light's index.
    order: Vec<(f64, u32)>,
    jobs: Vec<Job>,
    pub(crate) work: Work,
    /// The steps by which tiles are coarser for all to fit ([`Lamps::side`]).
    coarser: [u32; 2],
    /// The frames in a row that no lamp cast.
    idle: u32,
    /// Whether anything may have changed in the frame last submitted, and in the one last planned.
    unsteady: [bool; 2],
    /// The frame last submitted, and the one last planned.
    frame: u64,
    now: u64,
    did: [LampShadows; 2],
}

impl Lamps {
    /// The atlases' texels across and down at `quality`.
    pub(crate) fn size(quality: ShadowQuality) -> [u32; 2] {
        [quality.lamp_atlas(); 2]
    }

    /// The scratch map's: a quarter of the atlas, so 16 of a point light's largest tiles.
    pub(crate) fn scratch(quality: ShadowQuality) -> [u32; 2] {
        [quality.lamp_atlas() / 2; 2]
    }

    /// Stages the atlas for `quality` if there's none of its size, and the moving atlas if
    /// `moving`.
    pub(crate) fn prepare(
        &mut self,
        device: &Arc<Device>,
        quality: ShadowQuality,
        moving: bool,
    ) -> Result<()> {
        let size = Self::size(quality);
        for (i, name) in NAMES.into_iter().enumerate() {
            let has = |image: &Option<DepthImage>| {
                image.as_ref().is_some_and(|image| image.size() == size)
            };
            if (i == 0 || moving) && !has(&self.atlases[i]) && !has(&self.staged[i]) {
                self.staged[i] = Some(DepthImage::new(device, name, size)?);
            }
        }
        Ok(())
    }

    /// Takes the staged atlases, once a frame begins.
    pub(crate) fn commit_staged(&mut self) {
        for (atlas, staged) in self.atlases.iter_mut().zip(&mut self.staged) {
            if let Some(staged) = staged.take() {
                *atlas = Some(staged);
            }
        }
        // A moving atlas of the size before goes with it.
        if let [Some(still), moving] = &mut self.atlases
            && (moving.as_ref()).is_some_and(|moving| moving.size() != still.size())
        {
            *moving = None;
        }
    }

    pub(crate) fn rollback(&mut self) {
        self.staged = [None, None];
    }

    /// Lets the atlases go, with what they hold.
    pub(crate) fn release(&mut self) {
        *self = Self {
            frame: self.frame,
            now: self.now,
            ..Self::default()
        };
    }

    /// Notes a frame of the view in which no lamp casts. Returns whether to let the atlases go,
    /// after [`MOST_IDLE`] in a row, so that a lone lamp that blinks doesn't make them again each
    /// time.
    ///
    /// What casts isn't followed meanwhile, so every tile is drawn again once a lamp casts.
    pub(crate) fn rest(&mut self) -> bool {
        for held in &mut self.held {
            held.fresh = 0;
        }
        self.did = Default::default();
        self.idle += 1;
        self.idle > MOST_IDLE
    }

    /// Notes that the frame last planned was submitted.
    pub(crate) fn commit(&mut self) {
        std::mem::swap(&mut self.held, &mut self.planned);
        let [bare, planned] = &mut self.bare;
        std::mem::swap(bare, planned);
        (self.coarser[0], self.did[0]) = (self.coarser[1], self.did[1]);
        self.sides[0] = self.sides[1];
        self.unsteady[0] = self.unsteady[1];
        self.frame = self.now;
        self.idle = 0;
    }

    /// What the last frame submitted did.
    pub(crate) fn did(&self) -> LampShadows {
        self.did[0]
    }

    /// The atlases as a frame's targets: the still one, then the moving one if `moving`.
    ///
    /// # Panics
    ///
    /// - If no [`Lamps::prepare`] made one asked for.
    pub(crate) fn targets(&mut self, moving: bool) -> [Option<Target<'_>>; 2] {
        let mut binds = [true, moving].into_iter();
        let mut staged = self.staged.iter_mut();
        self.atlases.each_mut().map(|atlas| {
            let staged = staged.next().expect("as many staged as made");
            binds.next().unwrap_or(false).then(|| {
                let image = staged.as_mut().or(atlas.as_mut());
                Target::Depth(image.expect("a frame binding the lamps' maps prepared them"))
            })
        })
    }

    /// Whether the view of the frame last planned reads the moving atlas.
    pub(crate) fn moves(&self) -> bool {
        self.planned.iter().any(|held| held.moving != 0)
    }

    /// Plans a frame's lamps: which of `lights` cast, what the frame draws ([`Lamps::work`]), and
    /// each light's `shadow`, which held its shadow distance.
    ///
    /// `moved` is what casts and changed since the frame the maps hold, `None` where anything may
    /// have. `movers` are the spheres round all that moves. Returns whether any casts.
    pub(crate) fn plan(
        &mut self,
        lights: &mut [GpuLight],
        seen: &Seen,
        moved: Option<Moved<'_>>,
        movers: &[Vec4],
    ) -> bool {
        let _zone = gg_core::zone!();
        self.now = self.frame + 1;
        // A mesh that comes to be drawable does so while its frame records, after this frame's
        // casters are found. So the frame after an unsteady one looks at all of them again.
        self.unsteady[1] = moved.is_none();
        let moved = moved.filter(|_| !self.unsteady[0]);
        self.work.clear();
        self.planned.clear();
        // An atlas of another size holds none of its lamps.
        self.sides[1] = seen.quality.lamp_atlas();
        if self.sides[0] == self.sides[1] {
            self.planned.extend_from_slice(&self.held);
        }
        if seen.cut {
            self.bare[0].clear();
        }
        self.bare[1].clear();
        self.want(lights, seen);
        self.did[1] = LampShadows {
            wanted: self.wanted.len() as u32,
            ..LampShadows::default()
        };
        if self.wanted.is_empty() {
            return false;
        }
        self.find();
        self.stale(seen.origin, moved);
        self.fit(seen);
        self.place(seen);
        self.draw(seen, moved, movers);
        self.show(lights, seen);
        true
    }

    /// Fills `wanted` with the lights that would cast, brightest at the eye first.
    fn want(&mut self, lights: &mut [GpuLight], seen: &Seen) {
        self.wanted.clear();
        self.of_light.clear();
        self.of_light.resize(lights.len(), NONE);
        let [x, y, _, w] = [0, 1, 2, 3].map(|row| seen.clip_from_world.row(row));
        let sides = [w + x, w - x, w + y, w - y, w];
        for (i, light) in lights.iter_mut().enumerate() {
            let Some(shadow_distance) = light.take_shadow_distance() else {
                continue;
            };
            let candela = light.color().dot(LUMINANCE);
            let position = light.position();
            if !(candela > 0.0 && position.is_finite() && shadow_distance > 0.0) {
                continue;
            }
            let shape = Shape::of(light, seen.origin);
            let lit = (candela * seen.exposure / DARK).sqrt().max(1.0e-3);
            let reach = shape.range.min(lit);
            let distance = position.distance(seen.eye);
            // Over the last tenth of the shadow distance, as a sun's fade.
            let nearest = (distance - reach).max(0.0);
            let strength = ((shadow_distance - nearest) / (0.1 * shadow_distance)).clamp(0.0, 1.0);
            if strength == 0.0 {
                continue;
            }
            let inside =
                |side: &Vec4| side.dot(position.extend(1.0)) >= -reach * side.truncate().length();
            let in_view = sides.iter().all(inside);
            let near = distance.max(0.25 * reach);
            let away = if seen.lod.w_slope == 0.0 {
                1.0
            } else {
                distance.max(0.35 * reach)
            };
            self.wanted.push(Wanted {
                light: i as u32,
                score: candela / (near * near) * if in_view { 1.0 } else { 0.05 },
                side: reach * shape.tan * seen.lod.pixels_per_unit / (away * PIXELS_PER_TEXEL),
                strength,
                seen: in_view,
                fits: true,
                shape,
                held: None,
                next: None,
                still: false,
            });
        }
    }

    /// Finds each wanted light's lamps among those planned, from where the light last was.
    fn find(&mut self) {
        let (wanted, planned, order) = (&mut self.wanted, &mut self.planned, &mut self.order);
        for (i, want) in wanted.iter().enumerate() {
            self.of_light[want.light as usize] = i as u32;
        }
        let now = self.now;
        let takes = |want: &Wanted, held: &Held| {
            let slot = if held.shown { want.held } else { want.next };
            slot.is_none() && want.shape.faces() == held.last.faces()
        };
        let bind = |want: &mut Wanted, held: &mut Held, at: usize, still: bool| {
            (held.light, held.last, held.used) = (want.light, want.shape, now);
            if !want.shape.same(&held.shape) {
                held.moved = now;
            }
            want.still = still;
            let slot = if held.shown {
                &mut want.held
            } else {
                &mut want.next
            };
            *slot = Some(at as u32);
        };
        // Where the lights keep their order, each that holds still is where it was.
        let mut lost = false;
        for (at, held) in planned.iter_mut().enumerate() {
            let there = self.of_light.get(held.light as usize).copied();
            let there = there.filter(|&i| i != NONE).map(|i| i as usize);
            match there.filter(|&i| takes(&wanted[i], held) && wanted[i].shape.same(&held.last)) {
                Some(i) => bind(&mut wanted[i], held, at, true),
                None => lost = true,
            }
        }
        if !lost {
            return;
        }
        order.clear();
        order.extend((wanted.iter().zip(0..)).map(|(want, i)| (along(want.shape.position), i)));
        order.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        // Then those that hold still, wherever among the lights they are now. Then a light that
        // has moved is the nearest to where a lamp was that shone last frame.
        for still in [true, false] {
            for (at, held) in planned.iter_mut().enumerate() {
                if held.used == now || (!still && held.used != self.frame) {
                    continue;
                }
                let within = if still {
                    STILL_WITHIN
                } else {
                    f64::from(held.last.range.min(8.0))
                };
                let found = nearest(order, wanted, &held.last, within, |want| {
                    let same = if still {
                        want.shape.same(&held.last)
                    } else {
                        !want.still
                    };
                    same && takes(want, held)
                });
                if let Some(i) = found {
                    bind(&mut wanted[i], held, at, still);
                }
            }
        }
    }

    /// Marks the tiles that what holds still came to or left.
    fn stale(&mut self, origin: DVec3, moved: Option<Moved<'_>>) {
        let Some(moved) = moved else {
            for held in &mut self.planned {
                held.fresh = 0;
            }
            return;
        };
        for held in &mut self.planned {
            let place = held.shape.place(origin);
            for &caster in moved.still {
                if !held.shape.near(place, caster) {
                    continue;
                }
                for face in 0..held.shape.faces() {
                    if held.shape.over(face, held.side, origin, caster) {
                        held.fresh &= !(1 << face);
                        held.urgent |= 1 << face;
                    }
                }
            }
        }
    }

    /// Ranks `wanted` and sets which of them the atlas has room for, and how much coarser their
    /// tiles are for it.
    fn fit(&mut self, seen: &Seen) {
        // A lamp with tiles keeps them against one a little brighter.
        let rank = |want: &Wanted| want.score * if want.held.is_some() { 1.25 } else { 1.0 };
        (self.wanted)
            .sort_unstable_by(|a, b| rank(b).total_cmp(&rank(a)).then(a.light.cmp(&b.light)));
        let quality = seen.quality;
        let area = u64::from(quality.lamp_atlas() / CELL).pow(2);
        // Some room stays free, for tiles of a new size drawn while the old still show.
        let room = area - area / 16;
        let cells = |want: &Wanted, coarser: u32| {
            let side = u64::from(self.side(want, coarser, quality) / CELL);
            side * side * want.shape.faces() as u64
        };
        let ranked = &self.wanted[..self.wanted.len().min(MOST)];
        let all = |coarser: u32| ranked.iter().map(|want| cells(want, coarser)).sum::<u64>();
        let fresh = seen.cut || self.planned.is_empty();
        let mut coarser = if fresh { 0 } else { self.coarser[0] };
        while coarser < COARSEST && all(coarser) > room {
            coarser += 1;
        }
        // Finer again only once that leaves room to spare.
        while coarser > 0 && all(coarser - 1) <= room - room / 8 {
            coarser -= 1;
        }
        let mut taken = 0;
        let fits = |want: &Wanted| {
            taken += cells(want, coarser);
            taken <= room
        };
        let fits = ranked.iter().map(fits).take_while(|&fits| fits).count();
        self.coarser[1] = coarser;
        for want in &mut self.wanted[fits..] {
            want.fits = false;
        }
    }

    /// The side of `want`'s tiles, `coarser` steps coarser than nothing limits them to.
    ///
    /// Each step takes a quarter of a halving off the tiles of lamps in view, all alike, so that
    /// their texels stay as wide as each other on screen. It halves those of lamps out of view,
    /// which so give way first.
    fn side(&self, want: &Wanted, coarser: u32, quality: ShadowQuality) -> u32 {
        if coarser == COARSEST {
            return CELL;
        }
        let most = quality.lamp_atlas() / if want.shape.faces() == 1 { 4 } else { 8 };
        let held = (want.next.or(want.held)).map(|held| &self.planned[held as usize]);
        // Half as fine while it moves, as every one of its tiles is drawn each frame.
        let moves = held.is_some_and(|held| held.moved != 0 && held.moved + STILL_AFTER > self.now);
        let moved = if moves { 0.5 } else { 1.0 };
        let halved = coarser as f32 * if want.seen { 0.25 } else { 1.0 };
        let inside = (want.side * moved).max(LEAST - 2.0 * GUARD) * libm::exp2f(-halved);
        let side = (inside + 2.0 * GUARD).min(most as f32 * moved);
        let now = held.map(|held| held.wish);
        if let Some(now) = now
            && now <= most
        {
            let share = side / now as f32;
            let coarsest = now == CELL && share < 1.0;
            if coarsest || (0.6..=1.7).contains(&share) {
                return now;
            }
        }
        let power = libm::log2f(side).round() as u32;
        (1_u32 << power).clamp(CELL, most)
    }

    /// Finds room in the atlas for the lamps that fit it and lack tiles, or tiles of their size.
    fn place(&mut self, seen: &Seen) {
        let quality = seen.quality;
        // A cut that can't draw all its new lamps' tiles draws the least ones first, and finer ones
        // in the frames after. So none shines through walls meanwhile.
        let new = |want: &&Wanted| want.fits && want.held.is_none();
        let sides = (self.wanted.iter().filter(new)).map(|want| {
            let side = u64::from(self.side(want, self.coarser[1], quality) / CELL);
            side * side * want.shape.faces() as u64
        });
        let scratch = u64::from(Self::scratch(quality)[0] / CELL).pow(2);
        let crowded = seen.cut && sides.sum::<u64>() > scratch;
        let mut cells = None;
        for i in 0..self.wanted.len() {
            let want = self.wanted[i];
            if !want.fits {
                continue;
            }
            let side = self.side(&want, self.coarser[1], quality);
            let [next, held] =
                [want.next, want.held].map(|at| at.map(|at| self.planned[at as usize]));
            let has = held.map(|held| held.side);
            if next.map_or(has == Some(side), |next| next.wish == side) {
                continue;
            }
            let cells = cells.get_or_insert_with(|| {
                let mut cells = Cells::new(quality.lamp_atlas());
                for held in &self.planned {
                    for &at in &held.at[..held.shape.faces()] {
                        cells.set(at, held.side, true);
                    }
                }
                cells
            });
            let faces = want.shape.faces();
            // A size still to be drawn gives way to the one now wanted.
            if let Some(next) = want.next {
                let held = &mut self.planned[next as usize];
                for &at in &held.at[..faces] {
                    cells.set(at, held.side, false);
                }
                held.side = 0;
                self.wanted[i].next = None;
                if has == Some(side) {
                    continue;
                }
            }
            let mut found = None;
            let mut at_side = if crowded && has.is_none() { CELL } else { side };
            // Coarser ones, down to what it has, where the atlas is too broken up for `side`.
            while found.is_none() && at_side >= CELL && has != Some(at_side) {
                found = cells.take_all(faces, at_side);
                if found.is_none() {
                    // The room of the lamp longest unwanted.
                    let unwanted = (self.planned.iter_mut())
                        .filter(|held| held.side > 0 && held.used != self.now)
                        .min_by_key(|held| held.used);
                    if let Some(held) = unwanted {
                        for &at in &held.at[..held.shape.faces()] {
                            cells.set(at, held.side, false);
                        }
                        held.side = 0;
                    } else {
                        at_side /= 2;
                    }
                }
            }
            if let Some(at) = found {
                let moved = next.or(held).map_or(0, |held| held.moved);
                self.wanted[i].next = Some(self.planned.len() as u32);
                self.planned.push(Held {
                    shape: want.shape,
                    last: want.shape,
                    light: want.light,
                    side: at_side,
                    wish: side,
                    at,
                    fresh: 0,
                    urgent: 0,
                    moving: 0,
                    shown: false,
                    ramp: 0.0,
                    used: self.now,
                    moved,
                    // Its wait goes on.
                    asked: next.or(held).map_or(0, |held| held.asked),
                });
            }
        }
    }

    /// Picks the tiles the frame draws, and what of them moves.
    fn draw(&mut self, seen: &Seen, moved: Option<Moved<'_>>, movers: &[Vec4]) {
        self.jobs.clear();
        for want in &self.wanted {
            let held = want.held.map(|at| (at, &self.planned[at as usize]));
            let next = want.next.filter(|_| want.fits);
            let next = next.map(|at| (at, &self.planned[at as usize]));
            let moved = held.is_some_and(|(_, held)| !want.shape.same(&held.shape));
            let held = held.map(|(at, held)| {
                let stale = held.all() & !held.fresh;
                match (moved, next) {
                    // At its new size alone, if it takes one.
                    (true, Some(_)) => (at, 0, Why::Moved),
                    (true, None) => (at, held.all(), Why::Moved),
                    _ if stale & held.urgent != 0 => (at, stale, Why::Changed),
                    _ => (at, stale, Why::Unsure),
                }
            });
            let next = next.map(|(at, next)| {
                let why = match want.held {
                    None => Why::New,
                    Some(_) if moved => Why::Moved,
                    Some(_) => Why::Resized,
                };
                // What was drawn of it from elsewhere is of no use.
                let elsewhere = !want.shape.same(&next.shape);
                let faces = next.all() & if elsewhere { !0 } else { !next.fresh };
                (at, faces, why)
            });
            for (at, faces, why) in held.into_iter().chain(next) {
                let lamp = &mut self.planned[at as usize];
                if faces == 0 {
                    lamp.asked = 0;
                    continue;
                }
                if lamp.asked == 0 {
                    lamp.asked = self.now;
                }
                self.jobs.push(Job {
                    due: (self.now - lamp.asked + 1) * why.weight(),
                    why,
                    score: want.score,
                    held: at,
                    faces,
                    whole: !want.shape.same(&lamp.shape),
                    shape: want.shape,
                });
            }
        }
        self.jobs.sort_unstable_by(|a, b| {
            (b.due.cmp(&a.due))
                .then(a.why.cmp(&b.why))
                .then(b.score.total_cmp(&a.score))
                .then(a.held.cmp(&b.held))
        });
        let mut scratch = Cells::new(Self::scratch(seen.quality)[0]);
        let mut settling = false;
        let most = if seen.cut { usize::MAX } else { MOST_FACES };
        let mut drawn = 0;
        for i in 0..self.jobs.len() {
            let job = self.jobs[i];
            let held = &mut self.planned[job.held as usize];
            let side = held.side;
            let count = job.faces.count_ones() as usize;
            let left = most - drawn;
            if job.whole {
                let Some(at) = (count <= left)
                    .then(|| scratch.take_all(count, side))
                    .flatten()
                else {
                    settling = true;
                    continue;
                };
                held.shape = job.shape;
                held.fresh = 0;
                for (face, at) in at.into_iter().enumerate().take(count) {
                    self.work.face(held, face, at, seen.origin);
                }
                held.asked = 0;
                drawn += count;
                continue;
            }
            // Those known to have changed first.
            let urgent = held.urgent;
            let of = |faces: u8| (0..FACES).filter(move |face| faces >> face & 1 == 1);
            let faces = of(job.faces & urgent).chain(of(job.faces & !urgent));
            let mut fits = 0;
            for face in faces.take(left) {
                let Some(at) = scratch.take(side) else {
                    break;
                };
                self.work.face(held, face, at, seen.origin);
                fits += 1;
            }
            if fits < count {
                settling = true;
            } else {
                held.asked = 0;
            }
            drawn += fits;
        }
        // A lamp whose every tile is drawn shows, in place of its lamp of another size.
        for want in &mut self.wanted {
            let Some(next) = want.next.filter(|&next| {
                let next = &self.planned[next as usize];
                next.fresh == next.all()
            }) else {
                continue;
            };
            let ramp = match want.held {
                Some(held) => {
                    let held = &mut self.planned[held as usize];
                    held.side = 0;
                    held.ramp
                }
                // One the view showed without its shadow fades it in.
                None => {
                    let within = STILL_WITHIN * STILL_WITHIN;
                    let here = |at: &DVec3| at.distance_squared(want.shape.position) <= within;
                    if self.bare[0].iter().any(here) {
                        0.0
                    } else {
                        1.0
                    }
                }
            };
            let next = &mut self.planned[next as usize];
            (next.shown, next.ramp) = (true, ramp);
            (want.held, want.next) = (want.next, None);
        }
        self.draw_moving(seen, moved, movers);
        self.did[1].drawn = self.work.still.len() as u32;
        self.did[1].moving = self.work.moving.len() as u32;
        self.did[1].settling = settling;
    }

    /// Picks the tiles copied into the moving atlas for what moves over them.
    fn draw_moving(&mut self, seen: &Seen, moved: Option<Moved<'_>>, movers: &[Vec4]) {
        // Where much moves, only the first ranked take it, so finding it stays under a millisecond.
        let mut left = MOST_TESTS;
        for want in &self.wanted {
            let Some(at) = want.held else {
                continue;
            };
            let held = &mut self.planned[at as usize];
            let shape = held.shape;
            let (side, place) = (held.side, shape.place(seen.origin));
            // Out of view, what moves is left out, and drawn once it's in view again.
            left = left.saturating_sub(movers.len());
            if !want.seen || left == 0 || !movers.iter().any(|&caster| shape.near(place, caster)) {
                held.moving = 0;
                continue;
            }
            for face in 0..shape.faces() {
                let over = |&caster: &Vec4| {
                    shape.near(place, caster) && shape.over(face, side, seen.origin, caster)
                };
                let bit = 1 << face;
                if !movers.iter().any(over) {
                    held.moving &= !bit;
                    continue;
                }
                let first = held.at[face].map(|cell| u32::from(cell) * CELL);
                let redrawn = self.work.tiles.iter().any(|tile| tile.to == first);
                let changed = moved.is_none_or(|moved| moved.moved.iter().any(over));
                if held.moving & bit != 0 && !redrawn && !changed {
                    continue;
                }
                held.moving |= bit;
                self.work.copies.push(CopyRegion {
                    from: first,
                    to: first,
                    size: [held.side; 2],
                });
                let draw = self.work.drawn(held, face, first, seen.origin);
                self.work.moving.push(draw);
            }
        }
    }

    /// Fades the lamps' shadows, and tells each light which tiles are its own.
    fn show(&mut self, lights: &mut [GpuLight], seen: &Seen) {
        let mut fading = false;
        let mut casting = 0;
        for want in &self.wanted {
            let ramp = want.held.map(|at| {
                let held = &mut self.planned[at as usize];
                let to = if want.fits { 1.0 } else { 0.0 };
                if seen.cut {
                    held.ramp = to;
                }
                let step = (to - held.ramp).clamp(-1.0 / FADE, 1.0 / FADE);
                held.ramp += step;
                fading |= held.ramp != to;
                held.ramp
            });
            let (Some(at), Some(ramp)) = (want.held, ramp.filter(|&ramp| ramp > 0.0)) else {
                if want.seen {
                    self.bare[1].push(want.shape.position);
                }
                // Faded out, its tiles are the next to give way.
                if let Some(at) = want.held {
                    self.planned[at as usize].used = 0;
                }
                continue;
            };
            let held = &self.planned[at as usize];
            let first = self.work.faces.len() as u32;
            let faces = held.shape.faces();
            for face in 0..faces {
                let face = GpuFace::new(held, face, ramp * want.strength, seen.origin);
                self.work.faces.push(face);
            }
            casting += 1;
            let cube = if faces == FACES { CUBE } else { 0 };
            lights[want.light as usize].set_shadow(first | cube);
        }
        self.did[1].casting = casting;
        self.did[1].settling |= fading;
        // Those that gave way.
        self.planned.retain(|held| held.side > 0);
    }
}

impl Work {
    /// Draws `held`'s tile `face` from the scratch map's cell `at`.
    fn face(&mut self, held: &mut Held, face: usize, at: [u8; 2], origin: DVec3) {
        let from = at.map(|cell| u32::from(cell) * CELL);
        let draw = self.drawn(held, face, from, origin);
        self.still.push(draw);
        self.tiles.push(CopyRegion {
            from,
            to: held.at[face].map(|cell| u32::from(cell) * CELL),
            size: [held.side; 2],
        });
        held.fresh |= 1 << face;
        held.urgent &= !(1 << face);
    }

    fn drawn(&mut self, held: &Held, face: usize, at: [u32; 2], origin: DVec3) -> FaceDraw {
        self.cuts |= held.shape.size > 0.0;
        let position = held.shape.place(origin);
        FaceDraw {
            clip: held.shape.clip(face, held.side, origin),
            light: position.extend(held.shape.size),
            range: held.shape.range,
            side: held.side,
            texel: 2.0 * held.shape.spread(held.side) / held.side as f32,
            at,
        }
    }
}

impl GpuFace {
    fn new(held: &Held, face: usize, strength: f32, origin: DVec3) -> Self {
        let [right, up, ahead] = held.shape.axes(face);
        let spread = held.shape.spread(held.side);
        let [across, down] = held.at[face];
        let cells = (held.side / CELL) as u8;
        Self {
            right,
            texel: 2.0 * spread / held.side as f32,
            down: -up,
            strength,
            ahead,
            tile: u32::from_le_bytes([across, down, cells, held.moving >> face & 1]),
            place: held.shape.place(origin),
            spread,
        }
    }
}

/// How far `position` is along a way that few lights share a plane across. Two points are never
/// farther apart along it than they are.
fn along(position: DVec3) -> f64 {
    position.dot(DVec3::new(0.794, 0.231, 0.562))
}

/// The nearest of `wanted` to `shape` that `takes` and is no farther than `within`, by `order`:
/// each one's index by [`along`].
fn nearest(
    order: &[(f64, u32)],
    wanted: &[Wanted],
    shape: &Shape,
    within: f64,
    takes: impl Fn(&Wanted) -> bool,
) -> Option<usize> {
    let from = along(shape.position);
    let (before, after) = order.split_at(order.partition_point(|&(at, _)| at < from));
    let (mut before, mut after) = (before.iter().rev().peekable(), after.iter().peekable());
    let mut most = within;
    let mut found = None;
    loop {
        // The nearer along, before it or after.
        let ahead = after.peek().map_or(f64::INFINITY, |(at, _)| at - from);
        let behind = before.peek().map_or(f64::INFINITY, |(at, _)| from - at);
        if ahead.min(behind) > most || ahead.min(behind) == f64::INFINITY {
            return found;
        }
        let next = if ahead <= behind {
            after.next()
        } else {
            before.next()
        };
        let i = next?.1 as usize;
        // Of lights at one place, the one that shines the likest way.
        let turned = shape.direction.distance_squared(wanted[i].shape.direction);
        let apart = wanted[i].shape.position.distance_squared(shape.position);
        let apart = (apart + 1.0e-8 * f64::from(turned)).sqrt();
        if apart <= most && takes(&wanted[i]) {
            (most, found) = (apart, Some(i));
        }
    }
}

#[cfg(test)]
mod tests;
