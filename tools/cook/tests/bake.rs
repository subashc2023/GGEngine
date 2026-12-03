//! Baking, tested on the GPU: a model drawn into sheets of its colors, normals and surface.
//!
//! `GG_SKIP_GPU_TESTS` skips it.

use std::path::Path;

use gg_engine::cook::{Bake, bake};

fn skipped() -> bool {
    let skip = std::env::var_os("GG_SKIP_GPU_TESTS").is_some_and(|value| !value.is_empty());
    if skip {
        println!("skipped: GG_SKIP_GPU_TESTS is set");
    }
    skip
}

/// A crate bakes into a row per direction: covered in its middle, empty in its corners, its
/// normals facing the view, and a cube's quarter turns alike.
#[test]
fn a_model_bakes_into_a_row_per_direction() {
    if skipped() {
        return;
    }
    let model = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/models/crate.gltf");
    let options = Bake {
        directions: 4,
        cell: 32,
        ..Bake::default()
    };
    let baked = bake(&model, &options).expect("the crate bakes");
    assert_eq!(baked.size, [32, 128]);
    for sheet in [&baked.colors, &baked.normals, &baked.surfaces] {
        assert_eq!(sheet.len(), 32 * 128 * 4);
    }
    let at = |sheet: &[u8], x: usize, y: usize| -> [u8; 4] {
        let i = (y * 32 + x) * 4;
        sheet[i..i + 4].try_into().expect("a pixel")
    };
    for row in 0..4 {
        let top = row * 32;
        let middle = at(&baked.colors, 16, top + 16);
        assert_eq!(middle[3], 255, "row {row}'s middle is covered");
        for (x, y) in [(0, top), (31, top), (0, top + 31), (31, top + 31)] {
            assert_eq!(at(&baked.colors, x, y)[3], 0, "row {row}'s corner is empty");
        }
        // Normals point back at the view: +Z in the sprite's space, above 128.
        let normal = at(&baked.normals, 16, top + 16);
        assert!(normal[2] > 128, "row {row}'s normal {normal:?}");
        let n = [normal[0], normal[1], normal[2]].map(|byte| f32::from(byte) / 255.0 * 2.0 - 1.0);
        let length = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        assert!(
            (length - 1.0).abs() < 0.05,
            "row {row}'s normal is {length} long"
        );
    }
    // A cube turned a quarter covers what it did.
    let alpha = |row: usize| -> Vec<u8> {
        let rows = &baked.colors[row * 32 * 32 * 4..(row + 1) * 32 * 32 * 4];
        rows.as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| pixel[3])
            .collect()
    };
    let differing = alpha(0)
        .iter()
        .zip(alpha(1))
        .filter(|(a, b)| a.abs_diff(*b) > 8)
        .count();
    assert!(
        differing < 8,
        "{differing} pixels differ between quarter turns"
    );
    assert!(baked.span > 0.0);
    assert!((-0.5..=0.5).contains(&baked.pivot.y), "{}", baked.pivot);
}

/// Baking takes one or more directions and a cell of 1 to 1,024 pixels.
#[test]
fn baking_refuses_no_directions_or_cells() {
    let model = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/models/crate.gltf");
    for options in [
        Bake {
            directions: 0,
            ..Bake::default()
        },
        Bake {
            cell: 2048,
            ..Bake::default()
        },
    ] {
        let error = bake(&model, &options).expect_err("bad options");
        assert_eq!(error.code(), "bake.options");
    }
}
