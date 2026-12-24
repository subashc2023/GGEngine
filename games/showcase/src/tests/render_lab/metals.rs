//! Metals under the sky: balls from polished to rough, and turned pieces before them.

use gg_engine::math::{dvec2, dvec3};

use super::glb::{Material, Model, srgb};
use super::mesh::{Mesh, rounded};

/// Each metal's name by its row's roughness, and what it reflects head-on.
const METALS: [([&str; 5], [f64; 3]); 4] = [
    (
        ["Gold 0.05", "Gold 0.2", "Gold 0.4", "Gold 0.6", "Gold 0.12"],
        [0.98, 0.76, 0.33],
    ),
    (
        [
            "Copper 0.05",
            "Copper 0.2",
            "Copper 0.4",
            "Copper 0.6",
            "Copper 0.12",
        ],
        [0.93, 0.62, 0.52],
    ),
    (
        [
            "Steel 0.05",
            "Steel 0.2",
            "Steel 0.4",
            "Steel 0.6",
            "Steel 0.12",
        ],
        [0.56, 0.555, 0.54],
    ),
    (
        [
            "Aluminum 0.05",
            "Aluminum 0.2",
            "Aluminum 0.4",
            "Aluminum 0.6",
            "Aluminum 0.12",
        ],
        [0.91, 0.915, 0.92],
    ),
];
const ROUGHNESS: [f64; 5] = [0.05, 0.2, 0.4, 0.6, 0.12];

pub(super) const MODELS: super::views::Models = &[("steps", steps), ("metals", metals)];

/// How far apart the balls stand, and how high and deep each step is.
const APART: f64 = 0.24;
const RISE: f64 = 0.085;
const DEEP: f64 = 0.2;

fn steps() -> Model {
    let mut model = Model::default();
    let concrete = Material {
        colors: Some("stone"),
        ..Material::new("Cast stone", srgb(0xaaa59b), 0.8)
    };
    for step in 0..5 {
        let row = f64::from(step);
        let size = dvec3(1.3, 0.06 + RISE * row, DEEP + 0.002);
        let step = Mesh::block(size, 0.004, 1).texels(0.9, dvec2(0.3 * row, 0.17 * row));
        model.add(&concrete, step.at(0.0, 0.72, -DEEP * row));
    }
    let base = Mesh::block(dvec3(1.42, 0.05, 5.0 * DEEP + 0.16), 0.006, 1);
    model.add(
        &concrete,
        base.texels(0.9, dvec2(0.1, 0.6)).at(0.0, 0.67, -2.0 * DEEP),
    );
    // A table of dark slate on a terrace, whose edge is a low wall.
    let slate = Material::new("Slate", [0.055, 0.06, 0.064], 0.45);
    let top = Mesh::block(dvec3(2.0, 0.05, 1.5), 0.008, 1);
    model.add(&slate, top.at(0.0, 0.62, -0.4));
    model.add(
        &slate,
        Mesh::block(dvec3(1.1, 0.62, 0.7), 0.01, 1).at(0.0, 0.0, -0.4),
    );
    let slabs = Material {
        colors: Some("stone"),
        ..Material::new("Terrace", srgb(0xb9ab93), 0.75)
    };
    let ground = Mesh::plate(dvec2(120.0, 120.0)).texels(3.0, dvec2(0.0, 0.0));
    model.add(&slabs, ground.at(0.0, 0.0, 0.0));
    let wall = Mesh::block(dvec3(40.0, 0.9, 0.4), 0.03, 1).texels(2.0, dvec2(0.0, 0.0));
    let ocher = super::window::paint("Garden wall", 0xc58a55, 0.85);
    model.add(&ocher, wall.at(0.0, 0.0, -7.0));
    model
}

fn metals() -> Model {
    let mut model = Model::default();
    // A bowl on a foot, a vase, a candlestick and a bell.
    let shapes: [&[[f64; 3]]; 4] = [
        &[
            [0.0, 0.0, 0.0],
            [0.042, 0.0, 0.003],
            [0.042, 0.007, 0.003],
            [0.01, 0.018, 0.012],
            [0.01, 0.05, 0.012],
            [0.05, 0.075, 0.03],
            [0.066, 0.125, 0.001],
            [0.0635, 0.125, 0.001],
            [0.047, 0.08, 0.026],
            [0.0, 0.066, 0.0],
        ],
        &[
            [0.0, 0.0, 0.0],
            [0.03, 0.0, 0.003],
            [0.032, 0.01, 0.006],
            [0.058, 0.06, 0.04],
            [0.05, 0.1, 0.03],
            [0.018, 0.13, 0.02],
            [0.03, 0.158, 0.001],
            [0.0275, 0.158, 0.001],
            [0.0155, 0.13, 0.018],
            [0.0, 0.11, 0.0],
        ],
        &[
            [0.0, 0.0, 0.0],
            [0.05, 0.0, 0.003],
            [0.05, 0.01, 0.004],
            [0.016, 0.022, 0.01],
            [0.01, 0.034, 0.006],
            [0.02, 0.046, 0.007],
            [0.01, 0.058, 0.006],
            [0.009, 0.1, 0.01],
            [0.022, 0.112, 0.004],
            [0.022, 0.12, 0.003],
            [0.013, 0.122, 0.002],
            [0.013, 0.145, 0.002],
            [0.0, 0.145, 0.0],
        ],
        &[
            [0.058, 0.0, 0.001],
            [0.06, 0.004, 0.003],
            [0.044, 0.03, 0.03],
            [0.034, 0.085, 0.03],
            [0.007, 0.1, 0.006],
            [0.006, 0.108, 0.004],
            [0.012, 0.118, 0.006],
            [0.011, 0.13, 0.006],
            [0.0, 0.134, 0.0],
        ],
    ];
    for (column, (names, color)) in METALS.into_iter().enumerate() {
        let x = APART * (column as f64 - 1.5);
        for (row, name) in names.into_iter().enumerate() {
            let metal = Material::metal(name, color, ROUGHNESS[row]);
            // The pieces stand on the first step, and the balls behind them, the roughest first.
            let step = if row == 4 { 0 } else { 4 - row };
            let at = [x, 0.78 + RISE * step as f64, -DEEP * step as f64];
            if row == 4 {
                let line = rounded(shapes[column], 3);
                model.place(&metal, at, Mesh::turned_from(&line, 48));
            } else {
                model.place(&metal, at, Mesh::ball(0.075, 56).at(0.0, 0.075, 0.0));
            }
        }
    }
    model
}
