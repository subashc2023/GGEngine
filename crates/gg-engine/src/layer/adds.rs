//! The assets layers add from files and remove, and the assets the worlds share.

use std::any::type_name;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
#[cfg(feature = "dev")]
use std::time::SystemTime;

use bytemuck::NoUninit;
use gg_core::{Error, Result};
#[cfg(feature = "dev")]
use gg_renderer::Meshes;
use gg_renderer::{
    Blend, Map, Mesh, Mipmaps, ModelParams, ModelVertex, PackedSheet, Shader, ShaderData,
    SpriteSheet, Texels, Texture,
};
use gg_world::WorldInternal;
use tracing::{debug, info, warn};

use super::{Context, Loading};
use crate::assets::{self, Assets};
use crate::cells::ModelRead;
use crate::codes;
use crate::font::{self, Font};
#[cfg(feature = "dev")]
use crate::hot_reload::Asset as HotAsset;
use crate::image::{self, Image};
#[cfg(doc)]
use crate::light::Light;
use crate::loader::{self, Making, Normals};
use crate::model;
use crate::package;
use crate::perf;
use crate::sheet::{self, Described, SheetCells};
#[cfg(doc)]
use crate::{AnimationPlayer, MeshDraw, ModelRoot, PrefabRoot, World};
use crate::{Model, Prefab, Shape, prefab};

/// The most bytes of a sheet's description read: thousands of times what one holds.
const MOST_SHEET: u64 = 1 << 20;

/// The most bytes of a compiled shader SPIR-V read from a game's package: 16 MiB.
const MOST_SHADER: u64 = 16 << 20;

thread_local! {
    /// Whether the active synchronous load is text-named (`load_named`) rather than a layer add.
    static LOADING_NAMED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Scopes [`LOADING_NAMED`] to `named` for the duration of `f`, restoring the previous flag on
/// return or unwind.
pub(super) fn with_loading_named<R>(named: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            LOADING_NAMED.with(|flag| flag.set(self.0));
        }
    }
    let prev = LOADING_NAMED.with(|flag| flag.replace(named));
    let _reset = Reset(prev);
    f()
}

impl Context {
    /// The file `path` names, as the layers' adds and loads take it.
    ///
    /// A relative path is from the asset root ([`App::root`](crate::App::root) or the project's),
    /// as scene text names assets: `ui/hud.ui` is the root's `ui/hud.ui` wherever the game runs,
    /// and in its package. So code needn't join paths to `env!("CARGO_MANIFEST_DIR")`. An absolute
    /// path, or any path without a root, is as given: a relative one is then from the working
    /// directory.
    pub fn resolve_path(&self, path: impl AsRef<Path>) -> PathBuf {
        let path = path.as_ref();
        match &self.project.root {
            Some(root) if path.is_relative() => root.join(path),
            _ => path.to_owned(),
        }
    }

    /// Compiles the Slang shader at `path` for layers to draw meshes of vertex type `V` with.
    ///
    /// Each draw takes parameters of type `P`, such as a color or texture, or `()` for none.
    /// `name` names the shader in errors and GPU captures.
    ///
    /// `blend` sets how the shader's color goes over what's drawn before it, and so whether it
    /// writes depth. An example is [`Blend::Alpha`] for straight alpha, which is how PNGs store it.
    /// Every shader draws only where it's as near as what's there or nearer. An opaque shader
    /// writes depth, so what's drawn behind it later doesn't show over it. A shader that blends
    /// doesn't write depth, so what's behind shows through. The engine checks the contract in
    /// [`gg_renderer::Shaders::add`].
    ///
    /// `V` and `P` derive [`ShaderData`], and the shader declares their fields in the same order.
    /// It warns `renderer.shader_fields`, naming each field, where the two differ in ways that draw
    /// with wrong values.
    ///
    /// In a development run that serves the tool API, the shader recompiles as its file or an
    /// include changes, and the next frame draws with it. A change that doesn't compile, or breaks
    /// the contract, warns, and the shader keeps drawing as before.
    ///
    /// A file added again, by any form of its path, with the same vertex and parameter types and
    /// blend gives the first shader, compiled and reloaded once.
    ///
    /// # Errors
    ///
    /// - `renderer.bad_shader`, with slangc's diagnostics, if it doesn't compile.
    /// - `renderer.shader_mismatch`, with each way it breaks the contract.
    /// - `renderer.shader_files` if slangc's directory in the OS's temporary directory can't be
    ///   made or what it wrote there can't be read.
    /// - `renderer.no_slangc` if slangc can't be run, or in a build without `dev` that isn't
    ///   running from a package.
    pub fn add_shader<V: ShaderData, P: ShaderData>(
        &mut self,
        name: &str,
        path: impl AsRef<Path>,
        blend: Blend,
    ) -> Result<Shader<V, P>> {
        let path = self.resolve_path(path.as_ref());
        let path = path.as_path();
        let named = assets::name_of(self.project.root.as_deref(), path);
        let file = self.project.files.file_of(path);
        let added = &self.project.loaded.shaders;
        let same = |by: &Path| {
            file.as_ref()
                .is_some_and(|file| added.get(by) == Some(file))
        };
        let shader = match self.gpu.shaders.find::<V, P>(blend, same) {
            Some(shader) => shader,
            None if self.reads_package() => {
                let spirv = (self.project.files)
                    .read_as(path, package::Kind::Shader, MOST_SHADER)
                    .map_err(|error| {
                        let message = format!(
                            "shader {name:?} at {} can't be read from the game's package",
                            path.display()
                        );
                        Error::new(gg_renderer::codes::RENDERER_BAD_SHADER, message)
                            .with_source(error)
                    })?;
                self.gpu.shaders.add_compiled(name, path, spirv, blend)?
            }
            #[cfg(feature = "dev")]
            None => self.gpu.shaders.add(name, path, blend)?,
            #[cfg(not(feature = "dev"))]
            None => {
                return Err(Error::new(
                    gg_renderer::codes::RENDERER_NO_SLANGC,
                    format!(
                        "shader {name:?} can't be compiled in a build without `dev`; load it from \
                         the game's package"
                    ),
                ));
            }
        };
        if let Some(file) = file {
            self.project.loaded.shaders.insert(path.to_owned(), file);
        }
        let types = format!("{} {} {blend:?}", layout::<V>(), layout::<P>());
        self.added("shader", &format!("{named} {types}"));
        Ok(shader)
    }

    /// Adds shader `name` from precompiled SPIR-V `spirv` for `path`, for tests built without
    /// `dev`.
    #[doc(hidden)]
    pub fn add_shader_spirv<V: ShaderData, P: ShaderData>(
        &mut self,
        name: &str,
        path: impl AsRef<Path>,
        spirv: Vec<u8>,
        blend: Blend,
    ) -> Result<Shader<V, P>> {
        let path = self.resolve_path(path.as_ref());
        let path = path.as_path();
        let named = assets::name_of(self.project.root.as_deref(), path);
        let file = self.project.files.file_of(path);
        let added = &self.project.loaded.shaders;
        let same = |by: &Path| {
            file.as_ref()
                .is_some_and(|file| added.get(by) == Some(file))
        };
        let shader = match self.gpu.shaders.find::<V, P>(blend, same) {
            Some(shader) => shader,
            None => self.gpu.shaders.add_compiled(name, path, spirv, blend)?,
        };
        if let Some(file) = file {
            self.project.loaded.shaders.insert(path.to_owned(), file);
        }
        let types = format!("{} {} {blend:?}", layout::<V>(), layout::<P>());
        self.added("shader", &format!("{named} {types}"));
        Ok(shader)
    }

    /// Loads the PNG or JPEG file at `path` as a texture for sprites and layers' shaders to sample.
    ///
    /// They sample it through the handle: a sprite's `texture`, or a field of a shader's
    /// parameters. Any PNG loads, and any JPEG that's Huffman-coded at 8 bits, sequential or
    /// progressive. Colors are treated as sRGB-encoded at any profile or gamma of the file, as glTF
    /// requires. Alpha is treated as not multiplied in. Shaders sample colors decoded to linear,
    /// with coordinates from (0, 0) at the top left to (1, 1) at the bottom right. `name` names
    /// the texture in errors and GPU captures.
    ///
    /// Pixels of no alpha near visible ones take their colors, so what a tool left there doesn't
    /// rim soft edges. An image that holds data in its channels keeps them if its ID file says
    /// `exact` and no `.sheet` describes it.
    ///
    /// Adding reads the file and its header, which gives the size, and hands out the handle.
    /// Pixels decode off the main thread, and frames stream them to the GPU within their budget.
    /// Until then the texture samples white (see [`loading`](Self::loading)). A file whose
    /// header reads but whose pixels don't decode loads anyway: it warns `asset.bad_texture` as
    /// it decodes, and samples white. A run from a game's package reads the cooker's BC7
    /// compression.
    ///
    /// In a development run that serves the tool API, the texture takes its file's image again as
    /// the file changes, at any size, once frames have streamed it (hot_reload.rs). A file that
    /// doesn't decode warns, and the texture keeps drawing as before. A test's context,
    /// [`Context::seeded`], decodes on the calling thread as it adds, and warns at once. The add
    /// logs `asset.texture_loaded` and the decode logs `asset.texture_decoded`, each at debug
    /// level with its duration.
    ///
    /// A file added again, by any form of its path, gives the first texture without loading again
    /// (`assets::file_of` resolves it). So does an asset's file renamed or moved since, by its ID.
    /// `name` is then unused, and the texture keeps its first path. After
    /// [`remove_texture`](Self::remove_texture) the file loads anew. Scenes, snapshots, recordings
    /// and the tool API name the texture by its asset ID where its file has one (ARCHITECTURE.md's
    /// Project state), else by that path.
    ///
    /// # Errors
    ///
    /// - `asset.bad_texture` if the file can't be read, isn't a regular file, is over 1 GiB, isn't
    ///   a PNG or JPEG as far as its header shows, or has a side over 8,192 pixels, the most every
    ///   Vulkan 1.4 device takes.
    /// - `renderer.too_many_textures` past the 61,440 textures a renderer holds, the engine's white
    ///   one among them.
    pub fn add_texture(&mut self, name: &str, path: impl AsRef<Path>) -> Result<Texture> {
        let (texture, _) = self.add_image(name, path.as_ref(), |_, _| Ok(()))?;
        Ok(texture)
    }

    /// Adds the texture in the file at `path` for [`add_texture`](Self::add_texture) and
    /// [`add_sprite_sheet`](Self::add_sprite_sheet), and returns it with its size in pixels: the even
    /// sheet's, of a trimmed one.
    ///
    /// `takes` checks the file's path and size before anything is added, and fails the add.
    fn add_image(
        &mut self,
        name: &str,
        path: &Path,
        takes: impl FnOnce(&Path, [u32; 2]) -> Result<()>,
    ) -> Result<(Texture, [u32; 2])> {
        // `ping` says the game is loading, so `gg run` gives the load longer than a hang.
        #[cfg(feature = "dev")]
        let _loading = crate::api::loading();
        let path = self.resolve_path(path);
        let path = path.as_path();
        let named = assets::name_of(self.project.root.as_deref(), path);
        let file = self.project.files.file_of(path);
        let added = match self.loaded_texture(&named, path, file.as_deref()) {
            Some((texture, size)) => {
                takes(path, size)?;
                self.alias(texture, &named);
                (texture, size)
            }
            None => {
                let started = Instant::now();
                #[cfg(feature = "dev")]
                let read_at = SystemTime::now();
                let image = image::load_image(name, path, &self.project.files)?;
                let held = image.size;
                let size = self.packed_at(path, held).map_or(held, |(_, even)| even);
                takes(path, size)?;
                let texels = self.texture_texels(path);
                let rimless = loader::rimless(path, &image, texels);
                let normals = (self.paired_normals(path, &image))
                    .map_or(Normals::None, |(normals, scale)| {
                        Normals::Widen(normals, scale)
                    });
                let (loader, textures) = (&mut self.gpu.loader, &mut self.gpu.textures);
                let making = Making {
                    texels,
                    rimless,
                    normals,
                };
                let texture = loader.load_paired(textures, name, path, image, making)?;
                let id = self.texture_name(&named, path, file.as_deref(), None);
                #[cfg(feature = "dev")]
                self.watch_texture(texture, name, path, read_at, &id);
                self.add_assets(|assets| assets.add_texture(texture, named.clone(), id));
                if let Some(file) = file {
                    self.project.loaded.textures.insert(file, (texture, size));
                }
                texture_loaded(&named, held, started);
                self.added("texture", &named);
                self.describe_sheet(texture, path, held);
                self.pin_texture_if_not_cell(texture);
                return Ok((texture, size));
            }
        };
        self.added("texture", &named);
        self.pin_texture_if_not_cell(added.0);
        Ok(added)
    }

    /// What texels a texture loaded from `path` holds.
    ///
    /// - `<name>.normal.<ext>` loads as UNORM [`Map::Normal`] with its mip chain.
    /// - `<name>.surface.<ext>` loads as UNORM [`Map::MetallicRoughness`] with its mip chain.
    /// - A baked sheet (`<name>.sheet` beside `<name>.png`) loads as [`Mipmaps::AlphaWeighted`].
    /// - Any other texture loads as [`Mipmaps::None`].
    pub(super) fn texture_texels(&self, path: &Path) -> Texels {
        if let Some(map) = sheet::map_kind(path) {
            return Texels::Map(map);
        }
        let mipmaps = if self.has_sheet(path) {
            Mipmaps::AlphaWeighted
        } else {
            Mipmaps::None
        };
        Texels::Color(mipmaps)
    }

    /// The sibling normal map for an uncompressed `<name>.surface.<ext>` whose mip levels widen by
    /// the normals' spread.
    ///
    /// Returns `None` when `image` is already compressed (the cooker already widened its mip
    /// chain) or when the sibling normal map is absent or compressed.
    pub(super) fn paired_normals(&self, path: &Path, image: &Image) -> Option<(Image, f32)> {
        if image.compressed().is_some() || sheet::map_kind(path) != Some(Map::MetallicRoughness) {
            return None;
        }
        sheet::normal_beside(path)
            .and_then(|file| image::load_image("normal map", &file, &self.project.files).ok())
            .filter(|normals| normals.compressed().is_none())
            .map(|normals| (normals, 1.0))
    }

    /// Whether a baked sheet description (`<name>.sheet`) sits beside the colors at `path`.
    fn has_sheet(&self, path: &Path) -> bool {
        let file = sheet::beside(path);
        if self.reads_package() {
            return (self.project.files)
                .read_as(&file, package::Kind::Sheet, MOST_SHEET)
                .is_ok();
        }
        #[cfg(feature = "dev")]
        {
            file.is_file()
        }
        #[cfg(not(feature = "dev"))]
        false
    }

    /// Reads the description of the baked sheet whose colors `texture` loaded from `path`, if a
    /// `.sheet` is beside them, and loads the normal and surface maps it names, which draw its
    /// cells lit.
    ///
    /// `held` is the texture's size in pixels. From a trimmed sheet, or from another map of one, the
    /// texture draws and reports its size as the even sheet it holds.
    ///
    /// A run from a package reads the description the cooker cooked; a development build reads
    /// the file, and a build of neither reads none. A description that doesn't read, or says the
    /// texture holds a trimmed sheet of another size, leaves the texture a plain one, and a map that
    /// doesn't load leaves the sheet without it, each warning `asset.bad_sheet`.
    pub(super) fn describe_sheet(&mut self, texture: Texture, path: &Path, held: [u32; 2]) {
        let named = assets::name_of(self.project.root.as_deref(), &sheet::beside(path));
        let cells = self.sheet_cells(&named, path).and_then(|cells| {
            let trimmed = cells.as_ref().filter(|cells| cells.packed.is_some());
            match trimmed.map(SheetCells::texture_size) {
                Some([wide, tall]) if [wide, tall] != held => Err(Error::new(
                    gg_world::codes::ASSET_BAD_SHEET,
                    format!(
                        "sheet {named} says its colors are {wide}x{tall} pixels, not {}x{}: bake it \
                         again",
                        held[0], held[1]
                    ),
                )),
                _ => Ok(cells),
            }
        });
        let cells = cells.unwrap_or_else(|error| {
            let consequence = "its colors draw as a plain texture";
            gg_core::log_warn!(error, sheet = &*named, "{error:#}; {consequence}");
            None
        });
        self.set_cells(texture, path, held, cells);
    }

    /// Has `texture`, `held` pixels loaded from `path`, draw as the baked sheet of `cells`, with the
    /// maps they name, for [`describe_sheet`](Self::describe_sheet) and a reload. Without cells, it may
    /// still be another map of a trimmed sheet.
    pub(super) fn set_cells(
        &mut self,
        texture: Texture,
        path: &Path,
        held: [u32; 2],
        cells: Option<SheetCells>,
    ) {
        let named = assets::name_of(self.project.root.as_deref(), &sheet::beside(path));
        let Some(cells) = cells else {
            let packed = self.packed_at(path, held).map(|(packed, _)| packed);
            return self.add_assets(|assets| {
                assets.set_sheet(texture, None);
                assets.set_packed(texture, packed);
            });
        };
        let mut map = |wanted: bool, map: &str| {
            if !wanted {
                return None;
            }
            let file = sheet::map_of(path, map);
            match self.add_texture(&format!("{named}'s {map} map"), &file) {
                Ok(texture) => Some(texture),
                Err(error) => {
                    let consequence = format!("it draws without its {map} map");
                    warn!(
                        code = gg_world::codes::ASSET_BAD_SHEET.as_str(),
                        sheet = &*named,
                        "{error:#}; {consequence}"
                    );
                    None
                }
            }
        };
        let normal = map(cells.normal, "normal");
        let surface = map(cells.surface, "surface");
        let described = Described::new(cells, normal, surface);
        self.add_assets(|assets| assets.set_sheet(texture, Some(described)));
    }

    /// How the texture at `path`, of `held` pixels, holds the trimmed sheet whose colors or another map,
    /// such as its shadows, it is, and the even sheet's size. `None` for any other texture.
    pub(super) fn packed_at(
        &self,
        path: &Path,
        held: [u32; 2],
    ) -> Option<(Arc<PackedSheet>, [u32; 2])> {
        let cells = |colors: &Path| {
            let named = assets::name_of(self.project.root.as_deref(), &sheet::beside(colors));
            // Its colors warn of a description that doesn't read.
            self.sheet_cells(&named, colors).ok().flatten()
        };
        let cells = cells(path).or_else(|| cells(&sheet::colors_of(path)?.0))?;
        let own = cells.packed.as_ref()?.size == held;
        own.then(|| Some((Arc::new(cells.layout()?), cells.size)))?
    }

    /// The cells of the sheet described as `named`, beside the colors at `path`: `None` without a
    /// description.
    ///
    /// Fails with `asset.bad_sheet` for a description that doesn't read.
    fn sheet_cells(&self, named: &str, path: &Path) -> Result<Option<SheetCells>> {
        let file = sheet::beside(path);
        if self.reads_package() {
            return match (self.project.files).read_as(&file, package::Kind::Sheet, MOST_SHEET) {
                Ok(bytes) => SheetCells::from_cooked(named, &bytes).map(Some),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(Error::new(
                    gg_world::codes::ASSET_BAD_SHEET,
                    format!("can't read sheet {named}"),
                )
                .with_source(error)),
            };
        }
        #[cfg(feature = "dev")]
        return cells_beside(named, path);
        #[cfg(not(feature = "dev"))]
        Ok(None)
    }

    /// Loads the PNG or JPEG file at `path` as a sprite sheet, for [`SpriteSheet::sprite`] to draw.
    ///
    /// A sheet is a texture, loaded like [`add_texture`](Self::add_texture)'s, cut into cells
    /// `cell` pixels across and down, packed edge to edge from its top left. It's the same texture
    /// whichever adds the file first, with the same levels and description. The texture reloads like
    /// `add_texture`'s, but only at its size, because its sprites have its cells. A trimmed sheet's
    /// (`gg_api::Packed`) counts as the even sheet it holds.
    /// [`remove_texture`](Self::remove_texture) removes `sheet.texture`.
    ///
    /// Fails like `add_texture`, and with `asset.bad_sheet_cells` if a side of `cell` is 0
    /// or more than the image's.
    pub fn add_sprite_sheet(
        &mut self,
        name: &str,
        path: impl AsRef<Path>,
        cell: [u32; 2],
    ) -> Result<SpriteSheet> {
        let fits = |path: &Path, size| fits(name, path, size, cell);
        let (texture, size) = self.add_image(name, path.as_ref(), fits)?;
        #[cfg(feature = "dev")]
        if !self.project.loaded.sheets.contains(&texture) {
            self.project.loaded.sheets.push(texture);
        }
        Ok(SpriteSheet {
            texture,
            size,
            cell,
        })
    }

    /// What's still on its way to the GPU (see [`Loading`]).
    ///
    /// A loading screen shows until it's empty, like a test runs frames until it's empty.
    pub fn loading(&self) -> Loading {
        Loading {
            decoding: self.gpu.loader.pending(),
            glyphs: self.gpu.fonts.waited(),
            streaming: self.gpu.streamed,
        }
    }

    /// Whether bounce light, or point and spot lights' shadows, were still settling in the last frame
    /// the renderer handed back.
    ///
    /// They settle anew after a cut, a load or a change of the lights. After a cut to another scene
    /// [bounce light](crate::Environment::bounce_light) takes some 45 to 60 frames, in which rooms flash
    /// and mottle, and dozens of lights' shadows some 15. Within a scene, or back to one that was there
    /// before, it takes some 10. So a fade that hides a cut lasts until this is false. Where the view
    /// turns or walks on, it can stay true for as long, though light is about as right after those
    /// frames. So end such a fade after some 64 all the same.
    /// It's a few frames late, as frames render behind the game. False in a test's or replay's
    /// context.
    pub fn light_settling(&self) -> bool {
        self.gpu.light_settling
    }

    /// When the engine started, given only the first time it's asked once loading is done.
    ///
    /// Loading is done once the layers have attached and [`loading`](Self::loading) is empty.
    /// The run then logs `engine.loaded`. Returns `None` before and after, and in a test's or
    /// replay's context.
    pub(crate) fn take_loaded(&mut self) -> Option<Instant> {
        if self.run.load_started.is_none() || !self.run.attached || !self.loading().is_empty() {
            return None;
        }
        self.run.load_started.take()
    }

    /// Adds a mesh for layers to draw: triangles, three of `indices` each, indexing `vertices`.
    ///
    /// A vertex is any `#[repr(C)]` type without padding that derives [`ShaderData`].
    /// `name` names the mesh in errors and GPU captures. Give it a unique name so a restart can
    /// find it after assets change order. Frames stream the mesh to the GPU within their budget.
    /// It draws nothing until it's there.
    ///
    /// Fails with `renderer.bad_mesh` if it has no triangles, indices left over from whole
    /// triangles, or an index past its vertices.
    pub fn add_mesh<V: NoUninit>(
        &mut self,
        name: &str,
        vertices: &[V],
        indices: &[u32],
    ) -> Result<Mesh<V>> {
        let mesh = self.gpu.meshes.add(name, vertices, indices)?;
        self.added("mesh", &format!("{name} {}", layout::<V>()));
        Ok(mesh)
    }

    /// Loads the glTF 2.0 model at `path`, a `.gltf` or `.glb` file, and the files it names.
    ///
    /// The model is what its default scene draws: `scene`, or else the first scene.
    /// [`Model::spawn`] places it in worlds as entities. So does a [`ModelRoot`] naming it, and so
    /// do scenes, by its name. `name` names the model in errors and GPU captures.
    ///
    /// Its meshes and images are added once, like [`add_mesh`](Self::add_mesh) and
    /// [`add_texture`](Self::add_texture). Each image is read as far as its header, then decoded
    /// off the main thread with its mip levels. So an image whose pixels don't decode warns and
    /// samples white. Each mesh and image draws once frames have streamed it. The add logs
    /// `asset.model_loaded` with its duration and the meshes and images it added.
    ///
    /// A run from a game's package reads the model as cooked (cooked.rs):
    ///
    /// - meshes optimized, with levels of detail that each draw picks by its size on screen;
    /// - images compressed with their levels: BC7 of colors or values, BC5 of normal maps, and DDS
    ///   blocks as they are.
    ///
    /// A file added again gives the first model until [`remove_model`](Self::remove_model). The
    /// model is named by its asset ID where its file has one, else by its path, like a texture.
    /// Its images are named by the model's name and their places in it, such as
    /// `5f3c9a1e07b2d846#0` or `assets/truck.glb#0`.
    ///
    /// In a development run that serves the tool API, the model takes what its files hold again
    /// as they change (hot_reload.rs). It always takes meshes and images. It also takes nodes and
    /// materials, which its roots' nodes take, unless the run is recorded, in a lockstep session
    /// or follows another.
    ///
    /// # What it reads
    ///
    /// - Each node's transform (a matrix, or translation, rotation and scale) and its
    ///   KHR_lights_punctual light, which becomes a [`Light`] on the node's entity. A point or spot
    ///   light that glowing surfaces shut in takes the radius of its bulb (below).
    /// - Each primitive's positions, normals, tangents, the texture coordinates its material's
    ///   textures name, COLOR_0 (floats or normalized integers) and 8, 16 or 32-bit indices. A
    ///   primitive without normals draws flat. A lit normal map without tangents takes
    ///   MikkTSpace's tangents.
    /// - Each material's glTF metallic-roughness (ARCHITECTURE.md's Rendering), or
    ///   KHR_materials_pbrSpecularGlossiness in its place; normal map and scale; occlusion map and
    ///   strength; emissive factor times KHR_materials_emissive_strength, and its texture; each
    ///   texture's wrapping and whether it magnifies to the nearest texel; alpha mode and cutoff;
    ///   double-sidedness (else only triangles' fronts draw); KHR_materials_unlit;
    ///   KHR_materials_transmission's factor, which makes it glass, showing what's behind it;
    ///   KHR_materials_volume's attenuation, which makes that glass a solid's where it's thick.
    /// - What each material's dielectric reflects: KHR_materials_ior's index and
    ///   KHR_materials_specular's factor and color. KHR_materials_clearcoat's factor, roughness,
    ///   normal map and their textures. KHR_materials_sheen's color and roughness, and their
    ///   textures. KHR_materials_diffuse_transmission's factor and color, and their textures: the
    ///   light a leaf or a curtain lets through. Paths traced show all of it, and the raster no
    ///   clearcoat, sheen, diffuse transmission or specular color on glass.
    /// - Buffers in files in the model's folder, named by URIs relative to the model's and read no
    ///   further than their byteLength, in base64 data URIs, or in a GLB's BIN chunk. Images there
    ///   or in buffer views: PNGs or JPEGs like `add_texture`'s, or BC7 DDS files with one level
    ///   or their full chain, named by a texture's MSFT_texture_dds in place of its source.
    ///   Formats are told apart by their bytes, not the declared types.
    /// - Skins, which move skinned primitives' vertices by their first four joints (JOINTS_0,
    ///   WEIGHTS_0). Joints are nodes in the scene. Animations: clips of linear, stepped or
    ///   cubic-spline translations, rotations and scales, played by an [`AnimationPlayer`] on a
    ///   root.
    ///
    /// # Lamps
    ///
    /// A point or spot light inside its own bulb would be shut in by it, so it takes the bulb's
    /// [radius](Light::radius), which nothing within shades. Of 512 rays from the light spread
    /// evenly, over half must first meet the bulb: glowing surfaces, of an emissive factor above 0 or
    /// unlit, seen from either side. The bulb ends where the next surface met is over half as far
    /// again, and within half a meter. The radius holds 19 in 20 of the bulb's meetings and a tenth
    /// over, 5 mm at least.
    ///
    /// - A shade, a lantern's frame or its glass round the bulb goes on shading the light, by its own
    ///   material: glass without KHR_materials_transmission shuts the light in.
    /// - A light in the open, beside a sign, or in a lantern beside its bulb takes a radius of 0. So
    ///   does one in a room whose walls glow, however near them, as they run on past half a meter.
    /// - The bulb goes on giving off its own light beside its lamp's, mostly a small part of it.
    /// - A placed model's scale doesn't scale the radius, as it doesn't the light's range.
    ///
    /// # What it ignores
    ///
    /// It logs these at info level as `engine.model_ignored`, and the model draws as at rest:
    ///
    /// - cameras, animation channels of morph weights or of nodes outside the scene, JOINTS_1 and
    ///   WEIGHTS_1, and extensions that the model uses without requiring and this doesn't read;
    /// - a material's texture that reads other texture coordinates than its others, or whose image
    ///   another texture samples as what it doesn't, as data where it samples colors; its
    ///   KHR_materials_transmission, KHR_materials_volume and KHR_materials_specular textures, and
    ///   an index of refraction of 0;
    /// - a primitive's TANGENT where its numbers aren't finite, which glTF forbids: those vertices
    ///   draw as without one, and the others keep theirs.
    ///
    /// It ignores these without a log: minification filters, morph targets while their weights are
    /// 0, the other scenes, and anything the scene doesn't reach. It samples trilinearly and
    /// anisotropically, unless a texture magnifies to the nearest texel.
    ///
    /// # Errors
    ///
    /// Nothing is added on failure.
    ///
    /// - `engine.unsupported_model` for glTF the engine doesn't draw: glTF 1, no scene, primitives
    ///   that aren't triangle lists, sparse accessors, accessors without a buffer view, morph
    ///   weights other than 0, a sampler that wraps across and down differently, a texture without
    ///   an image, a required extension except KHR_materials_unlit, KHR_lights_punctual,
    ///   KHR_materials_emissive_strength, KHR_materials_pbrSpecularGlossiness,
    ///   KHR_materials_specular, KHR_materials_transmission, KHR_materials_ior,
    ///   KHR_materials_volume, KHR_materials_clearcoat, KHR_materials_sheen,
    ///   KHR_materials_diffuse_transmission and MSFT_texture_dds, or over 8 GiB to read (buffers,
    ///   images as read and as decoded, vertices and nodes).
    /// - `asset.bad_model` for a file that can't be read, isn't a regular file or isn't glTF, as
    ///   far as reading checks: an accessor past its buffer view; an index past its vertices; a
    ///   skinned primitive without JOINTS_0 and WEIGHTS_0 or moved by a joint past its skin's; a
    ///   skin's joint outside the scene; animation times that don't go up from 0; a node with two
    ///   parents; a matrix that isn't a translation, rotation and scale; a light the extension
    ///   doesn't allow; a transmission, specular, clearcoat or diffuse transmission factor, a
    ///   sheen's or diffuse transmission's color, or a clearcoat's or sheen's roughness, outside
    ///   0 to 1; a specular color below 0; a URI that's
    ///   neither a data URI nor a relative path, or has a `..`; an image that isn't a PNG, JPEG or
    ///   BC7 DDS as far as its header; integers written as floats, such as `1.0`, though glTF
    ///   allows them; positions that span more than the packed vertices reach with an f32, like
    ///   -f32::MAX beside 0.
    /// - `renderer.too_many_textures` if the renderer hasn't room for its images.
    pub fn add_model(&mut self, name: &str, path: impl AsRef<Path>) -> Result<Model> {
        let zone = gg_core::zone!();
        // `ping` says the game is loading, so `gg run` gives the load longer than a hang.
        #[cfg(feature = "dev")]
        let _loading = crate::api::loading();
        let path = self.resolve_path(path.as_ref());
        let path = path.as_path();
        zone.text(path.display());
        let named = assets::name_of(self.project.root.as_deref(), path);
        let file = self.project.files.file_of(path);
        let model = match self.loaded_model(&named, path, file.as_deref()) {
            Some(model) => {
                if self.project.assets.live_model(&named).is_none() {
                    self.add_assets(|assets| assets.alias_model(model, named.clone()));
                }
                model
            }
            None => {
                let started = Instant::now();
                // The read a cell's preparing did on a thread, if it did one.
                let read = self.scene.cells.preparing.models.remove(path);
                let read = read.unwrap_or_else(|| ModelRead::now(name, path, &self.project.files));
                #[cfg(feature = "dev")]
                let read_at = read.at;
                let (imported, files) = read.read?;
                if !imported.ignored.is_empty() {
                    info!(
                        code = codes::ENGINE_MODEL_IGNORED.as_str(),
                        model = name,
                        path = %path.display(),
                        "Model {name:?} draws without what the engine ignores of it: {}",
                        imported.ignored.join(", ")
                    );
                }
                let stores = model::Stores {
                    meshes: &mut self.gpu.meshes,
                    shaders: &mut self.gpu.shaders,
                    textures: &mut self.gpu.textures,
                    materials: &mut self.gpu.materials,
                };
                let added = model::add(name, path, imported, stores, &mut self.gpu.loader);
                let (nodes, made) = added?;
                let id = self.texture_name(&named, path, file.as_deref(), None);
                // Each image is named by the model's ID, or path, and its order in the model.
                let images: Vec<_> = (made.images.iter().enumerate())
                    .map(|(i, &(image, _))| {
                        let at = Some(i);
                        let id = self.texture_name(&named, path, file.as_deref(), at);
                        (image, format!("{named}#{i}").into(), id)
                    })
                    .collect();
                let model = self.add_assets(|assets| {
                    for (image, path, id) in images {
                        assets.add_texture(image, path, id);
                    }
                    assets.add_model(named.clone(), id, nodes)
                });
                // Its images are still decoding, each logging as it's done.
                info!(
                    code = codes::ASSET_MODEL_LOADED.as_str(),
                    model = &*named,
                    meshes = made.meshes.len(),
                    images = made.images.len(),
                    ms = perf::millis(started.elapsed()),
                    "Model loaded"
                );
                self.project.loaded.made.push(made);
                if let Some(file) = file {
                    #[cfg(feature = "dev")]
                    self.watch_model(&file, name, path, files, read_at);
                    self.project.loaded.models.insert(file, model);
                }
                #[cfg(not(feature = "dev"))]
                let _ = files;
                model
            }
        };
        self.added("model", &format!("{named} {}", model_types()));
        self.pin_model_if_not_cell(model);
        Ok(model)
    }

    /// The model of built-in `shape`.
    ///
    /// It's added the first time it's asked for and given again after, like
    /// [`add_model`](Self::add_model) gives a file's. Text names it by [`Shape::name`], such as
    /// `gg:cube`, and that name loads it the same way. Once [removed](Self::remove_model), it's
    /// added anew.
    pub fn shape(&mut self, shape: Shape) -> Model {
        let name = shape.name();
        let model = match self.project.assets.live_model(name) {
            Some(model) => model,
            None => {
                let _zone = gg_core::zone!();
                let stores = model::Stores {
                    meshes: &mut self.gpu.meshes,
                    shaders: &mut self.gpu.shaders,
                    textures: &mut self.gpu.textures,
                    materials: &mut self.gpu.materials,
                };
                let (path, mut imported) = (Path::new(name), shape.imported());
                model::pack_whole(name, &mut imported).expect("a shape's vertices pack");
                let added = model::add(name, path, imported, stores, &mut self.gpu.loader);
                // It has no image to find room for, and its mesh packs.
                let (nodes, made) = added.expect("a shape adds");
                // A shape has no file, so no ID: its name is its path.
                let model =
                    self.add_assets(|assets| assets.add_model(name.into(), name.into(), nodes));
                self.project.loaded.made.push(made);
                model
            }
        };
        self.added("model", &format!("{name} {}", model_types()));
        self.pin_model(model);
        model
    }

    /// Removes `texture`, a texture or a sprite sheet's (`sheet.texture`) that a layer added or
    /// text named.
    ///
    /// A game removes what it draws no more, such as a left level's textures. The GPU lets go of
    /// the texture's image once the frames and copies that may use it have finished. Any of it
    /// still decoding or streaming is dropped. From the frame that takes the removal on, anything
    /// sampling the texture samples white. Its handle is never given out again, so a stale handle
    /// in the world or a snapshot never samples another texture. A development run stops watching
    /// its file. Removing a texture removed already does nothing.
    ///
    /// The simulation reads nothing that changes. The texture keeps its name and path, which the
    /// world's hash, scenes and snapshots read, and its names still find it. The world's sprites
    /// keep it, scene text a tick loads finds it, and a world hashes the same no matter when a
    /// layer removed it. But anything that loads a texture by name or file treats a removed texture
    /// as none, and loads the file anew as another texture. Its names find that texture from then
    /// on. Such loaders are a layer's add, a scene the tool API or a scene file loads, a recorded
    /// or lockstep peer's command or edit, and a restore.
    ///
    /// # Panics
    ///
    /// - If `texture` is the engine's white texture or a page of glyphs, which aren't removed.
    /// - If `texture` is a model's image, which goes with its [model](Self::remove_model).
    /// - If `texture` is another context's.
    pub fn remove_texture(&mut self, texture: Texture) {
        if let Some(why) = self.unremovable(texture) {
            panic!("texture {} {why}", texture.index());
        }
        self.drop_texture(texture, true);
    }

    /// Removes `mesh`, which a layer added, like [`remove_texture`](Self::remove_texture).
    ///
    /// The GPU lets go of the mesh's buffers once the frames and copies that may use them have
    /// finished. Every draw of the mesh draws nothing from the frame that takes the removal on.
    /// Its handle is never given out again. The simulation reads nothing of it, because the
    /// world's hash reads nothing of a [`MeshDraw`]. Removing a mesh removed already does nothing.
    ///
    /// # Panics
    ///
    /// - If `mesh` is the engine's quad, which sprites, circles, lines and text are drawn on.
    /// - If `mesh` is a model's, which goes with its [model](Self::remove_model).
    /// - If `mesh` is another context's.
    pub fn remove_mesh<V>(&mut self, mesh: Mesh<V>) {
        if let Some(why) = self.unremovable_mesh(mesh.index()) {
            panic!("mesh {} {why}", mesh.index());
        }
        self.drop_mesh(mesh.index());
    }

    /// Removes `model`, which a layer added or text named, and its meshes and images with it.
    ///
    /// The meshes and images go like [`remove_mesh`](Self::remove_mesh) and
    /// [`remove_texture`](Self::remove_texture). From the frame that takes the removal on, what
    /// draws them draws nothing, or samples white. A development run stops watching the model's
    /// files. The model keeps its name, path and nodes. So a root naming it spawns what it did,
    /// at any time it was removed, as draws that draw nothing. Anything that loads the model by
    /// name or file loads it anew, as another model, like for a texture. Removing a model removed
    /// already does nothing.
    ///
    /// # Panics
    ///
    /// - If `model` is another context's.
    pub fn remove_model(&mut self, model: Model) {
        if model.index() >= self.project.loaded.made.len() {
            panic!("model {} is another context's", model.index());
        }
        self.scene.cells.assets.on_model_removed(model);
        if self.project.assets.model_removed(model) {
            return;
        }
        let made = &mut self.project.loaded.made[model.index()];
        let (meshes, materials, images) = (
            made.meshes.clone(),
            made.materials.clone(),
            made.images.clone(),
        );
        for (_, spread) in made.spreads.drain(..) {
            self.gpu.textures.remove(spread);
            self.gpu.loader.forget(spread);
        }
        made.skinned.clear();
        for mesh in meshes {
            self.gpu.meshes.remove(mesh);
        }
        for material in materials {
            self.gpu.materials.remove(material);
        }
        for (image, _) in images {
            self.drop_texture(image, false);
        }
        let files = self.project.loaded.models.iter();
        let files: Vec<PathBuf> = files
            .filter(|&(_, &loaded)| loaded == model)
            .map(|(file, _)| file.clone())
            .collect();
        for file in files {
            self.project.loaded.models.remove(&file);
            #[cfg(feature = "dev")]
            if let Some(hot_reload) = &mut self.dev.hot_reload {
                hot_reload.unwatch(HotAsset::Model(file));
            }
        }
        let note = format!(
            "removed model {} {}",
            model.index(),
            self.project.assets.model_path(model)
        );
        self.add_assets(|assets| assets.remove_model(model));
        self.note(note);
    }

    /// Why `texture` isn't removable (see [`remove_texture`](Self::remove_texture)); `None` if it
    /// is.
    pub(super) fn unremovable(&self, texture: Texture) -> Option<&'static str> {
        if self.project.assets.name(texture).is_none() {
            return Some(
                "is the engine's white texture, a page of glyphs or another context's texture, none \
                 of which is removed",
            );
        }
        let mut images = (self.project.loaded.made.iter()).flat_map(|made| &made.images);
        let of_model = images.any(|&(image, _)| image == texture);
        of_model.then_some("is a model's image, which goes with its model, through `remove_model`")
    }

    /// Why the mesh of index `index` isn't removable (see [`remove_mesh`](Self::remove_mesh)).
    pub(super) fn unremovable_mesh(&self, index: u32) -> Option<&'static str> {
        if index == 0 {
            return Some(
                "is the engine's quad, which sprites, circles, lines and text are drawn on",
            );
        }
        let mut meshes = (self.project.loaded.made.iter()).flat_map(|made| &made.meshes);
        let of_model = meshes.any(|mesh| mesh.index() == index);
        of_model.then_some("is a model's, which goes with its model, through `remove_model`")
    }

    /// Removes `texture` unless it's removed already (see
    /// [`remove_texture`](Self::remove_texture)).
    ///
    /// If `noted`, notes the removal among what the layers added, by index and path. A model's
    /// image goes with its model's note.
    pub(super) fn drop_texture(&mut self, texture: Texture, noted: bool) {
        self.scene.cells.assets.on_texture_removed(texture);
        if self.project.assets.removed(texture) {
            return;
        }
        self.gpu.textures.remove(texture);
        self.gpu.loader.forget(texture);
        (self.project.loaded.textures).retain(|_, &mut (loaded, _)| loaded != texture);
        #[cfg(feature = "dev")]
        {
            self.project.loaded.sheets.retain(|&sheet| sheet != texture);
            if let Some(hot_reload) = &mut self.dev.hot_reload {
                hot_reload.unwatch(HotAsset::Texture(texture));
            }
        }
        let path = self
            .project
            .assets
            .path(texture)
            .expect("a texture removed is named");
        let note = noted.then(|| format!("removed texture {} {path}", texture.index()));
        self.add_assets(|assets| assets.remove_texture(texture));
        if let Some(note) = note {
            self.note(note);
        }
    }

    /// Removes the mesh of index `index` unless it's removed already (see
    /// [`remove_mesh`](Self::remove_mesh)), noting it by index among what the layers added.
    pub(super) fn drop_mesh(&mut self, index: u32) {
        if self.gpu.meshes.remove_index(index) {
            self.note(format!("removed mesh {index}"));
        }
    }

    /// Loads the TrueType or OpenType font at `path`, a `.ttf` or `.otf` file, to draw text in, or
    /// the pixel font a `.font` file draws as text.
    ///
    /// [`draw_text`](Self::draw_text) draws text in the font through the handle. Loading reads the
    /// file, and checks it's a font of outlines. Glyphs bake as text first draws them, from the
    /// outlines of the default instance (a variable font's at its axes' defaults), unhinted
    /// because they draw at any size. A character the font lacks draws from the game's fallback
    /// fonts or the engine's. `name` names the font in errors. The add logs `asset.font_loaded`
    /// with its duration.
    ///
    /// A file added again, by any form of its path, gives the first font without reading it
    /// again. So does an asset's file renamed or moved since, by its ID. Scenes, snapshots,
    /// recordings and the tool API name the font by its asset ID where its file has one, else by
    /// its path, like a texture. In a development run that serves the tool API, the font is read
    /// again off the main thread as its file changes.
    ///
    /// # Errors
    ///
    /// - `asset.bad_font` if the file can't be read, isn't a regular file, is over 256 MiB, or
    ///   isn't a TrueType or OpenType font with outlines (a bitmap-only font isn't), or a `.font`
    ///   file that doesn't read.
    pub fn add_font(&mut self, name: &str, path: impl AsRef<Path>) -> Result<Font> {
        // `ping` says the game is loading, so `gg run` gives the load longer than a hang.
        #[cfg(feature = "dev")]
        let _loading = crate::api::loading();
        let path = self.resolve_path(path.as_ref());
        let path = path.as_path();
        let named = assets::name_of(self.project.root.as_deref(), path);
        let file = self.project.files.file_of(path);
        let font = match self.loaded_font(&named, path, file.as_deref()) {
            Some(font) => {
                if self.project.assets.font(&named).is_none() {
                    self.add_assets(|assets| assets.alias_font(font, named.clone()));
                }
                font
            }
            None => {
                let started = Instant::now();
                #[cfg(feature = "dev")]
                let read_at = SystemTime::now();
                let face = font::load(name, path, &self.project.files)?;
                let id = self.texture_name(&named, path, file.as_deref(), None);
                let font = self.gpu.fonts.push(Some(face));
                #[cfg(feature = "dev")]
                self.watch_font(font, name, path, read_at, &id);
                self.add_assets(|assets| assets.add_font(font, named.clone(), id));
                if let Some(file) = file {
                    self.project.loaded.fonts.insert(file, font);
                }
                info!(
                    code = codes::ASSET_FONT_LOADED.as_str(),
                    font = &*named,
                    ms = perf::millis(started.elapsed()),
                    "Font loaded"
                );
                font
            }
        };
        self.added("font", &named);
        Ok(font)
    }

    /// Loads the project's fallback fonts, and has text draw from them, ahead of the engine's
    /// faces, the characters its own font lacks.
    ///
    /// A font that doesn't load warns with its error, and text falls back to the others. See
    /// [`App::project`](crate::App::project).
    pub(crate) fn add_fallback_fonts(&mut self) {
        let Some(root) = self.project.root.clone() else {
            return;
        };
        let paths = self.project.fallback_fonts.clone();
        let mut fonts = Vec::with_capacity(paths.len());
        for path in &paths {
            match self.add_font(path, package::under(&root, path)) {
                Ok(font) => fonts.push(font),
                Err(error) => gg_core::log_warn!(
                    error,
                    font = &**path,
                    "Text doesn't fall back to {path}, which doesn't load: {error:#}"
                ),
            }
        }
        self.gpu.fonts.set_fallback(&fonts);
    }

    /// Adds the engine's bold font, for its own UI.
    pub(crate) fn add_bold(&mut self) -> Font {
        use crate::game_ui::BOLD as NAME;

        if let Some(font) = self.project.assets.font(NAME) {
            return font;
        }
        let font = self.gpu.fonts.push_bold();
        self.add_assets(|assets| assets.add_font(font, NAME.into(), NAME.into()));
        font
    }

    /// Adds `png`, an alpha-mask image the engine embeds for its own UI, as single-channel
    /// [`Texels::Mask`] (`R8Unorm`) with mip levels, optionally halving down to `max_width` pixels
    /// wide.
    ///
    /// Gives the texture and its uploaded size in pixels. Fails with `renderer.too_many_textures`
    /// if the renderer hasn't room for it.
    ///
    /// # Panics
    ///
    /// - If `png` doesn't decode.
    pub(crate) fn add_embedded_mask(
        &mut self,
        name: &str,
        png: &[u8],
        max_width: Option<u32>,
    ) -> Result<(Texture, [u32; 2])> {
        let (mut size, mut pixels) =
            crate::image::decode_alpha8(png).expect("the engine's own images decode");
        if let Some(max_width) = max_width.map(|width| width.max(1))
            && size[0] > max_width
        {
            (size, pixels) = gg_renderer::downsample_mask(&pixels, size, max_width);
        }
        let texture = self.gpu.textures.add(name, size, pixels, Texels::Mask)?;
        self.add_assets(|assets| assets.add_unnamed(texture));
        Ok((texture, size))
    }

    /// Loads the prefab at `path`, a `.prefab` file holding a scene of one subtree.
    ///
    /// The file is a scene like [`World::save_scene`] saves. [`Prefab::spawn`] and the
    /// [`PrefabRoot`]s naming the prefab spawn instances of it, through the handle. `name` names
    /// it in errors. A file added again, by any form of its path, gives the first prefab. So does
    /// an asset's file renamed or moved since, by its ID. The prefab is named by its asset ID where
    /// its file has one, else by its path, like a texture.
    ///
    /// Its text is read as it loads. The textures, models, fonts and prefabs it names that aren't
    /// loaded yet load after it, like a scene's. Its components are made as instances spawn, of the
    /// types the world has registered, so a text that doesn't load is refused then. The load logs
    /// `asset.prefab_loaded` with its duration, those loads included. In a development run that
    /// serves the tool API, the prefab is read again as its file changes, and every instance takes
    /// what changed (see [`PrefabRoot`]). That doesn't happen if the run is recorded, in a lockstep
    /// session or follows another.
    ///
    /// Fails with `asset.bad_prefab` if the file can't be read, isn't a regular file, is over
    /// 16 MiB, isn't UTF-8, or isn't a scene's RON as far as its syntax and entity IDs go.
    pub fn add_prefab(&mut self, name: &str, path: impl AsRef<Path>) -> Result<Prefab> {
        // `ping` says the game is loading, so `gg run` gives the load longer than a hang.
        #[cfg(feature = "dev")]
        let _loading = crate::api::loading();
        let path = self.resolve_path(path.as_ref());
        let path = path.as_path();
        let named = assets::name_of(self.project.root.as_deref(), path);
        let file = self.project.files.file_of(path);
        let prefab = match self.loaded_prefab(&named, path, file.as_deref()) {
            Some(prefab) => {
                if self.project.assets.prefab(&named).is_none() {
                    self.add_assets(|assets| assets.alias_prefab(prefab, named.clone()));
                }
                prefab
            }
            None => {
                let started = Instant::now();
                #[cfg(feature = "dev")]
                let read_at = SystemTime::now();
                let text: Arc<str> = prefab::read(name, path, &self.project.files)?.into();
                let id = self.texture_name(&named, path, file.as_deref(), None);
                let held = Some(Arc::clone(&text));
                let prefab =
                    self.add_assets(|assets| assets.add_prefab(named.clone(), id.clone(), held));
                #[cfg(feature = "dev")]
                self.watch_prefab(prefab, name, path, read_at, &id);
                if let Some(file) = file {
                    self.project.loaded.prefabs.insert(file, prefab);
                }
                self.added("prefab", &named);
                // Loads what its text names after it, like a scene's load, so that a restored
                // run loads them in the same order. A text that doesn't load is refused as its
                // instances spawn.
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "a text that doesn't load is refused as its instances spawn"
                )]
                let _ = self.load_scene_assets(&text);
                if !self.scene.cells.assets.loading_cell {
                    self.pin_prefab(prefab);
                }
                info!(
                    code = codes::ASSET_PREFAB_LOADED.as_str(),
                    prefab = &*named,
                    ms = perf::millis(started.elapsed()),
                    "Prefab loaded"
                );
                return Ok(prefab);
            }
        };
        self.added("prefab", &named);
        if !self.scene.cells.assets.loading_cell {
            if let Some(text) = self.project.assets.prefab_text(prefab).cloned() {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "a text that doesn't load is refused as its instances spawn"
                )]
                let _ = self.load_scene_assets(&text);
            }
            self.pin_prefab(prefab);
        }
        Ok(prefab)
    }

    /// Records that a layer added or text loaded an asset of `kind`, described by `what`.
    ///
    /// `what` is the asset's name, and for a mesh, shader or model, the types its draws hold the
    /// bytes of. Text-loaded notes (`texture`, `model`, `font`, `prefab`) are prefixed with
    /// `"named "` so rebuilt layer adds never line up with stale text-loaded removals. [`Assets`]
    /// keeps the record.
    pub(super) fn added(&mut self, kind: &str, what: &str) {
        let (meshes, shaders) = (self.gpu.meshes.count(), self.gpu.shaders.count());
        let prefix = if LOADING_NAMED.with(std::cell::Cell::get)
            && matches!(kind, "texture" | "model" | "font" | "prefab")
        {
            "named "
        } else {
            ""
        };
        let added = format!(
            "{prefix}{kind} {meshes} {shaders} {} {what}",
            self.gpu.textures.count()
        );
        self.note(added);
    }

    /// Notes `line` among what the layers added and removed, after
    /// [`note_engine`](Self::note_engine)'s notes.
    ///
    /// Every note goes through here, except the engine's notes that
    /// [`load_restored`](Self::load_restored) takes again.
    fn note(&mut self, line: String) {
        self.note_engine();
        self.add_assets(|assets| assets.note(line));
    }

    /// Notes each shader and mesh that the engine added when first asked for and no note names yet.
    ///
    /// A note reads like `engine shader 5 text`. Shaders come first, then meshes, each in the order
    /// added. Each one shifted the indices of what was added after it. A restored run's frames
    /// don't shift them, so that run adds each one again at its note
    /// ([`load_restored`](Self::load_restored)).
    fn note_engine(&mut self) {
        // Only this and `load_restored` note the engine's assets, once each and at its index, so a
        // count tells whether any is new.
        if self.project.assets.engine_noted()
            == self.gpu.shaders.engine().count() + self.gpu.meshes.engine().count()
        {
            return;
        }
        let added = self.project.assets.added();
        let shaders = self.gpu.shaders.engine();
        let shaders = shaders.map(|(name, at)| format!("engine shader {at} {name}"));
        let meshes = self.gpu.meshes.engine();
        let meshes = meshes.map(|(name, at)| format!("engine mesh {at} {name}"));
        let new: Vec<String> = (shaders.chain(meshes))
            .filter(|line| !added.iter().any(|noted| **noted == **line))
            .collect();
        self.add_assets(|assets| {
            for line in new {
                assets.note(line);
            }
        });
    }

    /// Has `path` name `texture`, which another path to its file added before (see
    /// [`Assets::alias`]), unless it already names a texture that isn't removed.
    pub(super) fn alias(&mut self, texture: Texture, path: &Arc<str>) {
        if self.project.assets.live_texture(path).is_none() {
            self.add_assets(|assets| assets.alias(texture, path.clone()));
        }
    }

    /// Has `add` change the assets the layers added.
    ///
    /// The world shares these assets, and so do the world as edited while a copy plays and the kept
    /// scenes. The context holds them, so a world that took the world's place doesn't lose them.
    /// They're copied only where a copy of the world shares them.
    pub(crate) fn add_assets<R>(&mut self, add: impl FnOnce(&mut Assets) -> R) -> R {
        // The worlds let go of their shares for the change.
        self.world.share_assets(&Arc::default());
        #[cfg(feature = "dev")]
        if let Some(edited) = &mut self.dev.edited {
            edited.world.share_assets(&Arc::default());
        }
        #[cfg(feature = "dev")]
        for kept in &mut self.dev.kept {
            kept.world.share_assets(&Arc::default());
        }
        let added = add(Arc::make_mut(&mut self.project.assets));
        self.share_with_all();
        added
    }

    /// Has every world the context holds share the assets.
    ///
    /// [`add_assets`](Self::add_assets) shares them only with the worlds in place as it runs, so
    /// what sets a world aside calls this once it's back.
    pub(super) fn share_with_all(&mut self) {
        self.world.share_assets(&self.project.assets);
        #[cfg(feature = "dev")]
        if let Some(edited) = &mut self.dev.edited {
            edited.world.share_assets(&self.project.assets);
        }
        #[cfg(feature = "dev")]
        for kept in &mut self.dev.kept {
            kept.world.share_assets(&self.project.assets);
        }
    }

    /// Has the world share the assets again, if a layer put another world in its place (see
    /// [`World::share_assets`](gg_world::WorldInternal::share_assets)).
    pub(crate) fn share_assets(&mut self) {
        self.world.share_assets(&self.project.assets);
    }

    /// The meshes the layers added, which the tool API reads extents from.
    #[cfg(feature = "dev")]
    pub(crate) fn meshes(&self) -> &Meshes {
        &self.gpu.meshes
    }
}

/// Logs `asset.texture_loaded` for texture `named`, of `size` pixels, added from its file in the
/// time since `started`.
///
/// It logs at the debug level, because a game may add many textures. The pixels decode on the
/// loader's threads from then on, and the loader logs the decode. Where the loader decodes inline,
/// like a test's or replay's context's loader, the pixels decoded within that time.
fn texture_loaded(named: &str, size: [u32; 2], started: Instant) {
    debug!(
        code = codes::ASSET_TEXTURE_LOADED.as_str(),
        texture = named,
        ?size,
        ms = perf::millis(started.elapsed()),
        "Texture loaded"
    );
}

/// The cells that the `.sheet` beside the colors at `path` describes, named `named` in errors:
/// `None` without a description.
///
/// Fails with `asset.bad_sheet` for a description that doesn't read.
#[cfg(feature = "dev")]
pub(crate) fn cells_beside(named: &str, path: &Path) -> Result<Option<SheetCells>> {
    let file = sheet::beside(path);
    if !file.is_file() {
        return Ok(None);
    }
    let sheet = gg_api::Sheet::read(&file)
        .map_err(|failure| Error::new(gg_world::codes::ASSET_BAD_SHEET, failure.message))?;
    let cells = SheetCells::from_checked_parts(
        named,
        [sheet.size, sheet.cell],
        (sheet.gutter, sheet.columns),
        (sheet.tile, sheet.span),
        sheet.pivot,
        &sheet.maps,
    )?;
    let cells = cells.with_names((sheet.directions, sheet.front), sheet.cells());
    let packed = sheet.packed.map(|packed| (packed.size, packed.cells));
    let cells = cells.with_crisp(sheet.crisp).with_packed(named, packed)?;
    Ok(Some(cells))
}

/// Checks that cells `cell` pixels across and down fit sprite sheet `name`'s image, from `path`, of
/// `size` pixels.
///
/// Fails with `asset.bad_sheet_cells` if a side of `cell` is 0 or more than the image's.
fn fits(name: &str, path: &Path, size: [u32; 2], cell: [u32; 2]) -> Result<()> {
    let [width, height] = size;
    if !(1..=width).contains(&cell[0]) || !(1..=height).contains(&cell[1]) {
        return Err(Error::new(
            codes::ASSET_BAD_SHEET_CELLS,
            format!(
                "sprite sheet {name:?} at {} is {width}x{height} pixels, but its cells are {}x{}, \
                 where each side is 1 pixel up to the image's",
                path.display(),
                cell[0],
                cell[1]
            ),
        ));
    }
    Ok(())
}

/// Type `T`'s name and size, such as `glam::f32::vec3::Vec3 12`.
///
/// A snapshot's assets say this for the types a draw holds the bytes of. A draw kept in a snapshot
/// comes back only where the types are the same.
fn layout<T>() -> String {
    format!("{} {}", type_name::<T>(), size_of::<T>())
}

/// The types a model's draws hold the bytes of, as the model's `asset` line says them after its
/// path.
pub(crate) fn model_types() -> String {
    format!("{} {}", layout::<ModelVertex>(), layout::<ModelParams>())
}
