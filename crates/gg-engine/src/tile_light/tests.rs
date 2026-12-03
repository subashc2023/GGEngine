use gg_core::math::{DVec3, Quat, Vec4};
use gg_renderer::{Draws, Shaders, Sprite, Textures};

use super::*;
use crate::draw::{Scratch, draw_world};
use crate::font::Fonts;
use crate::interpolation::Past;
use crate::placed::Placed;
use crate::{Tile, World};

/// Rows of open sky over rock 40 rows deep, with a closed pocket at rows 20 to 22, columns 10 to
/// 19, and lava at the pocket's right end.
fn ground() -> TileMap {
    let mut tiles = vec![" ".repeat(30); 4];
    tiles.extend((4..44).map(|row| match row {
        20..=22 => format!(
            "{}{}{}{}",
            "#".repeat(10),
            " ".repeat(9),
            "~",
            "#".repeat(10)
        ),
        _ => "#".repeat(30),
    }));
    TileMap {
        tiles,
        legend: vec![Tile::new('#', 0).solid(), Tile::new('~', 0)],
        ..TileMap::default()
    }
}

/// [`ground`] without its lava.
fn dark() -> TileMap {
    let mut map = ground();
    for row in &mut map.tiles {
        *row = row.replace('~', " ");
    }
    map
}

fn lit() -> TileLight {
    TileLight {
        tiles: vec![TileShine::new('~', Vec3::new(1.0, 0.3, 0.0), 0.0)],
        ..TileLight::default()
    }
}

fn world_of(map: TileMap, light: TileLight) -> World {
    let mut world = World::seeded(1);
    world.spawn((Transform::IDENTITY, map, light));
    world
}

/// The light at the middle of tile `column`, `row`.
fn light(world: &World, column: u32, row: u32) -> Vec3 {
    light_at(world, TileMap::middle(column, row), 20.0).expect("lit")
}

/// The sky lights the open rows whole, the rock's top a little less, and none reaches deep rock.
#[test]
fn the_surface_is_lit_and_the_rock_dark() {
    let world = world_of(ground(), lit());
    assert_eq!(light(&world, 5, 2), Vec3::ONE, "open sky");
    let top = light(&world, 5, 4);
    assert!(top.x < 1.0 && top.x > 0.5, "the rock's top: {top}");
    let deep = light(&world, 5, 14);
    assert_eq!(deep, Vec3::splat(0.01), "ambient only, deep down");
}

/// The world's clock colors the sky by its daylight: a blue night dims the surface, reaches less
/// far into the rock than the day did, and leaves the glow underground as it was.
#[test]
fn the_clocks_daylight_colors_the_sky() {
    let mut world = world_of(ground(), lit());
    let glow = light(&world, 18, 21);
    let night = Vec4::new(0.1, 0.1, 0.3, 1.0);
    let daylight = vec![crate::Daylight {
        hour: 0.0,
        color: night,
    }];
    world.spawn((crate::Clock {
        daylight,
        ..crate::Clock::default()
    },));
    let open = light(&world, 5, 2);
    assert!(
        open.abs_diff_eq(night.truncate(), 0.01),
        "open sky at night: {open}"
    );
    let top = light(&world, 5, 4);
    assert!(
        top.z < 0.3 && top.cmpge(Vec3::splat(0.01)).all(),
        "the rock's top: {top}"
    );
    assert_eq!(light(&world, 18, 21), glow, "the lava's glow");
}

/// A closed pocket is dark but for its lava, which lights it red, most near the lava.
#[test]
fn glowing_tiles_light_round_them_in_their_color() {
    let world = world_of(ground(), lit());
    let near = light(&world, 18, 21);
    let far = light(&world, 10, 21);
    assert!(near.x > 0.8 && near.y < 0.4 && near.z <= 0.01, "{near}");
    assert!(far.x < near.x && far.x > 0.1, "{far}");
    let world = world_of(dark(), lit());
    assert_eq!(
        light(&world, 15, 21),
        Vec3::splat(0.01),
        "no light in a closed pocket"
    );
}

/// A lamp lights the tiles round it, in its color, as far as its radius.
#[test]
fn a_lamp_lights_round_it() {
    let mut world = world_of(dark(), lit());
    let lamp = TileLamp {
        color: Vec3::ONE,
        radius: 6.0,
    };
    let at = TileMap::middle(12, 21).extend(0.0).as_dvec3();
    world.spawn((Transform::from_translation(at), lamp));
    let under = light(&world, 12, 21);
    assert!((under.x - 6.0 * 0.08).abs() < 0.01, "{under}");
    assert!(light(&world, 14, 21).x < under.x);
    assert_eq!(light(&world, 19, 21), Vec3::splat(0.01), "out of reach");
}

/// Solid tiles take more light than open ones, unless the light says they take none.
#[test]
fn opacity_blocks_light() {
    let mut map = ground();
    map.legend.push(Tile::new('W', 0).solid());
    // A wall across the pocket, 3 tiles from the lava.
    for row in 20..=22 {
        map.set(16, row, 'W');
    }
    let world = world_of(map.clone(), lit());
    let behind = light(&world, 14, 21);
    let open = light(&world_of(ground(), lit()), 14, 21);
    assert!(
        behind.x < open.x - 0.2,
        "the wall takes light: {behind} against {open}"
    );
    let mut glass = lit();
    glass.tiles.push(TileShine::new('W', Vec3::ZERO, 0.0));
    let through = light(&world_of(map, glass), 14, 21);
    assert_eq!(through, open, "a wall of no opacity takes nothing");
}

/// A generated map of 4,000 by 1,200 tiles, lit, with a lamp near its surface's middle.
fn large() -> World {
    let generator = crate::TileGen {
        width: 4000,
        height: 1200,
        surface: 300,
        lava: 100,
        ..crate::TileGen::default()
    };
    let map = TileMap {
        tiles: generator.generate(),
        legend: ['g', 'd', '#', 'o', '~']
            .into_iter()
            .enumerate()
            .map(|(cell, symbol)| Tile::new(symbol, cell as u32))
            .collect(),
        ..TileMap::default()
    };
    let mut world = World::seeded(1);
    world.spawn((Transform::IDENTITY, map, lit()));
    let lamp = Transform::from_translation(DVec3::new(2000.5, -310.5, 0.1));
    world.spawn((lamp, TileLamp::default(), Sprite::default()));
    world
}

/// Drawing a lit map of 4,000 by 1,200 tiles draws only the tiles in view, and its frames allocate
/// nothing once they have run.
#[test]
fn lit_frames_draw_what_they_see_and_allocate_nothing() {
    let world = large();
    let past = Past::default();
    let placed = Placed::of(&world, &past, 1.0);
    let (mut draws, mut shaders) = (Draws::default(), Shaders::default());
    let mut fonts = Fonts::new(&mut Textures::default());
    let mut scratch = Scratch::default();
    let mut frame = |scratch: &mut Scratch, draws: &mut Draws, x: f32| {
        draws.clear();
        scratch.view = Some([Vec2::new(x - 32.0, -330.0), Vec2::new(x + 32.0, -294.0)]);
        draw_world(
            &world,
            &past,
            &placed,
            (1.0, DVec3::ZERO),
            None,
            Quat::IDENTITY,
            0,
            draws,
            &mut shaders,
            &mut fonts,
            scratch,
        );
    };
    for x in [2000.0, 2010.0] {
        frame(&mut scratch, &mut draws, x);
    }
    // The view and a tile round it, at most.
    let tiles = draws.len();
    assert!(tiles > 1000 && tiles <= 67 * 39 + 1, "{tiles} drawn");
    let (allocated, ()) = crate::allocations::counted(|| {
        for frame_number in 0..1000 {
            frame(
                &mut scratch,
                &mut draws,
                2000.0 + (frame_number % 10) as f32,
            );
        }
    });
    assert_eq!(allocated, 0);
}

/// What a frame of [`large`] costs on the CPU, lighting and listing the tiles in view.
#[test]
#[ignore = "a measurement, run in release"]
fn lit_frames_probe() {
    let world = large();
    let past = Past::default();
    let placed = Placed::of(&world, &past, 1.0);
    let (mut draws, mut shaders) = (Draws::default(), Shaders::default());
    let mut fonts = Fonts::new(&mut Textures::default());
    let mut scratch = Scratch::default();
    let mut times: Vec<f64> = (0..400)
        .map(|number| {
            let start = std::time::Instant::now();
            draws.clear();
            let x = 2000.0 + (number % 10) as f32;
            scratch.view = Some([Vec2::new(x - 32.0, -330.0), Vec2::new(x + 32.0, -294.0)]);
            draw_world(
                &world,
                &past,
                &placed,
                (1.0, DVec3::ZERO),
                None,
                Quat::IDENTITY,
                0,
                &mut draws,
                &mut shaders,
                &mut fonts,
                &mut scratch,
            );
            start.elapsed().as_secs_f64() * 1_000.0
        })
        .collect();
    times.sort_by(f64::total_cmp);
    println!(
        "{} draws: a frame's median {:.3} ms, p95 {:.3} ms",
        draws.len(),
        times[200],
        times[380]
    );
}
