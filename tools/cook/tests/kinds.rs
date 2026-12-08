//! The terrain's kinds of art, made in a real Blender by `tools/blender`'s library and drawn by the
//! engine's baker in the oblique look: a ground's and a cliff's 16 dual-grid pieces meet without
//! seams, a ramp turns, walls and decks reach the sides they join, a deck's ends climb to its run,
//! and props keep their budgets.
//!
//! `GG_SKIP_GPU_TESTS` skips it, and so does `GG_SKIP_BLENDER_TESTS`, which CI's jobs set. Without
//! that, a missing Blender fails it in CI and skips it elsewhere, saying so.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gg_art::blender::Blender;
use gg_art::worker::{self, Script};
use gg_engine::cook::{Bake, Baked, Frame, bake};
use gg_engine::math::{Vec3, to_radians};
use serde_json::json;

/// Makes each kind and exports it to `args["out"]`.
const MAKE: &str = r#"
import os
out = args["out"]
gg.empty()
grass = gg.materials.ground("grass", "grass", seed=1)
gg.export_set(gg.dual(grass, "grass", size=64, seed=1), out, "grass")
top = gg.materials.ground("top", "grass", seed=1)
side = gg.materials.stone("side", period=1.0, seed=2)
gg.export_set(gg.cliffs("cliff", top, side, seed=1, size=64), out, "cliff")
ramp = gg.ramp("ramp", gg.materials.ground("slope", "dirt"), side, size=64)
gg.export_glb(ramp, os.path.join(out, "ramp.glb"))
rock = gg.rock("rock", seed=3, moss=(0.05, 0.1, 0.02))
gg.finish(rock, "rock", size=64)
gg.export_glb(rock, os.path.join(out, "rock.glb"))
tree = gg.tree("tree", seed=4)
gg.finish(tree, "tree", size=128)
gg.export_glb(tree, os.path.join(out, "tree.glb"))
gg.export_glb(gg.grass("tuft", seed=5), os.path.join(out, "tuft.glb"))
gg.export_set(gg.walls("wall", gg.materials.stone("wall_stone", seed=3)), out, "wall")
trim = gg.materials.wood("deck_trim", color=(0.06, 0.03, 0.012), seed=5)
decks, fronts = gg.deck("deck", gg.materials.wood("deck_wood", seed=4), trim)
gg.export_set(decks, out, "deck")
gg.export_set(fronts, out, "deck_front")
turned = gg.turned(ramp, 1, "ramp_right")
gg.export_glb(turned, os.path.join(out, "ramp_right.glb"))
"#;

/// Whether test `test` runs: a Blender is found, and `GG_SKIP_BLENDER_TESTS` isn't set.
///
/// # Panics
///
/// - In CI (`CI` set), if no Blender is found and `GG_SKIP_BLENDER_TESTS` isn't set.
fn runs(test: &str) -> bool {
    let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    if set("GG_SKIP_BLENDER_TESTS") {
        println!("skipped: GG_SKIP_BLENDER_TESTS is set");
        return false;
    }
    let Err(failure) = Blender::find() else {
        return true;
    };
    let message = failure.message;
    assert!(!set("CI"), "{message}; GG_SKIP_BLENDER_TESTS skips it");
    // Past libtest's capture, which keeps a passing test's prints.
    let _ = writeln!(std::io::stderr(), "{test} skipped: {message}");
    false
}

/// Each kind made, linted, baked and checked.
#[test]
fn the_terrains_kinds_bake_into_pieces_that_meet() {
    if std::env::var_os("GG_SKIP_GPU_TESTS").is_some_and(|value| !value.is_empty()) {
        println!("skipped: GG_SKIP_GPU_TESTS is set");
        return;
    }
    if !runs("the_terrains_kinds_bake_into_pieces_that_meet") {
        return;
    }
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("kinds");
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).expect("the folder");
    let record = worker::start(Some("test")).expect("a worker");
    let made = worker::run(
        &record,
        &Script::Code(MAKE.to_owned()),
        &json!({"out": out}),
        Some(Duration::from_secs(600)),
    );
    let _ = worker::stop(&record);
    if let Err(failure) = made {
        panic!("{}: {}", failure.code, failure.message);
    }

    let set = |stem: &str| -> Vec<PathBuf> {
        (0..16)
            .map(|k| out.join(format!("{stem}_{k:02}.glb")))
            .collect()
    };
    let (grounds, cliffs) = (set("grass"), set("cliff"));
    let (walls, decks, fronts) = (set("wall"), set("deck"), set("deck_front"));
    let props = ["ramp", "rock", "tree", "tuft"].map(|name| out.join(format!("{name}.glb")));
    // Budgets of triangles, by kind.
    for (paths, most) in [
        (&grounds[..], 2),
        (&cliffs[..], 1_000),
        (&props[..1], 12),
        (&props[1..2], 400),
        (&props[2..3], 1_000),
        (&props[3..], 100),
        (&walls[..], 60),
        (&decks[..], 160),
        (&fronts[..], 160),
    ] {
        for path in paths {
            let lint = gg_art::lint::lint(path).expect("lints");
            assert!(!lint.failed(), "{}: {:?}", path.display(), lint.findings);
            assert!(
                lint.triangles <= most,
                "{} has {} triangles",
                path.display(),
                lint.triangles
            );
        }
    }

    let tiles = Bake {
        frame: Frame::Tile(1.0),
        columns: 16,
        light: None,
        ..oblique()
    };
    let ground = bake(&refs(&grounds), &tiles).expect("the ground bakes");
    assert_eq!(ground.cell, [64, 64], "flat pieces are a tile");
    assert_eq!(coverage(&ground, 0, 0), 0.0, "piece 0 is clear");
    assert_eq!(coverage(&ground, 15, 0), 1.0, "piece 15 is whole");
    for k in [1, 2, 4, 8] {
        let share = coverage(&ground, k, 0);
        assert!((0.12..0.4).contains(&share), "piece {k} covers {share}");
    }
    meet(&ground, "ground", true);

    let cliff = bake(&refs(&cliffs), &tiles).expect("the cliffs bake");
    assert_eq!(cliff.cell, [64, 128], "a metre's cliff rises a tile");
    meet(&cliff, "cliff", false);

    let ramp = bake(
        &[&props[0]],
        &Bake {
            frame: Frame::Tile(1.0),
            directions: 4,
            light: None,
            ..oblique()
        },
    )
    .expect("the ramp bakes");
    assert_eq!(ramp.cell, [64, 128]);
    assert!(
        coverage(&ramp, 0, 0) > 0.99,
        "seen from its foot, it fills its cell"
    );
    let side = coverage(&ramp, 0, 1);
    assert!((0.4..0.9).contains(&side), "seen from a side, {side}");

    // Turned a quarter in Blender, the ramp seen from its foot is the bake's turned a quarter.
    let right = bake(&[&out.join("ramp_right.glb")], &tiles).expect("the turned ramp bakes");
    let side = coverage(&right, 0, 0);
    assert!((0.4..0.9).contains(&side), "climbing right, {side}");

    // A wall or deck reaches its cell's side where it joins, and stops short where it doesn't.
    for (paths, name) in [(&walls, "wall"), (&decks, "deck")] {
        let sides = bake(&refs(paths), &tiles).expect("the set bakes");
        let edge = |k: usize, x: u32| -> usize {
            let [left, top] = sides.at(k, 0);
            (0..sides.cell[1])
                .filter(|&y| pixel(&sides, &sides.colors, left + x, top + y)[3] > 128)
                .count()
        };
        let last = sides.cell[0] - 1;
        // Bits 2 and 8 join right and left. A deck joined on neither has rails along both.
        assert!(
            edge(2, last) > 0 && edge(8, 0) > 0,
            "{name}s reach their joins"
        );
        assert!(
            edge(8, last) == 0 || name == "deck",
            "a wall stops where it doesn't join"
        );
        assert!(
            edge(10, last) > 0 && edge(10, 0) > 0,
            "{name}: a run reaches both ends"
        );
        if name == "deck" {
            // The lowest pixel drawn in column `x`, from the cell's top.
            let lowest = |k: usize, x: u32| -> u32 {
                let [left, top] = sides.at(k, 0);
                (0..sides.cell[1])
                    .rev()
                    .find(|&y| pixel(&sides, &sides.colors, left + x, top + y)[3] > 128)
                    .expect("a column drawn")
            };
            // An end climbs toward its join, a third of a tile or more, to the run's height.
            let third = sides.cell[0] / 3;
            for (k, open, joined) in [(2, 0, last), (8, last, 0)] {
                assert!(
                    lowest(k, open) >= lowest(k, joined) + third,
                    "deck end {k} climbs toward its join: {} to {}",
                    lowest(k, open),
                    lowest(k, joined)
                );
            }
            assert!(
                lowest(10, 0).abs_diff(lowest(2, last)) <= 2,
                "an end meets the run"
            );
        }
    }

    // A deck's front holds its rails in front of the middle row: the near rail of a run across
    // the view, a side rail's near half along it, and nothing where every side joins.
    let front = bake(&refs(&fronts), &tiles).expect("the fronts bake");
    for (k, drawn) in [(10, true), (5, true), (15, false)] {
        let covered = coverage(&front, k, 0);
        assert_eq!(covered > 0.0, drawn, "deck front {k} covers {covered}");
    }

    let standing = bake(&refs(&props[1..]), &oblique()).expect("the props bake");
    let shadows = standing
        .shadows
        .as_ref()
        .expect("the look's light casts shadows");
    for (model, name) in ["rock", "tree", "tuft"].iter().enumerate() {
        assert!(coverage(&standing, model, 0) > 0.0, "the {name} draws");
        let [left, top] = standing.at(model, 0);
        let shaded = (0..standing.cell[1])
            .flat_map(|y| (0..standing.cell[0]).map(move |x| (x, y)))
            .filter(|&(x, y)| pixel(&standing, shadows, left + x, top + y)[3] > 128)
            .count();
        assert!(shaded > 0, "the {name} casts a shadow");
    }
    let _ = std::fs::remove_dir_all(&out);
}

fn refs(paths: &[PathBuf]) -> Vec<&Path> {
    paths.iter().map(PathBuf::as_path).collect()
}

/// The built-in oblique look as a bake, in one direction.
fn oblique() -> Bake {
    let (_, look) = gg_api::Look::BUILT_IN
        .iter()
        .find(|(name, _)| *name == "oblique")
        .expect("oblique is built in");
    Bake {
        directions: 1,
        pitch: to_radians(look.pitch),
        yaw: to_radians(look.yaw),
        y_scale: look.y_scale(),
        pixels_per_metre: Some(look.pixels_per_metre),
        light: Some(Vec3::from(look.light)),
        ..Bake::default()
    }
}

fn pixel(baked: &Baked, sheet: &[u8], x: u32, y: u32) -> [u8; 4] {
    let at = ((y * baked.size[0] + x) * 4) as usize;
    sheet[at..at + 4].try_into().expect("a pixel")
}

/// The share of model `model`'s cell facing row `direction` that it covers.
fn coverage(baked: &Baked, model: usize, direction: u32) -> f64 {
    let [left, top] = baked.at(model, direction);
    let [width, height] = baked.cell;
    let covered = (0..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .filter(|&(x, y)| pixel(baked, &baked.colors, left + x, top + y)[3] > 128)
        .count();
    covered as f64 / f64::from(width * height)
}

/// Every two pieces of a dual-grid set that may sit side by side meet: across their seam,
/// coverage changes in at most 3 pixels, and color little more than between the lines either side
/// of it. With `rows`, pieces above and below meet too.
///
/// Piece `a` sits left of piece `b` when `a`'s right quadrants (bits 2 and 8) are `b`'s left
/// (bits 1 and 4); above it when `a`'s lower quadrants (4 and 8) are `b`'s upper (1 and 2).
fn meet(baked: &Baked, name: &str, rows: bool) {
    let [width, height] = baked.cell;
    let column = |k: usize, x: u32| -> Vec<[u8; 4]> {
        let [left, top] = baked.at(k, 0);
        (0..height)
            .map(|y| pixel(baked, &baked.colors, left + x, top + y))
            .collect()
    };
    let row = |k: usize, y: u32| -> Vec<[u8; 4]> {
        let [left, top] = baked.at(k, 0);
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
                (rows && a >> 2 & 3 == b & 3, false),
            ];
            for (beside, across) in pairs {
                if !beside {
                    continue;
                }
                let lines = |k: usize, at: u32| {
                    if across { column(k, at) } else { row(k, at) }
                };
                let last = if across { width } else { height } - 1;
                let (seam, differ) = apart(&lines(a, last), &lines(b, 0));
                // Neighbouring lines on each side, which differ as the art does there.
                let inside = apart(&lines(a, last - 1), &lines(a, last)).0
                    + apart(&lines(b, 0), &lines(b, 1)).0;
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
