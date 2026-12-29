//! Physics' tests that need a context: colliders' outlines as the world draws, and mesh colliders
//! on a model read as glTF is.

use gg_core::math::{DVec3, Mat4, Quat, Vec3, Vec4};
use gg_renderer::{Circle, Draws, Line, Shaders, Sprite, Viewport};
#[cfg(feature = "dev")]
use gg_world::WorldInternal;

#[cfg(feature = "dev")]
use crate::ModelRoot;
use crate::draw::colliders::OUTLINE;
use crate::ecs::{Budget, Saved};
use crate::physics::*;
use crate::render_thread::Extracted;
use crate::{Context, Entity, Transform, World, WorldPhysics};

/// Steps `world`'s physics `ticks` times.
fn step(world: &mut World, ticks: u32) {
    for _ in 0..ticks {
        crate::step_physics(world);
    }
}

/// `entity`'s transform.
fn transform(world: &World, entity: Entity) -> Transform {
    *world.get::<Transform>(entity).expect("alive, with one")
}

/// A dynamic unit box at `at`, turned by `rotation`.
fn crate_at(world: &mut World, at: Vec3, rotation: Quat) -> Entity {
    let at = Transform {
        translation: at.as_dvec3(),
        rotation,
        ..Transform::IDENTITY
    };
    world.spawn((at, RigidBody3D::default(), BoxCollider3D::default()))
}

/// A character with the default capsule, 2 units tall and 0.5 in radius, its middle at `at`.
fn character(world: &mut World, at: Vec3) -> Entity {
    let at = Transform {
        translation: at.as_dvec3(),
        ..Transform::IDENTITY
    };
    world.spawn((
        at,
        CharacterController3D::default(),
        CapsuleCollider3D::default(),
    ))
}

/// A layer's lines and squares go over the world's entities with no entity ID, though drawn
/// before the world. Colliders' outlines go over them while shown (2 points wide at a scale
/// of 1, with their entities' IDs), not while hidden. A layer's circle goes before the
/// world's entities, like its sprites, with no entity ID.
#[test]
fn lines_and_outlines_draw_over_the_world() {
    let mut cx = Context::seeded(3);
    let sprite = (
        Transform::IDENTITY,
        Sprite::default(),
        BoxCollider2D::default(),
    );
    let entity = cx.world_mut().spawn(sprite);
    let id = cx.world().id(entity).expect("alive").get();
    let line = Line {
        from: Vec3::ZERO,
        to: Vec3::X,
        color: Vec4::ONE,
        width: 3.0,
    };
    let square = Mat4::from_translation(Vec3::Y);
    let viewport = Viewport {
        origin: [0, 0],
        size: [64, 64],
    };
    let mut frame = Extracted::default();
    assert!(!cx.colliders_shown(), "hidden at first");
    for shown in [false, true] {
        cx.set_colliders_shown(shown);
        // The circle first on both sides: the engine's shaders take indices in the order
        // they're first asked for.
        cx.draw_circle(Mat4::IDENTITY, Circle::default());
        cx.draw_line(line.from, line.to, line.color, line.width);
        cx.draw_rect(square, line.color, 1.0);
        cx.draw_world(1.0, 0.0, 0);
        cx.extract(&mut frame, viewport);
        let mut shaders = Shaders::default();
        let mut want = Draws::default();
        want.push_circle(&mut shaders, Mat4::IDENTITY, Circle::default());
        want.draw_scene();
        let drawn = (Mat4::IDENTITY, Sprite::default(), id);
        want.extend_sprites(std::iter::once(drawn));
        want.push_line(&mut shaders, Mat4::IDENTITY, line, 0);
        want.push_rect(&mut shaders, square, line.color, 1.0, 0);
        if shown {
            want.push_rect(&mut shaders, Mat4::IDENTITY, OUTLINE, 2.0, id);
        }
        assert_eq!(frame.draws, want, "shown: {shown}");
    }
}

/// A rebuild charges at least the bytes it allocates, and less than four times them: for
/// boxes, spheres and capsules, joints, characters, and copies of a model's mesh of 20,000
/// triangles.
#[test]
fn rebuilt_physics_is_charged_for_what_it_makes() {
    let grid = {
        let side = 101u32;
        let height = |x: u32, z: u32| ((x * 7 + z * 13) % 5) as f32 * 0.1;
        let corners = (0..side * side).map(|at| {
            let (x, z) = (at % side, at / side);
            [x as f32, height(x, z), z as f32]
        });
        let squares = (0..side - 1).flat_map(|z| (0..side - 1).map(move |x| z * side + x));
        let indices =
            squares.flat_map(|at| [at, at + side, at + 1, at + 1, at + side, at + side + 1]);
        let surface =
            crate::model::tests::surface(corners.collect(), indices.collect(), Transform::IDENTITY);
        let mut cx = crate::Context::seeded(7);
        let (model, _) = crate::model::tests::added(&mut cx, "grid", surface);
        (cx, model)
    };
    // The context holds the model's assets, which the world shares.
    let (cx, model) = grid;
    let mut meshes = cx.world().clone();
    for i in 0..4u8 {
        let at = Transform {
            translation: DVec3::new(f64::from(i) * 200.0, 0.0, 0.0),
            ..Transform::IDENTITY
        };
        let root = model.spawn(&mut meshes, at);
        let body = RigidBody3D {
            body_type: BodyType::Static,
            ..RigidBody3D::default()
        };
        meshes.insert(root, body).expect("alive");
        meshes
            .insert(root, MeshCollider3D::default())
            .expect("alive");
    }
    let mut bodies = World::seeded(3);
    for i in 0..333u16 {
        let at = Vec3::new(f32::from(i) * 2.0, 1.0, 0.0);
        crate_at(&mut bodies, at, Quat::IDENTITY);
        let round = crate_at(&mut bodies, at + Vec3::Z * 3.0, Quat::IDENTITY);
        bodies.remove::<BoxCollider3D>(round).expect("alive");
        bodies
            .insert(round, SphereCollider3D::default())
            .expect("alive");
        let long = crate_at(&mut bodies, at + Vec3::Z * 6.0, Quat::IDENTITY);
        bodies.remove::<BoxCollider3D>(long).expect("alive");
        bodies
            .insert(long, CapsuleCollider3D::default())
            .expect("alive");
    }
    let mut joints = World::seeded(3);
    for i in 0..500u16 {
        let at = |x| Vec3::new(f32::from(i) * 4.0 + x, 1.0, 0.0);
        let [a, b] = [0.0, 1.5].map(|x| crate_at(&mut joints, at(x), Quat::IDENTITY));
        let tie = Joint3D {
            body_a: Some(a),
            body_b: Some(b),
            ..Joint3D::default()
        };
        joints.spawn(tie);
    }
    let mut characters = World::seeded(3);
    for i in 0..1_000u16 {
        character(&mut characters, Vec3::new(f32::from(i) * 2.0, 1.0, 0.0));
    }
    let kinds = [
        ("bodies", bodies),
        ("joints", joints),
        ("characters", characters),
        ("meshes", meshes),
    ];
    for (kind, mut world) in kinds {
        step(&mut world, 1);
        let budget = Budget::another_run();
        let made = crate::allocations::bytes(|| {
            crate::physics::rebuild(&mut world, &budget, None).expect("made");
        });
        let (made, charged) = (made.0, budget.used());
        println!("{kind}: made {made} bytes, charged {charged}");
        assert!(made <= charged, "{kind}: made {made}, charged {charged}");
        assert!(charged < 4 * made, "{kind}: made {made}, charged {charged}");
    }
}

/// A context with the level's model, a floor at y 0, and a static root of it at `at` with a
/// `MeshCollider3D`.
fn level_at(at: Transform) -> (crate::Context, Entity) {
    let mut cx = crate::Context::seeded(7);
    let (model, _) = crate::model::tests::added(&mut cx, "level", crate::model::tests::level());
    let world = cx.world_mut();
    let root = model.spawn(world, at);
    let body = RigidBody3D {
        body_type: BodyType::Static,
        ..RigidBody3D::default()
    };
    world.insert(root, body).expect("alive");
    world
        .insert(root, MeshCollider3D::default())
        .expect("alive");
    (cx, root)
}

/// A box dropped onto a model's triangles rests on them, a character walks on them, and a ray
/// down hits them (giving the model's root). Scaled, the triangles follow the scale.
#[test]
fn bodies_and_characters_stand_on_a_models_triangles() {
    let (mut cx, root) = level_at(Transform::IDENTITY);
    let world = cx.world_mut();
    let dropped = crate_at(world, Vec3::new(1.0, 3.0, -2.0), Quat::IDENTITY);
    let walker = character(world, Vec3::new(-3.0, 3.0, 0.0));
    step(world, 120);
    let rested = transform(world, dropped).translation;
    assert!((rested.y - 0.5).abs() < 0.02, "{rested}");
    let grounded = world
        .get::<CharacterController3D>(walker)
        .expect("alive")
        .grounded;
    assert!(grounded, "standing on the triangles");
    let down = Ray::new(DVec3::new(4.0, 2.0, 4.0), Vec3::NEG_Y);
    let hit = world.cast_ray(down).expect("the floor");
    assert_eq!(hit.entity, root);
    assert!(
        hit.normal.abs_diff_eq(Vec3::Y, 1e-5) && hit.point.y.abs() < 1e-5,
        "{hit:?}"
    );
    let (mut cx, scaled) = level_at(Transform {
        translation: DVec3::new(0.0, 1.0, 0.0),
        scale: Vec3::new(0.25, 2.0, 0.5),
        ..Transform::IDENTITY
    });
    let world = cx.world_mut();
    step(world, 1);
    let narrow = world.cast_ray(Ray::new(DVec3::new(3.0, 5.0, 0.0), Vec3::NEG_Y));
    assert_eq!(narrow, None, "past its scaled edge, 2.5 from its middle");
    let down = |z| world.cast_ray(Ray::new(DVec3::new(2.0, 5.0, z), Vec3::NEG_Y));
    for z in [0.0, 4.0] {
        let hit = down(z).expect("within the scaled floor");
        assert_eq!(hit.entity, scaled);
        assert!(
            hit.point.abs_diff_eq(DVec3::new(2.0, 1.0, z), 1e-5),
            "{hit:?}"
        );
        assert!((hit.distance - 4.0).abs() < 1e-5, "{hit:?}");
    }
    assert_eq!(down(6.0), None, "past its other edge, 5 from its middle");
}

/// A reread raises half the floor and removes the rest. Both changes reach the next step.
#[cfg(feature = "dev")]
fn check_floor_reload(world: &mut World, root: Entity) {
    let down = |x| Ray::new(DVec3::new(x, 5.0, -x), Vec3::NEG_Y);
    for x in [-5.0, 5.0] {
        let hit = world.cast_ray(down(x)).expect("the original floor");
        assert_eq!(hit.entity, root);
        assert!(hit.point.y.abs() < 1e-5, "{hit:?}");
    }
    raise_floor(world, root);
    check_raised(world, root);
}

/// Has `root`'s model read again with half its floor raised and the rest gone.
#[cfg(feature = "dev")]
fn raise_floor(world: &mut World, root: Entity) {
    let ModelRoot(model) = *world.get::<ModelRoot>(root).expect("a root");
    let raised = crate::model::tests::surface(
        vec![[-10.0, 1.0, -10.0], [-10.0, 1.0, 10.0], [10.0, 1.0, 10.0]],
        vec![0, 1, 2],
        Transform::IDENTITY,
    );
    let mut other = Context::seeded(1);
    let (read, _) = crate::model::tests::added(&mut other, "raised", raised);
    let nodes = other.world().assets().nodes(read).expect("added").clone();
    world.assets_mut().set_nodes(model, nodes);
}

/// The next step collides with the floor [`raise_floor`] left.
#[cfg(feature = "dev")]
fn check_raised(world: &mut World, root: Entity) {
    let down = |x| Ray::new(DVec3::new(x, 5.0, -x), Vec3::NEG_Y);
    step(world, 1);
    let hit = world.cast_ray(down(-5.0)).expect("the raised floor");
    assert_eq!(hit.entity, root);
    assert!((hit.point.y - 1.0).abs() < 1e-5, "{hit:?}");
    assert_eq!(
        world.cast_ray(down(5.0)),
        None,
        "the other triangle is gone"
    );
}

/// A mesh collider without a model collides as nothing, with a warning. A mesh collider whose
/// model is read again takes its new triangles.
#[test]
fn mesh_colliders_follow_their_models() {
    let (mut cx, root) = level_at(Transform::IDENTITY);
    let world = cx.world_mut();
    let body = RigidBody3D {
        body_type: BodyType::Static,
        ..RigidBody3D::default()
    };
    let modelless = world.spawn((Transform::IDENTITY, body, MeshCollider3D::default()));
    step(world, 1);
    let physics = world.resource::<Physics3D>().expect("stepped");
    let collider = |entity| physics.meshed(entity).expect("linked").0;
    assert!(collider(root) && !collider(modelless));
    let dropped = crate_at(world, Vec3::new(30.0, 1.0, 0.0), Quat::IDENTITY);
    world
        .get_mut::<Transform>(modelless)
        .expect("alive")
        .translation
        .x = 30.0;
    step(world, 32);
    assert!(transform(world, dropped).translation.y < 0.0, "through it");
    #[cfg(feature = "dev")]
    check_floor_reload(world, root);
}

/// A saved mesh keeps its contacts whether the model loads before or after the snapshot, and is
/// made again if the model changed since.
/// Rebuilding an unchanged collider would lose the contacts' warm starts.
#[test]
fn a_saved_mesh_keeps_contacts_even_when_its_model_loads_late() {
    let (mut cx, root) = level_at(Transform::IDENTITY);
    let world = cx.world_mut();
    for i in 0..4u8 {
        let i = f32::from(i);
        crate_at(
            world,
            Vec3::new(i - 1.5, 1.0 + i, 0.5 * i),
            Quat::from_rotation_x(i),
        );
    }
    character(world, Vec3::new(-3.0, 1.6, 2.0));
    step(world, 40);
    assert!(
        world.contacts_of(root).next().is_some(),
        "the floor bears a body"
    );
    let physics = world.resource::<Physics3D>().expect("stepped");
    let text = physics.save(world).expect("saved");
    assert!(text.contains("TriMesh"), "the triangles whole");
    let restore = |late| {
        let mut loaded = Physics3D::load(&text, world).expect("loaded");
        assert_eq!(loaded.meshed(root), Some((true, true)));
        if late {
            loaded.forget_surfaces(root);
            assert_eq!(loaded.meshed(root), Some((true, false)));
        }
        let mut copy = world.clone();
        copy.insert_resource(loaded);
        copy
    };
    let mut ready = restore(false);
    let mut late = restore(true);
    #[cfg(feature = "dev")]
    {
        check_floor_reload(&mut restore(true), root);
        // The model's file changed while no run was there, so it loads changed before the world.
        let mut changed = world.clone();
        raise_floor(&mut changed, root);
        let loaded = Physics3D::load(&text, &changed).expect("loaded");
        changed.insert_resource(loaded);
        check_raised(&mut changed, root);
    }

    for tick in 1..=60 {
        step(world, 1);
        let expected = world.hash();
        for (name, copy) in [("ready", &mut ready), ("late", &mut late)] {
            step(copy, 1);
            assert_eq!(copy.hash(), expected, "{name} model, tick {tick}");
            assert!(
                copy.contacts_of(root).eq(world.contacts_of(root)),
                "{name} model contacts, tick {tick}"
            );
            assert!(
                copy.contact_events_of(root)
                    .eq(world.contact_events_of(root)),
                "{name} model events, tick {tick}"
            );
            let physics = copy.resource::<Physics3D>().expect("stepped");
            assert_eq!(
                physics.meshed(root),
                Some((true, true)),
                "{name} model, tick {tick}"
            );
        }
    }
}
