//! Sprites baked from 3D models: models drawn from each of several directions into sheets of their
//! colors, normals and surface, and of their shadows, glow and tint, for lit
//! [`Billboard`](crate::Billboard) sprites seen as a look sees them (ARCHITECTURE.md's Art).
//!
//! The cooker's `bake` command writes the sheets as PNGs. Each sheet has a column per model and a
//! row per direction, every cell one size. Every sheet has the color sheet's size, as a lit
//! sprite's maps must ([`Sprite::normal_map`]).

use std::f32::consts::{FRAC_PI_2, TAU};
use std::path::{Path, PathBuf};

use gg_core::math::{DVec3, Mat4, Quat, Vec2, Vec3, Vec4, linear_to_srgb, srgb_to_linear};
use gg_core::{Error, Result};
#[cfg(doc)]
use gg_renderer::Sprite;
use gg_renderer::{
    Antialiasing, Channel, ColorGrading, DEFAULT_UPLOAD_BUDGET, Draws, Lens, Materials, Meshes,
    Projection, RenderData, Renderer, Sampled, Scene, Settings, Shaders, Textures, Tonemapper,
    Uploads, ViewMode, Viewpoint, Viewport, Vulkan,
};

use crate::codes;
use crate::gltf::Imported;
use crate::loader::Loader;
use crate::model::{self, Stores};
use crate::package::Files;
use crate::{Transform, gltf};

/// How [`bake`] draws models.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bake {
    /// The directions each model faces, a row each: row `k` faces `k` of `directions` turns
    /// counterclockwise from the ground's +X, seen from above. A [`Frame::Tile`] bake's rows turn
    /// from the model as made instead, its front to the ground's -Y, so row 0 lies on the grid as
    /// modeled.
    pub directions: u32,
    /// A cell's side, in pixels, which the models are fit into when `pixels_per_metre` is `None`.
    pub cell: u32,
    /// How far the view looks down from level, in radians: 30°, π/6, for the 2:1 tiles of
    /// classic isometric games, and π/2 straight down.
    pub pitch: f32,
    /// How far the view turns about the ground's +Z, in radians: π/4 sees a square grid as
    /// diamonds.
    pub yaw: f32,
    /// What screen y is stretched by: 1 / sin(pitch) for a look whose ground is square on
    /// screen, else 1. Normals stay the model's own, unstretched.
    pub y_scale: f32,
    /// Pixels a metre across. With it, every model keeps its size and cells are as large as the
    /// models need. Without it, the models are fit into `cell`.
    pub pixels_per_metre: Option<f32>,
    /// What a cell is framed round.
    pub frame: Frame,
    /// Toward the key light, in the view's axes: x right, y up, z toward the viewer. With it, a
    /// shadow sheet is drawn.
    pub light: Option<Vec3>,
    /// Pixels round each cell that repeat its edge, so a filtered or mipmapped sheet doesn't
    /// bleed one cell into the next.
    pub gutter: u32,
    /// Models across the sheet before the next row of them, each a column of `directions`
    /// cells; 0 for all in one row.
    pub columns: u32,
}

impl Default for Bake {
    /// Eight directions of 128-pixel cells, seen as classic isometric games see, framed round the
    /// models' origin, no shadow and no gutters.
    fn default() -> Self {
        Self {
            directions: 8,
            cell: 128,
            pitch: std::f32::consts::FRAC_PI_6,
            yaw: std::f32::consts::FRAC_PI_4,
            y_scale: 1.0,
            pixels_per_metre: None,
            frame: Frame::Pivot,
            light: None,
            gutter: 0,
            columns: 0,
        }
    }
}

impl Bake {
    /// The rotation of the view the sheets are drawn as seen from, which a game's camera takes to
    /// show them as baked: from looking down -Z with +Y up, tilted to `pitch`, then turned by
    /// `yaw`.
    pub fn camera(&self) -> Quat {
        Quat::from_rotation_z(self.yaw) * Quat::from_rotation_x(FRAC_PI_2 - self.pitch)
    }
}

/// What a cell is framed round.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Frame {
    /// The models' origin, at the same pixel of every cell, with all each model draws inside.
    /// At a fixed scale, 3 clear pixels lie round what any draws, shadows included.
    Pivot,
    /// A square of ground this many metres a side, centered on the origin, that tiles. The
    /// ground's square fills the cell's width and its bottom; the cell is as tall as the tallest
    /// model rises above it. What falls outside is cut. It needs pixels per metre.
    Tile(f32),
}

/// The sheets [`bake`] drew, and how to show them.
#[derive(Clone, Debug, PartialEq)]
pub struct Baked {
    /// Each [`size`](Self::size), as RGBA8 rows, top row first.
    ///
    /// - `colors`: the base colors, sRGB-encoded, alpha the share of each pixel a model covers.
    /// - `normals`: the sprite's normal map: each normal in the view's space, -1 to 1 as 0 to 255.
    /// - `surfaces`: occlusion, roughness and metalness, 0 to 1 as 0 to 255.
    pub colors: Vec<u8>,
    pub normals: Vec<u8>,
    pub surfaces: Vec<u8>,
    /// The key light's shadow on the ground, the ground under a model included: black, alpha the
    /// share of each pixel where the light is blocked. Drawn under the sprites, darkest winning,
    /// so overlapping shadows don't darken twice.
    ///
    /// `None` without a light, or with one at or below 6° over the ground.
    pub shadows: Option<Vec<u8>>,
    /// Emissive surfaces where they show: their light, sRGB-encoded with 255 standing for
    /// [`glow`](Self::glow), alpha their share of each pixel. Drawn over the sprites after
    /// darkening for night, so lamps stay bright. `None` if no model's material emits.
    pub glows: Option<Vec<u8>>,
    /// Surfaces of materials named `…_tint` where they show: white, alpha their share of each
    /// pixel, for a game to color by team or player. `None` if no model has one.
    pub tints: Option<Vec<u8>>,
    /// The sheets' size in pixels, across then down.
    pub size: [u32; 2],
    /// A cell's size in pixels, without its gutters.
    pub cell: [u32; 2],
    /// Pixels round each cell that repeat its edge.
    pub gutter: u32,
    /// Models across the sheet; each is a column of a cell per direction.
    pub columns: u32,
    pub directions: u32,
    /// Pixels a metre across, as given or as the models were fit at.
    pub pixels_per_metre: f32,
    /// How many world units a cell spans across: a sprite's scale that shows the model at its
    /// size.
    pub span: f32,
    /// Where the models' origin is in a cell, as a [`Billboard`](crate::Billboard)'s pivot: from
    /// -0.5 to 0.5, across then up.
    pub pivot: Vec2,
    /// The linear emission that 255 stands for in the glow sheet: the brightest material's.
    pub glow: f32,
}

impl Baked {
    /// The pixel at the top left of model `model`'s cell facing row `direction`, inside its
    /// gutter.
    pub fn at(&self, model: usize, direction: u32) -> [u32; 2] {
        let layout = Layout {
            cell: self.cell,
            gutter: self.gutter,
            columns: self.columns,
            directions: self.directions,
            size: self.size,
            rendered: [0, 0],
        };
        layout.at(model, direction)
    }
}

/// How many pixels across and down a baked pixel averages, at no stretch.
const SAMPLES: u32 = 4;

/// The most pixels a cell is across or down.
const MOST_CELL: u32 = 1024;

/// The most pixels a sheet is across or down, as textures may be.
const MOST_SHEET: u32 = 8192;

/// The least `y_scale` accepted: 1 / `SAMPLES`, so every baked pixel covers at least one rendered
/// sample column.
const MIN_Y_SCALE: f32 = 1.0 / SAMPLES as f32;

/// The most `y_scale` accepted: nearly three times the flattest `Look` (10°).
const MAX_Y_SCALE: f32 = 16.0;

/// Clear pixels round what a model draws, at a fixed scale framed round its origin.
const MARGIN: u32 = 3;

/// The channels drawn, each a frame for each direction.
const CHANNELS: [Channel; 5] = [
    Channel::Normal,
    Channel::BaseColor,
    Channel::Occlusion,
    Channel::Roughness,
    Channel::Metallic,
];

/// Draws the models at `models` as `bake` says, on the GPU, into sheets: colors, normals and
/// surface, and shadows, glow and tint where they apply.
///
/// - **Seen.** Orthographically, as from [`Bake::camera`], screen y stretched by
///   [`Bake::y_scale`], a model's +Y up in the world's +Z, as a glTF model stands on a 2D world's
///   ground. Row `k` turns its front (+Z, as glTF faces) to `k` of `directions` turns
///   counterclockwise from the ground's +X, or from -Y for a tile's pieces ([`Bake::directions`]).
/// - **Framed.** Every cell of every model is framed alike, as [`Bake::frame`] says, so the
///   origin is at the same pixel of each.
/// - **Drawn.** Each pixel averages 4 samples down and 4 × `y_scale` across, of the channels'
///   views, by what the models cover of it. Pixels they don't cover take their covered
///   neighbors' colors at no alpha, so a filtered edge doesn't darken.
/// - **Shadows.** Each model flattened onto the ground along the light, drawn as the model is.
///   So a mask material's holes let light through. A single-sided face turned from the light
///   casts none.
/// - Lights, sky and the shading's own shadows aren't drawn: a lit sprite takes the game's own.
/// - An unlit material's black is lost, as no channel tells it from nothing.
///
/// # Errors
///
/// - `bake.options`: no models or directions, a cell of no pixels or past 1,024 to fit into, no
///   pixels per metre to frame a tile, a stretch outside 0.25 to 16, a scale or tile that isn't
///   positive, or a non-finite angle or light.
/// - `bake.skinned`: a model has a skin, which this doesn't pose.
/// - `bake.empty`: a model draws nothing.
/// - `bake.too_big`: a cell would pass 1,024 pixels, or the rendered cell or sheet 8,192.
/// - As a model's read ([`Context::add_model`](crate::Context::add_model)) fails, and as the
///   renderer starts and renders.
pub fn bake(models: &[&Path], bake: &Bake) -> Result<Baked> {
    let _zone = gg_core::zone!();
    check(models.len(), bake)?;
    let mut read = Vec::with_capacity(models.len());
    for path in models {
        let name = path.display().to_string();
        let (imported, _) = gltf::read_listing(&name, path, &Files::default())?;
        if imported.parts.iter().any(|part| part.skin.is_some()) {
            let message = format!("{name} has a skin, which baking doesn't pose yet");
            return Err(Error::new(codes::BAKE_SKINNED, message));
        }
        read.push(Read {
            name,
            path: path.to_path_buf(),
            imported,
        });
    }
    let framing = match bake.frame {
        Frame::Pivot => Framing::Pivot,
        Frame::Tile(side) => Framing::Tile(side),
    };
    Baker::new("gg-cook bake", bake.cell.min(MOST_CELL))?.draw_all(read, bake, framing)
}

/// `bake.options` for a bake of `models` models as `bake` says, if it can't be drawn.
fn check(models: usize, bake: &Bake) -> Result<()> {
    let positive = |value: f32| value.is_finite() && value > 0.0;
    let problem = if models == 0 {
        Some("baking takes 1 or more models".to_owned())
    } else if bake.directions == 0 {
        Some("baking takes 1 or more directions".to_owned())
    } else if bake.pixels_per_metre.is_none() && (bake.cell == 0 || bake.cell > MOST_CELL) {
        Some(format!(
            "baking fits models into a cell of 1 to 1,024 pixels, not {}",
            bake.cell
        ))
    } else if !bake.pitch.is_finite() || !bake.yaw.is_finite() {
        Some(format!(
            "baking takes finite angles, not pitch {} and yaw {}",
            bake.pitch, bake.yaw
        ))
    } else if bake.light.is_some_and(|light| !light.is_finite()) {
        Some("baking takes a finite light direction".to_owned())
    } else if !bake.y_scale.is_finite() || !(MIN_Y_SCALE..=MAX_Y_SCALE).contains(&bake.y_scale) {
        Some(format!(
            "baking takes a stretch of {MIN_Y_SCALE} to {MAX_Y_SCALE}, not {}",
            bake.y_scale
        ))
    } else if !bake.pixels_per_metre.is_none_or(positive) {
        Some(format!(
            "baking takes a positive scale, not {:?}",
            bake.pixels_per_metre
        ))
    } else if let Frame::Tile(side) = bake.frame {
        if bake.pixels_per_metre.is_none() {
            Some("a tile's framing needs pixels per metre".to_owned())
        } else if !positive(side) {
            Some(format!("a tile is a positive number of metres, not {side}"))
        } else {
            None
        }
    } else {
        None
    };
    match problem {
        Some(message) => Err(Error::new(codes::BAKE_OPTIONS, message)),
        None => Ok(()),
    }
}

/// A model read for a bake.
pub(crate) struct Read {
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    pub(crate) imported: Imported,
}

/// How [`Baker::draw_all`] frames models in a cell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Framing {
    /// As [`Frame::Pivot`]. A skinned part is refused before.
    Pivot,
    /// As [`Frame::Tile`].
    Tile(f32),
    /// Centered on what it draws, both ways. A skinned part draws at rest: its vertices as read,
    /// its node's place ignored, as glTF ignores a skinned mesh's node.
    #[cfg(feature = "dev")]
    Centered,
}

/// A headless renderer and the stores it draws from, kept for many bakes.
///
/// Each model's meshes and textures are removed after it's drawn. Its materials stay, because a
/// renderer's materials are never removed, a few dozen bytes each.
pub(crate) struct Baker {
    renderer: Renderer,
    drawing: Drawing,
    /// The cell it was started for, which thumbnails keep it by.
    #[cfg(feature = "dev")]
    pub(crate) cell: u32,
}

/// A model placed for drawing: each part's place in the model, and the parts that draw a
/// primitive.
struct Placed {
    places: Vec<Mat4>,
    drawn: Vec<(usize, usize)>,
}

impl Placed {
    fn of(imported: &Imported) -> Self {
        // Each part's place in the model, its parent's first.
        let mut places: Vec<Mat4> = Vec::with_capacity(imported.parts.len());
        for part in &imported.parts {
            let own = matrix_of(&part.transform);
            let place = match part.parent {
                Some(parent) => places[parent] * own,
                None => own,
            };
            places.push(place);
        }
        for (place, part) in places.iter_mut().zip(&imported.parts) {
            if part.skin.is_some() {
                *place = Mat4::IDENTITY;
            }
        }
        let drawn = (imported.parts.iter().enumerate())
            .filter_map(|(part, at)| at.primitive.map(|primitive| (part, primitive)))
            .collect();
        Self { places, drawn }
    }
}

/// Where views reach: across and up, unstretched, and from the view's origin.
#[derive(Clone, Copy, Debug)]
struct Extent {
    left: f32,
    right: f32,
    low: f32,
    high: f32,
    reach: f32,
}

impl Default for Extent {
    fn default() -> Self {
        Self {
            left: f32::MAX,
            right: f32::MIN,
            low: f32::MAX,
            high: f32::MIN,
            reach: 0.0,
        }
    }
}

impl Extent {
    fn add(&mut self, seen: Vec3) {
        (self.left, self.right) = (self.left.min(seen.x), self.right.max(seen.x));
        (self.low, self.high) = (self.low.min(seen.y), self.high.max(seen.y));
        self.reach = self.reach.max(seen.length());
    }

    fn merge(&mut self, other: Self) {
        (self.left, self.right) = (self.left.min(other.left), self.right.max(other.right));
        (self.low, self.high) = (self.low.min(other.low), self.high.max(other.high));
        self.reach = self.reach.max(other.reach);
    }
}

/// A cell's framing in the view: its size in pixels, the view's box it shows and the origin's
/// place in it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Shape {
    pixels_per_metre: f32,
    cell: [u32; 2],
    /// The box's middle, across and up, in the view's unstretched units.
    middle: Vec2,
    /// The box's height, in the view's unstretched units. Its width is the cell's across.
    height: f32,
    pivot: Vec2,
}

impl Shape {
    /// The framing `framing` gives cells of models reaching `extent` (`ground`, with the
    /// models' own reach only, for a tile's), seen through `view` as `bake` says.
    fn of(bake: &Bake, framing: Framing, extent: Extent, ground: Extent, view: Mat4) -> Self {
        let stretch = f64::from(bake.y_scale);
        let Some(pixels) = bake.pixels_per_metre else {
            // Fit into the cell, with a margin of a pixel and a half on each side for the
            // averaged edge.
            let margin = 1.0 + 3.0 / f64::from(bake.cell);
            let (across, wide) = match framing {
                Framing::Pivot | Framing::Tile(_) => (
                    0.0,
                    2.0 * f64::from(extent.left)
                        .abs()
                        .max(f64::from(extent.right).abs()),
                ),
                #[cfg(feature = "dev")]
                Framing::Centered => {
                    let (left, right) = (f64::from(extent.left), f64::from(extent.right));
                    ((left + right) / 2.0, right - left)
                }
            };
            let tall = (f64::from(extent.high) - f64::from(extent.low)) * stretch;
            let span = wide.max(tall) * margin;
            let up = (f64::from(extent.low) + f64::from(extent.high)) / 2.0;
            let height = span / stretch;
            return Self {
                pixels_per_metre: (f64::from(bake.cell) / span) as f32,
                cell: [bake.cell; 2],
                middle: Vec2::new(across as f32, up as f32),
                height: height as f32,
                pivot: Vec2::new((-across / span) as f32, (-up / height) as f32),
            };
        };
        let pixels_f64 = f64::from(pixels);
        let down = pixels_f64 * stretch;
        // Whole pixels, but for a part of one that rounding makes. Non-finite values saturate to
        // `u32::MAX` so `Layout::of` rejects them as `bake.too_big` instead of clamping to 0.
        let ceil = |value: f64| -> u32 {
            if !value.is_finite() {
                u32::MAX
            } else {
                (value - 1e-3).ceil().clamp(0.0, f64::from(u32::MAX)) as u32
            }
        };
        let round = |value: f64| -> u32 {
            if !value.is_finite() {
                u32::MAX
            } else {
                value.round().clamp(1.0, f64::from(u32::MAX)) as u32
            }
        };
        match framing {
            Framing::Tile(side) => {
                let mut square = Extent::default();
                for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                    square.add(view.transform_point3(Vec3::new(x, y, 0.0) * side / 2.0));
                }
                let width = round((f64::from(square.right) - f64::from(square.left)) * pixels_f64);
                let floor = round((f64::from(square.high) - f64::from(square.low)) * down);
                let above = ceil((f64::from(ground.high) - f64::from(square.high)) * down);
                let cell = [width, floor.saturating_add(above)];
                let height = (f64::from(cell[1]) / down) as f32;
                let middle = Vec2::new(
                    (square.left + square.right) / 2.0,
                    square.low + height / 2.0,
                );
                Self {
                    pixels_per_metre: pixels,
                    cell,
                    middle,
                    height,
                    pivot: Vec2::new(-middle.x * pixels / width as f32, -middle.y / height),
                }
            }
            Framing::Pivot => {
                let reach_x = f64::from(extent.left)
                    .abs()
                    .max(f64::from(extent.right).abs());
                let half = ceil(reach_x * pixels_f64).saturating_add(MARGIN);
                let up = ceil(f64::from(extent.high).max(0.0) * down).saturating_add(MARGIN);
                let under = ceil(f64::from(-extent.low).max(0.0) * down).saturating_add(MARGIN);
                let cell = [half.saturating_mul(2), up.saturating_add(under)];
                Self {
                    pixels_per_metre: pixels,
                    cell,
                    middle: Vec2::new(
                        0.0,
                        ((f64::from(up) - f64::from(under)) / 2.0 / down) as f32,
                    ),
                    height: (f64::from(cell[1]) / down) as f32,
                    pivot: Vec2::new(
                        0.0,
                        ((f64::from(under) - f64::from(cell[1]) / 2.0) / f64::from(cell[1])) as f32,
                    ),
                }
            }
            #[cfg(feature = "dev")]
            Framing::Centered => unreachable!("thumbnails fit models into their cell"),
        }
    }
}

/// The maps a bake draws beside colors, normals and surfaces.
#[derive(Clone, Copy, Debug, Default)]
struct Extras {
    /// Flattens the world onto the ground along the light.
    squash: Option<Mat4>,
    /// The brightest emission, if any material emits.
    glow: Option<f32>,
    tint: bool,
}

impl Baker {
    /// Starts a renderer for cells `cell` pixels square, as app `app_name`.
    pub(crate) fn new(app_name: &'static str, cell: u32) -> Result<Self> {
        let settings = Settings {
            gpu: gg_renderer::GpuChoice::Best,
            vsync: false,
            uploads: None,
            mesh_shaders: None,
            tracing: gg_renderer::Tracing::Off,
            // Sheets are drawn under the look's lights alone.
            bounce_light: false,
            micromaps: None,
            visibility_buffer: true,
            half_size_occlusion: None,
            upload_budget: DEFAULT_UPLOAD_BUDGET,
            shaders: &[],
            pipeline_cache: None,
            pipeline_cache_file: None,
            capture: None,
            most_skipped: None,
        };
        let side = cell.max(1) * SAMPLES;
        let vulkan = Vulkan::load(app_name, false, false);
        Ok(Self {
            renderer: Renderer::headless(vulkan, &settings, side, side)?,
            drawing: Drawing::default(),
            #[cfg(feature = "dev")]
            cell,
        })
    }

    /// Draws model `name`, `imported` from `path`, as `bake` says and framed as `framing` says.
    ///
    /// Fails as [`bake`] does, except for its options and skins.
    #[cfg(feature = "dev")]
    pub(crate) fn draw(
        &mut self,
        name: &str,
        path: &Path,
        imported: Imported,
        bake: &Bake,
        framing: Framing,
    ) -> Result<Baked> {
        let read = Read {
            name: name.to_owned(),
            path: path.to_path_buf(),
            imported,
        };
        self.draw_all(vec![read], bake, framing)
    }

    /// Draws `models` as `bake` says, framed alike as `framing` says, into one set of sheets, then
    /// removes each from the stores.
    pub(crate) fn draw_all(
        &mut self,
        models: Vec<Read>,
        bake: &Bake,
        framing: Framing,
    ) -> Result<Baked> {
        if bake.directions > MOST_SHEET {
            let message = format!(
                "{} directions cannot fit in an 8,192-pixel sheet",
                bake.directions
            );
            return Err(Error::new(codes::BAKE_TOO_BIG, message));
        }
        let camera = bake.camera();
        let view = Mat4::from_quat(camera.inverse());
        let faces: Vec<Mat4> = (0..bake.directions).map(|k| face(bake, k)).collect();
        let reads = |read: &Read| {
            (read.imported.primitives.iter())
                .map(|primitive| primitive.material)
                .collect::<Vec<gltf::Material>>()
        };
        let peak = (models.iter().flat_map(&reads))
            .flat_map(|material| material.emissive)
            .fold(0.0_f32, f32::max);
        let extras = Extras {
            squash: (bake.light)
                .map(|light| camera * light.normalize_or_zero())
                .filter(|light| light.z > 0.1)
                .map(squash),
            glow: (peak > 0.0).then_some(peak),
            tint: models.iter().flat_map(&reads).any(|material| material.tint),
        };
        // The models' reach over every direction, with their shadows' and without.
        let placed: Vec<Placed> = models
            .iter()
            .map(|read| Placed::of(&read.imported))
            .collect();
        let (mut extent, mut own) = (Extent::default(), Extent::default());
        for (read, placed) in models.iter().zip(&placed) {
            let mut model = Extent::default();
            for &(part, primitive) in &placed.drawn {
                for &position in &read.imported.primitives[primitive].positions {
                    let at = placed.places[part].transform_point3(Vec3::from(position));
                    for face in &faces {
                        model.add((view * *face).transform_point3(at));
                        if let Some(squash) = extras.squash {
                            extent.add((view * squash * *face).transform_point3(at));
                        }
                    }
                }
            }
            if placed.drawn.is_empty() || model.reach.is_nan() || model.reach <= 0.0 {
                return Err(Error::new(
                    codes::BAKE_EMPTY,
                    format!("{} draws nothing", read.name),
                ));
            }
            own.merge(model);
        }
        extent.merge(own);
        if ![
            extent.left,
            extent.right,
            extent.low,
            extent.high,
            extent.reach,
        ]
        .into_iter()
        .all(f32::is_finite)
        {
            return Err(Error::new(
                codes::BAKE_TOO_BIG,
                "a model's bounds overflowed",
            ));
        }
        let shape = Shape::of(bake, framing, extent, own, view);
        let layout = Layout::of(bake, models.len(), shape.cell)?;
        let (viewpoint, span) = frame_viewpoint(shape, layout.rendered, extent.reach)?;

        let stretch = bake.y_scale;
        let rendered = layout.rendered;
        self.renderer.resize(rendered[0], rendered[1]);
        let sampler = Sampler::new(shape.cell, rendered[0], stretch);
        let mut sheets = Sheets::new(&layout, extras);
        for (index, (read, placed)) in models.into_iter().zip(&placed).enumerate() {
            let target = Target {
                viewpoint,
                size: rendered,
                sampler: &sampler,
                view,
                faces: &faces,
                extras,
            };
            for (direction, cell) in self.cells(read, placed, &target)?.iter().enumerate() {
                sheets.place(&layout, cell, index, direction as u32);
            }
        }
        sheets.gutters(&layout);
        Ok(Baked {
            colors: sheets.colors,
            normals: sheets.normals,
            surfaces: sheets.surfaces,
            shadows: sheets.shadows,
            glows: sheets.glows,
            tints: sheets.tints,
            size: layout.size,
            cell: shape.cell,
            gutter: layout.gutter,
            columns: layout.columns,
            directions: bake.directions,
            pixels_per_metre: shape.pixels_per_metre,
            span,
            pivot: shape.pivot,
            glow: peak,
        })
    }

    /// Adds model `read`, draws a cell per direction of it as `target` says, then removes its
    /// meshes and textures.
    fn cells(&mut self, read: Read, placed: &Placed, target: &Target<'_>) -> Result<Vec<Cell>> {
        let Read {
            name,
            path,
            imported,
        } = read;
        let materials: Vec<gltf::Material> = (imported.primitives.iter())
            .map(|primitive| primitive.material)
            .collect();
        let stores = Stores {
            meshes: &mut self.drawing.meshes,
            shaders: &mut self.drawing.shaders,
            textures: &mut self.drawing.textures,
            materials: &mut self.drawing.materials,
        };
        let mut loader = Loader::inline();
        let (nodes, made) = model::add(&name, &path, imported, stores, &mut loader)?;
        let draws_of = |matrix: Mat4| {
            let mut draws = Draws::default();
            for &(part, primitive) in &placed.drawn {
                let place = matrix * placed.places[part];
                draws.push_draw(place, &nodes.draws[primitive], 0);
            }
            draws
        };
        let drawn = self.draw_cells(&name, &mut loader, target, &draws_of, |replaced, pass| {
            for (i, read) in materials.iter().enumerate() {
                let mut material = model::material(read, &made.images);
                match pass {
                    Pass::Glow(peak) => material.emissive /= peak,
                    Pass::Tint => {
                        material.emissive = if read.tint { Vec3::ONE } else { Vec3::ZERO };
                        material.emissive_texture = Sampled::WHITE;
                    }
                }
                replaced.replace(made.materials[i], &material);
            }
        });
        for &mesh in &made.meshes {
            self.drawing.meshes.remove(mesh);
        }
        for &(texture, _) in &made.images {
            self.drawing.textures.remove(texture);
        }
        drawn
    }

    /// Streams what `loader` loads, then draws a cell per direction as `target` says, each of
    /// `draws_of`'s draws through a matrix from the model's space to the view's. `replace` sets
    /// the model's materials for a pass of glow or tint.
    fn draw_cells(
        &mut self,
        name: &str,
        loader: &mut Loader,
        target: &Target<'_>,
        draws_of: &dyn Fn(Mat4) -> Draws,
        replace: impl Fn(&mut Materials, Pass),
    ) -> Result<Vec<Cell>> {
        let Self {
            renderer, drawing, ..
        } = self;
        let Target {
            viewpoint,
            size,
            sampler,
            view,
            faces,
            extras,
        } = *target;
        loader.take(&mut drawing.textures);
        // Everything streamed before the first frame read.
        let still = draws_of(view * faces[0]);
        for frame in 0.. {
            drawing.render(renderer, size, viewpoint, &still, Channel::BaseColor)?;
            if renderer.streaming().is_empty() && loader.pending() == 0 {
                break;
            }
            loader.take(&mut drawing.textures);
            if frame == 1000 {
                return Err(Error::new(
                    codes::BAKE_STREAMING,
                    format!("{name} was still streaming after 1,000 frames"),
                ));
            }
        }
        let mut view_of = |drawing: &mut Drawing, draws: &Draws, channel| {
            drawing.view(renderer, size, viewpoint, draws, channel)
        };
        let mut cells = Vec::with_capacity(faces.len());
        for &face in faces {
            let draws = draws_of(view * face);
            let mut views = Vec::with_capacity(CHANNELS.len());
            for channel in CHANNELS {
                views.push(view_of(drawing, &draws, channel)?);
            }
            let mut cell = Cell::new(sampler.cell);
            cell.average(&views, sampler);
            if let Some(squash) = extras.squash {
                let flat = draws_of(view * squash * face);
                let colors = view_of(drawing, &flat, Channel::BaseColor)?;
                let rough = view_of(drawing, &flat, Channel::Roughness)?;
                let alpha = sampler.share(&[&colors, &rough]);
                cell.shadows = Some(alpha.iter().flat_map(|&a| [0, 0, 0, a]).collect());
            }
            cells.push(cell);
        }
        if let Some(peak) = extras.glow {
            replace(&mut drawing.materials, Pass::Glow(peak));
            for (cell, &face) in cells.iter_mut().zip(faces) {
                let emitted = view_of(drawing, &draws_of(view * face), Channel::Emissive)?;
                cell.glows = Some(sampler.glow(&emitted));
            }
        }
        if extras.tint {
            replace(&mut drawing.materials, Pass::Tint);
            for (cell, &face) in cells.iter_mut().zip(faces) {
                let tinted = view_of(drawing, &draws_of(view * face), Channel::Emissive)?;
                let alpha = sampler.share(&[&tinted]);
                cell.tints = Some(alpha.iter().flat_map(|&a| [255, 255, 255, a]).collect());
            }
        }
        for cell in &mut cells {
            cell.bleed();
        }
        Ok(cells)
    }
}

/// What a model's cells are drawn into and how.
#[derive(Clone, Copy)]
struct Target<'a> {
    viewpoint: Viewpoint,
    /// The renderer's size in pixels.
    size: [u32; 2],
    sampler: &'a Sampler,
    view: Mat4,
    faces: &'a [Mat4],
    extras: Extras,
}

/// A pass with the model's materials replaced.
#[derive(Clone, Copy, Debug)]
enum Pass {
    /// Emission divided by the brightest's.
    Glow(f32),
    /// Emission white on tint materials, black on the rest.
    Tint,
}

/// Builds the orthographic viewpoint and cell span for `shape`, rendered at `rendered` pixels,
/// with vertices within `extent_reach` of the origin.
///
/// Fails with `bake.empty` for a zero or subnormal span, or `bake.too_big` if the projection or
/// span overflows `f32`.
fn frame_viewpoint(
    shape: Shape,
    rendered: [u32; 2],
    extent_reach: f32,
) -> Result<(Viewpoint, f32)> {
    let reach = extent_reach * 1.01 + 1e-3;
    let span = shape.cell[0] as f32 / shape.pixels_per_metre;
    let aspect = rendered[0] as f32 / rendered[1] as f32;
    let right = (shape.height / 2.0) * aspect;
    let projection = Projection::Orthographic {
        height: shape.height,
        near: -reach,
        far: reach,
    };
    let overflowed = !reach.is_finite()
        || !(2.0 * reach).is_finite()
        || !span.is_finite()
        || !right.is_finite()
        || shape.height.is_infinite();
    if overflowed {
        return Err(Error::new(
            codes::BAKE_TOO_BIG,
            "the bake's projection or span overflowed",
        ));
    }
    if !projection.projects()
        || !right.is_normal()
        || right <= 0.0
        || !shape.pixels_per_metre.is_finite()
        || shape.pixels_per_metre <= 0.0
        || span <= 0.0
        || !shape.middle.is_finite()
        || !shape.pivot.is_finite()
    {
        return Err(Error::new(
            codes::BAKE_EMPTY,
            "the models have no visible span to bake",
        ));
    }
    let viewpoint = Viewpoint {
        position: DVec3::new(f64::from(shape.middle.x), f64::from(shape.middle.y), 0.0),
        rotation: Quat::IDENTITY,
        projection,
    };
    Ok((viewpoint, span))
}

/// From the model's space (+Y up, facing +Z) to the world's, its front turned to row `k`'s
/// direction on the ground (+Z up).
fn face(bake: &Bake, k: u32) -> Mat4 {
    let turned = k as f32 / bake.directions as f32 * TAU;
    // Standing: the model's +Y up the ground's +Z, its front (+Z) to the ground's -Y, a quarter
    // turn clockwise from +X. A sprite's row 0 then turns to face +X; a tile's piece stays as
    // modeled, its quadrants where they were made.
    let start = match bake.frame {
        Frame::Pivot => FRAC_PI_2,
        Frame::Tile(_) => 0.0,
    };
    let standing = Quat::from_rotation_x(FRAC_PI_2);
    Mat4::from_quat(Quat::from_rotation_z(turned + start) * standing)
}

/// Flattens the world onto the ground (z = 0) along `light`, toward it, with z above 0.
///
/// A thousandth of each point's height is kept, so the matrix inverts and triangles keep their
/// winding: a face toward the light stays a front seen from above.
fn squash(light: Vec3) -> Mat4 {
    Mat4::from_cols(
        Vec4::X,
        Vec4::Y,
        Vec4::new(-light.x / light.z, -light.y / light.z, 1e-3, 0.0),
        Vec4::W,
    )
}

/// `transform`'s matrix in `f32`, as a model's parts are near its origin.
fn matrix_of(transform: &Transform) -> Mat4 {
    Mat4::from_scale_rotation_translation(
        transform.scale,
        transform.rotation,
        transform.translation.as_vec3(),
    )
}

/// Where cells go in the sheets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    cell: [u32; 2],
    gutter: u32,
    columns: u32,
    directions: u32,
    size: [u32; 2],
    rendered: [u32; 2],
}

impl Layout {
    /// The layout of `models` models' cells of `cell` pixels, as `bake` says.
    ///
    /// Fails with `bake.too_big` past [`MOST_CELL`] or [`MOST_SHEET`].
    fn of(bake: &Bake, models: usize, cell: [u32; 2]) -> Result<Self> {
        if cell[0] == 0 || cell[1] == 0 || cell[0] > MOST_CELL || cell[1] > MOST_CELL {
            let message = format!(
                "cells would be {}×{} pixels, past 1,024: take fewer pixels per metre",
                cell[0], cell[1]
            );
            return Err(Error::new(codes::BAKE_TOO_BIG, message));
        }
        let rendered_width =
            (f64::from(cell[0]) * f64::from(SAMPLES) * f64::from(bake.y_scale) - 1e-3).ceil();
        let rendered_height = u64::from(cell[1]) * u64::from(SAMPLES);
        if !rendered_width.is_finite()
            || rendered_width < 1.0
            || rendered_width > f64::from(MOST_SHEET)
            || rendered_height == 0
            || rendered_height > u64::from(MOST_SHEET)
        {
            let message = format!(
                "the rendered cell would be {}×{} pixels, past 8,192: take a smaller cell or \
                 y_scale",
                rendered_width.clamp(0.0, u64::MAX as f64) as u64,
                rendered_height
            );
            return Err(Error::new(codes::BAKE_TOO_BIG, message));
        }
        let models = models as u64;
        let columns = match u64::from(bake.columns) {
            0 => models,
            columns => columns.min(models),
        };
        let rows = models
            .div_ceil(columns)
            .saturating_mul(u64::from(bake.directions));
        let gutter = u64::from(bake.gutter).saturating_mul(2);
        let size = [
            columns.saturating_mul(u64::from(cell[0]).saturating_add(gutter)),
            rows.saturating_mul(u64::from(cell[1]).saturating_add(gutter)),
        ];
        if size.iter().any(|&side| side > u64::from(MOST_SHEET)) {
            let message = format!(
                "the sheets would be {}×{} pixels, past 8,192: take fewer columns, models or \
                 pixels per metre",
                size[0], size[1]
            );
            return Err(Error::new(codes::BAKE_TOO_BIG, message));
        }
        Ok(Self {
            cell,
            gutter: bake.gutter,
            columns: columns as u32,
            directions: bake.directions,
            size: size.map(|side| side as u32),
            rendered: [rendered_width as u32, rendered_height as u32],
        })
    }

    fn at(&self, model: usize, direction: u32) -> [u32; 2] {
        let columns = self.columns as usize;
        let row = (model / columns) as u32 * self.directions + direction;
        let column = (model % columns) as u32;
        let [width, height] = self.cell.map(|side| side + 2 * self.gutter);
        [self.gutter + column * width, self.gutter + row * height]
    }
}

/// How the renderer's pixels average into a cell's: each of the cell's columns' rendered
/// columns and their shares of it, and [`SAMPLES`] rendered rows a row.
struct Sampler {
    cell: [u32; 2],
    /// The rendered image's width.
    width: usize,
    columns: Vec<Vec<(usize, f32)>>,
}

impl Sampler {
    /// Rendered columns for a cell `cell` pixels, the image `width` wide, with screen y stretched
    /// by `stretch`: the image is drawn at one scale both ways, so a pixel's samples are
    /// 4 × `stretch` across, centered.
    fn new(cell: [u32; 2], width: u32, stretch: f32) -> Self {
        let per = SAMPLES as f32 * stretch;
        let offset = (width as f32 - cell[0] as f32 * per) / 2.0;
        let columns = (0..cell[0])
            .map(|x| {
                let (from, to) = (offset + x as f32 * per, offset + (x + 1) as f32 * per);
                let first = from.floor().max(0.0) as usize;
                let last = (to.ceil() as usize).min(width as usize);
                (first..last)
                    .filter_map(|column| {
                        let left = from.max(column as f32);
                        let right = to.min(column as f32 + 1.0);
                        (right - left > 1e-4).then_some((column, right - left))
                    })
                    .collect()
            })
            .collect();
        Self {
            cell,
            width: width as usize,
            columns,
        }
    }

    /// Cell pixel `x`, `y`'s samples: their byte offsets in a rendered image, and weights.
    fn samples(&self, x: usize, y: usize) -> impl Iterator<Item = (usize, f32)> + '_ {
        let n = SAMPLES as usize;
        (0..n).flat_map(move |sy| {
            (self.columns[x].iter())
                .map(move |&(column, weight)| (((y * n + sy) * self.width + column) * 4, weight))
        })
    }

    /// Each pixel's share, 0 to 255, where any of `views` isn't black.
    fn share(&self, views: &[&[u8]]) -> Vec<u8> {
        let [width, height] = self.cell.map(|side| side as usize);
        let mut alpha = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                let (mut covered, mut all) = (0.0, 0.0);
                for (at, weight) in self.samples(x, y) {
                    all += weight;
                    if views.iter().any(|view| view[at..at + 3] != [0, 0, 0]) {
                        covered += weight;
                    }
                }
                alpha.push(byte(covered / all));
            }
        }
        alpha
    }

    /// The glow sheet's cell of emission view `emitted`: the mean light where it isn't black,
    /// sRGB-encoded, alpha its share.
    fn glow(&self, emitted: &[u8]) -> Vec<u8> {
        let [width, height] = self.cell.map(|side| side as usize);
        let mut glow = Vec::with_capacity(width * height * 4);
        for y in 0..height {
            for x in 0..width {
                let (mut light, mut covered, mut all) = (Vec3::ZERO, 0.0, 0.0);
                for (at, weight) in self.samples(x, y) {
                    all += weight;
                    if emitted[at..at + 3] != [0, 0, 0] {
                        light += decoded(&emitted[at..at + 3]) * weight;
                        covered += weight;
                    }
                }
                if covered == 0.0 {
                    glow.extend([0; 4]);
                    continue;
                }
                let light = light / covered;
                let [r, g, b] = light
                    .to_array()
                    .map(|channel| byte(linear_to_srgb(channel)));
                glow.extend([r, g, b, byte(covered / all)]);
            }
        }
        glow
    }
}

/// An sRGB-encoded color's bytes, decoded to linear.
fn decoded(bytes: &[u8]) -> Vec3 {
    let srgb = Vec3::new(bytes[0].into(), bytes[1].into(), bytes[2].into()) / 255.0;
    Vec3::new(
        srgb_to_linear(srgb.x),
        srgb_to_linear(srgb.y),
        srgb_to_linear(srgb.z),
    )
}

/// 0 to 1 as 0 to 255.
fn byte(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// The renderer's stores a bake draws from, and the uploads they make.
#[derive(Default)]
struct Drawing {
    meshes: Meshes,
    shaders: Shaders,
    textures: Textures,
    materials: Materials,
    scene: Scene,
    uploads: Uploads,
}

impl Drawing {
    /// Renders `draws` seen from `viewpoint` into the renderer's image of `size` pixels, showing
    /// `channel` of shading, on black.
    fn render(
        &mut self,
        renderer: &mut Renderer,
        size: [u32; 2],
        viewpoint: Viewpoint,
        draws: &Draws,
        channel: Channel,
    ) -> Result<()> {
        let Self {
            meshes,
            shaders,
            textures,
            materials,
            scene,
            uploads,
        } = self;
        uploads.take(meshes, shaders, textures, materials);
        uploads.take_scene(scene);
        let none = Draws::default();
        let data = RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            tonemapper: Tonemapper::None,
            display: Default::default(),
            antialiasing: Antialiasing::None,
            render_scale: 1.0,
            exposure: 1.0,
            auto_exposure: None,
            from_viewport: false,
            time: 0.0,
            lights: &[],
            sky: None,
            atmosphere: None,
            bloom: 0.0,
            color_grading: ColorGrading::IDENTITY,
            ambient_occlusion: None,
            bounce_light: None,
            fog: None,
            reflections: None,
            depth_of_field: None,
            motion_blur: None,
            shadow_quality: gg_renderer::ShadowQuality::default(),
            lens: Lens::NONE,
            view_blur: 0.0,
            viewport: Viewport {
                origin: [0, 0],
                size,
            },
            viewpoint,
            origin: DVec3::ZERO,
            cut: true,
            uploads,
            draws,
            canvas: &none,
            picks: &[],
            read_picks: false,
            outline: None,
            read_view: false,
            list_images: false,
            pixels: None,
            view_mode: Some(ViewMode::Shading(channel)),
        };
        // A headless renderer renders every frame but one that GPU memory has no room for, which
        // would leave the last frame's image to read back.
        if !renderer.render(data)? {
            let message = "GPU memory has no room for a frame of the bake";
            return Err(Error::new(
                gg_renderer::gpu_codes::GPU_OUT_OF_MEMORY,
                message,
            ));
        }
        Ok(())
    }

    /// [`render`](Self::render)'s image, read back.
    fn view(
        &mut self,
        renderer: &mut Renderer,
        size: [u32; 2],
        viewpoint: Viewpoint,
        draws: &Draws,
        channel: Channel,
    ) -> Result<Vec<u8>> {
        self.render(renderer, size, viewpoint, draws, channel)?;
        Ok(renderer
            .read_back()?
            .expect("a headless renderer reads back"))
    }
}

/// A cell's maps as they're averaged, RGBA8 rows.
struct Cell {
    width: usize,
    colors: Vec<u8>,
    normals: Vec<u8>,
    surfaces: Vec<u8>,
    shadows: Option<Vec<u8>>,
    glows: Option<Vec<u8>>,
    tints: Option<Vec<u8>>,
    /// Whether any sample covers each pixel.
    covered: Vec<bool>,
}

impl Cell {
    fn new(size: [u32; 2]) -> Self {
        let [width, height] = size.map(|side| side as usize);
        let pixels = width * height;
        Self {
            width,
            colors: vec![0; pixels * 4],
            normals: [128, 128, 255, 255].repeat(pixels),
            surfaces: [255, 255, 0, 255].repeat(pixels),
            shadows: None,
            glows: None,
            tints: None,
            covered: vec![false; pixels],
        }
    }

    /// Averages a direction's `views`, one per [`CHANNELS`] entry, as `sampler` says.
    ///
    /// A sample is covered where the normal view isn't black, as an encoded unit normal never is,
    /// or the base color isn't. An unlit material shows black but for its base color: its sample
    /// takes the flat normal (+Z) and the default surface, as a sprite's missing maps do. So a
    /// black unlit sample is lost.
    fn average(&mut self, views: &[Vec<u8>], sampler: &Sampler) {
        let [normals, colors, occlusion, roughness, metalness] = views else {
            unreachable!("a view per channel");
        };
        let height = self.covered.len() / self.width;
        for y in 0..height {
            for x in 0..self.width {
                let (mut covered, mut all) = (0.0, 0.0);
                let (mut color, mut normal, mut surface) = (Vec3::ZERO, Vec3::ZERO, Vec3::ZERO);
                for (at, weight) in sampler.samples(x, y) {
                    all += weight;
                    let seen = &normals[at..at + 3];
                    let base = &colors[at..at + 3];
                    let unlit = seen == [0, 0, 0];
                    if unlit && base == [0, 0, 0] {
                        continue;
                    }
                    covered += weight;
                    color += decoded(base) * weight;
                    if unlit {
                        normal += Vec3::Z * weight;
                        surface += Vec3::new(1.0, 1.0, 0.0) * weight;
                        continue;
                    }
                    let unit = |bytes: &[u8]| {
                        Vec3::new(bytes[0].into(), bytes[1].into(), bytes[2].into()) / 255.0
                    };
                    // Normalize each quantized 8-bit normal sample so a flat tilted face has unit
                    // mean length and only genuine sub-texel normal spread widens roughness.
                    normal += (unit(seen) * 2.0 - Vec3::ONE).normalize_or(Vec3::Z) * weight;
                    surface += Vec3::new(
                        f32::from(occlusion[at]),
                        f32::from(roughness[at]),
                        f32::from(metalness[at]),
                    ) / 255.0
                        * weight;
                }
                if covered == 0.0 {
                    continue;
                }
                let pixel = y * self.width + x;
                let at = pixel * 4;
                let color = color / covered;
                self.colors[at..at + 4].copy_from_slice(&[
                    byte(linear_to_srgb(color.x)),
                    byte(linear_to_srgb(color.y)),
                    byte(linear_to_srgb(color.z)),
                    byte(covered / all),
                ]);
                let mean_normal = normal / covered;
                let normal = mean_normal.normalize_or(Vec3::Z) * 0.5 + Vec3::splat(0.5);
                self.normals[at..at + 3].copy_from_slice(&normal.to_array().map(byte));
                let mut surface = surface / covered;
                surface.y = gg_renderer::widen_roughness(surface.y, mean_normal.to_array());
                self.surfaces[at..at + 3].copy_from_slice(&surface.to_array().map(byte));
                self.covered[pixel] = true;
            }
        }
    }

    /// Gives each pixel no sample covers its covered neighbors' mean color, normal and surface,
    /// at no alpha, twice outward. A linear sampler between an edge's pixel and its uncovered
    /// neighbor then blends toward the edge's color instead of black.
    fn bleed(&mut self) {
        let height = self.covered.len() / self.width;
        for _ in 0..2 {
            let filled = self.covered.clone();
            let mut grown = Vec::new();
            for y in 0..height {
                for x in 0..self.width {
                    if filled[y * self.width + x] {
                        continue;
                    }
                    let mut sums = [[0u32; 3]; 3];
                    let mut count = 0;
                    for (dx, dy) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                        let (nx, ny) = (x as isize + dx, y as isize + dy);
                        if nx < 0 || ny < 0 || nx >= self.width as isize || ny >= height as isize {
                            continue;
                        }
                        let near = ny as usize * self.width + nx as usize;
                        if !filled[near] {
                            continue;
                        }
                        count += 1;
                        for (sum, sheet) in sums.iter_mut().zip(self.sheets()) {
                            for (sum, &byte) in sum.iter_mut().zip(&sheet[near * 4..near * 4 + 3]) {
                                *sum += u32::from(byte);
                            }
                        }
                    }
                    if count > 0 {
                        grown.push((y * self.width + x, sums.map(|sum| sum.map(|s| s / count))));
                    }
                }
            }
            for (pixel, means) in grown {
                let at = pixel * 4;
                for (sheet, mean) in [&mut self.colors, &mut self.normals, &mut self.surfaces]
                    .into_iter()
                    .zip(means)
                {
                    for (byte, mean) in sheet[at..at + 3].iter_mut().zip(mean) {
                        *byte = mean as u8;
                    }
                }
                // Filled for the next pass, still uncovered: its alpha stays 0.
                self.covered[pixel] = true;
            }
        }
    }

    fn sheets(&self) -> [&[u8]; 3] {
        [&self.colors, &self.normals, &self.surfaces]
    }
}

/// The sheets cells are placed into, RGBA8 rows.
struct Sheets {
    width: usize,
    colors: Vec<u8>,
    normals: Vec<u8>,
    surfaces: Vec<u8>,
    shadows: Option<Vec<u8>>,
    glows: Option<Vec<u8>>,
    tints: Option<Vec<u8>>,
}

impl Sheets {
    /// Empty sheets: clear colors, flat normals and the default surface, as a sprite's missing
    /// maps have.
    fn new(layout: &Layout, extras: Extras) -> Self {
        let pixels = layout.size[0] as usize * layout.size[1] as usize;
        let clear = || vec![0; pixels * 4];
        Self {
            width: layout.size[0] as usize,
            colors: clear(),
            normals: [128, 128, 255, 255].repeat(pixels),
            surfaces: [255, 255, 0, 255].repeat(pixels),
            shadows: extras.squash.map(|_| clear()),
            glows: extras.glow.map(|_| clear()),
            tints: extras.tint.then(clear),
        }
    }

    fn all(&mut self) -> impl Iterator<Item = &mut Vec<u8>> {
        [&mut self.colors, &mut self.normals, &mut self.surfaces]
            .into_iter()
            .chain(
                [&mut self.shadows, &mut self.glows, &mut self.tints]
                    .into_iter()
                    .flatten(),
            )
    }

    /// Copies `cell` to model `model`'s cell facing `direction`.
    fn place(&mut self, layout: &Layout, cell: &Cell, model: usize, direction: u32) {
        let [left, top] = layout.at(model, direction).map(|at| at as usize);
        let row = cell.width * 4;
        let width = self.width;
        let maps = [
            Some(&cell.colors),
            Some(&cell.normals),
            Some(&cell.surfaces),
            cell.shadows.as_ref(),
            cell.glows.as_ref(),
            cell.tints.as_ref(),
        ];
        let sheets = [
            Some(&mut self.colors),
            Some(&mut self.normals),
            Some(&mut self.surfaces),
            self.shadows.as_mut(),
            self.glows.as_mut(),
            self.tints.as_mut(),
        ];
        for (sheet, map) in sheets.into_iter().zip(maps) {
            let (Some(sheet), Some(map)) = (sheet, map) else {
                continue;
            };
            for (y, line) in map.chunks_exact(row).enumerate() {
                let at = ((top + y) * width + left) * 4;
                sheet[at..at + row].copy_from_slice(line);
            }
        }
    }

    /// Fills each cell's gutter with its nearest edge pixel, in every sheet.
    fn gutters(&mut self, layout: &Layout) {
        let gutter = layout.gutter as usize;
        if gutter == 0 {
            return;
        }
        let [cell_width, cell_height] = layout.cell.map(|side| side as usize);
        let [columns, rows] = [
            layout.size[0] as usize / (cell_width + 2 * gutter),
            layout.size[1] as usize / (cell_height + 2 * gutter),
        ];
        let width = self.width;
        for sheet in self.all() {
            for row in 0..rows {
                for column in 0..columns {
                    let left = column * (cell_width + 2 * gutter);
                    let top = row * (cell_height + 2 * gutter);
                    for y in 0..cell_height + 2 * gutter {
                        let from_y = top + y.clamp(gutter, gutter + cell_height - 1);
                        for x in 0..cell_width + 2 * gutter {
                            let inside = (gutter..gutter + cell_width).contains(&x)
                                && (gutter..gutter + cell_height).contains(&y);
                            if inside {
                                continue;
                            }
                            let from_x = left + x.clamp(gutter, gutter + cell_width - 1);
                            let from = (from_y * width + from_x) * 4;
                            let to = ((top + y) * width + left + x) * 4;
                            sheet.copy_within(from..from + 4, to);
                        }
                    }
                }
            }
        }
    }
}

/// `pixels`, RGBA8 rows `size` across and down, as a PNG.
///
/// # Panics
///
/// - `pixels` aren't `size`'s RGBA8.
pub fn png(pixels: &[u8], size: [u32; 2]) -> Vec<u8> {
    let mut file = Vec::new();
    let mut encoder = png::Encoder::new(&mut file, size[0], size[1]);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .expect("a PNG's header writes to memory");
    writer
        .write_image_data(pixels)
        .expect("pixels of the PNG's size");
    writer.finish().expect("a PNG finishes in memory");
    file
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_rejects_bad_y_scale_and_non_finite_angles_or_light() {
        for bad in [0.0, -1.0, 0.1, 16.5, f32::NAN, f32::INFINITY] {
            let bake = Bake {
                y_scale: bad,
                ..Bake::default()
            };
            let error = check(1, &bake).expect_err("bad y_scale refused");
            assert_eq!(error.code(), codes::BAKE_OPTIONS, "y_scale={bad}");
        }
        for good in [MIN_Y_SCALE, 1.0, 2.0, MAX_Y_SCALE] {
            let bake = Bake {
                y_scale: good,
                ..Bake::default()
            };
            check(1, &bake).expect("valid y_scale accepted");
        }
        for bake in [
            Bake {
                pitch: f32::NAN,
                ..Bake::default()
            },
            Bake {
                yaw: f32::INFINITY,
                ..Bake::default()
            },
            Bake {
                light: Some(Vec3::new(0.0, f32::NAN, 1.0)),
                ..Bake::default()
            },
        ] {
            let error = check(1, &bake).expect_err("non-finite bake option refused");
            assert_eq!(error.code(), codes::BAKE_OPTIONS);
        }
    }

    #[test]
    fn layout_rejects_gutter_overflow_and_oversized_rendered_cell() {
        for gutter in [u32::MAX, u32::MAX / 2, u32::MAX / 2 + 1, MOST_SHEET] {
            let bake = Bake {
                gutter,
                ..Bake::default()
            };
            let error = Layout::of(&bake, 1, [64, 64]).expect_err("gutter overflow refused");
            assert_eq!(error.code(), codes::BAKE_TOO_BIG, "gutter={gutter}");
        }

        let many_dirs = Bake {
            directions: u32::MAX,
            ..Bake::default()
        };
        let error = Layout::of(&many_dirs, 1, [64, 64]).expect_err("directions overflow refused");
        assert_eq!(error.code(), codes::BAKE_TOO_BIG);

        let wide_render = Bake {
            y_scale: 3.0,
            directions: 1,
            ..Bake::default()
        };
        let error = Layout::of(&wide_render, 1, [MOST_CELL, MOST_CELL])
            .expect_err("rendered width past 8192 refused");
        assert_eq!(error.code(), codes::BAKE_TOO_BIG);

        let max_render = Bake {
            y_scale: 2.0,
            directions: 1,
            ..Bake::default()
        };
        let layout = Layout::of(&max_render, 1, [MOST_CELL, MOST_CELL])
            .expect("rendered width 8192 accepted");
        assert_eq!(layout.rendered, [MOST_SHEET, MOST_CELL * SAMPLES]);
    }

    #[test]
    fn shape_saturates_instead_of_overflowing_u32_cells() {
        let extent = Extent {
            left: -10.0,
            right: 10.0,
            low: -10.0,
            high: 10.0,
            reach: 20.0,
        };
        let view = Mat4::from_quat(Bake::default().camera().inverse());
        for pixels_per_metre in [1e20_f32, f32::MAX] {
            let pivot_bake = Bake {
                pixels_per_metre: Some(pixels_per_metre),
                y_scale: MAX_Y_SCALE,
                directions: 1,
                ..Bake::default()
            };
            let shape = Shape::of(&pivot_bake, Framing::Pivot, extent, extent, view);
            let error = Layout::of(&pivot_bake, 1, shape.cell)
                .expect_err("saturated pivot cell refused as too big");
            assert_eq!(error.code(), codes::BAKE_TOO_BIG);

            let tile_bake = Bake {
                frame: Frame::Tile(10.0),
                ..pivot_bake
            };
            let shape = Shape::of(&tile_bake, Framing::Tile(10.0), extent, extent, view);
            let error = Layout::of(&tile_bake, 1, shape.cell)
                .expect_err("saturated tile cell refused as too big");
            assert_eq!(error.code(), codes::BAKE_TOO_BIG);
        }
    }

    #[test]
    fn frame_viewpoint_rejects_subnormal_height_and_projection_overflows() {
        let base = Shape {
            pixels_per_metre: 64.0,
            cell: [64, 64],
            middle: Vec2::ZERO,
            height: 1.0,
            pivot: Vec2::ZERO,
        };
        let rendered = [256, 256];
        let (viewpoint, span) = frame_viewpoint(base, rendered, 2.0).expect("valid viewpoint");
        assert!(viewpoint.projection.projects());
        assert!((span - 1.0).abs() < 1e-6);

        // Positive subnormal height fails `Projection::projects()` without panicking.
        let subnormal = Shape {
            height: f32::MIN_POSITIVE / 4.0,
            ..base
        };
        let err = frame_viewpoint(subnormal, rendered, 1.0).expect_err("subnormal height refused");
        assert_eq!(err.code(), codes::BAKE_EMPTY);

        // Near/far overflow (either `reach` or `2 * reach`).
        for huge_reach in [f32::MAX / 1.005, f32::MAX / 1.5] {
            let err =
                frame_viewpoint(base, rendered, huge_reach).expect_err("overflowing reach refused");
            assert_eq!(err.code(), codes::BAKE_TOO_BIG);
        }

        // Tiny `pixels_per_metre` overflows `span` and `right = (height / 2) * aspect`.
        let tiny_ppm = Shape {
            pixels_per_metre: f32::MIN_POSITIVE,
            cell: [6, 6],
            height: 3.19e37,
            ..base
        };
        let err =
            frame_viewpoint(tiny_ppm, [384, 24], 1.0).expect_err("overflowing span/right refused");
        assert_eq!(err.code(), codes::BAKE_TOO_BIG);
    }

    /// Supersampled baking widens roughness by sub-texel normal spread (Toksvig) on curved/beveled
    /// pixels while keeping flat tilted faces at their exact roughness.
    #[test]
    fn average_widens_roughness_by_supersampled_normal_spread() {
        let sampler = Sampler::new([2, 1], 8, 1.0);
        let mut normals = vec![0u8; 8 * 4 * 4];
        let colors = [200, 200, 200, 255].repeat(8 * 4);
        let occlusion = [255, 255, 255, 255].repeat(8 * 4);
        let roughness = [51, 51, 51, 255].repeat(8 * 4);
        let metalness = [255, 255, 255, 255].repeat(8 * 4);
        // Left output texel (x in 0..4): uniform 45° tilted flat face ([38, 128, 218]).
        // Right output texel (x in 4..8): half -30° ([64, 128, 238]), half +30° ([191, 128, 238]).
        for y in 0..4 {
            for x in 0..8 {
                let at = (y * 8 + x) * 4;
                let n = if x < 4 {
                    [38, 128, 218, 255]
                } else if x < 6 {
                    [64, 128, 238, 255]
                } else {
                    [191, 128, 238, 255]
                };
                normals[at..at + 4].copy_from_slice(&n);
            }
        }
        let mut cell = Cell::new([2, 1]);
        cell.average(
            &[normals, colors, occlusion, roughness, metalness],
            &sampler,
        );
        assert_eq!(cell.surfaces[1], 51, "flat tilted face keeps its roughness");
        assert!(
            cell.surfaces[5].abs_diff(181) <= 3,
            "±30° bevel pixel widens roughness from 51 to ~181, got {}",
            cell.surfaces[5]
        );
    }
}
