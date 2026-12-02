//! What the Create menus make: an empty entity, or a preset of the components a light, a camera or
//! a body needs.

use super::commands::Command;
use super::inspected::Inspected;
use crate::math::DVec3;
use crate::reflect::{Ident, Reflect, Value};
use crate::{EntityId, Name, Transform};

/// An entity the Create menus make.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Preset {
    Empty,
    DirectionalLight,
    PointLight,
    SpotLight,
    Camera,
    Sprite,
    Text,
    ParticleEmitter,
    /// A rigid body with a box collider, which falls under gravity.
    Body,
}

impl Preset {
    /// The presets a Create submenu lists, in its order. Empty has an item of its own.
    pub(super) const MENU: [Self; 8] = [
        Self::DirectionalLight,
        Self::PointLight,
        Self::SpotLight,
        Self::Camera,
        Self::Sprite,
        Self::Text,
        Self::ParticleEmitter,
        Self::Body,
    ];

    /// What the menus call it, and what the entity it makes is named.
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Empty => "Empty Entity",
            Self::DirectionalLight => "Directional Light",
            Self::PointLight => "Point Light",
            Self::SpotLight => "Spot Light",
            Self::Camera => "Camera",
            Self::Sprite => "Sprite",
            Self::Text => "Text",
            Self::ParticleEmitter => "Particle Emitter",
            Self::Body => "Rigid Body with Box Collider",
        }
    }

    /// Its components besides a name and a transform, each a type's name and the variant its
    /// `kind` field takes, if not the default's.
    fn parts(self) -> &'static [(&'static str, Option<&'static str>)] {
        match self {
            Self::Empty => &[],
            Self::DirectionalLight => &[("Light", Some("Directional"))],
            Self::PointLight => &[("Light", Some("Point"))],
            Self::SpotLight => &[("Light", Some("Spot"))],
            Self::Camera => &[("Camera", None)],
            Self::Sprite => &[("Sprite", None)],
            Self::Text => &[("Text", None)],
            Self::ParticleEmitter => &[("ParticleEmitter", None)],
            Self::Body => &[("RigidBody3D", None), ("BoxCollider3D", None)],
        }
    }

    /// The command that creates it as the last of `parent`'s children, or as a root at `at`.
    ///
    /// Its components take their types' defaults in `world`. A child goes where its parent is.
    /// `Err` says why `world` can't make it, such as a game without a light's type.
    pub(super) fn create(
        self,
        world: &dyn Inspected,
        parent: Option<EntityId>,
        at: DVec3,
    ) -> Result<Command, String> {
        let translation = parent.map_or(at, |_| DVec3::ZERO);
        let transform = Transform {
            translation,
            ..Transform::IDENTITY
        };
        let mut components: Vec<(Ident, Value)> = vec![
            ("Name".into(), Name(self.name().to_owned()).to_value()),
            ("Transform".into(), transform.to_value()),
        ];
        for &(name, kind) in self.parts() {
            let mut value = world.default_of(name)?;
            if let (Some(kind), Value::Struct(fields)) = (kind, &mut value) {
                let field = fields.iter_mut().find(|(field, _)| field == "kind");
                let Some((_, field)) = field else {
                    return Err(format!("`{name}` has no `kind` field"));
                };
                *field = Value::Variant(kind.into(), Vec::new());
            }
            components.push((name.into(), value));
        }
        Ok(Command::Create { parent, components })
    }
}
