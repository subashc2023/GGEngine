//! Tile rules, tested: changes read the step's start, moves fall together, chances hold, and steps
//! keep their rate.

use super::*;

/// A world with a map of `tiles` ruled by `rules` at a step a tick.
fn ruled(tiles: &[&str], rules: Vec<TileRule>) -> (World, Entity) {
    let mut world = World::seeded(1);
    let map = TileMap {
        tiles: tiles.iter().map(|&row| row.into()).collect(),
        ..TileMap::default()
    };
    let rules = TileRules {
        rules,
        rate: 64.0,
        ..TileRules::default()
    };
    let entity = world.spawn((map, rules));
    (world, entity)
}

fn tiles(world: &World, entity: Entity) -> Vec<String> {
    world.get::<TileMap>(entity).expect("a map").tiles.clone()
}

/// Fire spreads a tile a step in every direction, because changes read the map as the step
/// started, and burns out where a rule says.
#[test]
fn changes_spread_a_tile_a_step() {
    let rules = vec![
        TileRule::change('^', "", '.'),
        TileRule::change('w', "^", '^'),
    ];
    let (mut world, map) = ruled(&["wwwww", "ww^ww", "wwwww"], rules);
    step(&mut world);
    assert_eq!(tiles(&world, map), ["w^^^w", "w^.^w", "w^^^w"]);
    step(&mut world);
    assert_eq!(tiles(&world, map), ["^...^", "^...^", "^...^"]);
    step(&mut world);
    assert_eq!(tiles(&world, map), [".....", ".....", "....."]);
    assert_eq!(world.get::<TileRules>(map).expect("rules").steps, 3);
}

/// Water falls into the spaces below it, a column together, then flows sideways past a short
/// row's end, and never off the map.
#[test]
fn moves_fall_together_and_stay_on_the_map() {
    let rules = vec![
        TileRule::moving('~', Neighbors::Below, " "),
        TileRule::moving('~', Neighbors::Sides, " "),
    ];
    let (mut world, map) = ruled(&["~", "~", " ", " ", "#  "], rules);
    step(&mut world);
    assert_eq!(tiles(&world, map), [" ", "~", "~", " ", "#  "]);
    step(&mut world);
    assert_eq!(tiles(&world, map), [" ", " ", "~", "~", "#  "]);
    // The top one wanders row 3 by its rolls until it finds the space below.
    for _ in 0..100 {
        step(&mut world);
    }
    assert_eq!(tiles(&world, map), [" ", " ", " ", "  ", "#~~"]);
}

/// A rule holds at about its chance of steps, the same in every run, and at 0 never.
#[test]
fn chances_hold_as_often_as_they_say() {
    let row = "w".repeat(100);
    let rules = vec![TileRule::change('w', "", '.').chance(0.25)];
    let (mut world, map) = ruled(&[row.as_str(); 40], rules.clone());
    step(&mut world);
    let burnt = |world: &World| {
        let rows = tiles(world, map);
        rows.iter()
            .map(|row| row.matches('.').count())
            .sum::<usize>()
    };
    let once = burnt(&world);
    assert!((900..1100).contains(&once), "{once} of 4,000");
    let (mut again, _) = ruled(&[row.as_str(); 40], rules);
    step(&mut again);
    assert_eq!(tiles(&again, map), tiles(&world, map), "rolls repeat");
    let never = vec![TileRule::change('w', "", '.').chance(0.0)];
    let (mut world, map) = ruled(&["www"], never);
    step(&mut world);
    assert_eq!(tiles(&world, map), ["www"]);
}

/// Steps keep their rate across ticks, and a rate of 0 never steps.
#[test]
fn steps_keep_their_rate() {
    let rules = vec![
        TileRule::change('a', "", 'b'),
        TileRule::change('b', "", 'a'),
    ];
    let (mut world, map) = ruled(&["a"], rules);
    world.get_mut::<TileRules>(map).expect("rules").rate = 8.0;
    for _ in 0..64 {
        step(&mut world);
    }
    assert_eq!(world.get::<TileRules>(map).expect("rules").steps, 8);
    world.get_mut::<TileRules>(map).expect("rules").rate = 0.0;
    step(&mut world);
    assert_eq!(world.get::<TileRules>(map).expect("rules").steps, 8);
}

/// A wide, sparse map whose dense grid exceeds [`MOST_TILES`] is skipped without expanding.
#[test]
fn wide_sparse_map_skips_dense_rule_expansion() {
    let mut world = World::seeded(1);
    let mut rows = vec![String::new(); 8192];
    rows[0] = "w".repeat(8192);
    let map = TileMap {
        tiles: rows,
        ..TileMap::default()
    };
    let rules = TileRules {
        rules: vec![TileRule::change('w', "", '.')],
        rate: 64.0,
        ..TileRules::default()
    };
    let entity = world.spawn((map, rules));
    step(&mut world);
    assert_eq!(world.get::<TileRules>(entity).expect("rules").steps, 0);
    assert!(tiles(&world, entity)[0].starts_with('w'));
}
