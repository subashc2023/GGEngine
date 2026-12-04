//! What `tools/cook` takes from the engine to write a game's package. Not for games.
//!
//! The cooker's output is what a run makes of each file. It takes:
//!
//! - the package's [`Writer`];
//! - fonts, shaders, textures, models and mip levels made, and cooked models read, as a run does;
//! - [`in_order`], to make them on the job system's threads.

use std::path::{Path, PathBuf};

use gg_core::Result;
pub use gg_renderer::{
    Lod, MAX_MESHLET_TRIANGLES, MAX_MESHLET_VERTICES, Map, Meshlet, Meshlets, Mipmaps, ModelMesh,
    ModelVertex, Texels, mip_sizes,
};

pub use crate::bake::{Bake, Baked, Frame, bake, png};
pub use crate::gltf::{Imported, Primitive};
pub use crate::image::{Compressed, Format, Image, decode_ktx2};
pub use crate::jobs::in_order;
use crate::package::Files;
pub use crate::package::{Kind, Writer};
pub use crate::sheet::SheetCells;

/// Font `name`'s file at `path`, baked as [`Context::add_font`](crate::Context::add_font) bakes
/// it, on the threads [`jobs::start`](crate::jobs::start) starts.
///
/// Fails as `add_font` does.
pub fn bake_font(name: &str, path: &Path) -> Result<Vec<u8>> {
    Ok(crate::font::bake(name, path)?.bytes())
}

/// What a UI's node names. A run loads it with the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiAsset {
    Font,
    Texture,
}

/// UI `name`'s file at `path`, read and checked as [`Context::add_ui`](crate::Context::add_ui)
/// reads it.
///
/// That is the file as is, and each font and texture its nodes name, once each, as named. A name
/// is an asset ID or a path from the asset root. A model's image is named by model name and index,
/// like `5f3c9a1e07b2d846#0`. The cooker finds them in the package as a run would, so the package
/// holds no UI a run refuses.
///
/// Fails as `add_ui` does for a file that doesn't read or isn't a UI's.
pub fn read_ui(name: &str, path: &Path) -> Result<ReadUi> {
    let document = crate::game_ui::read(name, path, &Files::default())?;
    let mut named: Vec<(UiAsset, String)> = Vec::new();
    for node in &document.nodes {
        let fonts = node.font.iter().map(|font| (UiAsset::Font, &font.name));
        let textures = node.looks.iter().filter_map(|look| look.texture.as_ref());
        let textures = textures.map(|texture| (UiAsset::Texture, &texture.name));
        for (kind, asset) in fonts.chain(textures) {
            if !named
                .iter()
                .any(|(was, at)| *was == kind && **at == **asset)
            {
                named.push((kind, asset.to_string()));
            }
        }
    }
    let bytes = std::fs::read(path).map_err(|error| {
        let message = format!("can't read UI {name:?} from {}", path.display());
        gg_core::Error::new("engine.bad_ui", message).with_source(error)
    })?;
    Ok(ReadUi { bytes, named })
}

/// A UI's file as [`read_ui`] reads it: bytes and the names in its nodes.
pub struct ReadUi {
    pub bytes: Vec<u8>,
    pub named: Vec<(UiAsset, String)>,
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
/// Fails as `add_texture` does for an unreadable header. Fails with `engine.bad_texture` for
/// pixels that don't decode, where a run warns.
pub fn read_image(name: &str, path: &Path) -> Result<Image> {
    let image = crate::image::load_image(name, path, &Files::default())?;
    crate::image::decode_texture(name, path, image)
}

/// Model `name`'s file at `path` and the files it names, read as
/// [`Context::add_model`](crate::Context::add_model) does: images in RGBA8, primitives of one
/// level.
///
/// Fails as `add_model` does for an unreadable model, and with `engine.bad_model` for an image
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
/// its URI. A path may hold `..`. A data URI or a GLB's own chunk names no file.
///
/// Fails as `read_model` does for an unreadable model.
pub fn model_files(name: &str, path: &Path) -> Result<Vec<PathBuf>> {
    Ok(crate::gltf::read_listing(name, path, &Files::default())?.1)
}

/// What image `image` of `model` holds. That decides its mips and compression, as in a run.
///
/// It is either a data map, with averaged levels, or colors. Colors are alpha-weighted if a masked
/// or blended material samples them, else plainly averaged. If all are masked at one cutoff, the
/// weighting keeps their share at that cutoff.
pub fn texels(model: &Imported, image: usize) -> Texels {
    crate::model::texels(&model.primitives, image)
}

/// Model `name`'s `primitive`: glTF vertices packed as a run packs them, with indices (`levels`
/// among them). Meshlets are left to the cooker.
///
/// Fails with `engine.bad_model`, as `add_model` does, for vertices that don't pack.
pub fn pack(name: &str, primitive: &Primitive, levels: Vec<Lod>) -> Result<ModelMesh> {
    crate::model::pack(name, primitive, levels)
}

/// Image `image` of `model`'s RGBA8 then the rest of its mip chain, smallest last, as a run makes it.
///
/// They're made as [`texels`] says. A metallic-roughness map's roughness is widened by its normal
/// map's spread, where it has a normal map of a size that pairs.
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
    pixels
}

/// `model` (named `name`) cooked, for a run from a package to read instead of its files.
///
/// `images` (each one's KTX2, in order) replace `model`'s. Each primitive's mesh is as [`pack`]
/// packed it and the cooker cut it.
///
/// Fails with `engine.bad_model`, as `add_model` does, for a mesh that doesn't hold together.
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
/// Fails with `engine.bad_model` for bytes that aren't a cooked model or whose image doesn't
/// decode.
pub fn read_cooked_model(name: &str, bytes: &[u8]) -> Result<Imported> {
    let path = Path::new(name);
    let mut imported = crate::cooked::decode(name, path, bytes)?;
    imported.decode_images(name, path)?;
    Ok(imported)
}
