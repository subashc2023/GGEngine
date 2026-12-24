//! A hall whose polished floor grows rougher from strip to strip, before tall windows.

use gg_engine::math::{dvec2, dvec3};

use super::glb::{Material, Model, srgb};
use super::mesh::{Mesh, Opening, rounded};
use super::props::bar;
use super::window::{paint, shell};

/// Half the hall's width, its far and near ends and its height.
const HALF: f64 = 3.9;
const FAR: f64 = -7.0;
const NEAR: f64 = 5.0;
const TALL: f64 = 4.7;
/// The floor's strips, from left to right.
const ROUGHNESS: [(&str, f64); 6] = [
    ("Stone 0.05", 0.05),
    ("Stone 0.1", 0.1),
    ("Stone 0.2", 0.2),
    ("Stone 0.3", 0.3),
    ("Stone 0.45", 0.45),
    ("Stone 0.6", 0.6),
];

pub(super) const MODELS: super::views::Models = &[("hall", hall), ("things", things)];

fn hall() -> Model {
    let mut model = Model::default();
    let window = |x: f64| Opening {
        x,
        width: 1.5,
        sill: 0.32,
        top: 3.2,
        arched: true,
    };
    let windows = [window(-2.5), window(0.0), window(2.5)];
    let walls = shell(
        [-HALF, FAR],
        [HALF, NEAR],
        TALL,
        [0.45, 0.3, 0.3, 0.3],
        [Some(&windows), Some(&[]), Some(&[]), Some(&[])],
    );
    let lime = Material {
        normals: Some(("plaster", 0.5)),
        ..paint("Limewash", 0xcfc6b4, 0.85)
    };
    model.add(&lime, walls);
    let wide = 2.0 * HALF / ROUGHNESS.len() as f64;
    let long = NEAR - FAR;
    let brass = Material::metal("Brass", [0.78, 0.53, 0.22], 0.2);
    for (strip, (name, roughness)) in ROUGHNESS.into_iter().enumerate() {
        let x = -HALF + wide * (strip as f64 + 0.5);
        let stone = Material {
            colors: Some("marble"),
            ..Material::new(name, [0.105, 0.125, 0.115], roughness)
        };
        // Slabs of one stone, laid as each was cut from the next.
        let slabs = 8;
        for slab in 0..slabs {
            let deep = long / f64::from(slabs);
            let z = FAR + deep * (f64::from(slab) + 0.5);
            let part = dvec2(0.37 * strip as f64, 0.23 * f64::from(slab));
            let slab = Mesh::paver(dvec3(wide - 0.022, 0.05, deep - 0.003), 0.0015);
            model.add(&stone, slab.texels(2.6, part).at(x, -0.05, z));
        }
        if strip > 0 {
            let inlay = Mesh::plate(dvec2(0.022, long));
            model.add(&brass, inlay.at(x - wide / 2.0, -0.001, (NEAR + FAR) / 2.0));
        }
    }
    let under = Mesh::plate(dvec2(2.0 * HALF + 0.2, long + 0.2));
    let gaps = Material::new("Gaps", [0.04; 3], 0.9);
    model.add(&gaps, under.at(0.0, -0.004, (NEAR + FAR) / 2.0));
    // Iron frames in the windows: posts, bars, and the arch's own.
    let iron = Material::new("Dark iron", [0.05, 0.052, 0.055], 0.4);
    for window in windows {
        let z = FAR - 0.3;
        let (half, top) = (window.width / 2.0, window.top + window.width / 2.0);
        for x in [-half + 0.02, -half / 3.0, half / 3.0, half - 0.02] {
            let rise = (half * half - x * x).max(0.0).sqrt();
            let tall = window.top + rise - window.sill;
            model.add(
                &iron,
                bar([0.035, tall, 0.045], [window.x + x, window.sill, z]),
            );
        }
        let mut y = window.sill;
        while y < top - 0.3 {
            model.add(&iron, bar([window.width, 0.03, 0.04], [window.x, y, z]));
            y += 0.72;
        }
        let sill = Mesh::block(dvec3(window.width + 0.14, 0.05, 0.5), 0.012, 1);
        model.add(&lime, sill.at(window.x, window.sill - 0.045, FAR - 0.18));
    }
    // Oak wainscot along the sides, under a rail.
    let oak = super::props::oak_wood();
    for side in [-1.0, 1.0] {
        let mut panels = Mesh::default();
        for panel in 0..12 {
            let x = -long / 2.0 + long / 12.0 * (f64::from(panel) + 0.5);
            let part = dvec2(0.31 * f64::from(panel), 0.17 * f64::from(panel));
            let board = Mesh::block(dvec3(long / 12.0 - 0.09, 0.8, 0.02), 0.006, 1);
            panels.add(board.quarter().texels(1.6, part).at(x, 0.2, 0.012));
            let post = Mesh::block(dvec3(0.085, 1.1, 0.03), 0.004, 1).texels(1.6, part);
            panels.add(post.at(x - long / 24.0, 0.0, 0.016));
        }
        for (y, tall, deep) in [(0.0, 0.18, 0.035), (1.02, 0.12, 0.03), (1.14, 0.03, 0.07)] {
            let rail = Mesh::block(dvec3(long, tall, deep), 0.006, 1).texels(1.6, dvec2(y, 0.4));
            panels.add(rail.at(0.0, y, deep / 2.0));
        }
        let panels = panels.turned(-90.0 * side);
        model.add(&oak, panels.at(side * HALF, 0.0, (NEAR + FAR) / 2.0));
    }
    // The terrace outside.
    let terrace = Material {
        colors: Some("stone"),
        ..Material::new("Terrace", srgb(0xb9ab93), 0.8)
    };
    let ground = Mesh::plate(dvec2(60.0, 40.0)).texels(3.0, dvec2(0.0, 0.0));
    model.add(&terrace, ground.at(0.0, -0.25, FAR - 20.4));
    let wall = Mesh::block(dvec3(30.0, 1.0, 0.4), 0.03, 1).texels(3.0, dvec2(0.0, 0.0));
    model.add(&terrace, wall.at(0.0, -0.25, FAR - 6.0));
    model
}

fn things() -> Model {
    let mut model = Model::default();
    let wide = 2.0 * HALF / 6.0;
    let white = Material {
        colors: Some("marble"),
        ..Material::new("White marble", srgb(0xe2ddd2), 0.25)
    };
    let black = Material::new("Black stone", [0.045, 0.045, 0.048], 0.2);
    let red = Material::new("Red glaze", srgb(0xa8321f), 0.12);
    let plinth = || {
        Mesh::of([
            Mesh::block(dvec3(0.46, 0.07, 0.46), 0.008, 1),
            Mesh::block(dvec3(0.38, 0.72, 0.38), 0.008, 1).at(0.0, 0.07, 0.0),
            Mesh::block(dvec3(0.44, 0.05, 0.44), 0.008, 1).at(0.0, 0.79, 0.0),
        ])
    };
    let urn = rounded(
        &[
            [0.0, 0.0, 0.0],
            [0.09, 0.0, 0.006],
            [0.09, 0.025, 0.01],
            [0.035, 0.07, 0.03],
            [0.05, 0.11, 0.02],
            [0.17, 0.27, 0.12],
            [0.165, 0.38, 0.08],
            [0.09, 0.44, 0.04],
            [0.12, 0.5, 0.01],
            [0.11, 0.5, 0.004],
            [0.08, 0.44, 0.03],
            [0.08, 0.3, 0.0],
        ],
        4,
    );
    for strip in 0..6 {
        let x = -HALF + wide * (f64::from(strip) + 0.5);
        let at = [x, 0.0, FAR + 3.4];
        let over = [x, 0.84, FAR + 3.4];
        let (stand, thing) = if strip % 2 == 0 {
            (&white, &black)
        } else {
            (&black, &white)
        };
        model.place(stand, at, plinth());
        if strip % 3 == 1 {
            model.place(&red, over, Mesh::turned_from(&urn, 48));
        } else {
            model.place(thing, over, Mesh::ball(0.2, 48).at(0.0, 0.2, 0.0));
        }
    }
    model
}
