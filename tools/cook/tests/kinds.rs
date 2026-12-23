//! The terrain's kinds of art, the showcase's `.model` files drawn by the engine's baker in the
//! oblique look: a ground's and a cliff's 16 dual-grid pieces meet without seams and keep to their
//! tile, a ramp turns, walls and decks reach the sides they join, and a deck's ends climb to its run.
//!
//! `GG_SKIP_GPU_TESTS` skips it.

use std::path::{Path, PathBuf};

use gg_engine::cook::{Bake, Baked, Frame, bake};

mod support;
use support::{oblique, pixel};

/// The sets baked, 16 pieces each, in the sheet's order.
const SETS: [&str; 6] = ["grass", "cliff", "ramps", "walls", "deck", "deck_front"];

/// A tile's side in pixels, half the look's, which is quicker and shows as much.
const SIDE: u32 = 32;

#[test]
#[cfg_attr(gg_skip_gpu_tests, ignore = "GG_SKIP_GPU_TESTS is set")]
fn the_terrains_kinds_bake_into_pieces_that_meet() {
    let art = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../games/showcase/art/terrain");
    let paths = SETS.map(|name| art.join(format!("{name}.model")));
    let baked = bake(
        &paths.each_ref().map(PathBuf::as_path),
        &Bake {
            frame: Frame::Tile(1.0),
            columns: 16,
            light: None,
            pixels_per_metre: Some(SIDE as f32),
            ..oblique()
        },
    )
    .unwrap_or_else(|error| panic!("{error:#}"));
    for (path, made) in &baked.modeled {
        assert_eq!(made.findings, [], "{}", path.display());
    }
    assert_eq!(baked.names.len(), SETS.len() * 16);
    assert_eq!(baked.names[7], "grass_07");
    // The tallest is a metre's cliff, which rises a tile and no more, or it would draw over the row
    // behind.
    assert_eq!(baked.cell, [SIDE, 2 * SIDE]);
    let set = |name: &str| SETS.iter().position(|set| *set == name).expect("baked") * 16;
    let last = SIDE - 1;

    let grass = set("grass");
    let whole = coverage(&baked, grass + 15, SIDE);
    assert_eq!(whole, 1.0, "piece 15 covers its square");
    for k in [1, 2, 4, 8] {
        let share = coverage(&baked, grass + k, SIDE);
        assert!((0.12..0.5).contains(&share), "piece {k} covers {share}");
    }
    meet(&baked, grass, "ground", true);
    meet(&baked, set("cliff"), "cliff", false);

    // Climbing up, right, down and left.
    let ramps = set("ramps");
    let whole = coverage(&baked, ramps, 0);
    assert!(whole > 0.97, "seen from its foot, it fills its cell");
    for (ramp, high) in [(1, [false, true]), (3, [true, false])] {
        let side = coverage(&baked, ramps + ramp, 0);
        assert!((0.4..0.9).contains(&side), "seen from a side, {side}");
        let seen = [SIDE / 4, SIDE * 3 / 4].map(|x| covered(&baked, ramps + ramp, x, SIDE / 2));
        assert_eq!(seen, high, "the high end of ramp {ramp}");
    }

    // A wall or deck reaches its cell's side where it joins, and a wall stops short where it doesn't.
    let edge = |piece: usize, x: u32| (0..2 * SIDE).any(|y| covered(&baked, piece, x, y));
    let (walls, deck) = (set("walls"), set("deck"));
    // Bits 2 and 8 join right and left. A deck joined on neither has rails along both.
    for (piece, x) in [(2, last), (8, 0), (10, 0), (10, last)] {
        assert!(edge(walls + piece, x), "wall {piece} reaches its join");
        assert!(edge(deck + piece, x), "deck {piece} reaches its join");
    }
    assert!(
        !edge(walls + 8, last),
        "a left arm stops short on the right"
    );
    assert!(!edge(walls + 2, 0), "a right arm stops short on the left");

    // The lowest pixel a deck draws in column `x`, from the cell's top. An end climbs toward its
    // join, a third of a tile or more, to the run's height.
    let lowest = |piece: usize, x: u32| -> u32 {
        let mut rows = (0..2 * SIDE).rev();
        rows.find(|&y| covered(&baked, deck + piece, x, y))
            .expect("a column drawn")
    };
    for (end, open, joined) in [(2, 0, last), (8, last, 0)] {
        let (open, joined) = (lowest(end, open), lowest(end, joined));
        assert!(
            open >= joined + SIDE / 3,
            "deck end {end} climbs toward its join: {open} to {joined}"
        );
    }
    let run = lowest(10, 0);
    assert!(run.abs_diff(lowest(2, last)) <= 1, "an end meets the run");

    // A deck's front holds its rails in front of the middle row: the near rail of a run across
    // the view, a side rail's near half along it, and nothing where every side joins.
    for (piece, drawn) in [(10, true), (5, true), (15, false)] {
        let share = coverage(&baked, set("deck_front") + piece, 0);
        assert_eq!(share > 0.0, drawn, "deck front {piece} covers {share}");
    }
}

/// Whether model `model` covers the pixel at `x` and `y` of its cell.
fn covered(baked: &Baked, model: usize, x: u32, y: u32) -> bool {
    let [left, top] = baked.at(model, 0);
    pixel(baked, &baked.colors, left + x, top + y)[3] > 128
}

/// The share of model `model`'s cell from row `from` down that it covers.
fn coverage(baked: &Baked, model: usize, from: u32) -> f64 {
    let [width, height] = baked.cell;
    let count = (from..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .filter(|&(x, y)| covered(baked, model, x, y))
        .count();
    count as f64 / f64::from(width * (height - from))
}

/// Every two pieces of a dual-grid set that may sit side by side meet: across their seam,
/// coverage changes in at most 3 pixels, and color little more than between the lines either side
/// of it. The set's first piece is model `first`. Pieces of `flat` ground, drawn as their squares
/// alone, meet above and below too.
///
/// Piece `a` sits left of piece `b` when `a`'s right quadrants (bits 2 and 8) are `b`'s left
/// (bits 1 and 4); above it when `a`'s lower quadrants (4 and 8) are `b`'s upper (1 and 2).
fn meet(baked: &Baked, first: usize, name: &str, flat: bool) {
    for piece in 0..16 {
        assert_eq!(
            coverage(baked, first + piece, 0) > 0.0,
            piece != 0,
            "{name} piece {piece}"
        );
    }
    let [width, height] = baked.cell;
    let over = if flat { height - width } else { 0 };
    let column = |k: usize, x: u32| -> Vec<[u8; 4]> {
        let [left, top] = baked.at(first + k, 0);
        (over..height)
            .map(|y| pixel(baked, &baked.colors, left + x, top + y))
            .collect()
    };
    let row = |k: usize, y: u32| -> Vec<[u8; 4]> {
        let [left, top] = baked.at(first + k, 0);
        (0..width)
            .map(|x| pixel(baked, &baked.colors, left + x, top + y))
            .collect()
    };
    // How far apart two lines of pixels are where both are covered, and how many differ in
    // coverage.
    let apart = |a: &[[u8; 4]], b: &[[u8; 4]]| -> (f64, usize) {
        let (mut sum, mut both, mut differ) = (0.0, 0, 0);
        for (p, q) in a.iter().zip(b) {
            match (p[3] > 128, q[3] > 128) {
                (true, true) => {
                    both += 1;
                    sum += (0..3).map(|c| f64::from(p[c].abs_diff(q[c]))).sum::<f64>();
                }
                (false, false) => {}
                _ => differ += 1,
            }
        }
        (if both > 0 { sum / both as f64 } else { 0.0 }, differ)
    };
    for a in 1..16_usize {
        for b in 1..16_usize {
            let pairs = [
                (a >> 1 & 1 == b & 1 && a >> 3 & 1 == b >> 2 & 1, true),
                (flat && a >> 2 & 3 == b & 3, false),
            ];
            for (beside, across) in pairs {
                if !beside {
                    continue;
                }
                let lines = |k: usize, at: u32| {
                    if across { column(k, at) } else { row(k, at) }
                };
                let last = if across { width } else { height } - 1;
                let near = if across { 0 } else { over };
                let (seam, differ) = apart(&lines(a, last), &lines(b, near));
                // Neighbouring lines on each side, which differ as the art does there.
                let inside = apart(&lines(a, last - 1), &lines(a, last)).0
                    + apart(&lines(b, near), &lines(b, near + 1)).0;
                let way = if across { "left of" } else { "above" };
                assert!(
                    differ <= 3,
                    "{name}: {differ} pixels' coverage differs with {a} {way} {b}"
                );
                assert!(
                    seam <= inside + 6.0,
                    "{name}: {a} {way} {b} differ by {seam}, their sides by {inside}"
                );
            }
        }
    }
}
