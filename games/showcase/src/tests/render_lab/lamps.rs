//! A room at night, lit by three shaded lamps and a spot, with a dark room past its doorway.

use gg_engine::math::{DVec3, dvec2, dvec3};

use super::glb::{Material, Model, srgb};
use super::mesh::{Mesh, Opening, rounded};
use super::props::{TABLE, bar, boards, oak_wood};
use super::texture::mix;
use super::window::{paint, shell, skirting};

const LEFT: f64 = -2.5;
const RIGHT: f64 = 2.5;
const FAR: f64 = -2.2;
const NEAR: f64 = 2.6;
const TALL: f64 = 2.6;
/// The wall between the rooms is thin: what lights this room must not come through it.
const PARTING: f64 = 0.09;
/// How far the dark room goes on past it.
const DARK: f64 = 2.6;

/// Where each lamp's bulb would be, 2.1 cm in radius: its point light, which the scene's prefab has.
///
/// No bulb is modeled. The shades hide them all from the view, and a closed bulb would shut in a
/// light that has no size where it's traced.
const PENDANT: DVec3 = dvec3(-0.75, 1.54, -0.75);
const STANDING: DVec3 = dvec3(-2.05, 1.5, -1.75);
const DESK: DVec3 = dvec3(1.98, 1.06, -0.55);

pub(super) const MODELS: super::views::Models =
    &[("room", room), ("lamps", lamps), ("things", things)];

fn room() -> Model {
    let mut model = Model::default();
    let door = Opening {
        x: 1.15,
        width: 0.86,
        sill: 0.0,
        top: 2.05,
        arched: false,
    };
    let walls = Material {
        normals: Some(("plaster", 0.35)),
        ..paint("Wall paint", 0xc9b99c, 0.85)
    };
    model.add(
        &walls,
        shell(
            [LEFT, FAR],
            [RIGHT, NEAR],
            TALL,
            [PARTING, 0.2, 0.2, 0.2],
            [Some(&[door]), Some(&[]), Some(&[]), Some(&[])],
        ),
    );
    let beyond = Material {
        normals: Some(("plaster", 0.35)),
        ..paint("Dark room's paint", 0xb9c0c2, 0.85)
    };
    let end = FAR - PARTING;
    // Its near wall is the parting wall itself, so only the other three show.
    model.add(
        &beyond,
        shell(
            [LEFT, end - DARK],
            [RIGHT, end],
            TALL,
            [0.2; 4],
            [Some(&[]), Some(&[]), None, Some(&[])],
        ),
    );
    model.add(&oak_wood(), boards([LEFT, end - DARK], [RIGHT, NEAR], 0.14));
    let under = Mesh::plate(dvec2(RIGHT - LEFT + 0.2, NEAR - end + DARK + 0.2));
    let gaps = Material::new("Gaps", [0.045, 0.032, 0.022], 0.9);
    model.add(&gaps, under.at(0.0, -0.004, (NEAR + end - DARK) / 2.0));
    // The doorway's casing, on both sides of the wall.
    let gloss = paint("White gloss", 0xe9e6de, 0.3);
    for (z, turn) in [(FAR + 0.008, 0.0), (end - 0.008, 180.0)] {
        let mut casing = Mesh::default();
        for x in [-0.47, 0.47] {
            casing.add(Mesh::block(dvec3(0.08, 2.13, 0.018), 0.005, 1).at(x, 0.0, 0.0));
        }
        casing.add(Mesh::block(dvec3(1.02, 0.08, 0.018), 0.005, 1).at(0.0, 2.05, 0.001));
        model.add(&gloss, casing.turned(turn).at(door.x, 0.0, z));
    }
    let left = door.x - 0.51 - LEFT;
    model.add(&gloss, skirting(left).at(LEFT + left / 2.0, 0.0, FAR));
    let right = RIGHT - door.x - 0.51;
    model.add(&gloss, skirting(right).at(RIGHT - right / 2.0, 0.0, FAR));
    let deep = NEAR - FAR;
    let middle = (NEAR + FAR) / 2.0;
    model.add(&gloss, skirting(deep).turned(90.0).at(LEFT, 0.0, middle));
    model.add(&gloss, skirting(deep).turned(-90.0).at(RIGHT, 0.0, middle));
    model
}

/// A lamp's shade turned from its outside's `line`, from its mouth up: the outside, then the
/// inside, 1.5 mm within.
fn shade(line: &[[f64; 3]]) -> [Mesh; 2] {
    let outside = rounded(line, 4);
    let inside: Vec<_> = (outside.iter())
        .map(|(at, normal)| ((*at - *normal * 0.0015).max(dvec2(0.0, f64::MIN)), *normal))
        .collect();
    let within = Mesh::turned_from(&inside, 48).flipped();
    [Mesh::turned_from(&outside, 48), within]
}

fn lamps() -> Model {
    let mut model = Model::default();
    let green = Material::new("Green enamel", srgb(0x1f4a3c), 0.18);
    let white = paint("White enamel", 0xe8e4da, 0.4);
    let brass = Material::metal("Brass", [0.78, 0.53, 0.22], 0.25);
    let black = Material::new("Black cord", [0.045; 3], 0.6);
    let linen = Material::new("Dark linen", srgb(0x3a3f4d), 0.95);
    // What holds a bulb, its mouth at the origin.
    let socket = rounded(
        &[
            [0.0, 0.0, 0.0],
            [0.012, 0.0, 0.002],
            [0.014, 0.05, 0.004],
            [0.0, 0.055, 0.0],
        ],
        3,
    );
    let socket = Mesh::turned_from(&socket, 20);
    // An enamel shade that hangs over the table, open below.
    let [outer, inner] = shade(&[
        [0.2, 0.0, 0.0],
        [0.185, 0.05, 0.05],
        [0.075, 0.13, 0.06],
        [0.03, 0.15, 0.01],
        [0.03, 0.2, 0.005],
        [0.0, 0.205, 0.0],
    ]);
    let mouth = PENDANT.y - 0.06;
    model.add(&green, outer.at(PENDANT.x, mouth, PENDANT.z));
    model.add(&white, inner.at(PENDANT.x, mouth, PENDANT.z));
    let over = socket.clone();
    model.add(&brass, over.at(PENDANT.x, PENDANT.y + 0.026, PENDANT.z));
    let cord = [mouth + 0.2, 2.0, 2.3, TALL].map(|y| dvec3(PENDANT.x, y, PENDANT.z));
    model.add(&black, Mesh::tube(&cord, |_| 0.003, 8));
    let rose = rounded(
        &[[0.0, 0.0, 0.0], [0.045, 0.0, 0.008], [0.055, 0.03, 0.0]],
        4,
    );
    model.add(
        &brass,
        Mesh::turned_from(&rose, 32).at(PENDANT.x, TALL - 0.03, PENDANT.z),
    );
    // A drum of dark linen on a tall stand, open above and below, and a small one on the desk.
    for (light, radius, tall, foot, thick) in [
        (STANDING, 0.21, 0.26, 0.0, 0.011),
        (DESK, 0.13, 0.17, 0.72, 0.009),
    ] {
        let [outer, inner] = shade(&[[radius, 0.0, 0.0], [radius * 0.86, tall, 0.0]]);
        let low = light.y + 0.03 - tall / 2.0;
        model.add(&linen, outer.at(light.x, low, light.z));
        model.add(&white, inner.at(light.x, low, light.z));
        for (y, wide) in [(0.0, radius), (tall, radius * 0.86)] {
            let ring: Vec<DVec3> = (0..=32)
                .map(|step| std::f64::consts::TAU * f64::from(step) / 32.0)
                .map(|turn| {
                    let (sin, cos) = (
                        gg_engine::math::libm::sin(turn),
                        gg_engine::math::libm::cos(turn),
                    );
                    dvec3(light.x + wide * sin, low + y, light.z + wide * cos)
                })
                .collect();
            model.add(&linen, Mesh::tube(&ring, |_| 0.0022, 6));
        }
        // The stand comes up under the bulb, so its shadow falls on its own foot.
        let up = [0.0, 0.3, 0.7, 1.0].map(|by| {
            let y = mix(foot + 0.02, light.y - 0.075, by);
            dvec3(light.x, y, light.z)
        });
        model.add(&brass, Mesh::tube(&up, |_| thick * 0.6, 12));
        let under = socket.clone().rotated(DVec3::X, 180.0);
        model.add(&brass, under.at(light.x, light.y - 0.026, light.z));
        let base = rounded(
            &[
                [0.0, 0.0, 0.0],
                [radius * 0.62, 0.0, 0.004],
                [radius * 0.62, 0.014, 0.006],
                [0.03, 0.026, 0.02],
                [thick, 0.06, 0.0],
            ],
            5,
        );
        model.add(
            &brass,
            Mesh::turned_from(&base, 48).at(light.x, foot, light.z),
        );
    }
    // The spot: a can on the ceiling, whose light shines from its open mouth.
    let can = rounded(
        &[[0.036, 0.0, 0.0], [0.036, 0.13, 0.006], [0.0, 0.13, 0.0]],
        4,
    );
    let turn = super::mesh::upright((SPOT - SPOT_AT).normalize());
    let can = Mesh::turned_from(&can, 40);
    let place = SPOT - (SPOT - SPOT_AT).normalize() * 0.005;
    let back = can.clone().placed(turn).at(place.x, place.y, place.z);
    model.add(&black_metal(), back);
    model.add(
        &white,
        can.flipped().placed(turn).at(place.x, place.y, place.z),
    );
    let hanger = [
        SPOT + (SPOT - SPOT_AT).normalize() * 0.08,
        dvec3(SPOT.x, TALL, SPOT.z),
    ];
    model.add(&black_metal(), Mesh::tube(&hanger, |_| 0.008, 12));
    model.add(
        &black_metal(),
        Mesh::block(dvec3(0.9, 0.03, 0.035), 0.004, 1).at(SPOT.x, TALL - 0.03, SPOT.z),
    );
    model
}

/// Where the spot is and what it shines at, the picture on the far wall.
const SPOT: DVec3 = dvec3(-0.75, 2.42, 0.35);
const SPOT_AT: DVec3 = dvec3(-0.75, 1.5, -2.2);

fn black_metal() -> Material {
    Material::new("Black paint", [0.045; 3], 0.4)
}

fn things() -> Model {
    let mut model = Model::default();
    let wood = oak_wood();
    // Cups, a vase on the table.
    let cup = rounded(
        &[
            [0.0, 0.0, 0.0],
            [0.022, 0.0, 0.003],
            [0.036, 0.03, 0.03],
            [0.041, 0.062, 0.0],
            [0.038, 0.062, 0.001],
            [0.033, 0.03, 0.02],
            [0.0, 0.006, 0.0],
        ],
        5,
    );
    let saucer = rounded(
        &[
            [0.0, 0.0, 0.0],
            [0.04, 0.0, 0.004],
            [0.075, 0.012, 0.004],
            [0.073, 0.015, 0.003],
            [0.04, 0.004, 0.006],
            [0.0, 0.004, 0.0],
        ],
        4,
    );
    let glaze = Material::new("White glaze", srgb(0xe6e1d5), 0.12);
    for (x, z) in [(-0.98, -0.98), (-0.5, -0.45)] {
        model.add(&glaze, Mesh::turned_from(&saucer, 32).at(x, TABLE, z));
        model.add(&glaze, Mesh::turned_from(&cup, 32).at(x, TABLE + 0.005, z));
    }
    let vase = rounded(
        &[
            [0.0, 0.0, 0.0],
            [0.045, 0.0, 0.006],
            [0.085, 0.09, 0.08],
            [0.022, 0.2, 0.05],
            [0.03, 0.245, 0.0],
            [0.026, 0.245, 0.001],
            [0.018, 0.2, 0.04],
            [0.0, 0.1, 0.0],
        ],
        6,
    );
    let blue = Material::new("Blue glaze", srgb(0x2c5878), 0.12);
    model.add(&blue, Mesh::turned_from(&vase, 40).at(-0.72, TABLE, -0.86));
    // A chest of drawers under the desk lamp.
    let chest = [2.17, -0.55];
    let body = Mesh::block(dvec3(0.42, 0.68, 0.95), 0.006, 1).texels(1.6, dvec2(0.1, 0.7));
    model.add(&wood, body.at(chest[0], 0.02, chest[1]));
    let top = Mesh::block(dvec3(0.46, 0.022, 1.0), 0.006, 1).texels(1.6, dvec2(0.4, 0.2));
    model.add(&wood, top.at(chest[0] - 0.005, 0.698, chest[1]));
    let brass = Material::metal("Brass", [0.78, 0.53, 0.22], 0.25);
    for drawer in 0..3 {
        let y = 0.05 + 0.21 * f64::from(drawer);
        let front = Mesh::block(dvec3(0.02, 0.2, 0.9), 0.005, 1);
        let front = front.texels(
            1.6,
            dvec2(0.21 * f64::from(drawer), 0.37 * f64::from(drawer)),
        );
        model.add(&wood, front.at(chest[0] - 0.216, y, chest[1]));
        for z in [-0.25, 0.25] {
            let knob = Mesh::ball(0.014, 16).at(chest[0] - 0.24, y + 0.1, chest[1] + z);
            model.add(&brass, knob);
        }
    }
    // The picture the spot shines on.
    let frame = Material::new("Black wood", [0.05, 0.045, 0.042], 0.35);
    let picture = [SPOT_AT.x, 1.12, FAR + 0.014];
    for (size, at) in [
        ([1.06, 0.03, 0.03], [0.0, 0.0]),
        ([1.06, 0.03, 0.03], [0.0, 0.73]),
        ([0.03, 0.76, 0.03], [-0.515, 0.0]),
        ([0.03, 0.76, 0.03], [0.515, 0.0]),
    ] {
        model.add(
            &frame,
            bar(size, [picture[0] + at[0], picture[1] + at[1], picture[2]]),
        );
    }
    let canvas = paint("Canvas", 0xd9c9a4, 0.9);
    model.add(
        &canvas,
        bar(
            [1.01, 0.72, 0.008],
            [picture[0], picture[1] + 0.02, picture[2]],
        ),
    );
    for (name, color, size, at) in [
        ("Sea paint", 0x2f6273, [1.0, 0.24], [0.0, 0.03]),
        ("Hill paint", 0x7d6a3a, [0.42, 0.13], [-0.27, 0.27]),
        ("Sun paint", 0xc7542f, [0.13, 0.13], [0.22, 0.44]),
    ] {
        let patch = bar(
            [size[0], size[1], 0.002],
            [picture[0] + at[0], picture[1] + at[1], picture[2] + 0.005],
        );
        model.add(&paint(name, color, 0.8), patch);
    }
    model
}
