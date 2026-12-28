//! What `tools/cook` takes from the engine to write a game's package. Not for games.
//!
//! The cooker's output is what a run makes of each file. It takes:
//!
//! - the package's [`Writer`];
//! - fonts read, and shaders, textures, models and mip levels made, and cooked models read, as a
//!   run does;
//! - [`Scenes`], to find what scenes name as a run does;
//! - [`in_order`], to make them on the job system's threads.

use std::path::{Path, PathBuf};

use gg_core::{Error, Result};
pub use gg_renderer::{
    Map, Mipmaps, ModelMesh, Texels, add_levels, add_map_mipmaps, clear_rims, find_sky_sun,
    mip_sizes, widen_by_normals,
};

pub use crate::ecs::SceneName;
pub use gg_world::registry::Asset;

pub use crate::bake::{
    Bake, Baked, Frame, Ink, Motion, Palette, Studio, bake, bake_keeping, bake_with, png,
};
use crate::game_ui;
pub use crate::gltf::{Imported, Primitive};
pub use crate::image::{Compressed, Format, Image, decode_ktx2, sky_sun, with_sky_sun};
pub use crate::jobs::in_order;
pub use crate::modeler::{Modeled, Noticed};
use crate::package::Files;
pub use crate::package::{Kind, Writer};
pub use crate::sheet::{
    SheetCells, beside as sheet_beside, map_kind as sheet_map_kind,
    normal_beside as sheet_normal_beside,
};

/// Font `name`'s file at `path`, checked as [`Context::add_font`](crate::Context::add_font) reads
/// it.
///
/// The package holds the file, and a run bakes its glyphs as text first draws them.
///
/// Fails as `add_font` does.
pub fn read_font(name: &str, path: &Path) -> Result<Vec<u8>> {
    crate::font::cook(name, path)
}

/// What the set that the `.model` file at `path` makes is, `ground`, `cliff`, `ledge`, `sides` or
/// `several`, or `None` for one model. It runs the file and meshes nothing.
///
/// Fails with `asset.bad_model`, the file's line in its message.
pub fn set_of(path: &Path, palette: &Palette) -> Result<Option<&'static str>> {
    let given = crate::modeler::Given {
        palette: palette.clone(),
    };
    crate::modeler::set_of(path, given)
}

/// What a UI file or a theme names, which a run loads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiAsset {
    Font,
    Texture,
    Sound,
}

/// The UI file at `path` from asset root `root`, read and checked as
/// [`Context::add_ui`](crate::Context::add_ui) reads it, with the files it uses.
///
/// `theme` is the project's theme, by its path from the root, whose tokens the file reads over the
/// engine's. The package holds the file as is. The cooker finds what it names there as a run would,
/// so the package holds no UI a run refuses or draws with something missing.
///
/// Fails as `add_ui` does, and as [`read_theme`] does for the theme.
pub fn read_ui(path: &str, root: &Path, theme: Option<&str>) -> Result<ReadUi> {
    Ok(game_ui::check(root, path, theme, false)?.into())
}

/// The theme at `path` from asset root `root`, read and checked as
/// [`Context::set_ui_theme`](crate::Context::set_ui_theme) reads it, like [`read_ui`].
///
/// Fails as `set_ui_theme` does.
pub fn read_theme(path: &str, root: &Path) -> Result<ReadUi> {
    Ok(game_ui::check(root, path, None, true)?.into())
}

/// A UI's file or a theme as [`read_ui`] and [`read_theme`] read it: its bytes, and the fonts,
/// textures and sounds that it names, or a file it uses or its theme does, once each.
///
/// A name is an asset ID or a path from the asset root. A model's image is named by model name and
/// index, like `5f3c9a1e07b2d846#0`. The engine's own, such as `inter` or `gg:move`, are left out.
pub struct ReadUi {
    pub bytes: Vec<u8>,
    pub named: Vec<(UiAsset, String)>,
}

impl From<game_ui::Checked> for ReadUi {
    fn from(checked: game_ui::Checked) -> Self {
        let named = checked.named.into_iter().map(|(kind, name)| {
            let kind = match kind {
                gg_ui::AssetKind::Font => UiAsset::Font,
                gg_ui::AssetKind::Image => UiAsset::Texture,
                gg_ui::AssetKind::Sound => UiAsset::Sound,
            };
            (kind, name)
        });
        Self {
            bytes: checked.text.into_bytes(),
            named: named.collect(),
        }
    }
}

/// Reads scenes and prefabs as a run does, with the engine's own types, to check what they name.
pub struct Scenes(crate::Context);

impl Default for Scenes {
    fn default() -> Self {
        Self(crate::Context::seeded(0))
    }
}

impl Scenes {
    /// The refusals of the names in scene `text`, or in a `prefab`'s, that `refuses` refuses, each
    /// saying its line, entity, component and field as a run's load does.
    ///
    /// A cook has none of the game's own types. Each string in a component of one comes as a
    /// [`SceneName::Text`], which may name anything.
    ///
    /// Fails like a load for text that doesn't read, except for the game's own components.
    pub fn refused(
        &self,
        text: &str,
        prefab: bool,
        refuses: &mut dyn FnMut(SceneName<'_>) -> Option<Error>,
    ) -> Result<Vec<Error>> {
        self.0.world().refused_names(text, prefab, refuses)
    }
}

/// Whether model name `name` is a built-in shape's, such as `gg:cube`, which needs no file.
///
/// `None` for a name that isn't `gg:`'s. Fails with `asset.unknown_shape` for one that no shape
/// has.
pub fn shape(name: &str) -> Option<Result<()>> {
    crate::Shape::named(name).map(|shape| shape.map(drop))
}

/// Whether `name` is an asset's ID, 16 lowercase hex digits. It tells an ID from a path like a run.
pub fn is_id(name: &str) -> bool {
    crate::assets::is_id(name)
}

/// The package entry name for `name`, a path from asset root `root`. Its parts are joined by `/`,
/// with `.` and `..` resolved as written. `None` for an absolute path or one outside the root.
pub fn within(root: &Path, name: &str) -> Option<String> {
    let path = Path::new(name);
    let prefixed = matches!(
        path.components().next(),
        Some(std::path::Component::Prefix(_))
    );
    if path.has_root() || prefixed {
        return None;
    }
    crate::package::within(root, &root.join(path))
}

/// Game shader `name`'s file at `path`, compiled to SPIR-V as
/// [`Context::add_shader`](crate::Context::add_shader) does, with the files it read: its own
/// first, then its includes. Unlike a run, this skips the types' contract check.
///
/// Fails as `add_shader` does, except for the contract.
pub fn compile_shader(name: &str, path: &Path) -> Result<(Vec<u8>, Vec<std::path::PathBuf>)> {
    gg_renderer::compile_shader(name, path)
}

/// Texture `name`'s file at `path`, a PNG or JPEG, decoded to RGBA8 as
/// [`Context::add_texture`](crate::Context::add_texture) does.
///
/// Its pixels are decoded too, so a package holds no texture a run would warn of.
///
/// Fails as `add_texture` does for an unreadable header. Fails with `asset.bad_texture` for
/// pixels that don't decode, where a run warns.
pub fn read_image(name: &str, path: &Path) -> Result<Image> {
    let image = crate::image::load_image(name, path, &Files::default())?;
    crate::image::decode_texture(name, path, image)
}

/// Model `name`'s file at `path` and the files it names, read as
/// [`Context::add_model`](crate::Context::add_model) does: images in RGBA8, primitives of one
/// level.
///
/// Fails as `add_model` does for an unreadable model, and with `asset.bad_model` for an image
/// that doesn't decode (a run warns).
pub fn read_model(name: &str, path: &Path) -> Result<Imported> {
    let (mut imported, _) = crate::gltf::read_listing(name, path, &Files::default())?;
    imported.decode_images(name, path)?;
    Ok(imported)
}

/// The files model `name`'s file at `path` names, as [`read_model`] reads them, without decoding
/// its images.
///
/// The files are `path` first, then each buffer and image file once, as `path`'s folder joined to
/// its URI. A path may hold `..`. A data URI or a GLB's own chunk names no file. A `.model` file's
/// are the modules it requires, directly or not.
///
/// Fails as `read_model` does for an unreadable model.
pub fn model_files(name: &str, path: &Path) -> Result<Vec<PathBuf>> {
    Ok(crate::gltf::read_listing(name, path, &Files::default())?.1)
}

/// The modules that the script or module `text`, at `path` from the asset root, requires by a
/// string literal, by their paths from the root.
pub fn required_modules(path: &str, text: &str) -> Vec<String> {
    let required = crate::luau::required(path, text).into_iter();
    required.map(|(_, module)| module).collect()
}

/// What image `image` of `model` holds. That decides its mips and compression, as in a run.
///
/// It is either a data map, with averaged levels, or colors. Colors are alpha-weighted if a masked
/// or blended material samples them, else plainly averaged. If all are masked at one cutoff, the
/// weighting keeps their share at that cutoff.
pub fn texels(model: &Imported, image: usize) -> Texels {
    crate::model::texels(&model.primitives, image)
}

/// Model `name`'s `primitive` packed from its glTF vertices as a run packs it.
///
/// Its triangles are optimized in place, with levels of detail, and the levels are cut into
/// meshlets, except where it blends or is skinned.
///
/// Fails with `asset.bad_model`, as `add_model` does, for vertices that don't pack.
pub fn pack(name: &str, primitive: &mut Primitive) -> Result<ModelMesh> {
    crate::model::pack(name, primitive)
}

/// Image `image` of `model`'s RGBA8 then the rest of its mip chain, smallest last, as a run makes
/// it.
///
/// They're made as [`texels`] says. A metallic-roughness map's roughness is widened by its normal
/// map's spread, where it has a normal map of a size that pairs. Colors that show by their alpha
/// alone reach into the transparent texels beside them ([`clear_rims`]).
///
/// # Panics
///
/// If the image isn't RGBA8.
pub fn levels(model: &Imported, image: usize) -> Vec<u8> {
    let read = &model.images[image];
    assert_eq!(read.format, Format::Rgba8, "levels are made from RGBA8");
    if let Some(levels) = crate::model::widened_levels(&model.primitives, &model.images, image) {
        return levels;
    }
    let mut pixels = read.pixels.clone();
    gg_renderer::add_levels(&mut pixels, read.size, texels(model, image));
    if crate::model::shows_by_alpha(&model.primitives, image) {
        clear_rims(&mut pixels, read.size);
    }
    pixels
}

/// `model` (named `name`) cooked, for a run from a package to read instead of its files.
///
/// `images` (each one's KTX2, in order) replace `model`'s. Each primitive's mesh is as [`pack`]
/// packed it.
///
/// Fails with `asset.bad_model`, as `add_model` does, for a mesh that doesn't hold together.
///
/// # Panics
///
/// - `images` aren't as many as `model`'s.
/// - A primitive has no mesh.
pub fn model_bytes(name: &str, model: &Imported, images: &[Vec<u8>]) -> Result<Vec<u8>> {
    for primitive in &model.primitives {
        let mesh =
            (primitive.mesh.as_ref()).expect("a cooked model's primitives have their meshes");
        crate::model::check_mesh(name, primitive, mesh)?;
    }
    Ok(crate::cooked::encode(model, images))
}

/// Model `name`'s cooked `bytes` read back as a run reads them (images decoded to BC7). This
/// checks what the cooker wrote.
///
/// Fails with `asset.bad_model` for bytes that aren't a cooked model or whose image doesn't
/// decode.
pub fn read_cooked_model(name: &str, bytes: &[u8]) -> Result<Imported> {
    let path = Path::new(name);
    let mut imported = crate::cooked::decode(name, path, bytes)?;
    imported.decode_images(name, path)?;
    Ok(imported)
}
