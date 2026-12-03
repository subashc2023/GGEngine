//! Sprites baked from 3D models: a model drawn from each of several directions into sheets of its
//! colors, normals and surface, for lit [`Billboard`](crate::Billboard) sprites in an isometric
//! view.
//!
//! The cooker's `bake` command writes the sheets as PNGs. Each sheet has a row per direction and a
//! cell per row. The normal and surface sheets have the color sheet's size, as a lit sprite's maps
//! must ([`Sprite::normal_map`]).

use std::f32::consts::{FRAC_PI_2, TAU};
use std::path::Path;

use gg_core::math::{DVec3, Mat4, Quat, Vec2, Vec3};
use gg_core::{Error, Result};
#[cfg(doc)]
use gg_renderer::Sprite;
use gg_renderer::{
    Antialiasing, Channel, ColorGrading, DEFAULT_UPLOAD_BUDGET, Draws, Lens, Materials, Meshes,
    Projection, RenderData, Renderer, Scene, Settings, Shaders, Textures, Tonemapper, Ui, Uploads,
    ViewMode, Viewpoint, Viewport,
};

use crate::gltf::Imported;
use crate::loader::Loader;
use crate::model::{self, Stores};
use crate::package::Files;
use crate::{Transform, gltf};

/// How [`bake`] draws a model.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bake {
    /// The directions it faces, a row each: row `k` faces `k` of `directions` turns
    /// counterclockwise from the ground's +X, seen from above.
    pub directions: u32,
    /// A cell's side, in pixels.
    pub cell: u32,
    /// How far the view looks down from level, in radians: 30°, π/6, for the 2:1 tiles of
    /// classic isometric games, and π/2 straight down.
    pub pitch: f32,
    /// How far the view turns about the ground's +Z, in radians: π/4 sees a square grid as
    /// diamonds.
    pub yaw: f32,
}

impl Default for Bake {
    /// Eight directions of 128-pixel cells, seen as classic isometric games see.
    fn default() -> Self {
        Self {
            directions: 8,
            cell: 128,
            pitch: std::f32::consts::FRAC_PI_6,
            yaw: std::f32::consts::FRAC_PI_4,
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

/// The sheets [`bake`] drew, and how to show them.
#[derive(Clone, Debug, PartialEq)]
pub struct Baked {
    /// Each a cell across and a cell per direction down, as RGBA8 rows, top row first.
    ///
    /// - `colors`: the base colors, sRGB-encoded, alpha the share of each pixel the model covers.
    /// - `normals`: the sprite's normal map: each normal in the view's space, -1 to 1 as 0 to 255.
    /// - `surfaces`: occlusion, roughness and metalness, 0 to 1 as 0 to 255.
    pub colors: Vec<u8>,
    pub normals: Vec<u8>,
    pub surfaces: Vec<u8>,
    /// The sheets' size in pixels, across then down.
    pub size: [u32; 2],
    /// How many world units a cell spans: a sprite's scale that shows the model at its size.
    pub span: f32,
    /// Where the model's origin is in a cell, as a [`Billboard`](crate::Billboard)'s pivot: from
    /// -0.5 to 0.5, across then up.
    pub pivot: Vec2,
}

/// How many pixels across and down a baked pixel averages.
const SAMPLES: u32 = 4;

/// The channels drawn, each a frame for each direction.
const CHANNELS: [Channel; 5] = [
    Channel::Normal,
    Channel::BaseColor,
    Channel::Occlusion,
    Channel::Roughness,
    Channel::Metallic,
];

/// Draws model `path` as `bake` says, on the GPU, into sheets of its colors, normals and surface.
///
/// - **Seen.** Orthographically, as from [`Bake::camera`], the model's +Y up in the world's +Z, as
///   a glTF model stands on a 2D world's ground. Row `k` turns its front (+Z, as glTF faces) to
///   `k` of `directions` turns counterclockwise from the ground's +X.
/// - **Framed.** Every row's cell frames the model as the widest direction needs, centered across
///   on its origin. [`Baked::pivot`] says where its origin is.
/// - **Drawn.** Each pixel averages 4 by 4 samples of the channels' views, by what the model
///   covers of it. Pixels it doesn't cover take their covered neighbors' colors at no alpha, so a
///   filtered edge doesn't darken.
/// - Lights, sky and shadows aren't drawn: a lit sprite takes the game's own.
///
/// # Errors
///
/// - `bake.options`: no directions, or a cell of no pixels or past 1,024.
/// - `bake.skinned`: the model has a skin, which this doesn't pose.
/// - `bake.empty`: the model draws nothing.
/// - As a model's read ([`Context::add_model`](crate::Context::add_model)) fails, and as the
///   renderer starts and renders.
pub fn bake(path: &Path, bake: &Bake) -> Result<Baked> {
    let _zone = gg_core::zone!();
    if bake.directions == 0 || bake.cell == 0 || bake.cell > 1024 {
        let message = format!(
            "baking takes 1 or more directions and a cell of 1 to 1,024 pixels, not {} and {}",
            bake.directions, bake.cell
        );
        return Err(Error::new("bake.options", message));
    }
    let name = path.display().to_string();
    let (imported, _) = gltf::read_listing(&name, path, &Files::default())?;
    if imported.parts.iter().any(|part| part.skin.is_some()) {
        let message = format!("{name} has a skin, which baking doesn't pose yet");
        return Err(Error::new("bake.skinned", message));
    }
    let mut baker = Baker::new("gg-cook bake", bake.cell)?;
    baker.draw(&name, path, imported, bake, Framing::Pivot)
}

/// How [`Baker::draw`] frames a model in a cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Framing {
    /// Centered across on its origin, for [`Baked::pivot`]. A skinned part is refused before.
    Pivot,
    /// Centered on what it draws, both ways. A skinned part draws at rest: its vertices as read,
    /// its node's place ignored, as glTF ignores a skinned mesh's node.
    #[cfg(feature = "dev")]
    Centered,
}

/// A headless renderer and the stores it draws from, kept for many models of one cell size.
///
/// Each model's meshes and textures are removed after it's drawn. Its materials stay, because a
/// renderer's materials are never removed, a few dozen bytes each.
pub(crate) struct Baker {
    renderer: Renderer,
    drawing: Drawing,
    /// A cell's side, in pixels.
    pub(crate) cell: u32,
}

impl Baker {
    /// Starts a renderer for cells `cell` pixels square, as app `app_name`.
    pub(crate) fn new(app_name: &'static str, cell: u32) -> Result<Self> {
        let settings = Settings {
            app_name,
            validation: false,
            gpu: None,
            vsync: false,
            uploads: None,
            mesh_shaders: None,
            ray_query: None,
            visibility_buffer: true,
            half_size_occlusion: None,
            upload_budget: DEFAULT_UPLOAD_BUDGET,
            pipeline_cache: None,
            pipeline_cache_file: None,
            capture: None,
        };
        let side = cell * SAMPLES;
        Ok(Self {
            renderer: Renderer::headless(&settings, side, side)?,
            drawing: Drawing::default(),
            cell,
        })
    }

    /// Draws model `name`, `imported` from `path`, as `bake` says and framed as `framing` says,
    /// then removes it from the stores.
    ///
    /// `bake.cell` is this baker's. Fails as [`bake`] does, except for its options and skins.
    pub(crate) fn draw(
        &mut self,
        name: &str,
        path: &Path,
        imported: Imported,
        bake: &Bake,
        framing: Framing,
    ) -> Result<Baked> {
        assert_eq!(bake.cell, self.cell, "a bake of this baker's cell");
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
        let drawn: Vec<(usize, usize)> = (imported.parts.iter().enumerate())
            .filter_map(|(part, at)| at.primitive.map(|primitive| (part, primitive)))
            .collect();
        let turns: Vec<Mat4> = (0..bake.directions).map(|k| turn(bake, k)).collect();
        // The model's reach from its origin, and its extent across and up over every direction.
        let mut reach = 0.0_f32;
        let (mut left, mut right, mut low, mut high) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
        for &(part, primitive) in &drawn {
            for &position in &imported.primitives[primitive].positions {
                let at = places[part].transform_point3(Vec3::from(position));
                reach = reach.max(at.length());
                for turn in &turns {
                    let seen = turn.transform_point3(at);
                    (left, right) = (left.min(seen.x), right.max(seen.x));
                    (low, high) = (low.min(seen.y), high.max(seen.y));
                }
            }
        }
        if drawn.is_empty() || reach.is_nan() || reach <= 0.0 {
            return Err(Error::new("bake.empty", format!("{name} draws nothing")));
        }
        // A margin of a pixel and a half on each side, for the averaged edge.
        let margin = 1.0 + 3.0 / bake.cell as f32;
        let (across, wide): (f32, f32) = match framing {
            Framing::Pivot => (0.0, 2.0 * left.abs().max(right.abs())),
            #[cfg(feature = "dev")]
            Framing::Centered => ((left + right) / 2.0, right - left),
        };
        let span = wide.max(high - low) * margin;
        let middle = (low + high) / 2.0;
        let pivot = Vec2::new(0.0, -middle / span);

        let stores = Stores {
            meshes: &mut self.drawing.meshes,
            shaders: &mut self.drawing.shaders,
            textures: &mut self.drawing.textures,
            materials: &mut self.drawing.materials,
        };
        let mut loader = Loader::inline();
        let (nodes, made) = model::add(name, path, imported, stores, &mut loader)?;
        let viewpoint = Viewpoint {
            position: DVec3::new(f64::from(across), f64::from(middle), 0.0),
            rotation: Quat::IDENTITY,
            projection: Projection::Orthographic {
                height: span,
                near: -reach * 1.01,
                far: reach * 1.01,
            },
        };
        let draws_of = |turn: Mat4| {
            let mut draws = Draws::default();
            for &(part, primitive) in &drawn {
                draws.push_draw(turn * places[part], &nodes.draws[primitive], 0);
            }
            draws
        };
        let sheets = self.sheets(name, &mut loader, viewpoint, &turns, draws_of);
        for &mesh in &made.meshes {
            self.drawing.meshes.remove(mesh);
        }
        for &(texture, _) in &made.images {
            self.drawing.textures.remove(texture);
        }
        let (colors, normals, surfaces) = sheets?;
        Ok(Baked {
            colors,
            normals,
            surfaces,
            size: [self.cell, self.cell * bake.directions],
            span,
            pivot,
        })
    }

    /// Streams what `loader` loads, then draws each of `turns`' draws (`draws_of`) seen from
    /// `viewpoint` into a row of the sheets: colors, normals and surfaces.
    fn sheets(
        &mut self,
        name: &str,
        loader: &mut Loader,
        viewpoint: Viewpoint,
        turns: &[Mat4],
        draws_of: impl Fn(Mat4) -> Draws,
    ) -> Result<(Vec<u8>, Vec<u8>, Vec<u8>)> {
        let Self {
            renderer,
            drawing,
            cell,
        } = self;
        let side = *cell * SAMPLES;
        loader.take(&mut drawing.textures);
        // Everything streamed before the first frame read.
        let still = draws_of(turns[0]);
        for frame in 0.. {
            drawing.render(renderer, side, viewpoint, &still, Channel::BaseColor)?;
            if renderer.streaming().is_empty() && loader.pending() == 0 {
                break;
            }
            loader.take(&mut drawing.textures);
            if frame == 1000 {
                return Err(Error::new(
                    "bake.streaming",
                    format!("{name} was still streaming after 1,000 frames"),
                ));
            }
        }
        let cell = *cell as usize;
        let mut sheets = Sheets::new(cell, cell * turns.len());
        for (row, &turn) in turns.iter().enumerate() {
            let draws = draws_of(turn);
            let mut views: Vec<Vec<u8>> = Vec::with_capacity(CHANNELS.len());
            for channel in CHANNELS {
                drawing.render(renderer, side, viewpoint, &draws, channel)?;
                let pixels = renderer
                    .read_back()?
                    .expect("a headless renderer reads back");
                views.push(pixels);
            }
            sheets.average(&views, row * cell, side as usize);
        }
        sheets.bleed();
        Ok((sheets.colors, sheets.normals, sheets.surfaces))
    }
}

/// The turn of row `k`: from the model's space (+Y up, facing +Z) to the view's, its front
/// turned to the row's direction on the ground (+Z up), seen from [`Bake::camera`].
fn turn(bake: &Bake, k: u32) -> Mat4 {
    let facing = k as f32 / bake.directions as f32 * TAU;
    // Standing: the model's +Y up the ground's +Z, its front (+Z) to the ground's -Y, a quarter
    // turn clockwise from +X. Then turned to face `facing`.
    let standing = Quat::from_rotation_x(FRAC_PI_2);
    let faced = Quat::from_rotation_z(facing + FRAC_PI_2) * standing;
    Mat4::from_quat(bake.camera().inverse() * faced)
}

/// `transform`'s matrix in `f32`, as a model's parts are near its origin.
fn matrix_of(transform: &Transform) -> Mat4 {
    Mat4::from_scale_rotation_translation(
        transform.scale,
        transform.rotation,
        transform.translation.as_vec3(),
    )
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
    /// Renders `draws` seen from `viewpoint` into the renderer's `side`-pixel square, showing
    /// `channel` of shading, on black.
    fn render(
        &mut self,
        renderer: &mut Renderer,
        side: u32,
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
            fog: None,
            reflections: None,
            depth_of_field: None,
            motion_blur: None,
            lens: Lens::NONE,
            viewport: Viewport {
                origin: [0, 0],
                size: [side, side],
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
        let mut delta = egui::TexturesDelta::default();
        let ui = Ui {
            primitives: &[],
            textures: &mut delta,
            pixels_per_point: 1.0,
        };
        renderer.render(data, ui, &mut [])?;
        Ok(())
    }
}

/// The sheets as they're averaged, RGBA8 rows.
struct Sheets {
    width: usize,
    colors: Vec<u8>,
    normals: Vec<u8>,
    surfaces: Vec<u8>,
    /// Each pixel's covered samples, 0 to `SAMPLES²`.
    covered: Vec<u8>,
}

impl Sheets {
    fn new(width: usize, height: usize) -> Self {
        let pixels = width * height;
        Self {
            width,
            colors: vec![0; pixels * 4],
            normals: [128, 128, 255, 255].repeat(pixels),
            surfaces: [255, 255, 0, 255].repeat(pixels),
            covered: vec![0; pixels],
        }
    }

    /// Averages a direction's `views`, one per [`CHANNELS`] entry, each `side` pixels square, into
    /// the cell whose top row is `top`.
    ///
    /// A sample is covered where the normal view isn't black, as an encoded unit normal never is,
    /// or the base color isn't. An unlit material shows black but for its base color: its sample
    /// takes the flat normal (+Z) and the default surface, as a sprite's missing maps do. So a
    /// black unlit sample is lost.
    fn average(&mut self, views: &[Vec<u8>], top: usize, side: usize) {
        let [normals, colors, occlusion, roughness, metalness] = views else {
            unreachable!("a view per channel");
        };
        let n = SAMPLES as usize;
        let cell = side / n;
        for y in 0..cell {
            for x in 0..cell {
                let (mut count, mut color, mut normal) = (0u32, Vec3::ZERO, Vec3::ZERO);
                let mut surface = Vec3::ZERO;
                for sy in 0..n {
                    for sx in 0..n {
                        let at = ((y * n + sy) * side + x * n + sx) * 4;
                        let seen = &normals[at..at + 3];
                        let base = &colors[at..at + 3];
                        let unlit = seen == [0, 0, 0];
                        if unlit && base == [0, 0, 0] {
                            continue;
                        }
                        count += 1;
                        let decoded = |bytes: &[u8]| {
                            Vec3::new(bytes[0].into(), bytes[1].into(), bytes[2].into()) / 255.0
                        };
                        let srgb = decoded(base);
                        color += Vec3::new(linear(srgb.x), linear(srgb.y), linear(srgb.z));
                        if unlit {
                            normal += Vec3::Z;
                            surface += Vec3::new(1.0, 1.0, 0.0);
                            continue;
                        }
                        normal += decoded(seen) * 2.0 - Vec3::ONE;
                        surface += Vec3::new(
                            f32::from(occlusion[at]),
                            f32::from(roughness[at]),
                            f32::from(metalness[at]),
                        ) / 255.0;
                    }
                }
                if count == 0 {
                    continue;
                }
                let pixel = (top + y) * self.width + x;
                let at = pixel * 4;
                let mean = |sum: Vec3| sum / count as f32;
                let color = mean(color);
                let byte = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
                self.colors[at..at + 4].copy_from_slice(&[
                    byte(encoded(color.x)),
                    byte(encoded(color.y)),
                    byte(encoded(color.z)),
                    byte(count as f32 / (n * n) as f32),
                ]);
                let normal = normal.normalize_or(Vec3::Z) * 0.5 + Vec3::splat(0.5);
                self.normals[at..at + 3].copy_from_slice(&normal.to_array().map(byte));
                self.surfaces[at..at + 3].copy_from_slice(&mean(surface).to_array().map(byte));
                self.covered[pixel] = count as u8;
            }
        }
    }

    /// Gives each pixel no sample covers its covered neighbors' mean color, normal and surface,
    /// at no alpha, twice outward. A linear sampler between an edge's pixel and its uncovered
    /// neighbor then blends toward the edge's color instead of black.
    fn bleed(&mut self) {
        let height = self.covered.len() / self.width;
        for _ in 0..2 {
            let filled: Vec<bool> = self.covered.iter().map(|&count| count > 0).collect();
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
                // Filled for the next pass, still uncovered.
                self.covered[pixel] = u8::MAX;
            }
            for count in &mut self.covered {
                if *count == u8::MAX {
                    *count = 1;
                }
            }
        }
    }

    fn sheets(&self) -> [&[u8]; 3] {
        [&self.colors, &self.normals, &self.surfaces]
    }
}

/// An sRGB-encoded channel, 0 to 1, decoded.
pub(crate) fn linear(encoded: f32) -> f32 {
    if encoded <= 0.04045 {
        encoded / 12.92
    } else {
        gg_core::math::libm::powf((encoded + 0.055) / 1.055, 2.4)
    }
}

/// A linear channel, 0 to 1, sRGB-encoded.
pub(crate) fn encoded(linear: f32) -> f32 {
    if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * gg_core::math::libm::powf(linear, 1.0 / 2.4) - 0.055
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
