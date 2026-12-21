//! Flow fields' tests: distances along the navmesh, crowds following one field round walls and
//! settling, fields shared and let go, copies stepping alike, and a reference hash.

use gg_core::math::{DVec3, Vec2, Vec3};

use super::flow::{Fields, Way};
use super::*;
use crate::Tile;

/// A room with a pillar, and a wall with a gap at the bottom right. The map's top left is at the
/// origin, so its tiles span x from 0 to 16 and y from 0 down to -9.
const ARENA: [&str; 9] = [
    "################",
    "#              #",
    "#   ##   #     #",
    "#   ##   #     #",
    "#        #     #",
    "#        #     #",
    "#        #     #",
    "#              #",
    "################",
];

/// A pocket no way reaches: walled in on the right.
const POCKET: [&str; 5] = [
    "#########",
    "#   #   #",
    "#   #   #",
    "#   #   #",
    "#########",
];

/// The world of `rows`: a static tile map, `#` solid, at the origin, and a 2D volume over it.
fn world_of(rows: &[&str], seed: u64) -> World {
    let mut world = World::seeded(seed);
    let map = TileMap {
        tiles: rows.iter().map(|row| (*row).to_owned()).collect(),
        legend: vec![Tile::new('#', 0).solid(), Tile::new(' ', 1)].into(),
        ..TileMap::default()
    };
    let body = RigidBody2D {
        body_type: BodyType::Static,
        ..RigidBody2D::default()
    };
    world.spawn((Transform::IDENTITY, body, map));
    let size = Vec2::new(rows[0].len() as f32, rows.len() as f32);
    let placed = Transform {
        translation: DVec3::new(f64::from(size.x) / 2.0, -f64::from(size.y) / 2.0, 0.0),
        ..Transform::IDENTITY
    };
    let volume = NavMeshVolume2D {
        size,
        ..NavMeshVolume2D::default()
    };
    world.spawn((placed, volume));
    world
}

/// Whether `point` is inside `rows`' solid tiles, not on their edge.
fn in_wall(rows: &[&str], point: Vec2) -> bool {
    let solid = |point: Vec2| {
        let Some(tile) = TileMap::tile_at(point) else {
            return false;
        };
        let row = rows.get(tile.y as usize).copied().unwrap_or_default();
        row.chars().nth(tile.x as usize) == Some('#')
    };
    let nudges = [(1.0, 1.0), (-1.0, 1.0), (1.0, -1.0), (-1.0, -1.0)];
    nudges
        .iter()
        .all(|&(x, y)| solid(point + Vec2::new(x, y) * 1e-4))
}

/// A flowing agent at `at`, heading for `to`, moved by its transform.
fn flower(world: &mut World, at: Vec2, to: Vec3) -> Entity {
    let placed = Transform {
        translation: at.extend(0.5).as_dvec3(),
        ..Transform::IDENTITY
    };
    let agent = NavAgent {
        destination: Some(to),
        speed: 3.0,
        radius: 0.2,
        stopping_distance: 0.2,
        flow: true,
        ..NavAgent::default()
    };
    world.spawn((placed, agent))
}

/// A block of `count` flowing agents in the arena's left room, heading for `to`.
fn crowd(world: &mut World, count: u32, to: Vec3) -> Vec<Entity> {
    (0..count)
        .map(|i| {
            let at = Vec2::new(1.6 + (i % 6) as f32 * 0.5, -4.6 - (i / 6) as f32 * 0.5);
            flower(world, at, to)
        })
        .collect()
}

/// How many fields `world`'s navigation keeps.
fn fields(world: &World) -> usize {
    let navigation = world.resource::<Navigation>().expect("stepped");
    navigation.fields.fields.len()
}

/// A field's distances are the ways along the navmesh: straight lines in sight of the goal, within
/// 3%, and round the wall as long as the shortest path, within 6%.
#[test]
fn a_fields_distances_are_the_ways_along_the_navmesh() {
    let mut world = world_of(&ARENA, 1);
    step_navigation(&mut world);
    let mesh = world
        .resource::<Navigation>()
        .expect("stepped")
        .mesh
        .clone();
    let mesh = mesh.expect("baked");
    let goal = Vec3::new(13.0, -2.0, 0.0);
    let mut kept = Fields::default();
    let field = kept.follow(&mesh, 1, to_nav(goal));
    assert_eq!(field.goal, Some(to_nav(goal)), "on the navmesh as it is");
    let distance = |at: Vec3| {
        let (cell, _) = mesh.cell_at(to_nav(at)).expect("on the navmesh");
        field.distance[cell as usize]
    };
    let within = |got: f32, want: f32, share: f32| (got - want).abs() <= want * share;
    for at in [Vec3::new(13.0, -7.0, 0.0), Vec3::new(10.5, -4.0, 0.0)] {
        let straight = at.distance(goal);
        assert!(
            within(distance(at), straight, 0.03),
            "{at}: {}",
            distance(at)
        );
    }
    // Either side of the wall, which the way goes round by its top or bottom.
    let (behind, goal) = (Vec3::new(8.0, -4.5, 0.0), Vec3::new(11.0, -4.5, 0.0));
    let field = kept.follow(&mesh, 4, to_nav(goal));
    let distance = |at: Vec3| {
        let (cell, _) = mesh.cell_at(to_nav(at)).expect("on the navmesh");
        field.distance[cell as usize]
    };
    let corners = world.find_path(behind, goal).expect("a path");
    let mut from = behind;
    let path: f32 = corners
        .iter()
        .map(|&corner| (from.distance(corner), from = corner).0)
        .sum();
    assert!(path > behind.distance(goal) * 2.0, "round the wall: {path}");
    // The path turns at the cells' corners, the field between their middles.
    assert!(
        within(distance(behind), path, 0.06),
        "{} {path}",
        distance(behind)
    );

    let mut world = world_of(&POCKET, 1);
    step_navigation(&mut world);
    let mesh = world
        .resource::<Navigation>()
        .expect("stepped")
        .mesh
        .clone();
    let mesh = mesh.expect("baked");
    let field = kept.follow(&mesh, 2, to_nav(Vec3::new(6.5, -2.5, 0.0)));
    let left = to_nav(Vec3::new(2.5, -2.5, 0.0));
    assert_eq!(
        field.way(&mesh, left),
        Way::None,
        "no way out of the pocket"
    );
    let off = kept.follow(&mesh, 3, to_nav(Vec3::new(30.0, -2.5, 0.0)));
    assert_eq!(off.goal, None, "farther than a unit off the navmesh");
    assert!(off.distance.is_empty());
}

/// A crowd sent to one point follows one field round the wall, never into a wall, and settles
/// round the point. Sent nowhere, it lets the field go.
#[test]
fn a_crowd_follows_one_field_round_the_wall_and_settles() {
    let logged = crate::testing::logged();
    let mut world = world_of(&ARENA, 3);
    let to = Vec3::new(13.0, -2.0, 0.0);
    let agents = crowd(&mut world, 36, to);
    for tick in 0..600 {
        step_navigation(&mut world);
        assert_eq!(fields(&world), 1, "one field for all, at {tick}");
        for &agent in &agents {
            let at = world.get::<Transform>(agent).expect("placed").translation;
            assert!(!in_wall(&ARENA, at.as_vec3().truncate()), "{at} at {tick}");
            assert_eq!(at.z, 0.5, "its own z");
        }
    }
    let codes: Vec<String> = logged
        .codes
        .try_iter()
        .filter(|code| !code.is_empty())
        .collect();
    assert!(codes.is_empty(), "{codes:?}");
    for &agent in &agents {
        let at = world.get::<Transform>(agent).expect("placed").translation;
        let flowing = world.get::<NavAgent>(agent).expect("an agent");
        assert!(flowing.arrived, "{at}");
        assert!(flowing.corners.is_empty(), "no path of its own");
        assert!(
            at.as_vec3().truncate().distance(to.truncate()) < 3.5,
            "{at}"
        );
    }
    let arrived = |world: &World, agent| world.get::<NavAgent>(agent).expect("an agent").arrived;
    let still = world
        .get::<Transform>(agents[0])
        .expect("placed")
        .translation;
    step_navigation(&mut world);
    let at = world
        .get::<Transform>(agents[0])
        .expect("placed")
        .translation;
    assert!(at.distance(still) < 1e-3, "settled: {still} to {at}");
    assert!(arrived(&world, agents[0]));

    for &agent in &agents[..18] {
        let flowing = world.get_mut::<NavAgent>(agent).expect("an agent");
        flowing.destination = Some(Vec3::new(2.0, -7.0, 0.0));
    }
    step_navigation(&mut world);
    assert_eq!(fields(&world), 2, "one for each destination");
    assert!(!arrived(&world, agents[0]), "on its way to the new one");
    for &agent in &agents {
        world
            .get_mut::<NavAgent>(agent)
            .expect("an agent")
            .destination = None;
    }
    step_navigation(&mut world);
    assert_eq!(fields(&world), 0, "let go");
}

/// A flowing agent waits at a wall and reaches its destination when a door opens.
#[test]
fn a_flowing_agent_waits_until_a_door_opens() {
    let mut world = world_of(&POCKET, 1);
    let at = Vec2::new(2.5, -2.5);
    let to = Vec3::new(6.5, -2.5, 0.0);
    let agent = flower(&mut world, at, to);
    for _ in 0..30 {
        step_navigation(&mut world);
    }
    let placed = world.get::<Transform>(agent).expect("placed").translation;
    assert_eq!(placed.truncate().as_vec2(), at);
    let flowing = world.get::<NavAgent>(agent).expect("an agent");
    assert!(!flowing.arrived);
    assert_eq!(flowing.velocity, Vec3::ZERO);

    // The destination stays the same. The changed map must invalidate the old field.
    let mut maps = world.query_mut::<&mut TileMap>();
    assert!(maps.next().expect("a map").set(4, 2, ' '));
    for _ in 0..128 {
        step_navigation(&mut world);
    }
    let placed = world.get::<Transform>(agent).expect("placed").translation;
    let flowing = world.get::<NavAgent>(agent).expect("an agent");
    assert!(flowing.arrived, "{placed}");
    assert!(placed.truncate().as_vec2().distance(to.truncate()) <= flowing.stopping_distance);
}

/// A copy of a world of flowing agents makes its fields anew and steps as its world does, bit for
/// bit, and so does a world brought back to the copy.
#[test]
fn a_copy_makes_its_fields_anew_and_steps_alike() {
    let mut world = world_of(&ARENA, 5);
    crowd(&mut world, 24, Vec3::new(13.0, -2.0, 0.0));
    for _ in 0..120 {
        step_navigation(&mut world);
    }
    assert_eq!(fields(&world), 1, "a field to rebuild");
    let copy = world.clone();
    assert_eq!(fields(&copy), 0, "no fields copied");
    let mut stepped = copy.clone();
    for _ in 0..120 {
        step_navigation(&mut world);
        step_navigation(&mut stepped);
    }
    assert_eq!(fields(&stepped), 1, "the copy rebuilt the field");
    assert_eq!(world.hash(), stepped.hash());
    let ahead = world.hash();
    world.clone_from(&copy);
    for _ in 0..120 {
        step_navigation(&mut world);
    }
    assert_eq!(world.hash(), ahead, "brought back, keeping its own fields");
}

/// A crowd of flowing agents crossing the arena both ways, round the pillar, the wall and each
/// other, hashes as its reference says, bit for bit on every platform.
#[test]
fn flow_fields_hash_as_their_reference_says() {
    let mut world = world_of(&ARENA, 9);
    let mut agents = crowd(&mut world, 24, Vec3::new(13.0, -2.0, 0.0));
    for i in 0..24 {
        let at = Vec2::new(11.6 + (i % 6) as f32 * 0.5, -1.6 - (i / 6) as f32 * 0.5);
        agents.push(flower(&mut world, at, Vec3::new(2.0, -7.0, 0.0)));
    }
    for _ in 0..600 {
        step_navigation(&mut world);
    }
    for &agent in &agents {
        let at = world.get::<Transform>(agent).expect("placed").translation;
        assert!(!in_wall(&ARENA, at.as_vec3().truncate()), "{at}");
    }
    let content = world.hash().content;
    assert_eq!(content, 0xb8bd_e75c_f683_984c, "{content:#018x}");
}
