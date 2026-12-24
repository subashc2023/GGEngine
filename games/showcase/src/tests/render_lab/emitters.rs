//! A room lit only by what glows in it: a panel, a strip and a small globe.

use gg_engine::math::{dvec2, dvec3};

use super::glb::{Material, Model, srgb};
use super::mesh::{Mesh, rounded};
use super::props::{bar, boards, oak_wood};
use super::window::{paint, shell, skirting};

const LEFT: f64 = -2.1;
const RIGHT: f64 = 2.1;
const FAR: f64 = -2.0;
const NEAR: f64 = 2.6;
const TALL: f64 = 2.5;

pub(super) const MODELS: super::views::Models = &[("room", room), ("things", things)];

fn room() -> Model {
    let mut model = Model::default();
    let walls = Material {
        normals: Some(("plaster", 0.35)),
        ..paint("Wall paint", 0xd3cec4, 0.85)
    };
    model.add(
        &walls,
        shell([LEFT, FAR], [RIGHT, NEAR], TALL, [0.2; 4], [Some(&[]); 4]),
    );
    model.add(&oak_wood(), boards([LEFT, FAR], [RIGHT, NEAR], 0.14));
    let under = Mesh::plate(dvec2(RIGHT - LEFT + 0.2, NEAR - FAR + 0.2));
    let gaps = Material::new("Gaps", [0.045, 0.032, 0.022], 0.9);
    model.add(&gaps, under.at(0.0, -0.004, (NEAR + FAR) / 2.0));
    let gloss = paint("White gloss", 0xe3e0d8, 0.3);
    let middle = (NEAR + FAR) / 2.0;
    model.add(&gloss, skirting(RIGHT - LEFT).at(0.0, 0.0, FAR));
    model.add(
        &gloss,
        skirting(NEAR - FAR).turned(90.0).at(LEFT, 0.0, middle),
    );
    model.add(
        &gloss,
        skirting(NEAR - FAR).turned(-90.0).at(RIGHT, 0.0, middle),
    );
    // An office's panel in the ceiling, as bright as such panels are.
    let panel = Material::glowing("Light panel", [2100.0, 2050.0, 1950.0]);
    model.add(&panel, bar([1.2, 0.01, 0.3], [-0.35, TALL - 0.014, -0.5]));
    let rim = Material::metal("Aluminum", [0.91, 0.915, 0.92], 0.35);
    for z in [-0.165, 0.165] {
        model.add(
            &rim,
            bar([1.26, 0.022, 0.03], [-0.35, TALL - 0.022, -0.5 + z]),
        );
    }
    for x in [-0.615, 0.615] {
        model.add(
            &rim,
            bar([0.03, 0.022, 0.3], [-0.35 + x, TALL - 0.022, -0.5]),
        );
    }
    // A strip that stands in a channel by the corner.
    let strip = Material::glowing("Light strip", [1500.0, 420.0, 210.0]);
    model.add(&strip, bar([0.02, 1.9, 0.012], [1.72, 0.2, FAR + 0.026]));
    model.add(&rim, bar([0.045, 1.94, 0.02], [1.72, 0.18, FAR + 0.011]));
    model
}

fn things() -> Model {
    let mut model = Model::default();
    // A low cabinet, with the globe on it and a bowl.
    let oak = oak_wood();
    let body = Mesh::block(dvec3(1.3, 0.42, 0.42), 0.006, 1).texels(1.6, dvec2(0.1, 0.7));
    model.add(&oak, body.at(-1.2, 0.08, FAR + 0.24));
    let plinth = Material::new("Black wood", [0.05, 0.045, 0.042], 0.35);
    model.add(&plinth, bar([1.22, 0.08, 0.36], [-1.2, 0.0, FAR + 0.23]));
    for x in [-1.52, -0.88] {
        let door = Mesh::block(dvec3(0.625, 0.4, 0.018), 0.004, 1).texels(1.6, dvec2(x, 0.35));
        model.add(&oak, door.at(x, 0.09, FAR + 0.458));
    }
    let globe = Material::glowing("Globe", [820.0, 700.0, 520.0]);
    let brass = Material::metal("Brass", [0.78, 0.53, 0.22], 0.25);
    let foot = rounded(
        &[
            [0.0, 0.0, 0.0],
            [0.055, 0.0, 0.003],
            [0.055, 0.012, 0.004],
            [0.03, 0.03, 0.01],
            [0.034, 0.05, 0.0],
        ],
        4,
    );
    let place = [-1.55, 0.5, FAR + 0.24];
    model.add(
        &brass,
        Mesh::turned_from(&foot, 40).at(place[0], place[1], place[2]),
    );
    model.add(
        &globe,
        Mesh::ball(0.1, 40).at(place[0], place[1] + 0.143, place[2]),
    );
    // Vessels: glazed, matte and steel, to take the colors of the three lights.
    let vase = rounded(
        &[
            [0.0, 0.0, 0.0],
            [0.05, 0.0, 0.006],
            [0.1, 0.1, 0.09],
            [0.03, 0.24, 0.06],
            [0.038, 0.3, 0.001],
            [0.034, 0.3, 0.001],
            [0.026, 0.24, 0.05],
            [0.0, 0.12, 0.0],
        ],
        6,
    );
    let glaze = Material::new("White glaze", srgb(0xe6e1d5), 0.12);
    model.add(
        &glaze,
        Mesh::turned_from(&vase, 48).at(-0.98, 0.5, FAR + 0.22),
    );
    let steel = Material::metal("Steel", [0.56, 0.555, 0.54], 0.2);
    model.add(&steel, Mesh::ball(0.07, 40).at(-0.76, 0.57, FAR + 0.3));
    // Three boxes stacked on the floor, and a ball beside them.
    let card = |name, color| Material::new(name, srgb(color), 0.8);
    let [low, middle, high] = [
        (
            card("Blue card", 0x3d6484),
            [0.5, 0.34, 0.42],
            [0.95, 0.0, -1.35],
            14.0,
        ),
        (
            card("Ocher card", 0xc08d3f),
            [0.4, 0.24, 0.34],
            [0.93, 0.34, -1.36],
            -9.0,
        ),
        (
            card("Red card", 0x9e3b2c),
            [0.27, 0.2, 0.25],
            [0.97, 0.58, -1.34],
            25.0,
        ),
    ];
    for (card, size, at, turn) in [low, middle, high] {
        let block = Mesh::block(size.into(), 0.006, 3).turned(turn);
        model.add(&card, block.at(at[0], at[1], at[2]));
    }
    model.add(
        &card("White card", 0xd8d2c5),
        Mesh::ball(0.15, 48).at(0.42, 0.15, -1.0),
    );
    // A picture's empty frame of brass over the cabinet.
    let mount = paint("Paper", 0xd9d3c4, 0.9);
    model.add(&mount, bar([0.52, 0.7, 0.008], [-0.95, 1.15, FAR + 0.008]));
    for (size, at) in [
        ([0.56, 0.02, 0.022], [0.0, 0.0]),
        ([0.56, 0.02, 0.022], [0.0, 0.71]),
        ([0.02, 0.73, 0.022], [-0.27, 0.0]),
        ([0.02, 0.73, 0.022], [0.27, 0.0]),
    ] {
        model.add(
            &brass,
            bar(size, [-0.95 + at[0], 1.135 + at[1], FAR + 0.012]),
        );
    }
    let ink = paint("Green ink", 0x3f6a55, 0.85);
    let disc = [
        (dvec2(0.16, 0.0), dvec2(0.0, 1.0)),
        (dvec2(0.0, 0.0), dvec2(0.0, 1.0)),
    ];
    let disc = Mesh::turned_from(&disc, 48).rotated(gg_engine::math::DVec3::X, 90.0);
    model.add(&ink, disc.at(-0.95, 1.52, FAR + 0.0135));
    model
}
