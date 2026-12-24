//! A short street after rain, under lamps, past a lit shop window.

use gg_engine::math::{DVec2, DVec3, dvec2, dvec3};

use super::glb::{Material, Model, srgb};
use super::mesh::{Mesh, Opening, path, rounded, wall};
use super::props::bar;
use super::texture::chance;
use super::window::paint;

/// Half the road's width, and where the houses' fronts stand on each side of it.
const ROAD: f64 = 2.6;
const FRONT: f64 = 4.3;
/// How far the pavements stand above the road.
const KERB: f64 = 0.12;
const NEAR: f64 = 7.0;
const FAR: f64 = -26.0;
/// The road's texture repeats every this many meters.
const REPEATS: f64 = 7.0;

/// How high a lamp's lens is over its foot, and how far from its post.
const LENS: f64 = 4.05;
const ARM: f64 = 0.75;

pub(super) const MODELS: super::views::Models = &[("ground", ground), ("things", things)];

fn ground() -> Model {
    let mut model = Model::default();
    // Asphalt under a film of rain: water's IOR, and puddles as smooth as water's.
    let asphalt = Material {
        surface: Some("rain"),
        normals: Some(("asphalt", 1.0)),
        ior: 1.33,
        ..Material::new("Wet asphalt", [0.042, 0.043, 0.046], 1.0)
    };
    let long = NEAR - FAR;
    let road = Mesh::plate(dvec2(2.0 * ROAD, long)).texels(REPEATS, dvec2(0.13, 0.4));
    model.add(&asphalt, road.at(0.0, 0.0, (NEAR + FAR) / 2.0));
    let slabs = Material {
        colors: Some("stone"),
        ior: 1.33,
        ..Material::new("Wet slabs", srgb(0x77726a), 0.34)
    };
    let granite = Material {
        colors: Some("stone"),
        ior: 1.33,
        ..Material::new("Wet kerb", srgb(0x8b8a88), 0.28)
    };
    for side in [-1.0_f64, 1.0] {
        let (inner, outer) = (ROAD + 0.16, FRONT + 0.3);
        let (from, to) = if side > 0.0 {
            (inner, outer)
        } else {
            (-outer, -inner)
        };
        let paving = super::props::paving(
            [from, FAR],
            [to, NEAR],
            0.72,
            0.007,
            u64::from(side > 0.0) * 10 + 401,
        );
        model.add(&slabs, paving.at(0.0, KERB, 0.0));
        let under = Mesh::plate(dvec2(outer - inner, long));
        let mortar = Material::new("Wet mortar", [0.045, 0.043, 0.04], 0.5);
        model.add(
            &mortar,
            under.at((from + to) / 2.0, KERB - 0.007, (NEAR + FAR) / 2.0),
        );
        let count = long as i64;
        for stone in 0..count {
            let z = FAR + stone as f64 + 0.5;
            let part = dvec2(chance(stone, 1, 409), chance(stone, 2, 409));
            let shade = 0.8 + 0.2 * chance(stone, side as i64, 419);
            let kerb = Mesh::faces(
                dvec3(0.152, 0.3, 0.992),
                0.014,
                1,
                [side < 0.0, side > 0.0, true, false, false, false],
            )
            .texels(1.5, part);
            let kerb = kerb.tinted(DVec3::splat(shade));
            model.add(&granite, kerb.at(side * (ROAD + 0.08), KERB - 0.3, z));
        }
    }
    let iron = Material::metal("Wet iron", [0.3, 0.29, 0.28], 0.35);
    let cover = rounded(
        &[[0.3, -0.01, 0.0], [0.3, 0.006, 0.003], [0.0, 0.006, 0.0]],
        3,
    );
    model.add(&iron, Mesh::turned_from(&cover, 48).at(0.75, 0.0, 0.6));
    for spoke in 0..6 {
        let rib = Mesh::block(dvec3(0.5, 0.005, 0.022), 0.002, 1).at(0.0, 0.006, 0.0);
        model.add(
            &iron,
            rib.turned(30.0 * f64::from(spoke)).at(0.75, 0.0, 0.6),
        );
    }
    model
}

/// A house's front along X, facing +Z with its middle at the origin.
struct House {
    /// From side to side, in windows' bays of about 1.6 m.
    bays: usize,
    floors: usize,
    paint: &'static str,
    color: u32,
    /// The bay its door is in, or its shop window's first of two.
    door: usize,
    shop: bool,
    /// The bays by floor whose lights are on.
    lit: &'static [(usize, usize)],
}

const BAY: f64 = 1.65;
/// How high each floor stands over the pavement: the ground floor's is taller.
const FLOOR: f64 = 3.0;
const GROUND: f64 = 3.3;
const DEEP: f64 = 0.4;

fn front(house: &House, model: &mut Model) {
    let wide = house.bays as f64 * BAY + 0.3;
    let tall = GROUND + FLOOR * (house.floors - 1) as f64;
    let bay = |bay: usize| (bay as f64 + 0.5 - house.bays as f64 / 2.0) * BAY;
    let mut pieces: Vec<(&'static str, Mesh)> = Vec::new();
    // A floor at a time, so that each floor's openings go from left to right.
    let mut walls = Mesh::default();
    for floor in 0..house.floors {
        let high = if floor == 0 { GROUND } else { FLOOR };
        let foot = if floor == 0 {
            0.0
        } else {
            GROUND + FLOOR * (floor - 1) as f64
        };
        let mut openings = Vec::new();
        let mut at = 0;
        while at < house.bays {
            let shop = floor == 0 && house.shop && at == house.door;
            let opening = if shop {
                Opening {
                    x: bay(at) + BAY / 2.0,
                    width: 2.7,
                    sill: 0.55,
                    top: 2.55,
                    arched: false,
                }
            } else if floor == 0 && at == house.door + if house.shop { 2 } else { 0 } {
                Opening {
                    x: bay(at),
                    width: 1.0,
                    sill: 0.0,
                    top: 2.35,
                    arched: false,
                }
            } else {
                Opening {
                    x: bay(at),
                    width: 0.92,
                    sill: 0.95,
                    top: 2.4,
                    arched: false,
                }
            };
            openings.push(opening);
            let lit = house.lit.contains(&(at, floor));
            let place = |mesh: Mesh, z: f64| mesh.at(opening.x, foot + opening.sill, z);
            let (w, h) = (opening.width, opening.top - opening.sill);
            if shop {
                shop_window(&mut pieces, opening, foot);
            } else if opening.sill == 0.0 {
                pieces.push((
                    "Door paint",
                    place(strip([w, h, 0.05], [0.0; 3]), DEEP / 2.0 - 0.2),
                ));
                for x in [-0.22, 0.22] {
                    for (y, tall) in [(0.2, 0.75), (1.15, 0.95)] {
                        let panel = Mesh::block(dvec3(0.34, tall, 0.03), 0.01, 1);
                        pieces.push(("Door paint", place(panel.at(x, y, 0.0), DEEP / 2.0 - 0.172)));
                    }
                }
                let knob = Mesh::ball(0.03, 12).at(0.38, 1.05, 0.0);
                pieces.push(("Brass", place(knob, DEEP / 2.0 - 0.14)));
            } else {
                let set = DEEP / 2.0 - 0.16;
                for x in [-w / 2.0 + 0.03, 0.0, w / 2.0 - 0.03] {
                    pieces.push((
                        "Window paint",
                        place(strip([0.06, h, 0.06], [x, 0.0, 0.0]), set),
                    ));
                }
                for y in [0.0, h * 0.68, h - 0.06] {
                    pieces.push((
                        "Window paint",
                        place(strip([w, 0.055, 0.055], [0.0, y, 0.0]), set),
                    ));
                }
                let pane = if lit { "Lit blind" } else { "Dark window" };
                pieces.push((pane, place(strip([w, h, 0.01], [0.0; 3]), set - 0.02)));
                let sill = Mesh::block(dvec3(w + 0.16, 0.06, 0.2), 0.012, 1);
                pieces.push(("Sill", place(sill.at(0.0, -0.06, 0.0), DEEP / 2.0)));
            }
            at += if shop { 2 } else { 1 };
        }
        let part = wall(dvec3(wide, high, DEEP), &openings, 0.012);
        walls.add(part.at(0.0, foot, 0.0));
    }
    // A plinth, a band over the ground floor and a cornice.
    let band = |high: f64, out: f64, at: f64| {
        Mesh::block(dvec3(wide + 0.02, high, out + 0.1), 0.015, 1).at(
            0.0,
            at,
            DEEP / 2.0 + out / 2.0 - 0.05,
        )
    };
    if !house.shop {
        let split = bay(house.door);
        for (from, to) in [(-wide / 2.0, split - 0.5), (split + 0.5, wide / 2.0)] {
            let base = Mesh::block(dvec3(to - from, 0.5, 0.16), 0.012, 1);
            pieces.push(("Sill", base.at((from + to) / 2.0, 0.0, DEEP / 2.0 - 0.04)));
        }
    }
    pieces.push(("Sill", band(0.14, 0.05, GROUND - 0.14)));
    pieces.push(("Sill", band(0.12, 0.1, tall - 0.3)));
    pieces.push(("Sill", band(0.2, 0.24, tall - 0.18)));
    let walls_paint = Material {
        normals: Some(("plaster", 1.0)),
        ..paint(house.paint, house.color, 0.8)
    };
    model.add(&walls_paint, walls.texels(2.0, dvec2(0.0, 0.0)));
    for (of, mesh) in pieces {
        model.add(&finish(of), mesh);
    }
}

/// A box of `size` with sharp edges, its foot at `at`.
fn strip(size: [f64; 3], at: [f64; 3]) -> Mesh {
    Mesh::block(DVec3::from_array(size), 0.0, 1).at(at[0], at[1], at[2])
}

/// What a house's pieces are made of, by name.
fn finish(name: &'static str) -> Material {
    match name {
        "Door paint" => Material::new(name, srgb(0x274338), 0.3),
        "Shop paint" => Material::new(name, srgb(0x5c1f1c), 0.3),
        "Window paint" => paint(name, 0xcfcabd, 0.35),
        "Brass" => Material::metal(name, [0.78, 0.53, 0.22], 0.25),
        // A room behind drawn blinds, and the shop's lit back wall and ceiling.
        "Lit blind" => Material::glowing(name, [14.0, 8.6, 4.2]),
        "Shop light" => Material::glowing(name, [75.0, 58.0, 38.0]),
        "Dark window" => Material::new(name, [0.045, 0.047, 0.05], 0.06),
        "Shop floor" => paint(name, 0xb8a78c, 0.5),
        "Vase red" => Material::new(name, srgb(0xa5402c), 0.15),
        "Vase blue" => Material::new(name, srgb(0x27506e), 0.15),
        "Vase white" => Material::new(name, srgb(0xded7c8), 0.2),
        "Awning" => Material {
            double_sided: true,
            ..Material::new(name, srgb(0x7c2b26), 0.85)
        },
        _ => Material::new(name, srgb(0xa9a294), 0.75),
    }
}

/// The shop's window: a box behind it lit from its back, its goods, its frame and its awning.
fn shop_window(pieces: &mut Vec<(&'static str, Mesh)>, opening: Opening, foot: f64) {
    let (w, h) = (opening.width, opening.top - opening.sill);
    let place = |mesh: Mesh| mesh.at(opening.x, foot + opening.sill, DEEP / 2.0);
    let back = -1.0;
    pieces.push((
        "Shop light",
        place(bar([w + 0.5, h + 0.1, 0.02], [0.0, 0.0, back])),
    ));
    pieces.push((
        "Shop floor",
        place(bar(
            [w + 0.5, 0.04, 1.0 - 0.1],
            [0.0, -0.035, back / 2.0 - 0.05],
        )),
    ));
    pieces.push((
        "Shop floor",
        place(bar([w + 0.5, 0.04, 1.0], [0.0, h + 0.05, back / 2.0])),
    ));
    for side in [-1.0, 1.0] {
        pieces.push((
            "Shop floor",
            place(bar(
                [0.04, h + 0.1, 1.0],
                [side * (w / 2.0 + 0.24), 0.0, back / 2.0],
            )),
        ));
    }
    for x in [-w / 2.0 + 0.04, 0.0, w / 2.0 - 0.04] {
        pieces.push(("Shop paint", place(bar([0.07, h, 0.09], [x, 0.0, -0.1]))));
    }
    for (y, tall) in [(0.0, 0.09), (h - 0.42, 0.05), (h - 0.08, 0.08)] {
        pieces.push(("Shop paint", place(bar([w, tall, 0.09], [0.0, y, -0.1]))));
    }
    // Panels under the window, and the board over it.
    pieces.push((
        "Shop paint",
        place(bar([w + 0.4, 0.5, 0.05], [0.0, -0.54, 0.02])),
    ));
    for x in [-0.95, 0.0, 0.95] {
        pieces.push((
            "Shop paint",
            place(Mesh::block(dvec3(0.82, 0.34, 0.03), 0.01, 1).at(x, -0.46, 0.05)),
        ));
    }
    pieces.push((
        "Shop paint",
        place(bar([w + 0.6, 0.34, 0.08], [0.0, h + 0.1, 0.04])),
    ));
    // Pots and jars on two steps.
    let shapes: [&[[f64; 2]]; 3] = [
        &[
            [0.0, 0.0],
            [0.07, 0.0],
            [0.13, 0.12],
            [0.11, 0.24],
            [0.045, 0.33],
            [0.06, 0.38],
        ],
        &[
            [0.0, 0.0],
            [0.09, 0.0],
            [0.1, 0.02],
            [0.05, 0.2],
            [0.09, 0.42],
            [0.1, 0.5],
        ],
        &[
            [0.0, 0.0],
            [0.05, 0.0],
            [0.11, 0.06],
            [0.12, 0.13],
            [0.06, 0.2],
            [0.05, 0.23],
        ],
    ];
    pieces.push((
        "Shop floor",
        place(bar([w - 0.2, 0.22, 0.3], [0.0, 0.0, -0.75])),
    ));
    for goods in 0..11 {
        let row = goods % 2;
        let kind = (chance(goods, 3, 431) * 3.0) as usize;
        let name = ["Vase red", "Vase blue", "Vase white"][(chance(goods, 5, 433) * 3.0) as usize];
        let shape = super::mesh::curve(shapes[kind], 3);
        let size = 0.85 + 0.4 * chance(goods, 7, 439);
        let vase = Mesh::turned_from(&shape, 24);
        let vase = vase.placed(gg_engine::math::DAffine3::from_scale(DVec3::splat(size)));
        let x = -w / 2.0 + 0.25 + 0.22 * goods as f64;
        let (y, z) = if row == 0 {
            (0.22, -0.75)
        } else {
            (0.005, -0.42)
        };
        pieces.push((name, place(vase.at(x, y, z))));
    }
    // An awning that hangs out over the pavement, with a scalloped edge.
    let reach = 1.0;
    let cloth = Mesh::surface(24, 4, |u, v| {
        let x = (u - 0.5) * (w + 0.7);
        let sag = 0.02 * gg_engine::math::libm::sin(u * 60.0) * v * (1.0 - v);
        dvec3(
            x,
            h + 0.42 - 0.4 * v - 0.12 * v * (1.0 - v) + sag,
            0.07 + reach * (1.0 - v),
        )
    });
    let mut cloth = cloth;
    for vertex in &mut cloth.vertices {
        // Its rows run down from the wall.
        let v = vertex.uv.y;
        vertex.at.z = 0.07 + reach * v;
        vertex.normal.z = -vertex.normal.z;
        vertex.normal = -vertex.normal;
    }
    for triangle in &mut cloth.triangles {
        let [a, b, c] = triangle.map(|at| cloth.vertices[at as usize]);
        let face = (b.at - a.at).cross(c.at - a.at);
        if face.dot(a.normal + b.normal + c.normal) < 0.0 {
            triangle.swap(1, 2);
        }
    }
    pieces.push(("Awning", place(cloth)));
    let edge = Mesh::surface(96, 3, |u, v| {
        let x = (u - 0.5) * (w + 0.7);
        let round = gg_engine::math::libm::sin(u * std::f64::consts::PI * 11.0).abs();
        dvec3(
            x,
            h + 0.02 - (1.0 - v) * (0.13 + 0.05 * round),
            0.07 + reach + 0.002,
        )
    });
    pieces.push(("Awning", place(edge)));
}

/// The houses, which the scene's prefab places along the street, each facing +Z.
pub(super) fn houses() -> Vec<(&'static str, Model)> {
    let plain = |paint: &'static str, color: u32| House {
        bays: 3,
        floors: 3,
        paint,
        color,
        door: 0,
        shop: false,
        lit: &[],
    };
    let house = |house: House| {
        let mut model = Model::default();
        front(&house, &mut model);
        model
    };
    let shop = House {
        shop: true,
        lit: &[(1, 1)],
        ..plain("Ocher front", 0xb98b4e)
    };
    let gray = House {
        floors: 2,
        door: 2,
        lit: &[(0, 0)],
        ..plain("Gray front", 0x8a938f)
    };
    let red = House {
        bays: 4,
        door: 1,
        lit: &[(2, 1), (3, 1)],
        ..plain("Red front", 0x9a5140)
    };
    let white = House {
        lit: &[(1, 0)],
        ..plain("White front", 0xc9c0ab)
    };
    let green = House {
        lit: &[(2, 0), (2, 1)],
        ..plain("Green front", 0x6f7f68)
    };
    vec![
        ("house_shop", house(shop)),
        ("house_gray", house(gray)),
        ("house_red", house(red)),
        ("house_white", house(white)),
        ("house_green", house(green)),
    ]
}

/// A street lamp, its arm toward +X. The scene's prefab has its light 6 cm under its lens,
/// 5 cm in radius.
pub(super) fn lamp() -> Model {
    let mut model = Model::default();
    let iron = Material::new("Black iron", [0.045, 0.047, 0.05], 0.35);
    // The point light under the lens lights the street: at 1,200 cd/m² over a disc of 9 cm, the
    // lens itself gives 30 cd. The hood is dark inside, for the light so near it would make it a
    // second lamp that paths find only by chance.
    let lens = Material::glowing("Lamp lens", [1200.0, 900.0, 580.0]);
    let post = rounded(
        &[
            [0.0, 0.0, 0.0],
            [0.13, 0.0, 0.01],
            [0.13, 0.12, 0.02],
            [0.075, 0.22, 0.03],
            [0.07, 0.85, 0.02],
            [0.05, 0.95, 0.03],
            [0.036, LENS - 0.1, 0.02],
            [0.05, LENS + 0.05, 0.02],
            [0.0, LENS + 0.12, 0.0],
        ],
        4,
    );
    let hood = rounded(
        &[
            [0.19, 0.0, 0.0],
            [0.17, 0.06, 0.05],
            [0.07, 0.12, 0.04],
            [0.03, 0.2, 0.0],
        ],
        5,
    );
    let within: Vec<_> = hood
        .iter()
        .map(|(at, normal)| (*at - *normal * 0.003, *normal))
        .collect();
    model.add(&iron, Mesh::turned_from(&post, 28));
    let arm = path(
        &[
            dvec3(0.0, LENS - 0.25, 0.0),
            dvec3(0.22, LENS + 0.12, 0.0),
            dvec3(0.55, LENS + 0.24, 0.0),
            dvec3(ARM, LENS + 0.18, 0.0),
        ],
        6,
    );
    model.add(&iron, Mesh::tube(&arm, |_| 0.02, 12));
    let head = |mesh: Mesh| mesh.at(ARM, LENS - 0.02, 0.0);
    model.add(&iron, head(Mesh::turned_from(&hood, 40)));
    model.add(&iron, head(Mesh::turned_from(&within, 40).flipped()));
    let disc = [
        (dvec2(0.0, 0.0), DVec2::NEG_Y),
        (dvec2(0.09, 0.0), DVec2::NEG_Y),
    ];
    model.add(&lens, head(Mesh::turned_from(&disc, 32).at(0.0, 0.02, 0.0)));
    model
}

fn things() -> Model {
    let mut model = Model::default();
    let iron = Material::new("Black iron", [0.045, 0.047, 0.05], 0.35);
    let bollard = rounded(
        &[
            [0.0, 0.0, 0.0],
            [0.075, 0.0, 0.0],
            [0.07, 0.08, 0.01],
            [0.05, 0.14, 0.02],
            [0.045, 0.72, 0.01],
            [0.06, 0.76, 0.01],
            [0.06, 0.82, 0.02],
            [0.0, 0.88, 0.05],
        ],
        4,
    );
    for z in [2.2, 0.4, -3.3, -5.1] {
        model.add(
            &iron,
            Mesh::turned_from(&bollard, 24).at(-ROAD - 0.42, KERB, z),
        );
    }
    // A bench facing the shop.
    let wood = Material {
        colors: Some("oak"),
        ior: 1.33,
        ..Material::new("Wet oak", [0.55; 3], 0.25)
    };
    for (y, z, lean) in [
        (0.43, -0.16, 0.0),
        (0.43, 0.0, 0.0),
        (0.43, 0.16, 0.0),
        (0.6, 0.28, 78.0),
        (0.76, 0.32, 78.0),
    ] {
        let plank = Mesh::block(dvec3(1.6, 0.035, 0.13), 0.008, 1).texels(1.6, dvec2(y, z));
        let plank = plank.rotated(DVec3::X, -lean).at(0.0, y, z);
        model.add(&wood, plank.turned(-90.0).at(3.35, KERB, -0.4));
    }
    for x in [-0.6, 0.6] {
        let leg = path(
            &[
                dvec3(x, 0.0, -0.2),
                dvec3(x, 0.4, -0.18),
                dvec3(x, 0.41, 0.2),
                dvec3(x, 0.85, 0.36),
            ],
            5,
        );
        let back = path(
            &[dvec3(x, 0.0, 0.26), dvec3(x, 0.2, 0.2), dvec3(x, 0.41, 0.2)],
            4,
        );
        for of in [leg, back] {
            model.add(
                &iron,
                Mesh::tube(&of, |_| 0.016, 10)
                    .turned(-90.0)
                    .at(3.35, KERB, -0.4),
            );
        }
    }
    model
}
