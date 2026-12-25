//! A model's materials: their factors and textures, and the images those sample.

use std::io;
use std::path::Path;

use gg_core::Result;
use gg_core::math::Vec3;
use gg_renderer::{AlphaMode, Map, Volume, Workflow, Wrap};

use super::Reader;
use crate::image;

/// How a primitive looks: glTF's metallic-roughness or KHR_materials_pbrSpecularGlossiness
/// material.
///
/// Base or diffuse color is the factor, the texture and the primitive's vertex colors multiplied.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Material {
    /// The base color factor, or the diffuse factor, linear RGBA.
    pub(crate) base_color: [f32; 4],
    /// How metallic and rough it is, or its specular color and how glossy.
    pub(crate) workflow: Workflow,
    /// The normal map's scale of X and Y.
    pub(crate) normal_scale: f32,
    /// How much the occlusion map darkens, from 0 to 1.
    pub(crate) occlusion_strength: f32,
    /// The emissive factor, linear RGB, times KHR_materials_emissive_strength's strength.
    pub(crate) emissive: [f32; 3],
    /// Its textures, each at its [`Slot`]'s place.
    pub(crate) textures: [Option<Sampling>; Slot::ALL.len()],
    pub(crate) alpha: AlphaMode,
    /// Whether a triangle's back shows too.
    ///
    /// A triangle's front is the side where its vertices go counterclockwise.
    pub(crate) double_sided: bool,
    pub(crate) unlit: bool,
    /// Whether its name ends in `_tint`, any case: a bake draws where it shows into a tint sheet,
    /// for a game to color by team or player.
    pub(crate) tint: bool,
    /// KHR_materials_transmission's factor, 0 to 1.
    pub(crate) transmission: f32,
    /// KHR_materials_volume's attenuation, where its thickness factor is over 0: `None` for a thin
    /// wall.
    pub(crate) volume: Option<Volume>,
    /// KHR_materials_ior's IOR, 1 or more.
    pub(crate) ior: f32,
    /// KHR_materials_specular's factor, 0 to 1: how strongly a metallic-roughness material's
    /// dielectric reflects.
    pub(crate) specular: f32,
    /// KHR_materials_specular's color, linear RGB, 0 or more: what colors that reflection head-on.
    pub(crate) specular_color: [f32; 3],
    /// KHR_materials_clearcoat's, where its factor is over 0.
    pub(crate) clearcoat: Option<Clearcoat>,
    /// KHR_materials_sheen's, where its color factor isn't black.
    pub(crate) sheen: Option<Sheen>,
    /// KHR_materials_diffuse_transmission's, where its factor is over 0.
    pub(crate) translucency: Option<Translucency>,
}

/// How a material lets diffuse light through, its textures in the material's `textures`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Translucency {
    /// The share of its diffuse light, over 0 and to 1.
    pub(crate) factor: f32,
    /// That light's, linear RGB, 0 to 1.
    pub(crate) color: [f32; 3],
}

/// A sheen's factors, its textures in the material's `textures`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Sheen {
    /// Linear RGB, 0 to 1.
    pub(crate) color: [f32; 3],
    /// 0 to 1.
    pub(crate) roughness: f32,
}

/// A clearcoat's factors, its textures in the material's `textures`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Clearcoat {
    /// The share of the surface it covers, over 0 and to 1.
    pub(crate) factor: f32,
    /// 0 to 1.
    pub(crate) roughness: f32,
    /// Its normal map's scale of X and Y.
    pub(crate) normal_scale: f32,
}

impl Default for Material {
    /// glTF's default for a primitive without a material: white, metallic, rough, untextured,
    /// opaque, single-sided.
    fn default() -> Self {
        Self {
            base_color: [1.0; 4],
            workflow: Workflow::default(),
            normal_scale: 1.0,
            occlusion_strength: 1.0,
            emissive: [0.0; 3],
            textures: [None; Slot::ALL.len()],
            alpha: AlphaMode::Opaque,
            double_sided: false,
            unlit: false,
            tint: false,
            transmission: 0.0,
            volume: None,
            ior: 1.5,
            specular: 1.0,
            specular_color: [1.0; 3],
            clearcoat: None,
            sheen: None,
            translucency: None,
        }
    }
}

impl Material {
    /// Whether its numbers are all finite, but for a volume's attenuation distance, which is over 0.
    /// A model's numbers must be.
    pub(crate) fn is_finite(&self) -> bool {
        let workflow = match self.workflow {
            Workflow::MetallicRoughness {
                metallic,
                roughness,
            } => metallic.is_finite() && roughness.is_finite(),
            Workflow::SpecularGlossiness {
                specular,
                glossiness,
            } => specular.is_finite() && glossiness.is_finite(),
        };
        let cutoff = match self.alpha {
            AlphaMode::Mask { cutoff } => cutoff,
            AlphaMode::Opaque | AlphaMode::Blend => 0.0,
        };
        let (attenuation, distance) = self.volume.map_or((Vec3::ONE, 1.0), |volume| {
            (volume.attenuation_color, volume.attenuation_distance)
        });
        let numbers = [
            self.normal_scale,
            self.occlusion_strength,
            cutoff,
            self.transmission,
            self.ior,
            self.specular,
        ]
        .into_iter();
        let coat = (self.clearcoat).map_or([0.0; 3], |coat| {
            [coat.factor, coat.roughness, coat.normal_scale]
        });
        let sheen = (self.sheen).map_or([0.0; 4], |sheen| {
            let [r, g, b] = sheen.color;
            [r, g, b, sheen.roughness]
        });
        let translucency = (self.translucency).map_or([0.0; 4], |through| {
            let [r, g, b] = through.color;
            [r, g, b, through.factor]
        });
        let numbers = (numbers.chain(attenuation.to_array()))
            .chain(self.specular_color)
            .chain(coat)
            .chain(sheen)
            .chain(translucency);
        workflow
            && distance > 0.0
            && (numbers.chain(self.base_color).chain(self.emissive)).all(f32::is_finite)
    }

    pub(crate) fn texture(&self, slot: Slot) -> Option<Sampling> {
        self.textures[slot as usize]
    }

    /// Like [`Slot::map`], except a specular-glossiness material's metallic-roughness texture holds
    /// colors.
    ///
    /// Per KHR_materials_pbrSpecularGlossiness, the specular colors are sRGB-encoded.
    pub(crate) fn map(&self, slot: Slot) -> Option<Map> {
        match (slot, self.workflow) {
            (Slot::MetallicRoughness, Workflow::SpecularGlossiness { .. }) => None,
            _ => slot.map(),
        }
    }
}

/// A material's texture: the index in `images` of its image, and how it samples it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Sampling {
    pub(crate) image: usize,
    /// Magnifies to the nearest texel instead of blending the nearest four.
    pub(crate) nearest: bool,
    /// Wraps the same across and down.
    pub(crate) wrap: Wrap,
}

/// A material's textures, in the order its `textures` hold them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Slot {
    /// Base color, or diffuse.
    BaseColor,
    /// Metallic-roughness, or specular-glossiness.
    MetallicRoughness,
    Normal,
    Occlusion,
    Emissive,
    /// The clearcoat's factor, in red.
    Clearcoat,
    /// The clearcoat's roughness, in green.
    ClearcoatRoughness,
    ClearcoatNormal,
    /// The sheen's color.
    Sheen,
    /// The sheen's roughness, in alpha: often of its color's image.
    SheenRoughness,
    /// The share of diffuse light let through, in alpha.
    Translucency,
    /// The color of the light let through.
    TranslucentColor,
}

impl Slot {
    pub(crate) const ALL: [Self; 12] = [
        Self::BaseColor,
        Self::MetallicRoughness,
        Self::Normal,
        Self::Occlusion,
        Self::Emissive,
        Self::Clearcoat,
        Self::ClearcoatRoughness,
        Self::ClearcoatNormal,
        Self::Sheen,
        Self::SheenRoughness,
        Self::Translucency,
        Self::TranslucentColor,
    ];

    /// What its texture's image holds in a metallic-roughness material: sRGB-encoded colors
    /// (`None`) or a map of data.
    pub(crate) fn map(self) -> Option<Map> {
        match self {
            Self::BaseColor
            | Self::Emissive
            | Self::Sheen
            | Self::SheenRoughness
            | Self::Translucency
            | Self::TranslucentColor => None,
            Self::MetallicRoughness
            | Self::Occlusion
            | Self::Clearcoat
            | Self::ClearcoatRoughness => Some(Map::MetallicRoughness),
            Self::Normal | Self::ClearcoatNormal => Some(Map::Normal),
        }
    }
}

/// A phrase for what an image holds, as a texture samples it.
pub(crate) fn holds(map: Option<Map>) -> &'static str {
    match map {
        None => "colors",
        Some(Map::MetallicRoughness) => "values",
        Some(Map::Normal) => "a normal map",
    }
}

const NEAREST: u32 = 9728;
const CLAMP_TO_EDGE: u32 = 33071;
const MIRRORED_REPEAT: u32 = 33648;
const REPEAT: u32 = 10497;

impl<'a, F: Fn(&Path, u64) -> io::Result<Vec<u8>>> Reader<'a, F> {
    /// Notes what the engine leaves out in `imported.ignored`, once, though each primitive of a
    /// material reads it.
    fn ignore(&mut self, note: String) {
        if !self.imported.ignored.contains(&note) {
            self.imported.ignored.push(note);
        }
    }

    /// Reads material `index`, and the TEXCOORD set its textures read, if any.
    ///
    /// The set is the first texture's in [`Slot`]'s order, because a primitive's vertices have one
    /// set. KHR_materials_pbrSpecularGlossiness replaces the metallic-roughness fallback. A
    /// texture is left out and goes to `imported.ignored` if it reads another set. So is a texture
    /// whose image another texture samples as something else (colors, not a map).
    pub(super) fn material(&mut self, index: u32) -> Result<(Material, Option<u32>)> {
        let (model, gltf) = (self.model, self.gltf);
        let material = model.item(&gltf.materials, "material", index)?;
        let alpha = match material.alpha_mode.as_deref() {
            None | Some("OPAQUE") => AlphaMode::Opaque,
            Some("MASK") => {
                let cutoff = material.alpha_cutoff.unwrap_or(0.5);
                if cutoff < 0.0 {
                    return Err(model.bad(format!(
                        "material {index}'s alphaCutoff is {cutoff}, below 0"
                    )));
                }
                AlphaMode::Mask { cutoff }
            }
            Some("BLEND") => AlphaMode::Blend,
            Some(mode) => {
                return Err(model.bad(format!(
                    "material {index}'s alphaMode {mode:?} isn't glTF's"
                )));
            }
        };
        let pbr = &material.pbr_metallic_roughness;
        let extensions = &material.extensions;
        let transmission = extensions.transmission.as_ref();
        let transmission_factor =
            (transmission.and_then(|read| read.transmission_factor)).unwrap_or(0.0);
        if !(0.0..=1.0).contains(&transmission_factor) {
            return Err(model.bad(format!(
                "material {index}'s transmissionFactor is {transmission_factor}, outside 0 to 1"
            )));
        }
        if transmission.is_some_and(|read| read.transmission_texture.is_some()) {
            self.ignore(format!("material {index}'s transmissionTexture"));
        }
        let ior = match (extensions.ior.as_ref()).and_then(|read| read.ior) {
            None => 1.5,
            // KHR_materials_ior's Fresnel of 1 at every angle, for a specular-glossiness material's
            // specular color written as KHR_materials_specular's.
            Some(0.0) => {
                self.ignore(format!("material {index}'s ior of 0"));
                1.5
            }
            Some(ior) if ior >= 1.0 => ior,
            Some(ior) => {
                return Err(model.bad(format!(
                    "material {index}'s ior is {ior}: glTF's is 0, or 1 or more"
                )));
            }
        };
        let volume = extensions.volume.as_ref();
        if let Some(volume) = volume {
            let thickness = volume.thickness_factor.unwrap_or(0.0);
            if thickness < 0.0 {
                return Err(model.bad(format!(
                    "material {index}'s thicknessFactor is {thickness}, below 0"
                )));
            }
            if let Some(distance) = volume.attenuation_distance
                && distance <= 0.0
            {
                return Err(model.bad(format!(
                    "material {index}'s attenuationDistance is {distance}, not over 0"
                )));
            }
            let color = volume.attenuation_color.unwrap_or([1.0; 3]);
            if !color.iter().all(|channel| (0.0..=1.0).contains(channel)) {
                return Err(model.bad(format!(
                    "material {index}'s attenuationColor is {color:?}, outside 0 to 1"
                )));
            }
            if volume.thickness_texture.is_some() {
                self.ignore(format!("material {index}'s thicknessTexture"));
            }
        }
        let volume =
            (volume.filter(|volume| volume.thickness_factor.unwrap_or(0.0) > 0.0)).map(|volume| {
                Volume {
                    attenuation_color: Vec3::from_array(
                        volume.attenuation_color.unwrap_or([1.0; 3]),
                    ),
                    attenuation_distance: volume.attenuation_distance.unwrap_or(f32::INFINITY),
                }
            });
        let specular = extensions.specular.as_ref();
        let specular_factor = (specular.and_then(|read| read.specular_factor)).unwrap_or(1.0);
        if !(0.0..=1.0).contains(&specular_factor) {
            return Err(model.bad(format!(
                "material {index}'s specularFactor is {specular_factor}, outside 0 to 1"
            )));
        }
        let specular_color =
            (specular.and_then(|read| read.specular_color_factor)).unwrap_or([1.0; 3]);
        if specular_color.iter().any(|&channel| channel < 0.0) {
            return Err(model.bad(format!(
                "material {index}'s specularColorFactor is {specular_color:?}, below 0"
            )));
        }
        if let Some(specular) = specular {
            let ignored = [
                (specular.specular_texture.is_some(), "specularTexture"),
                (
                    specular.specular_color_texture.is_some(),
                    "specularColorTexture",
                ),
            ];
            for (_, what) in ignored.into_iter().filter(|(read, _)| *read) {
                self.ignore(format!("material {index}'s {what}"));
            }
        }
        let coat = extensions.clearcoat.as_ref();
        let coat_factor = (coat.and_then(|read| read.clearcoat_factor)).unwrap_or(0.0);
        let coat_roughness = (coat.and_then(|read| read.clearcoat_roughness_factor)).unwrap_or(0.0);
        for (factor, name) in [
            (coat_factor, "clearcoatFactor"),
            (coat_roughness, "clearcoatRoughnessFactor"),
        ] {
            if !(0.0..=1.0).contains(&factor) {
                return Err(model.bad(format!(
                    "material {index}'s {name} is {factor}, outside 0 to 1"
                )));
            }
        }
        // A factor of 0 is no clearcoat, whatever its textures hold.
        let coat = coat.filter(|_| coat_factor > 0.0);
        let coat_normals = coat.and_then(|read| read.clearcoat_normal_texture.as_ref());
        let sheen = extensions.sheen.as_ref();
        let sheen_color = (sheen.and_then(|read| read.sheen_color_factor)).unwrap_or([0.0; 3]);
        let sheen_roughness = (sheen.and_then(|read| read.sheen_roughness_factor)).unwrap_or(0.0);
        if !(sheen_color.iter()).all(|channel| (0.0..=1.0).contains(channel)) {
            return Err(model.bad(format!(
                "material {index}'s sheenColorFactor is {sheen_color:?}, outside 0 to 1"
            )));
        }
        if !(0.0..=1.0).contains(&sheen_roughness) {
            return Err(model.bad(format!(
                "material {index}'s sheenRoughnessFactor is {sheen_roughness}, outside 0 to 1"
            )));
        }
        // Black is no sheen, whatever its textures hold.
        let sheen = sheen.filter(|_| sheen_color != [0.0; 3]);
        let through = extensions.diffuse_transmission.as_ref();
        let through_factor =
            (through.and_then(|read| read.diffuse_transmission_factor)).unwrap_or(0.0);
        let through_color =
            (through.and_then(|read| read.diffuse_transmission_color_factor)).unwrap_or([1.0; 3]);
        if !(0.0..=1.0).contains(&through_factor) {
            return Err(model.bad(format!(
                "material {index}'s diffuseTransmissionFactor is {through_factor}, outside 0 to 1"
            )));
        }
        if !(through_color.iter()).all(|channel| (0.0..=1.0).contains(channel)) {
            return Err(model.bad(format!(
                "material {index}'s diffuseTransmissionColorFactor is {through_color:?}, outside \
                 0 to 1"
            )));
        }
        // A factor of 0 lets none through, whatever its textures hold.
        let through = through.filter(|_| through_factor > 0.0);
        let strength = (extensions.emissive_strength.as_ref())
            .and_then(|strength| strength.emissive_strength)
            .unwrap_or(1.0);
        let emissive = material.emissive_factor.unwrap_or([0.0; 3]);
        let (base_color, workflow, base_color_texture, metallic_roughness_texture) =
            match &extensions.specular_glossiness {
                Some(glossy) => (
                    glossy.diffuse_factor.unwrap_or([1.0; 4]),
                    Workflow::SpecularGlossiness {
                        specular: Vec3::from_array(glossy.specular_factor.unwrap_or([1.0; 3])),
                        glossiness: glossy.glossiness_factor.unwrap_or(1.0),
                    },
                    (glossy.diffuse_texture.as_ref(), "diffuseTexture"),
                    (
                        glossy.specular_glossiness_texture.as_ref(),
                        "specularGlossinessTexture",
                    ),
                ),
                None => (
                    pbr.base_color_factor.unwrap_or([1.0; 4]),
                    Workflow::MetallicRoughness {
                        metallic: pbr.metallic_factor.unwrap_or(1.0),
                        roughness: pbr.roughness_factor.unwrap_or(1.0),
                    },
                    (pbr.base_color_texture.as_ref(), "baseColorTexture"),
                    (
                        pbr.metallic_roughness_texture.as_ref(),
                        "metallicRoughnessTexture",
                    ),
                ),
            };
        let mut read = Material {
            base_color,
            workflow,
            normal_scale: (material.normal_texture.as_ref())
                .and_then(|normal| normal.scale)
                .unwrap_or(1.0),
            occlusion_strength: (material.occlusion_texture.as_ref())
                .and_then(|occlusion| occlusion.strength)
                .unwrap_or(1.0),
            emissive: emissive.map(|channel| channel * strength),
            alpha,
            double_sided: material.double_sided,
            unlit: extensions.unlit.is_some(),
            tint: (material.name.as_deref())
                .is_some_and(|name| name.to_ascii_lowercase().ends_with("_tint")),
            transmission: transmission_factor,
            volume,
            ior,
            specular: specular_factor,
            specular_color,
            clearcoat: coat.map(|_| Clearcoat {
                factor: coat_factor,
                roughness: coat_roughness,
                normal_scale: coat_normals.and_then(|normal| normal.scale).unwrap_or(1.0),
            }),
            sheen: sheen.map(|_| Sheen {
                color: sheen_color,
                roughness: sheen_roughness,
            }),
            translucency: through.map(|_| Translucency {
                factor: through_factor,
                color: through_color,
            }),
            ..Material::default()
        };
        // The emissive factor times its strength can pass f32's range, even if each one is in it.
        if !read.is_finite() {
            return Err(model.bad(format!("material {index} has a number that isn't finite")));
        }
        let infos = [
            (Slot::BaseColor, base_color_texture),
            (Slot::MetallicRoughness, metallic_roughness_texture),
            (
                Slot::Normal,
                (
                    (material.normal_texture.as_ref()).map(|n| &n.info),
                    "normalTexture",
                ),
            ),
            (
                Slot::Occlusion,
                (
                    (material.occlusion_texture.as_ref()).map(|o| &o.info),
                    "occlusionTexture",
                ),
            ),
            (
                Slot::Emissive,
                (material.emissive_texture.as_ref(), "emissiveTexture"),
            ),
            (
                Slot::Clearcoat,
                (
                    coat.and_then(|read| read.clearcoat_texture.as_ref()),
                    "clearcoatTexture",
                ),
            ),
            (
                Slot::ClearcoatRoughness,
                (
                    coat.and_then(|read| read.clearcoat_roughness_texture.as_ref()),
                    "clearcoatRoughnessTexture",
                ),
            ),
            (
                Slot::ClearcoatNormal,
                (coat_normals.map(|n| &n.info), "clearcoatNormalTexture"),
            ),
            (
                Slot::Sheen,
                (
                    sheen.and_then(|read| read.sheen_color_texture.as_ref()),
                    "sheenColorTexture",
                ),
            ),
            (
                Slot::SheenRoughness,
                (
                    sheen.and_then(|read| read.sheen_roughness_texture.as_ref()),
                    "sheenRoughnessTexture",
                ),
            ),
            (
                Slot::Translucency,
                (
                    through.and_then(|read| read.diffuse_transmission_texture.as_ref()),
                    "diffuseTransmissionTexture",
                ),
            ),
            (
                Slot::TranslucentColor,
                (
                    through.and_then(|read| read.diffuse_transmission_color_texture.as_ref()),
                    "diffuseTransmissionColorTexture",
                ),
            ),
        ];
        let mut set = None;
        for (slot, (info, name)) in infos {
            let Some(info) = info else {
                continue;
            };
            let read_set = *set.get_or_insert(info.tex_coord);
            if read_set != info.tex_coord {
                self.imported.ignored.push(format!(
                    "material {index}'s {name}, which reads TEXCOORD_{} where its others read \
                     TEXCOORD_{read_set}",
                    info.tex_coord
                ));
                continue;
            }
            let held = read.map(slot);
            read.textures[slot as usize] = self.sampling(index, name, held, info.index)?;
        }
        Ok((read, set))
    }

    /// Reads texture `texture`: its image, and how the image is sampled.
    ///
    /// Material `material` samples the texture as its `name`, and the image should hold `wanted`
    /// (colors or a map). With MSFT_texture_dds, the image is the DDS one instead of the source.
    /// Returns `None`, noted in `imported.ignored`, where another texture samples the image as
    /// something else.
    fn sampling(
        &mut self,
        material: u32,
        name: &str,
        wanted: Option<Map>,
        texture: u32,
    ) -> Result<Option<Sampling>> {
        let (model, gltf) = (self.model, self.gltf);
        let index = texture;
        let texture = model.item(&gltf.textures, "texture", index)?;
        let (mut wrap, mut nearest) = (Wrap::Repeat, false);
        if let Some(sampler_index) = texture.sampler {
            let sampler = model.item(&gltf.samplers, "sampler", sampler_index)?;
            let wrapping = |mode: Option<u32>| match mode.unwrap_or(REPEAT) {
                CLAMP_TO_EDGE => Ok(Wrap::Clamp),
                MIRRORED_REPEAT => Ok(Wrap::Mirror),
                REPEAT => Ok(Wrap::Repeat),
                mode => Err(model.bad(format!(
                    "sampler {sampler_index} has wrap mode {mode}, which glTF doesn't have"
                ))),
            };
            let (across, down) = (wrapping(sampler.wrap_s)?, wrapping(sampler.wrap_t)?);
            if across != down {
                return Err(model.unsupported(format!(
                    "sampler {sampler_index} wraps S and T differently, which the engine doesn't \
                     draw"
                )));
            }
            wrap = across;
            nearest = sampler.mag_filter == Some(NEAREST);
        }
        let dds = (texture.extensions.dds.as_ref()).and_then(|dds| dds.source);
        let source = dds.or(texture.source).ok_or_else(|| {
            model.unsupported(format!(
                "texture {index} has no source, the image the engine samples"
            ))
        })?;
        let image = self.image(source)?;
        let held = *self.holds.entry(image).or_insert(wanted);
        if held != wanted {
            self.imported.ignored.push(format!(
                "material {material}'s {name}, which samples image {source} as {} where another \
                 texture samples it as {}",
                holds(wanted),
                holds(held)
            ));
            return Ok(None);
        }
        Ok(Some(Sampling {
            image,
            nearest,
            wrap,
        }))
    }

    /// Reads image `index` once, as far as its header, for the loader to decode.
    ///
    /// Reads by [`image::read`], or by [`image::read_dds`] for a DDS file, which its first bytes
    /// tell. Gives the image's place in `imported.images`.
    fn image(&mut self, index: u32) -> Result<usize> {
        if let Some(&at) = self.images.get(&index) {
            return Ok(at);
        }
        let (model, gltf) = (self.model, self.gltf);
        let image = model.item(&gltf.images, "image", index)?;
        // Reads a byte past the most an image's file holds, so a longer file fails to decode.
        let most = image::MAX_FILE + 1;
        let bytes = match (&image.uri, image.buffer_view) {
            (Some(uri), None) => {
                self.uri(&format!("image {index}"), uri, most, Some(image::MAX_FILE))?
            }
            (None, Some(view)) => {
                let bytes = self.view(view)?.1;
                bytes[..bytes.len().min(most as usize)].to_vec()
            }
            _ => {
                return Err(model.bad(format!(
                    "image {index} has both a uri and a bufferView, or neither"
                )));
            }
        };
        let read = if image::is_dds(&bytes) {
            image::read_dds(bytes).map_err(|problem| {
                model.bad(format!(
                    "image {index} doesn't read as a DDS of BC7: {problem}"
                ))
            })?
        } else {
            image::read(bytes).map_err(|problem| {
                model.bad(format!(
                    "image {index} doesn't decode as a PNG or a JPEG: {problem}"
                ))
            })?
        };
        // Images sharing a source each decode it, so each counts. The file is held until decoded.
        self.memory.hold(read.pixels.len() + read.decoded_len())?;
        let at = self.imported.images.len();
        self.imported.images.push(read);
        self.images.insert(index, at);
        Ok(at)
    }
}
