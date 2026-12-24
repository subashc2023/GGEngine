//! A room lit by the sky and the sun through its one window.

use gg_engine::math::{dvec2, dvec3, libm};

use super::glb::{Material, Model, srgb};
use super::mesh::{Mesh, Opening, rounded, wall};
use super::props::{TABLE, bar, boards, oak_wood};
use super::texture::{chance, mix};

/// The room's sides and height. Its window is in the wall at `LEFT`.
const LEFT: f64 = -2.4;
const RIGHT: f64 = 2.4;
const FAR: f64 = -2.3;
const NEAR: f64 = 2.7;
const TALL: f64 = 2.65;
/// How thick the window's wall is, and the others.
const THICK: f64 = 0.34;
const THIN: f64 = 0.2;
const UNDER: f64 = 0.1;

pub(super) const MODELS: super::views::Models = &[("room", room), ("things", things)];

/// A room's shell from X and Z `from` to `to`, `tall` high, open where its `sides`' walls, toward
/// -Z, -X, +Z and +X, have openings, and without the walls that are `None`.
pub(super) fn shell(
    from: [f64; 2],
    to: [f64; 2],
    tall: f64,
    thick: [f64; 4],
    sides: [Option<&[Opening]>; 4],
) -> Mesh {
    let size = [to[0] - from[0], to[1] - from[1]];
    let middle = [(from[0] + to[0]) / 2.0, (from[1] + to[1]) / 2.0];
    let plain = dvec2(0.0, 0.0);
    let mut shell = Mesh::default();
    for (side, openings) in sides.into_iter().enumerate() {
        let Some(openings) = openings else {
            continue;
        };
        // The walls toward -Z and +Z go on past the corners, so that none is open.
        let (length, turn, at) = match side {
            0 => (
                size[0] + thick[1] + thick[3],
                0.0,
                [
                    middle[0] + (thick[3] - thick[1]) / 2.0,
                    from[1] - thick[0] / 2.0,
                ],
            ),
            1 => (size[1], 90.0, [from[0] - thick[1] / 2.0, middle[1]]),
            2 => (
                size[0] + thick[1] + thick[3],
                180.0,
                [
                    middle[0] + (thick[3] - thick[1]) / 2.0,
                    to[1] + thick[2] / 2.0,
                ],
            ),
            _ => (size[1], -90.0, [to[0] + thick[3] / 2.0, middle[1]]),
        };
        let lifted: Vec<Opening> = (openings.iter())
            .map(|of| Opening {
                sill: of.sill + UNDER * f64::from(of.sill > 0.0),
                top: of.top + UNDER,
                ..*of
            })
            .collect();
        let side = wall(
            dvec3(length, tall + 2.0 * UNDER, thick[side]),
            &lifted,
            0.006,
        );
        shell.add(
            side.texels(2.0, plain)
                .turned(turn)
                .at(at[0], -UNDER, at[1]),
        );
    }
    let over = dvec3(size[0], 0.2, size[1]);
    shell.add(
        Mesh::block(over, 0.001, 1)
            .texels(2.0, plain)
            .at(middle[0], tall, middle[1]),
    );
    shell
}

/// A skirting board `length` long, its back at z = 0.
pub(super) fn skirting(length: f64) -> Mesh {
    let mut board = Mesh::block(dvec3(length, 0.09, 0.016), 0.004, 1);
    board.add(Mesh::block(dvec3(length, 0.012, 0.022), 0.004, 1).at(0.0, 0.0, 0.003));
    board.at(0.0, 0.0, 0.008)
}

/// White paint on wood and on walls.
pub(super) fn paint(name: &'static str, color: u32, roughness: f64) -> Material {
    Material::new(name, srgb(color), roughness)
}

fn room() -> Model {
    let mut model = Model::default();
    let window = Opening {
        x: 0.35,
        width: 1.3,
        sill: 0.8,
        top: 2.25,
        arched: false,
    };
    let walls = shell(
        [LEFT, FAR],
        [RIGHT, NEAR],
        TALL,
        [THIN, THICK, THIN, THIN],
        [Some(&[]), Some(&[window]), Some(&[]), Some(&[])],
    );
    let white = Material {
        normals: Some(("plaster", 0.35)),
        ..paint("Wall paint", 0xe8e3d9, 0.85)
    };
    model.add(&white, walls);
    model.add(
        &Material {
            roughness: 0.38,
            ..oak_wood()
        },
        boards([LEFT, FAR], [RIGHT, NEAR], 0.14),
    );
    let under = Mesh::plate(dvec2(RIGHT - LEFT + 0.2, NEAR - FAR + 0.2));
    model.add(
        &Material::new("Gaps", [0.045, 0.032, 0.022], 0.9),
        under.at(0.0, -0.004, (NEAR + FAR) / 2.0),
    );
    let gloss = paint("White gloss", 0xe9e6de, 0.3);
    let deep = NEAR - FAR;
    model.add(&gloss, skirting(RIGHT - LEFT).at(0.0, 0.0, FAR));
    model.add(
        &gloss,
        skirting(deep)
            .turned(90.0)
            .at(LEFT, 0.0, (NEAR + FAR) / 2.0),
    );
    model.add(
        &gloss,
        skirting(deep)
            .turned(-90.0)
            .at(RIGHT, 0.0, (NEAR + FAR) / 2.0),
    );
    // The window's frame of two casements, set back in the wall, and its board inside. Turned a
    // quarter, the wall's X runs along -Z.
    let middle = (NEAR + FAR) / 2.0 - window.x;
    let mut frame = Mesh::default();
    let (wide, tall) = (window.width, window.top - window.sill);
    for x in [-wide / 2.0 + 0.025, wide / 2.0 - 0.025] {
        frame.add(bar([0.05, tall, 0.07], [x, 0.0, 0.0]));
    }
    for y in [0.0, tall - 0.05] {
        frame.add(bar([wide, 0.05, 0.07], [0.0, y, 0.0]));
    }
    for casement in [-1.0, 1.0] {
        let half = wide / 2.0 - 0.05;
        let at = casement * half / 2.0;
        for x in [-half / 2.0 + 0.0225, half / 2.0 - 0.0225] {
            frame.add(bar([0.045, tall - 0.1, 0.05], [at + x, 0.05, 0.012]));
        }
        for y in [0.05, tall - 0.095] {
            frame.add(bar([half, 0.045, 0.05], [at, y, 0.012]));
        }
        frame.add(bar([half, 0.022, 0.03], [at, tall * 0.62, 0.012]));
    }
    let place = LEFT - THICK * 0.62;
    model.add(&gloss, frame.turned(90.0).at(place, window.sill, middle));
    let board = Mesh::block(dvec3(wide + 0.12, 0.028, 0.32), 0.008, 3);
    model.add(
        &gloss,
        board
            .turned(90.0)
            .at(LEFT - 0.09, window.sill - 0.02, middle),
    );
    model
}

fn things() -> Model {
    let mut model = Model::default();
    let wood = oak_wood();
    // Where the scene's prefab places the table.
    let table = [-0.55, 0.0, -1.3];
    // A jug and a bowl of oranges on the table.
    let jug = rounded(
        &[
            [0.0, 0.0, 0.0],
            [0.05, 0.0, 0.006],
            [0.085, 0.09, 0.07],
            [0.04, 0.2, 0.05],
            [0.055, 0.25, 0.0],
            [0.051, 0.25, 0.002],
            [0.036, 0.2, 0.05],
            [0.07, 0.09, 0.05],
            [0.0, 0.02, 0.0],
        ],
        6,
    );
    let glaze = Material::new("Blue glaze", srgb(0x2c5878), 0.12);
    model.add(
        &glaze,
        Mesh::turned_from(&jug, 48).at(table[0] - 0.16, TABLE, table[2] - 0.1),
    );
    let bowl = rounded(
        &[
            [0.0, 0.0, 0.0],
            [0.05, 0.0, 0.004],
            [0.055, 0.012, 0.004],
            [0.12, 0.045, 0.06],
            [0.145, 0.09, 0.002],
            [0.139, 0.09, 0.002],
            [0.115, 0.05, 0.05],
            [0.0, 0.018, 0.0],
        ],
        6,
    );
    let place = [table[0] + 0.12, TABLE, table[2] + 0.12];
    model.add(
        &Material::new("White glaze", srgb(0xe6e1d5), 0.15),
        Mesh::turned_from(&bowl, 56).at(place[0], place[1], place[2]),
    );
    let peel = Material::new("Orange peel", srgb(0xd9791f), 0.42);
    for (x, y, z) in [
        (-0.045, 0.057, 0.02),
        (0.042, 0.058, 0.03),
        (0.0, 0.056, -0.048),
        (0.004, 0.115, 0.006),
    ] {
        let orange = Mesh::ball(0.038, 24).at(place[0] + x, place[1] + y, place[2] + z);
        model.add(&peel, orange);
    }
    // A picture on the far wall: a print of three colors behind a white mount.
    let black = Material::new("Black wood", [0.05, 0.045, 0.042], 0.35);
    let picture = [0.55, 1.28, FAR + 0.012];
    for (size, at) in [
        ([0.66, 0.025, 0.028], [0.0, 0.0]),
        ([0.66, 0.025, 0.028], [0.0, 0.845]),
        ([0.025, 0.87, 0.028], [-0.3175, 0.0]),
        ([0.025, 0.87, 0.028], [0.3175, 0.0]),
    ] {
        model.add(
            &black,
            bar(size, [picture[0] + at[0], picture[1] + at[1], picture[2]]),
        );
    }
    let mount = paint("Paper", 0xe9e5da, 0.9);
    model.add(
        &mount,
        bar(
            [0.62, 0.85, 0.006],
            [picture[0], picture[1] + 0.01, picture[2]],
        ),
    );
    for (name, color, [wide, tall], [x, y]) in [
        ("Red ink", 0xb5402b, [0.3, 0.27], [0.0, 0.42]),
        ("Ink blue", 0x274a6b, [0.3, 0.16], [0.0, 0.24]),
        ("Yellow ink", 0xd9a63a, [0.3, 0.05], [0.0, 0.175]),
    ] {
        let sheet = bar(
            [wide, tall, 0.002],
            [picture[0] + x, picture[1] + y, picture[2] + 0.004],
        );
        model.add(&paint(name, color, 0.85), sheet);
    }
    // A low shelf of books along the right of the far wall.
    let shelf = [1.72, 0.0, FAR + 0.17];
    for y in [0.06, 0.42, 0.78] {
        let board = Mesh::block(dvec3(1.0, 0.024, 0.28), 0.003, 1).texels(1.6, dvec2(y, y));
        model.add(&wood, board.at(shelf[0], y, shelf[2]));
    }
    for x in [-0.488, 0.488] {
        let board = Mesh::block(dvec3(0.024, 0.804, 0.28), 0.003, 1).texels(1.6, dvec2(x, 0.3));
        model.add(&wood, board.at(shelf[0] + x, 0.0, shelf[2]));
    }
    let covers = [
        0x7a2e28, 0x2e4d5c, 0xb8a27a, 0x40523a, 0xc7bba2, 0x26303f, 0x9a5b2d,
    ]
    .map(srgb);
    let cloth = Material::new("Book cloth", [1.0; 3], 0.75);
    for (row, y) in [(0, 0.084), (1, 0.444)] {
        let mut x = -0.46;
        let mut book = 0;
        while x < 0.36 {
            let thick = mix(0.018, 0.045, chance(book, row, 311));
            let tall = mix(0.2, 0.29, chance(book, row, 313));
            let color = covers[(chance(book, row, 317) * 7.0) as usize];
            let size = dvec3(thick, tall, mix(0.15, 0.2, chance(book, row, 331)));
            let book_mesh = Mesh::faces(size, 0.003, 1, [true, true, true, false, true, false]);
            let book_mesh = book_mesh.tinted(color.into());
            let z = shelf[2] + 0.13 - size.z / 2.0 - 0.02;
            model.add(&cloth, book_mesh.at(shelf[0] + x + thick / 2.0, y, z));
            x += thick + 0.0015;
            book += 1;
        }
    }
    // Linen curtains drawn to the window's sides, on a rod.
    let linen = Material {
        double_sided: true,
        ..Material::new("Linen", srgb(0xd9cdb4), 0.95)
    };
    let brass = Material::metal("Brass", [0.78, 0.53, 0.22], 0.25);
    let (at, over) = ((NEAR + FAR) / 2.0 - 0.35, 2.38);
    let rod = [-1.12, 0.0, 1.12].map(|z| dvec3(LEFT + 0.075, over, at + z));
    model.add(&brass, Mesh::tube(&rod, |_| 0.011, 14));
    for side in [-1.0, 1.0] {
        let curtain = Mesh::surface(72, 5, |u, v| {
            // Folds deepen and swing a little toward the hem.
            let deep = mix(0.034, 0.022, v);
            let fold = libm::sin(43.0 * u + 1.4 * libm::sin(6.0 * u) + 0.35 * (1.0 - v));
            let z = at + side * (0.70 + 0.36 * u + 0.02 * (1.0 - v) * libm::sin(9.0 * u));
            dvec3(LEFT + 0.075 + deep * fold, 0.03 + (over - 0.035) * v, z)
        });
        model.add(
            &linen,
            if side > 0.0 {
                curtain.flipped()
            } else {
                curtain
            },
        );
    }
    // A woven rug.
    let weave = Material::new("Rug", srgb(0xa9623f), 0.95);
    let rug = Mesh::block(dvec3(1.9, 0.012, 1.3), 0.005, 1);
    model.add(&weave, rug.turned(4.0).at(0.35, 0.0, 0.55));
    let stripe = Material::new("Rug stripe", srgb(0xd8c7a3), 0.95);
    for x in [-0.8, 0.8] {
        let band = Mesh::block(dvec3(0.07, 0.0125, 1.29), 0.004, 1);
        model.add(
            &stripe,
            band.at(x, 0.0, 0.0).turned(4.0).at(0.35, 0.0006, 0.55),
        );
    }
    model
}
