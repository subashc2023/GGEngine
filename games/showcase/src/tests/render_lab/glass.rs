//! Bottles, a tumbler and a pane of glass on a sill, the light behind them.

use gg_engine::math::{DVec3, dvec2, dvec3};

use super::glb::{Glass, Material, Model};
use super::mesh::{Mesh, Opening, rounded, wall};
use super::props::{bar, far_hedge, hedge_green, oak_wood};
use super::window::paint;

/// The window's wall stands about z = 0, and its opening is over the sill.
const SILL: f64 = 1.0;
const WIDE: f64 = 1.24;
const HIGH: f64 = 1.15;
const DEEP: f64 = 0.36;

pub(super) const MODELS: super::views::Models = &[("window", window), ("glass", glass)];

fn window() -> Model {
    let mut model = Model::default();
    let plaster = Material {
        normals: Some(("plaster", 0.6)),
        ..paint("Wall paint", 0xb9ac95, 0.85)
    };
    let opening = Opening {
        x: 0.0,
        width: WIDE,
        sill: SILL,
        top: SILL + HIGH,
        arched: false,
    };
    let front = wall(dvec3(5.0, 2.8, DEEP), &[opening], 0.012);
    model.add(&plaster, front.texels(2.0, dvec2(0.0, 0.0)));
    // The rest of the room, behind the view.
    let room = super::window::shell(
        [-2.4, DEEP / 2.0],
        [2.4, 3.6],
        2.6,
        [0.2; 4],
        [None, Some(&[]), Some(&[]), Some(&[])],
    );
    model.add(&plaster, room);
    let boards = super::props::boards([-2.4, 0.0], [2.4, 3.6], 0.16);
    model.add(&oak_wood(), boards);
    model.add(
        &Material::new("Gaps", [0.045, 0.032, 0.022], 0.9),
        Mesh::plate(dvec2(5.0, 3.9)).at(0.0, -0.004, 1.8),
    );
    // Its sill is one oak board, and its casement's frame stands near the outside.
    let board = Mesh::block(dvec3(WIDE + 0.14, 0.035, DEEP + 0.05), 0.01, 4);
    model.add(
        &oak_wood(),
        board
            .texels(1.6, dvec2(0.2, 0.3))
            .at(0.0, SILL - 0.012, 0.03),
    );
    let gloss = paint("White gloss", 0xdcd8cc, 0.3);
    let z = -DEEP / 2.0 + 0.05;
    for x in [-WIDE / 2.0 + 0.025, WIDE / 2.0 - 0.025] {
        model.add(&gloss, bar([0.05, HIGH, 0.05], [x, SILL, z]));
    }
    for y in [0.023, HIGH - 0.05] {
        model.add(&gloss, bar([WIDE, 0.05, 0.05], [0.0, SILL + y, z]));
    }
    model.add(&gloss, bar([WIDE, 0.028, 0.035], [0.0, SILL + 0.74, z]));
    // Outside, a yard of pale gravel with a hedge at its end, low and far, so that the glass stands
    // before plain light.
    let gravel = Material::new("Gravel", [0.15, 0.135, 0.11], 0.9);
    model.add(
        &gravel,
        Mesh::plate(dvec2(300.0, 120.0)).at(0.0, -0.4, -60.3),
    );
    model.add(&hedge_green(), far_hedge(170.0, 2.9).at(0.0, -0.4, -52.0));
    model
}

/// Glass that lets `color` through each centimeter.
fn tinted(name: &'static str, color: [f64; 3]) -> Material {
    Material {
        glass: Glass::Solid(DVec3::from_array(color), 0.01),
        ..Material::new(name, [1.0; 3], 0.0)
    }
}

fn glass() -> Model {
    let mut model = Model::default();
    let sill = SILL + 0.0235;
    // Each is a wall round a hollow: up its outside, over its lip, and down its inside.
    let wine = rounded(
        &[
            [0.0, 0.012, 0.0],
            [0.026, 0.0, 0.006],
            [0.037, 0.0, 0.006],
            [0.037, 0.185, 0.03],
            [0.0145, 0.245, 0.03],
            [0.0135, 0.288, 0.001],
            [0.0155, 0.289, 0.001],
            [0.0155, 0.298, 0.002],
            [0.0095, 0.298, 0.002],
            [0.0095, 0.245, 0.03],
            [0.0335, 0.183, 0.03],
            [0.0335, 0.008, 0.008],
            [0.022, 0.008, 0.006],
            [0.0, 0.03, 0.0],
        ],
        3,
    );
    let squat = rounded(
        &[
            [0.0, 0.004, 0.0],
            [0.034, 0.0, 0.004],
            [0.047, 0.0, 0.01],
            [0.047, 0.1, 0.026],
            [0.017, 0.135, 0.014],
            [0.017, 0.17, 0.003],
            [0.0205, 0.17, 0.002],
            [0.0205, 0.18, 0.002],
            [0.0125, 0.18, 0.002],
            [0.0125, 0.133, 0.014],
            [0.043, 0.097, 0.024],
            [0.043, 0.007, 0.01],
            [0.0, 0.01, 0.0],
        ],
        3,
    );
    let carafe = rounded(
        &[
            [0.0, 0.004, 0.0],
            [0.03, 0.0, 0.004],
            [0.052, 0.0, 0.012],
            [0.062, 0.05, 0.05],
            [0.02, 0.15, 0.05],
            [0.019, 0.19, 0.04],
            [0.032, 0.232, 0.002],
            [0.029, 0.232, 0.001],
            [0.0165, 0.19, 0.036],
            [0.0175, 0.15, 0.046],
            [0.0585, 0.05, 0.046],
            [0.049, 0.008, 0.012],
            [0.0, 0.01, 0.0],
        ],
        3,
    );
    let tumbler = rounded(
        &[
            [0.0, 0.002, 0.0],
            [0.026, 0.0, 0.002],
            [0.031, 0.0, 0.003],
            [0.0385, 0.092, 0.0012],
            [0.036, 0.092, 0.0012],
            [0.0288, 0.014, 0.006],
            [0.0, 0.012, 0.0],
        ],
        3,
    );
    // A bottle's green goes on from sea glass to wine's.
    let green = tinted("Green glass", [0.2, 0.58, 0.2]);
    let amber = tinted("Amber glass", [0.78, 0.36, 0.05]);
    let clear = tinted("Clear glass", [0.982, 0.992, 0.988]);
    let blue = tinted("Blue glass", [0.2, 0.42, 0.85]);
    model.add(&green, Mesh::turned_from(&wine, 48).at(-0.36, sill, 0.0));
    model.add(&amber, Mesh::turned_from(&squat, 48).at(-0.19, sill, 0.075));
    model.add(
        &clear,
        Mesh::turned_from(&carafe, 52).at(0.02, sill, -0.005),
    );
    model.add(&clear, Mesh::turned_from(&tumbler, 48).at(0.165, sill, 0.1));
    let small = Mesh::turned_from(&squat, 48);
    let small = small.placed(gg_engine::math::DAffine3::from_scale(DVec3::new(
        0.72, 0.86, 0.72,
    )));
    model.add(&blue, small.at(0.29, sill, -0.01));
    // A pane of old window glass, 4 mm thick, leans on the reveal.
    let pane = Material {
        glass: Glass::Solid(dvec3(0.55, 0.82, 0.72), 0.03),
        ..Material::new("Pane", [1.0; 3], 0.0)
    };
    let sheet = Mesh::block(dvec3(0.004, 0.3, 0.2), 0.0008, 1);
    model.add(
        &pane,
        sheet.rotated(DVec3::Z, -14.0).at(0.475, sill + 0.001, 0.0),
    );
    model
}
