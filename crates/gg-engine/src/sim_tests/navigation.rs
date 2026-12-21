//! Navigation's tests that need a context: the navmesh and paths as the world draws them.

use gg_core::math::{Quat, Vec3};
use gg_renderer::Viewport;

use crate::draw::navigation::outlines_of;
use crate::navigation::*;
use crate::render_thread::Extracted;
use crate::{BodyType, BoxCollider3D, Context, Entity, RigidBody3D, Transform, World};

/// A static box of `size` around `at`, turned by `rotation`.
fn solid(world: &mut World, at: Vec3, size: Vec3, rotation: Quat) -> Entity {
    let transform = Transform {
        translation: at.as_dvec3(),
        rotation,
        ..Transform::IDENTITY
    };
    let body = RigidBody3D {
        body_type: BodyType::Static,
        ..RigidBody3D::default()
    };
    let boxed = BoxCollider3D {
        size,
        ..BoxCollider3D::default()
    };
    world.spawn((transform, body, boxed))
}

/// A floor `size` across and deep, a unit thick, its top at y 0.
fn floor(world: &mut World, size: f32) -> Entity {
    let at = Vec3::new(0.0, -0.5, 0.0);
    solid(world, at, Vec3::new(size, 1.0, size), Quat::IDENTITY)
}

/// A volume of `size` around `at`, its agent half a unit in radius and its cells the defaults'.
fn volume(world: &mut World, at: Vec3, size: Vec3) -> Entity {
    let placed = Transform {
        translation: at.as_dvec3(),
        ..Transform::IDENTITY
    };
    let volume = NavMeshVolume {
        size,
        ..NavMeshVolume::default()
    };
    world.spawn((placed, volume))
}

/// An agent at `at` heading for `to`, moved only by navigation.
fn walker(world: &mut World, at: Vec3, to: Vec3) -> Entity {
    let placed = Transform {
        translation: at.as_dvec3(),
        ..Transform::IDENTITY
    };
    let agent = NavAgent {
        destination: Some(to),
        speed: 2.0,
        ..NavAgent::default()
    };
    world.spawn((placed, agent))
}

/// The navmesh's polygons and agents' paths draw while shown, not while hidden (as at first).
///
/// What draws is each polygon's outline, each agent's way through its corners left, and its
/// destination's mark.
#[test]
fn the_navmesh_and_paths_draw_while_shown() {
    let mut cx = Context::seeded(3);
    let world = cx.world_mut();
    floor(world, 10.0);
    solid(
        world,
        Vec3::new(0.0, 1.0, 0.0),
        Vec3::new(2.0, 2.0, 2.0),
        Quat::IDENTITY,
    );
    volume(world, Vec3::ZERO, Vec3::new(12.0, 4.0, 12.0));
    let agent = walker(world, Vec3::new(-3.0, 0.0, 0.0), Vec3::new(3.0, 0.0, 0.5));
    step_navigation(world);
    let (polygons, outlined) = outlines_of(world).expect("baked");
    let corners = world
        .get::<NavAgent>(agent)
        .expect("an agent")
        .corners
        .len();
    assert!(polygons > 1 && corners > 1, "{corners}");
    let viewport = Viewport {
        origin: [0, 0],
        size: [64, 64],
    };
    let mut frame = Extracted::default();
    let mut drawn = |cx: &mut Context| {
        cx.draw_world(1.0, 0.0, 0);
        cx.extract(&mut frame, viewport);
        frame.draws.len()
    };
    assert!(!cx.navmesh_shown(), "hidden at first");
    let hidden = drawn(&mut cx);
    cx.set_navmesh_shown(true);
    let shown = hidden + outlined + corners + 4;
    assert_eq!(drawn(&mut cx), shown);
    cx.world_mut()
        .get_mut::<NavAgent>(agent)
        .expect("an agent")
        .corner = 1;
    assert_eq!(drawn(&mut cx), shown - 1, "the first corner is behind it");
    cx.set_navmesh_shown(false);
    assert_eq!(drawn(&mut cx), hidden);
}
