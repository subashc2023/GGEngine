//! Reflection for what `gg-renderer` defines, and for `gg-gpu`'s sampler.
//!
//! It covers the sprite and circle components, a camera's projection, and a particle emitter's
//! shape. It covers the tonemapper, antialiasing, color grading, ambient occlusion, bounce light,
//! fog and reflections an environment holds. Neither crate can derive it.

use std::f32::consts::FRAC_PI_4;
use std::fmt::Write as _;

use gg_core::Error;
use gg_core::math::{Vec2, Vec3, Vec4};
use gg_renderer::{
    AmbientOcclusion, Antialiasing, BounceLight, Circle, ColorGrading, EmitterShape, Fog, MeshDraw,
    Projection, Reflections, Sampler, Sprite, Texture, Tonemapper,
};

use crate::codes;
use crate::ecs::Writable;
use crate::reflect::{
    self, Bound, Digest, Field, Meta, Reflect, Result, Shape, Show, Type, Types, Value,
};
use crate::{Component, Entity};

impl Component for Sprite {}
impl Writable for Sprite {}

/// Taken apart whole, so a field `gg-renderer` adds fails to compile here until described.
///
/// The texture is named by its path ([`Value::Texture`]). Only a texture the renderer handed out
/// sets it, so no value makes an index that shaders would sample unchecked. Defaults are the
/// default sprite's.
impl Reflect for Sprite {
    fn describe(types: &mut Types) -> Result<Type> {
        let field = |name: &'static str, ty, show, default, doc: &'static str| Field {
            name: name.into(),
            ty,
            meta: Meta {
                show,
                doc: doc.into(),
                ..Meta::default()
            },
            default,
            aliases: &[],
        };
        let base = Sprite::default();
        let doc =
            "What a sprite shows: a rectangle of a texture, tinted, on a square a unit across.";
        types.add::<Self>("Sprite".into(), doc.into(), |types| {
            let fields = vec![
                field(
                    "color",
                    Type::Vec4,
                    Show::Color,
                    Some(base.color.to_value()),
                    "In linear RGBA, alpha not multiplied in, which multiplies the texture's \
                     colors and alpha.",
                ),
                field(
                    "texture",
                    <Option<Texture>>::describe(types)?,
                    Show::Plain,
                    Some(base.texture.to_value()),
                    "The texture it shows, by its path: none for the engine's white texture.",
                ),
                field(
                    "rect",
                    <[Vec2; 2]>::describe(types)?,
                    Show::Plain,
                    Some(base.rect.to_value()),
                    "The part of the texture it shows, its top left then its bottom right, from \
                     (0, 0) at the texture's top left to (1, 1) at its bottom right.",
                ),
                field(
                    "sampler",
                    Sampler::describe(types)?,
                    Show::Plain,
                    Some(base.sampler.to_value()),
                    "How the texture is sampled.",
                ),
                field(
                    "lit",
                    bool::describe(types)?,
                    Show::Plain,
                    Some(base.lit.to_value()),
                    "Whether the frame's lights shade it, as a model's surface facing out of its \
                     square.",
                ),
                field(
                    "normal_map",
                    <Option<Texture>>::describe(types)?,
                    Show::Plain,
                    Some(base.normal_map.to_value()),
                    "A lit sprite's normals in its own space, by the texture's path: red across, \
                     green up, blue toward the view, -1 to 1 as 0 to 1.",
                ),
                field(
                    "surface_map",
                    <Option<Texture>>::describe(types)?,
                    Show::Plain,
                    Some(base.surface_map.to_value()),
                    "A lit sprite's occlusion in red, roughness in green and metalness in blue, \
                     by the texture's path.",
                ),
                field(
                    "cutoff",
                    <Option<f32>>::describe(types)?,
                    Show::Plain,
                    Some(base.cutoff.to_value()),
                    "The alpha, 0 to 1, below which it shows nothing and at which it shows whole: \
                     drawn opaque, it writes depth and casts shadows. None blends.",
                ),
                field(
                    "snap",
                    bool::describe(types)?,
                    Show::Plain,
                    Some(base.snap.to_value()),
                    "Whether its origin moves to whole texels of its texture along its own axes, \
                     as pixel art steps.",
                ),
            ];
            Ok(Shape::Struct {
                fields,
                tuple: false,
            })
        })
    }

    fn to_value(&self) -> Value {
        let Sprite {
            color,
            texture,
            rect,
            sampler,
            lit,
            normal_map,
            surface_map,
            cutoff,
            snap,
        } = self;
        Value::Struct(vec![
            ("color".into(), color.to_value()),
            ("texture".into(), texture.to_value()),
            ("rect".into(), rect.to_value()),
            ("sampler".into(), sampler.to_value()),
            ("lit".into(), lit.to_value()),
            ("normal_map".into(), normal_map.to_value()),
            ("surface_map".into(), surface_map.to_value()),
            ("cutoff".into(), cutoff.to_value()),
            ("snap".into(), snap.to_value()),
        ])
    }

    fn from_value(value: &Value) -> Result<Self> {
        Self::default().with_value(value)
    }

    fn with_value(&self, value: &Value) -> Result<Self> {
        let Sprite {
            color,
            texture,
            rect,
            sampler,
            lit,
            normal_map,
            surface_map,
            cutoff,
            snap,
        } = self;
        let [
            new_color,
            new_texture,
            new_rect,
            new_sampler,
            new_lit,
            new_normal_map,
            new_surface_map,
            new_cutoff,
            new_snap,
        ] = reflect::fields(value, SPRITE_FIELDS)?;
        let at = |name| move |error: Error| reflect::within(error, name);
        Ok(Sprite {
            color: color.with_value(new_color).map_err(at("color"))?,
            texture: texture.with_value(new_texture).map_err(at("texture"))?,
            rect: rect.with_value(new_rect).map_err(at("rect"))?,
            sampler: sampler.with_value(new_sampler).map_err(at("sampler"))?,
            lit: lit.with_value(new_lit).map_err(at("lit"))?,
            normal_map: (normal_map.with_value(new_normal_map)).map_err(at("normal_map"))?,
            surface_map: (surface_map.with_value(new_surface_map)).map_err(at("surface_map"))?,
            cutoff: cutoff.with_value(new_cutoff).map_err(at("cutoff"))?,
            snap: snap.with_value(new_snap).map_err(at("snap"))?,
        })
    }

    fn set_value(&mut self, value: &Value) -> Result<()> {
        *self = self.with_value(value)?;
        Ok(())
    }

    fn part(&self, index: u32) -> Option<&dyn Reflect> {
        let Sprite {
            color,
            texture,
            rect,
            sampler,
            lit,
            normal_map,
            surface_map,
            cutoff,
            snap,
        } = self;
        match index {
            0 => Some(color),
            1 => Some(texture),
            2 => Some(rect),
            3 => Some(sampler),
            4 => Some(lit),
            5 => Some(normal_map),
            6 => Some(surface_map),
            7 => Some(cutoff),
            8 => Some(snap),
            _ => None,
        }
    }

    fn part_mut(&mut self, index: u32) -> Option<&mut dyn Reflect> {
        let Sprite {
            color,
            texture,
            rect,
            sampler,
            lit,
            normal_map,
            surface_map,
            cutoff,
            snap,
        } = self;
        match index {
            0 => Some(color),
            1 => Some(texture),
            2 => Some(rect),
            3 => Some(sampler),
            4 => Some(lit),
            5 => Some(normal_map),
            6 => Some(surface_map),
            7 => Some(cutoff),
            8 => Some(snap),
            _ => None,
        }
    }

    fn digest(&self, to: &mut Digest<'_>) {
        let Sprite {
            color,
            texture,
            rect,
            sampler,
            lit,
            normal_map,
            surface_map,
            cutoff,
            snap,
        } = self;
        color.digest(to);
        texture.digest(to);
        rect.digest(to);
        sampler.digest(to);
        // Hashed only when set, each after its index, as a derived `hashed_when_set` field is: an
        // unlit sprite hashes as before these fields were.
        if *lit {
            4u32.digest(to);
            lit.digest(to);
        }
        if normal_map.is_some() {
            5u32.digest(to);
            normal_map.digest(to);
        }
        if surface_map.is_some() {
            6u32.digest(to);
            surface_map.digest(to);
        }
        if cutoff.is_some() {
            7u32.digest(to);
            cutoff.digest(to);
        }
        if *snap {
            8u32.digest(to);
            snap.digest(to);
        }
    }

    fn entities_mut(&mut self, _: &mut dyn FnMut(&mut Entity)) {}

    fn placeholder() -> Result<Self> {
        Ok(Self::default())
    }

    fn clone_reflected(&self) -> Result<Self> {
        Ok(*self)
    }

    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
        self.clone_from(reflect::downcast_ref::<Self>(source)?);
        Ok(())
    }
}

const SPRITE_FIELDS: [&str; 9] = [
    "color",
    "texture",
    "rect",
    "sampler",
    "lit",
    "normal_map",
    "surface_map",
    "cutoff",
    "snap",
];

impl Component for Circle {}
impl Writable for Circle {}

/// Taken apart whole, like a sprite. Defaults are the default circle's.
///
/// Thickness and fade run from 0 to 1, a whole radius.
impl Reflect for Circle {
    fn describe(types: &mut Types) -> Result<Type> {
        let field = |name: &'static str, ty, show, unit: bool, default, doc: &'static str| Field {
            name: name.into(),
            ty,
            meta: Meta {
                min: unit.then_some(Bound::Float(0.0)),
                max: unit.then_some(Bound::Float(1.0)),
                show,
                doc: doc.into(),
            },
            default: Some(default),
            aliases: &[],
        };
        let base = Circle::default();
        let doc = "A disc or a ring of a color, as large as fits on a square a unit across.";
        types.add::<Self>("Circle".into(), doc.into(), |_| {
            let fields = vec![
                field(
                    "color",
                    Type::Vec4,
                    Show::Color,
                    false,
                    base.color.to_value(),
                    "In linear RGBA, alpha not multiplied in.",
                ),
                field(
                    "thickness",
                    Type::F32,
                    Show::Plain,
                    true,
                    base.thickness.to_value(),
                    "How far in from its edge it's filled, as a fraction of its radius: 1 fills it \
                     all, a disc, and less draws a ring that thick.",
                ),
                field(
                    "fade",
                    Type::F32,
                    Show::Plain,
                    true,
                    base.fade.to_value(),
                    "How far in from each of its edges it fades, as a fraction of its radius, \
                     beyond the pixel its edges are smoothed over.",
                ),
            ];
            Ok(Shape::Struct {
                fields,
                tuple: false,
            })
        })
    }

    fn to_value(&self) -> Value {
        let Circle {
            color,
            thickness,
            fade,
        } = self;
        Value::Struct(vec![
            ("color".into(), color.to_value()),
            ("thickness".into(), thickness.to_value()),
            ("fade".into(), fade.to_value()),
        ])
    }

    fn from_value(value: &Value) -> Result<Self> {
        let [color, thickness, fade] = reflect::fields(value, CIRCLE_FIELDS)?;
        let at = |name| move |error: Error| reflect::within(error, name);
        Ok(Circle {
            color: Vec4::from_value(color).map_err(at("color"))?,
            thickness: f32::from_value(thickness).map_err(at("thickness"))?,
            fade: f32::from_value(fade).map_err(at("fade"))?,
        })
    }

    fn with_value(&self, value: &Value) -> Result<Self> {
        let Circle {
            color,
            thickness,
            fade,
        } = self;
        let [new_color, new_thickness, new_fade] = reflect::fields(value, CIRCLE_FIELDS)?;
        let at = |name| move |error: Error| reflect::within(error, name);
        Ok(Circle {
            color: color.with_value(new_color).map_err(at("color"))?,
            thickness: (thickness.with_value(new_thickness)).map_err(at("thickness"))?,
            fade: fade.with_value(new_fade).map_err(at("fade"))?,
        })
    }

    fn set_value(&mut self, value: &Value) -> Result<()> {
        *self = self.with_value(value)?;
        Ok(())
    }

    fn part(&self, index: u32) -> Option<&dyn Reflect> {
        let Circle {
            color,
            thickness,
            fade,
        } = self;
        match index {
            0 => Some(color),
            1 => Some(thickness),
            2 => Some(fade),
            _ => None,
        }
    }

    fn part_mut(&mut self, index: u32) -> Option<&mut dyn Reflect> {
        let Circle {
            color,
            thickness,
            fade,
        } = self;
        match index {
            0 => Some(color),
            1 => Some(thickness),
            2 => Some(fade),
            _ => None,
        }
    }

    fn digest(&self, to: &mut Digest<'_>) {
        let Circle {
            color,
            thickness,
            fade,
        } = self;
        color.digest(to);
        thickness.digest(to);
        fade.digest(to);
    }

    fn entities_mut(&mut self, _: &mut dyn FnMut(&mut Entity)) {}

    fn placeholder() -> Result<Self> {
        Ok(Self::default())
    }

    fn clone_reflected(&self) -> Result<Self> {
        Ok(*self)
    }

    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
        *self = *reflect::downcast_ref::<Self>(source)?;
        Ok(())
    }
}

const CIRCLE_FIELDS: [&str; 3] = ["color", "thickness", "fade"];

/// Taken apart whole, like a sprite. Defaults are the default fog's.
///
/// Amounts are at least 0. Opacity and anisotropy stay within what [`Fog`] takes.
impl Reflect for Fog {
    fn describe(types: &mut Types) -> Result<Type> {
        let field =
            |name: &'static str, ty, show, bounds: [Option<f64>; 2], default, doc: &'static str| {
                Field {
                    name: name.into(),
                    ty,
                    meta: Meta {
                        min: bounds[0].map(Bound::Float),
                        max: bounds[1].map(Bound::Float),
                        show,
                        doc: doc.into(),
                    },
                    default: Some(default),
                    aliases: &[],
                }
            };
        let base = Fog::default();
        let doc = "Height fog: densest low down and thinning exponentially with height, lit by the \
                   sky from all around, or by a luminance of its own without one, and by the sun.";
        let (amount, unbounded) = ([Some(0.0), None], [None, None]);
        types.add::<Self>("Fog".into(), doc.into(), |_| {
            let fields = vec![
                field(
                    "density",
                    Type::F32,
                    Show::Plain,
                    amount,
                    base.density.to_value(),
                    "The share of the light it takes out over a unit of the world at its height, \
                     its extinction there; 0 for no fog.",
                ),
                field(
                    "falloff",
                    Type::F32,
                    Show::Plain,
                    amount,
                    base.falloff.to_value(),
                    "How fast it thins with height, per unit: halving every 0.69 / falloff units \
                     up, and doubling as far down; 0 fills the world alike at every height.",
                ),
                field(
                    "height",
                    Type::F32,
                    Show::Plain,
                    unbounded,
                    base.height.to_value(),
                    "The height, along +Y, at which its density is its density.",
                ),
                field(
                    "start",
                    Type::F32,
                    Show::Plain,
                    amount,
                    base.start.to_value(),
                    "How far from the eye it starts: what's nearer shows unfogged.",
                ),
                field(
                    "opacity",
                    Type::F32,
                    Show::Plain,
                    [Some(0.0), Some(1.0)],
                    base.opacity.to_value(),
                    "The most of the light from behind it it takes out: 1 hides what's far enough \
                     away, the sky among it; less lets that much show through, however far.",
                ),
                field(
                    "color",
                    Type::Vec3,
                    Show::Color,
                    amount,
                    base.color.to_value(),
                    "The share of the light reaching it that it scatters toward the eye, in linear \
                     RGB: white as water's droplets.",
                ),
                field(
                    "luminance",
                    Type::F32,
                    Show::Plain,
                    amount,
                    base.luminance.to_value(),
                    "The luminance, in candela per square meter, of the light from all around that \
                     reaches it in a world without a sky, before the exposure.",
                ),
                field(
                    "sun",
                    Type::F32,
                    Show::Plain,
                    amount,
                    base.sun.to_value(),
                    "How much of the sun's light reaches it past its volume: 1 as out in the open, \
                     less where shadows it doesn't take there would keep much of it out.",
                ),
                field(
                    "anisotropy",
                    Type::F32,
                    Show::Plain,
                    [Some(0.0), Some(0.99)],
                    base.anisotropy.to_value(),
                    "How much more of the sun's light it scatters on along the way the light goes, \
                     Henyey-Greenstein's g: 0 alike every way, toward 1 a narrow glow round the \
                     sun.",
                ),
                field(
                    "volume",
                    Type::F32,
                    Show::Plain,
                    amount,
                    base.volume.to_value(),
                    "How far from the eye, in units, it takes the sun's shadows, lit in froxels, \
                     and the light from all around that reaches the air: bounce light's, or \
                     without it the sky's where the air sees it. Past it every point is lit \
                     alike. 0 for nowhere, which costs nothing.",
                ),
            ];
            Ok(Shape::Struct {
                fields,
                tuple: false,
            })
        })
    }

    fn to_value(&self) -> Value {
        let parts = FOG_FIELDS.into_iter().zip(fog_parts(self));
        Value::Struct(
            parts
                .map(|(name, part)| (name.into(), part.to_value()))
                .collect(),
        )
    }

    fn from_value(value: &Value) -> Result<Self> {
        Self::default().with_value(value)
    }

    fn with_value(&self, value: &Value) -> Result<Self> {
        let given = reflect::fields(value, FOG_FIELDS)?;
        let mut fog = *self;
        for (i, (name, given)) in (0..).zip(FOG_FIELDS.into_iter().zip(given)) {
            let part = fog.part_mut(i).expect("a part for each field");
            (part.set_value(given)).map_err(|error| reflect::within(error, name))?;
        }
        Ok(fog)
    }

    fn set_value(&mut self, value: &Value) -> Result<()> {
        *self = self.with_value(value)?;
        Ok(())
    }

    fn part(&self, index: u32) -> Option<&dyn Reflect> {
        fog_parts(self).into_iter().nth(index as usize)
    }

    fn part_mut(&mut self, index: u32) -> Option<&mut dyn Reflect> {
        let Fog {
            density,
            falloff,
            height,
            start,
            opacity,
            color,
            luminance,
            sun,
            anisotropy,
            volume,
        } = self;
        let parts: [&mut dyn Reflect; 10] = [
            density, falloff, height, start, opacity, color, luminance, sun, anisotropy, volume,
        ];
        parts.into_iter().nth(index as usize)
    }

    fn digest(&self, to: &mut Digest<'_>) {
        for part in fog_parts(self) {
            part.digest(to);
        }
    }

    fn entities_mut(&mut self, _: &mut dyn FnMut(&mut Entity)) {}

    fn placeholder() -> Result<Self> {
        Ok(Self::default())
    }

    fn clone_reflected(&self) -> Result<Self> {
        Ok(*self)
    }

    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
        *self = *reflect::downcast_ref::<Self>(source)?;
        Ok(())
    }
}

const FOG_FIELDS: [&str; 10] = [
    "density",
    "falloff",
    "height",
    "start",
    "opacity",
    "color",
    "luminance",
    "sun",
    "anisotropy",
    "volume",
];

/// `fog`'s fields in [`FOG_FIELDS`]' order, taken apart whole, so a field `gg-renderer` adds fails
/// to compile here until described.
fn fog_parts(fog: &Fog) -> [&dyn Reflect; 10] {
    let Fog {
        density,
        falloff,
        height,
        start,
        opacity,
        color,
        luminance,
        sun,
        anisotropy,
        volume,
    } = fog;
    [
        density, falloff, height, start, opacity, color, luminance, sun, anisotropy, volume,
    ]
}

/// A sampler's variant name.
///
/// A match names each sampler, so a sampler `gg-gpu` adds fails to compile here until named.
fn sampler_name(sampler: Sampler) -> &'static str {
    match sampler {
        Sampler::LinearClamp => "LinearClamp",
        Sampler::NearestClamp => "NearestClamp",
        Sampler::LinearRepeat => "LinearRepeat",
        Sampler::NearestRepeat => "NearestRepeat",
        Sampler::LinearMirror => "LinearMirror",
        Sampler::NearestMirror => "NearestMirror",
    }
}

/// An enum of unit variants, one for each sampler.
impl Reflect for Sampler {
    fn describe(types: &mut Types) -> Result<Type> {
        let variants = Sampler::ALL.map(|sampler| reflect::Variant {
            name: sampler_name(sampler).into(),
            fields: Vec::new(),
            tuple: false,
        });
        let doc = "How a texture is sampled: its filter, and what lies past its edges.";
        types.add::<Self>("Sampler".into(), doc.into(), |_| {
            Ok(Shape::Enum(variants.into()))
        })
    }

    fn to_value(&self) -> Value {
        Value::Variant(sampler_name(*self).into(), Vec::new())
    }

    fn from_value(value: &Value) -> Result<Self> {
        let (name, given) = reflect::variant(value)?;
        let Some(sampler) = Sampler::ALL.into_iter().find(|&s| sampler_name(s) == name) else {
            return Err(reflect::no_variant(name, &Sampler::ALL.map(sampler_name)));
        };
        reflect::pick(given, [])?;
        Ok(sampler)
    }

    fn with_value(&self, value: &Value) -> Result<Self> {
        Self::from_value(value)
    }

    fn set_value(&mut self, value: &Value) -> Result<()> {
        *self = self.with_value(value)?;
        Ok(())
    }

    fn part(&self, _: u32) -> Option<&dyn Reflect> {
        None
    }

    fn part_mut(&mut self, _: u32) -> Option<&mut dyn Reflect> {
        None
    }

    fn variant_name(&self) -> Option<&'static str> {
        Some(sampler_name(*self))
    }

    /// Digests its index, which is its variant's index in its description.
    fn digest(&self, to: &mut Digest<'_>) {
        self.index().digest(to);
    }

    fn entities_mut(&mut self, _: &mut dyn FnMut(&mut Entity)) {}

    fn placeholder() -> Result<Self> {
        Ok(Sampler::ALL[0])
    }

    fn clone_reflected(&self) -> Result<Self> {
        Ok(*self)
    }

    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
        *self = *reflect::downcast_ref::<Self>(source)?;
        Ok(())
    }

    fn set_variant(&mut self, index: usize) -> Result<()> {
        match Sampler::ALL.get(index) {
            Some(&sampler) => {
                *self = sampler;
                Ok(())
            }
            None => Err(reflect::no_variant(
                &index.to_string(),
                &Sampler::ALL.map(sampler_name),
            )),
        }
    }
}

/// A tonemapper's variant name.
///
/// A match names each tonemapper, so a tonemapper `gg-renderer` adds fails to compile here until
/// named.
fn tonemapper_name(tonemapper: Tonemapper) -> &'static str {
    match tonemapper {
        Tonemapper::PbrNeutral => "PbrNeutral",
        Tonemapper::Aces => "Aces",
        Tonemapper::Agx => "Agx",
        Tonemapper::Photographic => "Photographic",
        Tonemapper::None => "None",
    }
}

/// An enum of unit variants, one for each tonemapper.
impl Reflect for Tonemapper {
    fn describe(types: &mut Types) -> Result<Type> {
        let variants = Tonemapper::ALL.map(|tonemapper| reflect::Variant {
            name: tonemapper_name(tonemapper).into(),
            fields: Vec::new(),
            tuple: false,
        });
        let doc = "How the view's colors, drawn in high dynamic range, map into the range it shows: \
                   Khronos PBR Neutral, which keeps materials' colors; ACES, the film look; AgX, \
                   Blender's; Photographic, a photograph's look, for worlds lit like real places; \
                   or none, each channel clamped.";
        types.add::<Self>("Tonemapper".into(), doc.into(), |_| {
            Ok(Shape::Enum(variants.into()))
        })
    }

    fn to_value(&self) -> Value {
        Value::Variant(tonemapper_name(*self).into(), Vec::new())
    }

    fn from_value(value: &Value) -> Result<Self> {
        let (name, given) = reflect::variant(value)?;
        let Some(tonemapper) = (Tonemapper::ALL.into_iter()).find(|&t| tonemapper_name(t) == name)
        else {
            return Err(reflect::no_variant(
                name,
                &Tonemapper::ALL.map(tonemapper_name),
            ));
        };
        reflect::pick(given, [])?;
        Ok(tonemapper)
    }

    fn with_value(&self, value: &Value) -> Result<Self> {
        Self::from_value(value)
    }

    fn set_value(&mut self, value: &Value) -> Result<()> {
        *self = self.with_value(value)?;
        Ok(())
    }

    fn part(&self, _: u32) -> Option<&dyn Reflect> {
        None
    }

    fn part_mut(&mut self, _: u32) -> Option<&mut dyn Reflect> {
        None
    }

    fn variant_name(&self) -> Option<&'static str> {
        Some(tonemapper_name(*self))
    }

    /// Digests its index, which is its variant's index in its description.
    fn digest(&self, to: &mut Digest<'_>) {
        self.index().digest(to);
    }

    fn entities_mut(&mut self, _: &mut dyn FnMut(&mut Entity)) {}

    fn placeholder() -> Result<Self> {
        Ok(Tonemapper::ALL[0])
    }

    fn clone_reflected(&self) -> Result<Self> {
        Ok(*self)
    }

    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
        *self = *reflect::downcast_ref::<Self>(source)?;
        Ok(())
    }

    fn set_variant(&mut self, index: usize) -> Result<()> {
        match Tonemapper::ALL.get(index) {
            Some(&tonemapper) => {
                *self = tonemapper;
                Ok(())
            }
            None => Err(reflect::no_variant(
                &index.to_string(),
                &Tonemapper::ALL.map(tonemapper_name),
            )),
        }
    }
}

/// An antialiasing's variant name, like [`tonemapper_name`].
fn antialiasing_name(antialiasing: Antialiasing) -> &'static str {
    match antialiasing {
        Antialiasing::Taa => "Taa",
        Antialiasing::None => "None",
        Antialiasing::Smaa => "Smaa",
    }
}

/// An enum of unit variants, one for each way of antialiasing.
impl Reflect for Antialiasing {
    fn describe(types: &mut Types) -> Result<Type> {
        let variants = Antialiasing::ALL.map(|antialiasing| reflect::Variant {
            name: antialiasing_name(antialiasing).into(),
            fields: Vec::new(),
            tuple: false,
        });
        let doc = "How the view is antialiased: temporal antialiasing, each frame drawn a fraction \
                   of a pixel off and resolved against those before it; none, each pixel what's \
                   at its center; or SMAA, each frame alone, its pixels blended across the edges \
                   the lines of their edges stand for, sharper and without ghosts.";
        types.add::<Self>("Antialiasing".into(), doc.into(), |_| {
            Ok(Shape::Enum(variants.into()))
        })
    }

    fn to_value(&self) -> Value {
        Value::Variant(antialiasing_name(*self).into(), Vec::new())
    }

    fn from_value(value: &Value) -> Result<Self> {
        let (name, given) = reflect::variant(value)?;
        let found = (Antialiasing::ALL.into_iter()).find(|&a| antialiasing_name(a) == name);
        let Some(antialiasing) = found else {
            return Err(reflect::no_variant(
                name,
                &Antialiasing::ALL.map(antialiasing_name),
            ));
        };
        reflect::pick(given, [])?;
        Ok(antialiasing)
    }

    fn with_value(&self, value: &Value) -> Result<Self> {
        Self::from_value(value)
    }

    fn set_value(&mut self, value: &Value) -> Result<()> {
        *self = self.with_value(value)?;
        Ok(())
    }

    fn part(&self, _: u32) -> Option<&dyn Reflect> {
        None
    }

    fn part_mut(&mut self, _: u32) -> Option<&mut dyn Reflect> {
        None
    }

    fn variant_name(&self) -> Option<&'static str> {
        Some(antialiasing_name(*self))
    }

    /// Digests its index, which is its variant's index in its description.
    fn digest(&self, to: &mut Digest<'_>) {
        let index = Antialiasing::ALL.iter().position(|way| way == self);
        (index.expect("every way is among them") as u32).digest(to);
    }

    fn entities_mut(&mut self, _: &mut dyn FnMut(&mut Entity)) {}

    fn placeholder() -> Result<Self> {
        Ok(Antialiasing::ALL[0])
    }

    fn clone_reflected(&self) -> Result<Self> {
        Ok(*self)
    }

    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
        *self = *reflect::downcast_ref::<Self>(source)?;
        Ok(())
    }

    fn set_variant(&mut self, index: usize) -> Result<()> {
        match Antialiasing::ALL.get(index) {
            Some(&antialiasing) => {
                *self = antialiasing;
                Ok(())
            }
            None => Err(reflect::no_variant(
                &index.to_string(),
                &Antialiasing::ALL.map(antialiasing_name),
            )),
        }
    }
}

/// Taken apart whole, like a sprite. Defaults are the identity's.
///
/// White balance runs from -1 to 1, and saturation from 0. Contrast, slope and power run from 0 to
/// [`ColorGrading::MOST`].
impl Reflect for ColorGrading {
    fn describe(types: &mut Types) -> Result<Type> {
        let field =
            |name: &'static str, ty, [min, max]: [Option<f64>; 2], default, doc: &'static str| {
                Field {
                    name: name.into(),
                    ty,
                    meta: Meta {
                        min: min.map(Bound::Float),
                        max: max.map(Bound::Float),
                        show: Show::Plain,
                        doc: doc.into(),
                    },
                    default: Some(default),
                    aliases: &[],
                }
            };
        let balance = [Some(-1.0), Some(1.0)];
        let positive = [Some(0.0), None];
        let bounded = [Some(0.0), Some(f64::from(ColorGrading::MOST))];
        let base = ColorGrading::IDENTITY;
        let doc = "How the view's light is graded before a game's canvas and before it's \
                   tonemapped: white balanced, its contrast raised or lowered round mid gray, \
                   through ASC CDL's slope, offset and power, and saturated, in that order.";
        types.add::<Self>("ColorGrading".into(), doc.into(), |_| {
            let fields = vec![
                field(
                    "temperature",
                    Type::F32,
                    balance,
                    base.temperature.to_value(),
                    "The white balance's temperature, from -1, cooler, bluer, to 1, warmer, more \
                     amber: balanced from daylight's white of 4,000 K at -1, about 17,400 K at 1.",
                ),
                field(
                    "tint",
                    Type::F32,
                    balance,
                    base.tint.to_value(),
                    "The white balance's tint, from -1, greener, to 1, more magenta.",
                ),
                field(
                    "contrast",
                    Type::F32,
                    bounded,
                    base.contrast.to_value(),
                    "What each channel's light is raised to round mid gray, 0.18, which stays as \
                     it is, up to 4: above 1, more contrast; below, less.",
                ),
                field(
                    "saturation",
                    Type::F32,
                    positive,
                    base.saturation.to_value(),
                    "How far each color is from gray, as ASC CDL's saturation weighs it: 0 makes \
                     the view gray, and above 1 more colorful.",
                ),
                field(
                    "slope",
                    Type::Vec3,
                    bounded,
                    base.slope.to_value(),
                    "ASC CDL's slope: what each channel's light is multiplied by, up to 4.",
                ),
                field(
                    "offset",
                    Type::Vec3,
                    [None, None],
                    base.offset.to_value(),
                    "ASC CDL's offset: what's added to each channel's light after its slope.",
                ),
                field(
                    "power",
                    Type::Vec3,
                    bounded,
                    base.power.to_value(),
                    "ASC CDL's power: what each channel's light is raised to after its offset, \
                     round 1, which stays as it is, up to 4.",
                ),
            ];
            Ok(Shape::Struct {
                fields,
                tuple: false,
            })
        })
    }

    fn to_value(&self) -> Value {
        let ColorGrading {
            temperature,
            tint,
            contrast,
            saturation,
            slope,
            offset,
            power,
        } = self;
        Value::Struct(vec![
            ("temperature".into(), temperature.to_value()),
            ("tint".into(), tint.to_value()),
            ("contrast".into(), contrast.to_value()),
            ("saturation".into(), saturation.to_value()),
            ("slope".into(), slope.to_value()),
            ("offset".into(), offset.to_value()),
            ("power".into(), power.to_value()),
        ])
    }

    fn from_value(value: &Value) -> Result<Self> {
        ColorGrading::IDENTITY.with_value(value)
    }

    fn with_value(&self, value: &Value) -> Result<Self> {
        let ColorGrading {
            temperature,
            tint,
            contrast,
            saturation,
            slope,
            offset,
            power,
        } = self;
        let [
            new_temperature,
            new_tint,
            new_contrast,
            new_saturation,
            new_slope,
            new_offset,
            new_power,
        ] = reflect::fields(value, COLOR_GRADING_FIELDS)?;
        let at = |name| move |error: Error| reflect::within(error, name);
        Ok(ColorGrading {
            temperature: (temperature.with_value(new_temperature)).map_err(at("temperature"))?,
            tint: tint.with_value(new_tint).map_err(at("tint"))?,
            contrast: contrast.with_value(new_contrast).map_err(at("contrast"))?,
            saturation: (saturation.with_value(new_saturation)).map_err(at("saturation"))?,
            slope: slope.with_value(new_slope).map_err(at("slope"))?,
            offset: offset.with_value(new_offset).map_err(at("offset"))?,
            power: power.with_value(new_power).map_err(at("power"))?,
        })
    }

    fn set_value(&mut self, value: &Value) -> Result<()> {
        *self = self.with_value(value)?;
        Ok(())
    }

    fn part(&self, index: u32) -> Option<&dyn Reflect> {
        let ColorGrading {
            temperature,
            tint,
            contrast,
            saturation,
            slope,
            offset,
            power,
        } = self;
        match index {
            0 => Some(temperature),
            1 => Some(tint),
            2 => Some(contrast),
            3 => Some(saturation),
            4 => Some(slope),
            5 => Some(offset),
            6 => Some(power),
            _ => None,
        }
    }

    fn part_mut(&mut self, index: u32) -> Option<&mut dyn Reflect> {
        let ColorGrading {
            temperature,
            tint,
            contrast,
            saturation,
            slope,
            offset,
            power,
        } = self;
        match index {
            0 => Some(temperature),
            1 => Some(tint),
            2 => Some(contrast),
            3 => Some(saturation),
            4 => Some(slope),
            5 => Some(offset),
            6 => Some(power),
            _ => None,
        }
    }

    fn digest(&self, to: &mut Digest<'_>) {
        let ColorGrading {
            temperature,
            tint,
            contrast,
            saturation,
            slope,
            offset,
            power,
        } = self;
        temperature.digest(to);
        tint.digest(to);
        contrast.digest(to);
        saturation.digest(to);
        slope.digest(to);
        offset.digest(to);
        power.digest(to);
    }

    fn entities_mut(&mut self, _: &mut dyn FnMut(&mut Entity)) {}

    fn placeholder() -> Result<Self> {
        Ok(ColorGrading::IDENTITY)
    }

    fn clone_reflected(&self) -> Result<Self> {
        Ok(*self)
    }

    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
        *self = *reflect::downcast_ref::<Self>(source)?;
        Ok(())
    }
}

const COLOR_GRADING_FIELDS: [&str; 7] = [
    "temperature",
    "tint",
    "contrast",
    "saturation",
    "slope",
    "offset",
    "power",
];

/// Taken apart whole, like a circle. Defaults are XeGTAO's, which are the default's.
///
/// Neither field goes below 0, which darkens nothing.
impl Reflect for AmbientOcclusion {
    fn describe(types: &mut Types) -> Result<Type> {
        let field = |name: &'static str, default: f32, doc: &'static str| Field {
            name: name.into(),
            ty: Type::F32,
            meta: Meta {
                min: Some(Bound::Float(0.0)),
                doc: doc.into(),
                ..Meta::default()
            },
            default: Some(default.to_value()),
            aliases: &[],
        };
        let base = AmbientOcclusion::default();
        let doc = "How what's near each point the view shows darkens the light that reaches it \
                   from all around, the sky's, as XeGTAO's ground-truth ambient occlusion finds it \
                   from the view's depth.";
        types.add::<Self>("AmbientOcclusion".into(), doc.into(), |_| {
            let fields = vec![
                field(
                    "radius",
                    base.radius,
                    "How far from a point what darkens it reaches, in the world's units.",
                ),
                field(
                    "strength",
                    base.strength,
                    "How much it darkens: 1 as what's near does, more for darker, 0 for nothing.",
                ),
            ];
            Ok(Shape::Struct {
                fields,
                tuple: false,
            })
        })
    }

    fn to_value(&self) -> Value {
        let AmbientOcclusion { radius, strength } = self;
        Value::Struct(vec![
            ("radius".into(), radius.to_value()),
            ("strength".into(), strength.to_value()),
        ])
    }

    fn from_value(value: &Value) -> Result<Self> {
        Self::default().with_value(value)
    }

    fn with_value(&self, value: &Value) -> Result<Self> {
        let AmbientOcclusion { radius, strength } = self;
        let [new_radius, new_strength] = reflect::fields(value, AMBIENT_OCCLUSION_FIELDS)?;
        let at = |name| move |error: Error| reflect::within(error, name);
        Ok(AmbientOcclusion {
            radius: radius.with_value(new_radius).map_err(at("radius"))?,
            strength: (strength.with_value(new_strength)).map_err(at("strength"))?,
        })
    }

    fn set_value(&mut self, value: &Value) -> Result<()> {
        *self = self.with_value(value)?;
        Ok(())
    }

    fn part(&self, index: u32) -> Option<&dyn Reflect> {
        let AmbientOcclusion { radius, strength } = self;
        match index {
            0 => Some(radius),
            1 => Some(strength),
            _ => None,
        }
    }

    fn part_mut(&mut self, index: u32) -> Option<&mut dyn Reflect> {
        let AmbientOcclusion { radius, strength } = self;
        match index {
            0 => Some(radius),
            1 => Some(strength),
            _ => None,
        }
    }

    fn digest(&self, to: &mut Digest<'_>) {
        let AmbientOcclusion { radius, strength } = self;
        radius.digest(to);
        strength.digest(to);
    }

    fn entities_mut(&mut self, _: &mut dyn FnMut(&mut Entity)) {}

    fn placeholder() -> Result<Self> {
        Ok(Self::default())
    }

    fn clone_reflected(&self) -> Result<Self> {
        Ok(*self)
    }

    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
        *self = *reflect::downcast_ref::<Self>(source)?;
        Ok(())
    }
}

const AMBIENT_OCCLUSION_FIELDS: [&str; 2] = ["radius", "strength"];

/// Taken apart whole, like ambient occlusion. The default is the renderer's.
///
/// Its spacing doesn't go below 0, which lights nothing.
impl Reflect for BounceLight {
    fn describe(types: &mut Types) -> Result<Type> {
        let doc = "Light bounced off models into shade, from probes round what the view shows \
                   nearest that trace the world's models, and the sky's light kept off what they \
                   cover.";
        types.add::<Self>("BounceLight".into(), doc.into(), |_| {
            let fields = vec![Field {
                name: "spacing".into(),
                ty: Type::F32,
                meta: Meta {
                    min: Some(Bound::Float(0.0)),
                    doc: "The world's units between neighboring probes nearest what the view \
                          shows: light varies no faster than this. Each farther cascade doubles \
                          it, and where the view looks far, all grow by octaves."
                        .into(),
                    ..Meta::default()
                },
                default: Some(BounceLight::default().spacing.to_value()),
                aliases: &[],
            }];
            Ok(Shape::Struct {
                fields,
                tuple: false,
            })
        })
    }

    fn to_value(&self) -> Value {
        let BounceLight { spacing } = self;
        Value::Struct(vec![("spacing".into(), spacing.to_value())])
    }

    fn from_value(value: &Value) -> Result<Self> {
        Self::default().with_value(value)
    }

    fn with_value(&self, value: &Value) -> Result<Self> {
        let BounceLight { spacing } = self;
        let [new_spacing] = reflect::fields(value, ["spacing"])?;
        let at = |name| move |error: Error| reflect::within(error, name);
        Ok(BounceLight {
            spacing: (spacing.with_value(new_spacing)).map_err(at("spacing"))?,
        })
    }

    fn set_value(&mut self, value: &Value) -> Result<()> {
        *self = self.with_value(value)?;
        Ok(())
    }

    fn part(&self, index: u32) -> Option<&dyn Reflect> {
        let BounceLight { spacing } = self;
        (index == 0).then_some(spacing as &dyn Reflect)
    }

    fn part_mut(&mut self, index: u32) -> Option<&mut dyn Reflect> {
        let BounceLight { spacing } = self;
        (index == 0).then_some(spacing as &mut dyn Reflect)
    }

    fn digest(&self, to: &mut Digest<'_>) {
        let BounceLight { spacing } = self;
        spacing.digest(to);
    }

    fn entities_mut(&mut self, _: &mut dyn FnMut(&mut Entity)) {}

    fn placeholder() -> Result<Self> {
        Ok(Self::default())
    }

    fn clone_reflected(&self) -> Result<Self> {
        Ok(*self)
    }

    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
        *self = *reflect::downcast_ref::<Self>(source)?;
        Ok(())
    }
}

/// Taken apart whole, like ambient occlusion. Defaults are the default reflections'.
///
/// Each float field is at least 0, and `max_roughness` is at most 1.
impl Reflect for Reflections {
    fn describe(types: &mut Types) -> Result<Type> {
        let field =
            |name: &'static str, most: Option<f64>, default: f32, doc: &'static str| Field {
                name: name.into(),
                ty: Type::F32,
                meta: Meta {
                    min: Some(Bound::Float(0.0)),
                    max: most.map(Bound::Float),
                    doc: doc.into(),
                    ..Meta::default()
                },
                default: Some(default.to_value()),
                aliases: &[],
            };
        let base = Reflections::default();
        let doc = "How what's opaque reflects what the view shows: each point seen in its mirror, \
                   by a ray traced through the view's depth, or through the scene when ray-traced, \
                   in place of the sky's specular light where it finds something, blurred as the \
                   point's roughness spreads it.";
        types.add::<Self>("Reflections".into(), doc.into(), |_| {
            let fields = vec![
                field(
                    "distance",
                    None,
                    base.distance,
                    "How far a ray reaches through the view, in the world's units, fading over its \
                     last quarter. Rays traced through the scene reach any distance.",
                ),
                field(
                    "thickness",
                    None,
                    base.thickness,
                    "How far behind what the view shows a ray may pass and still find it, in the \
                     world's units, where no back face bounds it: how thick open and double-sided \
                     meshes are taken to be. One-sided meshes are as thick as their back faces \
                     show.",
                ),
                field(
                    "max_roughness",
                    Some(1.0),
                    base.max_roughness,
                    "The roughness past which a surface takes the sky's specular light alone, \
                     fading over its last quarter.",
                ),
                Field {
                    name: "ray_traced".into(),
                    ty: Type::Bool,
                    meta: Meta {
                        doc:
                            "Whether rays trace the scene's geometry instead of the view's depth, \
                              reflecting off-screen surfaces too."
                                .into(),
                        ..Meta::default()
                    },
                    default: Some(base.ray_traced.to_value()),
                    aliases: &[],
                },
            ];
            Ok(Shape::Struct {
                fields,
                tuple: false,
            })
        })
    }

    fn to_value(&self) -> Value {
        let parts = REFLECTIONS_FIELDS.into_iter().zip(reflections_parts(self));
        Value::Struct(
            parts
                .map(|(name, part)| (name.into(), part.to_value()))
                .collect(),
        )
    }

    fn from_value(value: &Value) -> Result<Self> {
        Self::default().with_value(value)
    }

    fn with_value(&self, value: &Value) -> Result<Self> {
        let given = reflect::fields(value, REFLECTIONS_FIELDS)?;
        let mut reflections = *self;
        for (i, (name, given)) in (0..).zip(REFLECTIONS_FIELDS.into_iter().zip(given)) {
            let part = reflections.part_mut(i).expect("a part for each field");
            (part.set_value(given)).map_err(|error| reflect::within(error, name))?;
        }
        Ok(reflections)
    }

    fn set_value(&mut self, value: &Value) -> Result<()> {
        *self = self.with_value(value)?;
        Ok(())
    }

    fn part(&self, index: u32) -> Option<&dyn Reflect> {
        reflections_parts(self).into_iter().nth(index as usize)
    }

    fn part_mut(&mut self, index: u32) -> Option<&mut dyn Reflect> {
        let Reflections {
            distance,
            thickness,
            max_roughness,
            ray_traced,
        } = self;
        let parts: [&mut dyn Reflect; 4] = [distance, thickness, max_roughness, ray_traced];
        parts.into_iter().nth(index as usize)
    }

    fn digest(&self, to: &mut Digest<'_>) {
        let Reflections {
            distance,
            thickness,
            max_roughness,
            ray_traced,
        } = self;
        distance.digest(to);
        thickness.digest(to);
        max_roughness.digest(to);
        // Hashed only when set, after its index, as a derived `hashed_when_set` field is:
        // screen-space reflections hash as before `ray_traced` was added.
        if *ray_traced {
            3u32.digest(to);
            ray_traced.digest(to);
        }
    }

    fn entities_mut(&mut self, _: &mut dyn FnMut(&mut Entity)) {}

    fn placeholder() -> Result<Self> {
        Ok(Self::default())
    }

    fn clone_reflected(&self) -> Result<Self> {
        Ok(*self)
    }

    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
        *self = *reflect::downcast_ref::<Self>(source)?;
        Ok(())
    }
}

const REFLECTIONS_FIELDS: [&str; 4] = ["distance", "thickness", "max_roughness", "ray_traced"];

/// `reflections`' fields in [`REFLECTIONS_FIELDS`]' order, taken apart whole, so a field
/// `gg-renderer` adds fails to compile here until described.
fn reflections_parts(reflections: &Reflections) -> [&dyn Reflect; 4] {
    let Reflections {
        distance,
        thickness,
        max_roughness,
        ray_traced,
    } = reflections;
    [distance, thickness, max_roughness, ray_traced]
}

/// A snapshot keeps the mesh's and shader's indices, whether it's batched ([`MeshDraw::batch`]),
/// whether it culls, and the parameters' bytes in hex.
///
/// An example is `1 2 true false x0a0b`. A restart checks the snapshot's `asset` lines before
/// reusing indices. A local restart can also remap game draws by name and type.
/// Text from a peer, a server or a file can name anything. So the engine
/// draws a world's draw only through a game's or a model shader, with parts that fit what the run
/// holds ([`MeshDraw::check`]). Any other draws nothing, and the first is warned of
/// (`renderer.bad_draw`), except one whose shader or mesh was removed. A layer that pushes a
/// world's draw into its own draws skips that check, and must make it itself.
impl Component for MeshDraw {
    fn save_opaque(&self) -> Option<String> {
        let (mesh, shader, batched, culls, params) = self.parts();
        let mut text = format!("{mesh} {shader} {batched} {culls} x");
        for byte in params {
            write!(text, "{byte:02x}").expect("a string takes any text");
        }
        Some(text)
    }

    fn load_opaque(text: &str) -> Result<Self> {
        let bad = || {
            let message = format!("`{text}` isn't a mesh draw's parts");
            Error::new(codes::SNAPSHOT_OPAQUE, message)
        };
        // Five parts, taken in place: text of more parts makes nothing of them.
        let mut parts = text.split(' ');
        let (Some(mesh), Some(shader), Some(batched), Some(culls), Some(params), None) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return Err(bad());
        };
        let hex = params.strip_prefix('x').filter(|hex| hex.len() % 2 == 0);
        let hex = hex.ok_or_else(bad)?;
        let bytes: Option<Vec<u8>> = (0..hex.len() / 2)
            .map(|at| u8::from_str_radix(hex.get(at * 2..at * 2 + 2)?, 16).ok())
            .collect();
        MeshDraw::from_parts(
            mesh.parse().map_err(|_| bad())?,
            shader.parse().map_err(|_| bad())?,
            batched.parse().map_err(|_| bad())?,
            culls.parse().map_err(|_| bad())?,
            &bytes.ok_or_else(bad)?,
        )
        .ok_or_else(bad)
    }
}

impl Writable for MeshDraw {}

/// Opaque, because the mesh and shader are `gg-renderer`'s private indices. No value may make them.
impl Reflect for MeshDraw {
    fn describe(types: &mut Types) -> Result<Type> {
        let doc = "A mesh drawn with a shader and its parameters, which code sets.";
        types.add::<Self>("MeshDraw".into(), doc.into(), |_| Ok(Shape::Opaque))
    }

    fn to_value(&self) -> Value {
        Value::Opaque
    }

    fn from_value(value: &Value) -> Result<Self> {
        reflect::make_opaque(value)
    }

    fn with_value(&self, value: &Value) -> Result<Self> {
        reflect::keep(self, value)
    }

    fn set_value(&mut self, value: &Value) -> Result<()> {
        *self = self.with_value(value)?;
        Ok(())
    }

    fn part(&self, _: u32) -> Option<&dyn Reflect> {
        None
    }

    fn part_mut(&mut self, _: u32) -> Option<&mut dyn Reflect> {
        None
    }

    fn digest(&self, _: &mut Digest<'_>) {}

    fn entities_mut(&mut self, _: &mut dyn FnMut(&mut Entity)) {}

    fn placeholder() -> Result<Self> {
        reflect::make_opaque(&Value::Opaque)
    }

    fn clone_reflected(&self) -> Result<Self> {
        Ok(*self)
    }

    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
        self.clone_from(reflect::downcast_ref::<Self>(source)?);
        Ok(())
    }
}

/// An enum of `Orthographic { height, near, far }` and `Perspective { fov, near }`.
///
/// The field of view is in degrees. A projection is set whole. It refuses a projection that can't
/// project (`camera.bad_projection`), so scenes, operations and the Inspector can't panic the
/// render thread. Defaults are Hazel's scene camera's: 10 units high, 1 behind to 1 in front; 45°,
/// from 0.01.
impl Reflect for Projection {
    fn describe(types: &mut Types) -> Result<Type> {
        let field = |name: &'static str, show, default: f32, doc: &'static str| Field {
            name: name.into(),
            ty: Type::F32,
            meta: Meta {
                show,
                doc: doc.into(),
                ..Meta::default()
            },
            default: Some(default.to_value()),
            aliases: &[],
        };
        let variants = vec![
            reflect::Variant {
                name: "Orthographic".into(),
                fields: vec![
                    field(
                        "height",
                        Show::Plain,
                        10.0,
                        "How much of the world the view spans from bottom to top: more than 0.",
                    ),
                    field(
                        "near",
                        Show::Plain,
                        -1.0,
                        "Where what it shows starts, in front of it; behind it, if negative.",
                    ),
                    field(
                        "far",
                        Show::Plain,
                        1.0,
                        "Where what it shows ends, in front of it, other than its near.",
                    ),
                ],
                tuple: false,
            },
            reflect::Variant {
                name: "Perspective".into(),
                fields: vec![
                    field(
                        "fov",
                        Show::Degrees,
                        FRAC_PI_4,
                        "How much the view spans from bottom to top: more than 0° and less than \
                         180°.",
                    ),
                    field(
                        "near",
                        Show::Plain,
                        0.01,
                        "How far in front of it what it shows starts, more than 0; it shows all \
                         beyond, however far.",
                    ),
                ],
                tuple: false,
            },
        ];
        let doc = "How a camera projects what's in front of it onto the view: without perspective, \
                   as 2D games draw, or with it, as 3D games do.";
        types.add::<Self>("Projection".into(), doc.into(), |_| {
            Ok(Shape::Enum(variants))
        })
    }

    fn to_value(&self) -> Value {
        match *self {
            Projection::Orthographic { height, near, far } => Value::Variant(
                "Orthographic".into(),
                vec![
                    ("height".into(), height.to_value()),
                    ("near".into(), near.to_value()),
                    ("far".into(), far.to_value()),
                ],
            ),
            Projection::Perspective { fov, near } => Value::Variant(
                "Perspective".into(),
                vec![
                    ("fov".into(), fov.to_value()),
                    ("near".into(), near.to_value()),
                ],
            ),
        }
    }

    fn from_value(value: &Value) -> Result<Self> {
        let (name, given) = reflect::variant(value)?;
        let number = |value: &Value, name: &str| {
            f32::from_value(value).map_err(|error| reflect::within(error, name))
        };
        let projection = match name {
            "Orthographic" => {
                let [height, near, far] = reflect::pick(given, ["height", "near", "far"])?;
                Projection::Orthographic {
                    height: number(height, "height")?,
                    near: number(near, "near")?,
                    far: number(far, "far")?,
                }
            }
            "Perspective" => {
                let [fov, near] = reflect::pick(given, ["fov", "near"])?;
                Projection::Perspective {
                    fov: number(fov, "fov")?,
                    near: number(near, "near")?,
                }
            }
            _ => return Err(reflect::no_variant(name, &["Orthographic", "Perspective"])),
        };
        check_projection(&projection)?;
        Ok(projection)
    }

    fn with_value(&self, value: &Value) -> Result<Self> {
        Self::from_value(value)
    }

    fn set_value(&mut self, value: &Value) -> Result<()> {
        *self = self.with_value(value)?;
        Ok(())
    }

    fn part(&self, _: u32) -> Option<&dyn Reflect> {
        None
    }

    fn part_mut(&mut self, _: u32) -> Option<&mut dyn Reflect> {
        None
    }

    fn variant_name(&self) -> Option<&'static str> {
        match self {
            Projection::Orthographic { .. } => Some("Orthographic"),
            Projection::Perspective { .. } => Some("Perspective"),
        }
    }

    /// By its variant's index, then its fields.
    fn digest(&self, to: &mut Digest<'_>) {
        match *self {
            Projection::Orthographic { height, near, far } => {
                0u32.digest(to);
                for field in [height, near, far] {
                    field.digest(to);
                }
            }
            Projection::Perspective { fov, near } => {
                1u32.digest(to);
                for field in [fov, near] {
                    field.digest(to);
                }
            }
        }
    }

    fn entities_mut(&mut self, _: &mut dyn FnMut(&mut Entity)) {}

    fn placeholder() -> Result<Self> {
        Ok(Projection::Orthographic {
            height: 10.0,
            near: -1.0,
            far: 1.0,
        })
    }

    fn clone_reflected(&self) -> Result<Self> {
        Ok(*self)
    }

    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
        *self = *reflect::downcast_ref::<Self>(source)?;
        Ok(())
    }

    fn set_variant(&mut self, index: usize) -> Result<()> {
        match index {
            0 => {
                if !matches!(self, Projection::Orthographic { .. }) {
                    *self = Projection::Orthographic {
                        height: 10.0,
                        near: -1.0,
                        far: 1.0,
                    };
                }
                Ok(())
            }
            1 => {
                if !matches!(self, Projection::Perspective { .. }) {
                    *self = Projection::Perspective {
                        fov: FRAC_PI_4,
                        near: 0.01,
                    };
                }
                Ok(())
            }
            _ => Err(reflect::no_variant(
                &index.to_string(),
                &["Orthographic", "Perspective"],
            )),
        }
    }

    fn variant_part_mut(&mut self, index: u32) -> Option<&mut dyn Reflect> {
        match self {
            Projection::Orthographic { height, near, far } => match index {
                0 => Some(height),
                1 => Some(near),
                2 => Some(far),
                _ => None,
            },
            Projection::Perspective { fov, near } => match index {
                0 => Some(fov),
                1 => Some(near),
                _ => None,
            },
        }
    }

    fn validate(&self) -> Result<()> {
        check_projection(self)
    }
}

fn check_projection(projection: &Projection) -> Result<()> {
    if projection.projects() {
        return Ok(());
    }
    let needs = match projection {
        Projection::Orthographic { .. } => {
            "a camera sees a positive height of the world, between a near and a far that \
             differ"
        }
        Projection::Perspective { .. } => {
            "a camera with perspective sees more than nothing and less than a half turn \
             from bottom to top, from a near plane in front of it"
        }
    };
    Err(Error::new(
        codes::CAMERA_BAD_PROJECTION,
        format!("{needs}; got {projection:?}"),
    ))
}

/// An emitter shape's variant names, in the order its description lists them.
const EMITTER_SHAPES: [&str; 4] = ["Point", "Sphere", "Box", "Cone"];

/// An enum of `Point`, `Sphere { radius }`, `Box { half_extents }` and `Cone { angle, radius }`.
///
/// It reads as `#[derive(Reflect)]` would: the cone's angle shows in degrees, and a variant is set
/// whole. A match names each shape, so a shape `gg-renderer` adds fails to compile here until
/// described.
impl Reflect for EmitterShape {
    fn describe(types: &mut Types) -> Result<Type> {
        let field = |name: &'static str, ty, show| Field {
            name: name.into(),
            ty,
            meta: Meta {
                show,
                ..Meta::default()
            },
            default: None,
            aliases: &[],
        };
        let fields = [
            vec![],
            vec![field("radius", Type::F32, Show::Plain)],
            vec![field("half_extents", Type::Vec3, Show::Plain)],
            vec![
                field("angle", Type::F32, Show::Degrees),
                field("radius", Type::F32, Show::Plain),
            ],
        ];
        let variants = (EMITTER_SHAPES.into_iter().zip(fields))
            .map(|(name, fields)| reflect::Variant {
                name: name.into(),
                fields,
                tuple: false,
            })
            .collect();
        let doc = "Where an emitter's particles are born, and which way they go.\n\nThe shape is in \
                   its entity's space, so it turns and scales with the entity. Without a \
                   rotation, particles go up, along +Y, like a fountain or fire.";
        types.add::<Self>("EmitterShape".into(), doc.into(), |_| {
            Ok(Shape::Enum(variants))
        })
    }

    fn to_value(&self) -> Value {
        let (name, fields) = match *self {
            EmitterShape::Point => ("Point", Vec::new()),
            EmitterShape::Sphere { radius } => {
                ("Sphere", vec![("radius".into(), radius.to_value())])
            }
            EmitterShape::Box { half_extents } => (
                "Box",
                vec![("half_extents".into(), half_extents.to_value())],
            ),
            EmitterShape::Cone { angle, radius } => (
                "Cone",
                vec![
                    ("angle".into(), angle.to_value()),
                    ("radius".into(), radius.to_value()),
                ],
            ),
        };
        Value::Variant(name.into(), fields)
    }

    fn from_value(value: &Value) -> Result<Self> {
        let number = |value: &Value, name: &str| {
            f32::from_value(value).map_err(|error| reflect::within(error, name))
        };
        let (name, given) = reflect::variant(value)?;
        match name {
            "Point" => {
                reflect::pick(given, [])?;
                Ok(EmitterShape::Point)
            }
            "Sphere" => {
                let [radius] = reflect::pick(given, ["radius"])?;
                let radius = number(radius, "radius")?;
                Ok(EmitterShape::Sphere { radius })
            }
            "Box" => {
                let [half_extents] = reflect::pick(given, ["half_extents"])?;
                let half_extents = Vec3::from_value(half_extents)
                    .map_err(|error| reflect::within(error, "half_extents"))?;
                Ok(EmitterShape::Box { half_extents })
            }
            "Cone" => {
                let [angle, radius] = reflect::pick(given, ["angle", "radius"])?;
                let (angle, radius) = (number(angle, "angle")?, number(radius, "radius")?);
                Ok(EmitterShape::Cone { angle, radius })
            }
            _ => Err(reflect::no_variant(name, &EMITTER_SHAPES)),
        }
    }

    /// Each field is a number or a vector, which a value sets whole, so it makes a new shape.
    fn with_value(&self, value: &Value) -> Result<Self> {
        Self::from_value(value)
    }

    fn set_value(&mut self, value: &Value) -> Result<()> {
        *self = self.with_value(value)?;
        Ok(())
    }

    fn part(&self, _: u32) -> Option<&dyn Reflect> {
        None
    }

    fn part_mut(&mut self, _: u32) -> Option<&mut dyn Reflect> {
        None
    }

    fn variant_name(&self) -> Option<&'static str> {
        match self {
            EmitterShape::Point => Some("Point"),
            EmitterShape::Sphere { .. } => Some("Sphere"),
            EmitterShape::Box { .. } => Some("Box"),
            EmitterShape::Cone { .. } => Some("Cone"),
        }
    }

    /// Digests its variant's index in its description, then its fields in order.
    fn digest(&self, to: &mut Digest<'_>) {
        match *self {
            EmitterShape::Point => 0u32.digest(to),
            EmitterShape::Sphere { radius } => {
                1u32.digest(to);
                radius.digest(to);
            }
            EmitterShape::Box { half_extents } => {
                2u32.digest(to);
                half_extents.digest(to);
            }
            EmitterShape::Cone { angle, radius } => {
                3u32.digest(to);
                angle.digest(to);
                radius.digest(to);
            }
        }
    }

    fn entities_mut(&mut self, _: &mut dyn FnMut(&mut Entity)) {}

    fn placeholder() -> Result<Self> {
        Ok(EmitterShape::Point)
    }

    fn clone_reflected(&self) -> Result<Self> {
        Ok(*self)
    }

    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
        *self = *reflect::downcast_ref::<Self>(source)?;
        Ok(())
    }

    fn set_variant(&mut self, index: usize) -> Result<()> {
        match index {
            0 => {
                *self = EmitterShape::Point;
                Ok(())
            }
            1 => {
                if !matches!(self, EmitterShape::Sphere { .. }) {
                    *self = EmitterShape::Sphere { radius: 0.0 };
                }
                Ok(())
            }
            2 => {
                if !matches!(self, EmitterShape::Box { .. }) {
                    *self = EmitterShape::Box {
                        half_extents: Vec3::ZERO,
                    };
                }
                Ok(())
            }
            3 => {
                if !matches!(self, EmitterShape::Cone { .. }) {
                    *self = EmitterShape::Cone {
                        angle: 0.0,
                        radius: 0.0,
                    };
                }
                Ok(())
            }
            _ => Err(reflect::no_variant(&index.to_string(), &EMITTER_SHAPES)),
        }
    }

    fn variant_part_mut(&mut self, index: u32) -> Option<&mut dyn Reflect> {
        match self {
            EmitterShape::Point => None,
            EmitterShape::Sphere { radius } => (index == 0).then_some(radius),
            EmitterShape::Box { half_extents } => (index == 0).then_some(half_extents),
            EmitterShape::Cone { angle, radius } => match index {
                0 => Some(angle),
                1 => Some(radius),
                _ => None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use gg_renderer::MeshDraw;

    use crate::Component;

    /// A mesh draw's state of many parts is refused without making anything of them, so text from
    /// another run takes about its own size to refuse.
    #[test]
    fn a_draw_s_state_of_many_parts_is_refused_in_place() {
        let spaces = " ".repeat(4 << 20);
        let (allocated, read) = crate::allocations::bytes(|| MeshDraw::load_opaque(&spaces));
        let error = read.expect_err("refused");
        assert_eq!(error.code(), "snapshot.opaque", "{error}");
        // The refusal quotes the text, in a message that grows as it's written and is kept. Its
        // parts as a list would take 16 bytes for each space, and more as the list grew.
        assert!(allocated < 4 * spaces.len() as u64, "{allocated} bytes");
    }
}
