//! Cooked models: a model as the cooker writes it into a game's package.
//!
//! A run from the package reads a cooked model instead of the glTF file and the files the glTF file
//! names. A cooked model holds what [`gltf::read`] makes of those files.
//!
//! - Each primitive's mesh is as the cooker made it, like [`ModelMesh`] holds it: triangles
//!   optimized, with levels of detail, vertices packed and levels cut into meshlets.
//! - Its images are compressed in KTX2 with mip levels, like [`read_ktx2`] reads them. The codec
//!   depends on what each image holds: BC7 of colors or of values, or BC5 or BC7 of a normal map,
//!   like a DDS image holds it.
//!
//! So a run neither decodes PNGs and JPEGs nor makes levels for them. Like the loader, it only
//! takes the levels' blocks out of zstd.
//!
//! In the format, every number is little-endian and every count and length is 32 bits. A string is
//! its length, then its UTF-8:
//!
//! ```text
//! ignored     a count, then each thing the model has that the engine ignores, as a string
//! parts       a count, then each part's name, as a string, empty for none; its translation
//!             (3 f32s), rotation (4) and scale (3); its
//!             parent's index, its primitive's and its skin's, each u32::MAX for none; and its
//!             light's kind,
//!             a byte (0 for none, then directional, point, spot), and, if it has one, its color
//!             (3 f32s), intensity, range (0 for none), inner cone, outer cone and radius (an f32
//!             each)
//! primitives  a count, then each one's name, as a string; its mesh: its packing (8 f32s: offset,
//!             step, offset and scale of its texture coordinates), its vertices' count and each
//!             vertex as `PackedVertex` lays it out (3 u16s, an i16, 4 i16s, 2 u16s and 4 bytes),
//!             its indices' count and its indices, its levels' count and each one's start, count
//!             and error (an f32), its sphere's center (3 f32s) and radius, its meshlets' count and
//!             each one's first vertex, vertex count, first triangle and triangle count, its
//!             center (3 f32s) and radius and its cone (4 bytes), its meshlets' vertices' count and
//!             each, its meshlets' triangles' bytes' count and the bytes, the count of its
//!             levels' meshlets, none or as many as its levels, and each one's first and count,
//!             and its skinned vertices' count, none or as many as its vertices, and each one's
//!             joints and weights (4 u16s each);
//!             its material's color (4 f32s), its workflow, a byte (0 for metallic-roughness, 1 for
//!             specular-glossiness),
//!             then its metallic and roughness (an f32 each) or its specular color (3 f32s) and
//!             glossiness (an f32), its normal scale and occlusion strength (an f32 each),
//!             emission (3 f32s), transmission, ior and specular factor (an f32 each), its specular
//!             color (3 f32s), and its
//!             volume: a solidity flag (a byte: 0 for none, 1 for solid) followed, if solid, by
//!             its attenuation color (3 f32s) and attenuation distance (an f32); its clearcoat: a
//!             flag (a byte: 0 for none, 1 for one) followed, if it has one, by its factor,
//!             roughness and normal scale (an f32 each); its sheen: a flag (a byte: 0 for none, 1
//!             for one) followed, if it has one, by its color (3 f32s) and roughness (an f32); the
//!             diffuse light it lets through: a flag (a byte: 0 for none, 1 for some) followed, if
//!             it lets some, by its share (an f32) and its color (3 f32s); each
//!             of its textures in `Slot`'s order, the clearcoat's 3, the sheen's 2 and the 2 of the
//!             light let through only if it
//!             has one, as its image (u32::MAX for none), whether it's nearest (a byte) and its
//!             wrap (a byte: clamp, repeat, mirror); its alpha mode (a byte: opaque, mask, blend),
//!             the mask's cutoff (an f32), and whether it's double-sided and unlit (a byte each)
//! skins       a count, then each one's joints' count, each joint's part's index, and each joint's
//!             inverse bind matrix (16 f32s, column by column)
//! clips       a count, then each one's name, as a string, its duration (an f32) and its channels'
//!             count, and each channel's part's index, its path (a byte: translation, rotation,
//!             scale), its interpolation (a byte: linear, step, cubic spline), its times' count
//!             and its times, and its values' count and its values (f32s each)
//! images      a count, then each one's KTX2, as its length and its bytes
//! ```
//!
//! Its floats are the bits the reader made. So a model's nodes are the same from a package as from
//! the model's files, and the nodes reach the world hash.

use std::path::Path;
use std::sync::Arc;

use gg_core::math::{Mat4, Quat, Vec2, Vec3};
use gg_core::{Error, Result};
use gg_renderer::{
    AlphaMode, Lod, Lods, Meshlet, Meshlets, ModelMesh, PackedVertex, Packing, SkinVertex, Volume,
    Workflow, Wrap,
};

use crate::codes;
use crate::gltf::{
    self, Clearcoat, Imported, Material, Part, Primitive, Sampling, Sheen, Slot, Translucency,
};
use crate::image::{Image, read_ktx2};
use crate::model;
use crate::package::{Files, Kind};
use crate::skeleton::{Channel, Clip, Interpolation, Path as Moved, Skin};
use crate::{Light, LightKind, Transform};

/// The sentinel for none where the format holds an index.
const NONE: u32 = u32::MAX;

/// Encodes model `imported` as the cooker writes it into a game's package.
///
/// `images` (KTX2, in the model's images' order) replace the model's own images. Each primitive's
/// mesh is the one the cooker made.
///
/// # Panics
///
/// - `images` don't number as many as `imported`'s images.
/// - A primitive has no mesh.
/// - A count or length is past 32 bits.
pub(crate) fn encode(imported: &Imported, images: &[Vec<u8>]) -> Vec<u8> {
    assert_eq!(
        imported.images.len(),
        images.len(),
        "a cooked model holds each of its images"
    );
    let mut bytes = Vec::new();
    count(&mut bytes, imported.ignored.len());
    for ignored in &imported.ignored {
        string(&mut bytes, ignored);
    }
    count(&mut bytes, imported.parts.len());
    for part in &imported.parts {
        encode_part(&mut bytes, part);
    }
    count(&mut bytes, imported.primitives.len());
    for primitive in &imported.primitives {
        string(&mut bytes, &primitive.name);
        let mesh =
            (primitive.mesh.as_ref()).expect("a cooked model's primitives have their meshes");
        encode_mesh(&mut bytes, mesh);
        encode_material(&mut bytes, &primitive.material);
    }
    count(&mut bytes, imported.skins.len());
    for skin in &imported.skins {
        count(&mut bytes, skin.joints.len());
        for &joint in &skin.joints {
            bytes.extend_from_slice(&joint.to_le_bytes());
        }
        for bind in &skin.inverse_binds {
            floats(&mut bytes, &bind.to_cols_array());
        }
    }
    count(&mut bytes, imported.clips.len());
    for clip in &imported.clips {
        encode_clip(&mut bytes, clip);
    }
    count(&mut bytes, images.len());
    for image in images {
        count(&mut bytes, image.len());
        bytes.extend_from_slice(image);
    }
    bytes
}

fn encode_part(bytes: &mut Vec<u8>, part: &Part) {
    string(bytes, part.name.as_deref().unwrap_or(""));
    let Transform {
        translation,
        rotation,
        scale,
    } = part.transform;
    // A model's parts are near its root, where `f32` holds.
    floats(bytes, &translation.as_vec3().to_array());
    floats(bytes, &rotation.to_array());
    floats(bytes, &scale.to_array());
    index(bytes, part.parent);
    index(bytes, part.primitive);
    index(bytes, part.skin);
    let Some(light) = &part.light else {
        bytes.push(0);
        return;
    };
    bytes.push(match light.kind {
        LightKind::Directional => 1,
        LightKind::Point => 2,
        LightKind::Spot => 3,
    });
    floats(bytes, &light.color.to_array());
    floats(
        bytes,
        &[
            light.intensity,
            light.range.unwrap_or(0.0),
            light.inner_cone,
            light.outer_cone,
            light.radius,
        ],
    );
}

fn encode_mesh(bytes: &mut Vec<u8>, mesh: &ModelMesh) {
    let Packing {
        offset,
        step,
        uv_offset,
        uv_scale,
    } = mesh.packing;
    floats(bytes, &offset.to_array());
    floats(bytes, &[step]);
    floats(bytes, &uv_offset.to_array());
    floats(bytes, &uv_scale.to_array());
    count(bytes, mesh.vertices.len());
    for vertex in &mesh.vertices {
        for half in vertex.position {
            bytes.extend_from_slice(&half.to_le_bytes());
        }
        let signed = [
            vertex.sign,
            vertex.normal[0],
            vertex.normal[1],
            vertex.tangent[0],
        ];
        for half in signed.into_iter().chain([vertex.tangent[1]]) {
            bytes.extend_from_slice(&half.to_le_bytes());
        }
        for half in vertex.uv {
            bytes.extend_from_slice(&half.to_le_bytes());
        }
        bytes.extend_from_slice(&vertex.color);
    }
    count(bytes, mesh.indices.len());
    words(bytes, &mesh.indices);
    count(bytes, mesh.lods.levels.len());
    for lod in &mesh.lods.levels {
        words(bytes, &[lod.start, lod.count]);
        floats(bytes, &[lod.error]);
    }
    floats(bytes, &mesh.lods.center.to_array());
    floats(bytes, &[mesh.lods.radius]);
    let meshlets = &mesh.meshlets;
    count(bytes, meshlets.meshlets.len());
    for meshlet in &meshlets.meshlets {
        let Meshlet {
            vertices,
            vertex_count,
            triangles,
            triangle_count,
            center,
            radius,
            cone,
        } = *meshlet;
        words(bytes, &[vertices, vertex_count, triangles, triangle_count]);
        floats(bytes, &center.to_array());
        floats(bytes, &[radius]);
        bytes.extend(cone.map(|byte| byte as u8));
    }
    count(bytes, meshlets.vertices.len());
    words(bytes, &meshlets.vertices);
    count(bytes, meshlets.triangles.len());
    bytes.extend_from_slice(&meshlets.triangles);
    count(bytes, meshlets.levels.len());
    words(bytes, meshlets.levels.as_flattened());
    count(bytes, mesh.skin.len());
    for skinned in &mesh.skin {
        for half in skinned.joints.into_iter().chain(skinned.weights) {
            bytes.extend_from_slice(&half.to_le_bytes());
        }
    }
}

/// Which of a material's textures it's written with, in `Slot`'s order: a clearcoat's, a sheen's and
/// those of the light it lets through only if it has them.
fn textures_of(
    clearcoat: Option<Clearcoat>,
    sheen: Option<Sheen>,
    translucency: Option<Translucency>,
) -> impl Iterator<Item = usize> {
    (Slot::ALL.into_iter())
        .filter(move |slot| match slot {
            Slot::Clearcoat | Slot::ClearcoatRoughness | Slot::ClearcoatNormal => {
                clearcoat.is_some()
            }
            Slot::Sheen | Slot::SheenRoughness => sheen.is_some(),
            Slot::Translucency | Slot::TranslucentColor => translucency.is_some(),
            _ => true,
        })
        .map(|slot| slot as usize)
}

fn encode_material(bytes: &mut Vec<u8>, material: &Material) {
    floats(bytes, &material.base_color);
    match material.workflow {
        Workflow::MetallicRoughness {
            metallic,
            roughness,
        } => {
            bytes.push(0);
            floats(bytes, &[metallic, roughness]);
        }
        Workflow::SpecularGlossiness {
            specular,
            glossiness,
        } => {
            bytes.push(1);
            floats(bytes, &specular.to_array());
            floats(bytes, &[glossiness]);
        }
    }
    floats(bytes, &[material.normal_scale, material.occlusion_strength]);
    floats(bytes, &material.emissive);
    floats(
        bytes,
        &[material.transmission, material.ior, material.specular],
    );
    floats(bytes, &material.specular_color);
    match material.volume {
        None => bytes.push(0),
        Some(volume) => {
            bytes.push(1);
            floats(bytes, &volume.attenuation_color.to_array());
            floats(bytes, &[volume.attenuation_distance]);
        }
    }
    match material.clearcoat {
        None => bytes.push(0),
        Some(coat) => {
            bytes.push(1);
            floats(bytes, &[coat.factor, coat.roughness, coat.normal_scale]);
        }
    }
    match material.sheen {
        None => bytes.push(0),
        Some(sheen) => {
            bytes.push(1);
            floats(bytes, &sheen.color);
            floats(bytes, &[sheen.roughness]);
        }
    }
    match material.translucency {
        None => bytes.push(0),
        Some(through) => {
            bytes.push(1);
            floats(bytes, &[through.factor]);
            floats(bytes, &through.color);
        }
    }
    for slot in textures_of(material.clearcoat, material.sheen, material.translucency) {
        let texture = material.textures[slot];
        index(bytes, texture.map(|texture| texture.image));
        let (nearest, wrap) = texture.map_or((false, Wrap::Repeat), |texture| {
            (texture.nearest, texture.wrap)
        });
        let wrap = match wrap {
            Wrap::Clamp => 0,
            Wrap::Repeat => 1,
            Wrap::Mirror => 2,
        };
        bytes.extend_from_slice(&[u8::from(nearest), wrap]);
    }
    let (alpha, cutoff) = match material.alpha {
        AlphaMode::Opaque => (0, 0.0),
        AlphaMode::Mask { cutoff } => (1, cutoff),
        AlphaMode::Blend => (2, 0.0),
    };
    bytes.push(alpha);
    floats(bytes, &[cutoff]);
    bytes.extend_from_slice(&[u8::from(material.double_sided), u8::from(material.unlit)]);
}

fn encode_clip(bytes: &mut Vec<u8>, clip: &Clip) {
    string(bytes, &clip.name);
    floats(bytes, &[clip.duration]);
    count(bytes, clip.channels.len());
    for channel in &clip.channels {
        bytes.extend_from_slice(&channel.part.to_le_bytes());
        bytes.push(match channel.path {
            Moved::Translation => 0,
            Moved::Rotation => 1,
            Moved::Scale => 2,
        });
        bytes.push(match channel.interpolation {
            Interpolation::Linear => 0,
            Interpolation::Step => 1,
            Interpolation::CubicSpline => 2,
        });
        count(bytes, channel.times.len());
        floats(bytes, &channel.times);
        count(bytes, channel.values.len());
        floats(bytes, &channel.values);
    }
}

fn count(bytes: &mut Vec<u8>, count: usize) {
    let count = u32::try_from(count).expect("a count of 32 bits");
    bytes.extend_from_slice(&count.to_le_bytes());
}

fn floats(bytes: &mut Vec<u8>, floats: &[f32]) {
    for float in floats {
        bytes.extend_from_slice(&float.to_le_bytes());
    }
}

/// Writes `index`, [`NONE`] for none.
fn index(bytes: &mut Vec<u8>, index: Option<usize>) {
    let index = index.map_or(NONE, |index| {
        u32::try_from(index).expect("an index of 32 bits")
    });
    bytes.extend_from_slice(&index.to_le_bytes());
}

fn string(bytes: &mut Vec<u8>, string: &str) {
    count(bytes, string.len());
    bytes.extend_from_slice(string.as_bytes());
}

fn words(bytes: &mut Vec<u8>, words: &[u32]) {
    for word in words {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
}

/// Reads model `name`'s cooked file at `path` from the game's package, through `files`.
///
/// It decodes the file with [`decode`].
///
/// # Errors
///
/// - `asset.bad_model`: the package doesn't hold the file as a cooked model.
/// - Like [`decode`].
pub(crate) fn read(name: &str, path: &Path, files: &Files) -> Result<Imported> {
    let zone = gg_core::zone!();
    zone.text(path.display());
    let bytes = (files.read_as(path, Kind::Model, gltf::MAX_MEMORY)).map_err(|error| {
        let message = format!("model {name:?} at {} can't be read", path.display());
        Error::new(codes::ASSET_BAD_MODEL, message).with_source(error)
    })?;
    decode(name, path, &bytes)
}

/// Reads model `name` from `bytes`, its cooked file at `path`.
///
/// It checks that the model holds what [`gltf::read`] would give:
///
/// - each part after its parent, with a transform and light that [`gltf::takes`] and
///   [`gltf::allowed`] take;
/// - primitives whose materials' numbers are finite and in range, and whose meshes hold together,
///   as [`ModelMesh::check`] checks;
/// - images that read, each the KTX2 of BC7 that [`read_ktx2`] takes, read as far as its header;
/// - no more memory than [`gltf::MAX_MEMORY`], counting its bytes, decoded sections, and what its
///   images decode to.
///
/// # Errors
///
/// - `asset.bad_model`: something above doesn't hold, saying where.
pub(crate) fn decode(name: &str, path: &Path, bytes: &[u8]) -> Result<Imported> {
    decode_within(name, path, bytes, gltf::MAX_MEMORY)
}

fn decode_within(name: &str, path: &Path, bytes: &[u8], most: u64) -> Result<Imported> {
    let bad = |problem: String| {
        let path = path.display();
        let message = format!("model {name:?} at {path} doesn't read as a cooked model: {problem}");
        Error::new(codes::ASSET_BAD_MODEL, message)
    };
    let mut reader = Reader {
        bytes,
        held: 0,
        most,
    };
    reader.charge(bytes.len() as u64).map_err(bad)?;
    let imported = reader.imported().map_err(bad)?;
    if !reader.bytes.is_empty() {
        let message = format!("{} bytes follow its last image", reader.bytes.len());
        return Err(bad(message));
    }
    Ok(imported)
}

struct Reader<'a> {
    bytes: &'a [u8],
    held: u64,
    most: u64,
}

impl<'a> Reader<'a> {
    fn imported(&mut self) -> Result<Imported, String> {
        let ignored_count = self.count(4)?;
        let mut ignored: Vec<String> = self.vec(ignored_count)?;
        for _ in 0..ignored_count {
            ignored.push(self.string()?);
        }
        // A name's length, a transform, three indices and a light's kind.
        let part_count = self.count(57)?;
        let mut parts: Vec<Part> = self.vec(part_count)?;
        for i in 0..part_count {
            let name = self.string()?;
            let name = (!name.is_empty()).then(|| Arc::from(name));
            let [x, y, z, rx, ry, rz, rw, sx, sy, sz] = self.floats()?;
            let transform = Transform {
                translation: Vec3::new(x, y, z).as_dvec3(),
                rotation: Quat::from_xyzw(rx, ry, rz, rw),
                scale: Vec3::new(sx, sy, sz),
            };
            if !gltf::takes(&transform) {
                return Err(format!(
                    "its part {i} has a transform of a number that isn't finite, or of a rotation \
                     that isn't a unit"
                ));
            }
            let parent = self.index()?;
            if parent.is_some_and(|parent| parent >= i) {
                return Err(format!("its part {i} comes before its parent"));
            }
            let primitive = self.index()?;
            let skin = self.index()?;
            if skin.is_some() && primitive.is_none() {
                return Err(format!("its part {i} is skinned, and draws nothing"));
            }
            let light = self
                .light()
                .map_err(|problem| format!("its part {i} {problem}"))?;
            parts.push(Part {
                name,
                transform,
                parent,
                primitive,
                light,
                skin,
            });
        }
        let primitive_count = self.count(1)?;
        let mut primitives: Vec<Primitive> = self.vec(primitive_count)?;
        for i in 0..primitive_count {
            let primitive = self
                .primitive()
                .map_err(|problem| format!("its primitive {i} {problem}"))?;
            primitives.push(primitive);
        }
        if let Some(i) =
            (parts.iter().filter_map(|part| part.primitive)).find(|&i| i >= primitives.len())
        {
            return Err(format!("a part draws primitive {i}, which it hasn't"));
        }
        let skin_count = self.count(4)?;
        let mut skins: Vec<Skin> = self.vec(skin_count)?;
        for i in 0..skin_count {
            let skin = self
                .skin(parts.len())
                .map_err(|problem| format!("its skin {i} {problem}"))?;
            skins.push(skin);
        }
        if let Some(skin) = (parts.iter().filter_map(|part| part.skin)).find(|&s| s >= skins.len())
        {
            return Err(format!("a part is skinned by skin {skin}, which it hasn't"));
        }
        // Each skinned part's primitive must have skin weights, and its vertices are moved only by
        // its skin's joints, like glTF's reader checks.
        for part in &parts {
            let (Some(skin), Some(primitive)) = (part.skin, part.primitive) else {
                continue;
            };
            let joints = skins[skin].joints.len();
            let Some(mesh) = primitives[primitive].mesh.as_ref() else {
                return Err(format!("has primitive {primitive} without a mesh"));
            };
            if mesh.skin.is_empty() {
                return Err(format!(
                    "has primitive {primitive}, which a part skinned by skin {skin} draws, \
                     without skin weights"
                ));
            }
            if let Some(past) = mesh
                .skin
                .iter()
                .flat_map(|vertex| vertex.joints)
                .find(|&j| usize::from(j) >= joints)
            {
                return Err(format!(
                    "has primitive {primitive} moved by joint {past}, past the {joints} of skin \
                     {skin}, which skins it"
                ));
            }
        }
        let clip_count = self.count(12)?;
        let mut clips: Vec<Clip> = self.vec(clip_count)?;
        for i in 0..clip_count {
            let clip = self
                .clip(parts.len())
                .map_err(|problem| format!("its clip {i} {problem}"))?;
            clips.push(clip);
        }
        let image_count = self.count(4)?;
        let mut images: Vec<Image> = self.vec(image_count)?;
        for i in 0..image_count {
            let len = self.count(1)?;
            // Charge its raw file bytes before copying, then what it decodes to.
            let raw = self.copy_bytes(len)?;
            let image = read_ktx2(raw)
                .map_err(|problem| format!("its image {i} doesn't read: {problem}"))?;
            self.charge(image.decoded_len() as u64)?;
            images.push(image);
        }
        let mut samples = (primitives.iter())
            .flat_map(|primitive| primitive.material.textures.into_iter().flatten())
            .map(|texture| texture.image);
        if let Some(i) = samples.find(|&i| i >= images.len()) {
            return Err(format!("a material samples image {i}, which it hasn't"));
        }
        // Each image is compressed for how its materials sample it: as colors, values or a normal
        // map. Reading the model left each image as one of these.
        for (i, image) in images.iter().enumerate() {
            let texels = model::texels(&primitives, i);
            if !image.compressed().is_some_and(|held| held.holds(texels)) {
                return Err(format!(
                    "its image {i} holds {:?}, where its materials sample it as {texels:?}",
                    image.compressed()
                ));
            }
        }
        Ok(Imported {
            parts,
            primitives,
            images,
            skins,
            clips,
            ignored,
            ..Imported::default()
        })
    }

    /// Reads a skin of a model of `parts` parts.
    ///
    /// Each joint is one of the parts, and the inverse bind matrices are finite. The error says
    /// what's wrong.
    fn skin(&mut self, parts: usize) -> Result<Skin, String> {
        // A joint's part and its matrix.
        let count = self.count(68)?;
        if count == 0 {
            return Err("has no joints".to_owned());
        }
        let mut joints: Vec<u32> = self.vec(count)?;
        for _ in 0..count {
            joints.push(self.u32()?);
        }
        if let Some(joint) = joints.iter().find(|&&joint| joint as usize >= parts) {
            return Err(format!("has a joint of part {joint}, of its {parts}"));
        }
        let mut inverse_binds: Vec<Mat4> = self.vec(count)?;
        for _ in 0..count {
            inverse_binds.push(Mat4::from_cols_array(&self.floats()?));
        }
        if !inverse_binds.iter().all(Mat4::is_finite) {
            return Err("has an inverse bind matrix of a number that isn't finite".to_owned());
        }
        Ok(Skin {
            joints,
            inverse_binds,
        })
    }

    /// Reads a clip of a model of `parts` parts.
    ///
    /// Each channel is of one of the parts. Its times are from 0 up, and each comes after the last.
    /// It has as many values as the interpolation takes, all are finite, and rotation keyframes
    /// are unit quaternions. The error says what's wrong.
    fn clip(&mut self, parts: usize) -> Result<Clip, String> {
        let name = self.string()?;
        let [duration] = self.floats()?;
        if !duration.is_finite() || duration < 0.0 {
            return Err("has a duration that isn't finite or is negative".to_owned());
        }
        // A part, a path, an interpolation and two counts.
        let channel_count = self.count(14)?;
        let mut channels: Vec<Channel> = self.vec(channel_count)?;
        for c in 0..channel_count {
            let part = self.u32()?;
            let [path, interpolation]: [u8; 2] = self.take(2)?.try_into().expect("2 bytes");
            let path = match path {
                0 => Moved::Translation,
                1 => Moved::Rotation,
                2 => Moved::Scale,
                other => return Err(format!("has channel {c} of path {other}")),
            };
            let interpolation = match interpolation {
                0 => Interpolation::Linear,
                1 => Interpolation::Step,
                2 => Interpolation::CubicSpline,
                other => return Err(format!("has channel {c} interpolated as {other}")),
            };
            let times = self.f32s()?;
            let values = self.f32s()?;
            let channel = Channel {
                part,
                path,
                interpolation,
                times,
                values,
            };
            let keys = if interpolation == Interpolation::CubicSpline {
                3
            } else {
                1
            };
            let held = channel.values.len() == channel.times.len() * keys * channel.width();
            let finite = (channel.times.iter().chain(&channel.values)).all(|f| f.is_finite());
            let ordered = channel.times.windows(2).all(|pair| pair[0] < pair[1]);
            let from_zero = channel.times.first().is_some_and(|&first| first >= 0.0);
            if part as usize >= parts || !(held && finite && ordered && from_zero) {
                return Err(format!(
                    "has channel {c}, of part {part} of its {parts}, of times or values that \
                     don't hold together"
                ));
            }
            if path == Moved::Rotation {
                // Cubic spline values run tangent, value, tangent; only the values are rotations.
                let unit = channel
                    .values
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .enumerate()
                    .filter(|&(v, _)| keys != 3 || v % 3 == 1)
                    .all(|(_, value)| Quat::from_array(*value).is_normalized());
                if !unit {
                    return Err(format!("has channel {c} of a rotation that isn't a unit"));
                }
            }
            channels.push(channel);
        }
        Ok(Clip::new(name, duration, channels))
    }

    /// Reads a count of floats, then the floats. The count is checked against the bytes left.
    fn f32s(&mut self) -> Result<Vec<f32>, String> {
        let count = self.count(4)?;
        let mut out: Vec<f32> = self.vec(count)?;
        let bytes = self.take(count * 4)?;
        out.extend(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&float| f32::from_le_bytes(float)),
        );
        Ok(out)
    }

    /// A part's light, if any, as [`gltf::allowed`] allows it. The error says what's wrong.
    fn light(&mut self) -> Result<Option<Light>, String> {
        let [kind]: [u8; 1] = self.take(1)?.try_into().expect("a byte");
        let kind = match kind {
            0 => return Ok(None),
            1 => LightKind::Directional,
            2 => LightKind::Point,
            3 => LightKind::Spot,
            _ => return Err(format!("has a light of kind {kind}")),
        };
        let [r, g, b, intensity, range, inner_cone, outer_cone, radius] = self.floats()?;
        if !(range.is_finite() && range >= 0.0) {
            return Err("has a light whose range is negative or not finite".to_owned());
        }
        let light = Light {
            kind,
            color: Vec3::new(r, g, b),
            intensity,
            range: (range > 0.0).then_some(range),
            inner_cone,
            outer_cone,
            radius,
            // The rest is the default, like glTF's light: glTF says nothing of shadows.
            ..Light::default()
        };
        if !gltf::allowed(&light) {
            let problem = "has a light of a negative color, intensity or radius, a cone's angles \
                           out of order or past a quarter turn, or a number that isn't finite";
            return Err(problem.to_owned());
        }
        Ok(Some(light))
    }

    /// A primitive. The error says what's wrong.
    fn primitive(&mut self) -> Result<Primitive, String> {
        let name = self.string()?;
        let mesh = self.mesh()?;
        let base_color = self.floats()?;
        let [workflow]: [u8; 1] = self.take(1)?.try_into().expect("a byte");
        let workflow = match workflow {
            0 => {
                let [metallic, roughness] = self.floats()?;
                Workflow::MetallicRoughness {
                    metallic,
                    roughness,
                }
            }
            1 => {
                let [r, g, b, glossiness] = self.floats()?;
                Workflow::SpecularGlossiness {
                    specular: Vec3::new(r, g, b),
                    glossiness,
                }
            }
            _ => return Err(format!("has a material of workflow {workflow}")),
        };
        let [normal_scale, occlusion_strength] = self.floats()?;
        let emissive = self.floats()?;
        let [transmission, ior, specular] = self.floats()?;
        let specular_color = self.floats()?;
        let flag = |byte: u8, what: &str| match byte {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(format!("has a material whose {what} is {byte}")),
        };
        let [solid]: [u8; 1] = self.take(1)?.try_into().expect("a byte");
        let volume = if flag(solid, "solidity")? {
            let [r, g, b, attenuation_distance] = self.floats()?;
            Some(Volume {
                attenuation_color: Vec3::new(r, g, b),
                attenuation_distance,
            })
        } else {
            None
        };
        let [coated]: [u8; 1] = self.take(1)?.try_into().expect("a byte");
        let clearcoat = if flag(coated, "clearcoat")? {
            let [factor, roughness, normal_scale] = self.floats()?;
            Some(Clearcoat {
                factor,
                roughness,
                normal_scale,
            })
        } else {
            None
        };
        let [cloth]: [u8; 1] = self.take(1)?.try_into().expect("a byte");
        let sheen = if flag(cloth, "sheen")? {
            let [r, g, b, roughness] = self.floats()?;
            Some(Sheen {
                color: [r, g, b],
                roughness,
            })
        } else {
            None
        };
        let [translucent]: [u8; 1] = self.take(1)?.try_into().expect("a byte");
        let translucency = if flag(translucent, "translucency")? {
            let [factor, r, g, b] = self.floats()?;
            Some(Translucency {
                factor,
                color: [r, g, b],
            })
        } else {
            None
        };
        let mut textures = [None; Slot::ALL.len()];
        for slot in textures_of(clearcoat, sheen, translucency) {
            let image = self.index()?;
            let [nearest, wrap]: [u8; 2] = self.take(2)?.try_into().expect("two bytes");
            let wrap = match wrap {
                0 => Wrap::Clamp,
                1 => Wrap::Repeat,
                2 => Wrap::Mirror,
                _ => return Err(format!("has a material that wraps by {wrap}")),
            };
            let nearest = flag(nearest, "nearest")?;
            textures[slot] = image.map(|image| Sampling {
                image,
                nearest,
                wrap,
            });
        }
        let [alpha]: [u8; 1] = self.take(1)?.try_into().expect("a byte");
        let [cutoff] = self.floats()?;
        let [double_sided, unlit]: [u8; 2] = self.take(2)?.try_into().expect("two bytes");
        let alpha = match alpha {
            0 => AlphaMode::Opaque,
            1 => AlphaMode::Mask { cutoff },
            2 => AlphaMode::Blend,
            _ => return Err(format!("has a material of alpha mode {alpha}")),
        };
        let material = Material {
            base_color,
            workflow,
            normal_scale,
            occlusion_strength,
            emissive,
            textures,
            alpha,
            double_sided: flag(double_sided, "double-sided")?,
            unlit: flag(unlit, "unlitness")?,
            // Only bakes read it, and they read glTF.
            tint: false,
            transmission,
            volume,
            ior,
            specular,
            specular_color,
            clearcoat,
            sheen,
            translucency,
        };
        if !material.is_finite() {
            return Err("has a material of a number that isn't finite".to_owned());
        }
        if let AlphaMode::Mask { cutoff } = material.alpha
            && cutoff < 0.0
        {
            return Err(format!(
                "has a material whose alphaCutoff is {cutoff}, below 0"
            ));
        }
        if !(0.0..=1.0).contains(&material.transmission) {
            return Err(format!(
                "has a material whose transmission is {}, outside 0 to 1",
                material.transmission
            ));
        }
        if material.ior < 1.0 {
            return Err(format!(
                "has a material whose ior is {}, below 1",
                material.ior
            ));
        }
        if !(0.0..=1.0).contains(&material.specular) {
            return Err(format!(
                "has a material whose specular is {}, outside 0 to 1",
                material.specular
            ));
        }
        if material.specular_color.iter().any(|&channel| channel < 0.0) {
            return Err("has a material whose specularColor is below 0".to_owned());
        }
        if let Some(coat) = material.clearcoat
            && ![coat.factor, coat.roughness]
                .iter()
                .all(|factor| (0.0..=1.0).contains(factor))
        {
            return Err("has a material whose clearcoat is outside 0 to 1".to_owned());
        }
        if let Some(sheen) = material.sheen
            && !(sheen.color.iter())
                .chain([&sheen.roughness])
                .all(|factor| (0.0..=1.0).contains(factor))
        {
            return Err("has a material whose sheen is outside 0 to 1".to_owned());
        }
        if let Some(through) = material.translucency
            && !(through.color.iter())
                .chain([&through.factor])
                .all(|factor| (0.0..=1.0).contains(factor))
        {
            return Err("has a material whose translucency is outside 0 to 1".to_owned());
        }
        if let Some(volume) = material.volume
            && !volume
                .attenuation_color
                .to_array()
                .iter()
                .all(|channel| (0.0..=1.0).contains(channel))
        {
            return Err("has a material whose attenuationColor is outside 0 to 1".to_owned());
        }
        Ok(Primitive {
            name,
            positions: Vec::new(),
            uvs: Vec::new(),
            colors: Vec::new(),
            normals: Vec::new(),
            tangents: Vec::new(),
            joints: Vec::new(),
            weights: Vec::new(),
            reach: None,
            indices: Vec::new(),
            mesh: Some(mesh),
            material,
        })
    }

    /// Reads a primitive's mesh and checks that it holds together per [`ModelMesh::check`]. The
    /// error says what's wrong.
    fn mesh(&mut self) -> Result<ModelMesh, String> {
        let [x, y, z, step, u, v, u_scale, v_scale] = self.floats()?;
        let packing = Packing {
            offset: Vec3::new(x, y, z),
            step,
            uv_offset: Vec2::new(u, v),
            uv_scale: Vec2::new(u_scale, v_scale),
        };
        let vertex_count = self.count(size_of::<PackedVertex>())?;
        let mut vertices: Vec<PackedVertex> = self.vec(vertex_count)?;
        for _ in 0..vertex_count {
            let bytes = self.take(size_of::<PackedVertex>())?;
            let (halves, color) = bytes.split_at(20);
            let (halves, _) = halves.as_chunks::<2>();
            let half = |i: usize| u16::from_le_bytes(halves[i]);
            let signed = |i: usize| i16::from_le_bytes(halves[i]);
            vertices.push(PackedVertex {
                position: [half(0), half(1), half(2)],
                sign: signed(3),
                normal: [signed(4), signed(5)],
                tangent: [signed(6), signed(7)],
                uv: [half(8), half(9)],
                color: color.try_into().expect("4 bytes"),
            });
        }
        let indices = self.words(4)?;
        let level_count = self.count(12)?;
        let mut levels: Vec<Lod> = self.vec(level_count)?;
        for _ in 0..level_count {
            let [start, count] = [self.u32()?, self.u32()?];
            let [error] = self.floats()?;
            levels.push(Lod {
                start,
                count,
                error,
            });
        }
        let [cx, cy, cz, radius] = self.floats()?;
        // Its first vertex and triangle, their counts, its sphere and its cone.
        let meshlet_count = self.count(36)?;
        let mut meshlets: Vec<Meshlet> = self.vec(meshlet_count)?;
        for _ in 0..meshlet_count {
            let [vertices, vertex_count, triangles, triangle_count] =
                [self.u32()?, self.u32()?, self.u32()?, self.u32()?];
            let [x, y, z, radius] = self.floats()?;
            let cone: [u8; 4] = self.take(4)?.try_into().expect("4 bytes");
            meshlets.push(Meshlet {
                vertices,
                vertex_count,
                triangles,
                triangle_count,
                center: Vec3::new(x, y, z),
                radius,
                cone: cone.map(|byte| byte as i8),
            });
        }
        let meshlet_vertices = self.words(4)?;
        let len = self.count(1)?;
        let triangles = self.copy_bytes(len)?;
        let meshlet_level_count = self.count(8)?;
        let mut meshlet_levels: Vec<[u32; 2]> = self.vec(meshlet_level_count)?;
        for _ in 0..meshlet_level_count {
            meshlet_levels.push([self.u32()?, self.u32()?]);
        }
        let skin_count = self.count(size_of::<SkinVertex>())?;
        let mut skin: Vec<SkinVertex> = self.vec(skin_count)?;
        for _ in 0..skin_count {
            let bytes = self.take(size_of::<SkinVertex>())?;
            let halves = bytes.as_chunks::<2>().0;
            let half = |i: usize| u16::from_le_bytes(halves[i]);
            skin.push(SkinVertex {
                joints: [half(0), half(1), half(2), half(3)],
                weights: [half(4), half(5), half(6), half(7)],
            });
        }
        let mesh = ModelMesh {
            packing,
            vertices,
            indices,
            lods: Lods {
                levels,
                center: Vec3::new(cx, cy, cz),
                radius,
            },
            meshlets: Meshlets {
                meshlets,
                vertices: meshlet_vertices,
                triangles,
                levels: meshlet_levels,
            },
            skin,
        };
        // What's wrong with the mesh. The error puts it after the primitive's own name.
        mesh.check("its").map_err(|error| {
            let message = error.to_string();
            let problem = message.strip_prefix("mesh \"its\" ").unwrap_or(&message);
            format!("has a mesh that {problem}")
        })?;
        Ok(mesh)
    }

    /// Charges `bytes` against the decode memory cap before allocating.
    fn charge(&mut self, bytes: u64) -> Result<(), String> {
        let Some(next) = self
            .held
            .checked_add(bytes)
            .filter(|&next| next <= self.most)
        else {
            return Err(format!("it takes more than {} bytes to read", self.most));
        };
        self.held = next;
        Ok(())
    }

    /// Charges `count * size_of::<T>()` bytes and reserves a `Vec<T>` fallibly.
    fn vec<T>(&mut self, count: usize) -> Result<Vec<T>, String> {
        let bytes = (count as u64)
            .checked_mul(size_of::<T>() as u64)
            .ok_or_else(|| format!("it takes more than {} bytes to read", self.most))?;
        self.charge(bytes)?;
        let mut out = Vec::new();
        out.try_reserve_exact(count)
            .map_err(|_| format!("it needs {bytes} bytes, more than memory holds"))?;
        Ok(out)
    }

    /// Takes `len` bytes, charges them, and copies them into a newly reserved `Vec<u8>`.
    fn copy_bytes(&mut self, len: usize) -> Result<Vec<u8>, String> {
        let slice = self.take(len)?;
        let mut out: Vec<u8> = self.vec(len)?;
        out.extend_from_slice(slice);
        Ok(out)
    }

    /// Reads a count of words of `each` bytes, then the words. The count is checked against the
    /// bytes left.
    fn words(&mut self, each: usize) -> Result<Vec<u32>, String> {
        let count = self.count(each)?;
        let mut out: Vec<u32> = self.vec(count)?;
        for _ in 0..count {
            out.push(self.u32()?);
        }
        Ok(out)
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], String> {
        if len > self.bytes.len() {
            return Err(format!("it ends {} bytes short", len - self.bytes.len()));
        }
        let (taken, rest) = self.bytes.split_at(len);
        self.bytes = rest;
        Ok(taken)
    }

    fn u32(&mut self) -> Result<u32, String> {
        let bytes = self.take(4)?.try_into().expect("four bytes");
        Ok(u32::from_le_bytes(bytes))
    }

    /// Reads a count of what follows, each item taking at least `each` bytes.
    ///
    /// The count is no more than the bytes left hold, so nothing is allocated for more than the
    /// file has.
    fn count(&mut self, each: usize) -> Result<usize, String> {
        let count = self.u32()? as usize;
        if count.saturating_mul(each) > self.bytes.len() {
            return Err(format!(
                "it counts {count} of something, more than its {} bytes left hold",
                self.bytes.len()
            ));
        }
        Ok(count)
    }

    fn index(&mut self) -> Result<Option<usize>, String> {
        let index = self.u32()?;
        Ok((index != NONE).then_some(index as usize))
    }

    fn floats<const N: usize>(&mut self) -> Result<[f32; N], String> {
        let bytes = self.take(N * 4)?;
        let (floats, _) = bytes.as_chunks::<4>();
        Ok(std::array::from_fn(|i| f32::from_le_bytes(floats[i])))
    }

    fn string(&mut self) -> Result<String, String> {
        let len = self.count(1)?;
        let bytes = self.copy_bytes(len)?;
        String::from_utf8(bytes).map_err(|_| "it has a name that isn't UTF-8".to_owned())
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod range_tests {
    use super::*;

    fn encoded_light(range: Option<f32>) -> Vec<u8> {
        let light = Light {
            kind: LightKind::Point,
            color: Vec3::ONE,
            intensity: 10.0,
            range,
            ..Light::default()
        };
        let imported = Imported {
            parts: vec![Part {
                name: None,
                transform: Transform::IDENTITY,
                parent: None,
                primitive: None,
                light: Some(light),
                skin: None,
            }],
            primitives: Vec::new(),
            images: Vec::new(),
            skins: Vec::new(),
            clips: Vec::new(),
            ignored: Vec::new(),
            ..Imported::default()
        };
        encode(&imported, &[])
    }

    #[test]
    fn negative_and_non_finite_light_ranges_are_rejected() {
        for range in [
            -1.0,
            -f32::MIN_POSITIVE,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
        ] {
            let bytes = encoded_light(Some(range));
            let err = decode("lamp", Path::new("lamp.glb"), &bytes)
                .expect_err("negative or non-finite light range must be rejected");
            assert_eq!(err.code(), codes::ASSET_BAD_MODEL, "range={range}: {err}");
        }

        let none = decode("lamp", Path::new("lamp.glb"), &encoded_light(None))
            .expect("zero range decodes as None");
        assert_eq!(none.parts[0].light.as_ref().expect("light").range, None);

        let finite = decode("lamp", Path::new("lamp.glb"), &encoded_light(Some(8.0)))
            .expect("positive finite range decodes as Some");
        assert_eq!(
            finite.parts[0].light.as_ref().expect("light").range,
            Some(8.0)
        );
    }
}
