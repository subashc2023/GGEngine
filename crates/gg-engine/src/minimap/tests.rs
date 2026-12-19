//! Minimaps, tested: where one sits, the area it shows, and what it draws.

use gg_core::math::{DVec3, Quat};
use gg_renderer::{Draws, Shaders, Textures};

use super::*;
use crate::canvas::Drawn;
use crate::font::Fonts;
use crate::interpolation::Past;
use crate::placed::Placements;
use crate::{Tile, World};

/// A minimap sits `margin` in from the corner or edge its anchor names.
#[test]
fn a_minimap_sits_in_from_its_anchor() {
    let minimap = Minimap::default();
    let [low, high] = rectangle(&minimap, 1920.0);
    assert_eq!(
        (low, high),
        (Vec2::new(636.0, 216.0), Vec2::new(936.0, 516.0)),
        "top right"
    );
    let bottom_left = Minimap {
        anchor: Vec2::new(0.0, 1.0),
        size: Vec2::new(200.0, 100.0),
        ..minimap
    };
    let [low, high] = rectangle(&bottom_left, 1920.0);
    assert_eq!(
        (low, high),
        (Vec2::new(-936.0, -516.0), Vec2::new(-736.0, -416.0))
    );
    let middle = Minimap {
        anchor: Vec2::splat(0.5),
        ..minimap
    };
    assert_eq!(
        rectangle(&middle, 1000.0),
        [Vec2::splat(-150.0), Vec2::splat(150.0)]
    );
}

/// A world with a 4 by 2 map whose top left is at (10, 0), a minimap, a marker, and a camera of
/// `height` at (12, -1).
fn mapped() -> World {
    let mut world = World::seeded(1);
    let map = TileMap {
        tiles: vec!["....".into(), ". ..".into()],
        legend: vec![Tile::new('.', 0)].into(),
        ..TileMap::default()
    };
    world.spawn((Transform::from_translation(DVec3::new(10.0, 0.0, 0.0)), map));
    world.spawn((Transform::IDENTITY, Minimap::default()));
    world.spawn((
        Transform::from_translation(DVec3::new(11.0, -1.0, 0.0)),
        MapMarker::default(),
    ));
    world
}

/// What `world`'s minimaps draw on the canvas, seen from `viewpoint`, and its area.
fn drawn(world: &World, viewpoint: Option<Viewpoint>) -> (usize, Option<(Vec2, Vec2)>) {
    let past = Past::default();
    let placed = Placements::of(world, &past, 1.0);
    let drawn_transforms = DrawnTransforms::new(world, &past, &placed, 1.0, DVec3::ZERO);
    let drawn_transforms = drawn_transforms.expect("transforms");
    let fogs = Fogs::default();
    let seen = Seen {
        drawn_transforms: &drawn_transforms,
        fogs: &fogs,
        viewpoint,
        width: 1920.0,
    };
    let (mut canvas_drawn, mut shaders) = (Drawn::default(), Shaders::default());
    let mut fonts = Fonts::new(&mut Textures::default());
    let middle = [crate::Align::Center; 2];
    let mut canvas = Canvas::new(
        &mut canvas_drawn,
        &mut fonts,
        &mut shaders,
        middle,
        None,
        None,
    );
    draw(&seen, &mut canvas);
    let mut out = Draws::default();
    canvas_drawn.place([1920, 1080], &mut out);
    let minimap = world
        .query::<&Minimap>()
        .next()
        .copied()
        .expect("a minimap");
    (out.len(), area(&seen, &minimap))
}

/// Without its own area, a minimap shows the tile maps' bounds, and draws its background, each
/// tile, each marker, and the camera's view as four sides.
#[test]
fn a_minimap_draws_the_maps_markers_and_view() {
    let world = mapped();
    let camera = Viewpoint {
        position: DVec3::new(12.0, -1.0, 5.0),
        rotation: Quat::IDENTITY,
        projection: Projection::Orthographic {
            height: 2.0,
            near: -10.0,
            far: 10.0,
        },
    };
    let (count, area) = drawn(&world, Some(camera));
    assert_eq!(area, Some((Vec2::new(10.0, -2.0), Vec2::new(14.0, 0.0))));
    assert_eq!(count, 1 + 7 + 1 + 4, "background, tiles, marker, view");
    let (count, _) = drawn(&world, None);
    assert_eq!(count, 1 + 7 + 1, "no camera, no view");
}

/// A minimap's own area wins over the maps' bounds, and an area of nothing draws only the
/// background.
#[test]
fn a_minimaps_own_area_wins() {
    let mut world = mapped();
    let entity = world
        .query::<(crate::Entity, &Minimap)>()
        .next()
        .expect("one")
        .0;
    let minimap = world.get_mut::<Minimap>(entity).expect("alive");
    minimap.min = Vec2::new(-5.0, -5.0);
    minimap.max = Vec2::new(5.0, 5.0);
    let (_, area) = drawn(&world, None);
    assert_eq!(area, Some((Vec2::new(-5.0, -5.0), Vec2::new(5.0, 5.0))));
    let minimap = world.get_mut::<Minimap>(entity).expect("alive");
    minimap.max = Vec2::new(-5.0, 5.0);
    assert_eq!(drawn(&world, None), (1, None));
}
