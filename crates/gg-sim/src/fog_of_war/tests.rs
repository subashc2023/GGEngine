//! Fog of war, tested: what sights explore and clip.

use gg_core::math::{DVec3, Vec2, Vec3};

use super::*;
use crate::{Tile, Transform};

/// A map `columns` by `rows` of floor at `transform`, fogged by `fog`.
fn fogged(
    world: &mut World,
    columns: usize,
    rows: usize,
    transform: Transform,
    fog: FogOfWar,
) -> Entity {
    let map = TileMap {
        tiles: vec![".".repeat(columns); rows],
        legend: vec![Tile::new('.', 0)].into(),
        ..TileMap::default()
    };
    world.spawn((transform, map, fog))
}

fn at(x: f64, y: f64) -> Transform {
    Transform::from_translation(DVec3::new(x, y, 0.0))
}

/// A sight explores the tiles whose middles are within its radius, in its groups alone, and a map
/// scaled up takes it in fewer tiles.
#[test]
fn sights_explore_the_tiles_within_their_radius() {
    let mut world = World::seeded(1);
    let map = fogged(&mut world, 6, 4, at(0.0, 0.0), FogOfWar::default());
    world.spawn((
        at(2.5, -1.5),
        Sight {
            radius: 1.0,
            groups: 1,
        },
    ));
    let only = FogOfWar {
        sees: 2,
        ..FogOfWar::default()
    };
    let other = fogged(&mut world, 6, 4, at(100.0, 0.0), only);
    world.spawn((
        at(102.5, -1.5),
        Sight {
            radius: 1.0,
            groups: 1,
        },
    ));
    let mut scaled = Transform::from_translation(DVec3::new(0.0, 50.0, 0.0));
    scaled.scale = Vec3::new(2.0, 2.0, 1.0);
    let big = fogged(&mut world, 3, 2, scaled, FogOfWar::default());
    world.spawn((
        at(3.0, 47.0),
        Sight {
            radius: 2.0,
            groups: 1,
        },
    ));
    explore(&mut world);
    let explored = |entity| {
        world
            .get::<FogOfWar>(entity)
            .expect("fogged")
            .explored
            .clone()
    };
    assert_eq!(explored(map), ["  #   ", " ###  ", "  #   ", "      "]);
    assert!(
        explored(other).is_empty(),
        "a sight in groups it doesn't see"
    );
    assert_eq!(
        explored(big),
        [" # ", "###"],
        "a tile of the doubled map is two units"
    );
    let fog = world.get::<FogOfWar>(map).expect("fogged");
    assert!(fog.is_explored(2, 0) && !fog.is_explored(0, 0) && !fog.is_explored(9, 9));
}

/// Exploring keeps what's explored, and mends a row written by hand.
#[test]
fn exploring_keeps_what_was_explored() {
    let mut world = World::seeded(1);
    let fog = FogOfWar {
        explored: vec!["#".into(), "é#".into()],
        ..FogOfWar::default()
    };
    let map = fogged(&mut world, 3, 3, at(0.0, 0.0), fog);
    let sight = world.spawn((
        at(2.5, -2.5),
        Sight {
            radius: 0.5,
            groups: 1,
        },
    ));
    explore(&mut world);
    let explored = |world: &World| world.get::<FogOfWar>(map).expect("fogged").explored.clone();
    assert_eq!(explored(&world), ["#  ", " # ", "  #"]);
    world
        .get_mut::<Transform>(sight)
        .expect("alive")
        .translation = DVec3::new(0.5, -2.5, 0.0);
    explore(&mut world);
    assert_eq!(
        explored(&world),
        ["#  ", " # ", "# #"],
        "the old tile stays explored"
    );
    explore(&mut world);
    assert_eq!(explored(&world), ["#  ", " # ", "# #"]);
}

/// Marking clips at the map's edges, and a radius or place that isn't finite marks nothing.
#[test]
fn marking_clips_at_the_edges() {
    let mut states = vec![UNSEEN; 6];
    mark(&mut states, 3, Vec2::new(0.2, -0.2), 1.5);
    assert_eq!(states, [SEEN, SEEN, UNSEEN, SEEN, UNSEEN, UNSEEN]);
    let mut states = vec![UNSEEN; 6];
    mark(&mut states, 3, Vec2::new(1.0, -1.0), f32::NAN);
    mark(&mut states, 3, Vec2::NAN, 2.0);
    mark(&mut states, 3, Vec2::new(1.0, -1.0), f32::INFINITY);
    assert_eq!(states, [UNSEEN; 6]);
}

/// A wide, sparse map whose dense grid exceeds [`MOST_TILES`] is skipped without expanding.
#[test]
fn wide_sparse_map_skips_dense_fog_expansion() {
    let mut world = World::seeded(1);
    let mut tiles = vec![String::new(); 8192];
    tiles[0] = ".".repeat(8192);
    let map = TileMap {
        tiles,
        legend: vec![Tile::new('.', 0)].into(),
        ..TileMap::default()
    };
    let entity = world.spawn((at(0.0, 0.0), map, FogOfWar::default()));
    world.spawn((at(0.5, -0.5), Sight::default()));
    explore(&mut world);
    let fog = world.get::<FogOfWar>(entity).expect("fogged");
    assert!(fog.explored.is_empty());
}
