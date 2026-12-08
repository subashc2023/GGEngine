//! A world's hierarchy as drawing places it.

use gg_core::math::{DVec3, Quat, Vec3};
use gg_renderer::{Draws, Shaders, Sprite, Textures};

use crate::draw::{self, Scratch};
use crate::ecs::GlobalTransform;
use crate::font::Fonts;
use crate::interpolation::{DrawnTransforms, Past};
use crate::placed::Placements;
use crate::transform::from_origin;
use crate::{Component, Transform, World};

#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Mark(u32);

/// A still entity's global transform is where drawing draws it, bit for bit. The child is under
/// ancestors that turn and scale unevenly, one mirrored and one without a transform. A root's
/// global transform is its transform's. An entity without a transform is at its parent's
/// origin.
#[test]
fn a_global_transform_is_where_drawing_draws_an_entity() {
    let placed = |x: f32, turn: f32, scale: [f32; 3]| Transform {
        translation: Vec3::new(x, 0.25 * x, -0.5 * x).as_dvec3(),
        rotation: Quat::from_rotation_z(turn) * Quat::from_rotation_x(0.5 * turn),
        scale: Vec3::from(scale),
    };
    let mut world = World::default();
    let root_at = placed(1.5, 0.7, [2.0, 0.5, 1.5]);
    let root = world.spawn(root_at);
    let bare = world.spawn(Mark(0));
    let middle_at = placed(-0.75, -1.1, [0.5, 1.5, -1.0]);
    let middle = world.spawn(middle_at);
    let child_at = placed(0.3, 0.4, [1.0, 3.0, 1.0]);
    let child = world.spawn((child_at, Sprite::default()));
    for (child, parent) in [(bare, root), (middle, bare), (child, middle)] {
        world.set_parent(child, Some(parent)).expect("no cycle");
    }
    let global = world.global_transform(child).expect("alive");
    let mut draws = Draws::default();
    let past = Past::default();
    let shaders = &mut Shaders::default();
    draw::draw_world(
        &world,
        &past,
        &Placements::of(&world, &past, 1.0),
        (1.0, DVec3::ZERO),
        None,
        gg_core::math::Quat::IDENTITY,
        0,
        &mut draws,
        shaders,
        &mut Fonts::new(&mut Textures::default()),
        &mut Scratch::default(),
    );
    // The one sprite's transform. `Debug` shows it to the bit, a zero's sign too.
    let drawn = format!("{draws:?}");
    let matrix = format!(
        "transforms: [{:?}]",
        from_origin(global.matrix, DVec3::ZERO)
    );
    assert!(drawn.contains(&matrix), "{matrix} in {drawn}");
    let at = world.location(child).expect("alive");
    let placed = Placements::of(&world, &past, 1.0);
    let drawn_transforms =
        DrawnTransforms::new(&world, &past, &placed, 1.0, DVec3::ZERO).expect("transforms");
    let (position, rotation) =
        drawn_transforms.position_rotation(at.table as usize, at.row as usize);
    let bits = |floats: &[f64]| floats.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
    let origin = global.matrix.translation;
    assert_eq!(bits(&origin.to_array()), bits(&position.to_array()));
    assert_eq!(
        global.rotation.to_array().map(f32::to_bits),
        rotation.to_array().map(f32::to_bits)
    );
    let root_global = GlobalTransform {
        matrix: root_at.matrix(),
        rotation: root_at.rotation,
    };
    assert_eq!(world.global_transform(root).expect("alive"), root_global);
    let bare_global = world.global_transform(bare).expect("alive");
    assert_eq!(bare_global.matrix, root_at.matrix());
    assert!(bare_global.rotation.abs_diff_eq(root_at.rotation, 1e-6));
    world.despawn(root).expect("alive");
    let error = world.global_transform(child).expect_err("despawned");
    assert_eq!(error.code(), "ecs.no_entity");
}
