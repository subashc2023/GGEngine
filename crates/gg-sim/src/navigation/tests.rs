//! Navigation's tests: the bake, paths, agents, re-bakes and snapshots, and its reference hash.

use gg_core::math::{DVec3, Quat, Vec2, Vec3, libm};

use super::*;
use crate::{CharacterController3D, step_physics};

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

/// The world's navmesh, once navigation has stepped.
fn baked(world: &mut World) -> Arc<NavMesh> {
    step_navigation(world);
    let navigation = world.resource::<Navigation>().expect("stepped");
    navigation.mesh.clone().expect("baked")
}

/// Whether `point` is on `mesh`, standing on a floor.
fn on(mesh: &NavMesh, point: Vec3) -> bool {
    mesh.nearest(point, 0.0).is_some()
}

/// The floors of the column `point` is over.
fn floors(mesh: &NavMesh, point: Vec3) -> Vec<f32> {
    let x = ((point.x - mesh.min.x) / mesh.cell_size) as u32;
    let z = ((point.z - mesh.min.z) / mesh.cell_size) as u32;
    let cells = mesh.column(x, z).iter();
    cells.map(|cell| mesh.height_of(cell.floor)).collect()
}

fn near(a: f32, b: f32, within: f32) -> bool {
    (a - b).abs() <= within
}

/// A floor bakes as one rectangle, its edge eroded by the agent's radius rounded up to whole cells.
///
/// Cells are a quarter: 2 cells for a radius of a half, 4 for 1.
#[test]
fn a_floor_bakes_walkable_but_its_edge_eroded_by_the_radius() {
    for (radius, edge) in [(0.5, 4.5), (1.0, 4.0)] {
        let mut world = World::default();
        floor(&mut world, 10.0);
        let placed = volume(&mut world, Vec3::ZERO, Vec3::new(12.0, 4.0, 12.0));
        world
            .get_mut::<NavMeshVolume>(placed)
            .expect("a volume")
            .agent_radius = radius;
        let mesh = baked(&mut world);
        assert_eq!(mesh.polygons.len(), 1, "radius {radius}");
        let floors = floors(&mesh, Vec3::ZERO);
        assert!(
            floors.len() == 1 && near(floors[0], 0.0, 1e-4),
            "{floors:?}"
        );
        for x in [-edge + 0.1, 0.0, edge - 0.1] {
            assert!(on(&mesh, Vec3::new(x, 1.0, 0.0)), "radius {radius}: {x}");
        }
        for x in [-edge - 0.1, edge + 0.1] {
            assert!(!on(&mesh, Vec3::new(x, 1.0, 0.0)), "radius {radius}: {x}");
            let (_, snapped) = mesh.nearest(Vec3::new(x, 1.0, 0.0), 1.0).expect("near");
            assert!(near(snapped.x, x.signum() * edge, 1e-4), "{snapped}");
        }
    }
}

/// A wall across a floor splits it: each side's points join, and no path crosses.
#[test]
fn no_path_joins_the_sides_of_a_wall() {
    let mut world = World::default();
    floor(&mut world, 10.0);
    let wall = Vec3::new(0.5, 3.0, 10.0);
    solid(&mut world, Vec3::new(0.0, 1.5, 0.0), wall, Quat::IDENTITY);
    volume(&mut world, Vec3::ZERO, Vec3::new(12.0, 4.0, 12.0));
    let mesh = baked(&mut world);
    assert!(
        !on(&mesh, Vec3::new(0.0, 1.0, 0.0)),
        "the wall's top is out of reach"
    );
    let left = Vec3::new(-3.0, 1.0, -2.0);
    let right = Vec3::new(3.0, 1.0, 2.0);
    assert_eq!(world.find_path(left, right), None);
    let across_left = world.find_path(left, Vec3::new(-3.0, 1.0, 3.0));
    assert_eq!(across_left.map(|corners| corners.len()), Some(1));
}

/// A sensor across a floor, like a trigger zone, bakes as nothing: the floor goes on under it, and
/// a path crosses it. Made solid, it splits the floor like a wall.
#[test]
fn a_path_crosses_a_sensor_until_it_is_solid() {
    let mut world = World::default();
    floor(&mut world, 10.0);
    let size = Vec3::new(0.5, 3.0, 10.0);
    let trigger = solid(&mut world, Vec3::new(0.0, 1.5, 0.0), size, Quat::IDENTITY);
    world
        .get_mut::<BoxCollider3D>(trigger)
        .expect("alive")
        .sensor = true;
    volume(&mut world, Vec3::ZERO, Vec3::new(12.0, 4.0, 12.0));
    let mesh = baked(&mut world);
    assert!(on(&mesh, Vec3::ZERO), "the floor under the sensor");
    let left = Vec3::new(-3.0, 1.0, -2.0);
    let right = Vec3::new(3.0, 1.0, 2.0);
    assert!(world.find_path(left, right).is_some());
    world
        .get_mut::<BoxCollider3D>(trigger)
        .expect("alive")
        .sensor = false;
    baked(&mut world);
    assert_eq!(world.find_path(left, right), None);
}

/// A step within the agent's step height joins its floor. A higher step doesn't, though its top is
/// walkable.
#[test]
fn steps_join_their_floor_up_to_the_step_height() {
    for (height, joined) in [(0.2, true), (0.6, false)] {
        let mut world = World::default();
        floor(&mut world, 10.0);
        let step = Vec3::new(3.0, height, 8.0);
        let at = Vec3::new(2.5, height * 0.5, 0.0);
        solid(&mut world, at, step, Quat::IDENTITY);
        volume(&mut world, Vec3::ZERO, Vec3::new(12.0, 4.0, 12.0));
        let mesh = baked(&mut world);
        let top = Vec3::new(2.5, height + 1.0, 0.0);
        let (_, stood) = mesh.nearest(top, 0.0).expect("its top is walkable");
        assert!(near(stood.y, height, 0.1), "{stood}");
        let path = world.find_path(Vec3::new(-3.0, 1.0, 0.0), top);
        assert_eq!(path.is_some(), joined, "{height}: {path:?}");
        if let Some(path) = path {
            let end = *path.last().expect("an end");
            assert!(near(end.y, height, 0.1), "{end}");
        }
    }
}

/// A ramp within the agent's slope is walked up from the floor. A steeper ramp isn't.
#[test]
fn slopes_steeper_than_the_agents_arent_walked() {
    for (degrees, walked) in [(20.0f32, true), (60.0, false)] {
        let mut world = World::default();
        floor(&mut world, 10.0);
        let turned = Quat::from_rotation_z(gg_core::math::to_radians(degrees));
        let ramp = Vec3::new(4.0, 0.2, 3.0);
        solid(&mut world, Vec3::new(1.0, 0.6, 0.0), ramp, turned);
        volume(&mut world, Vec3::ZERO, Vec3::new(12.0, 6.0, 12.0));
        let mesh = baked(&mut world);
        let high = mesh
            .cells
            .iter()
            .filter(|cell| mesh.height_of(cell.floor) > 0.4);
        assert_eq!(high.count() > 0, walked, "{degrees}°");
        if walked {
            let up = world.find_path(Vec3::new(-4.0, 1.0, 0.0), Vec3::new(1.5, 2.0, 0.0));
            let up = up.expect("up the ramp");
            assert!(up.last().expect("an end").y > 0.5, "{up:?}");
        }
    }
}

/// A platform over a floor leaves both floors' cells, with room to stand under it.
///
/// Points find the floor they stand on. A lower platform leaves no room beneath.
#[test]
fn a_floor_over_a_floor_holds_both() {
    let mut world = World::default();
    floor(&mut world, 10.0);
    let platform = Vec3::new(4.0, 0.2, 4.0);
    solid(
        &mut world,
        Vec3::new(0.0, 3.1, 0.0),
        platform,
        Quat::IDENTITY,
    );
    volume(
        &mut world,
        Vec3::new(0.0, 2.0, 0.0),
        Vec3::new(12.0, 8.0, 12.0),
    );
    let mesh = baked(&mut world);
    let held = floors(&mesh, Vec3::ZERO);
    assert!(
        held.len() == 2 && near(held[0], 0.0, 1e-4) && near(held[1], 3.2, 0.1),
        "{held:?}"
    );
    let (_, below) = mesh
        .nearest(Vec3::new(0.0, 1.0, 0.0), 0.0)
        .expect("under it");
    let (_, above) = mesh.nearest(Vec3::new(0.0, 4.2, 0.0), 0.0).expect("on it");
    assert!(
        near(below.y, 0.0, 1e-4) && near(above.y, 3.2, 0.1),
        "{below} {above}"
    );
    let under = world.find_path(Vec3::new(-4.0, 1.0, 0.0), Vec3::new(0.0, 1.0, 0.0));
    assert!(under.is_some_and(|corners| corners.len() == 1));

    let mut low = World::default();
    floor(&mut low, 10.0);
    solid(&mut low, Vec3::new(0.0, 1.6, 0.0), platform, Quat::IDENTITY);
    volume(
        &mut low,
        Vec3::new(0.0, 2.0, 0.0),
        Vec3::new(12.0, 8.0, 12.0),
    );
    let mesh = baked(&mut low);
    assert_eq!(floors(&mesh, Vec3::ZERO).len(), 1, "on top alone");
    assert!(!on(&mesh, Vec3::new(0.0, 0.5, 0.0)));
}

/// How near, across, segment `a` to `b` comes to the box `min` to `max`.
fn clearance(a: Vec2, b: Vec2, (min, max): (Vec2, Vec2)) -> f32 {
    let points = (0..=64).map(|i| a.lerp(b, i as f32 / 64.0));
    points
        .map(|at| at.distance(at.clamp(min, max)))
        .fold(f32::INFINITY, f32::min)
}

/// A path goes round a wall's end through the funnel's corners.
///
/// Every point is at least the agent's radius from the wall. Over open floor the path goes
/// straight, and its only corner is its end.
#[test]
fn paths_go_round_walls_by_the_funnels_corners() {
    let mut world = World::default();
    floor(&mut world, 10.0);
    // From the floor's near edge to 2 short of its far one.
    solid(
        &mut world,
        Vec3::new(0.0, 1.0, -1.5),
        Vec3::new(0.5, 2.0, 7.0),
        Quat::IDENTITY,
    );
    volume(&mut world, Vec3::ZERO, Vec3::new(12.0, 4.0, 12.0));
    step_navigation(&mut world);
    let (from, to) = (Vec3::new(-3.0, 1.0, -3.0), Vec3::new(3.0, 1.0, -3.0));
    let path = world.find_path(from, to).expect("round the wall");
    assert!(path.len() >= 3, "{path:?}");
    let end = *path.last().expect("an end");
    assert!(near(end.x, 3.0, 1e-4) && near(end.z, -3.0, 1e-4), "{end}");
    let wall = (Vec2::new(-0.25, -5.0), Vec2::new(0.25, 2.0));
    let mut length = 0.0;
    let mut at = Vec2::new(from.x, from.z);
    for corner in &path {
        let corner = Vec2::new(corner.x, corner.z);
        let clear = clearance(at, corner, wall);
        assert!(clear >= 0.5 - 1e-4, "{clear} to {corner}: {path:?}");
        length += at.distance(corner);
        at = corner;
    }
    assert!(
        path[..path.len() - 1].iter().all(|turn| turn.z > 2.0),
        "{path:?}"
    );
    assert!(length > 2.0 * 5.0, "{length}");

    let open = world.find_path(Vec3::new(-3.0, 1.0, 3.5), Vec3::new(3.0, 1.0, 3.5));
    assert_eq!(open.map(|corners| corners.len()), Some(1));
}

/// A way is in sight over the mesh if it crosses none of a wall's eroded cells and cuts no corner
/// of one. It's out of sight if it does, or if it leaves the mesh.
#[test]
fn sight_over_the_mesh_stops_at_walls() {
    let mut world = World::default();
    floor(&mut world, 10.0);
    let wall = Vec3::new(0.5, 2.0, 7.0);
    solid(&mut world, Vec3::new(0.0, 1.0, -1.5), wall, Quat::IDENTITY);
    volume(&mut world, Vec3::ZERO, Vec3::new(12.0, 4.0, 12.0));
    let mesh = baked(&mut world);
    let sight = |from: Vec2, to: Vec2| mesh.in_sight(from, 0.0, Vec3::new(to.x, 0.0, to.y));
    assert!(
        sight(Vec2::new(-3.0, 3.5), Vec2::new(3.0, 3.5)),
        "past the wall's end"
    );
    assert!(
        !sight(Vec2::new(-3.0, -3.0), Vec2::new(3.0, -3.0)),
        "through the wall"
    );
    assert!(
        !sight(Vec2::new(-3.0, 0.0), Vec2::new(3.0, 4.0)),
        "through its end"
    );
    assert!(
        sight(Vec2::new(-3.0, -3.0), Vec2::new(-0.75, 2.25)),
        "up to its corner"
    );
    assert!(
        !sight(Vec2::new(-3.0, 3.5), Vec2::new(-5.0, 3.5)),
        "off the mesh"
    );
}

/// A path's ends off the mesh snap to its nearest point within the agent's height.
///
/// An end farther off finds no path. A start above the floor, like an agent's middle, stands on
/// it.
#[test]
fn ends_off_the_mesh_snap_to_it_within_reach() {
    let mut world = World::default();
    floor(&mut world, 10.0);
    volume(&mut world, Vec3::ZERO, Vec3::new(12.0, 4.0, 12.0));
    step_navigation(&mut world);
    let from = Vec3::new(-2.0, 1.0, 0.0);
    let snapped = world.find_path(from, Vec3::new(5.5, 0.0, 0.0));
    let end = *snapped.expect("within reach").last().expect("an end");
    assert!(near(end.x, 4.5, 1e-4) && near(end.y, 0.0, 1e-4), "{end}");
    assert_eq!(world.find_path(from, Vec3::new(8.0, 0.0, 0.0)), None);
    assert_eq!(world.find_path(Vec3::new(0.0, 5.0, 0.0), from), None);
    assert!(world.find_path(Vec3::new(0.0, 3.5, 0.0), from).is_some());
}

/// A world without a volume has no navmesh, and finds no path.
#[test]
fn a_world_without_a_volume_finds_no_path() {
    let mut world = World::default();
    floor(&mut world, 10.0);
    world.spawn((Transform::IDENTITY, NavAgent::default()));
    step_navigation(&mut world);
    let navigation = world
        .resource::<Navigation>()
        .expect("an agent's world steps");
    assert!(navigation.mesh.is_none());
    assert_eq!(world.find_path(Vec3::ZERO, Vec3::X), None);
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

/// Two agents heading straight at each other steer round, never nearer than their radii together.
///
/// Each arrives, with no velocity there.
#[test]
fn agents_head_on_keep_apart_and_arrive() {
    let mut world = World::seeded(3);
    floor(&mut world, 12.0);
    volume(&mut world, Vec3::ZERO, Vec3::new(14.0, 4.0, 14.0));
    let (west, east) = (Vec3::new(-4.0, 0.0, 0.0), Vec3::new(4.0, 0.0, 0.0));
    let agents = [
        walker(&mut world, west, east),
        walker(&mut world, east, west),
    ];
    let at = |world: &World, agent| {
        let transform = world.get::<Transform>(agent).expect("alive");
        transform.translation.as_vec3()
    };
    let mut nearest = f32::INFINITY;
    for _ in 0..384 {
        step_navigation(&mut world);
        let apart = at(&world, agents[0]).distance(at(&world, agents[1]));
        nearest = nearest.min(apart);
    }
    assert!(nearest >= 0.95, "came within {nearest}");
    for (agent, to) in agents.into_iter().zip([east, west]) {
        let walked = world.get::<NavAgent>(agent).expect("an agent");
        assert!(walked.arrived, "{walked:?}");
        assert_eq!(walked.velocity, Vec3::ZERO);
        let there = at(&world, agent);
        assert!(
            there.distance(to) <= walked.stopping_distance + 1e-4,
            "{there}"
        );
    }
}

/// An agent on a path of more corners than it keeps holds the path's first, and plans on as it
/// heads for the last kept, until it arrives.
///
/// Its corners never outgrow their first room. The path is a slalom round walls from alternate
/// sides.
#[test]
fn an_agent_keeps_its_paths_first_corners_and_plans_on_from_the_last() {
    let mut world = World::seeded(13);
    let solid_at = |world: &mut World, x: f32, z: f32| {
        let size = Vec3::new(0.5, 2.0, 7.0);
        solid(world, Vec3::new(x, 1.0, z), size, Quat::IDENTITY)
    };
    let floor_size = Vec3::new(44.0, 1.0, 12.0);
    solid(
        &mut world,
        Vec3::new(0.0, -0.5, 0.0),
        floor_size,
        Quat::IDENTITY,
    );
    for wall in 0..20 {
        let side = if wall % 2 == 0 { 2.5 } else { -2.5 };
        solid_at(&mut world, -19.0 + 2.0 * wall as f32, side);
    }
    volume(&mut world, Vec3::ZERO, Vec3::new(46.0, 4.0, 14.0));
    let (from, to) = (Vec3::new(-20.5, 0.0, 0.0), Vec3::new(20.5, 0.0, 0.0));
    let whole = world.find_path(from, to).expect("round the walls");
    assert!(whole.len() > 2 * agents::CORNERS, "{} corners", whole.len());
    let agent = walker(&mut world, from, to);
    step_navigation(&mut world);
    let first = world.get::<NavAgent>(agent).expect("an agent");
    assert_eq!(first.corners, whole[..agents::CORNERS]);
    let room = first.corners.as_ptr();
    let corridor_room = first.corridor.as_ptr();
    assert!(!first.corridor.is_empty());
    assert!(first.corridor.len() <= agents::CORRIDOR);
    let mut plans = 1;
    let mut last = first.corners[agents::CORNERS - 1];
    for _ in 0..6000 {
        step_navigation(&mut world);
        let walked = world.get::<NavAgent>(agent).expect("an agent");
        assert!(walked.corners.len() <= agents::CORNERS, "{walked:?}");
        assert!(walked.corridor.len() <= agents::CORRIDOR, "{walked:?}");
        assert_eq!(walked.corners.as_ptr(), room, "in its first room");
        assert_eq!(
            walked.corridor.as_ptr(),
            corridor_room,
            "corridor stays in its first room"
        );
        if walked.corners.last() != Some(&last) {
            plans += 1;
            last = *walked.corners.last().expect("a path");
        }
        if walked.arrived {
            break;
        }
    }
    let walked = world.get::<NavAgent>(agent).expect("an agent");
    assert!(walked.arrived, "{walked:?}");
    assert!(plans >= 3, "planned {plans} times");
    assert_eq!(
        *walked.corners.last().expect("a path"),
        *whole.last().expect("a path")
    );
}

/// Moving a wall bakes again, under another fingerprint.
///
/// The agent heading past the wall plans again, the other way round. The same entities bake the
/// same navmesh.
#[test]
fn moving_a_collider_bakes_again_and_replans() {
    let mut world = World::seeded(5);
    floor(&mut world, 10.0);
    let size = Vec3::new(0.5, 2.0, 7.0);
    let wall = solid(&mut world, Vec3::new(0.0, 1.0, -1.5), size, Quat::IDENTITY);
    volume(&mut world, Vec3::ZERO, Vec3::new(12.0, 4.0, 12.0));
    let to = Vec3::new(3.0, 0.0, 0.0);
    let agent = walker(&mut world, Vec3::new(-3.0, 0.0, 0.0), to);
    step_navigation(&mut world);
    let first = world.resource::<Navigation>().expect("stepped").fingerprint;
    let planned = world.get::<NavAgent>(agent).expect("an agent").clone();
    assert!(planned.corners[0].z > 2.0, "round the far end: {planned:?}");
    step_navigation(&mut world);
    assert_eq!(
        world.get::<NavAgent>(agent).expect("an agent").planned,
        planned.planned
    );
    // The gap at the near end instead.
    world
        .get_mut::<Transform>(wall)
        .expect("alive")
        .translation
        .z = 1.5;
    step_navigation(&mut world);
    let navigation = world.resource::<Navigation>().expect("stepped");
    assert_ne!(navigation.fingerprint, first);
    let replanned = world.get::<NavAgent>(agent).expect("an agent");
    assert_ne!(replanned.planned, planned.planned);
    assert!(
        replanned.corners[0].z < -2.0,
        "round the near end: {replanned:?}"
    );
    let mesh = navigation.mesh.clone().expect("baked");
    world
        .get_mut::<Transform>(wall)
        .expect("alive")
        .translation
        .z = 1.5;
    world.remove_resource::<Navigation>();
    let again = baked(&mut world);
    assert_eq!(*again, *mesh, "baked alike from the same entities");
}

/// The static bodies' hashes are kept while no static body changes, and taken again when one does.
///
/// A dynamic body sharing the statics' table moves without a retake. A static body moved, made
/// dynamic or despawned changes the fingerprint, even within the tick the hashes were taken.
#[test]
fn the_fingerprint_is_taken_again_only_once_a_static_body_changes() {
    let taken = |world: &World| {
        let navigation = world.resource::<Navigation>().expect("stepped");
        (navigation.statics.seen, navigation.fingerprint)
    };
    let mut world = World::seeded(11);
    floor(&mut world, 10.0);
    let size = Vec3::new(0.5, 2.0, 7.0);
    let wall = solid(&mut world, Vec3::new(0.0, 1.0, -1.5), size, Quat::IDENTITY);
    let crate_at = Vec3::new(3.0, 0.5, 3.0);
    let moving = solid(&mut world, crate_at, Vec3::ONE, Quat::IDENTITY);
    world
        .get_mut::<RigidBody3D>(moving)
        .expect("alive")
        .body_type = BodyType::Dynamic;
    volume(&mut world, Vec3::ZERO, Vec3::new(12.0, 4.0, 12.0));
    let (from, to) = (Vec3::new(-3.0, 1.0, -3.0), Vec3::new(3.0, 1.0, -3.0));
    step_navigation(&mut world);
    let first = taken(&world);
    world.advance();
    let body = world.get_mut::<RigidBody3D>(moving).expect("alive");
    body.velocity = Vec3::X;
    world
        .get_mut::<Transform>(moving)
        .expect("alive")
        .translation
        .x = 2.0;
    step_navigation(&mut world);
    world.find_path(from, to).expect("round the wall");
    assert_eq!(taken(&world), first, "kept while only a dynamic body moved");

    world.advance();
    world
        .get_mut::<Transform>(wall)
        .expect("alive")
        .translation
        .z = 1.5;
    world.find_path(from, to).expect("round the wall");
    let moved = taken(&world);
    assert_ne!(moved.0, first.0, "taken again");
    assert_ne!(moved.1, first.1);
    // Changed again within the tick the hashes were taken at.
    world
        .get_mut::<Transform>(wall)
        .expect("alive")
        .translation
        .z = -1.5;
    world.find_path(from, to).expect("round the wall");
    assert_eq!(taken(&world).1, first.1, "back where it was");

    let fixed = world.get_mut::<RigidBody3D>(moving).expect("alive");
    fixed.body_type = BodyType::Static;
    step_navigation(&mut world);
    let with_crate = taken(&world).1;
    assert_ne!(with_crate, first.1, "a body made static counts");
    world
        .get_mut::<RigidBody3D>(moving)
        .expect("alive")
        .body_type = BodyType::Dynamic;
    step_navigation(&mut world);
    assert_eq!(
        taken(&world).1,
        first.1,
        "a body made dynamic counts no more"
    );

    let mut copy = world.clone();
    step_navigation(&mut copy);
    assert_eq!(taken(&copy).1, first.1, "a copy takes its own");
    assert_ne!(taken(&copy).0, taken(&world).0);

    world.despawn(wall).expect("alive");
    step_navigation(&mut world);
    assert_ne!(
        taken(&world).1,
        first.1,
        "a static body despawned counts no more"
    );
}

/// The reference world, where eight characters each cross to the far side.
///
/// It has a floor 16 square, three boxes in the way (one turned), a step up to a block's top and a
/// ramp up to a platform. Two characters go up to the platform and the block's top.
fn crossing(world: &mut World) -> Vec<Entity> {
    floor(world, 16.0);
    let blocks = [
        (Vec3::new(-2.0, 0.75, 0.0), Vec3::new(1.0, 1.5, 4.0), 0.0),
        (Vec3::new(3.0, 0.75, -2.5), Vec3::new(2.0, 1.5, 1.0), 0.0),
        (Vec3::new(2.5, 0.75, 3.5), Vec3::new(1.0, 1.5, 1.0), 0.52),
        // A step up, and the block it leads onto.
        (Vec3::new(-5.0, 0.1, -3.5), Vec3::new(2.0, 0.2, 1.0), 0.0),
        (Vec3::new(-5.0, 0.2, -5.5), Vec3::new(3.0, 0.4, 3.0), 0.0),
        // A platform, and a ramp up to it from -X.
        (Vec3::new(5.5, 0.5, -5.5), Vec3::new(3.0, 1.0, 3.0), 0.0),
    ];
    for (at, size, turn) in blocks {
        solid(world, at, size, Quat::from_rotation_y(turn));
    }
    let ramp = Quat::from_rotation_z(0.3805);
    solid(
        world,
        Vec3::new(2.85, 0.45, -5.5),
        Vec3::new(2.8, 0.2, 2.0),
        ramp,
    );
    let placed = volume(world, Vec3::new(0.0, 1.5, 0.0), Vec3::new(17.0, 6.0, 17.0));
    let shape = world.get_mut::<NavMeshVolume>(placed).expect("a volume");
    (shape.agent_radius, shape.agent_height) = (0.4, 1.6);
    let mut agents = Vec::new();
    for i in 0..8u8 {
        let (sin, cos) = libm::sincosf(f32::from(i) * std::f32::consts::FRAC_PI_4 + 0.3);
        let at = Vec3::new(cos * 6.5, 0.82, sin * 6.5);
        let to = match i {
            2 => Vec3::new(5.5, 1.0, -5.5),
            5 => Vec3::new(-5.0, 0.4, -5.5),
            _ => Vec3::new(-cos * 6.5, 0.0, -sin * 6.5),
        };
        let placed = Transform {
            translation: at.as_dvec3(),
            scale: Vec3::new(0.7, 0.8, 0.7),
            ..Transform::IDENTITY
        };
        let agent = NavAgent {
            destination: Some(to),
            speed: 3.0,
            radius: 0.4,
            ..NavAgent::default()
        };
        let character = (
            CharacterController3D::default(),
            CapsuleCollider3D::default(),
        );
        agents.push(world.spawn((placed, agent, character.0, character.1)));
    }
    agents
}

/// Steps navigation then physics `ticks` times, as a game's tick does.
fn run(world: &mut World, ticks: u32) {
    for _ in 0..ticks {
        step_navigation(world);
        step_physics(world);
    }
}

/// A restored snapshot of a world of walking characters steps as its world did, bit for bit.
///
/// The snapshot shares its world's navmesh. A snapshot restored without navigation's resource, as
/// from a snapshot file, steps alike too. It bakes again and keeps the agents' paths, planned on a
/// navmesh of the same fingerprint.
#[test]
fn a_snapshot_steps_as_its_world_did_and_bakes_again_without_its_navmesh() {
    let mut world = World::seeded(7);
    crossing(&mut world);
    run(&mut world, 40);
    let snapshot = world.clone();
    let shared = |world: &World| {
        let navigation = world.resource::<Navigation>().expect("stepped");
        Arc::as_ptr(navigation.mesh.as_ref().expect("baked"))
    };
    assert_eq!(shared(&snapshot), shared(&world), "shared, not copied");
    run(&mut world, 80);
    let went = world.hash();
    world.clone_from(&snapshot);
    run(&mut world, 80);
    assert_eq!(world.hash(), went, "restored");
    let mut baked_again = snapshot.clone();
    baked_again.remove_resource::<Navigation>();
    run(&mut baked_again, 80);
    assert_eq!(baked_again.hash(), went, "baked again");
}

/// A world of walking characters, saved whole and loaded, steps as the saved one did, bit for bit.
///
/// It's saved to text as a snapshot file holds it, and loaded into another process's world. The
/// file holds no navmesh. The loaded world bakes it at its first step.
#[test]
#[cfg(feature = "dev")]
fn a_world_saved_whole_steps_as_it_did() {
    use crate::Physics3D;

    let mut world = World::seeded(7);
    world.register_saved::<Physics3D>().expect("saved");
    crossing(&mut world);
    run(&mut world, 40);
    let mut text = String::new();
    world.save_whole(&mut text).expect("saved");
    assert!(!text.contains("Navigation"), "no navmesh in the file");
    let mut loaded = World::seeded(1);
    for registered in [
        loaded.register::<Transform>(),
        loaded.register::<RigidBody3D>(),
        loaded.register::<BoxCollider3D>(),
        loaded.register::<CapsuleCollider3D>(),
        loaded.register::<CharacterController3D>(),
        loaded.register::<NavMeshVolume>(),
        loaded.register::<NavAgent>(),
        loaded.register_saved::<Physics3D>(),
    ] {
        registered.expect("registered");
    }
    let lines = (1..).zip(text.lines());
    let changes = loaded.load_whole(lines, true).expect("loaded");
    assert!(changes.is_empty(), "{changes:?}");
    assert_eq!(loaded.hash(), world.hash(), "loaded");
    run(&mut world, 80);
    run(&mut loaded, 80);
    assert_eq!(loaded.hash(), world.hash(), "stepped on");
}

/// The world's hash is a reference CI checks on every platform.
///
/// The hash is taken after eight characters cross a floor among boxes, up a step and a ramp,
/// round each other, for eight seconds of navigation and physics. The bake, paths and avoidance
/// must give the same bits everywhere. A difference on only some platforms is a determinism bug,
/// not a value to change here.
#[test]
fn navigation_hashes_as_its_reference_says() {
    let logged = crate::testing::logged();
    let mut world = World::seeded(7);
    let agents = crossing(&mut world);
    run(&mut world, 512);
    let codes: Vec<String> = logged
        .codes
        .try_iter()
        .filter(|code| !code.is_empty())
        .collect();
    assert!(codes.is_empty(), "{codes:?}");
    let arrived = agents
        .iter()
        .filter(|&&agent| world.get::<NavAgent>(agent).expect("an agent").arrived);
    assert_eq!(arrived.count(), agents.len(), "each where it was going");
    let content = world.hash().content;
    assert_eq!(content, 0xbdab_7c89_913f_8d70, "{content:#018x}");
}

/// A platform 3 high over walkable ground, and a ramp up to it from its far side, along +X.
fn stacked(world: &mut World) {
    floor(world, 20.0);
    let platform = Vec3::new(4.0, 0.2, 4.0);
    solid(world, Vec3::new(0.0, 2.9, 0.0), platform, Quat::IDENTITY);
    // The ramp's top runs from the platform's edge, 3 high at X 2, down to the ground at X 8.
    let turn = Quat::from_rotation_z(-0.463_647_6);
    solid(
        world,
        Vec3::new(4.955, 1.411, 0.0),
        Vec3::new(6.9, 0.2, 2.0),
        turn,
    );
    volume(world, Vec3::new(0.0, 2.0, 0.0), Vec3::new(22.0, 8.0, 22.0));
}

/// An agent on the ground sent onto a platform over it walks round to the ramp, up it, and arrives
/// on the platform.
///
/// No corner on the platform counts as in sight, reached or arrived at from the ground under it.
#[test]
fn agents_take_no_floor_over_or_under_their_way_for_their_own() {
    let mut world = World::seeded(8);
    stacked(&mut world);
    let to = Vec3::new(0.0, 3.0, 0.0);
    let agent = walker(&mut world, Vec3::new(-6.0, 0.0, 0.0), to);
    world.get_mut::<NavAgent>(agent).expect("an agent").speed = 4.0;
    let mut highest = f32::NEG_INFINITY;
    for _ in 0..960 {
        step_navigation(&mut world);
        let at = world.get::<Transform>(agent).expect("alive").translation;
        highest = highest.max(at.y as f32);
    }
    let walked = world.get::<NavAgent>(agent).expect("an agent");
    let at = world.get::<Transform>(agent).expect("alive").translation;
    assert!(walked.arrived, "{at} {walked:?}");
    assert!(
        (at.y - 3.0).abs() < 0.15,
        "on the platform, not under it: {at}"
    );
    assert!(highest < 3.2, "{highest}");
    let mesh = world
        .resource::<Navigation>()
        .expect("stepped")
        .mesh
        .clone();
    let mesh = mesh.expect("baked");
    let ground = Vec2::new(-6.0, 0.0);
    assert!(
        !mesh.in_sight(ground, 0.0, to),
        "the platform over the ground"
    );
    assert!(
        mesh.in_sight(ground, 0.0, Vec3::new(0.0, 0.0, 0.0)),
        "the ground under it"
    );
}

/// Agents spawned in one place, at rest, part, each the way ID order gives, instead of staying in
/// one another.
#[test]
fn agents_in_one_place_part() {
    let mut world = World::seeded(4);
    floor(&mut world, 10.0);
    volume(&mut world, Vec3::ZERO, Vec3::new(12.0, 4.0, 12.0));
    let agent = NavAgent {
        speed: 2.0,
        radius: 0.4,
        ..NavAgent::default()
    };
    let agents: Vec<Entity> = (0..3)
        .map(|_| world.spawn((Transform::IDENTITY, agent.clone())))
        .collect();
    for _ in 0..64 {
        step_navigation(&mut world);
    }
    let at = |agent| world.get::<Transform>(agent).expect("alive").translation;
    for (i, &a) in agents.iter().enumerate() {
        for &b in &agents[i + 1..] {
            let apart = at(a).distance(at(b));
            assert!(apart >= 0.7, "{apart}: {} {}", at(a), at(b));
        }
    }
}

/// An agent whose path can't be planned plans again as it lands, and walks the path.
///
/// It falls from above the navmesh by more than its height.
#[test]
fn a_plan_that_fails_is_tried_again_as_the_agent_lands() {
    let mut world = World::seeded(6);
    floor(&mut world, 10.0);
    volume(
        &mut world,
        Vec3::new(0.0, 2.0, 0.0),
        Vec3::new(12.0, 8.0, 12.0),
    );
    let to = Vec3::new(3.0, 0.0, 0.0);
    let placed = Transform {
        translation: DVec3::new(-3.0, 5.0, 0.0),
        ..Transform::IDENTITY
    };
    let agent = NavAgent {
        destination: Some(to),
        speed: 3.0,
        ..NavAgent::default()
    };
    let character = (
        CharacterController3D::default(),
        CapsuleCollider3D::default(),
    );
    let agent = world.spawn((placed, agent, character.0, character.1));
    run(&mut world, 1);
    let falling = world.get::<NavAgent>(agent).expect("an agent");
    assert!(falling.corners.is_empty(), "off the navmesh: {falling:?}");
    run(&mut world, 320);
    let landed = world.get::<NavAgent>(agent).expect("an agent");
    let at = world
        .get::<Transform>(agent)
        .expect("alive")
        .translation
        .as_vec3();
    assert!(landed.arrived, "{at} {landed:?}");
    assert!(Vec2::new(at.x - to.x, at.z - to.z).length() < 0.2, "{at}");
}

/// An agent no path reaches searches again only once it stands on another polygon or the navmesh
/// changes, not every tick.
#[test]
fn an_agent_no_path_reaches_searches_again_only_on_a_change() {
    let mut world = World::seeded(7);
    floor(&mut world, 10.0);
    let size = Vec3::new(0.5, 3.0, 12.0);
    let wall = solid(&mut world, Vec3::new(0.0, 1.5, 0.0), size, Quat::IDENTITY);
    // A pillar, so the wall's near side is more than one polygon.
    let pillar = Vec3::new(1.0, 2.0, 1.0);
    solid(
        &mut world,
        Vec3::new(-3.0, 1.0, 0.0),
        pillar,
        Quat::IDENTITY,
    );
    volume(&mut world, Vec3::ZERO, Vec3::new(12.0, 4.0, 12.0));
    let to = Vec3::new(3.0, 0.0, 0.0);
    let agent = walker(&mut world, Vec3::new(-3.0, 0.0, -3.0), to);
    let searches = |world: &World| {
        let navigation = world.resource::<Navigation>().expect("stepped");
        navigation.search.stamp()
    };
    step_navigation(&mut world);
    let first = searches(&world);
    assert!(
        world
            .get::<NavAgent>(agent)
            .expect("an agent")
            .corners
            .is_empty()
    );
    for _ in 0..10 {
        step_navigation(&mut world);
    }
    assert_eq!(searches(&world), first, "standing where it was");
    // Across the floor, still on the wall's far side, it searches once more.
    let mesh = world
        .resource::<Navigation>()
        .expect("stepped")
        .mesh
        .clone();
    let polygon = |at: Vec3| {
        mesh.as_ref()
            .and_then(|mesh| mesh.nearest(at, 1.0))
            .map(|it| it.0)
    };
    let there = Vec3::new(-3.0, 0.0, 3.0);
    assert_ne!(polygon(there), polygon(Vec3::new(-3.0, 0.0, -3.0)));
    let at = &mut world
        .get_mut::<Transform>(agent)
        .expect("alive")
        .translation;
    *at = there.as_dvec3();
    for _ in 0..10 {
        step_navigation(&mut world);
    }
    assert_eq!(searches(&world), first + 1, "on another polygon");
    // A copy, which starts without what its source skipped, searches again and steps alike.
    let mut copy = world.clone();
    step_navigation(&mut copy);
    step_navigation(&mut world);
    assert_eq!(copy.hash(), world.hash());
    // With the wall gone, the navmesh bakes again, and the agent plans its way.
    world.despawn(wall).expect("alive");
    step_navigation(&mut world);
    assert!(
        !world
            .get::<NavAgent>(agent)
            .expect("an agent")
            .corners
            .is_empty()
    );
}

/// A world saved whole and loaded finds a path before navigation steps, like the saved one after.
///
/// It bakes its navmesh for the search. A world that keeps another world's navmesh through the load
/// does the same. The load keeps what the file doesn't hold.
#[test]
#[cfg(feature = "dev")]
fn a_world_loaded_whole_finds_paths_before_it_steps_as_it_did() {
    let wall = |world: &mut World, z: f32| {
        floor(world, 10.0);
        let size = Vec3::new(0.5, 2.0, 7.0);
        solid(world, Vec3::new(0.0, 1.0, z), size, Quat::IDENTITY);
        volume(world, Vec3::ZERO, Vec3::new(12.0, 4.0, 12.0));
    };
    let mut world = World::seeded(7);
    wall(&mut world, -1.5);
    step_navigation(&mut world);
    let (from, to) = (Vec3::new(-3.0, 1.0, -3.0), Vec3::new(3.0, 1.0, -3.0));
    let path = world.find_path(from, to).expect("round the wall");
    let mut text = String::new();
    world.save_whole(&mut text).expect("saved");
    let registered = |world: &mut World| {
        for registered in [
            world.register::<Transform>(),
            world.register::<RigidBody3D>(),
            world.register::<BoxCollider3D>(),
            world.register::<NavMeshVolume>(),
        ] {
            registered.expect("registered");
        }
    };
    let mut loaded = World::seeded(1);
    registered(&mut loaded);
    let changes = loaded.load_whole((1..).zip(text.lines()), true);
    assert!(changes.expect("loaded").is_empty());
    assert!(
        loaded.resource::<Navigation>().is_none(),
        "the file holds none"
    );
    assert_eq!(loaded.find_path(from, to), Some(path.clone()));
    // The gap at the other end, baked, then the saved world loaded over it.
    let mut stale = World::seeded(9);
    wall(&mut stale, 1.5);
    step_navigation(&mut stale);
    let before = navmesh_of(&stale);
    let changes = stale.load_whole((1..).zip(text.lines()), true);
    assert!(changes.expect("loaded").is_empty());
    assert_eq!(navmesh_of(&stale), before, "kept through the load");
    assert_eq!(stale.find_path(from, to), Some(path));
}

/// A volume whose columns would overflow when counted is refused.
///
/// So is a volume of more levels than fit below an eroded span's mark. A volume of the most levels
/// bakes, and a floor at its top is kept.
#[test]
fn volumes_too_large_are_refused_without_overflowing() {
    let settings = |max: Vec3, cell_size: f32| bake::Settings {
        min: Vec3::ZERO,
        max,
        cell_size,
        cell_height: 1.0,
        radius: 0.0,
        height: 2.0,
        step_height: 0.3,
        max_slope: FRAC_PI_4,
    };
    let code = |settings: bake::Settings, shapes: &[bake::Shape]| {
        bake::bake(&settings, shapes)
            .err()
            .map(|error| error.code().as_str())
    };
    let huge = settings(Vec3::new(1e8, 8.0, 1e8), 0.01);
    assert_eq!(code(huge, &[]), Some("navigation.too_large"));
    let tall = settings(Vec3::new(1.0, 65_534.0, 1.0), 0.5);
    assert_eq!(code(tall, &[]), Some("navigation.too_large"));
    let top = 65_533.0;
    let corners =
        [(0.0, 0.0), (0.0, 1.0), (1.0, 1.0), (1.0, 0.0)].map(|(x, z)| Vec3::new(x, top, z));
    let surface = bake::Shape {
        triangles: vec![
            [corners[0], corners[1], corners[2]],
            [corners[0], corners[2], corners[3]],
        ],
        solid: false,
    };
    let highest = settings(Vec3::new(1.0, top, 1.0), 0.5);
    let mesh = bake::bake(&highest, &[surface]).expect("the most levels bake");
    assert_eq!(mesh.cells.len(), 4, "the floor at its top kept");
}

/// A sphere with a huge negative radius doesn't invert winding or overflow step height during bake.
#[test]
fn negative_sphere_and_deep_walkable_solid_do_not_overflow_bake() {
    let mut world = World::default();
    floor(&mut world, 10.0);
    let body = RigidBody3D {
        body_type: BodyType::Static,
        ..RigidBody3D::default()
    };
    let sphere = SphereCollider3D {
        radius: -1.0e9,
        ..SphereCollider3D::default()
    };
    world.spawn((
        Transform::from_translation(DVec3::new(0.0, -1.0e9, 0.0)),
        body,
        sphere,
    ));
    volume(&mut world, Vec3::ZERO, Vec3::new(12.0, 4.0, 12.0));
    let mesh = baked(&mut world);
    assert!(on(&mesh, Vec3::ZERO), "floor stays walkable");

    // Also exercise `voxelize`'s step-height comparison directly when `walked` saturates to
    // `i32::MIN`.
    let settings = bake::Settings {
        min: Vec3::ZERO,
        max: Vec3::new(2.0, 4.0, 2.0),
        cell_size: 0.5,
        cell_height: 0.1,
        radius: 0.0,
        height: 2.0,
        step_height: 0.3,
        max_slope: FRAC_PI_4,
    };
    // A walkable face far below the grid (level -> `i32::MIN`) and an unwalkable face inside it.
    let deep_walkable = [
        Vec3::new(0.0, -1.0e9, 0.0),
        Vec3::new(0.0, -1.0e9, 2.0),
        Vec3::new(2.0, -1.0e9, 2.0),
    ];
    let inverted_top = [
        Vec3::new(0.0, 1.0, 0.0),
        Vec3::new(2.0, 1.0, 2.0),
        Vec3::new(0.0, 1.0, 2.0),
    ];
    let solid = bake::Shape {
        triangles: vec![deep_walkable, inverted_top],
        solid: true,
    };
    let mesh = bake::bake(&settings, &[solid]).expect("bakes without overflow");
    assert!(mesh.cells.is_empty(), "deep walkable face ignored");
}

/// Disconnected navmesh islands short-circuit A* in a single search step instead of expanding
/// every polygon of the start island.
#[test]
fn disconnected_islands_short_circuit_in_one_search_step() {
    let mut world = World::seeded(21);
    floor(&mut world, 24.0);
    // Dividing wall splitting west (x < 0) and east (x > 0) into two disconnected islands.
    solid(
        &mut world,
        Vec3::new(0.0, 1.5, 0.0),
        Vec3::new(0.5, 3.0, 26.0),
        Quat::IDENTITY,
    );
    // Pillars in the west island so it partitions into many polygons.
    for row in 0..3 {
        for col in 0..3 {
            let x = -9.0 + col as f32 * 3.0;
            let z = -6.0 + row as f32 * 6.0;
            solid(
                &mut world,
                Vec3::new(x, 1.0, z),
                Vec3::new(0.75, 2.0, 0.75),
                Quat::IDENTITY,
            );
        }
    }
    volume(&mut world, Vec3::ZERO, Vec3::new(26.0, 4.0, 26.0));
    let mesh = baked(&mut world);
    assert_eq!(mesh.islands.len(), mesh.polygons.len());
    let west = Vec3::new(-10.0, 0.0, -9.0);
    let east = Vec3::new(6.0, 0.0, 0.0);
    let mut snap_steps = 0;
    let (west_poly, _) = mesh
        .nearest_counted(west, mesh.height, &mut snap_steps)
        .expect("west on mesh");
    let (east_poly, _) = mesh
        .nearest_counted(east, mesh.height, &mut snap_steps)
        .expect("east on mesh");
    let west_island = mesh.islands[west_poly as usize];
    assert_ne!(west_island, mesh.islands[east_poly as usize]);
    let west_polys = mesh.islands.iter().filter(|&&id| id == west_island).count();
    assert!(west_polys > 15, "only {west_polys} polygons in west island");

    let (path, steps) = world.find_path_within(west, east, false, None);
    assert_eq!(path, None);
    assert_eq!(
        steps,
        snap_steps + 1,
        "expected O(1) island early-out, took {steps} (snap {snap_steps})"
    );
}

/// A rebake caused by editing Room B remaps an unchanged Room A agent's corridor in-place without
/// running A*, while an agent in Room B whose corridor is invalidated replans.
#[test]
fn corridor_scoped_rebake_skips_replan_for_unchanged_room() {
    let mut world = World::seeded(22);
    solid(
        &mut world,
        Vec3::new(0.0, -0.5, 0.0),
        Vec3::new(24.0, 1.0, 12.0),
        Quat::IDENTITY,
    );
    // Dividing wall between Room A (x < 0) and Room B (x > 0).
    solid(
        &mut world,
        Vec3::new(0.0, 1.5, 0.0),
        Vec3::new(0.5, 3.0, 14.0),
        Quat::IDENTITY,
    );
    // Pillar in Room A so Agent A's corridor spans multiple polygons and portals.
    solid(
        &mut world,
        Vec3::new(-6.0, 1.0, 0.0),
        Vec3::new(1.5, 2.0, 4.0),
        Quat::IDENTITY,
    );
    volume(&mut world, Vec3::ZERO, Vec3::new(26.0, 4.0, 14.0));

    let agent_a = walker(
        &mut world,
        Vec3::new(-9.0, 0.0, 0.0),
        Vec3::new(-3.0, 0.0, 0.0),
    );
    let agent_b = walker(
        &mut world,
        Vec3::new(3.0, 0.0, 0.0),
        Vec3::new(9.0, 0.0, 0.0),
    );
    step_navigation(&mut world);
    let corridor_a = world.get::<NavAgent>(agent_a).expect("a").corridor.clone();
    assert!(corridor_a.len() >= 3, "Room A corridor: {corridor_a:?}");
    let mesh_before = navmesh_of(&world);
    let polys_before = world
        .resource::<Navigation>()
        .expect("stepped")
        .mesh
        .as_ref()
        .expect("baked")
        .polygons
        .len();
    let stamp_before = world
        .resource::<Navigation>()
        .expect("stepped")
        .search
        .stamp();

    // Place an obstacle blocking Agent B's path in Room B without touching Room A.
    let blocker = solid(
        &mut world,
        Vec3::new(6.0, 1.0, 0.0),
        Vec3::new(1.5, 2.0, 4.0),
        Quat::IDENTITY,
    );
    step_navigation(&mut world);

    let nav = world.resource::<Navigation>().expect("stepped");
    assert_ne!(navmesh_of(&world), mesh_before, "rebaked");
    let polys_after = nav.mesh.as_ref().expect("baked").polygons.len();
    let expected_stamp = if polys_after != polys_before {
        1
    } else {
        stamp_before + 1
    };
    assert_eq!(
        nav.search.stamp(),
        expected_stamp,
        "only Room B agent should replan; Room A agent rehydrates without A*"
    );
    let new_fp = nav.fingerprint;
    let a = world.get::<NavAgent>(agent_a).expect("a");
    assert_eq!(
        a.planned,
        agents::plan_key(new_fp, Vec3::new(-3.0, 0.0, 0.0))
    );
    assert!(!a.corridor.is_empty());

    // Without Agent B, shifting the obstacle inside Room B preserves polygon count and causes zero
    // A* searches (`search.stamp()` delta == 0).
    world.despawn(agent_b).expect("alive");
    let polys_mid = world
        .resource::<Navigation>()
        .expect("stepped")
        .mesh
        .as_ref()
        .expect("baked")
        .polygons
        .len();
    let stamp_mid = world
        .resource::<Navigation>()
        .expect("stepped")
        .search
        .stamp();
    world
        .get_mut::<Transform>(blocker)
        .expect("alive")
        .translation
        .x = 6.5;
    step_navigation(&mut world);
    let nav = world.resource::<Navigation>().expect("stepped");
    let expected_zero = if nav.mesh.as_ref().expect("baked").polygons.len() != polys_mid {
        0
    } else {
        stamp_mid
    };
    assert_eq!(
        nav.search.stamp(),
        expected_zero,
        "Room A agent remapped with zero A* searches"
    );
    for _ in 0..512 {
        step_navigation(&mut world);
        if world.get::<NavAgent>(agent_a).expect("a").arrived {
            break;
        }
    }
    assert!(world.get::<NavAgent>(agent_a).expect("a").arrived);
}

/// An agent's corridor re-funnels taut on steady ticks, recovers from a 1-polygon lateral push
/// without A*, replans when pushed 2+ polygons away, and never reallocates its vectors.
#[test]
fn corridor_recovers_from_lateral_push_and_allocates_nothing() {
    let mut world = World::seeded(23);
    floor(&mut world, 16.0);
    // Central wall with a gap at z > 2, plus side pillars to create multiple adjacent polygons.
    solid(
        &mut world,
        Vec3::new(0.0, 1.0, -3.0),
        Vec3::new(0.5, 2.0, 10.0),
        Quat::IDENTITY,
    );
    solid(
        &mut world,
        Vec3::new(-4.5, 1.0, -3.5),
        Vec3::new(1.0, 2.0, 1.0),
        Quat::IDENTITY,
    );
    solid(
        &mut world,
        Vec3::new(-4.5, 1.0, 1.5),
        Vec3::new(1.0, 2.0, 1.0),
        Quat::IDENTITY,
    );
    volume(&mut world, Vec3::ZERO, Vec3::new(18.0, 4.0, 18.0));

    let from = Vec3::new(-2.5, 0.0, -5.0);
    let to = Vec3::new(4.0, 0.0, -5.0);
    let agent = walker(&mut world, from, to);
    step_navigation(&mut world);

    let mesh = world
        .resource::<Navigation>()
        .expect("stepped")
        .mesh
        .clone()
        .expect("baked");
    let first = world.get::<NavAgent>(agent).expect("agent");
    let corners_ptr = first.corners.as_ptr();
    let corridor_ptr = first.corridor.as_ptr();
    let initial_corridor = first.corridor.clone();
    assert!(initial_corridor.len() >= 3, "{initial_corridor:?}");
    let stamp = world
        .resource::<Navigation>()
        .expect("stepped")
        .search
        .stamp();

    // Steady ticks: zero searches and zero reallocations.
    for _ in 0..8 {
        step_navigation(&mut world);
        let a = world.get::<NavAgent>(agent).expect("agent");
        assert_eq!(a.corners.as_ptr(), corners_ptr);
        assert_eq!(a.corridor.as_ptr(), corridor_ptr);
    }
    assert_eq!(
        world
            .resource::<Navigation>()
            .expect("stepped")
            .search
            .stamp(),
        stamp,
        "steady ticks should not run A*"
    );

    // Find a polygon 1 portal away from `corridor[0]` that is not itself in `corridor`.
    let current = world
        .get::<NavAgent>(agent)
        .expect("agent")
        .corridor
        .clone();
    let [p0, p1] = mesh.polygons[current[0] as usize].portals;
    let adjacent = (p0..p1)
        .map(|p| mesh.portals[p as usize].to)
        .find(|poly| !current.contains(poly))
        .expect("a neighbor polygon outside the corridor");
    let adj_mid = mesh.middle(adjacent);
    let adj_pos = Vec3::new(adj_mid.x, mesh.floor_in(adjacent, adj_mid), adj_mid.y);
    world
        .get_mut::<Transform>(agent)
        .expect("alive")
        .translation = adj_pos.as_dvec3();
    step_navigation(&mut world);

    assert_eq!(
        world
            .resource::<Navigation>()
            .expect("stepped")
            .search
            .stamp(),
        stamp,
        "1-polygon lateral push recovers via portal prepend without A*"
    );
    let recovered = world.get::<NavAgent>(agent).expect("agent");
    assert_eq!(recovered.corridor[0], adjacent);
    assert_eq!(recovered.corners.as_ptr(), corners_ptr);
    assert_eq!(recovered.corridor.as_ptr(), corridor_ptr);
    assert_eq!(recovered.corner, 0);

    // Find a polygon at least 2 portals away from every polygon in the current corridor.
    let current = recovered.corridor.clone();
    let far = (0..mesh.polygons.len() as u32)
        .find(|&poly| {
            !current.contains(&poly)
                && current
                    .iter()
                    .all(|&c| mesh.portal_between(poly, c).is_none())
        })
        .expect("a polygon 2+ steps off the corridor");
    let far_mid = mesh.middle(far);
    let far_pos = Vec3::new(far_mid.x, mesh.floor_in(far, far_mid), far_mid.y);
    world
        .get_mut::<Transform>(agent)
        .expect("alive")
        .translation = far_pos.as_dvec3();
    step_navigation(&mut world);

    assert_eq!(
        world
            .resource::<Navigation>()
            .expect("stepped")
            .search
            .stamp(),
        stamp + 1,
        "2+ polygons off corridor triggers A* replan"
    );
    let replanned = world.get::<NavAgent>(agent).expect("agent");
    assert_eq!(replanned.corridor[0], far);
    assert_eq!(replanned.corners.as_ptr(), corners_ptr);
    assert_eq!(replanned.corridor.as_ptr(), corridor_ptr);

    // Rollback `clone_from` reuses both `corners` and `corridor` buffers in-place.
    let snapshot = world.clone();
    step_navigation(&mut world);
    let before_corners = world
        .get::<NavAgent>(agent)
        .expect("agent")
        .corners
        .as_ptr();
    let before_corridor = world
        .get::<NavAgent>(agent)
        .expect("agent")
        .corridor
        .as_ptr();
    world.clone_from(&snapshot);
    let restored = world.get::<NavAgent>(agent).expect("agent");
    assert_eq!(restored.corners.as_ptr(), before_corners);
    assert_eq!(restored.corridor.as_ptr(), before_corridor);
}

/// `walk` snaps already off-mesh walkers back onto the navmesh unboundedly, and keeps walkers
/// stepping off a stacked platform edge on their own floor instead of sticking or dropping.
#[test]
fn walk_snaps_off_mesh_unbounded_and_keeps_stacked_platform_walkers_on_floor() {
    let mut world = World::seeded(24);
    stacked(&mut world);
    let mesh = baked(&mut world);

    // Off-mesh far outside the volume: `nearest_unbounded` and `walk` snap onto the mesh.
    let far = Vec3::new(50.0, 0.0, 0.0);
    assert_eq!(mesh.floor_under(far), None);
    let (_, snapped) = mesh.nearest_unbounded(far).expect("snaps unbounded");
    assert!(
        near(snapped.x, 9.5, 1e-4) && near(snapped.y, 0.0, 1e-4),
        "{snapped}"
    );
    let walked_off = agents::walk(Some(&mesh), far, Vec2::new(-0.1, 0.0));
    assert!(
        near(walked_off.x, 9.5, 1e-4) && near(walked_off.y, 0.0, 1e-4),
        "snapped onto mesh edge: {walked_off}"
    );

    // Off-mesh with Y standing height preserved when within standing range of the floor.
    let off_high = Vec3::new(11.0, 0.8, 0.0);
    assert_eq!(mesh.floor_under(off_high), None);
    let walked_standing = agents::walk(Some(&mesh), off_high, Vec2::new(-0.1, 0.0));
    assert!(near(walked_standing.x, 9.5, 1e-4), "{walked_standing}");
    assert!(
        near(walked_standing.y, 0.8, 1e-4),
        "preserves standing Y: {walked_standing}"
    );

    // Stacked platform edge (platform top y = 3.0, west eroded edge at x = -1.5, ground below at y = 0).
    let on_platform = Vec3::new(-1.45, 3.0, 0.0);
    let platform_floor = mesh.floor_under(on_platform).expect("standing on platform");
    assert!(near(platform_floor, 3.0, 0.1), "{platform_floor}");
    // Step diagonally off the west edge of the platform over the ground below.
    let slid = agents::walk(Some(&mesh), on_platform, Vec2::new(-0.3, 0.25));
    assert!(
        near(slid.y, platform_floor, mesh.step_height),
        "must stay on platform floor, not drop to ground: {slid}"
    );
    assert!(
        slid.z > on_platform.z + 0.1,
        "must slide along platform edge rather than sticking: {slid}"
    );
    assert!(slid.x >= -1.5 - 1e-4, "kept on eroded platform: {slid}");

    // Unbounded `nearest_on_floor` far horizontally off the platform still picks the platform floor,
    // never the ground directly underneath.
    let (_, plat_snap) = mesh
        .nearest_on_floor(Vec3::new(-9.0, platform_floor, 0.0), platform_floor, 0.05)
        .expect("platform floor found");
    assert!(
        near(plat_snap.y, platform_floor, mesh.step_height),
        "must stay on platform floor: {plat_snap}"
    );
    assert!(
        plat_snap.x >= -2.0,
        "snapped to platform, not ground: {plat_snap}"
    );
}

/// Taking a snapshot right before moving or removing a static collider, restoring it with a fresh
/// `Navigation::default()` (as on lockstep join or snapshot load), applying the same collider edit,
/// and stepping produces bit-for-bit identical world hashes vs the live un-restored run.
#[test]
fn rebake_after_snapshot_restore_matches_live_run_bit_for_bit() {
    let mut live = World::seeded(25);
    solid(
        &mut live,
        Vec3::new(0.0, -0.5, 0.0),
        Vec3::new(24.0, 1.0, 12.0),
        Quat::IDENTITY,
    );
    // Dividing wall between Room A (x < 0) and Room B (x > 0).
    solid(
        &mut live,
        Vec3::new(0.0, 1.5, 0.0),
        Vec3::new(0.5, 3.0, 14.0),
        Quat::IDENTITY,
    );
    // Pillar in Room A that forces a multi-corner corridor around it; removing it later opens a
    // shortcut while Agent A's existing corridor remains valid.
    let shortcut_pillar = solid(
        &mut live,
        Vec3::new(-6.0, 1.0, 0.0),
        Vec3::new(1.5, 2.0, 4.0),
        Quat::IDENTITY,
    );
    // Movable obstacle in Room B.
    let distant_wall = solid(
        &mut live,
        Vec3::new(6.0, 1.0, 3.5),
        Vec3::new(1.5, 2.0, 2.0),
        Quat::IDENTITY,
    );
    volume(&mut live, Vec3::ZERO, Vec3::new(26.0, 4.0, 14.0));

    let agent_a = walker(
        &mut live,
        Vec3::new(-9.0, 0.0, 0.0),
        Vec3::new(-3.0, 0.0, 0.0),
    );
    let agent_b = walker(
        &mut live,
        Vec3::new(3.0, 0.0, 0.0),
        Vec3::new(9.0, 0.0, 0.0),
    );
    for _ in 0..4 {
        step_navigation(&mut live);
    }

    // Case 1: move a distant wall in Room B right after a snapshot restore (fresh `Navigation`).
    let mut restored_move = live.clone();
    restored_move.insert_resource(Navigation::default());
    for world in [&mut live, &mut restored_move] {
        world
            .get_mut::<Transform>(distant_wall)
            .expect("alive")
            .translation
            .z = 0.0;
    }
    for tick in 0..20 {
        step_navigation(&mut live);
        step_navigation(&mut restored_move);
        assert_eq!(
            live.hash(),
            restored_move.hash(),
            "distant-wall move parity failed at tick {tick}"
        );
    }

    // Case 2: remove the pillar in Room A (opening a shortcut while Agent A's path stays valid)
    // right after a snapshot restore with `Navigation::default()`.
    let mut restored_shortcut = live.clone();
    restored_shortcut.insert_resource(Navigation::default());
    for world in [&mut live, &mut restored_shortcut] {
        world.despawn(shortcut_pillar).expect("alive");
    }
    for tick in 0..240 {
        step_navigation(&mut live);
        step_navigation(&mut restored_shortcut);
        assert_eq!(
            live.hash(),
            restored_shortcut.hash(),
            "shortcut-removal parity failed at tick {tick}"
        );
        if live.get::<NavAgent>(agent_a).expect("a").arrived
            && live.get::<NavAgent>(agent_b).expect("b").arrived
        {
            break;
        }
    }
    assert!(live.get::<NavAgent>(agent_a).expect("a").arrived);
    assert!(live.get::<NavAgent>(agent_b).expect("b").arrived);
}
