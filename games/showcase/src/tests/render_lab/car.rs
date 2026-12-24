//! A car of no one's make, in metallic paint under clear coat, on asphalt.

use gg_engine::math::{DVec2, DVec3, dvec2, dvec3, libm};

use super::glb::{Material, Model};
use super::mesh::{Mesh, path, rounded};
use super::sculpt::{along, ellipsoid, join, lines, refined, rod, sculpted, split, sunk};
use super::texture::smoothstep;

pub(super) const MODELS: super::views::Models = &[("ground", ground), ("body", body)];

/// The wheels: how far each axle is from the middle, their radius and their width. The scene's
/// prefab places them, their faces 0.83 m out.
const AXLES: [f64; 2] = [1.29, -1.3];
const TYRE: f64 = 0.325;
const WIDE: f64 = 0.215;

/// The body's lines, seen from its side with its nose toward +X: its underside, its shoulder and
/// its roof, each a height over X.
const UNDER: [[f64; 2]; 7] = [
    [-2.12, 0.42],
    [-1.98, 0.27],
    [-1.6, 0.21],
    [0.0, 0.19],
    [1.6, 0.2],
    [1.98, 0.25],
    [2.1, 0.38],
];
const SHOULDER: [[f64; 2]; 9] = [
    [-2.13, 0.72],
    [-1.95, 0.905],
    [-1.4, 0.955],
    [-0.6, 0.93],
    [0.5, 0.895],
    [1.1, 0.86],
    [1.6, 0.79],
    [1.95, 0.675],
    [2.12, 0.53],
];
const ROOF: [[f64; 2]; 10] = [
    [-2.05, 0.70],
    [-1.75, 0.93],
    [-1.3, 1.135],
    [-0.8, 1.285],
    [-0.25, 1.335],
    [0.15, 1.285],
    [0.55, 1.10],
    [0.92, 0.885],
    [1.2, 0.74],
    [1.5, 0.55],
];
/// How far the body reaches out at its widest, over X.
const OUT: [[f64; 2]; 9] = [
    [-2.14, 0.55],
    [-2.0, 0.76],
    [-1.6, 0.875],
    [-1.0, 0.895],
    [0.0, 0.88],
    [1.0, 0.885],
    [1.5, 0.86],
    [1.95, 0.70],
    [2.12, 0.46],
];

/// The larger of two distances, its corner rounded by `soft`: how far a point is from what's in both.
fn within(a: f64, b: f64, soft: f64) -> f64 {
    -join(-a, -b, soft)
}

/// How far a point is from the shell, its paint and its glass alike. X is toward the nose, Y up and
/// Z out to the side, which is the same on both sides.
fn shell(at: DVec3) -> f64 {
    let z = (at.z * at.z + 0.0004).sqrt();
    let x = at.x;
    let (low, high, out) = (along(&UNDER, x), along(&SHOULDER, x), along(&OUT, x));
    // The lower body: a section round at its corners, wide at a line two thirds up, that leans in
    // toward its foot and its shoulder.
    let middle = (low + high) / 2.0;
    let half = (high - low) / 2.0;
    let up = (at.y - middle) / half;
    let lean = 0.055 * (up - 0.25) * (up - 0.25);
    let line = (at.y - (0.665 + 0.03 * x)) / 0.05;
    let crease = 0.012 / (1.0 + line * line * (1.0 + line * line));
    let wide = out - lean + crease;
    let mut body = section(z / wide, up) * wide.min(half) * 0.9;
    // Its ends are rounded over too.
    let nose = x - (2.095 - 0.17 * z * z - 0.42 * (at.y - 0.47) * (at.y - 0.47));
    let tail = -x - (2.105 - 0.13 * z * z - 0.22 * (at.y - 0.62) * (at.y - 0.62));
    body = within(body, nose, 0.16);
    body = within(body, tail, 0.12);
    // The cabin: narrower toward its roof.
    let roof = along(&ROOF, x);
    let height = (at.y - 0.55) / (roof - 0.55).max(0.05);
    let ends = (x + 0.35) / 1.5;
    let narrow = 0.80 - 0.225 * smoothstep(0.82, 1.34, at.y) - 0.10 * (ends * ends).min(1.2);
    let mut cabin = section(z / narrow.max(0.2), height) * 0.42;
    cabin = within(cabin, x - 1.32, 0.05);
    cabin = within(cabin, -x - 1.98, 0.05);
    // Its section is as deep as it's high, so its foot fades out inside the body.
    cabin = within(cabin, 0.48 - at.y, 0.3);
    let mut car = join(body, cabin, 0.055);
    // Bulges over the wheels.
    let round = |axle: f64| {
        let off = dvec2((x - axle).abs(), at.y - TYRE);
        if off.y > 0.0 {
            off.length()
        } else {
            0.36 + dvec2(off.x - 0.36, off.y).length()
        }
    };
    for axle in AXLES {
        let bulge = dvec2(round(axle) - 0.36, (z - 0.80) * 1.6).length() - 0.055;
        car = join(car, bulge, 0.13);
    }
    car
}

/// How far a point is from a door's mirror and its arm, on both sides alike.
fn mirror(at: DVec3) -> f64 {
    let at = dvec3(at.x, at.y, at.z.abs());
    let arm = rod(at, [0.53, 0.915, 0.72], [0.52, 0.985, 0.88], [0.030, 0.022]);
    let shell = ellipsoid(at, [0.53, 1.0, 0.92], [0.075, 0.062, 0.105]);
    // Flat behind, where its glass is.
    join(arm, within(shell, 0.49 - at.x, 0.012), 0.03)
}

/// How wide a wheel's arch is from its axle.
const ARCH: f64 = 0.368;

/// Below 0 within the wheels' arches.
fn arches(at: DVec3) -> f64 {
    let off = |axle: f64| dvec2(at.x - axle, at.y - TYRE).length() - ARCH;
    off(AXLES[0]).min(off(AXLES[1])).max(0.50 - at.z.abs())
}

/// Below 0 within a section that is a superellipse of power 4, which is 1 across each way.
fn section(x: f64, y: f64) -> f64 {
    let (x, y) = (x * x, y * y);
    (x * x + y * y).sqrt().sqrt() - 1.0
}

/// Below 0 on the shell's windows, and more so farther from their edges: of the screens, and of the
/// sides.
fn windows(at: DVec3) -> f64 {
    let (x, y, z) = (at.x, at.y, at.z.abs());
    let roof = along(&ROOF, x);
    let sill = along(&SHOULDER, x) + 0.045;
    let sloped = |from: [f64; 2], slope: [f64; 2]| {
        dvec2(x - from[0], y - from[1]).dot(dvec2(slope[0], slope[1]).normalize())
    };
    // The side: over its sill, under the roof's rail, before the rear pillar and behind the front.
    let side = (sill - y)
        .max(y - (roof - 0.06))
        .max(sloped([-1.42, 0.98], [-0.72, 0.62]))
        .max(sloped([0.60, 0.98], [0.86, 0.72]));
    let side = -join(-side, z - 0.36, 0.02);
    // The front screen narrows to its top, and the rear one more.
    let front = (z - (0.665 - 0.42 * (y - 0.9))).max(x - 0.90).max(0.27 - x);
    let rear = (z - (0.60 - 0.5 * (y - 0.9))).max(x + 1.08).max(-1.74 - x);
    let over = 0.90 - y;
    side.min(front.max(over)).min(rear.max(over))
}

/// Below 0 within a rounded box about `middle`, seen along X or Z, of half sizes `half`.
fn patch(at: DVec2, middle: [f64; 2], half: [f64; 2], round: f64) -> f64 {
    let off = (at - dvec2(middle[0], middle[1])).abs() - (dvec2(half[0], half[1]) - round);
    off.max(DVec2::ZERO).length() + off.max_element().min(0.0) - round
}

/// The lines where the doors, the bonnet and the boot part from the body: 0 on each, and below it
/// on the side it closes.
const SEAMS: [fn(DVec3) -> f64; 3] = [
    |at| patch(dvec2(at.x, at.y), [0.10, 0.74], [0.55, 0.42], 0.09),
    |at| {
        // From the front screen's foot to over the nose, in between the lamps. It's the top alone:
        // the underside lies within the same outline.
        let side = at.z.abs() - (0.63 - 0.21 * smoothstep(1.15, 1.9, at.x));
        let ahead = at.x - (1.955 - 0.17 * at.z * at.z);
        within(within(side, ahead, 0.12), 0.85 - at.x, 0.12).max(0.5 - at.y)
    },
    |at| {
        // Over the tail, down to between its lamps.
        let boot = within(at.z.abs() - 0.60, at.x + 1.78, 0.12);
        within(boot, 0.67 - at.y, 0.06)
    },
];

/// Below 0 within the headlamps, which lie flush in the nose.
fn headlamps(at: DVec3) -> f64 {
    let lamp = patch(dvec2(at.z.abs(), at.y), [0.60, 0.615], [0.15, 0.052], 0.045);
    lamp.max(1.5 - at.x)
}

/// Below 0 within the tail's lamps.
fn tail_lamps(at: DVec3) -> f64 {
    let lamp = patch(dvec2(at.z.abs(), at.y), [0.62, 0.745], [0.2, 0.045], 0.04);
    lamp.max(at.x + 1.6)
}

/// Below 0 within the intake under the nose, and on the black sills all round.
fn plastic(at: DVec3) -> f64 {
    let intake = patch(dvec2(at.z, at.y), [0.0, 0.36], [0.56, 0.062], 0.05).max(1.6 - at.x);
    intake.min(at.y - 0.262)
}

/// Metallic paint: a base of flakes in blue lacquer, which reflects as a rough metal does, under a
/// smooth clear coat.
fn lacquer() -> Material {
    Material {
        metallic: 0.85,
        coat: Some((1.0, 0.03)),
        ..Material::new("Car paint", [0.055, 0.16, 0.30], 0.38)
    }
}

fn body() -> Model {
    let mut model = Model::default();
    let grid = [
        lines(-2.2, 2.2, &[(1.95, 0.2), (-1.95, 0.2)], 0.04, 0.066),
        lines(0.1, 1.42, &[(0.7, 0.2)], 0.032, 0.046),
        lines(-1.08, 1.08, &[(0.83, 0.14), (-0.83, 0.14)], 0.028, 0.075),
    ];
    // Finer where the body's lines bend across it.
    let [doors, bonnet, boot] = SEAMS;
    let bends = [
        windows, headlamps, tail_lamps, plastic, arches, doors, bonnet, boot,
    ];
    let mut whole = sculpted(&grid, shell);
    for _ in 0..2 {
        whole = refined(&whole, shell, &bends, 0.002);
    }
    let [_, whole] = split(&whole, arches);
    let black = Material::new("Black trim", [0.045; 3], 0.5);
    let [glass, rest] = split(&whole, windows);
    // A pillar 44 mm wide parts each side's two panes.
    let [behind, ahead] = split(&glass, |at| at.x + 0.398);
    let [pillar, behind] = split(&behind, |at| -0.442 - at.x);
    model.add(&black, pillar);
    let glass = Mesh::of([behind, ahead]);
    model.add(
        &Material::new("Dark glass", [0.045, 0.047, 0.05], 0.03),
        glass,
    );
    // A rubber seal 11 mm wide round each window.
    let [seal, rest] = split(&rest, |at| windows(at) - 0.011);
    model.add(&black, seal);
    // Lamps, under clear covers.
    let [lamp, rest] = split(&rest, headlamps);
    model.add(&Material::metal("Lamp", [0.34, 0.35, 0.37], 0.16), lamp);
    let [lamp, rest] = split(&rest, tail_lamps);
    model.add(&Material::new("Red lamp", [0.42, 0.014, 0.012], 0.05), lamp);
    let [plastic, rest] = split(&rest, plastic);
    model.add(&black, plastic);
    // Each seam is a gap 5 mm wide inside its line, and deep, so that it's dark.
    let gap = Material::new("Panel gaps", [0.04; 3], 0.9);
    let mut paint = rest;
    for seam in SEAMS {
        let [within, around] = split(&paint, seam);
        let [dark, panel] = split(&within, |at| -seam(at) - 0.005);
        model.add(&gap, sunk(&dark, 0.012));
        paint = Mesh::of([panel, around]);
    }
    model.add(&lacquer(), paint);
    let lining = Material::new("Arch lining", [0.045; 3], 0.9);
    let back = Mesh::turned_from(&rounded(&[[ARCH, 0.0, 0.0], [0.0, 0.0, 0.0]], 1), 40);
    for axle in AXLES {
        for side in [-1.0, 1.0] {
            // The arch's edge at a turn about the axle, up from ahead of it: where the shell is
            // there, from outside it.
            let edge = |degrees: f64| {
                let turn = degrees * std::f64::consts::PI / 180.0;
                let (x, y) = (axle + ARCH * libm::cos(turn), TYRE + ARCH * libm::sin(turn));
                let (mut out, mut within) = (1.1, 0.5);
                for _ in 0..30 {
                    let z = (out + within) / 2.0;
                    if shell(dvec3(x, y, z)) > 0.0 {
                        out = z;
                    } else {
                        within = z;
                    }
                }
                dvec3(x, y, side * within)
            };
            // The body's edge is folded round it, and black plastic lines it to a wall behind.
            let lip = (0..=40).map(|step| edge(-8.0 + 4.9 * f64::from(step)));
            let lip: Vec<DVec3> = lip.map(|at| at - DVec3::Z * (side * 0.005)).collect();
            model.add(&lacquer(), Mesh::tube(&lip, |_| 0.008, 8));
            let line: Vec<DVec3> = (0..=40)
                .map(|step| edge(90.0 + side * (5.05 * f64::from(step) - 101.0)))
                .collect();
            let round = Mesh::surface(40, 1, |u, v| {
                let at = (u * 40.0).clamp(0.0, 40.0);
                let from = (at as usize).min(39);
                let on = line[from].lerp(line[from + 1], at - from as f64);
                dvec3(on.x, on.y, on.z + (side * 0.5 - on.z) * v)
            });
            model.add(&lining, round);
            let wall = back.clone().rotated(DVec3::X, 90.0 * side);
            let [wall, _] = split(&wall, |at| -0.12 - at.y);
            model.add(&lining, wall.at(axle, TYRE, side * 0.5));
        }
    }
    // The mirrors, whose arms are black.
    let steps = |from: f64, to: f64| lines(from, to, &[], 0.011, 0.011);
    for z in [steps(0.67, 1.04), steps(-1.04, -0.67)] {
        let mirror = sculpted(&[steps(0.45, 0.63), steps(0.87, 1.08), z], mirror);
        let [arm, shell] = split(&mirror, |at| at.z.abs() - 0.83);
        model.add(&black, arm);
        model.add(&lacquer(), shell);
    }
    // Skirts along the sills.
    for side in [-1.0, 1.0] {
        let skirt = Mesh::block(dvec3(1.78, 0.115, 0.17), 0.035, 3);
        model.add(&black, skirt.at(-0.005, 0.155, side * 0.752));
    }
    let handle = Mesh::tube(
        &path(
            &[
                dvec3(-0.09, 0.0, 0.0),
                dvec3(0.0, 0.0, 0.012),
                dvec3(0.09, 0.0, 0.0),
            ],
            4,
        ),
        |_| 0.0105,
        10,
    );
    for side in [-1.0, 1.0] {
        let handle = handle.clone().turned(if side > 0.0 { 0.0 } else { 180.0 });
        model.add(&lacquer(), handle.at(-0.30, 0.80, side * 0.893));
    }
    model
}

/// A wheel, its axle's outer end at the origin, its face toward +Z.
pub(super) fn wheel() -> Model {
    let mut model = Model::default();
    let rubber = Material::new("Rubber", [0.045; 3], 0.75);
    let alloy = Material::metal("Alloy", [0.80, 0.80, 0.79], 0.22);
    let steel = Material::metal("Brake disc", [0.56, 0.555, 0.54], 0.35);
    // Turned about the axle, which is Y until it's laid along Z.
    let tyre = rounded(
        &[
            [0.225, 0.0, 0.0],
            [0.235, -0.004, 0.004],
            [0.262, -0.012, 0.02],
            [0.308, 0.004, 0.022],
            [TYRE, 0.026, 0.02],
            [TYRE, WIDE - 0.026, 0.02],
            [0.308, WIDE - 0.004, 0.022],
            [0.262, WIDE + 0.012, 0.02],
            [0.235, WIDE + 0.004, 0.004],
            [0.225, WIDE, 0.0],
        ],
        3,
    );
    let rim = rounded(
        &[
            [0.19, WIDE * 0.35, 0.0],
            [0.205, WIDE - 0.02, 0.006],
            [0.228, WIDE - 0.012, 0.006],
            [0.232, WIDE + 0.003, 0.003],
            [0.226, WIDE + 0.004, 0.0],
        ],
        4,
    );
    // The rim's barrel faces the axle.
    let rim: Vec<_> = rim
        .iter()
        .rev()
        .map(|(at, normal)| (*at, -*normal))
        .collect();
    let mut wheel = Mesh::turned_from(&rim, 48);
    let hub = rounded(
        &[
            [0.062, WIDE - 0.075, 0.0],
            [0.058, WIDE - 0.038, 0.01],
            [0.03, WIDE - 0.028, 0.006],
            [0.0, WIDE - 0.026, 0.0],
        ],
        4,
    );
    wheel.add(Mesh::turned_from(&hub, 28));
    for spoke in 0..5 {
        for side in [-1.0, 1.0] {
            let turn = std::f64::consts::TAU / 5.0 * f64::from(spoke);
            let at = |reach: f64, off: f64, y: f64| {
                let turn = turn + side * off;
                dvec3(reach * libm::sin(turn), y, reach * libm::cos(turn))
            };
            let line = path(
                &[
                    at(0.04, 0.32, WIDE - 0.045),
                    at(0.12, 0.15, WIDE - 0.036),
                    at(0.212, 0.13, WIDE - 0.026),
                ],
                4,
            );
            wheel.add(Mesh::tube(&line, |at| 0.0165 - 0.0005 * at as f64, 9));
        }
    }
    let disc = rounded(
        &[[0.15, 0.09, 0.0], [0.15, 0.112, 0.003], [0.05, 0.112, 0.0]],
        2,
    );
    let disc = Mesh::turned_from(&disc, 48);
    let tyre = Mesh::turned_from(&tyre, 56);
    for (of, mesh) in [(&rubber, tyre), (&alloy, wheel), (&steel, disc)] {
        model.add(of, mesh.at(0.0, -WIDE, 0.0).rotated(DVec3::X, 90.0));
    }
    model
}

fn ground() -> Model {
    let mut model = Model::default();
    let asphalt = Material {
        normals: Some(("grit", 1.0)),
        ..Material::new("Asphalt", [0.075, 0.074, 0.072], 0.85)
    };
    let road = Mesh::plate(dvec2(160.0, 160.0)).texels(1.6, dvec2(0.0, 0.0));
    model.add(&asphalt, road);
    // A parking bay's lines, a wall along the bays' heads and a shed past it.
    let white = super::window::paint("Road paint", 0xc9c6bc, 0.7);
    for x in [-2.9, 2.9, 8.7, -8.7] {
        model.add(&white, Mesh::plate(dvec2(0.1, 5.4)).at(x, 0.0015, -0.2));
    }
    let concrete = Material {
        colors: Some("stone"),
        ..super::window::paint("Concrete", 0xb7b3a9, 0.85)
    };
    for panel in 0..14 {
        let x = 3.0 * (f64::from(panel) - 8.5);
        let part = dvec2(0.31 * f64::from(panel), 0.17 * f64::from(panel));
        let panel = Mesh::block(dvec3(2.985, 2.1, 0.18), 0.012, 1).texels(3.0, part);
        model.add(&concrete, panel.at(x, 0.0, -5.6));
    }
    let brick = super::window::paint("Shed wall", 0x8a4b38, 0.85);
    model.add(
        &brick,
        Mesh::block(dvec3(20.0, 5.2, 9.0), 0.02, 1).at(-16.0, 0.0, -16.0),
    );
    let tin = Material::new("Shed roof", [0.2, 0.21, 0.22], 0.5);
    model.add(
        &tin,
        Mesh::block(dvec3(20.8, 0.3, 9.8), 0.03, 1).at(-16.0, 5.2, -16.0),
    );
    model
}
