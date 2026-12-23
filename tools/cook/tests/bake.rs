//! Baking, tested on the GPU: models drawn into sheets of their colors, normals and surface, and
//! their shadows, glow and tint, in a look.
//!
//! `GG_SKIP_GPU_TESTS` skips it.

use std::path::{Path, PathBuf};

use gg_engine::cook::{
    Bake, Baked, Frame, Ink, Palette, Studio, bake, bake_keeping, bake_with, png,
};
use gg_engine::math::Vec3;

mod support;
use support::{look, oblique, pixel};

/// The normals and surface of a bake that's lit.
fn maps(baked: &Baked) -> [&Vec<u8>; 2] {
    [&baked.normals, &baked.surfaces].map(|map| map.as_ref().expect("a lit bake"))
}

/// A crate bakes into a row per direction: covered in its middle, empty in its corners, its
/// normals facing the view, and a cube's quarter turns alike.
#[test]
#[cfg_attr(gg_skip_gpu_tests, ignore = "GG_SKIP_GPU_TESTS is set")]
fn a_model_bakes_into_a_row_per_direction() {
    let model = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/models/crate.gltf");
    let options = Bake {
        directions: 4,
        cell: 32,
        ..Bake::default()
    };
    let baked = bake(&[&model], &options).expect("the crate bakes");
    assert_eq!(baked.size, [32, 128]);
    let [normals, surfaces] = maps(&baked);
    for sheet in [&baked.colors, normals, surfaces] {
        assert_eq!(sheet.len(), 32 * 128 * 4);
    }
    let at = |sheet: &[u8], x, y| pixel(&baked, sheet, x, y);
    for row in 0..4 {
        let top = row * 32;
        let middle = at(&baked.colors, 16, top + 16);
        assert_eq!(middle[3], 255, "row {row}'s middle is covered");
        for (x, y) in [(0, top), (31, top), (0, top + 31), (31, top + 31)] {
            assert_eq!(at(&baked.colors, x, y)[3], 0, "row {row}'s corner is empty");
        }
        // Normals point back at the view: +Z in the sprite's space, above 128.
        let normal = at(normals, 16, top + 16);
        assert!(normal[2] > 128, "row {row}'s normal {normal:?}");
        let n = [normal[0], normal[1], normal[2]].map(|byte| f32::from(byte) / 255.0 * 2.0 - 1.0);
        let length = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        assert!(
            (length - 1.0).abs() < 0.05,
            "row {row}'s normal is {length} long"
        );
    }
    // A cube turned a quarter covers what it did.
    for row in 1..4 {
        let differing = (0..32)
            .flat_map(|y| (0..32).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                at(&baked.colors, x, y)[3].abs_diff(at(&baked.colors, x, y + 32 * row)[3]) > 8
            })
            .count();
        assert!(
            differing < 8,
            "{differing} pixels differ between rows 0 and {row}"
        );
    }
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
            cell: 0,
            ..Bake::default()
        },
        Bake {
            cell: 1025,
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
    let uri = format!(
        "data:application/octet-stream;base64,{}",
        gg_core::base64::encode(&bytes)
    );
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
        "buffers": [{"byteLength": bytes.len(), "uri": uri}],
    });
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("bake");
    std::fs::create_dir_all(&dir).expect("a folder for the models");
    let path = dir.join(format!("{name}.gltf"));
    std::fs::write(&path, gltf.to_string()).expect("the model writes");
    path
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

/// A metre block in the oblique look, framed by its tile: 64 pixels wide, its top as deep as its
/// front is tall, each facing as it does, its shadow under it, and its gutters its edges.
#[test]
#[cfg_attr(gg_skip_gpu_tests, ignore = "GG_SKIP_GPU_TESTS is set")]
fn a_block_bakes_square_in_the_oblique_look_framed_by_its_tile() {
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
    let [normals, surfaces] = maps(&baked);
    let normal = |x, y| at(normals, x, y).map(|byte| f32::from(byte) / 127.5 - 1.0);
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
    // Every sheet repeats the nearest edge across the whole gutter.
    for sheet in [&baked.colors, normals, surfaces, shadows] {
        for y in 0..132 {
            for x in 0..68 {
                if (2..66).contains(&x) && (2..130).contains(&y) {
                    continue;
                }
                assert_eq!(
                    pixel(&baked, sheet, x, y),
                    pixel(&baked, sheet, x.clamp(2, 65), y.clamp(2, 129)),
                    "gutter at ({x}, {y})"
                );
            }
        }
    }
}

/// At a fixed scale framed round its origin, a block's cell holds all it draws with 3 clear
/// pixels round it, its height stretched as its depth is.
#[test]
#[cfg_attr(gg_skip_gpu_tests, ignore = "GG_SKIP_GPU_TESTS is set")]
fn a_block_framed_round_its_origin_keeps_its_scale() {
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
#[cfg_attr(gg_skip_gpu_tests, ignore = "GG_SKIP_GPU_TESTS is set")]
fn glow_and_tint_draw_only_their_materials() {
    let lamp = Part {
        min: [-0.5, 1.0, -0.5],
        max: [0.0, 1.5, 0.5],
        name: "lamp",
        base: [1.0, 0.0, 0.0, 1.0],
        emissive: [4.0, 2.0, 0.0],
    };
    let stripe = Part {
        min: [0.0, 1.0, -0.5],
        max: [0.5, 1.5, 0.5],
        name: "Paint_TINT",
        base: [0.0, 0.0, 1.0, 1.0],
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
            let color = pixel(&baked, &baked.colors, x, y);
            if glow[3] == 255 {
                glowing += 1;
                assert_eq!(
                    color,
                    [255, 0, 0, 255],
                    "glow outside the lamp at ({x}, {y})"
                );
                assert_eq!(tint[3], 0, "({x}, {y}) glows and is tinted");
                assert!(
                    glow[0] == 255 && (180..=195).contains(&glow[1]) && glow[2] == 0,
                    "{glow:?}"
                );
            }
            if tint[3] == 255 {
                tinted += 1;
                assert_eq!(glow[3], 0, "({x}, {y}) is tinted and glows");
                assert_eq!(
                    color,
                    [0, 0, 255, 255],
                    "tint outside the stripe at ({x}, {y})"
                );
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
#[cfg_attr(gg_skip_gpu_tests, ignore = "GG_SKIP_GPU_TESTS is set")]
fn models_share_a_framing_in_columns() {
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
#[cfg_attr(gg_skip_gpu_tests, ignore = "GG_SKIP_GPU_TESTS is set")]
fn a_tiles_piece_keeps_its_quarters() {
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
    // Each counterclockwise turn moves the slab to the next quarter.
    for (row, occupied) in [0, 2, 3, 1].into_iter().enumerate() {
        let mut expected = [false; 4];
        expected[occupied] = true;
        assert_eq!(quarters(row as u32), expected, "row {row}");
    }
}

/// A platformer's look sees a model from its front, as made, standing on its origin; turned to face
/// right, it shows its side. No shadow is drawn, as the ground is on edge.
#[test]
#[cfg_attr(gg_skip_gpu_tests, ignore = "GG_SKIP_GPU_TESTS is set")]
fn a_level_look_sees_a_models_front() {
    // Red ahead, as glTF's +Z is a model's front, and blue behind.
    let half = |z: [f32; 2], base| Part {
        min: [-0.5, 0.0, z[0]],
        max: [0.5, 1.0, z[1]],
        base,
        ..block(1.0)
    };
    let red = half([0.0, 0.25], [1.0, 0.0, 0.0, 1.0]);
    let blue = half([-0.25, 0.0], [0.0, 0.0, 1.0, 1.0]);
    let path = model("two_sided", &[red, blue]);
    let options = Bake {
        pixels_per_metre: Some(32.0),
        ..look("side")
    };
    let made = bake(&[&path], &options).expect("bakes");
    assert_eq!(
        made.cell,
        [38, 38],
        "a metre square and 3 clear pixels round"
    );
    assert_eq!(made.shadows, None);
    // The origin is at the base's middle.
    assert!(
        (made.pivot.y + 0.5 - 3.0 / 38.0).abs() < 1e-4,
        "{}",
        made.pivot
    );
    for x in [5, 19, 32] {
        assert_eq!(pixel(&made, &made.colors, x, 19), [255, 0, 0, 255]);
    }
    let turned = Bake {
        front: 0.0,
        ..options
    };
    let right = bake(&[&path], &turned).expect("bakes");
    let middle = right.cell[0] / 2;
    assert_eq!(
        pixel(&right, &right.colors, middle + 4, 19),
        [255, 0, 0, 255]
    );
    assert_eq!(
        pixel(&right, &right.colors, middle - 4, 19),
        [0, 0, 255, 255]
    );
}

/// A studio lights a block's top more than its front, and a lamp's light falls on what's beside it.
/// Without one, colors are the material's.
#[test]
#[cfg_attr(gg_skip_gpu_tests, ignore = "GG_SKIP_GPU_TESTS is set")]
fn a_studio_lights_what_it_bakes() {
    let studio = Studio {
        amount: 1.0,
        toward: Vec3::new(0.0, 1.0, 0.2).normalize(),
        key: Vec3::splat(0.8),
        above: Vec3::splat(0.2),
        below: Vec3::splat(0.2),
        rim: Vec3::ZERO,
    };
    let flat = Bake {
        light: None,
        pixels_per_metre: Some(24.0),
        ..oblique()
    };
    let lit = Bake {
        studio: Some(studio),
        ..flat.clone()
    };
    let alone = model("lit_block", &[block(1.0)]);
    let shown = |path: &PathBuf, options: &Bake| {
        let baked = bake(&[path], options).expect("bakes");
        let middle = baked.cell[0] / 2;
        // The top fills the upper half of what's drawn and the front the lower.
        let at = |y: u32| pixel(&baked, &baked.colors, middle, y);
        (at(baked.cell[1] / 4), at(baked.cell[1] * 3 / 4))
    };
    let (top, front) = shown(&alone, &flat);
    assert_eq!(top, front, "flat colors are the material's");
    let (top, front) = shown(&alone, &lit);
    assert!(
        top[0] > front[0] + 30,
        "lit from above: {top:?} and {front:?}"
    );
    assert!(
        top[0].abs_diff(top[1]) < 6,
        "white light keeps grey grey: {top:?}"
    );

    // A red lamp standing on a floor, seen from above: the floor beside it reddens, and less so
    // away from it.
    let floor = Part {
        min: [-1.5, 0.0, -0.5],
        max: [1.5, 0.1, 0.5],
        ..block(0.1)
    };
    let lamp = Part {
        min: [-0.1, 0.1, -0.5],
        max: [0.1, 0.8, 0.5],
        name: "lamp",
        base: [0.0, 0.0, 0.0, 1.0],
        emissive: [4.0, 0.0, 0.0],
    };
    let above = Bake {
        pitch: std::f32::consts::FRAC_PI_2,
        y_scale: 1.0,
        front: -std::f32::consts::FRAC_PI_2,
        ..lit
    };
    let baked = bake(&[&model("lamp_lit", &[floor, lamp])], &above).expect("bakes");
    let (middle, y) = (baked.cell[0] / 2, baked.cell[1] / 2);
    let red = |x: u32| {
        let [r, g, _, a] = pixel(&baked, &baked.colors, x, y);
        assert_eq!(a, 255, "the floor is at {x}");
        i32::from(r) - i32::from(g)
    };
    let (near, far) = (red(middle + 5), red(middle + 33));
    assert!(
        near > 60 && near > far * 2,
        "{near} beside the lamp, {far} away"
    );
}

/// Ink outlines a shape at its width, outside it, in its color, and the cell makes room for it.
#[test]
#[cfg_attr(gg_skip_gpu_tests, ignore = "GG_SKIP_GPU_TESTS is set")]
fn ink_outlines_a_shape() {
    let path = model("inked", &[block(1.0)]);
    let plain = Bake {
        pixels_per_metre: Some(32.0),
        ..look("side")
    };
    let options = Bake {
        ink: Some(Ink {
            color: [200, 20, 60],
            width: 2.0,
            creases: 0.0,
        }),
        ..plain
    };
    let baked = bake(&[&path], &options).expect("bakes");
    assert_eq!(baked.cell, [42, 42], "2 pixels more each side");
    // 3 clear pixels, 2 of ink, then the block.
    let row = [2, 3, 4, 5].map(|x| pixel(&baked, &baked.colors, x, 21));
    assert_eq!(row[0][3], 0);
    assert_eq!(row[1], [200, 20, 60, 255]);
    assert_eq!(row[2], [200, 20, 60, 255]);
    assert_eq!(row[3], pixel(&baked, &baked.colors, 21, 21));
    // Ink faces the viewer, so a game's lights shade it evenly.
    assert_eq!(pixel(&baked, maps(&baked)[0], 3, 21), [128, 128, 255, 255]);
}

/// A rig's clips bake to a cell a frame, named and timed, each posed, laid edge to edge. A clip
/// that comes round leaves out the pose it started on.
#[test]
#[cfg_attr(gg_skip_gpu_tests, ignore = "GG_SKIP_GPU_TESTS is set")]
fn a_rigs_clips_bake_to_frames() {
    let fox = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/models/fox/Fox.gltf");
    let options = Bake {
        // The fox is modeled about 150 units long.
        pixels_per_metre: Some(0.25),
        front: 0.0,
        rate: 6.0,
        ..look("side")
    };
    let baked = bake(&[&fox], &options).expect("the fox bakes");
    let names: Vec<_> = (baked.clips.iter())
        .map(|clip| (clip.name.as_str(), clip.loops))
        .collect();
    assert_eq!(names, [("Survey", true), ("Walk", true), ("Run", true)]);
    let mut first = 0;
    for clip in &baked.clips {
        assert_eq!(clip.first, first);
        first += clip.frames;
    }
    let walk = &baked.clips[1];
    // It walks round in 0.708 s, which 4 frames play at their own rate.
    assert_eq!(walk.frames, 4);
    assert!((walk.frames as f32 / walk.rate - 0.708).abs() < 0.01);
    assert_eq!(baked.size[0], baked.columns * baked.cell[0]);
    let cell = |at: u32| -> Vec<[u8; 4]> {
        let (left, top) = (
            at % baked.columns * baked.cell[0],
            at / baked.columns * baked.cell[1],
        );
        (0..baked.cell[1])
            .flat_map(|y| (0..baked.cell[0]).map(move |x| (x, y)))
            .map(|(x, y)| pixel(&baked, &baked.colors, left + x, top + y))
            .collect()
    };
    let poses: Vec<_> = (0..walk.frames).map(|at| cell(walk.first + at)).collect();
    for (at, pose) in poses.iter().enumerate() {
        let covered = pose.iter().filter(|pixel| pixel[3] > 127).count();
        assert!(covered > 100, "frame {at} draws the fox: {covered} pixels");
        let next = &poses[(at + 1) % poses.len()];
        assert_ne!(pose, next, "frame {at} moves");
    }
    // Clips play edge to edge, so gutters would show.
    let gutters = Bake {
        gutter: 2,
        ..options
    };
    let error = bake(&[&fox], &gutters).expect_err("refused");
    assert_eq!(error.code(), "bake.options");
}

/// A strip's cell is one repeat: what reaches past its right side comes in at its left.
#[test]
#[cfg_attr(gg_skip_gpu_tests, ignore = "GG_SKIP_GPU_TESTS is set")]
fn a_strip_wraps_what_crosses_its_side() {
    let across = Part {
        min: [1.75, 0.0, -0.1],
        max: [2.25, 0.5, 0.1],
        ..block(0.5)
    };
    let path = model("across", &[across]);
    let options = Bake {
        frame: Frame::Strip(4.0),
        pixels_per_metre: Some(16.0),
        ..look("side")
    };
    let baked = bake(&[&path], &options).expect("bakes");
    assert_eq!(
        baked.cell,
        [64, 14],
        "4 metres across, half a metre up and 3 clear pixels"
    );
    let covered: Vec<u32> = (0..64)
        .filter(|&x| pixel(&baked, &baked.colors, x, 7)[3] == 255)
        .collect();
    assert_eq!(covered, [0, 1, 2, 3, 60, 61, 62, 63]);
}

/// A level look's tile is a wall's: the square that stands on the origin, cut to it, its pivot in its
/// middle, where a tile map puts it.
#[test]
#[cfg_attr(gg_skip_gpu_tests, ignore = "GG_SKIP_GPU_TESTS is set")]
fn a_level_tile_is_a_wall_square() {
    // Its lower half, and more past both sides and below.
    let half = Part {
        min: [-0.8, -0.3, -0.2],
        max: [0.8, 0.5, 0.2],
        ..block(1.0)
    };
    let tall = Part {
        min: [-0.8, -0.3, -0.2],
        max: [0.8, 1.4, 0.2],
        ..block(1.0)
    };
    let options = Bake {
        frame: Frame::Tile(1.0),
        pixels_per_metre: Some(32.0),
        ..look("side")
    };
    let paths = [model("half_wall", &[half]), model("tall_wall", &[tall])];
    let baked = bake(&[&paths[0], &paths[1]], &options).expect("bakes");
    assert_eq!(baked.cell, [32, 32]);
    assert_eq!(baked.pivot.to_array(), [0.0, 0.0]);
    let alpha = |x, y| pixel(&baked, &baked.colors, x, y)[3];
    assert_eq!([alpha(0, 15), alpha(0, 16), alpha(31, 31)], [0, 255, 255]);
    assert_eq!([alpha(32, 0), alpha(63, 31)], [255, 255]);
}

/// A `.model` file bakes like a glTF model: its left is on the right seen from its front, its colors
/// may be the look's by name, its clip moves it, and what's hidden in it is told.
#[test]
#[cfg_attr(gg_skip_gpu_tests, ignore = "GG_SKIP_GPU_TESTS is set")]
fn a_model_file_bakes_as_its_text_says() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("model_file");
    std::fs::create_dir_all(&dir).expect("a folder");
    let path = dir.join("post.model");
    let text = r##"
        local post = gg.box({0.4, 0, 0.5}, {0.2, 0.2, 1}, 0):paint("leaf"):bone("post")
        local hidden = gg.sphere({0.4, 0, 0.5}, 0.05)
        return {
            parts = { gg.box({0, 0, 0.1}, {1, 0.2, 0.2}, 0):paint("#ff0000") , post + hidden },
            bones = { post = {{0.4, 0, 0}, {0.4, 0, 1}} },
            clips = { slide = { seconds = 0.5, poses = { {0, post = {}}, {0.5, post = { move = {-0.8, 0, 0} }} } } },
        }"##;
    std::fs::write(&path, text).expect("written");
    let palette = Palette::from([("leaf".to_owned(), Vec3::new(0.0, 1.0, 0.0))]);
    let options = Bake {
        directions: 1,
        front: -std::f32::consts::FRAC_PI_2,
        pitch: 0.0,
        yaw: 0.0,
        pixels_per_metre: Some(32.0),
        rate: 4.0,
        columns: 2,
        ..Bake::default()
    };
    let baked = bake_with(&[&path], &options, &palette).expect("bakes");
    let [(_, made)] = &baked.modeled[..] else {
        panic!("one model file");
    };
    let found: Vec<_> = made
        .findings
        .iter()
        .map(|found| (found.kind, found.line))
        .collect();
    assert_eq!(found, [("hidden", 3)]);
    // Frame by frame, whether the post stands on the right, then on the left.
    let [across, down] = baked.cell;
    let green = |frame: u32, x: u32| {
        let [r, g, _, a] = pixel(&baked, &baked.colors, frame * across + x, down / 2);
        a == 255 && g > 200 && r < 60
    };
    let middle = across / 2;
    let (left, right) = (middle - 13, middle + 12);
    assert_eq!((baked.clips[0].frames, baked.size[0]), (2, across * 2));
    assert!(
        green(0, right) && !green(0, left),
        "the post starts on its left"
    );
    assert!(green(1, left) && !green(1, right), "it slides across");

    let still = Bake {
        still: true,
        ..options.clone()
    };
    let baked = bake_with(&[&path], &still, &palette).expect("bakes");
    assert!(baked.clips.is_empty() && baked.size == baked.cell);

    let error = bake(&[&path], &options).expect_err("no palette");
    assert_eq!(error.code().as_str(), "asset.bad_model");
    assert!(
        format!("{error}").contains("post.model:2: paint's color"),
        "{error}"
    );
}

/// Flat art bakes to its colors alone, the same as lit, and a slope and its underside meet the square
/// ground beside them.
#[test]
#[cfg_attr(gg_skip_gpu_tests, ignore = "GG_SKIP_GPU_TESTS is set")]
fn flat_ground_bakes_into_pieces_that_meet() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("flat");
    std::fs::create_dir_all(&dir).expect("a folder");
    let path = dir.join("turf.model");
    let text = r##"
        local flat = gg.flat{ tile = 32, band = 1 }
        return flat.extras(function(art, ground)
            art:plain(ground, "#806040")
            art:trimmed(ground, "#40a020", flat.zigzag(20, 26, 2), "#604020", 2)
        end)"##;
    std::fs::write(&path, text).expect("written");
    let options = Bake {
        frame: Frame::Tile(1.0),
        pixels_per_metre: Some(32.0),
        light: None,
        lit: false,
        ..look("side")
    };
    let baked = bake(&[&path], &options).expect("bakes");
    assert_eq!((&baked.normals, &baked.surfaces), (&None, &None));
    let lit = Bake {
        lit: true,
        ..options
    };
    assert_eq!(baked.colors, bake(&[&path], &lit).expect("bakes").colors);
    let at = |piece: &str, x: u32, y: u32| {
        let name = format!("turf_{piece}");
        let model = baked.names.iter().position(|known| *known == name);
        let [left, top] = baked.at(model.expect(piece), 0);
        pixel(&baked, &baked.colors, left + x, top + y)
    };
    for (left, right) in [
        ("slope_up", "square"),
        ("square", "slope_down"),
        ("square", "slope_up_under"),
        ("slope_down_under", "square"),
    ] {
        for y in 1..32 {
            // A slope's edge is half a pixel off its tile's.
            let near = [y - 1, y].map(|near| {
                let (a, b) = (at(left, 31, y), at(right, 0, near));
                let (c, d) = (at(left, 31, near), at(right, 0, y));
                let far = |a: [u8; 4], b: [u8; 4]| {
                    let each = a.into_iter().zip(b).map(|(a, b)| a.abs_diff(b));
                    each.max().unwrap_or(0)
                };
                far(a, b).min(far(c, d))
            });
            assert!(near.into_iter().any(|far| far < 40), "{left}, {right}: {y}");
        }
    }
    let clear = |piece: &str, x: u32, y: u32| at(piece, x, y)[3] == 0;
    assert!(clear("slope_up", 4, 4) && !clear("slope_up", 28, 28));
    assert!(clear("thin_left", 0, 0) && clear("thin_right", 31, 0) && !clear("thin_right", 0, 0));
    // 4/7 of a tile, to the pixel.
    assert!(!clear("thin_middle", 0, 17) && clear("thin_middle", 0, 18));
}

/// Shapes that blend and cut, facets, patterns and paint, in a studio's light and in ink, bake as the
/// reference shows, `tests/references/baker.png`.
///
/// Its hash is in the stamp of every recipe that bakes (`gg:baker`), so a change to the modeler, the mesher
/// or the baker that changes what they draw makes those recipes stale. `GG_UPDATE_REFERENCES=1` writes it
/// again only if it no longer matches, because each write does that.
#[test]
#[cfg_attr(gg_skip_gpu_tests, ignore = "GG_SKIP_GPU_TESTS is set")]
fn bakes_match_their_reference() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("reference");
    std::fs::create_dir_all(&dir).expect("a folder");
    let path = dir.join("baker.model");
    let text = r##"
        local body = gg.sphere({0, 0, 0.45}, 0.42):blend(gg.capsule({0, 0, 0.6}, {0.1, 0, 1.0}, 0.2, 0.12), 0.12)
        local crate = gg.box({0.75, 0, 0.3}, {0.55, 0.55, 0.6}, 0.06, { facets = 2 })
        return {
            body:cut(gg.sphere({0, -0.45, 0.5}, 0.16), 0.03):paint("#3f8f6b"):surface{ rough = 0.4 },
            crate:paint("#a4683a"),
            gg.box({0.35, 0, -0.03}, {1.9, 1.2, 0.06}, 0):paint("#c9b58a"),
        }"##;
    std::fs::write(&path, text).expect("written");
    let options = Bake {
        directions: 2,
        light: None,
        pixels_per_metre: Some(48.0),
        studio: Some(Studio {
            amount: 1.0,
            toward: Vec3::new(-0.5, 0.7, 0.5).normalize(),
            key: Vec3::splat(0.8),
            above: Vec3::splat(0.35),
            below: Vec3::splat(0.15),
            rim: Vec3::splat(0.1),
        }),
        ink: Some(Ink {
            color: [30, 20, 40],
            width: 1.5,
            creases: 0.5,
        }),
        ..oblique()
    };
    let baked = bake(&[&path], &options).expect("bakes");
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/references/baker.png");
    let differ = std::fs::read(&file).ok().map(|bytes| {
        let mut reader = ::png::Decoder::new(std::io::Cursor::new(bytes))
            .read_info()
            .expect("a PNG");
        let mut pixels = vec![0; reader.output_buffer_size().expect("a size")];
        reader.next_frame(&mut pixels).expect("its pixels");
        let texels = |pixels: &[u8]| pixels.as_chunks::<4>().0.to_vec();
        let pairs = texels(&pixels).into_iter().zip(texels(&baked.colors));
        let off = |a: [u8; 4], b: [u8; 4]| a.into_iter().zip(b).any(|(a, b)| a.abs_diff(b) > 16);
        match pixels.len() == baked.colors.len() {
            true => pairs.filter(|&(a, b)| off(a, b)).count(),
            false => usize::MAX,
        }
    });
    // GPUs trace and rasterize a little apart.
    if differ.is_some_and(|differ| differ <= baked.colors.len() / 4 / 100) {
        return;
    }
    let updates = std::env::var_os("GG_UPDATE_REFERENCES").is_some_and(|value| value == "1");
    let out = match updates {
        true => file,
        false => dir.join("baker.png"),
    };
    std::fs::create_dir_all(out.parent().expect("a folder")).expect("made");
    std::fs::write(&out, png(&baked.colors, baked.size)).expect("written");
    assert!(
        updates,
        "{differ:?} pixels differ from the reference, more than 1 in 100: {}",
        out.display()
    );
}

/// Every map of `baked` round model `model`'s origin, `reach` pixels each way, `None` past its cell.
fn round_origin(baked: &Baked, model: usize, reach: i32) -> Vec<Option<[u8; 4]>> {
    let [left, top] = baked.at(model, 0).map(|at| at as i32);
    let [wide, tall] = baked.cell.map(|side| side as i32);
    let across = ((baked.pivot.x + 0.5) * wide as f32).round() as i32;
    let down = ((0.5 - baked.pivot.y) * tall as f32).round() as i32;
    let [normals, surfaces] = maps(baked);
    let extra = [&baked.shadows, &baked.glows].map(|map| map.as_ref().expect("lit and glowing"));
    let mut round = Vec::new();
    for map in [&baked.colors, normals, surfaces].into_iter().chain(extra) {
        for y in down - reach..down + reach {
            for x in across - reach..across + reach {
                let inside = (0..wide).contains(&x) && (0..tall).contains(&y);
                let at = [left + x, top + y].map(|at| at as u32);
                round.push(inside.then(|| pixel(baked, map, at[0], at[1])));
            }
        }
    }
    round
}

/// A model's cell holds the same bytes alone and beside larger models, its light, ink, shadow and glow
/// among them.
#[test]
#[cfg_attr(gg_skip_gpu_tests, ignore = "GG_SKIP_GPU_TESTS is set")]
fn a_models_cells_are_its_own_beside_others() {
    let lamp = Part {
        min: [-0.2, 0.4, -0.3],
        max: [0.1, 0.7, 0.1],
        emissive: [2.0, 1.0, 0.0],
        ..block(1.0)
    };
    let small = model("own_small", &[block(0.4), lamp]);
    // Wider, taller, tinted, and glowing less.
    let far = Part {
        min: [-1.6, 0.0, -0.3],
        max: [0.7, 1.9, 0.9],
        name: "far_tint",
        emissive: [0.5, 0.0, 0.0],
        ..block(1.0)
    };
    let large = model("own_large", &[far]);
    let pivot = Bake {
        pixels_per_metre: Some(13.0),
        studio: Some(Studio {
            amount: 1.0,
            toward: Vec3::new(0.3, 1.0, 0.2).normalize(),
            key: Vec3::splat(0.8),
            above: Vec3::splat(0.2),
            below: Vec3::splat(0.2),
            rim: Vec3::ZERO,
        }),
        ink: Some(Ink {
            color: [40, 20, 60],
            width: 1.0,
            creases: 0.5,
        }),
        ..oblique()
    };
    let tile = Bake {
        frame: Frame::Tile(1.0),
        studio: None,
        ..pivot.clone()
    };
    for options in [pivot, tile] {
        let alone = bake(&[&small], &options).expect("bakes alone");
        let beside = bake(&[&large, &small], &options).expect("bakes beside");
        assert!(beside.cell[1] > alone.cell[1], "a larger cell");
        assert_eq!(beside.glow, alone.glow);
        let (alone, beside) = (round_origin(&alone, 0, 40), round_origin(&beside, 1, 40));
        assert!(alone.iter().flatten().any(|pixel| pixel[3] > 0));
        let differ = |(alone, beside): (&Option<_>, _)| alone.is_some() && alone != beside;
        let differ = alone.iter().zip(&beside).position(differ);
        assert_eq!(differ, None, "{:?}", options.frame);
    }
}

/// A bake that keeps its files' cells draws only the files that changed, gives the same sheets, and tells
/// again what's to look at in the others.
#[test]
#[cfg_attr(gg_skip_gpu_tests, ignore = "GG_SKIP_GPU_TESTS is set")]
fn a_bake_draws_only_the_files_that_changed() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("kept");
    if dir.exists() {
        std::fs::remove_dir_all(&dir).expect("removed");
    }
    std::fs::create_dir_all(&dir).expect("a folder");
    let write = |name: &str, text: &str| {
        let path = dir.join(name);
        std::fs::write(&path, text).expect("written");
        path
    };
    write("size.luau", "return 0.6");
    let post = write(
        "post.model",
        "local size = require('./size')
        local post = gg.box({0, 0, size / 2}, {0.2, 0.2, size}, 0):paint('leaf')
        return { parts = { post, gg.sphere({0, 0, 0.2}, 0.05) } }",
    );
    let ball = write(
        "ball.model",
        "return gg.sphere({0, 0, 0.3}, 0.3):paint('#c02020')",
    );
    let palette = Palette::from([("leaf".to_owned(), Vec3::new(0.0, 1.0, 0.0))]);
    let options = Bake {
        pixels_per_metre: Some(24.0),
        ..oblique()
    };
    let cache = dir.join("cache");
    // The sheets and what's told of them, but for the time each took.
    let told = |mut baked: Baked| {
        baked.modeled.iter_mut().for_each(|(_, made)| made.ms = 0.0);
        (std::mem::take(&mut baked.drawn), baked)
    };
    let bake = |options: &Bake, palette: &Palette| {
        let kept = bake_keeping(&[&post, &ball], options, palette, Some(&cache));
        let (drawn, kept) = told(kept.expect("bakes"));
        let anew = bake_with(&[&post, &ball], options, palette).expect("bakes anew");
        assert!(kept == told(anew).1, "as without a cache");
        (drawn, kept)
    };
    let (drawn, first) = bake(&options, &palette);
    assert_eq!(drawn, 2);
    assert_eq!(first.modeled[0].1.findings[0].kind, "hidden");
    let (drawn, again) = bake(&options, &palette);
    assert_eq!(drawn, 0);
    assert!(again == first);

    write("size.luau", "return 0.8");
    let (drawn, taller) = bake(&options, &palette);
    assert_eq!(drawn, 1, "the module's reader alone");
    assert_ne!(taller.cell, first.cell);
    write("size.luau", "return 0.6");
    // Where cells go in the sheets is nothing to them.
    let apart = Bake {
        gutter: 2,
        columns: 1,
        ..options.clone()
    };
    assert_eq!(bake(&apart, &palette).0, 0);
    let turned = Bake {
        front: 1.0,
        ..options.clone()
    };
    assert_eq!(bake(&turned, &palette).0, 2);
    let blue = Palette::from([("leaf".to_owned(), Vec3::new(0.0, 0.0, 1.0))]);
    assert_eq!(bake(&options, &blue).0, 2);

    for entry in std::fs::read_dir(&cache).expect("lists") {
        let path = entry.expect("an entry").path();
        let mut bytes = std::fs::read(&path).expect("reads");
        bytes.truncate(bytes.len() - 1);
        std::fs::write(&path, bytes).expect("written");
    }
    let (drawn, again) = bake(&options, &palette);
    assert_eq!(drawn, 2, "damaged entries");
    assert!(again == first);

    // Fit into a cell, a taller post makes the ball smaller, so its cells aren't what they were.
    let fit = Bake {
        pixels_per_metre: None,
        cell: 40,
        ..options
    };
    assert_eq!(bake(&fit, &palette).0, 2);
    write("size.luau", "return 0.9");
    assert_eq!(bake(&fit, &palette).0, 2);
}
