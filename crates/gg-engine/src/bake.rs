//! Sprites baked from 3D models: models drawn from each of several directions into sheets of their
//! colors, normals and surface, and of their shadows, glow and tint, for lit
//! [`Billboard`](crate::Billboard) sprites seen as a look sees them (ARCHITECTURE.md's Art).
//!
//! The cooker's `bake` command writes the sheets as PNGs. Each sheet has a column per model and a
//! row per direction, every cell one size. Models with clips lay a cell per frame instead, clip by
//! clip, for a [`Flipbook`](crate::Flipbook) to play. Every sheet has the color sheet's size, as a
//! lit sprite's maps must ([`Sprite::normal_map`]).

mod ink;
mod kept;
mod pose;
mod source;
mod studio;
mod window;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::f32::consts::{FRAC_PI_2, TAU};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::thread::ScopedJoinHandle;

use gg_core::math::libm;
use gg_core::math::{DVec3, Mat4, Quat, Vec2, Vec3, Vec4, linear_to_srgb, srgb_to_linear};
use gg_core::{Error, Result};
#[cfg(doc)]
use gg_renderer::Sprite;
use gg_renderer::{
    Antialiasing, Channel, ColorGrading, DEFAULT_UPLOAD_BUDGET, Draws, Lens, Materials, Meshes,
    Projection, RenderData, Renderer, Sampled, Scene, Settings, Shaders, SkyImage, Texels, Texture,
    Textures, Tonemapper, Tracing, Uploads, ViewMode, Viewpoint, Viewport, Vulkan,
};
use serde::{Deserialize, Serialize};

pub use ink::Ink;
use ink::Lines;
use kept::Kept;
use source::{Meshed, Source};
pub use studio::Studio;
use window::{Framed, Grid, Window};

#[cfg(feature = "dev")]
use crate::Transform;
use crate::codes;
use crate::gltf;
#[cfg(feature = "dev")]
use crate::gltf::Imported;
use crate::jobs;
use crate::loader::Loader;
use crate::model::{self, Stores};
use crate::modeler::{self, Modeled};

/// How [`bake`] draws models.
#[derive(Clone, Debug, PartialEq)]
pub struct Bake {
    /// The directions each model faces, a row each: row `k` faces `k` of `directions` turns
    /// counterclockwise from `front`, seen from above. A [`Frame::Tile`] or [`Frame::Strip`]
    /// bake's rows turn from the model as made instead, its front to the ground's -Y, so row 0
    /// lies on the grid as modeled.
    pub directions: u32,
    /// Where row 0 faces, in radians counterclockwise from the ground's +X. At -π/2 it's the model
    /// as made.
    pub front: f32,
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
    /// shadow sheet is drawn, unless the view is too level to see the ground.
    pub light: Option<Vec3>,
    /// The light painted into the colors. `None` leaves them the materials' base colors.
    pub studio: Option<Studio>,
    /// The lines round shapes. `None` draws none.
    pub ink: Option<Ink>,
    /// Whether the maps that a game's lights shade a sprite by are drawn, its normals and surface.
    /// Art in plain colors that no light shades does without.
    pub lit: bool,
    /// Whether a height sheet is drawn of ground that's `per_pixel`, seen from straight above.
    pub height: bool,
    /// Frames a second drawn of a model's clips.
    pub rate: f32,
    /// The clips drawn, by name and in this order, of each model that has them. All if empty. One
    /// is drawn at a rate of its own as `idle@6`, 6 frames a second, and as so many frames in all as
    /// `walk:4`.
    pub clips: Vec<String>,
    /// Whether models stand, their clips left out: as their `idle` clip starts, or as made without one.
    pub still: bool,
    /// Pixels round each cell that repeat its edge, so a filtered or mipmapped sheet doesn't
    /// bleed one cell into the next.
    pub gutter: u32,
    /// Models across the sheet before the next row of them, each a column of `directions`
    /// cells; 0 for all in one row. For models with clips, cells across, 0 for about as many as
    /// make the sheet square.
    pub columns: u32,
}

impl Default for Bake {
    /// Eight directions of 128-pixel cells, seen as classic isometric games see, framed round the
    /// models' origin, no shadow and no gutters.
    fn default() -> Self {
        Self {
            directions: 8,
            front: 0.0,
            cell: 128,
            pitch: std::f32::consts::FRAC_PI_6,
            yaw: std::f32::consts::FRAC_PI_4,
            y_scale: 1.0,
            pixels_per_metre: None,
            frame: Frame::Pivot,
            light: None,
            studio: None,
            ink: None,
            lit: true,
            height: false,
            rate: 12.0,
            clips: Vec::new(),
            still: false,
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
    ///
    /// Seen level, as a platformer is, the square stands on the origin instead, as a wall's, what
    /// rises above it is cut too, and the pivot is its middle.
    Tile(f32),
    /// A backdrop's layer this many metres wide, centered on the origin, that repeats across. What
    /// reaches past one side comes back in at the other. It needs pixels per metre.
    Strip(f32),
}

/// A clip as a sheet's cells play it.
#[derive(Clone, Debug, PartialEq)]
pub struct Motion {
    /// The model it's of, by its place among those baked.
    pub model: usize,
    /// Its name, or empty for a model without clips, which has a cell.
    pub name: String,
    /// Its first cell facing row 0, counted row by row. Direction `k`'s cells start `k * frames`
    /// after it.
    pub first: u32,
    pub frames: u32,
    /// Cells a second that play it at its speed.
    pub rate: f32,
    /// Whether it plays round.
    pub loops: bool,
    /// Metres a second it goes forward at, in place, where its file says.
    pub speed: f32,
}

/// The sheets [`bake`] drew, and how to show them.
#[derive(Clone, Debug, PartialEq)]
pub struct Baked {
    /// Each [`size`](Self::size), as RGBA8 rows, top row first.
    ///
    /// - `colors`: the base colors as [`Bake::studio`] lights them, sRGB-encoded, alpha the share
    ///   of each pixel a model or its ink covers.
    /// - `normals`: the sprite's normal map: each normal in the view's space, -1 to 1 as 0 to 255.
    /// - `surfaces`: occlusion, roughness and metalness, 0 to 1 as 0 to 255.
    ///
    /// The last two are `None` unless [`Bake::lit`].
    pub colors: Vec<u8>,
    pub normals: Option<Vec<u8>>,
    pub surfaces: Option<Vec<u8>>,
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
    /// How high ground is, gray: 0 for the lowest of [`relief`](Self::relief) and 255 for its highest.
    /// `None` unless [`Bake::height`] asks for it of ground that's `per_pixel`.
    pub heights: Option<Vec<u8>>,
    /// The metres over z = 0 that 0 and 255 stand for in the height sheet.
    pub relief: Option<[f32; 2]>,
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
    /// What the models play, model by model, if any has clips.
    pub clips: Vec<Motion>,
    /// Each model's name: its file's without the extension. A set's piece adds its own, as
    /// `grass_slope_up`, or its place in the set if it has none, as `grass_07`.
    pub names: Vec<String>,
    /// What each `.model` file among them made.
    pub modeled: Vec<(PathBuf, Modeled)>,
    /// How many of the files were drawn, the others' cells being kept from an earlier bake
    /// ([`bake_keeping`]).
    pub drawn: usize,
}

impl Baked {
    /// The pixel at the top left of model `model`'s cell facing row `direction`, inside its
    /// gutter: its first clip's first, if it has any.
    pub fn at(&self, model: usize, direction: u32) -> [u32; 2] {
        let layout = Layout {
            cell: self.cell,
            gutter: self.gutter,
            columns: self.columns,
            directions: self.directions,
            size: self.size,
            rendered: [0, 0],
        };
        if let Some(motion) = self.clips.iter().find(|motion| motion.model == model) {
            return layout.cell_at(motion.first + direction * motion.frames);
        }
        layout.at(model, direction)
    }
}

/// Colors by name, linear RGB, which a `.model` file may name: a look's palette.
pub type Palette = BTreeMap<String, Vec3>;

/// The steps a `.model` file is meshed at along a pixel, where it doesn't say. Finer shows nothing.
const STEPS: f32 = 1.0;

/// How many pixels across and down a baked pixel averages, at no stretch.
const SAMPLES: u32 = 4;

/// The most pixels a cell is across or down.
const MOST_CELL: u32 = 1024;

/// The most a backdrop's is, whose rendering at [`SAMPLES`] is as large as an image may be.
const MOST_STRIP: u32 = 2048;

/// The least sine of the pitch at which a view sees the ground: 6°. Below it a tile is a wall's,
/// and shadows on the ground are lines.
const LEVEL: f32 = 0.1;

/// Whether `bake`'s view is too level to see the ground.
fn is_level(bake: &Bake) -> bool {
    libm::sinf(bake.pitch) < LEVEL
}

/// Paths traced a rendered pixel for a studio's light at no stretch, 16 times as many a sheet's pixel,
/// and the most each bounces. A stretched pixel is more rendered ones, which take fewer each.
const PATHS: u32 = 48;
const BOUNCES: u32 = 4;

/// The most frames in a row that trace no more paths before a bake gives up, while hierarchies
/// build.
const STUCK: u32 = 10_000;

/// The most pixels a sheet is across or down, as textures may be.
const MOST_SHEET: u32 = 8192;

/// The least `y_scale` accepted: 1 / `SAMPLES`, so every baked pixel covers at least one rendered
/// sample column.
const MIN_Y_SCALE: f32 = 1.0 / SAMPLES as f32;

/// The most `y_scale` accepted: nearly three times the flattest `Look` (10°).
const MAX_Y_SCALE: f32 = 16.0;

/// Clear pixels round what a model draws and its ink, at a fixed scale framed round its origin.
const MARGIN: u32 = 3;

/// Half a piece's side in metres. What a piece shows past it doesn't size its cells, so a cliff a metre
/// tall rises a tile's height to the pixel.
const PIECE: f32 = 0.5;

/// The channels drawn, each a frame for each direction. The first two tell what's covered and its color,
/// and the rest are for the surface map alone.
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
///   origin is at the same pixel of each. A model is drawn in windows no larger than it needs, so its
///   cells are the same whatever's baked beside it.
/// - **Drawn.** Each pixel averages 4 samples down and 4 × `y_scale` across, of the channels'
///   views, by what the models cover of it. Pixels they don't cover take their covered
///   neighbors' colors at no alpha, so a filtered edge doesn't darken.
/// - **Shadows.** Each model flattened onto the ground along the light, drawn as the model is.
///   So a mask material's holes let light through. A single-sided face turned from the light
///   casts none.
/// - **Lit.** With a [`Bake::studio`], colors take its light, traced through the models: shaded,
///   shadowed, bounced and glowing. Else they're the base colors. Either way the maps let a game's
///   own lights shade them.
/// - **Inked.** With a [`Bake::ink`], lines round the shapes and along their folds.
/// - **Moving.** Every clip of a model is drawn, [`Bake::rate`] frames a second, its skins posed.
///   A clip that ends where it starts leaves out its last pose, so its frames play round.
/// - An unlit material's black is lost, as no channel tells it from nothing.
///
/// # Errors
///
/// - `bake.options`: a set's pieces that join in any frame but a metre's tile, or in a view that
///   can't show them.
/// - `bake.options`: no models or directions, a cell of no pixels or past 1,024 to fit into, no
///   pixels per metre to frame a tile or strip, a stretch outside 0.25 to 16, a scale, tile, strip
///   or rate that isn't positive, a non-finite angle or light, a studio's or ink's number out of
///   its range, gutters round a clip's cells, which play edge to edge, or a tile or strip of a
///   model that moves.
/// - `bake.empty`: a model draws nothing.
/// - `bake.too_big`: a cell would pass 1,024 pixels, or a strip's 2,048, or the rendered cell or
///   sheet 8,192.
/// - As a model's read ([`Context::add_model`](crate::Context::add_model)) fails, and as the
///   renderer starts and renders.
pub fn bake(models: &[&Path], bake: &Bake) -> Result<Baked> {
    bake_with(models, bake, &Palette::new())
}

/// Like [`bake`], its `.model` files' colors named by `palette`.
pub fn bake_with(models: &[&Path], bake: &Bake, palette: &Palette) -> Result<Baked> {
    bake_keeping(models, bake, palette, None)
}

/// Like [`bake_with`], keeping each file's cells in folder `kept` to draw only files that changed since.
///
/// A file's cells are taken from there if it, every file it reads, the palette, the settings and the
/// running executable are what they were, and if the models beside it leave the scale they're fit at and
/// the brightest emission the same. The sheets come out the same either way, and what was found in each
/// model is told again. Many bakes may share the folder, which is dropped to half a GiB, the longest
/// unused first.
pub fn bake_keeping(
    models: &[&Path],
    bake: &Bake,
    palette: &Palette,
    kept: Option<&Path>,
) -> Result<Baked> {
    let _zone = gg_core::zone!();
    check(models.len(), bake)?;
    if let Some(baked) = from_above(models, bake, palette)? {
        return Ok(baked);
    }
    let kept = kept.and_then(Kept::open);
    // Each file meshes on a few threads of its own.
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let read = |path: &Path| Source::read(path, bake, palette, kept.as_ref());
    let sources = jobs::on_threads((cores / 4).clamp(1, models.len()), || {
        jobs::in_order(models.to_vec(), &read)
    });
    let sources = sources.into_iter().collect::<Result<Vec<_>>>()?;

    let mut started = None;
    let mut drawn = 0;
    let mut cells = |source: &mut Source, sheet: &Sheet| {
        let kept = kept.as_ref().zip(source.key.as_ref());
        let kept = kept.map(|(kept, key)| (kept, kept.key(&sheet.key(key, source))));
        let known = kept.as_ref().and_then(|(kept, key)| kept.get(key));
        if let Some(cells) = known.and_then(|data| kept::unpack(&data)) {
            return Ok(cells);
        }
        drawn += 1;
        let meshed = source.take_meshed(bake)?;
        let (baker, paint) = match &mut started {
            Some(started) => started,
            None => started.insert(Baker::painting(bake)?),
        };
        let cells = baker.cells_of(source, meshed, sheet, *paint)?;
        if let Some((kept, key)) = kept {
            kept.put(&key, &kept::pack(&cells));
        }
        Ok(cells)
    };
    let mut baked = lay(sources, bake, Framing::of(bake), &mut cells)?;
    baked.drawn = drawn;
    if let Some(kept) = kept.filter(|_| drawn > 0) {
        kept.tidy();
    }
    Ok(baked)
}

/// The most pixels a metre of ground is across from straight above, which no GPU image limits.
const MOST_GROUND: f32 = 4096.0;

/// `models` baked by asking their shapes at each pixel, or `None` where a mesh is what shows them: unless
/// each is ground whose file asks for it by `per_pixel`, a metre's tile seen from straight above in its own colors. A floor casts no
/// shadow past itself, so it has no shadow sheet.
fn from_above(models: &[&Path], bake: &Bake, palette: &Palette) -> Result<Option<Baked>> {
    let straight = FRAC_PI_2 - bake.pitch < 1e-3 && bake.yaw == 0.0;
    let scale = bake.pixels_per_metre.unwrap_or(0.0);
    let plain = bake.studio.is_none() && bake.ink.is_none() && bake.directions == 1;
    let square = bake.frame == Frame::Tile(1.0) && (bake.y_scale - 1.0).abs() < 1e-3;
    let whole = scale == scale.round() && (1.0..=MOST_GROUND).contains(&scale);
    let ground = models.iter().all(|path| modeler::is_model(path));
    if !(straight && plain && square && whole && ground) {
        return Ok(None);
    }
    let side = scale as u32;
    let (mut names, mut modeled, mut pieces) = (Vec::new(), Vec::new(), Vec::new());
    for path in models {
        let given = modeler::Given {
            palette: palette.clone(),
        };
        let Some(made) = modeler::read_above(path, given, side, bake.light.is_some())? else {
            return Ok(None);
        };
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        for (index, (name, piece)) in made.pieces.into_iter().enumerate() {
            let own = name.unwrap_or_else(|| format!("{index:02}"));
            names.push(format!("{stem}_{own}"));
            pieces.push(piece);
        }
        modeled.push((path.to_path_buf(), made.modeled));
    }
    let seen = || pieces.iter().flatten().flat_map(|piece| &piece.pixels);
    let peak = seen().fold(0.0_f32, |most, pixel| most.max(pixel.glow.max_element()));
    let extras = Extras {
        squash: None,
        glow: (peak > 0.0).then_some(peak),
        tint: seen().any(|pixel| pixel.tint > 0.0),
        relief: bake.height.then(|| {
            let covered = seen().filter(|pixel| pixel.cover > 0.0);
            let heights = || covered.clone().map(|pixel| pixel.height);
            let low = heights().reduce(f32::min).unwrap_or(0.0);
            [low, heights().reduce(f32::max).unwrap_or(low)]
        }),
    };
    // As a cell the renderer's limits don't hold is laid out.
    let layout = Layout::of(bake, pieces.len(), None, [1, 1])?;
    let rows = layout.size[1] / (1 + 2 * bake.gutter);
    let size = [layout.columns, rows].map(|cells| cells.saturating_mul(side + 2 * bake.gutter));
    if size.into_iter().any(|side| side > MOST_SHEET) {
        let message = format!(
            "the sheets would be {}×{} pixels, past 8,192: take fewer columns, models or pixels per \
             metre",
            size[0], size[1]
        );
        return Err(Error::new(codes::BAKE_TOO_BIG, message));
    }
    let layout = Layout {
        cell: [side; 2],
        size,
        ..layout
    };
    let mut sheets = Sheets::new(&layout, extras);
    for (index, piece) in pieces.iter().enumerate() {
        let Some(piece) = piece else {
            continue;
        };
        let mut cell = Cell::new([side; 2]);
        cell.see(&piece.pixels, peak, &extras);
        cell.bleed();
        let whole = Window {
            left: 0,
            low: 0,
            size: [side; 2],
        };
        sheets.place(&cell, whole, layout.at(index, 0));
    }
    sheets.gutters(&layout);
    Ok(Some(Baked {
        colors: sheets.colors,
        normals: bake.lit.then_some(sheets.normals),
        surfaces: bake.lit.then_some(sheets.surfaces),
        shadows: None,
        glows: sheets.glows,
        tints: sheets.tints,
        heights: sheets.heights,
        relief: extras.relief,
        size,
        cell: [side; 2],
        gutter: bake.gutter,
        columns: layout.columns,
        directions: 1,
        pixels_per_metre: scale,
        span: 1.0,
        pivot: Vec2::ZERO,
        glow: peak,
        clips: Vec::new(),
        names,
        modeled,
        drawn: models.len(),
    }))
}

/// `bake.options` if `bake` can't show the pieces that join of model `name`, a set of `kind`.
fn fits(kind: &str, name: &str, bake: &Bake) -> Result<()> {
    let problem = if !matches!(bake.frame, Frame::Tile(side) if side == 1.0) {
        "its pieces are a metre square, so its bake takes `frame: Tile(1.0)`"
    } else if modeler::is_level(kind) && !is_level(bake) {
        "it's a side view's, so its look has a pitch of 0"
    } else if !modeler::is_level(kind) && kind != "sides" && is_level(bake) {
        "ground seen level shows its edge alone, so its look has a pitch: a side view's ground is \
         gg.ledge, and its back wall gg.wall"
    } else {
        return Ok(());
    };
    let message = format!("{name} makes a gg.{kind}: {problem}");
    Err(Error::new(codes::BAKE_OPTIONS, message))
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
    } else if !bake.pitch.is_finite() || !bake.yaw.is_finite() || !bake.front.is_finite() {
        Some(format!(
            "baking takes finite angles, not pitch {}, yaw {} and front {}",
            bake.pitch, bake.yaw, bake.front
        ))
    } else if !positive(bake.rate) {
        Some(format!("baking takes a positive rate, not {}", bake.rate))
    } else if bake.studio.is_some_and(|studio| !studio.is_sound()) {
        Some(format!(
            "a studio takes an amount of 0 to 1 and finite lights of 0 or more, not {:?}",
            bake.studio
        ))
    } else if bake.ink.is_some_and(|ink| {
        !(0.0..=ink::MOST).contains(&ink.width) || !(0.0..=1.0).contains(&ink.creases)
    }) {
        Some(format!(
            "ink takes a width of 0 to {} pixels and creases of 0 to 1, not {:?}",
            ink::MOST,
            bake.ink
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
    } else if let Frame::Tile(side) | Frame::Strip(side) = bake.frame {
        if bake.pixels_per_metre.is_none() {
            Some("a tile's or strip's framing needs pixels per metre".to_owned())
        } else if !positive(side) {
            Some(format!(
                "a tile or strip is a positive number of metres, not {side}"
            ))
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

/// How [`lay`] frames models in a cell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Framing {
    /// As [`Frame::Pivot`].
    Pivot,
    /// As [`Frame::Tile`].
    Tile(f32),
    /// As [`Frame::Strip`].
    Strip(f32),
    /// Centered on what it draws, both ways. A skinned part draws at rest: its vertices as read,
    /// its node's place ignored, as glTF ignores a skinned mesh's node.
    #[cfg(feature = "dev")]
    Centered,
}

impl Framing {
    fn of(bake: &Bake) -> Self {
        match bake.frame {
            Frame::Pivot => Self::Pivot,
            Frame::Tile(side) => Self::Tile(side),
            Frame::Strip(width) => Self::Strip(width),
        }
    }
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

/// A model placed for drawing, in one pose: each part's place in the model, and the parts that draw
/// a primitive.
struct Placed {
    places: Vec<Mat4>,
    drawn: Vec<(usize, usize)>,
}

impl Placed {
    /// `imported` at rest, a skinned part's vertices as read.
    #[cfg(feature = "dev")]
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
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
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
    /// Pixels from the cell's left and low sides to the models' origin.
    origin: [f64; 2],
}

impl Shape {
    /// The pixels that models' windows share with `framing`'s cell, screen y stretched by `stretch`,
    /// and the cell's among them.
    fn grid(&self, framing: Framing, stretch: f32) -> (Grid, Window) {
        // An origin on a pixel's corner, but for what rounding makes, is on it.
        let whole = self.origin.map(|at| (at + 1e-3).floor());
        let phase = |at: usize| Some(self.origin[at] - whole[at]).filter(|&past| past > 1e-3);
        let phase = [0, 1].map(|at| phase(at).unwrap_or(0.0));
        let cell = Window {
            left: -whole[0] as i32,
            low: -whole[1] as i32,
            size: self.cell,
        };
        // A tile's or a strip's rendering is centered on its cell, so both sides are sampled alike. Another
        // cell's width depends on every model, so its columns start at the origin.
        let edge = match framing {
            Framing::Tile(_) | Framing::Strip(_) => {
                let across = f64::from(self.cell[0]) * f64::from(SAMPLES) * f64::from(stretch);
                let left =
                    (f64::from(cell.left) - phase[0]) * f64::from(SAMPLES) * f64::from(stretch);
                (left - ((across - 1e-3).ceil() - across) / 2.0).rem_euclid(1.0)
            }
            Framing::Pivot => 0.0,
            #[cfg(feature = "dev")]
            Framing::Centered => 0.0,
        };
        let grid = Grid {
            pixels_per_metre: self.pixels_per_metre,
            stretch,
            phase,
            edge,
        };
        (grid, cell)
    }

    /// The framing `framing` gives cells of models reaching `extent` (`ground`, with the
    /// models' own reach only, for a tile's), seen through `view` as `bake` says.
    fn of(bake: &Bake, framing: Framing, extent: Extent, ground: Extent, view: Mat4) -> Self {
        let stretch = f64::from(bake.y_scale);
        let Some(pixels) = bake.pixels_per_metre else {
            // Fit into the cell, with a margin of a pixel and a half on each side for the
            // averaged edge.
            let margin = 1.0 + 3.0 / f64::from(bake.cell);
            let (across, wide) = match framing {
                Framing::Pivot | Framing::Tile(_) | Framing::Strip(_) => (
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
                origin: [across / span, up / height].map(|off| (0.5 - off) * f64::from(bake.cell)),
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
                    // A wall's square stands on the origin.
                    let corner = match is_level(bake) {
                        true => Vec3::new(x, 0.0, y + 1.0),
                        false => Vec3::new(x, y, 0.0),
                    };
                    square.add(view.transform_point3(corner * side / 2.0));
                }
                let width = round((f64::from(square.right) - f64::from(square.left)) * pixels_f64);
                let floor = round((f64::from(square.high) - f64::from(square.low)) * down);
                // A wall's tiles stand on each other, so nothing of one shows over the next.
                let above = match is_level(bake) {
                    true => 0,
                    false => ceil((f64::from(ground.high) - f64::from(square.high)) * down),
                };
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
                    // A tile map puts a piece's pivot on its tile's middle: on the ground that's
                    // the origin, and on a wall the middle of the square that stands on it.
                    pivot: match is_level(bake) {
                        true => Vec2::ZERO,
                        false => Vec2::new(-middle.x * pixels / width as f32, -middle.y / height),
                    },
                    // From the square alone, however tall the models are.
                    origin: [
                        f64::from(width) / 2.0 - f64::from(middle.x) * pixels_f64,
                        -f64::from(square.low) * down,
                    ],
                }
            }
            Framing::Strip(wide) => {
                // Across, one repeat; down, what the layer draws.
                let ink = bake.ink.map_or(0, |ink| ceil(f64::from(ink.width)));
                let margin = MARGIN + ink;
                let width = round(f64::from(wide) * pixels_f64);
                let tall = f64::from(extent.high) - f64::from(extent.low);
                let cell = [width, ceil(tall * down).saturating_add(2 * margin)];
                let middle = Vec2::new(0.0, (extent.high + extent.low) / 2.0);
                let height = (f64::from(cell[1]) / down) as f32;
                Self {
                    pixels_per_metre: pixels,
                    cell,
                    middle,
                    height,
                    pivot: Vec2::new(0.0, -middle.y / height),
                    origin: [
                        f64::from(width) / 2.0,
                        f64::from(cell[1]) / 2.0 - f64::from(middle.y) * down,
                    ],
                }
            }
            Framing::Pivot => {
                let reach_x = f64::from(extent.left)
                    .abs()
                    .max(f64::from(extent.right).abs());
                let ink = bake.ink.map_or(0, |ink| ceil(f64::from(ink.width)));
                let margin = MARGIN + ink;
                let half = ceil(reach_x * pixels_f64).saturating_add(margin);
                let up = ceil(f64::from(extent.high).max(0.0) * down).saturating_add(margin);
                let under = ceil(f64::from(-extent.low).max(0.0) * down).saturating_add(margin);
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
                    origin: [half, under].map(f64::from),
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
    /// The lowest and highest that the height sheet holds, if one's drawn.
    relief: Option<[f32; 2]>,
}

impl Baker {
    /// Starts a renderer for cells `cell` pixels square, as app `app_name`, that traces as
    /// `tracing` says, for a [`Studio`]'s light.
    pub(crate) fn new(app_name: &'static str, cell: u32, tracing: Tracing) -> Result<Self> {
        let settings = Settings {
            gpu: gg_renderer::GpuChoice::Best,
            vsync: false,
            uploads: None,
            mesh_shaders: None,
            tracing,
            // Sheets are drawn under the look's lights alone.
            bounce_light: false,
            micromaps: None,
            visibility_buffer: true,
            gathers_light: false,
            half_size_occlusion: None,
            reflection_rays: None,
            upload_budget: DEFAULT_UPLOAD_BUDGET,
            shaders: &[],
            stand_in_after: None,
            pipeline_cache: None,
            pipeline_cache_file: None,
            capture: None,
            watched: false,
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
        let source = Source::of(name, path, imported, bake, framing)?;
        lay(vec![source], bake, framing, &mut |source, sheet| {
            let meshed = source.take_meshed(bake)?;
            self.cells_of(source, meshed, sheet, None)
        })
    }

    /// A baker for `bake`'s sheets, and its studio's sky with how much of its light colors take.
    fn painting(bake: &Bake) -> Result<(Self, Option<(Texture, f32)>)> {
        let tracing = match bake.studio {
            Some(_) => Tracing::Best,
            None => Tracing::Off,
        };
        let mut baker = Self::new("gg-cook bake", bake.cell.min(MOST_CELL), tracing)?;
        let Some(studio) = bake.studio else {
            return Ok((baker, None));
        };
        let texels = studio.sky(Seeing::of(bake).view.transform_vector3(Vec3::Z));
        let textures = &mut baker.drawing.textures;
        let sky = textures.add("studio", studio::SKY, texels, Texels::Hdr)?;
        Ok((baker, Some((sky, studio.amount))))
    }

    /// The cells of `source`'s models, in the order they lie in `sheet`, `meshed` to draw. A clear model
    /// has none.
    fn cells_of(
        &mut self,
        source: &Source,
        meshed: Vec<Option<Meshed>>,
        sheet: &Sheet<'_>,
        paint: Option<(Texture, f32)>,
    ) -> Result<Vec<Cell>> {
        let Sheet {
            bake,
            framing,
            grid,
            cell,
            peak,
        } = *sheet;
        let seeing = Seeing::of(bake);
        let models = &source.facts.models;
        let margin = MARGIN + bake.ink.map_or(0, |ink| ink.width.ceil() as u32);
        let repeats = match framing {
            Framing::Strip(width) => Some(width),
            _ => None,
        };
        let mut cells = Vec::new();
        for (model, meshed) in models.iter().zip(meshed) {
            let Some(meshed) = meshed else {
                continue;
            };
            let framed = model.reaches.iter().map(|&seen| {
                let window = grid.window(seen, margin);
                let window = match framing {
                    Framing::Tile(_) => window.over(cell),
                    // Its sides meet, so it's drawn whole across.
                    Framing::Strip(_) => window.across(cell),
                    Framing::Pivot => window,
                    #[cfg(feature = "dev")]
                    Framing::Centered => window,
                };
                let reach = model.whole.reach + repeats.unwrap_or(0.0);
                Ok((window, grid.framed(window, reach)?))
            });
            let target = Target {
                framed: &framed.collect::<Result<Vec<_>>>()?,
                motions: &model.motions,
                view: seeing.view,
                faces: &seeing.faces,
                extras: Extras {
                    squash: seeing.squash,
                    glow: (model.glow > 0.0).then_some(peak),
                    tint: model.tint,
                    relief: None,
                },
                paint,
                ink: bake.ink,
                lit: bake.lit,
                repeats,
            };
            cells.extend(self.cells(meshed, &target)?);
        }
        Ok(cells)
    }

    /// Adds `meshed`, draws a cell per pose and direction of it as `target` says, a motion's directions
    /// one after another, then removes its meshes and textures.
    fn cells(&mut self, meshed: Meshed, target: &Target<'_>) -> Result<Vec<Cell>> {
        let Meshed {
            name,
            path,
            imported,
            poses,
        } = meshed;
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
        let draws_of = |pose: usize, matrix: Mat4| {
            let placed: &Placed = &poses[pose];
            let mut draws = Draws::default();
            // A strip's neighbors draw beside it, so what crosses a side comes back in.
            let sides: &[f32] = match target.repeats {
                Some(_) => &[-1.0, 0.0, 1.0],
                None => &[0.0],
            };
            for side in sides {
                let across = side * target.repeats.unwrap_or(0.0);
                let matrix = Mat4::from_translation(Vec3::X * across) * matrix;
                for &(part, primitive) in &placed.drawn {
                    let place = matrix * placed.places[part];
                    draws.push_draw(place, &nodes.draws[primitive], 0);
                }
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
        let images = made.images.iter().map(|&(texture, _)| texture);
        for texture in images.chain(made.spreads.iter().map(|&(_, spread)| spread)) {
            self.drawing.textures.remove(texture);
        }
        drawn
    }

    /// Streams what `loader` loads, then draws a cell per pose and direction as `target` says, each of
    /// `draws_of`'s draws through a matrix from the model's space to the view's. `replace` sets the
    /// model's materials for a pass of glow or tint.
    fn draw_cells(
        &mut self,
        name: &str,
        loader: &mut Loader,
        target: &Target<'_>,
        draws_of: &dyn Fn(usize, Mat4) -> Draws,
        replace: impl Fn(&mut Materials, Pass),
    ) -> Result<Vec<Cell>> {
        let Target {
            view,
            extras,
            paint,
            ink,
            lit,
            repeats,
            ..
        } = *target;
        let shots = target.shots();
        let framed = shots[0].framed;
        let seen = |shot: &Shot<'_>, onto: Mat4| draws_of(shot.pose, view * onto * shot.face);
        loader.take(&mut self.drawing.textures);
        // Everything streamed before the first frame read.
        let still = seen(&shots[0], Mat4::IDENTITY);
        for frame in 0.. {
            let shown = Shown::Channel(Channel::BaseColor);
            (self.drawing).render(&mut self.renderer, framed, &still, shown)?;
            if self.renderer.streaming().is_empty() && loader.pending() == 0 {
                break;
            }
            loader.take(&mut self.drawing.textures);
            if frame == 1000 {
                return Err(Error::new(
                    codes::BAKE_STREAMING,
                    format!("{name} was still streaming after 1,000 frames"),
                ));
            }
        }
        let channels = if lit { &CHANNELS[..] } else { &CHANNELS[..2] };
        let mut shown: Vec<Shown> = channels.iter().copied().map(Shown::Channel).collect();
        if let Some((sky, _)) = paint {
            // Every pose at once first, so that their hierarchies are built side by side.
            let mut all = Draws::default();
            for shot in &shots {
                all.append(&mut seen(shot, Mat4::IDENTITY));
            }
            let once = Shown::Lit { sky, paths: 1 };
            (self.drawing).render_paths(&mut self.renderer, framed, &all, once)?;
            let paths = (PATHS * SAMPLES) as f32 / framed.sampler.per;
            let paths = paths.ceil() as u32;
            shown.push(Shown::Lit { sky, paths });
        }
        let mut cells = Vec::with_capacity(shots.len());
        // The CPU averages a few cells as the GPU draws the next.
        std::thread::scope(|scope| {
            let mut working = VecDeque::new();
            let drawn = |shot: &Shot<'_>| seen(shot, Mat4::IDENTITY);
            self.each_shot(&shots, &shown, &drawn, |at, mut views| {
                let shot = &shots[at];
                if working.len() >= shot.framed.ahead() {
                    cells.extend(working.pop_front().map(joined));
                }
                working.push_back(scope.spawn(move || {
                    let lit = paint.and_then(|(_, amount)| Some((views.pop()?, amount)));
                    let mut cell = Cell::new(shot.window.size);
                    cell.at = [shot.window.left, shot.window.low];
                    cell.shade(&views, lit, ink, repeats.is_some(), shot.framed);
                    cell
                }));
            })?;
            cells.extend(working.into_iter().map(joined));
            Ok::<_, Error>(())
        })?;
        let sampler = |at: usize| &shots[at].framed.sampler;
        if let Some(squash) = extras.squash {
            let shown = [Channel::BaseColor, Channel::Roughness].map(Shown::Channel);
            let flat = |shot: &Shot<'_>| seen(shot, squash);
            self.each_shot(&shots, &shown, &flat, |at, views| {
                let alpha = sampler(at).share(&[&views[0], &views[1]]);
                cells[at].shadows = Some(alpha.iter().flat_map(|&a| [0, 0, 0, a]).collect());
            })?;
        }
        let emitted = [Shown::Channel(Channel::Emissive)];
        let drawn = |shot: &Shot<'_>| seen(shot, Mat4::IDENTITY);
        if let Some(peak) = extras.glow {
            replace(&mut self.drawing.materials, Pass::Glow(peak));
            self.each_shot(&shots, &emitted, &drawn, |at, views| {
                cells[at].glows = Some(sampler(at).glow(&views[0]));
            })?;
        }
        if extras.tint {
            replace(&mut self.drawing.materials, Pass::Tint);
            self.each_shot(&shots, &emitted, &drawn, |at, views| {
                let alpha = sampler(at).share(&[&views[0]]);
                cells[at].tints = Some(alpha.iter().flat_map(|&a| [255, 255, 255, a]).collect());
            })?;
        }
        Ok(cells)
    }

    /// Draws each view of `shown` of each of `shots`, whose draws `draws_of` gives, and gives `take` a
    /// shot's pixels together, by its place among them.
    ///
    /// Each view is read once the next is on its way, so that the GPU doesn't wait for the CPU.
    fn each_shot(
        &mut self,
        shots: &[Shot<'_>],
        shown: &[Shown],
        draws_of: &dyn Fn(&Shot<'_>) -> Draws,
        mut take: impl FnMut(usize, Vec<Vec<u8>>),
    ) -> Result<()> {
        let Self {
            renderer, drawing, ..
        } = self;
        let mut last = None;
        let (mut at, mut views) = (0, Vec::with_capacity(shown.len()));
        let mut read = |renderer: &Renderer, frame: u64| -> Result<()> {
            views.push(read_view(renderer, frame)?);
            if views.len() == shown.len() {
                take(
                    at,
                    std::mem::replace(&mut views, Vec::with_capacity(shown.len())),
                );
                at += 1;
            }
            Ok(())
        };
        for shot in shots {
            let draws = draws_of(shot);
            for &shown in shown {
                drawing.render(renderer, shot.framed, &draws, shown)?;
                // Before any frame after this one, as the second after a frame reads over it.
                if let Some(frame) = last.take() {
                    read(renderer, frame)?;
                }
                drawing.render_paths(renderer, shot.framed, &draws, shown)?;
                last = Some(renderer.view_frame());
            }
        }
        match last {
            Some(frame) => read(renderer, frame),
            None => Ok(()),
        }
    }
}

/// The view that `renderer`'s frame `frame` read back, as RGBA8 rows.
fn read_view(renderer: &Renderer, frame: u64) -> Result<Vec<u8>> {
    let read = renderer.view_read_in(frame)?;
    let read = read.expect("a view read a frame ago");
    let mut pixels = vec![0; read.bytes() as usize];
    read.read_into(&mut pixels)?;
    Ok(pixels)
}

/// What `thread` made, or its panic.
fn joined<T>(thread: ScopedJoinHandle<'_, T>) -> T {
    thread
        .join()
        .unwrap_or_else(|panicked| std::panic::resume_unwind(panicked))
}

/// The own reach of `models` together, and with their shadows and what goes past a piece's metre.
fn reach_of<'a>(models: impl IntoIterator<Item = &'a source::Model>) -> (Extent, Extent) {
    let (mut own, mut whole) = (Extent::default(), Extent::default());
    for model in models {
        own.merge(model.own);
        whole.merge(model.whole);
    }
    (own, whole)
}

/// How a bake sees models.
struct Seeing {
    view: Mat4,
    /// From a model's space to the world's, a direction each.
    faces: Vec<Mat4>,
    /// Flattens the world onto the ground along the light, if a shadow shows there.
    squash: Option<Mat4>,
}

impl Seeing {
    fn of(bake: &Bake) -> Self {
        let camera = bake.camera();
        Self {
            view: Mat4::from_quat(camera.inverse()),
            faces: (0..bake.directions).map(|k| face(bake, k)).collect(),
            squash: (bake.light)
                .filter(|_| !is_level(bake))
                .map(|light| camera * light.normalize_or_zero())
                .filter(|light| light.z > 0.1)
                .map(squash),
        }
    }
}

/// What the models of a sheet make it to each file that's drawn for it.
#[derive(Clone, Copy)]
struct Sheet<'a> {
    bake: &'a Bake,
    framing: Framing,
    grid: Grid,
    cell: Window,
    /// The brightest emission.
    peak: f32,
}

impl Sheet<'_> {
    /// What the cells of `source`, whose facts are kept by `key`, are made from: `key`, where the pixels
    /// lie, which the models decide together where no scale is given, and for one that glows, the
    /// brightest emission.
    fn key(&self, key: &str, source: &Source) -> String {
        let glows = source.facts.models.iter().any(|model| model.glow > 0.0);
        format!("{key} {:?} {:?}", self.grid, glows.then_some(self.peak))
    }
}

/// Lays the cells of `sources`' models into one set of sheets, all framed alike as `framing` says.
/// `cells_of` gives a file's cells, those of each model that isn't clear in turn.
fn lay(
    mut sources: Vec<Source>,
    bake: &Bake,
    framing: Framing,
    cells_of: &mut dyn FnMut(&mut Source, &Sheet<'_>) -> Result<Vec<Cell>>,
) -> Result<Baked> {
    if !bake.still {
        all_known(&sources, &named(&bake.clips)?)?;
    }
    let models: Vec<source::Model> = (sources.iter())
        .flat_map(|source| source.facts.models.iter().cloned())
        .collect();
    let motions = (models.iter()).map(|model| model.motions.clone());
    let clips = clips(motions.enumerate().collect(), bake.directions)?;
    if !clips.is_empty() {
        let problem = if bake.gutter > 0 {
            Some(
                "a clip's cells play edge to edge, so they take no gutter: bake without one, or `still`",
            )
        } else if !matches!(framing, Framing::Pivot) {
            Some("a tile or strip doesn't play, and a model of it has clips: bake it `still`")
        } else {
            None
        };
        if let Some(problem) = problem {
            return Err(Error::new(codes::BAKE_OPTIONS, problem));
        }
    }
    let (own, whole) = reach_of(&models);
    if ![whole.left, whole.right, whole.low, whole.high, whole.reach]
        .into_iter()
        .all(f32::is_finite)
    {
        return Err(Error::new(
            codes::BAKE_TOO_BIG,
            "a model's bounds overflowed",
        ));
    }
    let seeing = Seeing::of(bake);
    let shape = Shape::of(bake, framing, whole, own, seeing.view);
    let cells = (clips.last()).map(|last| last.first + last.frames * bake.directions);
    let layout = Layout::of(bake, models.len(), cells, shape.cell)?;
    let (_, span) = frame_viewpoint(shape, layout.rendered, whole.reach)?;
    let peak = (models.iter()).fold(0.0_f32, |most, model| most.max(model.glow));
    let mut sheets = Sheets::new(
        &layout,
        Extras {
            squash: seeing.squash,
            glow: (peak > 0.0).then_some(peak),
            tint: models.iter().any(|model| model.tint),
            relief: None,
        },
    );
    let (grid, cell) = shape.grid(framing, bake.y_scale);
    let sheet = Sheet {
        bake,
        framing,
        grid,
        cell,
        peak,
    };
    let mut index = 0;
    for source in &mut sources {
        let mut cells = cells_of(source, &sheet)?.into_iter();
        for model in &source.facts.models {
            let first = clips.iter().find(|clip| clip.model == index);
            let frames: u32 = model.motions.iter().map(|motion| motion.frames).sum();
            let count = if model.clear {
                0
            } else {
                frames * bake.directions
            };
            for (at, drawn) in (0..count).zip(&mut cells) {
                let at = match first {
                    Some(clip) => layout.cell_at(clip.first + at),
                    None => layout.at(index, at),
                };
                sheets.place(&drawn, cell, at);
            }
            index += 1;
        }
    }
    sheets.gutters(&layout);
    let modeled = sources.into_iter().filter_map(|source| {
        let told = source.facts.told?;
        Some((source.path, told.modeled()))
    });
    Ok(Baked {
        colors: sheets.colors,
        normals: bake.lit.then_some(sheets.normals),
        surfaces: bake.lit.then_some(sheets.surfaces),
        shadows: sheets.shadows,
        glows: sheets.glows,
        tints: sheets.tints,
        heights: None,
        relief: None,
        size: layout.size,
        cell: shape.cell,
        gutter: layout.gutter,
        columns: layout.columns,
        directions: bake.directions,
        pixels_per_metre: shape.pixels_per_metre,
        span,
        pivot: shape.pivot,
        glow: peak,
        clips,
        drawn: 1,
        modeled: modeled.collect(),
        names: models.into_iter().map(|model| model.name).collect(),
    })
}

/// How a model's cells are drawn.
#[derive(Clone, Copy)]
struct Target<'a> {
    /// The window of each motion facing each way, a motion's directions together.
    framed: &'a [(Window, Framed)],
    motions: &'a [pose::Motion],
    view: Mat4,
    faces: &'a [Mat4],
    extras: Extras,
    /// The studio's sky, and how much of its light colors take.
    paint: Option<(Texture, f32)>,
    ink: Option<Ink>,
    lit: bool,
    /// The metres after which a strip repeats across.
    repeats: Option<f32>,
}

/// A pose drawn facing one way.
struct Shot<'a> {
    pose: usize,
    face: Mat4,
    window: Window,
    framed: &'a Framed,
}

impl<'a> Target<'a> {
    /// Its cells' shots, in the order they lie in the sheet.
    fn shots(&self) -> Vec<Shot<'a>> {
        let mut shots = Vec::new();
        let mut first = 0;
        for (motion, framed) in (self.motions.iter()).zip(self.framed.chunks(self.faces.len())) {
            let frames = motion.frames as usize;
            for (&face, (window, framed)) in self.faces.iter().zip(framed) {
                shots.extend((first..first + frames).map(|pose| Shot {
                    pose,
                    face,
                    window: *window,
                    framed,
                }));
            }
            first += frames;
        }
        shots
    }
}

/// What a rendering shows of the models.
#[derive(Clone, Copy, Debug)]
enum Shown {
    /// A part of their shading, unlit.
    Channel(Channel),
    /// Them as `sky` lights them, by so many paths traced.
    Lit { sky: Texture, paths: u32 },
}

/// The clips `clips` names, each with how much of it is drawn if it says so: `idle@6` at 6 frames
/// a second, `walk:4` as 4 frames.
///
/// Fails with `bake.options` for a rate that isn't a number above 0, or no frames.
fn named(clips: &[String]) -> Result<Vec<(&str, Option<pose::Drawn>)>> {
    let named = clips.iter().map(|clip| {
        // A colon may be a glTF clip's own, as `Armature:walk`.
        let counted = (clip.rsplit_once(':'))
            .filter(|(_, count)| !count.is_empty() && count.bytes().all(|it| it.is_ascii_digit()));
        let (name, drawn) = match (clip.split_once('@'), counted) {
            (Some((name, rate)), _) => {
                let rate = (rate.parse().ok()).filter(|rate| f32::is_finite(*rate) && *rate > 0.0);
                (name, rate.map(pose::Drawn::Rate))
            }
            (None, Some((name, count))) => {
                let count = count.parse().ok().filter(|count| (1..=4096).contains(count));
                (name, count.map(pose::Drawn::Frames))
            }
            (None, None) => return Ok((clip.as_str(), None)),
        };
        let bad = || {
            let message = format!(
                "clip {clip:?} says no rate or count: `{name}@6` draws 6 frames a second of it, and \
                 `{name}:4` draws 4 in all"
            );
            Error::new(codes::BAKE_OPTIONS, message)
        };
        Ok((name, Some(drawn.ok_or_else(bad)?)))
    });
    named.collect()
}

/// Fails with `bake.options` for a clip of `named` that no model of `sources` has.
fn all_known(sources: &[Source], named: &[(&str, Option<pose::Drawn>)]) -> Result<()> {
    let known = || {
        (sources.iter().flat_map(|source| &source.facts.models))
            .flat_map(|model| model.known.iter().map(String::as_str))
    };
    let lacks = |name: &&str| !known().any(|clip| clip == *name);
    let Some(name) = named.iter().map(|&(name, _)| name).find(lacks) else {
        return Ok(());
    };
    let known: Vec<&str> = known().collect::<BTreeSet<_>>().into_iter().collect();
    let known = match known.is_empty() {
        true => "none".to_owned(),
        false => known.join(", "),
    };
    let message = format!("no model baked has a clip {name:?}: they have {known}");
    Err(Error::new(codes::BAKE_OPTIONS, message))
}

/// `motions`, each model's clips in turn, as cells one after another, each clip's frames for each
/// of `directions` directions together. None if no model has clips.
///
/// Fails with `bake.too_big` past what a sheet's cells can count.
fn clips(motions: Vec<(usize, Vec<pose::Motion>)>, directions: u32) -> Result<Vec<Motion>> {
    let named = |motion: &pose::Motion| !motion.name.is_empty();
    if !motions.iter().any(|(_, played)| played.iter().any(named)) {
        return Ok(Vec::new());
    }
    let mut clips = Vec::new();
    let mut first = 0u32;
    for (model, played) in motions {
        for motion in played {
            clips.push(Motion {
                model,
                name: motion.name,
                first,
                frames: motion.frames,
                rate: motion.rate,
                loops: motion.loops,
                speed: motion.speed,
            });
            let cells = motion.frames.checked_mul(directions);
            let next = cells.and_then(|cells| first.checked_add(cells));
            first = next.ok_or_else(|| {
                Error::new(
                    codes::BAKE_TOO_BIG,
                    "the clips have too many frames to count",
                )
            })?;
        }
    }
    Ok(clips)
}

/// Which of a rendering's samples a model covers, from its views, one per [`CHANNELS`] entry.
///
/// A sample is covered where the normal view isn't black, as an encoded unit normal never is, or
/// the base color isn't, as an unlit material's.
fn covered(views: &[Vec<u8>]) -> Vec<bool> {
    let [normals, colors, ..] = views else {
        unreachable!("a view per channel");
    };
    let [normals, colors] = [normals, colors].map(|view| view.as_chunks::<4>().0);
    (normals.iter().zip(colors))
        .map(|(normal, color)| normal[..3] != [0; 3] || color[..3] != [0; 3])
        .collect()
}

/// The unit normal a normal view's sample stores.
///
/// Normalized, so a flat tilted face's samples average to unit length, and only a true spread of
/// normals widens a pixel's roughness.
fn unit(bytes: &[u8]) -> Vec3 {
    let stored = Vec3::new(bytes[0].into(), bytes[1].into(), bytes[2].into()) / 255.0;
    (stored * 2.0 - Vec3::ONE).normalize_or(Vec3::Z)
}

/// Works out `out`, rows of `width`, on as many cores as it's worth: `each` fills a row, given which it is.
fn in_rows<T: Send>(out: &mut [T], width: usize, each: impl Fn(usize, &mut [T]) + Sync) {
    let height = out.len() / width.max(1);
    // Threads cost more than they save on fewer items each.
    const LEAST: usize = 1 << 16;
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let share = height
        .div_ceil(cores.min(out.len().div_ceil(LEAST)).max(1))
        .max(1);
    std::thread::scope(|scope| {
        for (part, rows) in out.chunks_mut(share * width.max(1)).enumerate() {
            let each = &each;
            scope.spawn(move || {
                for (y, row) in rows.chunks_mut(width.max(1)).enumerate() {
                    each(part * share + y, row);
                }
            });
        }
    });
}

/// `lit`, a rendering `width` samples across, with each covered sample beside an uncovered one
/// given the mean of its neighbors that aren't. Paths through a sample at a shape's edge find the
/// sky behind it too, which would edge the sprite with light.
fn inset(lit: Vec<u8>, covered: &[bool], width: usize) -> Vec<u8> {
    let height = covered.len() / width;
    // The samples round `at`, itself among them, inside the image.
    let beside = |at: usize| {
        let (x, y) = (at % width, at / width);
        let across = x.saturating_sub(1)..(x + 2).min(width);
        (y.saturating_sub(1)..(y + 2).min(height))
            .flat_map(move |y| across.clone().map(move |x| y * width + x))
    };
    let mut whole = vec![false; covered.len()];
    in_rows(&mut whole, width, |y, row| {
        for (x, whole) in row.iter_mut().enumerate() {
            let at = y * width + x;
            *whole = covered[at] && beside(at).all(|near| covered[near]);
        }
    });
    let mut inset = lit.clone();
    in_rows(&mut inset, width * 4, |y, row| {
        for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let at = y * width + x;
            if !covered[at] || whole[at] {
                continue;
            }
            let (mut sum, mut count) = ([0u32; 3], 0);
            for near in beside(at).filter(|&near| whole[near]) {
                count += 1;
                for (sum, &byte) in sum.iter_mut().zip(&lit[near * 4..near * 4 + 3]) {
                    *sum += u32::from(byte);
                }
            }
            for (byte, sum) in pixel.iter_mut().zip(sum) {
                if let Some(mean) = sum.checked_div(count) {
                    *byte = mean as u8;
                }
            }
        }
    });
    inset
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
    // turn clockwise from +X. A sprite's row 0 then turns to face `front`; a tile's piece stays as
    // modeled, its quadrants where they were made.
    let start = match bake.frame {
        Frame::Pivot => FRAC_PI_2 + bake.front,
        Frame::Tile(_) | Frame::Strip(_) => 0.0,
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
#[cfg(feature = "dev")]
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
    /// The layout of `models` models' cells of `cell` pixels, as `bake` says, or of `clipped`
    /// cells row by row, for models with clips.
    ///
    /// Fails with `bake.too_big` past [`MOST_CELL`], a strip's [`MOST_STRIP`] or [`MOST_SHEET`].
    fn of(bake: &Bake, models: usize, clipped: Option<u32>, cell: [u32; 2]) -> Result<Self> {
        let most = match bake.frame {
            Frame::Strip(_) => MOST_STRIP,
            _ => MOST_CELL,
        };
        if cell[0] == 0 || cell[1] == 0 || cell[0] > most || cell[1] > most {
            let message = format!(
                "cells would be {}×{} pixels, past {most}: take fewer pixels per metre",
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
        // A clip's cells wrap from row to row; else a model is a column of its directions.
        let (across, tall) = match clipped {
            Some(cells) => (u64::from(cells), 1),
            None => (models as u64, u64::from(bake.directions)),
        };
        let columns = match u64::from(bake.columns) {
            0 if clipped.is_some() => {
                let square = across as f64 * f64::from(cell[1]) / f64::from(cell[0]);
                (square.sqrt().ceil() as u64).clamp(1, across)
            }
            0 => across,
            columns => columns.min(across),
        };
        let rows = across.div_ceil(columns).saturating_mul(tall);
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

    /// The pixel at the top left of cell `cell`, counted row by row, inside its gutter.
    fn cell_at(&self, cell: u32) -> [u32; 2] {
        let [width, height] = self.cell.map(|side| side + 2 * self.gutter);
        [
            self.gutter + cell % self.columns * width,
            self.gutter + cell / self.columns * height,
        ]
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
    /// How many rendered columns a pixel is across.
    per: f32,
    columns: Vec<Vec<(usize, f32)>>,
}

impl Sampler {
    /// Rendered columns for a cell `cell` pixels, the image `width` wide, with screen y stretched
    /// by `stretch`: the image is drawn at one scale both ways, so a pixel's samples are
    /// 4 × `stretch` across. The cell's first pixel starts `offset` columns into the image.
    fn new(cell: [u32; 2], width: u32, stretch: f32, offset: f64) -> Self {
        let per = f64::from(SAMPLES) * f64::from(stretch);
        let columns = (0..cell[0])
            .map(|x| {
                let at = |x: u32| (offset + f64::from(x) * per) as f32;
                let (from, to) = (at(x), at(x + 1));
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
            per: per as f32,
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
    // Each byte's once, as a cell decodes a color or two a sample.
    static LINEAR: LazyLock<[f32; 256]> =
        LazyLock::new(|| std::array::from_fn(|byte| srgb_to_linear(byte as f32 / 255.0)));
    let linear = &*LINEAR;
    Vec3::new(
        linear[usize::from(bytes[0])],
        linear[usize::from(bytes[1])],
        linear[usize::from(bytes[2])],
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
    /// Renders `draws` as `framed` says, as `shown` says: a channel of shading on black, or a few of the
    /// paths it asks for, after those of the frames before.
    fn render(
        &mut self,
        renderer: &mut Renderer,
        framed: &Framed,
        draws: &Draws,
        shown: Shown,
    ) -> Result<()> {
        let &Framed {
            viewpoint, size, ..
        } = framed;
        renderer.resize(size[0], size[1]);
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
        let (view_mode, sky, tonemapper) = match shown {
            Shown::Channel(channel) => (ViewMode::Shading(channel), None, Tonemapper::None),
            Shown::Lit { sky, paths } => {
                let traced = ViewMode::PathTraced {
                    samples: Some(paths),
                    bounces: BOUNCES,
                };
                let sky = SkyImage {
                    texture: sky,
                    luminance: 1.0,
                    rotation: 0.0,
                };
                // Base colors keep their hue, and a highlight rolls off to white.
                (traced, Some(sky), Tonemapper::PbrNeutral)
            }
        };
        let data = RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            tonemapper,
            display: Default::default(),
            antialiasing: Antialiasing::None,
            render_scale: 1.0,
            frame_time: None,
            exposure: 1.0,
            emission_luminance: None,
            auto_exposure: None,
            from_viewport: false,
            time: 0.0,
            lights: &[],
            sky,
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
            jumped: false,
            uploads,
            draws,
            canvas: &none,
            picks: &[],
            read_picks: false,
            outline: None,
            read_view: true,
            list_images: false,
            pixels: None,
            view_mode: Some(view_mode),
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

    /// Renders on after [`render`](Self::render) until each pixel took its paths, if `shown` traces them.
    fn render_paths(
        &mut self,
        renderer: &mut Renderer,
        framed: &Framed,
        draws: &Draws,
        shown: Shown,
    ) -> Result<()> {
        let Shown::Lit { paths, .. } = shown else {
            return Ok(());
        };
        // Paths wait for the meshes' hierarchies, then come a few a frame.
        let (mut taken, mut still) = (renderer.path_traced(), 0);
        while taken.is_none_or(|taken| taken < paths) {
            self.render(renderer, framed, draws, shown)?;
            let now = renderer.path_traced();
            still = if now == taken { still + 1 } else { 0 };
            taken = now;
            if still == STUCK {
                let message = "the studio's light wasn't traced: the GPU traces no paths";
                return Err(Error::new(codes::BAKE_STREAMING, message));
            }
        }
        Ok(())
    }
}

/// A cell's maps as they're averaged, RGBA8 rows.
struct Cell {
    /// The [`Window`]'s left and low sides it shows.
    at: [i32; 2],
    width: usize,
    colors: Vec<u8>,
    normals: Vec<u8>,
    surfaces: Vec<u8>,
    shadows: Option<Vec<u8>>,
    glows: Option<Vec<u8>>,
    tints: Option<Vec<u8>>,
    heights: Option<Vec<u8>>,
    /// Whether any sample covers each pixel.
    covered: Vec<bool>,
}

impl Cell {
    fn new(size: [u32; 2]) -> Self {
        let [width, height] = size.map(|side| side as usize);
        let pixels = width * height;
        Self {
            at: [0; 2],
            width,
            colors: vec![0; pixels * 4],
            normals: [128, 128, 255, 255].repeat(pixels),
            surfaces: [255, 255, 0, 255].repeat(pixels),
            shadows: None,
            glows: None,
            tints: None,
            heights: None,
            covered: vec![false; pixels],
        }
    }

    /// Takes what ground shows from straight above. `peak` is the glow that 255 stands for.
    fn see(&mut self, pixels: &[gg_model::Seen], peak: f32, extras: &Extras) {
        let clear = || vec![0; pixels.len() * 4];
        let mut glows = extras.glow.map(|_| clear());
        let mut tints = extras.tint.then(clear);
        // What's clear is as low as any.
        let mut heights = (extras.relief).map(|_| [0, 0, 0, 255].repeat(pixels.len()));
        for (index, pixel) in pixels
            .iter()
            .enumerate()
            .filter(|(_, pixel)| pixel.cover > 0.0)
        {
            let at = index * 4..index * 4 + 4;
            let encoded = |color: Vec3| color.to_array().map(|of| byte(linear_to_srgb(of)));
            let [r, g, b] = encoded(pixel.color);
            self.colors[at.clone()].copy_from_slice(&[r, g, b, byte(pixel.cover)]);
            let normal = pixel.normal.normalize_or(Vec3::Z) * 0.5 + Vec3::splat(0.5);
            let normal = normal.to_array().map(byte);
            self.normals[at.start..at.start + 3].copy_from_slice(&normal);
            let rough = gg_renderer::widen_roughness(pixel.roughness, pixel.normal.to_array());
            let surface = [255, byte(rough), byte(pixel.metallic)];
            self.surfaces[at.start..at.start + 3].copy_from_slice(&surface);
            let share = byte(pixel.cover);
            if let Some(glows) = &mut glows
                && pixel.glow != Vec3::ZERO
            {
                let [r, g, b] = encoded(pixel.glow / peak);
                glows[at.clone()].copy_from_slice(&[r, g, b, share]);
            }
            if let Some(tints) = &mut tints {
                tints[at.clone()].copy_from_slice(&[255, 255, 255, byte(pixel.cover * pixel.tint)]);
            }
            if let Some((heights, [low, high])) = heights.as_mut().zip(extras.relief) {
                let height = byte((pixel.height - low) / (high - low).max(1e-6));
                heights[at.start..at.start + 3].fill(height);
            }
            self.covered[index] = true;
        }
        (self.glows, self.tints, self.heights) = (glows, tints, heights);
    }

    /// Takes a shot's `views`, one per [`CHANNELS`] entry, and `lit`, the models as a studio lights them
    /// with how much of that colors take, drawn as `framed` says. `ink` draws its lines, round the
    /// sides too if the cell `wraps`.
    fn shade(
        &mut self,
        views: &[Vec<u8>],
        lit: Option<(Vec<u8>, f32)>,
        ink: Option<Ink>,
        wraps: bool,
        framed: &Framed,
    ) {
        let covered = covered(views);
        let width = framed.size[0] as usize;
        let lit = lit.map(|(lit, amount)| (inset(lit, &covered, width), amount));
        let lines = ink.map(|ink| {
            let normal = |at: usize| unit(&views[0][at * 4..at * 4 + 3]).to_array();
            let per = [framed.sampler.per, SAMPLES as f32];
            (ink, ink.lines(&covered, normal, width, per, wraps))
        });
        self.average(views, lit.as_ref(), lines.as_ref(), &framed.sampler);
        self.bleed();
    }

    /// Averages a direction's `views`, one per [`CHANNELS`] entry, as `sampler` says. Without those of the
    /// surface, it stays the default.
    ///
    /// `lit` is the models as a studio lights them, and how much of that the colors take. `lines`
    /// are the ink's.
    ///
    /// [`covered`] says which samples count. An unlit material shows black but for its base color:
    /// its sample takes the flat normal (+Z) and the default surface, as a sprite's missing maps
    /// do. So a black unlit sample is lost. An outline's sample is the ink's color, as flat.
    fn average(
        &mut self,
        views: &[Vec<u8>],
        lit: Option<&(Vec<u8>, f32)>,
        lines: Option<&(Ink, Lines)>,
        sampler: &Sampler,
    ) {
        let [normals, colors, rest @ ..] = views else {
            unreachable!("a view per channel");
        };
        let width = self.width;
        // A pixel's color, normal, surface and whether any sample covers it.
        let mut drawn = vec![([0; 4], [0; 3], [0; 3], false); self.covered.len()];
        in_rows(&mut drawn, width, |y, row| {
            for (x, drawn) in row.iter_mut().enumerate() {
                let (mut covered, mut all) = (0.0, 0.0);
                let (mut color, mut normal, mut surface) = (Vec3::ZERO, Vec3::ZERO, Vec3::ZERO);
                for (at, weight) in sampler.samples(x, y) {
                    all += weight;
                    let seen = &normals[at..at + 3];
                    let base = &colors[at..at + 3];
                    let unlit = seen == [0, 0, 0];
                    if unlit && base == [0, 0, 0] {
                        if let Some((ink, lines)) = lines
                            && lines.outline[at / 4]
                        {
                            covered += weight;
                            color += decoded(&ink.color) * weight;
                            normal += Vec3::Z * weight;
                            surface += Vec3::new(1.0, 1.0, 0.0) * weight;
                        }
                        continue;
                    }
                    covered += weight;
                    let mut shown = decoded(base);
                    if let Some((lit, amount)) = lit {
                        shown = shown.lerp(decoded(&lit[at..at + 3]), *amount);
                    }
                    if let Some((ink, lines)) = lines
                        && lines.creases[at / 4]
                    {
                        shown = shown.lerp(decoded(&ink.color), ink.creases);
                    }
                    color += shown * weight;
                    if unlit {
                        normal += Vec3::Z * weight;
                        surface += Vec3::new(1.0, 1.0, 0.0) * weight;
                        continue;
                    }
                    normal += unit(seen) * weight;
                    surface += match rest {
                        [occlusion, roughness, metalness] => {
                            Vec3::new(
                                f32::from(occlusion[at]),
                                f32::from(roughness[at]),
                                f32::from(metalness[at]),
                            ) / 255.0
                        }
                        _ => Vec3::new(1.0, 1.0, 0.0),
                    } * weight;
                }
                if covered == 0.0 {
                    continue;
                }
                let color = color / covered;
                let color = [
                    byte(linear_to_srgb(color.x)),
                    byte(linear_to_srgb(color.y)),
                    byte(linear_to_srgb(color.z)),
                    byte(covered / all),
                ];
                let mean_normal = normal / covered;
                let normal = mean_normal.normalize_or(Vec3::Z) * 0.5 + Vec3::splat(0.5);
                let mut surface = surface / covered;
                surface.y = gg_renderer::widen_roughness(surface.y, mean_normal.to_array());
                let [normal, surface] = [normal, surface].map(|map| map.to_array().map(byte));
                *drawn = (color, normal, surface, true);
            }
        });
        for (pixel, (color, normal, surface, covered)) in drawn.into_iter().enumerate() {
            if covered {
                let at = pixel * 4;
                self.colors[at..at + 4].copy_from_slice(&color);
                self.normals[at..at + 3].copy_from_slice(&normal);
                self.surfaces[at..at + 3].copy_from_slice(&surface);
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
    heights: Option<Vec<u8>>,
}

impl Sheets {
    /// Empty sheets: clear colors, a clear white tint, flat normals and the default surface, as a
    /// sprite's missing maps have.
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
            tints: (extras.tint).then(|| [255, 255, 255, 0].repeat(pixels)),
            heights: extras.relief.map(|_| clear()),
        }
    }

    fn all(&mut self) -> impl Iterator<Item = &mut Vec<u8>> {
        [&mut self.colors, &mut self.normals, &mut self.surfaces]
            .into_iter()
            .chain(
                (self.shadows.iter_mut())
                    .chain(&mut self.glows)
                    .chain(&mut self.tints)
                    .chain(&mut self.heights),
            )
    }

    /// Copies what `cell` shows of `shown`, a sheet's cell, to the pixels from `at`, that cell's top
    /// left.
    fn place(&mut self, cell: &Cell, shown: Window, at: [u32; 2]) {
        let [left, top] = at.map(|at| at as usize);
        let row = cell.width * 4;
        let width = self.width;
        let size = [cell.width, cell.colors.len() / 4 / cell.width.max(1)].map(|side| side as i32);
        // How far right of and below the sheet's cell's top left the window's is.
        let across = cell.at[0] - shown.left;
        let down = shown.end()[1] - (cell.at[1] + size[1]);
        let [wide, tall] = shown.size.map(|side| side as i32);
        let columns = (-across).max(0)..(wide - across).min(size[0]);
        let rows = (-down).max(0)..(tall - down).min(size[1]);
        if columns.is_empty() || rows.is_empty() {
            return;
        }
        let maps = [
            Some(&cell.colors),
            Some(&cell.normals),
            Some(&cell.surfaces),
            cell.shadows.as_ref(),
            cell.glows.as_ref(),
            cell.tints.as_ref(),
            cell.heights.as_ref(),
        ];
        let sheets = [
            Some(&mut self.colors),
            Some(&mut self.normals),
            Some(&mut self.surfaces),
            self.shadows.as_mut(),
            self.glows.as_mut(),
            self.tints.as_mut(),
            self.heights.as_mut(),
        ];
        for (sheet, map) in sheets.into_iter().zip(maps) {
            let (Some(sheet), Some(map)) = (sheet, map) else {
                continue;
            };
            for y in rows.clone() {
                let line = y as usize * row;
                let line = &map[line + columns.start as usize * 4..line + columns.end as usize * 4];
                let from = left + (across + columns.start) as usize;
                let at = ((top + (down + y) as usize) * width + from) * 4;
                sheet[at..at + line.len()].copy_from_slice(line);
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

    /// A clip's name may say its own rate or count of frames, which must be one.
    #[test]
    fn a_clip_may_say_its_rate() {
        use pose::Drawn;
        let clips = |all: &[&str]| all.iter().map(|&clip| clip.to_owned()).collect::<Vec<_>>();
        let given = clips(&["idle@6", "walk:4", "Rig:run", "walk"]);
        let read = named(&given).expect("a rate, a count and none");
        let said = [Some(Drawn::Rate(6.0)), Some(Drawn::Frames(4)), None, None];
        assert_eq!(read.iter().map(|it| it.1).collect::<Vec<_>>(), said);
        let names: Vec<&str> = read.iter().map(|it| it.0).collect();
        assert_eq!(names, ["idle", "walk", "Rig:run", "walk"]);
        for bad in [
            "idle@",
            "idle@fast",
            "idle@0",
            "idle@-6",
            "idle@inf",
            "idle:0",
        ] {
            let error = named(&clips(&[bad])).expect_err(bad);
            assert_eq!(error.code(), codes::BAKE_OPTIONS, "{bad}");
        }
    }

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
    fn a_floor_from_above_needs_no_mesh() {
        let path = std::env::temp_dir().join(format!("gg_floor_{}.model", std::process::id()));
        let text = "return gg.floor({ height = 0.03, per_pixel = true }, function(ground)
            return ground:paint('#808080'):surface{ rough = 0.4 } + gg.sphere({ 0, 0, 0 }, 0.2):paint('#ff0000')
        end)";
        std::fs::write(&path, text).unwrap();
        let real = Bake {
            directions: 1,
            pitch: FRAC_PI_2,
            yaw: 0.0,
            pixels_per_metre: Some(2048.0 / 64.0),
            frame: Frame::Tile(1.0),
            gutter: 1,
            height: true,
            ..Bake::default()
        };
        let baked = bake(&[&path], &real);
        let baked = baked.unwrap();
        assert_eq!((baked.size, baked.cell), ([34, 34], [32, 32]));
        assert_eq!(baked.modeled[0].1.triangles, 0);
        let at = |sheet: &[u8], x: usize, y: usize| sheet[(y * 34 + x) * 4..][..4].to_vec();
        assert_eq!(at(&baked.colors, 17, 17), [255, 0, 0, 255]);
        assert_eq!(at(&baked.colors, 2, 2), [128, 128, 128, 255]);
        assert_eq!(at(baked.normals.as_ref().unwrap(), 2, 2)[2], 255);
        assert_eq!(
            at(baked.surfaces.as_ref().unwrap(), 2, 2)[..3],
            [255, 102, 0]
        );
        // The floor is the lowest and the ball's top the highest.
        let (heights, [low, high]) = (baked.heights.unwrap(), baked.relief.unwrap());
        assert_eq!(at(&heights, 2, 2), [0, 0, 0, 255]);
        assert!(at(&heights, 17, 17)[0] > 250);
        assert!(
            (low - 0.03).abs() < 0.001 && (high - 0.2).abs() < 0.005,
            "{low} {high}"
        );
        let unasked = Bake {
            height: false,
            ..real.clone()
        };
        let unasked = bake(&[&path], &unasked).unwrap();
        assert_eq!(
            (unasked.heights, unasked.colors),
            (None, baked.colors.clone())
        );
        // Seen aslant, it takes a mesh and a GPU.
        let aslant = Bake {
            pitch: 1.0,
            ..real.clone()
        };
        assert!(
            from_above(&[&path], &aslant, &Palette::new())
                .unwrap()
                .is_none()
        );
        // So does one that doesn't ask, whatever sees it.
        std::fs::write(&path, text.replace(", per_pixel = true", "")).unwrap();
        let unasked = from_above(&[&path], &real, &Palette::new());
        std::fs::remove_file(&path).unwrap();
        assert!(unasked.unwrap().is_none());
    }

    #[test]
    fn layout_rejects_gutter_overflow_and_oversized_rendered_cell() {
        for gutter in [u32::MAX, u32::MAX / 2, u32::MAX / 2 + 1, MOST_SHEET] {
            let bake = Bake {
                gutter,
                ..Bake::default()
            };
            let error = Layout::of(&bake, 1, None, [64, 64]).expect_err("gutter overflow refused");
            assert_eq!(error.code(), codes::BAKE_TOO_BIG, "gutter={gutter}");
        }

        let many_dirs = Bake {
            directions: u32::MAX,
            ..Bake::default()
        };
        let error =
            Layout::of(&many_dirs, 1, None, [64, 64]).expect_err("directions overflow refused");
        assert_eq!(error.code(), codes::BAKE_TOO_BIG);

        let wide_render = Bake {
            y_scale: 3.0,
            directions: 1,
            ..Bake::default()
        };
        let error = Layout::of(&wide_render, 1, None, [MOST_CELL, MOST_CELL])
            .expect_err("rendered width past 8192 refused");
        assert_eq!(error.code(), codes::BAKE_TOO_BIG);

        let max_render = Bake {
            y_scale: 2.0,
            directions: 1,
            ..Bake::default()
        };
        let layout = Layout::of(&max_render, 1, None, [MOST_CELL, MOST_CELL])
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
            let error = Layout::of(&pivot_bake, 1, None, shape.cell)
                .expect_err("saturated pivot cell refused as too big");
            assert_eq!(error.code(), codes::BAKE_TOO_BIG);

            let tile_bake = Bake {
                frame: Frame::Tile(10.0),
                ..pivot_bake
            };
            let shape = Shape::of(&tile_bake, Framing::Tile(10.0), extent, extent, view);
            let error = Layout::of(&tile_bake, 1, None, shape.cell)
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
            origin: [32.0; 2],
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
        let sampler = Sampler::new([2, 1], 8, 1.0, 0.0);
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
        let views = [normals, colors, occlusion, roughness, metalness];
        cell.average(&views, None, None, &sampler);
        assert_eq!(cell.surfaces[1], 51, "flat tilted face keeps its roughness");
        assert!(
            cell.surfaces[5].abs_diff(181) <= 3,
            "±30° bevel pixel widens roughness from 51 to ~181, got {}",
            cell.surfaces[5]
        );
    }
}
