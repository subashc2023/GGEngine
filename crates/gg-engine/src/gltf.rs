//! glTF 2.0 models: reads a `.gltf` or `.glb` file into what its default scene draws.
//!
//! Reading also reads the buffers and images the file names. Reading adds nothing anywhere, so a
//! failed read leaves no trace.

mod animation;
mod buffers;
/// The JSON fields reading uses, with glTF's defaults. Lists keep the file's order and attributes
/// go by name, so nothing follows a hash's order.
mod json;
mod lamps;
mod material;
mod mesh;
mod scene;

#[cfg(feature = "dev")]
pub(crate) use material::holds;
pub(crate) use material::{Clearcoat, Material, Sampling, Sheen, Slot, Translucency};
pub use mesh::Primitive;
pub(crate) use scene::{allowed, takes};

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt::Display;
use std::io;
use std::mem;
use std::ops::Range;
use std::path::{Path, PathBuf};

use gg_core::{Error, Result};
use gg_diag::Code;
use gg_renderer::Map;
use tracing::info;

use crate::codes;
#[cfg(doc)]
use crate::image;
use crate::image::Image;
use crate::modeler;
pub(crate) use crate::models::Part;
use crate::package::Files;
use crate::skeleton::{Clip, LARGE_LEAF, LEAF, Skin};

/// What `read` gives: the default scene's parts, the primitives they draw and the images those
/// primitives sample. The cooker reads it through [`cook`](crate::cook).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Imported {
    /// The scene's nodes, plus a child per primitive of a mesh with several, in pre-order.
    pub(crate) parts: Vec<Part>,
    /// Each primitive the scene draws, once, in first-reached order.
    pub primitives: Vec<Primitive>,
    /// Each image a reached material samples, once, in first-reached order.
    ///
    /// Each image is read only as far as its header, for the loader to decode, unless it's already
    /// decoded (hot reload).
    pub images: Vec<Image>,
    /// Each skin a part's node names, once, in first-reached order.
    pub(crate) skins: Vec<Skin>,
    /// Each animation in the file's order, with its channels of nodes in the scene.
    pub(crate) clips: Vec<Clip>,
    /// What a `.model` file says of each clip, which a glTF file can't: whether it plays round, and
    /// the metres a second it goes forward at.
    pub(crate) said: Vec<(bool, f32)>,
    /// What the engine ignores, for an info event: "1 camera", "extension KHR_texture_transform".
    pub(crate) ignored: Vec<String>,
}

impl Imported {
    /// Decodes its images like [`Image::decoded`], for model `name` at `path`. Hot reload and the
    /// cooker need them decoded.
    ///
    /// Fails with `asset.bad_model`, naming the image, for an image that doesn't decode.
    pub(crate) fn decode_images(&mut self, name: &str, path: &Path) -> Result<()> {
        let images = mem::take(&mut self.images).into_iter().enumerate();
        let decoded = images.map(|(i, image)| {
            let model = Model { name, path };
            let decoded = image.decoded();
            decoded.map_err(|problem| {
                model.bad(format!("has image {i}, which doesn't decode: {problem}"))
            })
        });
        self.images = decoded.collect::<Result<_>>()?;
        Ok(())
    }
}

/// The most memory, in bytes, reading a model may take.
///
/// - Its JSON parsed.
/// - Buffers, image files and decoded pixels (held until the loader decodes them).
/// - Primitives' vertices, indices and names, and parts.
/// - While reading: accessors, and the vertices of primitives made flat or split for MikkTSpace.
///
/// The Amazon Lumberyard Bistro (2 GB of BC7 images, 4 million triangles) takes about 4.2 GiB at
/// most. The limit stops a small file filling memory by naming data many times (one PNG as many
/// images). It also stops one filling memory through flat vertices: a corner takes 64 bytes,
/// though a byte indexes it.
pub(crate) const MAX_MEMORY: u64 = 8 << 30;

/// Like [`read`] through [`Files::read`], from `from` (the disk or the game's package). A `.model`
/// file is read as [`modeler`] makes it.
///
/// Also lists the files read, the model's own first, each once. Hot reload watches these files and
/// a package holds them. A file the model names that a link leads out of its folder can't be read
/// ([`Files::read_within`]).
pub(crate) fn read_listing(
    name: &str,
    path: &Path,
    from: &Files,
) -> Result<(Imported, Vec<PathBuf>)> {
    if modeler::is_model(path) {
        let given = modeler::Given::default();
        let (imported, files, modeled) =
            modeler::read(name, path, from, given, modeler::Fineness::Usual)?;
        for noticed in &modeled.findings {
            info!(
                code = codes::ENGINE_MODEL_NOTICED.as_str(),
                model = name,
                path = %noticed.file.display(),
                line = noticed.line,
                "Model {name:?}, line {}: {}",
                noticed.line,
                noticed.message
            );
        }
        return Ok((imported, files));
    }
    let files: RefCell<Vec<PathBuf>> = RefCell::default();
    let folder = (path.parent()).filter(|folder| !folder.as_os_str().is_empty());
    let folder = folder.unwrap_or(Path::new("."));
    let read_file = |file: &Path, most: u64| {
        let mut files = files.borrow_mut();
        if !files.iter().any(|read| read == file) {
            files.push(file.to_owned());
        }
        match file == path {
            true => from.read(file, most),
            false => from.read_within(file, folder, most),
        }
    };
    let imported = read(name, path, read_file, MAX_MEMORY)?;
    Ok((imported, files.into_inner()))
}

/// Reads model `name`'s file at `path`, and the files it names, through `read_file`.
///
/// `read_file` is [`dirs::read_file`](crate::dirs::read_file), or tests' memory. The read counts at
/// most `memory` bytes, like [`MAX_MEMORY`] counts. It takes, ignores and refuses what
/// [`Context::add_model`](crate::Context::add_model) says. A failed check names its element:
/// "accessor 7 reads past buffer view 2".
pub(crate) fn read(
    name: &str,
    path: &Path,
    read_file: impl Fn(&Path, u64) -> io::Result<Vec<u8>>,
    memory: u64,
) -> Result<Imported> {
    let zone = gg_core::zone!();
    zone.text(path.display());
    let model = Model { name, path };
    let mut memory = Memory {
        model,
        held: 0,
        most: memory,
    };
    // Read at most a byte past the memory budget, capped at a GLB header's u32 length.
    let file_cap = memory.most.saturating_add(1).min(u32::MAX.into());
    let file =
        read_file(path, file_cap).map_err(|error| model.bad("can't be read").with_source(error))?;
    memory.hold_for(file.len(), "its file")?;
    let (json, bin) = container(model, &file)?;
    // JSON may start with a byte-order mark.
    let json = json.strip_prefix(b"\xef\xbb\xbf").unwrap_or(json);
    // Count parsed JSON size before serde_json touches it, including the version check.
    memory.hold_for(parsed_size(json), "its JSON parsed")?;
    let not_gltf = |error: serde_json::Error| model.bad("isn't glTF's JSON").with_source(error);
    // Check the version first, because another version's fields may have other types.
    let versioned: json::Versioned = serde_json::from_slice(json).map_err(not_gltf)?;
    check_version(model, &versioned.asset)?;
    let gltf: json::Gltf = serde_json::from_slice(json).map_err(not_gltf)?;

    let read = |extension: &&String| READ_EXTENSIONS.contains(&extension.as_str());
    if let Some(extension) = gltf.extensions_required.iter().find(|e| !read(e)) {
        return Err(model.unsupported(format!(
            "requires extension {extension}, which the engine doesn't read"
        )));
    }
    let mut ignored = Vec::new();
    match gltf.cameras.len() {
        0 => {}
        1 => ignored.push("1 camera".to_owned()),
        count => ignored.push(format!("{count} cameras")),
    }
    ignored.extend(
        (gltf.extensions_used.iter())
            .filter(|e| !read(e))
            .map(|extension| format!("extension {extension}")),
    );
    let mut reader = Reader {
        model,
        read_file,
        gltf: &gltf,
        bin,
        buffers: BTreeMap::new(),
        floats: BTreeMap::new(),
        indices: BTreeMap::new(),
        meshes: BTreeMap::new(),
        images: BTreeMap::new(),
        holds: BTreeMap::new(),
        parts_of: Vec::new(),
        imported: Imported {
            ignored,
            ..Imported::default()
        },
        memory,
    };
    reader.scene()?;
    reader.animations()?;
    lamps::size(&mut reader.imported.parts, &reader.imported.primitives);
    animation::reach(model, &mut reader.imported, &mut reader.memory, LEAF)?;
    Ok(reader.imported)
}

/// Gives the skinned primitives of `imported`, model `name` from `path` made by other than [`read`],
/// their reach, by large leaves, as it may play dozens of clips.
///
/// Fails as `read` does for one that takes too many steps to bound.
pub(crate) fn bound(name: &str, path: &Path, imported: &mut Imported) -> Result<()> {
    let model = Model { name, path };
    let mut memory = Memory {
        model,
        held: 0,
        most: MAX_MEMORY,
    };
    animation::reach(model, imported, &mut memory, LARGE_LEAF)
}

/// The most memory parsing `json` into glTF's types can take, in bytes, counted before parsing it.
///
/// It's counted first because serde_json would take some 64 times the text of a list of empty
/// nodes.
///
/// - Each object counts as the largest type a list holds.
/// - Each string counts as a list's or map's slot plus its bytes.
/// - Each value after a comma counts as a number.
///
/// Room for a list's growth doubles these counts.
///
/// Bistro's 4.8 MB of JSON counts 20 MB, in 3 ms in a release build.
fn parsed_size(json: &[u8]) -> usize {
    /// A string in a list, or a key in a `BTreeMap` half full, with its share of the node.
    const STRING: u64 = 64;
    let (mut objects, mut strings, mut values, mut text) = (0_u64, 0_u64, 0_u64, 0_u64);
    let mut bytes = json.iter();
    while let Some(&byte) = bytes.next() {
        match byte {
            b'{' => objects += 1,
            b',' => values += 1,
            b'"' => {
                strings += 1;
                while let Some(&byte) = bytes.next() {
                    match byte {
                        b'"' => break,
                        b'\\' => _ = bytes.next(),
                        _ => {}
                    }
                    text += 1;
                }
            }
            _ => {}
        }
    }
    let slots = objects * json::LARGEST as u64 + strings * STRING + values * 8;
    usize::try_from(slots.saturating_mul(2).saturating_add(text)).unwrap_or(usize::MAX)
}

/// What [`MAX_MEMORY`] counts as held by a read, and the most, in bytes.
struct Memory<'a> {
    model: Model<'a>,
    held: u64,
    most: u64,
}

impl Memory<'_> {
    /// Counts `bytes` more held, before allocating them. Fails past the most.
    ///
    /// A file's or data URI's bytes are counted once read, so each may overshoot:
    ///
    /// - A buffer's file by a byte, because it's read to one past the room left.
    /// - An image's by [`image::MAX_FILE`].
    /// - A data URI's by fewer bytes than the model's own file holds.
    fn hold(&mut self, bytes: usize) -> Result<()> {
        self.hold_for(bytes, "its buffers, images, vertices and nodes")
    }

    /// Like [`hold`](Self::hold), naming `what` in the error.
    fn hold_for(&mut self, bytes: usize, what: &str) -> Result<()> {
        let held = self.held.saturating_add(bytes as u64);
        if held > self.most {
            return Err(self.model.unsupported(format!(
                "takes more than {} MiB to read, of {what}",
                self.most >> 20
            )));
        }
        self.held = held;
        Ok(())
    }

    /// Counts `bytes` as freed.
    fn release(&mut self, bytes: usize) {
        self.held = self.held.saturating_sub(bytes as u64);
    }

    /// `items` copied, once counted.
    fn copy<T: Clone>(&mut self, items: &[T]) -> Result<Vec<T>> {
        self.hold(size_of_val(items))?;
        Ok(items.to_vec())
    }

    /// `len` of `item`, once counted.
    fn filled<T: Clone>(&mut self, item: T, len: usize) -> Result<Vec<T>> {
        self.hold(len * size_of::<T>())?;
        Ok(vec![item; len])
    }
}

/// The extensions the engine reads: unlit materials, lights, emission above 1, specular-glossiness
/// materials, the specular factors and the transmission factor, a dielectric's IOR, glass's volume,
/// clearcoats, sheens, diffuse transmission, and DDS images sampled instead of textures' sources.
///
/// Builds without `dev` have no gg-api, so the list is here too, and builds with `dev` check that
/// it matches `gg_api::GLTF_READ_EXTENSIONS`.
const READ_EXTENSIONS: [&str; 12] = [
    "KHR_materials_unlit",
    "KHR_lights_punctual",
    "KHR_materials_emissive_strength",
    "KHR_materials_pbrSpecularGlossiness",
    "KHR_materials_specular",
    "KHR_materials_transmission",
    "KHR_materials_ior",
    "KHR_materials_volume",
    "KHR_materials_clearcoat",
    "KHR_materials_sheen",
    "KHR_materials_diffuse_transmission",
    "MSFT_texture_dds",
];
#[cfg(feature = "dev")]
const _: () = {
    assert!(READ_EXTENSIONS.len() == gg_api::GLTF_READ_EXTENSIONS.len());
    let mut i = 0;
    while i < READ_EXTENSIONS.len() {
        let a = READ_EXTENSIONS[i].as_bytes();
        let b = gg_api::GLTF_READ_EXTENSIONS[i].as_bytes();
        assert!(a.len() == b.len());
        let mut j = 0;
        while j < a.len() {
            assert!(a[j] == b[j]);
            j += 1;
        }
        i += 1;
    }
};

const GLB_MAGIC: u32 = u32::from_le_bytes(*b"glTF");
const JSON_CHUNK: u32 = u32::from_le_bytes(*b"JSON");
const BIN_CHUNK: u32 = u32::from_le_bytes(*b"BIN\0");

/// The model that errors name, with its file.
#[derive(Clone, Copy)]
struct Model<'a> {
    name: &'a str,
    path: &'a Path,
}

impl Model<'_> {
    fn error(self, code: Code, problem: impl Display) -> Error {
        let path = self.path.display();
        Error::new(code, format!("model {:?} at {path} {problem}", self.name))
    }

    /// An `asset.bad_model`, for a file that can't be read or isn't glTF.
    fn bad(self, problem: impl Display) -> Error {
        self.error(codes::ASSET_BAD_MODEL, problem)
    }

    /// An `engine.unsupported_model`, for glTF that the engine doesn't draw.
    fn unsupported(self, problem: impl Display) -> Error {
        self.error(codes::ENGINE_UNSUPPORTED_MODEL, problem)
    }

    /// `items[index]`: the file's `what` numbered `index`.
    fn item<'i, T>(self, items: &'i [T], what: &str, index: u32) -> Result<&'i T> {
        (items.get(index as usize)).ok_or_else(|| self.bad(format!("has no {what} {index}")))
    }
}

/// Splits `file` into its JSON and, for a GLB with one, its BIN chunk. Other files are only JSON.
fn container<'f>(model: Model, file: &'f [u8]) -> Result<(&'f [u8], Option<&'f [u8]>)> {
    if word(file, 0) != Some(GLB_MAGIC) {
        return Ok((file, None));
    }
    let (Some(version), Some(length)) = (word(file, 4), word(file, 8)) else {
        return Err(model.bad("is a GLB too short for its header"));
    };
    match version {
        2 => {}
        1 => {
            return Err(model.unsupported(
                "is a GLB of version 1, glTF 1's binary container, where the engine reads glTF 2",
            ));
        }
        _ => {
            return Err(model.bad(format!(
                "is a GLB of version {version}, which glTF doesn't have"
            )));
        }
    }
    let file = (file.get(..length as usize))
        .filter(|_| length >= 12)
        .ok_or_else(|| {
            model.bad(format!(
                "is a GLB whose header says it's {length} bytes, but it's {}",
                file.len()
            ))
        })?;
    let (mut json, mut bin) = (None, None);
    let (mut at, mut chunk) = (12, 0);
    while at < file.len() {
        let past_end = || model.bad("has a GLB chunk past its end");
        let (Some(length), Some(kind)) = (word(file, at), word(file, at + 4)) else {
            return Err(past_end());
        };
        let start = at + 8;
        let end = (start.checked_add(length as usize))
            .filter(|&end| end <= file.len())
            .ok_or_else(past_end)?;
        match (chunk, kind) {
            (0, JSON_CHUNK) => json = Some(&file[start..end]),
            (0, _) => return Err(model.bad("is a GLB that doesn't start with a JSON chunk")),
            (1, BIN_CHUNK) => bin = Some(&file[start..end]),
            // A chunk type glTF leaves to extensions. glTF says to skip it.
            _ => {}
        }
        (at, chunk) = (end, chunk + 1);
    }
    let json = json.ok_or_else(|| model.bad("is a GLB without a JSON chunk"))?;
    Ok((json, bin))
}

/// The little-endian `u32` at `at` in `bytes`, if they reach that far.
fn word(bytes: &[u8], at: usize) -> Option<u32> {
    let bytes = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

/// Fails unless `asset` says glTF 2.x needing no later than 2.0.
fn check_version(model: Model, asset: &json::Asset) -> Result<()> {
    let not_a_version = |field: &str, version: &str| {
        model.bad(format!(
            "has asset.{field} {version:?}, which isn't a glTF version"
        ))
    };
    let version = &asset.version;
    // Only the major number counts, because glTF 1's versions can have more parts, like "1.0.1".
    match version.split('.').next().map(str::parse::<u32>) {
        Some(Ok(2)) => {}
        Some(Ok(_)) => {
            return Err(
                model.unsupported(format!("is glTF {version}, where the engine reads glTF 2"))
            );
        }
        _ => return Err(not_a_version("version", version)),
    }
    if parse_version(version).is_none() {
        return Err(not_a_version("version", version));
    }
    if let Some(min) = &asset.min_version {
        let needs = parse_version(min).ok_or_else(|| not_a_version("minVersion", min))?;
        if needs > (2, 0) {
            return Err(model.unsupported(format!(
                "needs glTF {min} at least, where the engine reads glTF 2.0"
            )));
        }
    }
    Ok(())
}

/// A glTF version's major and minor numbers, such as (2, 0) for "2.0".
fn parse_version(version: &str) -> Option<(u32, u32)> {
    let (major, minor) = version.split_once('.')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// A model as it's read: its JSON and what's been read of it, each once.
struct Reader<'a, F> {
    model: Model<'a>,
    read_file: F,
    gltf: &'a json::Gltf,
    /// The GLB's BIN chunk, if any.
    bin: Option<&'a [u8]>,
    /// Each buffer read, by index: exactly its byteLength.
    buffers: BTreeMap<u32, Cow<'a, [u8]>>,
    /// Each accessor read as an attribute, by index: its components in order, and whether all are
    /// finite. Primitives copy these.
    floats: BTreeMap<u32, (Vec<f32>, bool)>,
    /// Each accessor read as indices, by index. Primitives copy these.
    indices: BTreeMap<u32, Vec<u32>>,
    /// Each mesh read, by index: its range in `imported.primitives`.
    meshes: BTreeMap<u32, Range<usize>>,
    /// Each image read, by index: its place in `imported.images`.
    images: BTreeMap<u32, usize>,
    /// What each image in `imported.images` holds: colors (`None`) or a data map.
    ///
    /// The first texture sampling the image decides.
    holds: BTreeMap<usize, Option<Map>>,
    /// By node: the part it is, if the scene reaches it.
    parts_of: Vec<Option<usize>>,
    imported: Imported,
    memory: Memory<'a>,
}

#[cfg(test)]
pub(crate) mod tests;
