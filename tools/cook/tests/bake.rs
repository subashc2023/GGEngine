//! Baking, tested on the GPU: models drawn into sheets of their colors, normals and surface, and
//! their shadows, glow and tint, in a look.
//!
//! `GG_SKIP_GPU_TESTS` skips it.

use std::path::{Path, PathBuf};

use gg_engine::cook::{Bake, Frame, bake};
use gg_engine::math::{Vec3, to_radians};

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
    let baked = bake(&[&model], &options).expect("the crate bakes");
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
        let error = bake(&[&model], &options).expect_err("bad options");
        assert_eq!(error.code(), "bake.options");
    }
}

/// A box of glTF's axes, from `min` to `max`, of one material: its name, base color and emission.
struct Part {
    min: [f32; 3],
    max: [f32; 3],
    name: &'static str,
    base: [f32; 4],
    emissive: [f32; 3],
}

/// A glTF model of `parts`, a primitive each, written to `name` in a folder of the test's own.
fn model(name: &str, parts: &[Part]) -> PathBuf {
    let mut bytes = Vec::new();
    let (mut accessors, mut views, mut primitives, mut materials) =
        (vec![], vec![], vec![], vec![]);
    for (i, part) in parts.iter().enumerate() {
        let (min, max) = (part.min, part.max);
        let mut positions = Vec::new();
        let mut normals = Vec::new();
        // Each face: its axis, its side, and its corners counterclockwise seen from outside.
        for axis in 0..3 {
            for side in [false, true] {
                let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
                let corner = |a: bool, b: bool| {
                    let mut at = [0.0; 3];
                    at[axis] = if side { max[axis] } else { min[axis] };
                    at[u] = if a { max[u] } else { min[u] };
                    at[v] = if b { max[v] } else { min[v] };
                    at
                };
                let mut quad = [
                    corner(false, false),
                    corner(true, false),
                    corner(true, true),
                    corner(false, true),
                ];
                if !side {
                    quad.reverse();
                }
                for k in [0, 1, 2, 0, 2, 3] {
                    positions.push(quad[k]);
                    let mut normal = [0.0; 3];
                    normal[axis] = if side { 1.0 } else { -1.0 };
                    normals.push(normal);
                }
            }
        }
        for (attribute, values) in [(0, &positions), (1, &normals)] {
            let offset = bytes.len();
            for value in values.iter().flatten() {
                bytes.extend(value.to_le_bytes());
            }
            views.push(serde_json::json!({"buffer": 0, "byteOffset": offset, "byteLength": values.len() * 12}));
            let mut accessor = serde_json::json!({
                "bufferView": views.len() - 1, "componentType": 5126, "count": values.len(), "type": "VEC3",
            });
            if attribute == 0 {
                accessor["min"] = serde_json::json!(min);
                accessor["max"] = serde_json::json!(max);
            }
            accessors.push(accessor);
        }
        primitives.push(serde_json::json!({
            "attributes": {"POSITION": 2 * i, "NORMAL": 2 * i + 1},
            "material": i,
        }));
        // Emission past 1 as a factor of at most 1 times a strength, as KHR_materials_emissive_strength
        // has it.
        let strength = part.emissive.iter().copied().fold(1.0_f32, f32::max);
        materials.push(serde_json::json!({
            "name": part.name,
            "pbrMetallicRoughness": {"baseColorFactor": part.base, "metallicFactor": 0.0, "roughnessFactor": 1.0},
            "emissiveFactor": part.emissive.map(|channel| channel / strength),
            "extensions": {"KHR_materials_emissive_strength": {"emissiveStrength": strength}},
        }));
    }
    let gltf = serde_json::json!({
        "asset": {"version": "2.0"},
        "extensionsUsed": ["KHR_materials_emissive_strength"],
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0}],
        "meshes": [{"primitives": primitives}],
        "materials": materials,
        "accessors": accessors,
        "bufferViews": views,
        "buffers": [{"byteLength": bytes.len(), "uri": format!("data:application/octet-stream;base64,{}", base64(&bytes))}],
    });
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("bake");
    std::fs::create_dir_all(&dir).expect("a folder for the models");
    let path = dir.join(format!("{name}.gltf"));
    std::fs::write(&path, gltf.to_string()).expect("the model writes");
    path
}

fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                text.push(DIGITS[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                text.push('=');
            }
        }
    }
    text
}

/// A grey block a metre square, `height` tall, standing on the origin.
fn block(height: f32) -> Part {
    Part {
        min: [-0.5, 0.0, -0.5],
        max: [0.5, height, 0.5],
        name: "stone",
        base: [0.5, 0.5, 0.5, 1.0],
        emissive: [0.0; 3],
    }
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

fn pixel(baked: &gg_engine::cook::Baked, sheet: &[u8], x: u32, y: u32) -> [u8; 4] {
    let at = ((y * baked.size[0] + x) * 4) as usize;
    sheet[at..at + 4].try_into().expect("a pixel")
}

/// A metre block in the oblique look, framed by its tile: 64 pixels wide, its top as deep as its
/// front is tall, each facing as it does, its shadow under it, and its gutters its edges.
#[test]
fn a_block_bakes_square_in_the_oblique_look_framed_by_its_tile() {
    if skipped() {
        return;
    }
    let path = model("block", &[block(1.0)]);
    let options = Bake {
        frame: Frame::Tile(1.0),
        gutter: 2,
        ..oblique()
    };
    let baked = bake(&[&path], &options).expect("the block bakes");
    assert_eq!(baked.cell, [64, 128], "its top and front a tile each");
    assert_eq!(baked.size, [68, 132]);
    assert_eq!(baked.at(0, 0), [2, 2]);
    let at = |sheet: &[u8], x: u32, y: u32| pixel(&baked, sheet, x + 2, y + 2);
    let normal = |x, y| at(&baked.normals, x, y).map(|byte| f32::from(byte) / 127.5 - 1.0);
    // The top faces up the screen and toward the viewer alike; the front down and toward.
    let top = normal(32, 32);
    let front = normal(32, 96);
    let half = std::f32::consts::FRAC_1_SQRT_2;
    for (seen, want) in [(top, [0.0, half, half]), (front, [0.0, -half, half])] {
        for (axis, want) in seen.iter().zip(want) {
            assert!((axis - want).abs() < 0.03, "{seen:?} isn't {want:?}");
        }
    }
    for (x, y) in [(0, 0), (63, 0), (0, 127), (63, 127), (32, 64)] {
        assert!(at(&baked.colors, x, y)[3] >= 250, "({x}, {y}) is covered");
    }
    let shadows = baked.shadows.as_ref().expect("a light draws shadows");
    assert_eq!(
        at(shadows, 32, 100)[3],
        255,
        "the ground under the block is shaded"
    );
    assert!(baked.glows.is_none() && baked.tints.is_none());
    // Gutters repeat their cell's edge.
    for y in [0, 1, 70, 130, 131] {
        assert_eq!(
            pixel(&baked, &baked.colors, 0, y),
            pixel(&baked, &baked.colors, 2, y.clamp(2, 129))
        );
    }
}

/// At a fixed scale framed round its origin, a block's cell holds all it draws with 3 clear
/// pixels round it, its height stretched as its depth is.
#[test]
fn a_block_framed_round_its_origin_keeps_its_scale() {
    if skipped() {
        return;
    }
    let path = model("tall", &[block(1.0)]);
    let options = Bake {
        light: None,
        ..oblique()
    };
    let baked = bake(&[&path], &options).expect("the block bakes");
    // 32 pixels each side of the origin; 96 above it (its top's far edge) and 32 below.
    assert_eq!(baked.cell, [70, 134]);
    assert!((baked.span - 70.0 / 64.0).abs() < 1e-6);
    let origin_row = 134.0 * (0.5 - baked.pivot.y);
    assert!(
        (origin_row - 99.0).abs() < 1e-3,
        "the origin is {origin_row} rows down"
    );
    for (x, y) in [(2, 50), (67, 50), (35, 2), (35, 131)] {
        assert_eq!(
            pixel(&baked, &baked.colors, x, y)[3],
            0,
            "({x}, {y}) is clear"
        );
    }
    assert_eq!(pixel(&baked, &baked.colors, 35, 60)[3], 255);
    assert!(baked.shadows.is_none());
}

/// Glow draws only emissive surfaces, scaled to the brightest, keeping their hue; tint draws
/// only `..._tint` materials; both where they show.
#[test]
fn glow_and_tint_draw_only_their_materials() {
    if skipped() {
        return;
    }
    let lamp = Part {
        min: [-0.5, 1.0, -0.5],
        max: [0.0, 1.5, 0.5],
        name: "lamp",
        base: [1.0; 4],
        emissive: [4.0, 2.0, 0.0],
    };
    let stripe = Part {
        min: [0.0, 1.0, -0.5],
        max: [0.5, 1.5, 0.5],
        name: "Paint_TINT",
        base: [1.0; 4],
        emissive: [0.0; 3],
    };
    let path = model("lamp", &[block(1.0), lamp, stripe]);
    let baked = bake(&[&path], &oblique()).expect("the lamp bakes");
    assert!((baked.glow - 4.0).abs() < 1e-6, "{}", baked.glow);
    let (glows, tints) = (
        baked.glows.as_ref().expect("glows"),
        baked.tints.as_ref().expect("tints"),
    );
    let (mut glowing, mut tinted) = (0, 0);
    for y in 0..baked.size[1] {
        for x in 0..baked.size[0] {
            let (glow, tint) = (pixel(&baked, glows, x, y), pixel(&baked, tints, x, y));
            if glow[3] == 255 {
                glowing += 1;
                assert_eq!(tint[3], 0, "({x}, {y}) glows and is tinted");
                assert!(
                    glow[0] == 255 && (180..=195).contains(&glow[1]) && glow[2] == 0,
                    "{glow:?}"
                );
            }
            if tint[3] == 255 {
                tinted += 1;
                assert_eq!(glow[3], 0, "({x}, {y}) is tinted and glows");
                assert_eq!(pixel(&baked, &baked.colors, x, y)[3], 255);
            }
        }
    }
    assert!(
        glowing > 500 && tinted > 500,
        "{glowing} glowing, {tinted} tinted"
    );
}

/// Several models share one framing, a column each, and the sheets wrap past `columns`.
#[test]
fn models_share_a_framing_in_columns() {
    if skipped() {
        return;
    }
    let low = model("low", &[block(0.5)]);
    let high = model("high", &[block(2.0)]);
    let options = Bake {
        frame: Frame::Tile(1.0),
        columns: 1,
        light: None,
        ..oblique()
    };
    let baked = bake(&[&low, &high], &options).expect("the blocks bake");
    // As tall as the taller: 2 m above its tile's far edge, at 64 × √2 pixels a metre up.
    assert_eq!(baked.cell, [64, 64 + 128]);
    assert_eq!(baked.size, [64, 2 * 192]);
    assert_eq!(baked.at(1, 0), [0, 192]);
    // The low block's cell is clear above it; the high one's isn't.
    assert_eq!(pixel(&baked, &baked.colors, 32, 10)[3], 0);
    assert_eq!(pixel(&baked, &baked.colors, 32, 192 + 10)[3], 255);
}

/// A tile's piece lies on the grid as modeled: a slab on its tile's back left quarter, glTF's -Z
/// and -X, draws at its cell's top left in row 0, and a quarter turn counterclockwise later.
#[test]
fn a_tiles_piece_keeps_its_quarters() {
    if skipped() {
        return;
    }
    let slab = Part {
        min: [-0.5, 0.0, -0.5],
        max: [0.0, 0.01, 0.0],
        ..block(0.01)
    };
    let path = model("quarter", &[slab]);
    let options = Bake {
        frame: Frame::Tile(1.0),
        directions: 4,
        light: None,
        ..oblique()
    };
    let baked = bake(&[&path], &options).expect("the slab bakes");
    let covered = |row: u32, x: u32, y: u32| {
        let [left, top] = baked.at(0, row);
        pixel(&baked, &baked.colors, left + x, top + y)[3] > 128
    };
    let top = baked.cell[1] - 64;
    let quarters =
        |row| [(16, 16), (48, 16), (16, 48), (48, 48)].map(|(x, y)| covered(row, x, top + y));
    // Turned a quarter counterclockwise, seen from above, the back left quarter is the front left.
    assert_eq!(quarters(0), [true, false, false, false], "row 0 as modeled");
    assert_eq!(
        quarters(1),
        [false, false, true, false],
        "row 1 a quarter turn"
    );
}
