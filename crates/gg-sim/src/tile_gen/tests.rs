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

/// A world that knows maps and their generators.
fn maps() -> World {
    let mut world = World::seeded(1);
    let registered = world.register_all::<(Transform, TileMap, TileGen, TerrainGen)>();
    registered.expect("registered");
    world
}

/// A map with a generator fills as it's empty, fills again as the generator changes, and saves in
/// a scene without its tiles. Dug, it keeps its tiles until they're emptied, and saves them.
#[test]
fn a_generated_map_fills_and_saves_as_its_generator() {
    let logged = crate::testing::logged();
    let mut world = maps();
    let map = TileMap {
        legend: vec![Tile::new('#', 0).solid()].into(),
        ..TileMap::default()
    };
    let entity = world.spawn((Transform::IDENTITY, map, small()));
    fill(&mut world);
    let tiles = world.get::<TileMap>(entity).expect("a map").tiles.clone();
    assert_eq!(tiles, small().generate());
    let text = world.save_scene(&[entity]).expect("saved");
    assert!(
        text.contains("tiles: [],") && text.contains("made: 0,"),
        "{text}"
    );
    assert!(text.len() < 3000, "{} bytes", text.len());
    // Another seed makes another map.
    let reseed = |world: &mut World, seed| {
        world.get_mut::<TileGen>(entity).expect("a generator").seed = seed;
        fill(world);
        world.get::<TileMap>(entity).expect("a map").tiles.clone()
    };
    let nine = reseed(&mut world, 9);
    assert_ne!(nine, tiles);
    assert_eq!(reseed(&mut world, 7), tiles);
    // Dug, it stays dug, through a scene and another seed.
    let map = world.get_mut::<TileMap>(entity).expect("a map");
    assert!(map.set(0, 100, '!'));
    let dug = map.tiles.clone();
    let text = world.save_scene(&[entity]).expect("saved");
    let mut loaded = maps();
    let root = loaded.load_scene(&text).expect("loaded")[0];
    fill(&mut loaded);
    assert_eq!(loaded.get::<TileMap>(root).expect("a map").tiles, dug);
    let codes = || {
        let codes = logged.codes.try_iter().filter(|code| !code.is_empty());
        codes.collect::<Vec<String>>()
    };
    assert!(codes().is_empty());
    assert_eq!(reseed(&mut world, 9), dug);
    fill(&mut world);
    assert_eq!(codes(), ["tile_gen.kept"], "once a change");
    // Emptied, it's made again.
    world
        .get_mut::<TileMap>(entity)
        .expect("a map")
        .tiles
        .clear();
    assert_eq!(reseed(&mut world, 9), nine);
}

/// A map drawn by hand keeps its tiles as an edit gives it a generator, or changes the generator
/// they were drawn over, and as the edit is undone. It warns except where the generator is the
/// map's first.
#[test]
fn a_drawn_map_keeps_its_tiles_through_a_generator_s_edits() {
    use crate::ecs::{Log, Operation};
    use crate::reflect::Ident;

    let logged = crate::testing::logged();
    let warned = || {
        let codes = logged.codes.try_iter();
        codes.filter(|code| code == "tile_gen.kept").count()
    };
    let mut world = maps();
    let mut log = Log::default();
    let drawn = vec!["#.#".to_owned(), ".#.".to_owned()];
    let map = TileMap {
        tiles: drawn.clone(),
        ..TileMap::default()
    };
    let entity = world.spawn((Transform::IDENTITY, map));
    let id = world.id(entity).expect("alive");
    let tiles = |world: &World| world.get::<TileMap>(entity).expect("a map").tiles.clone();
    for (name, value, warns) in [
        ("TileGen", small().to_value(), 0),
        ("TerrainGen", TerrainGen::default().to_value(), 1),
    ] {
        let component = Ident::from(name.to_owned());
        let add = Operation::Add {
            entity: id,
            component: component.clone(),
            value,
        };
        log.apply(&mut world, add).expect("added");
        fill(&mut world);
        assert_eq!((tiles(&world), warned()), (drawn.clone(), warns), "{name}");
        // Drawn over what it made: another seed, and back.
        world
            .get_mut::<TileMap>(entity)
            .expect("a map")
            .tiles
            .clear();
        fill(&mut world);
        let map = world.get_mut::<TileMap>(entity).expect("a map");
        assert!(map.set(3, 5, '!'));
        let over = tiles(&world);
        let seed = Operation::Set {
            entity: id,
            component,
            path: "seed".to_owned(),
            value: Value::UInt(12),
        };
        log.apply(&mut world, seed).expect("set");
        fill(&mut world);
        assert!(log.undo(&mut world).expect("undone"));
        fill(&mut world);
        assert_eq!((tiles(&world), warned()), (over, 2), "{name}");
        world
            .get_mut::<TileMap>(entity)
            .expect("a map")
            .tiles
            .clone_from(&drawn);
        assert!(log.undo(&mut world).expect("undone"));
        fill(&mut world);
        assert_eq!(tiles(&world), drawn, "{name}");
    }
}

/// A map nobody drew on is made again by whichever generator it has: one set whole, another in
/// place of one undone or removed, or the one an undo puts back.
#[test]
fn an_undrawn_map_is_made_again_by_any_generator() {
    use crate::ecs::{Log, Operation};
    use crate::reflect::Ident;

    let logged = crate::testing::logged();
    let mut world = maps();
    let mut log = Log::default();
    let entity = world.spawn((Transform::IDENTITY, TileMap::default()));
    let id = world.id(entity).expect("alive");
    let of = |seed| TileGen { seed, ..small() };
    let filled = |world: &mut World| {
        fill(world);
        world.get::<TileMap>(entity).expect("a map").tiles.clone()
    };
    let component = Ident::from("TileGen".to_owned());
    let add = |seed| Operation::Add {
        entity: id,
        component: component.clone(),
        value: of(seed).to_value(),
    };
    log.apply(&mut world, add(7)).expect("added");
    assert_eq!(filled(&mut world), of(7).generate());
    assert!(log.undo(&mut world).expect("undone"));
    log.apply(&mut world, add(8)).expect("added");
    assert_eq!(filled(&mut world), of(8).generate());
    let whole = Operation::Set {
        entity: id,
        component: component.clone(),
        path: String::new(),
        value: of(9).to_value(),
    };
    log.apply(&mut world, whole).expect("set");
    assert_eq!(filled(&mut world), of(9).generate());
    let text = world.save_scene(&[entity]).expect("saved");
    assert!(text.contains("tiles: [],"), "{} bytes", text.len());
    assert!(log.undo(&mut world).expect("undone"));
    assert_eq!(filled(&mut world), of(8).generate());
    world.remove::<TileGen>(entity).expect("alive");
    let terrain = TerrainGen {
        width: 40,
        height: 30,
        ..TerrainGen::default()
    };
    let made = terrain.generate();
    world.insert(entity, terrain).expect("alive");
    assert_eq!(filled(&mut world), made);
    // Without one, it saves as a map drawn by hand, which keeps its tiles.
    world.remove::<TerrainGen>(entity).expect("alive");
    let text = world.save_scene(&[entity]).expect("saved");
    let mut loaded = maps();
    let root = loaded.load_scene(&text).expect("loaded")[0];
    assert_eq!(loaded.get::<TileMap>(root).expect("a map").made_tiles, 0);
    assert_eq!(loaded.get::<TileMap>(root).expect("a map").tiles, made);
    assert!(!logged.codes.try_iter().any(|code| code == "tile_gen.kept"));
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
        (10388, 0x83c2_0817_ad07_0e51),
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
