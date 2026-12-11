use super::wfc::Model;
use super::*;
use crate::tile_gen::{Generator, mix};
use crate::{TileMap, TileWorld, World};

fn generator(seed: u64) -> TerrainGen {
    TerrainGen {
        seed,
        width: 96,
        height: 64,
        ..TerrainGen::default()
    }
}

/// The share of the square of `side` tiles from `corner` that is `symbol`.
fn share_of(maker: &TerrainMaker, corner: [i64; 2], side: usize, symbol: char) -> f64 {
    let mut bytes = vec![0; side * side];
    maker.square(corner, side, &mut bytes);
    let count = bytes
        .iter()
        .filter(|&&byte| maker.symbol_of(byte) == symbol)
        .count();
    count as f64 / bytes.len() as f64
}

/// A tile depends only on its place: squares made from any corner, and tiles made one at a time,
/// agree, and so does a map's fill.
#[test]
fn tiles_agree_however_theyre_made() {
    let terrain = generator(7);
    let maker = terrain.maker();
    let mut whole = vec![0; 64 * 64];
    maker.square([-32, -32], 64, &mut whole);
    let mut part = vec![0; 32 * 32];
    maker.square([0, 0], 32, &mut part);
    for y in 0..32 {
        for x in 0..32 {
            assert_eq!(whole[(y + 32) * 64 + x + 32], part[y * 32 + x]);
            let symbol = maker.symbol_at(x as i64, y as i64);
            assert_eq!(symbol, maker.symbol_of(part[y * 32 + x]));
            assert_eq!(
                maker.byte_at(x as i64, y as i64),
                part[y * 32 + x],
                "{x}, {y}"
            );
        }
    }
    let rows = terrain.generate();
    assert_eq!((rows.len(), rows[0].chars().count()), (64, 96));
    for (row, text) in (0..).zip(&rows) {
        for (column, symbol) in (0..).zip(text.chars()) {
            assert_eq!(symbol, maker.symbol_at(column, row), "{column}, {row}");
        }
    }
}

/// Biomes take the shares of heights they say, whatever the seed: the lowest fifth is deep water.
#[test]
fn biomes_take_their_shares() {
    let terrain = TerrainGen {
        deposits: Vec::new(),
        sites: Vec::new(),
        rivers: 0.0,
        scale: 48.0,
        ..TerrainGen::default()
    };
    for seed in [1, 2] {
        let maker = TerrainGen {
            seed,
            ..terrain.clone()
        }
        .maker();
        let deep = share_of(&maker, [0, 0], 512, '~');
        let mountains = share_of(&maker, [0, 0], 512, 'M');
        assert!((0.12..0.28).contains(&deep), "seed {seed}: {deep}");
        assert!(
            (0.03..0.13).contains(&mountains),
            "seed {seed}: {mountains}"
        );
    }
}

/// Rivers, deposits and sites each show, and sites stand only on what they may be on.
#[test]
fn rivers_deposits_and_sites_show() {
    let terrain = TerrainGen {
        seed: 3,
        ..TerrainGen::default()
    };
    let maker = terrain.maker();
    let side = 384;
    let corner = [1000, -2000];
    for (symbol, least) in [
        ('i', 0.002),
        ('c', 0.002),
        ('k', 0.002),
        ('#', 1e-4),
        ('=', 1e-4),
    ] {
        let share = share_of(&maker, corner, side, symbol);
        assert!(share > least, "{symbol}: {share}");
    }
    // Shallow water where height says land is a river.
    let no_rivers = TerrainGen {
        rivers: 0.0,
        ..terrain.clone()
    };
    let rivers = share_of(&maker, corner, side, 'w');
    let without = share_of(&no_rivers.maker(), corner, side, 'w');
    assert!(rivers > without + 0.005, "{rivers} against {without}");
    // Every tile a site builds stands on ground it may be on.
    let site = &maker.sites[0];
    for row in corner[1]..corner[1] + side as i64 {
        for column in corner[0]..corner[0] + side as i64 {
            if maker.site_at(0, column, row).is_some() {
                assert!(site.on.has(maker.ground(column, row)), "{column}, {row}");
            }
        }
    }
}

/// A world 68 billion tiles out is made as finely as at its origin.
#[test]
fn terrain_far_out_is_made() {
    let maker = generator(11).maker();
    let far = 1i64 << 36;
    let mut bytes = vec![0; 64 * 64];
    maker.square([far, -far], 64, &mut bytes);
    let mut kinds: Vec<u8> = bytes.clone();
    kinds.sort_unstable();
    kinds.dedup();
    assert!(kinds.len() >= 2, "{kinds:?}");
}

/// Every platform makes the same terrain: a hash of a square, pinned.
#[test]
fn terrain_is_the_same_everywhere() {
    let maker = generator(2027).maker();
    let mut bytes = vec![0; 128 * 128];
    maker.square([-5000, 3000], 128, &mut bytes);
    let hash = (bytes.iter()).fold(0x243f_6a88_85a3_08d3, |hash, &byte| {
        let level = u64::from(maker.level_of(byte)) << 32 | TerrainMaker::slope_of(byte) as u64;
        mix(hash ^ u64::from(maker.symbol_of(byte)) ^ level << 21)
    });
    // A change here is a change to what every seed makes: rewrite it only for one meant.
    assert_eq!(hash, 17_942_675_518_625_410_648);
}

/// The digest changes with what the generator makes, and not with `made`.
#[test]
fn digest_follows_the_generator() {
    let terrain = TerrainGen::default();
    let digest = terrain.digest();
    assert_ne!(digest, 0);
    let made = TerrainGen {
        made: 5,
        ..terrain.clone()
    };
    assert_eq!(made.digest(), digest);
    let mut changed = terrain.clone();
    changed.sites[0].example[1].push('#');
    assert_ne!(changed.digest(), digest);
    let mut changed = terrain;
    changed.deposits[0].share = 0.5;
    assert_ne!(changed.digest(), digest);
}

/// A map beside a generator fills, and a world beside one reads its tiles.
#[test]
fn maps_and_worlds_take_terrain() {
    let mut world = World::default();
    world.register::<TerrainGen>().expect("registers");
    world.register::<TileMap>().expect("registers");
    world.register::<TileWorld>().expect("registers");
    let terrain = generator(5);
    let map = world.spawn((terrain.clone(), TileMap::default()));
    let tiles = world.spawn((terrain.clone(), TileWorld::default()));
    crate::tile_gen::fill(&mut world);
    let filled = &world.get::<TileMap>(map).expect("a map").tiles;
    assert_eq!(filled, &terrain.generate());
    let generator = Generator::of(&world, tiles);
    let tile_world = world.get::<TileWorld>(tiles).expect("a world");
    assert_eq!(
        tile_world.tile(generator, [40, 21]),
        terrain.maker().symbol_at(40, 21)
    );
}

/// An example of rooms makes a rectangle whose every window shows in it, its border kept.
#[test]
fn wave_function_collapse_keeps_to_its_example() {
    let site = &default_sites()[0];
    let model = Model::learn(&site.example, true, '?').expect("learns");
    assert!(model.patterns() > 10, "{}", model.patterns());
    let size = [24, 18];
    let tiles = model.solve(size, 9, Some('?')).expect("solves");
    let again = model.solve(size, 9, Some('?')).expect("solves");
    assert_eq!(tiles, again, "the same seed makes the same rectangle");
    let symbol = |x: usize, y: usize| model.palette()[usize::from(tiles[y * size[0] + x])];
    for y in 0..size[1] {
        for x in 0..size[0] {
            let edge = x == 0 || y == 0 || x == size[0] - 1 || y == size[1] - 1;
            if edge {
                assert_eq!(symbol(x, y), '?', "{x}, {y}");
            }
        }
    }
    // Every 3 by 3 window of the rectangle is one of the example's.
    for y in 0..size[1] - 2 {
        for x in 0..size[0] - 2 {
            let window = std::array::from_fn(|cell| tiles[(y + cell / 3) * size[0] + x + cell % 3]);
            assert!(model.learned(&window), "{x}, {y}");
        }
    }
    let walls = tiles
        .iter()
        .filter(|&&at| model.palette()[usize::from(at)] == '#');
    assert!(walls.count() > 10);
}

/// An example too small or too large to learn, a solve whose wave passes its cap, and a border it
/// lacks solve to nothing, and a load from another run refuses oversized site examples.
#[test]
fn wave_function_collapse_refuses_what_it_cant() {
    assert!(Model::learn(&["ab".to_owned(), "ba".to_owned()], false, '?').is_none());
    let model =
        Model::learn(&["#=#", "#=#", "#=#"].map(str::to_owned), false, '?').expect("learns");
    assert!(model.solve([5, 5], 1, Some('?')).is_none());

    // A ragged example of 1,024 columns beside 128 empty rows asks for 131,072 padded cells, past
    // `MOST_EXAMPLE_CELLS`, and fails before building its grid.
    let mut ragged = vec!["#".repeat(1024)];
    ragged.resize(128, String::new());
    assert!(Model::learn(&ragged, false, '?').is_none());

    let mut host = crate::World::seeded(1);
    host.register::<TerrainGen>().expect("registers");
    let bad_cells = TerrainGen {
        sites: vec![super::Site {
            example: ragged,
            ..super::Site::default()
        }],
        ..TerrainGen::default()
    };
    let entity = host.spawn(bad_cells);
    let mut text = String::new();
    host.save_whole(&mut text).expect("saved");

    let mut client = crate::World::seeded(2);
    client.register::<TerrainGen>().expect("registers");
    let budget = crate::ecs::Budget::another_run();
    let refused = client
        .load_whole_within((1..).zip(text.lines()), true, &budget)
        .expect_err("ragged site example past MOST_EXAMPLE_CELLS");
    assert_eq!(refused.code(), "snapshot.too_large", "{refused:#}");

    // A 256 by 256 site (64,516 windows) with > 130 patterns exceeds `MOST_WAVE`.
    let mut dense = Vec::new();
    for y in 0..24u32 {
        let row: String = (0..24u32)
            .map(|x| char::from_u32(b'a' as u32 + ((x * 7 + y * 13 + x * y) % 19)).expect("ascii"))
            .collect();
        dense.push(row);
    }
    let learned = Model::learn(&dense, true, '?').expect("within MOST_PATTERNS");
    assert!(learned.patterns() > 131, "{}", learned.patterns());
    assert!(learned.solve([256, 256], 1, None).is_none());
    let small_heavy = super::Site {
        example: dense.clone(),
        across: 3,
        down: 3,
        ..super::Site::default()
    };
    host.get_mut::<TerrainGen>(entity).expect("alive").sites = vec![small_heavy; 1024];
    text.clear();
    host.save_whole(&mut text).expect("saved");
    let budget = crate::ecs::Budget::another_run();
    let refused = client
        .load_whole_within((1..).zip(text.lines()), true, &budget)
        .expect_err("retained Model::beside tables across many sites exceed Budget");
    assert_eq!(refused.code(), "snapshot.too_large", "{refused:#}");

    host.get_mut::<TerrainGen>(entity).expect("alive").sites = vec![super::Site {
        example: dense,
        across: 256,
        down: 256,
        ..super::Site::default()
    }];
    text.clear();
    host.save_whole(&mut text).expect("saved");
    let budget = crate::ecs::Budget::another_run();
    let refused = client
        .load_whole_within((1..).zip(text.lines()), true, &budget)
        .expect_err("wave states past MOST_WAVE");
    assert_eq!(refused.code(), "snapshot.too_large", "{refused:#}");
}

/// Levels take the shares of heights their terraces say, every tile below a higher one is at a
/// cliff's foot or a ramp, and each ramp climbs one step from level ground.
#[test]
fn terraces_step_the_land_with_cliffs_and_ramps() {
    let maker = TerrainGen {
        seed: 4,
        ..TerrainGen::default()
    }
    .maker();
    let side = 384;
    let corner = [-700, 300];
    let mut bytes = vec![0; side * side];
    maker.square(corner, side, &mut bytes);
    let count = |keep: &dyn Fn(u8) -> bool| bytes.iter().filter(|&&byte| keep(byte)).count();
    let share = |keep: &dyn Fn(u8) -> bool| count(keep) as f64 / bytes.len() as f64;
    let raised = share(&|byte| maker.level_of(byte) >= 1);
    let highest = share(&|byte| maker.level_of(byte) == 3);
    assert!((0.3..0.7).contains(&raised), "{raised}");
    assert!((0.05..0.35).contains(&highest), "{highest}");
    let at = |x: usize, y: usize| bytes[y * side + x];
    let (mut ramps, mut feet) = (0, 0);
    for y in 1..side - 1 {
        for x in 1..side - 1 {
            let level = maker.level_of(at(x, y));
            let around = [
                [0, -1],
                [1, 0],
                [0, 1],
                [-1, 0],
                [1, -1],
                [1, 1],
                [-1, 1],
                [-1, -1],
            ]
            .map(|[dx, dy]: [i64; 2]| {
                maker.level_of(at((x as i64 + dx) as usize, (y as i64 + dy) as usize))
            });
            let slope = TerrainMaker::slope_of(at(x, y));
            let higher = around.iter().any(|&near| near > level);
            assert_eq!(slope != Slope::Flat, higher, "{x}, {y}");
            match slope {
                Slope::Ramp => {
                    ramps += 1;
                    assert!(around.iter().all(|&near| near <= level + 1), "{x}, {y}");
                    // Along a straight cliff, so the stairs cut through its face.
                    let beside = [[4, 7], [4, 5], [5, 6], [6, 7]];
                    let climbs = (0..4).any(|side| {
                        around[side] == level + 1
                            && beside[side].iter().all(|&at| around[at] == level + 1)
                            && [1, 2, 3]
                                .iter()
                                .all(|turn| around[(side + turn) % 4] == level)
                    });
                    assert!(climbs, "{x}, {y}");
                    assert!(".dg^".contains(maker.symbol_of(at(x, y))), "{x}, {y}");
                }
                Slope::Foot => feet += 1,
                Slope::Flat => {}
            }
        }
    }
    assert!(
        ramps > 20 && feet > 20 * ramps,
        "{ramps} ramps, {feet} feet"
    );
}

/// Walkers can't stand at a cliff's foot, whatever is built there, and can on a ramp.
#[test]
fn cliff_feet_block_walkers() {
    use crate::PathGrid;
    use crate::colony::grid::{BLOCKED, Source};
    let mut world = World::default();
    world.register::<TerrainGen>().expect("registers");
    world.register::<TileWorld>().expect("registers");
    world.register::<PathGrid>().expect("registers");
    let terrain = TerrainGen {
        seed: 4,
        ..TerrainGen::default()
    };
    let maker = terrain.maker();
    let find = |slope: Slope| {
        (0..4096i64)
            .map(|at| [at % 64, at / 64])
            .find(|&[x, y]| TerrainMaker::slope_of(maker.byte_at(x, y)) == slope)
            .expect("found")
    };
    let [foot, ramp] = [find(Slope::Foot), find(Slope::Ramp)];
    let mut tiles = TileWorld::default();
    tiles.set(Some(&terrain), foot, '=');
    let grid = world.spawn((terrain.clone(), tiles, PathGrid::default()));
    let source = Source::of(&world, grid, None, Default::default()).expect("a grid");
    assert_eq!(source.class(foot), BLOCKED);
    assert_ne!(source.class(ramp), BLOCKED);
    let tile_world = world.get::<TileWorld>(grid).expect("a world");
    assert_eq!(tile_world.level(Some(&terrain), ramp).1, Slope::Ramp);
    let mut classes = [0; crate::tile_world::AREA];
    let (key, place) = crate::tile_world::chunk_of(foot).expect("a chunk");
    source.fill(key, &mut classes);
    assert_eq!(classes[usize::from(place)], BLOCKED);
}

/// Caves wind through mountains alone, and open as mouths where they meet ground outside.
#[test]
fn caves_wind_through_mountains_to_mouths() {
    let terrain = TerrainGen {
        seed: 6,
        deposits: Vec::new(),
        sites: Vec::new(),
        ..TerrainGen::default()
    };
    let maker = terrain.maker();
    let side = 512;
    let mut bytes = vec![0; side * side];
    maker.square([0, 0], side, &mut bytes);
    let at = |x: usize, y: usize| maker.symbol_of(bytes[y * side + x]);
    let [mut caves, mut mouths, mut mountains] = [0; 3];
    for y in 1..side - 1 {
        for x in 1..side - 1 {
            let sides = [at(x, y - 1), at(x + 1, y), at(x, y + 1), at(x - 1, y)];
            let inside = |symbol: char| "Mvo".contains(symbol);
            match at(x, y) {
                'v' => {
                    caves += 1;
                    assert!(sides.into_iter().all(inside), "a cave inside, at {x}, {y}");
                }
                'o' => {
                    mouths += 1;
                    assert!(
                        !sides.into_iter().all(inside),
                        "a mouth outside, at {x}, {y}"
                    );
                }
                'M' => mountains += 1,
                _ => {}
            }
        }
    }
    let share = f64::from(caves + mouths) / f64::from(caves + mouths + mountains);
    assert!(
        (0.04..0.3).contains(&share),
        "caves take {share} of mountains"
    );
    assert!(
        mouths > 0 && caves > 4 * mouths,
        "{caves} caves, {mouths} mouths"
    );
    let none = TerrainGen {
        caves: 0.0,
        ..terrain
    };
    let none = none.maker();
    let dug = (0..side * side)
        .map(|at| [(at % side) as i64, (at / side) as i64])
        .any(|[x, y]| "vo".contains(none.symbol_at(x, y)));
    assert!(!dug, "no caves without `caves`");
}
