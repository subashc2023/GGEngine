//! Parallax's tests: what entities draw shifted by the view's movement.

use gg_core::math::{DVec3, Vec2, Vec3};
use gg_renderer::{Draws, Shaders, Sprite, Textures};

use crate::draw::parallax::shift as parallax_shift;
use crate::draw::{Scratch, draw_world};
use crate::font::Fonts;
use crate::interpolation::Past;
use crate::parallax::*;
use crate::placed::Placements;
use crate::{Transform, World};

/// What `world` draws, seen from `view`.
fn drawn(world: &World, view: Option<DVec3>) -> Draws {
    let mut draws = Draws::default();
    let past = Past::default();
    draw_world(
        world,
        &past,
        &Placements::of(world, &past, 1.0),
        (1.0, DVec3::ZERO),
        view,
        gg_core::math::Quat::IDENTITY,
        0,
        &mut draws,
        &mut Shaders::default(),
        &mut Fonts::new(&mut Textures::default()),
        &mut Scratch::default(),
    );
    draws
}

fn at(x: f64, y: f64, z: f64) -> Transform {
    Transform::from_translation(DVec3::new(x, y, z))
}

#[test]
fn a_layer_scrolls_by_its_share_of_the_views_movement() {
    let view = Vec3::new(10.0, 4.0, 0.0);
    let shift = |scroll: Vec2| {
        let parallax = Parallax {
            scroll,
            anchor: Vec2::new(2.0, 0.0),
            ..Parallax::default()
        };
        parallax_shift(&parallax, Vec3::new(5.0, -1.0, 0.5), view, DVec3::ZERO)
    };
    assert_eq!(shift(Vec2::ONE), Vec3::ZERO, "with the world");
    assert_eq!(shift(Vec2::ZERO), Vec3::new(8.0, 4.0, 0.0), "with the view");
    assert_eq!(shift(Vec2::new(0.5, 0.25)), Vec3::new(4.0, 3.0, 0.0));
    assert_eq!(shift(Vec2::new(1.5, 1.0)), Vec3::new(-4.0, 0.0, 0.0));
    let from_origin = |origin| {
        let parallax = Parallax {
            anchor: Vec2::new(2.0, 0.0),
            ..Parallax::default()
        };
        let origin = DVec3::new(origin, 0.0, 0.0);
        let at = |x: f64| (DVec3::new(x, 0.0, 0.0) - origin).as_vec3();
        parallax_shift(&parallax, at(5.0), at(10.0), origin)
    };
    assert_eq!(
        from_origin(64.0),
        from_origin(0.0),
        "the same from any origin"
    );
}

#[test]
fn a_repeating_layer_stays_within_half_a_repeat_of_the_view() {
    let parallax = Parallax {
        scroll: Vec2::splat(0.5),
        repeat: Vec2::new(8.0, 0.0),
        ..Parallax::default()
    };
    let shift = |view| parallax_shift(&parallax, Vec3::ZERO, view, DVec3::ZERO);
    let drawn_x = |x: f32| shift(Vec3::new(x, 20.0, 0.0)).x;
    assert_eq!(drawn_x(3.0), 1.5, "within half a repeat, as without one");
    assert_eq!(drawn_x(20.0), 18.0, "a repeat on");
    assert_eq!(drawn_x(-20.0), -18.0);
    for x in [-100.0, -7.0, 0.0, 5.0, 33.0, 1000.0] {
        assert!((drawn_x(x) - x).abs() <= 4.0, "{x}");
    }
    let up = shift(Vec3::new(0.0, 20.0, 0.0)).y;
    assert_eq!(up, 10.0, "an axis without a repeat doesn't wrap");
}

/// A layer, its child and a nested layer draw as a world without parallax whose transforms put
/// them where the shifts do. A plain sprite doesn't move, and nothing moves without a view.
#[test]
fn layers_draw_shifted_with_what_they_carry() {
    let sprite = Sprite::default();
    let mut world = World::seeded(1);
    let far = Parallax {
        scroll: Vec2::new(0.5, 0.25),
        anchor: Vec2::new(2.0, 0.0),
        ..Parallax::default()
    };
    let layer = world.spawn((at(2.0, 0.0, 0.1), sprite, far));
    let child = world.spawn((at(1.0, 0.0, 0.1), sprite));
    world.set_parent(child, Some(layer)).expect("alive");
    let sky = Parallax {
        scroll: Vec2::ZERO,
        anchor: Vec2::new(2.0, 2.0),
        ..Parallax::default()
    };
    let nested = world.spawn((at(0.0, 1.0, 0.3), sprite, sky));
    world.set_parent(nested, Some(layer)).expect("alive");
    world.spawn((at(0.0, 0.0, 0.3), sprite));

    // The layer and its child move by (4, 3). The nested sky, a unit under its anchor, stays a
    // unit under the view's center: at (10, 3).
    let mut moved = World::seeded(1);
    let layer = moved.spawn((at(6.0, 3.0, 0.1), sprite));
    let child = moved.spawn((at(1.0, 0.0, 0.1), sprite));
    moved.set_parent(child, Some(layer)).expect("alive");
    let nested = moved.spawn((at(4.0, 0.0, 0.3), sprite));
    moved.set_parent(nested, Some(layer)).expect("alive");
    moved.spawn((at(0.0, 0.0, 0.3), sprite));

    let view = Some(DVec3::new(10.0, 4.0, 7.0));
    assert_eq!(drawn(&world, view), drawn(&moved, None));
    let mut still = World::seeded(1);
    let layer = still.spawn((at(2.0, 0.0, 0.1), sprite));
    let child = still.spawn((at(1.0, 0.0, 0.1), sprite));
    still.set_parent(child, Some(layer)).expect("alive");
    let nested = still.spawn((at(0.0, 1.0, 0.3), sprite));
    still.set_parent(nested, Some(layer)).expect("alive");
    still.spawn((at(0.0, 0.0, 0.3), sprite));
    assert_eq!(drawn(&world, None), drawn(&still, None));
}
