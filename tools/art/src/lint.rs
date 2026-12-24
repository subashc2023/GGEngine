//! A glTF lint: what in a model made elsewhere the engine or its baker would read wrongly or not at
//! all.
//!
//! It reads the file's JSON and its images' headers, not its geometry, so it runs in a moment on
//! any model. The engine's own read, gg-engine's `gltf` module, is the final word: the lint finds
//! what that read accepts but draws otherwise than meant.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use gg_api::Failure;
use gg_diag::Code;

use crate::codes;

/// A model's size past which its units are likely wrong, in metres.
const LARGEST: f64 = 50.0;
/// A model's size below which its units are likely wrong, in metres.
const SMALLEST: f64 = 0.05;
/// Triangles past which a model is heavy for a sprite's bake or a game's draw.
const MOST_TRIANGLES: u64 = 100_000;

/// How much a finding matters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// The engine or the baker refuses the model, or draws it wrongly.
    Error,
    /// It draws, but likely not as meant.
    Warning,
}

/// One thing the lint found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Finding {
    /// Stable, `lint.*`.
    pub code: &'static str,
    pub level: Level,
    pub message: String,
}

/// What the lint found of a model, and what it counted.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Lint {
    pub findings: Vec<Finding>,
    /// The triangles its scene draws.
    pub triangles: u64,
    /// Its scene's bounds in glTF's axes (+Y up), metres: least corner, then greatest.
    pub bounds: Option<[[f64; 3]; 2]>,
}

impl Lint {
    /// Whether any finding is an error.
    pub fn failed(&self) -> bool {
        self.findings
            .iter()
            .any(|finding| finding.level == Level::Error)
    }
}

/// Lints the glTF model at `path`: a `.glb`, or a `.gltf` and the files it names.
///
/// # Errors
///
/// - `lint.read`: the file can't be read, or isn't glTF 2.0's binary or JSON form.
pub fn lint(path: &Path) -> Result<Lint, Failure> {
    let unread = |why: String| Failure::new(codes::LINT_READ, format!("{}: {why}", path.display()));
    let bytes = fs::read(path).map_err(|error| unread(format!("can't be read: {error}")))?;
    let (json, bin) = split(&bytes).map_err(unread)?;
    let gltf: Value =
        serde_json::from_slice(json).map_err(|error| unread(format!("isn't JSON: {error}")))?;
    Ok(Linter::new(&gltf, bin).lint())
}

/// The files that the glTF model at `path` names, its buffers and its images. None of one that
/// doesn't read, whose bake says why.
pub(crate) fn files(path: &Path) -> Vec<PathBuf> {
    let bytes = fs::read(path).unwrap_or_default();
    let json = split(&bytes).map(|(json, _)| json).unwrap_or_default();
    let gltf: Value = serde_json::from_slice(json).unwrap_or_default();
    let folder = path.parent().unwrap_or(Path::new(""));
    let named = Linter::new(&gltf, &[]).outside();
    named.map(|uri| folder.join(unescaped(uri))).collect()
}

/// `uri` with its percent escapes read.
fn unescaped(uri: &str) -> String {
    let (mut bytes, mut rest) = (Vec::new(), uri.as_bytes());
    while let Some((&first, after)) = rest.split_first() {
        let digits = after
            .get(..2)
            .and_then(|digits| str::from_utf8(digits).ok());
        let escaped = digits.and_then(|digits| u8::from_str_radix(digits, 16).ok());
        let byte = match escaped.filter(|_| first == b'%') {
            Some(byte) => {
                rest = &after[2..];
                byte
            }
            None => {
                rest = after;
                first
            }
        };
        bytes.push(byte);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// A file's JSON, and a GLB's binary chunk.
fn split(bytes: &[u8]) -> Result<(&[u8], &[u8]), String> {
    if !bytes.starts_with(b"glTF") {
        return Ok((bytes, &[]));
    }
    let word = |at: usize| -> Option<u32> {
        let end = at.checked_add(4)?;
        Some(u32::from_le_bytes(bytes.get(at..end)?.try_into().ok()?))
    };
    if word(4) != Some(2) {
        return Err("is a GLB of a version other than 2".to_owned());
    }
    let mut at = 12;
    let (mut json, mut bin): (Option<&[u8]>, &[u8]) = (None, &[]);
    while let (Some(length), Some(kind)) = (word(at), at.checked_add(4).and_then(word)) {
        let start = at
            .checked_add(8)
            .ok_or_else(|| "has a chunk past its end".to_owned())?;
        let end = start
            .checked_add(length as usize)
            .ok_or_else(|| "has a chunk past its end".to_owned())?;
        let chunk = bytes
            .get(start..end)
            .ok_or_else(|| "has a chunk past its end".to_owned())?;
        match &kind.to_le_bytes() {
            b"JSON" => json = Some(chunk),
            b"BIN\0" => bin = chunk,
            _ => {}
        }
        at = end;
    }
    Ok((json.ok_or_else(|| "is a GLB without JSON".to_owned())?, bin))
}

struct Linter<'a> {
    gltf: &'a Value,
    bin: &'a [u8],
    findings: Vec<Finding>,
}

impl<'a> Linter<'a> {
    fn new(gltf: &'a Value, bin: &'a [u8]) -> Self {
        Self {
            gltf,
            bin,
            findings: Vec::new(),
        }
    }

    fn found(&mut self, code: Code, level: Level, message: String) {
        self.findings.push(Finding {
            code: code.as_str(),
            level,
            message,
        });
    }

    fn list(&self, name: &str) -> &'a [Value] {
        self.gltf[name].as_array().map_or(&[], Vec::as_slice)
    }

    fn lint(mut self) -> Lint {
        let version = self.gltf["asset"]["version"].as_str().unwrap_or("none");
        if version != "2.0" {
            let message = format!("its asset's version is {version}, not 2.0");
            self.found(codes::LINT_VERSION, Level::Error, message);
        }
        self.extensions();
        self.files();
        self.materials();
        let (triangles, bounds) = self.scene();
        if !self.list("cameras").is_empty() {
            let message = "it has cameras, which the engine ignores: export without them";
            self.found(codes::LINT_EXTRA, Level::Warning, message.to_owned());
        }
        Lint {
            findings: self.findings,
            triangles,
            bounds,
        }
    }

    fn extensions(&mut self) {
        let names = |field: &str| -> Vec<String> {
            (self.gltf[field].as_array().into_iter().flatten())
                .filter_map(|name| name.as_str())
                .filter(|name| !gg_api::GLTF_READ_EXTENSIONS.contains(name))
                .map(str::to_owned)
                .collect()
        };
        let (required, used) = (names("extensionsRequired"), names("extensionsUsed"));
        if !required.is_empty() {
            let message = format!(
                "it requires {}, which the engine doesn't read",
                required.join(", ")
            );
            self.found(codes::LINT_REQUIRED, Level::Error, message);
        }
        let ignored: Vec<_> = used
            .into_iter()
            .filter(|name| !required.contains(name))
            .collect();
        if !ignored.is_empty() {
            let message = format!("it uses {}, which the engine ignores", ignored.join(", "));
            self.found(codes::LINT_IGNORED, Level::Warning, message);
        }
    }

    /// The buffers and images outside the file, as it names them.
    fn outside(&self) -> impl Iterator<Item = &'a str> + use<'a> {
        let data = |uri: &&str| {
            uri.get(..5)
                .is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:"))
        };
        (self.list("buffers").iter().chain(self.list("images")))
            .filter_map(|item| item["uri"].as_str())
            .filter(move |uri| !data(uri))
    }

    /// Buffers and images outside the file, and images' sizes.
    fn files(&mut self) {
        let external: Vec<String> = self.outside().map(str::to_owned).collect();
        if !external.is_empty() {
            let message = format!(
                "it names files beside it ({}): a GLB holds them, so none is left behind",
                external.join(", ")
            );
            self.found(codes::LINT_EXTERNAL, Level::Warning, message);
        }
        for (index, image) in self.list("images").iter().enumerate() {
            let Some(size) = self.png_size(image) else {
                continue;
            };
            let [width, height] = size;
            if width % 4 != 0 || height % 4 != 0 || width > 8192 || height > 8192 {
                let message = format!(
                    "image {index} is {width}×{height}: packages compress textures in blocks of 4 \
                     pixels, at most 8,192 a side"
                );
                self.found(codes::LINT_TEXTURE, Level::Warning, message);
            }
        }
    }

    /// An image's size, if it's a PNG in the GLB's binary chunk.
    fn png_size(&self, image: &Value) -> Option<[u32; 2]> {
        let view = &self
            .list("bufferViews")
            .get(usize::try_from(image["bufferView"].as_u64()?).ok()?)?;
        let start = usize::try_from(view["byteOffset"].as_u64().unwrap_or(0)).ok()?;
        let end = start.checked_add(24)?;
        let header = self.bin.get(start..end)?;
        if !header.starts_with(b"\x89PNG\r\n\x1a\n") {
            return None;
        }
        let word = |at: usize| u32::from_be_bytes(header[at..at + 4].try_into().expect("4 bytes"));
        Some([word(16), word(20)])
    }

    fn materials(&mut self) {
        for (index, material) in self.list("materials").iter().enumerate() {
            if material["alphaMode"].as_str() == Some("BLEND") {
                let message = format!(
                    "material {index} blends: bakes and the engine draw it unsorted, so use MASK \
                     for cut-outs"
                );
                self.found(codes::LINT_BLEND, Level::Warning, message);
            }
        }
    }

    /// Each primitive's attributes against its material, and the scene's triangles and bounds.
    fn scene(&mut self) -> (u64, Option<[[f64; 3]; 2]>) {
        let scene = self.gltf["scene"].as_u64().unwrap_or(0) as usize;
        let roots = self.list("scenes").get(scene).map(|scene| &scene["nodes"]);
        let roots: Vec<usize> = (roots.and_then(Value::as_array).into_iter().flatten())
            .filter_map(|node| node.as_u64().map(|node| node as usize))
            .collect();
        let mut stack: Vec<(usize, Matrix)> =
            roots.into_iter().map(|node| (node, IDENTITY)).collect();
        let (mut triangles, mut bounds): (u64, Option<[[f64; 3]; 2]>) = (0, None);
        let mut checked = Vec::new();
        let mut visits = 0;
        while let Some((node, parent)) = stack.pop() {
            visits += 1;
            let Some(item) = self.list("nodes").get(node) else {
                continue;
            };
            if visits > 100_000 {
                break;
            }
            let place = multiply(&parent, &local(item));
            for child in item["children"].as_array().into_iter().flatten() {
                if let Some(child) = child.as_u64() {
                    stack.push((child as usize, place));
                }
            }
            let Some(mesh) = item["mesh"].as_u64().map(|mesh| mesh as usize) else {
                continue;
            };
            let primitives = self
                .list("meshes")
                .get(mesh)
                .map(|mesh| &mesh["primitives"]);
            for (index, primitive) in
                (primitives.and_then(Value::as_array).into_iter().flatten()).enumerate()
            {
                let count = |accessor: &Value| {
                    (accessor.as_u64()).and_then(|at| self.list("accessors").get(at as usize))
                };
                let positions = count(&primitive["attributes"]["POSITION"]);
                let drawn = count(&primitive["indices"]).or(positions);
                let mode = primitive["mode"].as_u64().unwrap_or(4);
                if mode == 4 {
                    let added = drawn.and_then(|drawn| drawn["count"].as_u64()).unwrap_or(0) / 3;
                    triangles = triangles.saturating_add(added);
                }
                if let Some(positions) = positions {
                    let corners = (positions["min"].as_array()).zip(positions["max"].as_array());
                    if let Some((least, most)) = corners {
                        let axis = |list: &Vec<Value>, i: usize| {
                            list.get(i).and_then(Value::as_f64).unwrap_or(0.0)
                        };
                        for corner in 0..8 {
                            let pick = |i: usize| {
                                if corner >> i & 1 == 1 {
                                    axis(most, i)
                                } else {
                                    axis(least, i)
                                }
                            };
                            let seen = transform(&place, [pick(0), pick(1), pick(2)]);
                            let grown = bounds.get_or_insert([seen, seen]);
                            for i in 0..3 {
                                grown[0][i] = grown[0][i].min(seen[i]);
                                grown[1][i] = grown[1][i].max(seen[i]);
                            }
                        }
                    }
                }
                if !checked.contains(&(mesh, index)) {
                    checked.push((mesh, index));
                    self.primitive(mesh, index, primitive, mode);
                }
            }
        }
        match bounds {
            None => {
                let message = "its scene draws no mesh".to_owned();
                self.found(codes::LINT_EMPTY, Level::Error, message);
            }
            Some([least, most]) => {
                let size = (0..3).map(|i| most[i] - least[i]).fold(0.0, f64::max);
                if !(SMALLEST..=LARGEST).contains(&size) {
                    let message =
                        format!("it's {size:.3} m across at most: the engine's units are metres");
                    self.found(codes::LINT_SIZE, Level::Warning, message);
                }
                if least[1] < -0.001 {
                    let message = format!(
                        "it reaches {:.3} m below its origin: a model's origin is where it \
                         stands, at the bottom of what stands on the ground",
                        -least[1]
                    );
                    self.found(codes::LINT_BELOW, Level::Warning, message);
                }
            }
        }
        if triangles > MOST_TRIANGLES {
            let message = format!("it draws {triangles} triangles, past {MOST_TRIANGLES}");
            self.found(codes::LINT_TRIANGLES, Level::Warning, message);
        }
        (triangles, bounds)
    }

    fn primitive(&mut self, mesh: usize, index: usize, primitive: &Value, mode: u64) {
        let name = format!("mesh {mesh}'s primitive {index}");
        let attributes = &primitive["attributes"];
        if mode != 4 {
            let message =
                format!("{name} draws mode {mode}, not triangles: bakes draw only triangles");
            self.found(codes::LINT_MODE, Level::Warning, message);
        }
        let material = (primitive["material"].as_u64())
            .and_then(|material| self.list("materials").get(material as usize));
        let unlit = material
            .is_some_and(|material| !material["extensions"]["KHR_materials_unlit"].is_null());
        if attributes["NORMAL"].is_null() && !unlit {
            let message =
                format!("{name} has no normals, so the engine draws it flat: export with normals");
            self.found(codes::LINT_NO_NORMALS, Level::Warning, message);
        }
        let Some(material) = material else {
            return;
        };
        let pbr = &material["pbrMetallicRoughness"];
        let textures = [
            &pbr["baseColorTexture"],
            &pbr["metallicRoughnessTexture"],
            &material["normalTexture"],
            &material["occlusionTexture"],
            &material["emissiveTexture"],
        ];
        for texture in textures.into_iter().filter(|texture| !texture.is_null()) {
            let set = texture["texCoord"].as_u64().unwrap_or(0);
            if attributes[format!("TEXCOORD_{set}")].is_null() {
                let message = format!(
                    "{name}'s material samples a texture by TEXCOORD_{set}, which it hasn't: unwrap \
                     it before baking its textures"
                );
                self.found(codes::LINT_NO_UVS, Level::Error, message);
                break;
            }
        }
        if !material["normalTexture"].is_null() && attributes["TANGENT"].is_null() {
            let message = format!(
                "{name} has a normal map but no tangents, so the engine makes its own, which may \
                 not be those the map was baked with: export with tangents"
            );
            self.found(codes::LINT_NO_TANGENTS, Level::Warning, message);
        }
    }
}

/// A column-major 4×4 matrix, as glTF stores one.
type Matrix = [f64; 16];

const IDENTITY: Matrix = [
    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
];

/// A node's matrix: its `matrix`, else its translation, rotation and scale.
fn local(node: &Value) -> Matrix {
    let numbers = |field: &str, default: &[f64]| -> Vec<f64> {
        match node[field].as_array() {
            Some(list) => list
                .iter()
                .map(|value| value.as_f64().unwrap_or(0.0))
                .collect(),
            None => default.to_vec(),
        }
    };
    let matrix = numbers("matrix", &IDENTITY);
    if let Ok(matrix) = <Matrix>::try_from(matrix.as_slice())
        && !node["matrix"].is_null()
    {
        return matrix;
    }
    let t = numbers("translation", &[0.0; 3]);
    let r = numbers("rotation", &[0.0, 0.0, 0.0, 1.0]);
    let s = numbers("scale", &[1.0; 3]);
    let (Ok([tx, ty, tz]), Ok([x, y, z, w]), Ok([sx, sy, sz])) = (
        <[f64; 3]>::try_from(t.as_slice()),
        <[f64; 4]>::try_from(r.as_slice()),
        <[f64; 3]>::try_from(s.as_slice()),
    ) else {
        return IDENTITY;
    };
    [
        (1.0 - 2.0 * (y * y + z * z)) * sx,
        2.0 * (x * y + z * w) * sx,
        2.0 * (x * z - y * w) * sx,
        0.0,
        2.0 * (x * y - z * w) * sy,
        (1.0 - 2.0 * (x * x + z * z)) * sy,
        2.0 * (y * z + x * w) * sy,
        0.0,
        2.0 * (x * z + y * w) * sz,
        2.0 * (y * z - x * w) * sz,
        (1.0 - 2.0 * (x * x + y * y)) * sz,
        0.0,
        tx,
        ty,
        tz,
        1.0,
    ]
}

fn multiply(a: &Matrix, b: &Matrix) -> Matrix {
    let mut product = [0.0; 16];
    for column in 0..4 {
        for row in 0..4 {
            product[column * 4 + row] = (0..4).map(|k| a[k * 4 + row] * b[column * 4 + k]).sum();
        }
    }
    product
}

fn transform(matrix: &Matrix, point: [f64; 3]) -> [f64; 3] {
    let [x, y, z] = point;
    [0, 1, 2]
        .map(|row| matrix[row] * x + matrix[4 + row] * y + matrix[8 + row] * z + matrix[12 + row])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn linted(gltf: &Value) -> Lint {
        Linter::new(gltf, &[]).lint()
    }

    fn found_codes(lint: &Lint) -> Vec<&'static str> {
        lint.findings.iter().map(|finding| finding.code).collect()
    }

    fn model(attributes: Value, material: Value) -> Value {
        json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0, "translation": [0.0, 0.5, 0.0]}],
            "meshes": [{"primitives": [{"attributes": attributes, "material": 0}]}],
            "materials": [material],
            "accessors": [{"count": 36, "min": [-0.5, -0.5, -0.5], "max": [0.5, 0.5, 0.5]}],
        })
    }

    #[test]
    fn a_clean_model_has_no_findings() {
        let lint = linted(&model(
            json!({"POSITION": 0, "NORMAL": 0, "TEXCOORD_0": 0, "TANGENT": 0}),
            json!({"normalTexture": {"index": 0}}),
        ));
        assert_eq!(found_codes(&lint), Vec::<&str>::new());
        assert_eq!(lint.triangles, 12);
        assert_eq!(lint.bounds, Some([[-0.5, 0.0, -0.5], [0.5, 1.0, 0.5]]));
        assert!(!lint.failed());
    }

    #[test]
    fn missing_attributes_and_strays_are_found() {
        let mut gltf = model(
            json!({"POSITION": 0}),
            json!({"normalTexture": {"index": 0}, "alphaMode": "BLEND"}),
        );
        gltf["nodes"][0]["translation"] = json!([0.0, 0.0, 0.0]);
        gltf["extensionsUsed"] = json!(["KHR_texture_transform", "KHR_materials_unlit"]);
        gltf["cameras"] = json!([{}]);
        let lint = linted(&gltf);
        assert_eq!(
            found_codes(&lint),
            [
                codes::LINT_IGNORED,
                codes::LINT_BLEND,
                codes::LINT_NO_NORMALS,
                codes::LINT_NO_UVS,
                codes::LINT_NO_TANGENTS,
                codes::LINT_BELOW,
                codes::LINT_EXTRA,
            ]
        );
        assert!(lint.failed());
    }

    #[test]
    fn scale_and_emptiness_are_found() {
        let mut gltf = model(json!({"POSITION": 0, "NORMAL": 0}), json!({}));
        gltf["nodes"][0]["scale"] = json!([100.0, 100.0, 100.0]);
        gltf["nodes"][0]["translation"] = json!([0.0, 50.0, 0.0]);
        assert_eq!(found_codes(&linted(&gltf)), [codes::LINT_SIZE]);
        gltf["scenes"][0]["nodes"] = json!([]);
        assert_eq!(found_codes(&linted(&gltf)), [codes::LINT_EMPTY]);
    }

    #[test]
    fn glbs_split_into_json_and_binary() {
        let json = br#"{"asset":{"version":"2.0"}}  "#;
        let mut glb = b"glTF".to_vec();
        glb.extend(2u32.to_le_bytes());
        glb.extend(((12 + 8 + json.len() + 8 + 4) as u32).to_le_bytes());
        glb.extend((json.len() as u32).to_le_bytes());
        glb.extend(b"JSON");
        glb.extend(json);
        glb.extend(4u32.to_le_bytes());
        glb.extend(b"BIN\0");
        glb.extend([1, 2, 3, 4]);
        let (read, bin) = split(&glb).expect("splits");
        assert_eq!(read, json);
        assert_eq!(bin, [1, 2, 3, 4]);
    }

    #[test]
    fn overflowing_byte_offset_chunk_length_and_triangle_counts_do_not_panic() {
        // GLB chunk length of u32::MAX fails cleanly instead of overflowing.
        let mut glb = b"glTF".to_vec();
        glb.extend(2u32.to_le_bytes());
        glb.extend(20u32.to_le_bytes());
        glb.extend(u32::MAX.to_le_bytes());
        glb.extend(b"JSON");
        assert!(split(&glb).is_err());

        // `byteOffset` of u64::MAX in an image's bufferView does not overflow `start + 24`.
        let mut gltf = model(json!({"POSITION": 0, "NORMAL": 0}), json!({}));
        gltf["bufferViews"] = json!([{"buffer": 0, "byteOffset": u64::MAX, "byteLength": 24}]);
        gltf["images"] = json!([{"bufferView": 0, "mimeType": "image/png"}]);
        let png = [
            0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 0, 0, 0, 13, b'I', b'H', b'D', b'R',
            0, 0, 0, 5, 0, 0, 0, 5,
        ];
        let lint = Linter::new(&gltf, &png).lint();
        assert_eq!(found_codes(&lint), Vec::<&str>::new());

        // Multiple primitives with huge counts saturate `triangles` instead of overflowing.
        let mut huge = model(json!({"POSITION": 0, "NORMAL": 0}), json!({}));
        huge["accessors"] = json!([
            {"count": u64::MAX, "min": [-0.5, -0.5, -0.5], "max": [0.5, 0.5, 0.5]}
        ]);
        huge["meshes"] = json!([{
            "primitives": [
                {"attributes": {"POSITION": 0, "NORMAL": 0}},
                {"attributes": {"POSITION": 0, "NORMAL": 0}},
                {"attributes": {"POSITION": 0, "NORMAL": 0}},
                {"attributes": {"POSITION": 0, "NORMAL": 0}},
            ]
        }]);
        let lint = linted(&huge);
        assert_eq!(lint.triangles, u64::MAX);
        assert_eq!(found_codes(&lint), [codes::LINT_TRIANGLES]);
    }

    #[test]
    fn canonical_read_extensions_are_accepted() {
        let mut gltf = model(json!({"POSITION": 0, "NORMAL": 0}), json!({}));
        let new_three = [
            "KHR_materials_specular",
            "KHR_materials_ior",
            "KHR_materials_volume",
        ];
        gltf["extensionsUsed"] = json!(gg_api::GLTF_READ_EXTENSIONS);
        gltf["extensionsRequired"] = json!(new_three);
        let lint = linted(&gltf);
        assert_eq!(found_codes(&lint), Vec::<&str>::new());
        assert!(!lint.failed());

        // An unsupported extension still triggers lint.required / lint.ignored.
        gltf["extensionsUsed"] = json!(["KHR_materials_specular", "KHR_materials_iridescence"]);
        gltf["extensionsRequired"] = json!(["KHR_materials_ior", "KHR_draco_mesh_compression"]);
        let lint = linted(&gltf);
        assert_eq!(
            found_codes(&lint),
            [codes::LINT_REQUIRED, codes::LINT_IGNORED]
        );
        assert!(lint.failed());
    }
}
