//! 2D navigation's tests: tile maps' walls, paths and agents in the XY plane, re-bakes, and its
//! reference hash.

use gg_core::math::{DVec3, Vec2, Vec3};

use super::*;
use crate::{CharacterController2D, Tile};

/// Two rooms a wall apart, joined by the row along the bottom. The map's top left is at the origin,
/// so its tiles span x from 0 to 9 and y from 0 down to -6.
const ROOMS: [&str; 6] = [
    "#########",
    "#   #   #",
    "#   #   #",
    "#   #   #",
    "#       #",
    "#########",
];

/// A static tile map of `rows`, `#` solid, at the origin.
fn map(world: &mut World, rows: &[&str]) -> Entity {
    let map = TileMap {
        tiles: rows.iter().map(|row| (*row).to_owned()).collect(),
        legend: vec![Tile::new('#', 0).solid(), Tile::new(' ', 1)].into(),
        ..TileMap::default()
    };
    let body = RigidBody2D {
        body_type: BodyType::Static,
        ..RigidBody2D::default()
    };
    world.spawn((Transform::IDENTITY, body, map))
}

/// A 2D volume over `rows`' tiles, of the defaults' agent and cells.
fn volume(world: &mut World, rows: &[&str]) -> Entity {
    let size = Vec2::new(rows[0].len() as f32, rows.len() as f32);
    let placed = Transform {
        translation: DVec3::new(f64::from(size.x) / 2.0, -f64::from(size.y) / 2.0, 0.0),
        ..Transform::IDENTITY
    };
    let volume = NavMeshVolume2D {
        size,
        ..NavMeshVolume2D::default()
    };
    world.spawn((placed, volume))
}

/// The world of `rows`, its map and volume.
fn rooms(rows: &[&str]) -> World {
    let mut world = World::default();
    map(&mut world, rows);
    volume(&mut world, rows);
    world
}

/// Whether `point` is in a solid tile of `rows`.
fn in_wall(rows: &[&str], point: Vec2) -> bool {
    let Some(tile) = TileMap::tile_at(point) else {
        return false;
    };
    let row = rows.get(tile.y as usize).copied().unwrap_or_default();
    row.chars().nth(tile.x as usize) == Some('#')
}

/// Whether the way from `from` through `corners` stays out of `rows`' walls, by samples a 64th of a
/// unit apart.
fn clear_of_walls(rows: &[&str], from: Vec2, corners: &[Vec3]) -> bool {
    let mut at = from;
    for corner in corners {
        let to = corner.truncate();
        let steps = (at.distance(to) * 64.0).ceil() as u32;
        for step in 0..=steps {
            if in_wall(rows, at.lerp(to, step as f32 / steps.max(1) as f32)) {
                return false;
            }
        }
        at = to;
    }
    true
}

/// A walker in the XY plane at `at`, heading for `to`, moved by its transform.
fn walker(world: &mut World, at: Vec3, to: Vec3) -> Entity {
    let placed = Transform {
        translation: at.as_dvec3(),
        ..Transform::IDENTITY
    };
    let agent = NavAgent {
        destination: Some(to),
        speed: 3.0,
        radius: 0.25,
        ..NavAgent::default()
    };
    world.spawn((placed, agent))
}

/// A tile map's solid tiles bake out: the navmesh covers the rooms' floors and none of the walls.
///
/// The cells are a quarter of a tile, and the agent's radius erodes one cell beside each wall.
#[test]
fn a_tile_maps_walls_bake_out_of_the_navmesh() {
    let mut world = rooms(&ROOMS);
    let mesh = baked(&mut world);
    assert_eq!(
        mesh.min,
        Vec3::new(0.0, 0.0, -6.0),
        "the XY plane, as X and Z"
    );
    let on = |x: f32, y: f32| mesh.nearest(to_nav(Vec3::new(x, y, 0.0)), 0.0).is_some();
    assert!(on(2.0, -2.5), "a room's middle");
    assert!(on(4.5, -4.5), "the way between the rooms");
    assert!(!on(4.5, -2.5), "the wall between them");
    assert!(!on(0.5, -2.5), "the outer wall");
    assert!(!on(1.1, -2.5), "within the agent's radius of the wall");
    assert!(on(1.4, -2.5), "past it");
}

/// The path between the rooms goes down round the wall, along the bottom row, and back up.
#[test]
fn paths_go_round_a_tile_maps_walls() {
    let mut world = rooms(&ROOMS);
    let (from, to) = (Vec3::new(2.0, -1.5, 3.0), Vec3::new(7.0, -1.5, 3.0));
    let corners = world.find_path(from, to).expect("a path");
    assert_eq!(corners.last(), Some(&Vec3::new(7.0, -1.5, 0.0)), "at z 0");
    assert!(corners.len() >= 3, "it turns: {corners:?}");
    assert!(
        clear_of_walls(&ROOMS, from.truncate(), &corners),
        "{corners:?}"
    );
    assert!(corners.iter().all(|corner| corner.z == 0.0));
    let lowest = corners.iter().map(|corner| corner.y).fold(0.0, f32::min);
    assert!(lowest < -4.0, "down to the bottom row: {corners:?}");

    let mut walled = rooms(&["#####", "# # #", "#####"]);
    let none = walled.find_path(Vec3::new(1.5, -1.5, 0.0), Vec3::new(3.5, -1.5, 0.0));
    assert_eq!(none, None, "no way between rooms walled apart");
}

/// An agent moved by its transform walks round the wall to its destination, never into a wall, and
/// keeps its z.
#[test]
fn an_agent_walks_round_the_wall_keeping_its_z() {
    let mut world = rooms(&ROOMS);
    let to = Vec3::new(7.0, -1.5, 0.0);
    let agent = walker(&mut world, Vec3::new(2.0, -1.5, 2.0), to);
    for _ in 0..512 {
        step_navigation(&mut world);
        let at = world.get::<Transform>(agent).expect("placed").translation;
        assert!(!in_wall(&ROOMS, at.as_vec3().truncate()), "{at}");
        assert_eq!(at.z, 2.0, "its own z");
    }
    let arrived = world.get::<NavAgent>(agent).expect("an agent");
    assert!(arrived.arrived);
    assert_eq!(arrived.destination, Some(to), "as set");
    assert!(arrived.corners.iter().all(|corner| corner.z == 0.0));
    let at = world.get::<Transform>(agent).expect("placed").translation;
    assert!(
        at.as_vec3().truncate().distance(to.truncate()) <= 0.1,
        "{at}"
    );
}

/// Physics moves a 2D agent through its character controller first, otherwise its rigid body.
#[test]
fn a_2d_character_takes_its_agents_velocity() {
    let mut world = rooms(&ROOMS);
    let from = Vec3::new(2.0, -3.5, 0.0);
    let agent = walker(&mut world, from, Vec3::new(2.0, -1.5, 0.0));
    let character = CharacterController2D {
        gravity: 0.0,
        ..CharacterController2D::default()
    };
    world.insert(agent, character).expect("alive");
    world.insert(agent, RigidBody2D::default()).expect("alive");
    let body = |world: &World| world.get::<RigidBody2D>(agent).expect("body").velocity;
    step_navigation(&mut world);
    let velocity = world.get::<NavAgent>(agent).expect("an agent").velocity;
    let moved = world
        .get::<CharacterController2D>(agent)
        .expect("a character");
    assert_eq!(
        velocity,
        Vec3::new(0.0, 3.0, 0.0),
        "straight up, at its speed"
    );
    assert_eq!(moved.velocity, Vec2::new(0.0, 3.0));
    assert_eq!(body(&world), Vec2::ZERO, "the character takes precedence");
    assert_eq!(
        world.get::<Transform>(agent).expect("placed").translation,
        from.as_dvec3()
    );

    world.remove::<CharacterController2D>(agent).expect("alive");
    world
        .get_mut::<NavAgent>(agent)
        .expect("an agent")
        .destination = Some(from + Vec3::X);
    step_navigation(&mut world);
    assert_eq!(body(&world), Vec2::new(3.0, 0.0));
    assert_eq!(
        world.get::<Transform>(agent).expect("placed").translation,
        from.as_dvec3()
    );
    world
        .get_mut::<NavAgent>(agent)
        .expect("an agent")
        .destination = None;
    step_navigation(&mut world);
    assert_eq!(
        body(&world),
        Vec2::ZERO,
        "stopped when the destination clears"
    );
}

/// Opening a door in the wall bakes again, and the path goes through it. A step with nothing
/// changed keeps the navmesh.
#[test]
fn a_door_opened_in_a_tile_map_bakes_again() {
    let mut world = World::default();
    let rooms = map(&mut world, &ROOMS);
    volume(&mut world, &ROOMS);
    let (from, to) = (Vec3::new(2.0, -1.5, 0.0), Vec3::new(7.0, -1.5, 0.0));
    let around = world.find_path(from, to).expect("a path");
    let baked_first = navmesh_of(&world);
    step_navigation(&mut world);
    assert_eq!(
        navmesh_of(&world),
        baked_first,
        "kept while nothing changed"
    );

    let map = world.get_mut::<TileMap>(rooms).expect("a map");
    map.tiles[1] = "#       #".to_owned();
    let through = world.find_path(from, to).expect("a path");
    assert_ne!(navmesh_of(&world), baked_first, "baked again");
    assert_eq!(through, vec![to], "straight through the door");
    assert!(around.len() > through.len());
}

/// The least ID wins either way round. A second step keeps the winner without another warning.
#[test]
fn of_a_2d_and_a_3d_volume_the_least_ids_bakes() {
    for flat_first in [true, false] {
        let logged = crate::testing::logged();
        let mut world = World::seeded(7);
        map(&mut world, &ROOMS);
        let mut volumes = [0, 1].map(|_| world.spawn(Transform::IDENTITY));
        volumes.sort_by_key(|&entity| world.id(entity));
        let [low, high] = volumes;
        let (flat, solid) = if flat_first { (low, high) } else { (high, low) };
        world
            .insert(flat, NavMeshVolume2D::default())
            .expect("alive");
        world
            .insert(solid, NavMeshVolume::default())
            .expect("alive");
        let mesh = baked(&mut world);
        assert_eq!(
            mesh.min.y == 0.0,
            flat_first,
            "flat at height 0, a 3D box below"
        );
        step_navigation(&mut world);
        let nav = world.resource::<Navigation>().expect("stepped");
        assert_eq!(nav.volume, world.id(low));
        assert_eq!(nav.flat, flat_first);
        let codes: Vec<_> = logged
            .codes
            .try_iter()
            .filter(|code| !code.is_empty())
            .collect();
        assert_eq!(codes, ["navigation.volumes"]);
    }
}

/// The world's navmesh, once navigation has stepped.
fn baked(world: &mut World) -> Arc<NavMesh> {
    step_navigation(world);
    let navigation = world.resource::<Navigation>().expect("stepped");
    navigation.mesh.clone().expect("baked")
}

/// Four walkers swapping corners of the rooms, round the wall and each other, hash as their
/// reference says, bit for bit on every platform.
#[test]
fn navigation_in_2d_hashes_as_its_reference_says() {
    let logged = crate::testing::logged();
    let mut world = World::seeded(7);
    map(&mut world, &ROOMS);
    volume(&mut world, &ROOMS);
    let ends = [
        (Vec3::new(1.6, -1.6, 0.0), Vec3::new(7.4, -3.4, 0.0)),
        (Vec3::new(7.4, -3.4, 0.0), Vec3::new(1.6, -1.6, 0.0)),
        (Vec3::new(1.6, -4.4, 0.0), Vec3::new(7.4, -1.6, 0.0)),
        (Vec3::new(7.4, -1.6, 0.0), Vec3::new(1.6, -4.4, 0.0)),
    ];
    let agents: Vec<Entity> = ends
        .iter()
        .map(|&(from, to)| walker(&mut world, from, to))
        .collect();
    for _ in 0..768 {
        step_navigation(&mut world);
    }
    let codes: Vec<String> = logged
        .codes
        .try_iter()
        .filter(|code| !code.is_empty())
        .collect();
    assert!(codes.is_empty(), "{codes:?}");
    for &agent in &agents {
        let at = world.get::<Transform>(agent).expect("placed").translation;
        assert!(!in_wall(&ROOMS, at.as_vec3().truncate()), "{at}");
        assert!(
            world.get::<NavAgent>(agent).expect("an agent").arrived,
            "{at}"
        );
    }
    let content = world.hash().content;
    assert_eq!(content, 0x7b1c_76bb_4e1f_3ece, "{content:#018x}");
}

/// Disconnected 2D rooms short-circuit A* in a single search step via `islands`.
#[test]
fn disconnected_2d_islands_short_circuit_in_one_search_step() {
    const SPLIT: [&str; 9] = [
        "###############",
        "#  #   #      #",
        "#      #      #",
        "#  #   #      #",
        "#      #      #",
        "#  #   #      #",
        "#      #      #",
        "#  #   #      #",
        "###############",
    ];
    let mut world = rooms(&SPLIT);
    let mesh = baked(&mut world);
    assert_eq!(mesh.islands.len(), mesh.polygons.len());
    let left = Vec3::new(1.5, -1.5, 0.0);
    let right = Vec3::new(11.5, -4.5, 0.0);
    let mut snap_steps = 0;
    let (lp, _) = mesh
        .nearest_counted(to_nav(left), mesh.height, &mut snap_steps)
        .expect("left on mesh");
    let (rp, _) = mesh
        .nearest_counted(to_nav(right), mesh.height, &mut snap_steps)
        .expect("right on mesh");
    assert_ne!(mesh.islands[lp as usize], mesh.islands[rp as usize]);
    let left_polys = mesh
        .islands
        .iter()
        .filter(|&&id| id == mesh.islands[lp as usize])
        .count();
    assert!(left_polys >= 5, "left island has {left_polys} polygons");

    let (path, steps) = world.find_path_within(left, right, false, None);
    assert_eq!(path, None);
    assert_eq!(steps, snap_steps + 1);
}
