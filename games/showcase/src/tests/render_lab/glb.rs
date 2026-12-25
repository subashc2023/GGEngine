//! Writes models as GLBs: their meshes by material, whose textures are PNGs beside them, which
//! several models share.

use gg_engine::math::{DVec3, dvec3};

use super::mesh::Mesh;

/// A material as glTF has it. Colors are linear.
#[derive(Clone)]
pub(super) struct Material {
    pub(super) name: &'static str,
    pub(super) color: DVec3,
    pub(super) metallic: f64,
    pub(super) roughness: f64,
    /// Its color's, its metallic and roughness', and its normals' textures, by name in
    /// `texture::ALL`. What each holds multiplies the number beside it.
    pub(super) colors: Option<&'static str>,
    pub(super) surface: Option<&'static str>,
    pub(super) normals: Option<(&'static str, f64)>,
    /// Its color's alpha is cut at a half.
    pub(super) masked: bool,
    pub(super) double_sided: bool,
    /// The light it gives off, in candela per square meter.
    pub(super) glow: DVec3,
    pub(super) ior: f64,
    pub(super) glass: Glass,
    /// KHR_materials_clearcoat's factor and roughness.
    pub(super) coat: Option<(f64, f64)>,
    /// KHR_materials_sheen's color and roughness.
    pub(super) sheen: Option<(DVec3, f64)>,
    /// KHR_materials_diffuse_transmission's factor and color, which `colors`' texture multiplies.
    pub(super) through: Option<(f64, DVec3)>,
}

/// What passes through a [`Material`].
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Glass {
    /// Nothing: it's opaque.
    No,
    /// All, as through a solid that takes on this color each this many meters.
    Solid(DVec3, f64),
}

impl Material {
    /// Opaque, without a texture, a dielectric of glTF's IOR of 1.5.
    pub(super) fn new(name: &'static str, color: [f64; 3], roughness: f64) -> Self {
        Self {
            name,
            color: DVec3::from_array(color),
            metallic: 0.0,
            roughness,
            colors: None,
            surface: None,
            normals: None,
            masked: false,
            double_sided: false,
            glow: DVec3::ZERO,
            ior: 1.5,
            glass: Glass::No,
            coat: None,
            sheen: None,
            through: None,
        }
    }

    pub(super) fn metal(name: &'static str, color: [f64; 3], roughness: f64) -> Self {
        Self {
            metallic: 1.0,
            ..Self::new(name, color, roughness)
        }
    }

    /// Dark glass that glows `glow` candela per square meter.
    pub(super) fn glowing(name: &'static str, glow: [f64; 3]) -> Self {
        Self {
            glow: DVec3::from_array(glow),
            ..Self::new(name, [0.05; 3], 0.5)
        }
    }

    /// Its JSON. `scale` is what the view it's for multiplies light by, which glTF's emission is
    /// given after ([docs/DEFECTS.md](../../../../../docs/DEFECTS.md)'s row on emission).
    ///
    /// `textures` are its model's, by index.
    fn json(&self, scale: f64, textures: &[&str]) -> String {
        let index = |name: &str| textures.iter().position(|of| *of == name).expect("listed");
        let texture = |key: &str, name: Option<&str>| {
            name.map_or(String::new(), |name| {
                format!(r#","{key}":{{"index":{}}}"#, index(name))
            })
        };
        let mut json = format!(
            r#"{{"name":"{}","pbrMetallicRoughness":{{"baseColorFactor":[{},1]{},"metallicFactor":{},"roughnessFactor":{}{}}}"#,
            self.name,
            numbers(self.color),
            texture("baseColorTexture", self.colors),
            self.metallic as f32,
            self.roughness as f32,
            texture("metallicRoughnessTexture", self.surface),
        );
        if let Some((name, scale)) = self.normals {
            json += &format!(
                r#","normalTexture":{{"index":{},"scale":{}}}"#,
                index(name),
                scale as f32
            );
        }
        if self.masked {
            json += r#","alphaMode":"MASK","alphaCutoff":0.5"#;
        }
        if self.double_sided {
            json += r#","doubleSided":true"#;
        }
        let mut extensions = Vec::new();
        let glow = self.glow * scale;
        let strength = glow.max_element();
        if strength > 0.0 {
            json += &format!(r#","emissiveFactor":[{}]"#, numbers(glow / strength));
            extensions.push(format!(
                r#""KHR_materials_emissive_strength":{{"emissiveStrength":{}}}"#,
                strength as f32
            ));
        }
        if self.ior != 1.5 {
            extensions.push(format!(
                r#""KHR_materials_ior":{{"ior":{}}}"#,
                self.ior as f32
            ));
        }
        if self.glass != Glass::No {
            extensions.push(r#""KHR_materials_transmission":{"transmissionFactor":1}"#.to_owned());
        }
        if let Glass::Solid(color, distance) = self.glass {
            // The paths trace the solid itself, so its thickness only says that it is one.
            extensions.push(format!(
                r#""KHR_materials_volume":{{"thicknessFactor":0.01,"attenuationColor":[{}],"attenuationDistance":{}}}"#,
                numbers(color),
                distance as f32
            ));
        }
        if let Some((factor, roughness)) = self.coat {
            extensions.push(format!(
                r#""KHR_materials_clearcoat":{{"clearcoatFactor":{},"clearcoatRoughnessFactor":{}}}"#,
                factor as f32, roughness as f32
            ));
        }
        if let Some((color, roughness)) = self.sheen {
            extensions.push(format!(
                r#""KHR_materials_sheen":{{"sheenColorFactor":[{}],"sheenRoughnessFactor":{}}}"#,
                numbers(color),
                roughness as f32
            ));
        }
        if let Some((factor, color)) = self.through {
            extensions.push(format!(
                r#""KHR_materials_diffuse_transmission":{{"diffuseTransmissionFactor":{},"diffuseTransmissionColorFactor":[{}]{}}}"#,
                factor as f32,
                numbers(color),
                texture("diffuseTransmissionColorTexture", self.colors),
            ));
        }
        if !extensions.is_empty() {
            json += &format!(r#","extensions":{{{}}}"#, extensions.join(","));
        }
        json + "}"
    }
}

/// A square texture.
pub(super) struct Texture {
    /// Its texels across and down.
    pub(super) size: u32,
    /// Bytes a texel: 3 for RGB, 4 with alpha. A color's are sRGB-encoded.
    pub(super) channels: usize,
    pub(super) texels: Vec<u8>,
}

impl Texture {
    /// The most any texel holds in each of red, green and blue, as a color, linear.
    pub(super) fn brightest(&self) -> DVec3 {
        let most = |channel: usize| {
            let texels = self.texels.chunks_exact(self.channels);
            texels.map(|texel| texel[channel]).max().unwrap_or(0)
        };
        let [r, g, b] = [0, 1, 2].map(|channel| u32::from(most(channel)));
        DVec3::from_array(srgb((r << 16) | (g << 8) | b))
    }

    pub(super) fn png(&self) -> Vec<u8> {
        let mut file = Vec::new();
        let mut encoder = png::Encoder::new(&mut file, self.size, self.size);
        encoder.set_color(match self.channels {
            3 => png::ColorType::Rgb,
            _ => png::ColorType::Rgba,
        });
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::High);
        let mut writer = encoder.write_header().expect("a PNG's header");
        writer.write_image_data(&self.texels).expect("the texels");
        writer.finish().expect("a PNG");
        file
    }
}

/// A model: a mesh of each of its materials, and meshes placed on their own.
#[derive(Default)]
pub(super) struct Model {
    pub(super) materials: Vec<Material>,
    pub(super) meshes: Vec<Mesh>,
    /// Meshes past the materials' own, each of the material it names and where it's placed. Those
    /// alike share their data in the file.
    placed: Vec<(usize, DVec3, Mesh)>,
}

impl Model {
    /// Adds `mesh` of `material`, to the mesh of a material of that name if there's one.
    pub(super) fn add(&mut self, material: &Material, mesh: Mesh) {
        let at = self.material(material);
        self.meshes[at].add(mesh);
    }

    /// Adds `mesh` of `material` as a node of its own at `at`, for a shape a model has many of.
    pub(super) fn place(&mut self, material: &Material, at: [f64; 3], mesh: Mesh) {
        let material = self.material(material);
        self.placed.push((material, DVec3::from_array(at), mesh));
    }

    fn material(&mut self, material: &Material) -> usize {
        let known = (self.materials.iter()).position(|of| of.name == material.name);
        known.unwrap_or_else(|| {
            self.materials.push(material.clone());
            self.meshes.push(Mesh::default());
            self.materials.len() - 1
        })
    }

    /// Each of its meshes, with its material and where its node is.
    pub(super) fn parts(&self) -> impl Iterator<Item = (usize, DVec3, &Mesh)> {
        let own = (self.meshes.iter().enumerate())
            .filter(|(_, mesh)| !mesh.triangles.is_empty())
            .map(|(at, mesh)| (at, DVec3::ZERO, mesh));
        own.chain(self.placed.iter().map(|(of, at, mesh)| (*of, *at, mesh)))
    }

    /// The model as a GLB: a node and a mesh of each of its parts. `scale` is what its view multiplies
    /// light by.
    ///
    /// A normal-mapped mesh has no TANGENTs, so the engine gives it MikkTSpace's, as glTF says.
    pub(super) fn glb(&self, scale: f64) -> Vec<u8> {
        let mut file = File::default();
        let (mut nodes, mut meshes) = (Vec::new(), Vec::new());
        for (index, (of, place, mesh)) in self.parts().enumerate() {
            let material = &self.materials[of];
            let corners = &mesh.vertices;
            let places: Vec<[f32; 3]> = corners.iter().map(|of| of.at.as_vec3().into()).collect();
            let low = places.iter().copied().reduce(|a, b| pair(a, b, f32::min));
            let high = places.iter().copied().reduce(|a, b| pair(a, b, f32::max));
            let bounds = format!(
                r#","min":{:?},"max":{:?}"#,
                low.expect("a corner"),
                high.expect("a corner")
            );
            let position = file.floats(places.as_flattened(), 3, &bounds);
            let normals: Vec<[f32; 3]> = (corners.iter())
                .map(|of| of.normal.as_vec3().normalize().into())
                .collect();
            let normal = file.floats(normals.as_flattened(), 3, "");
            let mut attributes = format!(r#""POSITION":{position},"NORMAL":{normal}"#);
            if material.colors.is_some() || material.surface.is_some() || material.normals.is_some()
            {
                let uvs: Vec<[f32; 2]> = corners.iter().map(|of| of.uv.as_vec2().into()).collect();
                let uv = file.floats(uvs.as_flattened(), 2, "");
                attributes += &format!(r#","TEXCOORD_0":{uv}"#);
            }
            if corners.iter().any(|of| of.tint != DVec3::ONE) {
                let bytes = corners.iter().flat_map(|of| {
                    let [r, g, b] = (of.tint * 255.0).round().to_array().map(|part| part as u8);
                    [r, g, b, 255]
                });
                let color = file.accessor(
                    &bytes.collect::<Vec<u8>>(),
                    r#""componentType":5121,"normalized":true,"type":"VEC4""#,
                    corners.len(),
                    34962,
                );
                attributes += &format!(r#","COLOR_0":{color}"#);
            }
            let all = mesh.triangles.as_flattened();
            let indices = if corners.len() <= usize::from(u16::MAX) {
                let bytes: Vec<u8> = (all.iter())
                    .flat_map(|&at| (at as u16).to_le_bytes())
                    .collect();
                file.accessor(
                    &bytes,
                    r#""componentType":5123,"type":"SCALAR""#,
                    all.len(),
                    34963,
                )
            } else {
                let bytes: Vec<u8> = all.iter().flat_map(|at| at.to_le_bytes()).collect();
                file.accessor(
                    &bytes,
                    r#""componentType":5125,"type":"SCALAR""#,
                    all.len(),
                    34963,
                )
            };
            let name = material.name;
            meshes.push(format!(
                r#"{{"name":"{name}","primitives":[{{"attributes":{{{attributes}}},"indices":{indices},"material":{of}}}]}}"#
            ));
            let moved = if place == DVec3::ZERO {
                String::new()
            } else {
                format!(r#","translation":[{}]"#, numbers(place))
            };
            nodes.push(format!(r#"{{"name":"{name}","mesh":{index}{moved}}}"#));
        }
        let mut names: Vec<&str> = (self.materials.iter())
            .flat_map(|of| [of.colors, of.surface, of.normals.map(|(name, _)| name)])
            .flatten()
            .collect();
        names.sort_unstable();
        names.dedup();
        let textured = if names.is_empty() {
            String::new()
        } else {
            let images = names
                .iter()
                .map(|name| format!(r#"{{"uri":"{name}.png"}}"#));
            let textures = (0..names.len()).map(|at| format!(r#"{{"source":{at}}}"#));
            format!(
                r#","images":[{}],"textures":[{}]"#,
                images.collect::<Vec<_>>().join(","),
                textures.collect::<Vec<_>>().join(",")
            )
        };
        let materials: Vec<String> = self
            .materials
            .iter()
            .map(|of| of.json(scale, &names))
            .collect();
        let materials = materials.join(",");
        // Every extension a material names, once.
        let used = [
            "KHR_materials_clearcoat",
            "KHR_materials_diffuse_transmission",
            "KHR_materials_emissive_strength",
            "KHR_materials_ior",
            "KHR_materials_sheen",
            "KHR_materials_transmission",
            "KHR_materials_volume",
        ];
        let used = used.map(|name| format!(r#""{name}""#));
        let used: Vec<&str> = (used.iter().map(String::as_str))
            .filter(|name| materials.contains(name))
            .collect();
        let used = if used.is_empty() {
            String::new()
        } else {
            format!(r#""extensionsUsed":[{}],"#, used.join(","))
        };
        let roots: Vec<String> = (0..nodes.len()).map(|node| node.to_string()).collect();
        let json = format!(
            r#"{{"asset":{{"version":"2.0","generator":"The showcase's tests, tests/render_lab"}},{used}"scene":0,"scenes":[{{"nodes":[{}]}}],"nodes":[{}],"meshes":[{}],"materials":[{materials}]{textured},"accessors":[{}],"bufferViews":[{}],"buffers":[{{"byteLength":{}}}]}}"#,
            roots.join(","),
            nodes.join(","),
            meshes.join(","),
            file.accessors.join(","),
            file.views.join(","),
            file.bytes.len(),
        );
        container(json, &file.bytes)
    }
}

/// A GLB's buffer as it grows, and what glTF says of it.
#[derive(Default)]
struct File {
    bytes: Vec<u8>,
    views: Vec<String>,
    accessors: Vec<String>,
    /// Where each accessor's bytes are, and their kind.
    held: Vec<(usize, usize, String)>,
}

impl File {
    /// Adds `bytes`, padded to 4, a view of them and `count` elements of `kind`, and says which
    /// accessor reads them: the one already there, if one reads the same.
    fn accessor(&mut self, bytes: &[u8], kind: &str, count: usize, target: u32) -> usize {
        let same = |of: &(usize, usize, String)| &self.bytes[of.0..of.1] == bytes && of.2 == kind;
        if let Some(known) = self.held.iter().position(same) {
            return known;
        }
        let from = self.bytes.len();
        self.held.push((from, from + bytes.len(), kind.to_owned()));
        self.views.push(format!(
            r#"{{"buffer":0,"byteOffset":{},"byteLength":{},"target":{target}}}"#,
            self.bytes.len(),
            bytes.len()
        ));
        self.bytes.extend(bytes);
        self.bytes.resize(self.bytes.len().next_multiple_of(4), 0);
        let view = self.views.len() - 1;
        self.accessors
            .push(format!(r#"{{"bufferView":{view},{kind},"count":{count}}}"#));
        self.accessors.len() - 1
    }

    fn floats(&mut self, floats: &[f32], components: usize, more: &str) -> usize {
        let bytes: Vec<u8> = floats.iter().flat_map(|of| of.to_le_bytes()).collect();
        let kind = format!(r#""componentType":5126,"type":"VEC{components}"{more}"#);
        self.accessor(&bytes, &kind, floats.len() / components, 34962)
    }
}

/// `json` and `bytes` as a GLB, each chunk 4-byte aligned.
fn container(json: String, bytes: &[u8]) -> Vec<u8> {
    let mut json = json.into_bytes();
    json.resize(json.len().next_multiple_of(4), b' ');
    let length = 12 + 8 + json.len() + 8 + bytes.len();
    let mut glb = Vec::with_capacity(length);
    let words = |glb: &mut Vec<u8>, words: &[u32]| {
        glb.extend(words.iter().flat_map(|word| word.to_le_bytes()));
    };
    words(&mut glb, &[u32::from_le_bytes(*b"glTF"), 2, length as u32]);
    words(&mut glb, &[json.len() as u32, u32::from_le_bytes(*b"JSON")]);
    glb.extend(json);
    words(
        &mut glb,
        &[bytes.len() as u32, u32::from_le_bytes(*b"BIN\0")],
    );
    glb.extend(bytes);
    glb
}

fn pair(a: [f32; 3], b: [f32; 3], of: fn(f32, f32) -> f32) -> [f32; 3] {
    std::array::from_fn(|axis| of(a[axis], b[axis]))
}

/// `vector`'s numbers, a comma between them.
fn numbers(vector: DVec3) -> String {
    let [x, y, z] = vector.as_vec3().to_array();
    format!("{x},{y},{z}")
}

/// A linear color from its sRGB bytes, as a design gives it.
pub(super) fn srgb(hex: u32) -> [f64; 3] {
    let part = |shift: u32| f64::from((hex >> shift) & 0xff) / 255.0;
    let linear = |of: f64| {
        if of <= 0.04045 {
            of / 12.92
        } else {
            gg_engine::math::libm::pow((of + 0.055) / 1.055, 2.4)
        }
    };
    dvec3(linear(part(16)), linear(part(8)), linear(part(0))).to_array()
}
