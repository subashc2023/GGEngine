//! Tile light's tests: light spread through a tile map's open tiles, and what it shades as the
//! world draws.

use gg_core::math::{DVec3, Quat, Vec2, Vec3, Vec4};
use gg_renderer::{Draws, Shaders, Sprite, Textures};

use crate::draw::tile_light::{light_at, light_from};
use crate::draw::{Scratch, draw_world};
use crate::font::Fonts;
use crate::interpolation::Past;
use crate::placed::Placements;
use crate::tile_light::*;
use crate::{Tile, TileMap, TileWorld, Transform, World};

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
        legend: vec![Tile::new('#', 0).solid(), Tile::new('~', 0)].into(),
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

/// A lamp's light moves with it smoothly, not a tile at a time. Walked diagonally through the
/// pocket a tenth of a tile each way per step, it changes no tile's light by more than the step
/// costs: 0.2 tiles of open falloff, 0.016.
#[test]
fn a_moving_lamps_light_never_jumps() {
    let lamp = TileLamp {
        color: Vec3::ONE,
        radius: 6.0,
    };
    let [from, to] = [TileMap::middle(12, 22), TileMap::middle(14, 20)];
    // An open tile ahead, the rock over the path and the rock under it.
    let tiles = [(17, 21), (13, 19), (13, 23)];
    let mut before: Option<Vec<Vec3>> = None;
    for step in 0..=20 {
        let at = from.lerp(to, step as f32 / 20.0).extend(0.0).as_dvec3();
        let mut world = world_of(dark(), lit());
        world.spawn((Transform::from_translation(at), lamp));
        let now: Vec<Vec3> = tiles.iter().map(|&(c, r)| light(&world, c, r)).collect();
        if let Some(before) = &before {
            for ((now, before), tile) in now.iter().zip(before).zip(tiles) {
                assert!(
                    (now.x - before.x).abs() <= 0.02,
                    "{tile:?} at step {step}: {before} to {now}"
                );
            }
        }
        before = Some(now);
    }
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

/// A glowing tile draws at its colors times its glow under white corners, unshaded by tile light,
/// while the tiles round it draw shaded by the tile light it shines.
#[test]
fn glowing_tiles_take_no_tile_light() {
    use gg_core::math::Mat4;

    use crate::draw::tile_map::Spot;

    let mut map = ground();
    map.legend[1].glow = 2.0;
    let mut light = lit();
    light.sky = Vec3::splat(0.3);
    let mut world = World::seeded(1);
    let entity = world.spawn((Transform::IDENTITY, map.clone(), light));
    let id = world.id(entity).expect("alive").get();

    let past = Past::default();
    let placed = Placements::of(&world, &past, 1.0);
    let mut draws = Draws::default();
    let mut scratch = Scratch::default();
    draw_world(
        &world,
        &past,
        &placed,
        (1.0, DVec3::ZERO),
        None,
        Quat::IDENTITY,
        0,
        &mut draws,
        &mut Shaders::default(),
        &mut Fonts::new(&mut Textures::default()),
        &mut scratch,
    );

    let lit_map = scratch.lights.map(id).expect("lit");
    assert_ne!(
        scratch.lights.shade(lit_map, Spot::Tile([19, 21])),
        [Vec3::ONE; 4],
        "without Spot::Glows, the lava tile would draw shaded by its own light"
    );
    let mut want = Draws::default();
    want.draw_scene();
    let mut expected = Vec::new();
    for (row, text) in map.tiles.iter().enumerate() {
        for (column, symbol) in text.chars().enumerate() {
            if symbol == ' ' {
                continue;
            }
            let middle = TileMap::middle(column as u32, row as u32).extend(0.0);
            let at = Mat4::from_translation(middle);
            let (sprite, corners) = match symbol {
                '~' => (
                    Sprite {
                        color: Vec4::new(2.0, 2.0, 2.0, 1.0),
                        sampler: map.sampler,
                        ..Sprite::default()
                    },
                    [Vec3::ONE; 4],
                ),
                '#' => (
                    Sprite {
                        sampler: map.sampler,
                        ..Sprite::default()
                    },
                    scratch
                        .lights
                        .shade(lit_map, Spot::Tile([column as i64, row as i64])),
                ),
                other => panic!("unexpected symbol {other}"),
            };
            expected.push((at, sprite, corners, id));
        }
    }
    want.extend_shaded_sprites(expected.into_iter());
    assert_eq!(draws, want);
}

/// The generator of [`large`] and [`large_world`].
fn generator() -> crate::TileGen {
    crate::TileGen {
        width: 4000,
        height: 1200,
        surface: 300,
        lava: 100,
        ..crate::TileGen::default()
    }
}

/// The legend of [`large`] and [`large_world`]: rock, grass and dirt solid, ore and lava not, ore
/// and lava glowing.
fn legend() -> Vec<Tile> {
    ['g', 'd', '#', 'o', '~']
        .into_iter()
        .enumerate()
        .map(|(cell, symbol)| {
            let tile = Tile::new(symbol, cell as u32);
            if cell < 3 {
                tile.solid()
            } else {
                Tile { glow: 2.0, ..tile }
            }
        })
        .collect()
}

/// [`legend`] and 40 tiles of box-drawing characters: 45 tiles, so a lookup of a character outside
/// ASCII searches a sorted table of them.
fn long_legend() -> Vec<Tile> {
    let drawing = (0x2500..0x2528).filter_map(char::from_u32);
    (legend().into_iter())
        .chain(drawing.map(|symbol| Tile::new(symbol, 0)))
        .collect()
}

/// `world` with `legend` in place of its map's or tile world's.
fn with_legend(mut world: World, legend: &[Tile]) -> World {
    for map in world.query_mut::<&mut TileMap>() {
        map.legend = legend.to_vec().into();
    }
    for tiles in world.query_mut::<&mut TileWorld>() {
        tiles.legend = legend.to_vec().into();
    }
    world
}

/// A generated map of 4,000 by 1,200 tiles, lit, with a lamp near its surface's middle. The lamp
/// stands off its tile's middle, so it floods from all four middles round it.
fn large() -> World {
    let map = TileMap {
        tiles: generator().generate(),
        legend: legend().into(),
        ..TileMap::default()
    };
    let mut world = World::seeded(1);
    world.spawn((Transform::IDENTITY, map, lit()));
    let lamp = Transform::from_translation(DVec3::new(2000.25, -310.75, 0.1));
    world.spawn((lamp, TileLamp::default(), Sprite::default()));
    world
}

/// [`large`] as a tile world, placed at `x`, its lamp as far from it as [`large`]'s.
fn large_world(x: f64) -> World {
    let tiles = TileWorld {
        legend: legend().into(),
        ..TileWorld::default()
    };
    let mut world = World::seeded(1);
    let at = Transform::from_translation(DVec3::new(x, 0.0, 0.0));
    world.spawn((at, tiles, generator(), lit()));
    let lamp = Transform::from_translation(DVec3::new(x + 2000.25, -310.75, 0.1));
    world.spawn((lamp, TileLamp::default(), Sprite::default()));
    world
}

/// Digs a shaft from the surface down past the caves at column 2005, rows 280 to 359, in the map
/// or tile world of `world`.
fn dig_shaft(world: &mut World) {
    let generator = generator();
    for row in 280..360 {
        for map in world.query_mut::<&mut TileMap>() {
            map.set(2005, row, ' ');
        }
        for tiles in world.query_mut::<&mut TileWorld>() {
            tiles.set(Some(&generator), [2005, i64::from(row)], ' ');
        }
    }
}

/// A tile world lights its tiles as a map made by the same generator does, with the same lamp and
/// the same shaft dug: the sky down the shaft, the lamp's glow, the rock's dark.
#[test]
fn a_tile_world_lights_as_its_map_does() {
    let (mut map, mut tiles) = (large(), large_world(0.0));
    dig_shaft(&mut map);
    dig_shaft(&mut tiles);
    for column in (1985..2030).step_by(3) {
        for row in (276..364).step_by(2) {
            let at = TileMap::middle(column, row);
            let [of_map, of_world] = [&map, &tiles].map(|world| light_at(world, at, 20.0));
            assert!(of_map.is_some(), "tile {column}, {row} lit");
            assert_eq!(of_map, of_world, "tile {column}, {row}");
        }
    }
    let bottom = light_at(&tiles, TileMap::middle(2005, 359), 20.0).expect("lit");
    assert!(bottom.x > 0.9, "the sky down the shaft: {bottom}");
}

/// Edits billions of rows above the surface and views billions of rows below a hollow or
/// transparent world finish without walking the unedited gap, while opaque edits far up still
/// block the sky.
#[test]
fn extreme_sky_edits_and_deep_hollow_worlds_light_in_bounded_steps() {
    let baseline = large_world(0.0);
    let mut high_edits = large_world(0.0);
    let made = generator();
    let sky_top = i64::from(i32::MIN) * 32;
    for tiles in high_edits.query_mut::<&mut TileWorld>() {
        tiles.legend.push(Tile::new('.', 0));
        tiles.set(Some(&made), [2005, sky_top], '.');
        tiles.set(Some(&made), [2006, sky_top], '#');
    }
    let open_at = TileMap::middle(2005, 275);
    let blocked_at = TileMap::middle(2006, 275);
    assert_eq!(
        light_at(&high_edits, open_at, 20.0),
        light_at(&baseline, open_at, 20.0),
        "a transparent edit 68 billion rows up changes nothing"
    );
    let under_block = light_at(&high_edits, blocked_at, 20.0).expect("lit");
    let unblocked = light_at(&baseline, blocked_at, 20.0).expect("lit");
    assert!(
        under_block.x < unblocked.x,
        "an opaque edit far up blocks the column's sky: {under_block} vs {unblocked}"
    );

    let mut hollow = World::seeded(1);
    let hollow_gen = crate::TileGen {
        caves: 1.0,
        lava: 0,
        ..generator()
    };
    let mut tiles = TileWorld {
        legend: legend().into(),
        ..TileWorld::default()
    };
    for row in 270..320 {
        tiles.set(Some(&hollow_gen), [0, row], ' ');
    }
    hollow.spawn((Transform::IDENTITY, tiles, hollow_gen, lit()));
    let deep = DVec3::new(0.0, -1.0e9, 0.0);
    let deep_lit = light_from(&hollow, deep, Vec2::new(0.5, -0.5), 20.0).expect("deep view lit");
    assert!(deep_lit.is_finite(), "{deep_lit}");
}

/// A tile world a billion tiles out, seen from a frame there, lights as one at the origin: the
/// tiles lit are placed in `f64`, from the frame's origin.
#[test]
fn a_tile_world_far_out_lights_as_near() {
    const FAR: f64 = 1.0e9;
    let (mut far, mut near) = (large_world(-FAR), large_world(0.0));
    for world in [&mut far, &mut near] {
        dig_shaft(world);
    }
    for column in (1985..2030).step_by(3) {
        for row in (276..364).step_by(2) {
            let at = TileMap::middle(column, row);
            let of_far = light_from(&far, DVec3::new(-FAR, 0.0, 0.0), at, 20.0);
            let of_near = light_from(&near, DVec3::ZERO, at, 20.0);
            assert!(of_near.is_some(), "tile {column}, {row} lit");
            assert_eq!(of_far, of_near, "tile {column}, {row}");
        }
    }
}

/// Draws `world`'s view round x 2,000 as the frame tests view it: two frames to warm up, then
/// 1,000 counted.
///
/// Returns whether the warmed-up frame was lit, how many draws it made, and what the counted
/// frames allocated.
fn lit_frames(world: &World) -> (bool, usize, u64) {
    let past = Past::default();
    let placed = Placements::of(world, &past, 1.0);
    let (mut draws, mut shaders) = (Draws::default(), Shaders::default());
    let mut fonts = Fonts::new(&mut Textures::default());
    let mut scratch = Scratch::default();
    let mut frame = |scratch: &mut Scratch, draws: &mut Draws, x: f32| {
        draws.clear();
        scratch.view = Some([Vec2::new(x - 32.0, -330.0), Vec2::new(x + 32.0, -294.0)]);
        draw_world(
            world,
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
    let (lit, drawn) = (scratch.lights.any(), draws.len());
    let (allocated, ()) = crate::allocations::counted(|| {
        for frame_number in 0..60 {
            frame(
                &mut scratch,
                &mut draws,
                2000.0 + (frame_number % 10) as f32,
            );
        }
    });
    (lit, drawn, allocated)
}

/// Drawing a lit tile world draws its tiles in view lit, as many as a map's, and its frames
/// allocate nothing once they have run, with a short legend or a long one with characters outside
/// ASCII.
#[test]
fn lit_tile_world_frames_allocate_nothing() {
    for legend in [legend(), long_legend()] {
        let tiles = legend.len();
        let (lit, drawn, allocated) = lit_frames(&with_legend(large_world(0.0), &legend));
        assert!(lit, "lit, {tiles} tiles");
        assert!(drawn > 1000, "{drawn} drawn, {tiles} tiles");
        assert_eq!(allocated, 0, "{tiles} tiles");
    }
}

/// Drawing a lit map of 4,000 by 1,200 tiles draws only the tiles in view, and its frames allocate
/// nothing once they have run, with a short legend or a long one with characters outside ASCII.
#[test]
fn lit_frames_draw_what_they_see_and_allocate_nothing() {
    for legend in [legend(), long_legend()] {
        let count = legend.len();
        let (_, tiles, allocated) = lit_frames(&with_legend(large(), &legend));
        // The view and a tile round it, at most.
        assert!(
            tiles > 1000 && tiles <= 67 * 39 + 1,
            "{tiles} drawn, {count} tiles"
        );
        assert_eq!(allocated, 0, "{count} tiles");
    }
}

/// What a frame of [`large`] costs on the CPU, lighting and listing the tiles in view.
#[test]
#[ignore = "a measurement, run in release"]
fn lit_frames_probe() {
    for (name, world) in [("map", large()), ("tile world", large_world(0.0))] {
        lit_frames_probed(name, &world);
    }
}

fn lit_frames_probed(name: &str, world: &World) {
    let past = Past::default();
    let placed = Placements::of(world, &past, 1.0);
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
                world,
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
        "{name}, {} draws: a frame's median {:.3} ms, p95 {:.3} ms",
        draws.len(),
        times[200],
        times[380]
    );
}
