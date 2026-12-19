//! Tile worlds: made alike in any order, edits kept canonical, chunks kept near what needs them,
//! hashed and saved by their edits alone, and colliding near bodies.

use gg_core::math::{DVec2, DVec3, Vec3};

use super::*;
use crate::{
    BodyType, BoxCollider2D, RigidBody2D, StreamingSource, TileGen, Transform, World,
    step_animation, step_physics,
};

fn generator(seed: u64) -> TileGen {
    TileGen {
        seed,
        width: 96,
        height: 80,
        ..TileGen::default()
    }
}

fn legend() -> Vec<Tile> {
    let solid = ['g', 'd', '#', 'o'].map(|symbol| Tile::new(symbol, 0).solid());
    let open = [' ', '~'].map(|symbol| Tile::new(symbol, 0));
    solid.into_iter().chain(open).collect()
}

/// A static tile world of `seed`'s generator at the origin.
fn spawn_world(world: &mut World, seed: u64) -> Entity {
    let tiles = TileWorld {
        legend: legend().into(),
        ..TileWorld::default()
    };
    let body = RigidBody2D {
        body_type: BodyType::Static,
        ..RigidBody2D::default()
    };
    world.spawn((Transform::IDENTITY, body, tiles, generator(seed)))
}

fn tick(world: &mut World, ticks: u32) {
    for _ in 0..ticks {
        step_animation(world);
        step_physics(world);
    }
}

fn registered() -> World {
    let mut world = World::seeded(1);
    for registered in [
        world.register::<Transform>(),
        world.register::<RigidBody2D>(),
        world.register::<BoxCollider2D>(),
        world.register::<TileWorld>(),
        world.register::<TileGen>(),
        world.register::<StreamingSource>(),
        world.register_saved::<crate::Physics2D>(),
    ] {
        registered.expect("registered");
    }
    world
}

/// A tile world's tiles are its generator's map's where the map reaches, and every chunk is made
/// alike in any order.
#[test]
fn a_world_is_its_generators_map_made_a_chunk_at_a_time() {
    let generator = generator(11);
    let map = generator.generate();
    let tiles = TileWorld::default();
    for (row, line) in (0..).zip(&map) {
        for (column, symbol) in (0..).zip(line.chars()) {
            assert_eq!(tiles.tile(Some(&generator), [column, row]), symbol);
        }
    }
    let keys: Vec<ChunkKey> = (-2..4).flat_map(|y| (-3..3).map(move |x| [x, y])).collect();
    let [mut forward, mut backward] = [Made::default(), Made::default()];
    forward.renew(Some((&generator).into()));
    backward.renew(Some((&generator).into()));
    forward.want(&keys, 1, 64);
    let reversed: Vec<ChunkKey> = keys.iter().rev().copied().collect();
    for key in &reversed {
        backward.want(&[*key], 1, 64);
    }
    for &key in &keys {
        let layers = forward.get(key).expect("made");
        assert_eq!(Some(layers), backward.get(key), "{key:?}");
        let [column, row] = chunk_corner(key);
        let maker = forward.maker().expect("a generator");
        for (place, &layer) in (0..).zip(layers.iter()) {
            let at = [column + place % 32, row + place / 32];
            assert_eq!(maker.symbol_of(layer), tiles.tile(Some(&generator), at));
        }
    }
}

/// Chunks billions of tiles out are made, and placed, as exactly as those at the origin.
#[test]
fn chunks_billions_of_tiles_out_are_made_exactly() {
    let generator = generator(5);
    let far = [3_000_000_000, 2_000_000_000];
    let (key, place) = chunk_of(far).expect("within i32's chunks");
    assert_eq!(chunk_corner(key), [far[0] - i64::from(place % 32), far[1]]);
    let mut made = Made::default();
    made.renew(Some((&generator).into()));
    made.want(&[key], 1, 4);
    let layers = made.get(key).expect("made");
    let tiles = TileWorld::default();
    let maker = made.maker().expect("a generator");
    let corner = chunk_corner(key);
    for (place, &layer) in (0..).zip(layers.iter()) {
        let at = [corner[0] + place % 32, corner[1] + place / 32];
        assert_eq!(maker.symbol_of(layer), tiles.tile(Some(&generator), at));
    }
    // Deep under the surface: stone, ore, caves and lava, not all air.
    assert!(layers.iter().any(|&layer| layer != 0), "underground");
    let middle = TileWorld::middle(far);
    assert_eq!(TileWorld::tile_at(middle), Some(far));
    assert_eq!(chunk_of([i64::from(i32::MAX) * 32 + 32, 0]), None);
}

/// Edits keep only tiles that differ from the generator's, read back as written, and digest alike
/// whatever order they're made in.
#[test]
fn edits_hold_only_changed_tiles() {
    let generator = generator(3);
    let mut tiles = TileWorld {
        legend: legend().into(),
        ..TileWorld::default()
    };
    let at = [10, 70];
    let made = tiles.tile(Some(&generator), at);
    assert!(!tiles.set(Some(&generator), at, made), "unchanged");
    assert!(tiles.set(Some(&generator), at, 'x'));
    assert_eq!(tiles.edits.len(), 1);
    assert!(tiles.set(Some(&generator), at, made));
    assert!(tiles.edits.is_empty(), "set back");
    let places = [
        [0, 0],
        [1, 0],
        [2, 0],
        [40, 0],
        [-1, -1],
        [5_000_000_000, 7],
    ];
    let mut forward = tiles.clone();
    for &at in &places {
        forward.set(Some(&generator), at, '*');
    }
    let mut backward = tiles.clone();
    for &at in places.iter().rev() {
        backward.set(Some(&generator), at, '*');
    }
    assert_eq!(forward.edits, backward.edits);
    let mut world = World::default();
    let [a, b] = [forward, backward].map(|tiles| world.spawn((tiles,)));
    let digest = |entity| {
        let mut one = World::seeded(1);
        one.spawn((world.get::<TileWorld>(entity).expect("alive").clone(),));
        one.hash()
    };
    assert_eq!(digest(a), digest(b));
    let written = world.get::<TileWorld>(a).expect("alive").edits.to_value();
    let read = TileEdits::from_value(&written).expect("read");
    assert_eq!(read, world.get::<TileWorld>(a).expect("alive").edits);
    assert_eq!(read.chunk([0, 0]), [(0, '*'), (1, '*'), (2, '*')]);
    let bad = ChunkEdits {
        x: 0,
        y: 0,
        runs: vec![1020, 8],
        tiles: "********".into(),
    };
    let error = TileEdits::read(&[bad]).expect_err("past the chunk");
    assert_eq!(error.code(), "tile_world.edits");
}

/// Carving reaches tiles billions out, exactly, and carves each tile once.
#[test]
fn carving_far_out_changes_only_solid_tiles() {
    let generator = generator(8);
    let mut tiles = TileWorld {
        legend: legend().into(),
        ..TileWorld::default()
    };
    let at = TileWorld::middle([4_000_000_123, 900]);
    let carved = tiles.carve(Some(&generator), at, 6.0, ' ');
    assert!(carved > 50, "{carved}");
    assert_eq!(tiles.carve(Some(&generator), at, 6.0, ' '), 0, "carved");
    assert_eq!(tiles.tile(Some(&generator), [4_000_000_123, 900]), ' ');
    assert!(tiles.edits.len() <= 4);
}

/// The chunks made follow streaming sources: those near stay, those left behind go, and a world
/// never holds more than its most. A tile changed keeps its change after its chunk goes.
#[test]
fn chunks_follow_sources_and_stay_bounded() {
    let mut world = registered();
    let tiles = spawn_world(&mut world, 2);
    let source = StreamingSource { radius: 64.0 };
    let at = |x: f64| Transform::from_translation(DVec3::new(x, -100.0, 0.0));
    let viewer = world.spawn((at(0.0), source));
    let set = |world: &mut World, symbol| {
        let generator = world.get::<TileGen>(tiles).cloned();
        let edited = world.get_mut::<TileWorld>(tiles).expect("alive");
        edited.set(generator.as_ref(), [5, 100], symbol)
    };
    assert!(set(&mut world, 'x'));
    tick(&mut world, 2);
    let chunks = world.resource::<TileChunks>().expect("streamed");
    let near = chunks.len();
    // 64 units of radius about a point: 3 by 3 chunks, plus 4 more each side, less 4 corners.
    assert!((9..=25).contains(&near), "{near}");
    *world.get_mut::<Transform>(viewer).expect("alive") = at(1_000_000.0);
    tick(&mut world, 3);
    let chunks = world.resource::<TileChunks>().expect("streamed");
    assert!(chunks.len() <= 25, "left behind: {}", chunks.len());
    let [made, dropped] = chunks.counts();
    assert!(
        dropped >= near as u64 && made >= 2 * near as u64,
        "{made} {dropped}"
    );
    world.get_mut::<TileWorld>(tiles).expect("alive").most = 8;
    world
        .get_mut::<StreamingSource>(viewer)
        .expect("alive")
        .radius = 1000.0;
    tick(&mut world, 1);
    assert!(world.resource::<TileChunks>().expect("streamed").len() <= 8);
    *world.get_mut::<Transform>(viewer).expect("alive") = at(0.0);
    tick(&mut world, 1);
    let edited = world.get::<TileWorld>(tiles).expect("alive");
    let generator = world.get::<TileGen>(tiles);
    assert_eq!(
        edited.tile(generator, [5, 100]),
        'x',
        "kept as its chunk went and came"
    );
}

/// Two worlds whose tiles are alike hash alike, whichever chunks each has made; the hash kept
/// equals the hash computed afresh as tiles change.
#[test]
fn chunks_made_are_never_hashed() {
    let mut world = registered();
    let tiles = spawn_world(&mut world, 4);
    let mut other = world.clone();
    world.spawn((Transform::IDENTITY, StreamingSource { radius: 200.0 }));
    other.spawn((Transform::IDENTITY, StreamingSource { radius: 200.0 }));
    *other.get_mut::<Transform>(tiles).expect("alive") = Transform::IDENTITY;
    crate::tile_world::stream(&mut world);
    assert!(!world.resource::<TileChunks>().expect("streamed").is_empty());
    assert_eq!(world.hash(), other.hash(), "made or not");
    for column in 0..200 {
        let generator = world.get::<TileGen>(tiles).cloned();
        let edited = world.get_mut::<TileWorld>(tiles).expect("alive");
        edited.set(generator.as_ref(), [column * 37, column], 'x');
        assert_eq!(world.hash(), world.hash_afresh(None), "kept: {column}");
    }
}

/// A world with a body resting on a tile world's ground, saved as a snapshot file's bytes and
/// loaded, steps on alike; the file holds no rapier shape of the world's chunks.
#[test]
fn a_saved_tile_world_steps_on_alike() {
    let mut world = registered();
    let tiles = spawn_world(&mut world, 6);
    let generator = generator(6);
    let surface = (0..)
        .find(|&row| tiles_solid(&generator, [3, row]))
        .expect("ground");
    let at = Transform {
        translation: DVec3::new(3.5, -(surface as f64) + 2.0, 0.0),
        scale: Vec3::new(0.8, 0.8, 1.0),
        ..Transform::IDENTITY
    };
    let dropped = world.spawn((at, RigidBody2D::default(), BoxCollider2D::default()));
    tick(&mut world, 90);
    let rested = world
        .get::<Transform>(dropped)
        .expect("alive")
        .translation
        .y;
    let top = -(surface as f64);
    assert!(
        (rested - (top + 0.4)).abs() < 0.05,
        "on the ground: {rested} {top}"
    );
    let physics = world.resource::<crate::Physics2D>().expect("stepped");
    let [near, colliders] = physics.tile_world_chunks(tiles);
    assert!(
        (1..=9).contains(&near) && colliders > 0,
        "{near} {colliders}"
    );
    let mut bytes = Vec::new();
    world.save_packed(&mut bytes, None, false).expect("saved");
    let mut loaded = registered();
    loaded.load_packed(&bytes, true).expect("loaded");
    assert_eq!(loaded.hash(), world.hash(), "loaded");
    let physics = |world: &World| {
        let physics = world.resource::<crate::Physics2D>().expect("stepped");
        crate::ecs::Saved::save(physics, world).expect("saved")
    };
    let saved = physics(&world);
    assert_eq!(physics(&loaded), saved);
    assert!(
        saved.contains("stripped:true"),
        "{}",
        &saved[saved.len() - 200..]
    );
    let rapier = |world: &World| {
        let physics = world.resource::<crate::Physics2D>().expect("stepped");
        physics.rapier_text()
    };
    let whole = rapier(&world);
    assert!(
        whole == rapier(&loaded),
        "rapier's state as it was, shapes and all"
    );
    assert!(saved.len() < whole.len(), "{} {}", saved.len(), whole.len());
    // Digging under the body drops it alike in both.
    for world in [&mut world, &mut loaded] {
        let at = DVec2::new(3.5, top - 1.0);
        assert!(carve_worlds(world, at, 2.5, ' ') > 0);
    }
    for step in 0..60 {
        tick(&mut world, 1);
        tick(&mut loaded, 1);
        assert_eq!(loaded.hash(), world.hash(), "step {step}");
    }
    let fell = world
        .get::<Transform>(dropped)
        .expect("alive")
        .translation
        .y;
    assert!(fell < rested - 0.5, "fell into the hole: {fell}");
}

/// A world with a body resting on a tile world's ground, sent to another run, loads with the
/// chunks near the body made again, charged within the load's budget. It steps on as the world
/// whose physics is made again in place does, the body still on the ground.
#[test]
fn a_sent_tile_world_makes_its_chunks_again() {
    let mut world = registered();
    let tiles = spawn_world(&mut world, 6);
    let generator = generator(6);
    let surface = (0..)
        .find(|&row| tiles_solid(&generator, [3, row]))
        .expect("ground");
    let at = Transform {
        translation: DVec3::new(3.5, -(surface as f64) + 2.0, 0.0),
        scale: Vec3::new(0.8, 0.8, 1.0),
        ..Transform::IDENTITY
    };
    let dropped = world.spawn((at, RigidBody2D::default(), BoxCollider2D::default()));
    tick(&mut world, 90);
    let height = |world: &World| {
        world
            .get::<Transform>(dropped)
            .expect("alive")
            .translation
            .y
    };
    let rested = height(&world);
    let mut bytes = Vec::new();
    world.save_packed(&mut bytes, None, true).expect("saved");
    let mut loaded = registered();
    let budget = crate::ecs::Budget::another_run();
    loaded
        .load_packed_within(&bytes, true, &budget)
        .expect("loaded");
    let chunks = |world: &World| {
        let physics = world.resource::<crate::Physics2D>().expect("made");
        physics.tile_world_chunks(tiles)
    };
    assert_eq!(chunks(&loaded), chunks(&world));
    let mut made = world.clone();
    crate::physics::rebuild(&mut made, &crate::ecs::Budget::default(), None).expect("made");
    for step in 0..30 {
        tick(&mut made, 1);
        tick(&mut loaded, 1);
        assert_eq!(loaded.hash(), made.hash(), "step {step}");
    }
    assert!((height(&loaded) - rested).abs() < 0.01, "on the ground");
}

fn tiles_solid(generator: &TileGen, at: [i64; 2]) -> bool {
    let tiles = TileWorld {
        legend: legend().into(),
        ..TileWorld::default()
    };
    tiles.is_solid(tiles.tile(Some(generator), at))
}

/// Floors are the world's state: laying one changes the hash as computed afresh, and a saved world
/// loads with them.
#[test]
fn floors_are_hashed_and_saved() {
    let mut world = registered();
    let tiles = spawn_world(&mut world, 7);
    let bare = world.hash();
    let floors = |world: &mut World| world.get_mut::<TileWorld>(tiles).expect("alive").clone();
    for column in 0..50 {
        let laid = world.get_mut::<TileWorld>(tiles).expect("alive");
        assert!(laid.set_floor([column * 41, -column], Some('w')));
        assert_eq!(world.hash(), world.hash_afresh(None), "kept: {column}");
    }
    assert_ne!(world.hash(), bare);
    let mut bytes = Vec::new();
    world.save_packed(&mut bytes, None, false).expect("saved");
    let mut loaded = registered();
    loaded.load_packed(&bytes, true).expect("loaded");
    assert_eq!(loaded.hash(), world.hash());
    let laid = floors(&mut loaded);
    assert_eq!(laid.floor([41 * 3, -3]), Some('w'));
    assert_eq!(laid.floors, floors(&mut world).floors);
    for column in 0..50 {
        let laid = world.get_mut::<TileWorld>(tiles).expect("alive");
        assert!(laid.set_floor([column * 41, -column], None));
    }
    assert_eq!(world.hash(), bare, "taken up");
}

/// A solid footprint collides as its world's solid tiles do: a body rests on one standing in the
/// air, rests on it alike after a save and load, and falls once it's taken away.
#[test]
fn bodies_rest_on_footprints() {
    let mut world = registered();
    world.register::<crate::Footprint>().expect("registered");
    let tiles = spawn_world(&mut world, 6);
    let surface = (0..)
        .find(|&row| tiles_solid(&generator(6), [3, row]))
        .expect("ground");
    let row = surface - 3;
    let placed = Transform::from_translation(TileWorld::middle([2, row]).extend(0.0));
    let footprint = crate::Footprint {
        columns: 3,
        rows: 1,
        solid: true,
    };
    let shelf = world.spawn((placed, footprint));
    world.set_parent(shelf, Some(tiles)).expect("parented");
    let at = Transform {
        translation: DVec3::new(3.5, -(row as f64) + 2.0, 0.0),
        scale: Vec3::new(0.8, 0.8, 1.0),
        ..Transform::IDENTITY
    };
    let dropped = world.spawn((at, RigidBody2D::default(), BoxCollider2D::default()));
    tick(&mut world, 90);
    let height = |world: &World| {
        world
            .get::<Transform>(dropped)
            .expect("alive")
            .translation
            .y
    };
    let top = -(row as f64);
    assert!(
        (height(&world) - (top + 0.4)).abs() < 0.05,
        "on the shelf: {}",
        height(&world)
    );
    let mut bytes = Vec::new();
    world.save_packed(&mut bytes, None, false).expect("saved");
    let mut loaded = registered();
    loaded.register::<crate::Footprint>().expect("registered");
    loaded.load_packed(&bytes, true).expect("loaded");
    tick(&mut world, 10);
    tick(&mut loaded, 10);
    assert_eq!(loaded.hash(), world.hash(), "loaded");
    assert!((height(&loaded) - (top + 0.4)).abs() < 0.05, "still on it");
    world.despawn(shelf).expect("despawned");
    tick(&mut world, 60);
    assert!(height(&world) < top - 1.0, "fell: {}", height(&world));
}

/// A point picks the tile drawn there: a raised tile where it's drawn, not the tile beneath.
#[test]
fn picks_read_levels() {
    let grounds = "~w.dgT^Mick";
    let legend = (grounds.chars().zip(0..))
        .map(|(symbol, cell)| Tile::new(symbol, cell).joined(crate::Joins::Dual, "", ""))
        .collect();
    let tiles = TileWorld {
        legend,
        cliffs: Some(Tile::new(' ', 48).joined(crate::Joins::Dual, "", "")),
        ramps: Some(Tile::new(' ', 64)),
        ..TileWorld::default()
    };
    let generator = crate::TerrainGen {
        seed: 4,
        ..crate::TerrainGen::default()
    };
    let maker = Generator::from(&generator).world_maker();
    let highest = maker.levels();
    let level = |[x, y]: [i64; 2]| maker.level_of(maker.byte_at(x, y));
    // A tile on level 1 or more with nothing in front drawn over it.
    let raised = (0..128 * 128)
        .map(|at| [at % 128, at / 128])
        .filter(|&[x, y]| (2..30).contains(&(x % 32)) && (2..30).contains(&(y % 32)))
        .find(|&[x, y]| {
            let here = level([x, y]);
            here >= 1
                && (here + 1..=highest)
                    .all(|up| level([x, y - i64::from(here) + i64::from(up)]) < up)
        })
        .expect("found");
    let up = f64::from(level(raised));
    let point = TileWorld::middle(raised) + DVec2::new(0.0, up);
    assert_eq!(tiles.tile_seen(Some(&generator), point), Some(raised));
    let flat = TileWorld {
        cliffs: None,
        ramps: None,
        ..tiles
    };
    let beneath = TileWorld::tile_at(point);
    assert_eq!(flat.tile_seen(Some(&generator), point), beneath);
    assert_ne!(beneath, Some(raised));
}
