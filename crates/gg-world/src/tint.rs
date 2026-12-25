//! Tints and emission: the components that color what an entity and what it carries draw.

use gg_core::math::{Vec3, Vec4};
use gg_renderer::{MeshDraw, Shaders};

use crate::Component;

/// A color multiplying what an entity draws, linear RGBA, alpha included.
///
/// It multiplies the colors of the entity's [`Sprite`], [`Circle`] and `Text`, and the base color
/// of its model draws ([`MeshDraw::with_material`]'s). It tints everything the entity carries too:
/// its children, and a model root's nodes. Tints down the hierarchy multiply, like transforms. No
/// tint is white. Particles and other shaders' meshes ignore it. So a red cube, a hit's flash or a
/// team's color needs no asset of its own.
///
/// [`Sprite`]: gg_renderer::Sprite
/// [`Circle`]: gg_renderer::Circle
///
/// [`MeshDraw::with_material`]: gg_renderer::MeshDraw::with_material
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct Tint(#[reflect(color, default = Vec4::ONE)] pub Vec4);

impl Default for Tint {
    /// White, changing nothing.
    fn default() -> Self {
        Self(Vec4::ONE)
    }
}

/// Light an entity's models give off, linear RGB, added to their materials' emission.
///
/// It is light, as a material's is: 1 gives off the environment's
/// [`emission_luminance`](crate::Environment::emission_luminance), by default what shows white at
/// its `exposure`, and brighter ones bloom. It reaches everything the entity carries,
/// like a [`Tint`]: its children, and a model root's nodes. Emissives down the hierarchy add. None is
/// black. Only model draws ([`MeshDraw::with_material`]'s) take it, and unlit materials ignore it.
/// So a glowing pickup or target needs no asset of its own.
///
/// [`MeshDraw::with_material`]: gg_renderer::MeshDraw::with_material
#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
pub struct Emissive(#[reflect(color, min = 0.0)] pub Vec3);

/// What an entity's own [`Tint`] and [`Emissive`] and its ancestors' come to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shade {
    pub tint: Vec4,
    pub(crate) emissive: Vec3,
}

impl Shade {
    /// White and without emission, changing nothing.
    pub const NONE: Self = Self {
        tint: Vec4::ONE,
        emissive: Vec3::ZERO,
    };

    /// The shade of an entity with `tint` and `emissive` of its own, carried by one of shade `self`.
    pub fn under(self, tint: Option<&Tint>, emissive: Option<&Emissive>) -> Self {
        Self {
            tint: tint.map_or(self.tint, |tint| self.tint * tint.0),
            emissive: emissive.map_or(self.emissive, |emissive| self.emissive + emissive.0),
        }
    }

    /// `draw` tinted and emitting so, through `shaders`' model shaders. Another shader's draw stays
    /// as it is.
    pub fn on(self, draw: &MeshDraw, shaders: &Shaders) -> MeshDraw {
        let mut draw = *draw;
        if self.tint != Vec4::ONE {
            draw = draw.tinted(self.tint, shaders);
        }
        if self.emissive != Vec3::ZERO {
            draw = draw.emitting(self.emissive, shaders);
        }
        draw
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::World;
    use crate::reflect::{Reflect, Shape, Show};

    /// A tint added by name is white. Its one field shows as a color and sets like any component's.
    #[test]
    fn a_tint_is_white_shown_as_a_color_and_set_by_name() {
        let mut world = World::default();
        world.register::<Tint>().expect("described");
        let index = world.types().find("Tint").expect("described");
        let Shape::Struct { fields, tuple } = &world.types().info(index).shape else {
            panic!("a struct");
        };
        assert!(*tuple);
        assert_eq!(fields[0].meta.show, Show::Color);
        let entity = world.spawn(());
        world.add_default(entity, "Tint").expect("a default");
        assert_eq!(world.get::<Tint>(entity), Some(&Tint::default()));
        let red = Vec4::new(1.0, 0.0, 0.0, 0.5);
        let set = world.set_field(entity, "Tint", "0", &red.to_value());
        set.expect("a color");
        assert_eq!(world.get::<Tint>(entity), Some(&Tint(red)));
    }
}
