//! Fog of war, tested: what sights explore, what a frame finds seen and hides, and the fog's runs.

use gg_core::math::{DVec3, Vec2, Vec3};

use super::*;
use crate::interpolation::Past;
use crate::placed::Placements;
use crate::{Sprite, Tile};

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
        legend: vec![Tile::new('.', 0)],
        ..TileMap::default()
    };
    world.spawn((transform, map, fog))
}

fn at(x: f64, y: f64) -> Transform {
    Transform::from_translation(DVec3::new(x, y, 0.0))
}

/// What a frame of `world` finds of its fog, drawn as the tick left it.
fn found(world: &World, shown: bool) -> Fogs {
    let past = Past::default();
    let placed = Placements::of(world, &past, 1.0);
    let drawn = DrawnTransforms::new(world, &past, &placed, 1.0, DVec3::ZERO).expect("transforms");
    let mut fogs = Fogs {
        shown,
        ..Fogs::default()
    };
    fogs.find(&drawn);
    fogs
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

/// A frame finds tiles seen where sights draw, dims those explored, hides [`HideInFog`] entities
/// on tiles not seen with what they carry, and shows those off every map.
#[test]
fn frames_find_whats_seen_and_hide_the_rest() {
    let mut world = World::seeded(1);
    let fog = FogOfWar {
        explored: vec!["##  ".into()],
        ..FogOfWar::default()
    };
    let map = fogged(&mut world, 4, 1, at(0.0, 0.0), fog);
    world.spawn((
        at(0.5, -0.5),
        Sight {
            radius: 0.5,
            groups: 1,
        },
    ));
    let sprite = Sprite::default();
    let near = world.spawn((at(0.5, -0.5), sprite, HideInFog));
    let far = world.spawn((at(3.5, -0.5), sprite, HideInFog));
    let carried = world.spawn((at(0.0, 0.0), sprite));
    world.set_parent(carried, Some(far)).expect("alive");
    let away = world.spawn((at(50.0, 50.0), sprite, HideInFog));
    let fogs = found(&world, true);
    assert!(!fogs.hides(near), "on a tile seen");
    assert!(
        fogs.hides(far) && fogs.hides(carried),
        "on a tile unseen, with what it carries"
    );
    assert!(!fogs.hides(away), "on no map");
    assert!(fogs.seen(Vec3::new(0.5, -0.5, 0.0)) && !fogs.seen(Vec3::new(1.5, -0.5, 0.0)));
    let mut runs = Vec::new();
    fogs.draw(|fogged, run, sprite| {
        assert_eq!(fogged.id, world.id(map).expect("alive").get());
        let middle = run.w_axis.truncate().truncate();
        runs.push((middle, run.x_axis.x, sprite.color));
    });
    let fog = FogOfWar::default();
    assert_eq!(
        runs,
        [
            (Vec2::new(1.5, -0.5), 1.0, fog.remembered),
            (Vec2::new(3.0, -0.5), 2.0, fog.hidden),
        ],
        "the seen tile draws no fog; the explored one dims; the rest are dark, as one run"
    );
    let stopped = found(&world, false);
    assert!(
        stopped.maps.is_empty() && !stopped.hides(far),
        "a stopped game has no fog"
    );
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
