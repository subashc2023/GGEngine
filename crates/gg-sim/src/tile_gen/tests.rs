use super::*;
use crate::{Tile, Transform};

fn small() -> TileGen {
    TileGen {
        seed: 7,
        width: 300,
        height: 160,
        surface: 30,
        hills: 8,
        dirt: 6,
        lava: 25,
        ..TileGen::default()
    }
}

/// Each tile of `tiles`, with its column and row.
fn each(tiles: &[String]) -> impl Iterator<Item = (usize, usize, char)> + '_ {
    (tiles.iter().enumerate()).flat_map(|(row, text)| {
        text.chars()
            .enumerate()
            .map(move |(column, c)| (column, row, c))
    })
}

/// A seed makes one map, the same each time and on every platform; another seed another.
#[test]
fn a_seed_makes_one_map() {
    let made = small().generate();
    assert_eq!(made, small().generate());
    assert_eq!(made.len(), 160);
    assert!(made.iter().all(|row| row.chars().count() == 300));
    let other = TileGen { seed: 8, ..small() };
    assert_ne!(other.generate(), made);
    // The rows' hash, as every platform must make it.
    let hash = (made.iter()).fold(0u64, |hash, row| mix(hash ^ hash_row(row)));
    assert_eq!(
        hash, 0x4f80_20f3_3800_0ada,
        "the reference map changed: {hash:#018x}"
    );
}

/// Sky over grass over dirt over stone, caves and ore in the ground, and lava only deep down.
#[test]
fn layers_are_where_they_say() {
    let generator = small();
    let made = generator.generate();
    let count = |symbol: char, rows: std::ops::Range<usize>| {
        each(&made)
            .filter(|&(_, row, c)| c == symbol && rows.contains(&row))
            .count()
    };
    // The surface is within `hills` of row 30.
    assert!(
        made[0..21].iter().all(|row| row.trim().is_empty()),
        "sky up top"
    );
    for column in 0..300 {
        let surface = (0..160).find(|&row| made[row].as_bytes()[column] != b' ');
        let surface = surface.expect("ground in every column");
        assert!(
            (21..=39).contains(&surface),
            "column {column}'s surface at {surface}"
        );
        assert_eq!(made[surface].as_bytes()[column], b'g', "grass on top");
        assert_eq!(made[surface + 1].as_bytes()[column], b'd', "dirt under it");
    }
    let (stone, ore) = (count('#', 60..160), count('o', 60..160));
    let caves = count(' ', 60..160) + count('~', 60..160);
    let all = 300 * 100;
    assert!(stone > all / 3, "mostly stone: {stone}");
    assert!(ore > all / 100 && ore < all / 5, "veins of ore: {ore}");
    assert!(caves > all / 20 && caves < all / 2, "caves: {caves}");
    assert_eq!(count('~', 0..135), 0, "no lava above its rows");
    assert!(count('~', 135..160) > 0, "lava down deep");
}

/// A map with a generator fills as it's empty, fills again as the generator changes, and saves in
/// a scene without its tiles.
#[test]
fn a_generated_map_fills_and_saves_as_its_generator() {
    let mut world = World::seeded(1);
    world.register::<Transform>().expect("registered");
    world.register::<TileMap>().expect("registered");
    world.register::<TileGen>().expect("registered");
    let map = TileMap {
        legend: vec![Tile::new('#', 0).solid()].into(),
        ..TileMap::default()
    };
    let entity = world.spawn((Transform::IDENTITY, map, small()));
    fill(&mut world);
    let tiles = world.get::<TileMap>(entity).expect("a map").tiles.clone();
    assert_eq!(tiles, small().generate());
    // Dug, it stays dug.
    let map = world.get_mut::<TileMap>(entity).expect("a map");
    assert!(map.set(0, 100, '!'));
    fill(&mut world);
    let map = world.get::<TileMap>(entity).expect("a map");
    assert_eq!(map.symbol(0, 100), Some('!'));
    let text = world.save_scene(&[entity]).expect("saved");
    assert!(
        text.contains("tiles: [],") && text.contains("made: 0,"),
        "{text}"
    );
    assert!(text.len() < 3000, "{} bytes", text.len());
    // Another seed makes another map.
    world.get_mut::<TileGen>(entity).expect("a generator").seed = 9;
    fill(&mut world);
    assert_ne!(world.get::<TileMap>(entity).expect("a map").tiles, tiles);
}

/// A scene of generated maps, a drawn map and sand grids, shaped and not, saves these bytes: what
/// generators and shapes make again left out, with `made` 0, and the rest whole. The scene's hooks
/// write them ([`crate::ecs::Hooks`]).
#[test]
fn a_scene_of_sand_and_generated_tiles_saves_its_bytes() {
    use gg_core::math::Vec4;

    use crate::{Sand, SandForm, SandMaterial, SandMotion, SandShape, TerrainGen};

    let mut world = World::seeded(1);
    let map = |tiles: &[&str]| TileMap {
        legend: vec![Tile::new('#', 0).solid()].into(),
        tiles: tiles.iter().map(|&row| row.to_owned()).collect(),
        ..TileMap::default()
    };
    let side = TileGen {
        width: 12,
        height: 8,
        surface: 3,
        hills: 1,
        dirt: 1,
        lava: 6,
        ..small()
    };
    let terrain = TerrainGen {
        width: 8,
        height: 6,
        ..TerrainGen::default()
    };
    let materials = vec![
        SandMaterial::new("air", SandMotion::Static, 0.0, Vec4::ZERO),
        SandMaterial::new("rock", SandMotion::Static, 3.0, Vec4::ONE),
    ];
    let rock = SandShape {
        material: "rock".into(),
        form: SandForm::Rect {
            x: 0,
            y: 0,
            width: 3,
            height: 2,
        },
        ..SandShape::default()
    };
    let shaped = Sand {
        shapes: vec![rock],
        ..Sand::new(4, 3, materials.clone())
    };
    let roots = [
        world.spawn((Transform::IDENTITY, map(&[]), side)),
        world.spawn((Transform::IDENTITY, map(&[]), terrain)),
        world.spawn((Transform::IDENTITY, map(&["#.#", ".#."]))),
        world.spawn((Transform::IDENTITY, shaped)),
        world.spawn((Transform::IDENTITY, Sand::new(4, 3, materials))),
    ];
    fill(&mut world);
    crate::sand::fill(&mut world);
    let text = world.save_scene(&roots).expect("saved");
    let digest = (text.bytes()).fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    assert_eq!(
        (text.len(), digest),
        (10295, 0x451b_68aa_941c_fdce),
        "{text}"
    );
}

/// What a dug world of 4,000 by 1,200 tiles costs: generating it, its first step, a tick that digs
/// a tile, its hash, a clone and a whole save.
#[test]
#[ignore = "a measurement, run in release"]
fn dug_world_probe() {
    use std::time::Instant;

    use gg_core::math::{DVec3, Vec2};

    use crate::{
        BodyType, BoxCollider2D, CharacterController2D, Physics2D, RigidBody2D, step_physics,
    };

    let ms = |start: Instant| start.elapsed().as_secs_f64() * 1_000.0;
    let generator = TileGen {
        width: 4000,
        height: 1200,
        surface: 300,
        lava: 100,
        ..TileGen::default()
    };
    let start = Instant::now();
    let tiles = generator.generate();
    println!("generated in {:.1} ms", ms(start));
    drop(tiles);
    let mut world = World::seeded(1);
    world.register_saved::<Physics2D>().expect("saved");
    let map = TileMap {
        legend: ['g', 'd', '#', 'o']
            .into_iter()
            .map(|symbol| Tile::new(symbol, 0).solid())
            .collect(),
        ..TileMap::default()
    };
    let body = RigidBody2D {
        body_type: BodyType::Static,
        ..RigidBody2D::default()
    };
    world.spawn((Transform::IDENTITY, body, map, generator));
    let at = Transform::from_translation(DVec3::new(2000.5, -100.0, 0.0));
    let boxed = BoxCollider2D {
        size: Vec2::new(0.8, 1.8),
        ..BoxCollider2D::default()
    };
    world.spawn((at, CharacterController2D::default(), boxed));
    let start = Instant::now();
    fill(&mut world);
    step_physics(&mut world);
    println!("filled and first step in {:.1} ms", ms(start));
    let mut times: Vec<f64> = (0..200)
        .map(|tick| {
            let start = Instant::now();
            let at = Vec2::new(1000.5 + tick as f32, -400.5);
            crate::set_world_tile(&mut world, at, ' ');
            fill(&mut world);
            step_physics(&mut world);
            ms(start)
        })
        .collect();
    times.sort_by(f64::total_cmp);
    println!(
        "a tick digging a tile: median {:.3} ms, p95 {:.3} ms",
        times[100], times[190]
    );
    let start = Instant::now();
    let hash = world.hash();
    println!("hash {hash:?} in {:.2} ms", ms(start));
    let start = Instant::now();
    let copy = world.clone();
    println!("cloned in {:.2} ms", ms(start));
    drop(copy);
    let mut text = String::new();
    let start = Instant::now();
    world.save_whole(&mut text).expect("saved");
    println!("saved whole in {:.2} ms: {} bytes", ms(start), text.len());
}
