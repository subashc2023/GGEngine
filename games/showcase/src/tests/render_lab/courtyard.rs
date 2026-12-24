//! A courtyard of colored plaster with an arcade, in the sun.

use gg_engine::math::{dvec2, dvec3};

use super::glb::{Material, Model, srgb};
use super::mesh::{Mesh, Opening, rounded, wall};
use super::props::{bar, oak_wood, paving, terracotta};

/// How far the walls go on under the ground, so that no light comes in at their feet.
const UNDER: f64 = 0.1;
/// Half the court's width and its length, its walls' height and thickness, and how deep the
/// arcade behind its far wall is.
const HALF: f64 = 3.5;
const FAR: f64 = -4.0;
const NEAR: f64 = 4.0;
const TALL: f64 = 4.8;
const THICK: f64 = 0.45;
const DEEP: f64 = 2.3;

fn plaster(name: &'static str, color: u32) -> Material {
    Material {
        normals: Some(("plaster", 1.0)),
        ..Material::new(name, srgb(color), 0.88)
    }
}

pub(super) const MODELS: super::views::Models = &[("walls", walls), ("things", things)];

fn walls() -> Model {
    let mut model = Model::default();
    let red = plaster("Red plaster", 0xb8573a);
    let blue = plaster("Blue plaster", 0x3f6f93);
    let white = plaster("White plaster", 0xe2d6c0);
    let ocher = plaster("Ocher plaster", 0xd29a4a);
    let plain = dvec2(0.0, 0.0);
    let long = NEAR - FAR;
    // The sides run on along the arcade.
    let side = |openings: &[Opening]| {
        wall(
            dvec3(long + DEEP + THICK, TALL + UNDER, THICK),
            openings,
            0.012,
        )
        .texels(2.0, plain)
    };
    let middle = (NEAR + FAR - DEEP - THICK) / 2.0;
    let window = Opening {
        x: -1.0,
        width: 0.9,
        sill: 2.75 + UNDER,
        top: 3.85 + UNDER,
        arched: false,
    };
    model.add(
        &red,
        side(&[window])
            .turned(90.0)
            .at(-HALF - THICK / 2.0, -UNDER, middle),
    );
    model.add(
        &blue,
        side(&[])
            .turned(-90.0)
            .at(HALF + THICK / 2.0, -UNDER, middle),
    );
    // The arcade's wall: three arches on two piers.
    let arch = |x: f64| Opening {
        x,
        width: 1.75,
        sill: 0.0,
        top: 2.05 + UNDER,
        arched: true,
    };
    let arcade = wall(
        dvec3(2.0 * HALF, TALL + UNDER, THICK),
        &[arch(-2.25), arch(0.0), arch(2.25)],
        0.02,
    );
    model.add(
        &white,
        arcade.texels(2.0, plain).at(0.0, -UNDER, FAR - THICK / 2.0),
    );
    let back = FAR - THICK - DEEP;
    let door = Opening {
        x: 0.55,
        width: 1.0,
        sill: 0.0,
        top: 2.1 + UNDER,
        arched: false,
    };
    let inner = wall(dvec3(2.0 * HALF, 3.3 + UNDER, 0.3), &[door], 0.01).texels(2.0, plain);
    model.add(&ocher, inner.at(0.0, -UNDER, back - 0.15));
    // The arcade's flat roof, white below, on beams.
    let roof = Mesh::block(dvec3(2.0 * HALF, 0.2, DEEP + 0.3), 0.01, 1);
    model.add(
        &white,
        roof.texels(2.0, plain).at(0.0, 3.3, back + DEEP / 2.0),
    );
    let wood = oak_wood();
    for beam in 0..7 {
        let x = -3.0 + f64::from(beam);
        let beam = Mesh::block(dvec3(0.12, 0.16, DEEP), 0.008, 1);
        model.add(
            &wood,
            beam.texels(1.6, plain).at(x, 3.3 - 0.16, back + DEEP / 2.0),
        );
    }
    model.add(
        &white,
        wall(dvec3(2.0 * HALF, TALL + UNDER, THICK), &[], 0.01)
            .texels(2.0, plain)
            .turned(180.0)
            .at(0.0, -UNDER, NEAR + THICK / 2.0),
    );
    // Clay copings over the walls, and the window's and door's joinery.
    let clay = terracotta();
    let coping = |length: f64| Mesh::block(dvec3(length, 0.07, THICK + 0.12), 0.02, 1);
    for x in [-HALF - THICK / 2.0, HALF + THICK / 2.0] {
        model.add(
            &clay,
            coping(long + DEEP + THICK).turned(90.0).at(x, TALL, middle),
        );
    }
    for z in [FAR - THICK / 2.0, NEAR + THICK / 2.0] {
        model.add(&clay, coping(2.0 * HALF).at(0.0, TALL, z));
    }
    let green = Material::new("Green paint", srgb(0x2f5a4c), 0.45);
    let mut shutter = Mesh::default();
    for slat in 0..15 {
        let y = 0.06 + 0.068 * f64::from(slat);
        let slat =
            Mesh::block(dvec3(0.36, 0.011, 0.055), 0.0, 1).rotated(gg_engine::math::DVec3::X, 38.0);
        shutter.add(slat.at(0.0, y, 0.0));
    }
    for x in [-0.2, 0.2] {
        shutter.add(bar([0.05, 1.08, 0.04], [x, 0.0, 0.0]));
    }
    for y in [0.0, 1.04] {
        shutter.add(bar([0.4, 0.05, 0.04], [0.0, y, 0.0]));
    }
    // One shutter lies open on the wall, and the other stands half shut.
    let at = middle + 1.0;
    model.add(
        &green,
        shutter
            .clone()
            .turned(90.0)
            .at(-HALF + 0.03, 2.76, at + 0.7),
    );
    model.add(
        &green,
        shutter.turned(38.0).at(-HALF + 0.02, 2.76, at - 0.64),
    );
    for plank in 0..6 {
        let x = 0.55 - 0.415 + 0.166 * f64::from(plank);
        let part = dvec2(0.13 * f64::from(plank), 0.31 * f64::from(plank));
        let plank = Mesh::block(dvec3(0.163, 2.08, 0.05), 0.004, 1).texels(1.6, part);
        model.add(&wood, plank.at(x, 0.0, back - 0.2));
    }
    // What's behind the door, so that no light comes round it.
    model.add(&wood, bar([1.2, 2.4, 0.03], [0.55, -0.1, back - 0.3]));
    let slabs = Material {
        colors: Some("stone"),
        ..Material::new("Paving", srgb(0xc0ac90), 0.7)
    };
    model.add(
        &slabs,
        paving([-HALF, back], [HALF, NEAR], 0.58, 0.008, 211),
    );
    let mortar = Material::new("Mortar", srgb(0x8a7b68), 0.95);
    let under = Mesh::plate(dvec2(2.0 * HALF + 0.4, NEAR - back + 0.4));
    model.add(&mortar, under.at(0.0, -0.006, (NEAR + back) / 2.0));
    model
}

fn things() -> Model {
    let mut model = Model::default();
    let limestone = Material {
        colors: Some("stone"),
        ..Material::new("Limestone", srgb(0xd0c4ae), 0.75)
    };
    // A round basin with a rim to sit on, and still water in it.
    let basin = rounded(
        &[
            [0.72, 0.0, 0.0],
            [0.72, 0.34, 0.03],
            [0.80, 0.37, 0.02],
            [0.80, 0.45, 0.02],
            [0.58, 0.45, 0.02],
            [0.56, 0.1, 0.0],
        ],
        4,
    );
    let place = [-0.55, 0.0, -1.0];
    let basin = Mesh::turned_from(&basin, 64).texels(1.5, dvec2(0.0, 0.0));
    model.add(&limestone, basin.at(place[0], place[1], place[2]));
    let water = Material {
        ior: 1.33,
        ..Material::new("Water", [0.035, 0.06, 0.055], 0.03)
    };
    let pool = Mesh::turned_from(
        &[
            (dvec2(0.6, 0.0), dvec2(0.0, 1.0)),
            (dvec2(0.0, 0.0), dvec2(0.0, 1.0)),
        ],
        72,
    );
    model.add(&water, pool.at(place[0], 0.37, place[2]));
    // A bench along the red wall.
    let wood = oak_wood();
    let seat = Mesh::block(dvec3(1.7, 0.07, 0.42), 0.012, 3).texels(1.6, dvec2(0.2, 0.4));
    model.add(&wood, seat.turned(90.0).at(-3.15, 0.4, 0.55));
    for z in [-0.05, 1.15] {
        let foot = Mesh::block(dvec3(0.36, 0.4, 0.2), 0.012, 3).texels(1.5, dvec2(z, 0.0));
        model.add(&limestone, foot.at(-3.15, 0.0, z));
    }
    model
}
