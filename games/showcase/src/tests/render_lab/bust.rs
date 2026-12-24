//! A sculpted head and shoulders of skin, the sun on it from the side and behind.

use gg_engine::math::{DQuat, DVec3, dvec2, dvec3, libm};

use super::glb::{Material, Model, srgb};
use super::mesh::{Mesh, Opening, rounded};
use super::props::{bar, boards, oak_wood};
use super::sculpt::{ball, cut, ellipsoid, join, lines, rod, sculpted};
use super::window::{paint, shell};

pub(super) const MODELS: super::views::Models = &[("head", head), ("stand", stand)];

/// Where the middle of the head, between its ears, is over the floor.
const HEAD: DVec3 = dvec3(0.0, 1.52, 0.0);

/// Olive skin: its albedo, with the blood in it, its oily surface's roughness, and skin's IOR.
///
/// The engine has no subsurface scattering yet. Its numbers for this skin go here, as a glTF
/// extension's: light goes about 3.7, 1.4 and 0.7 mm through it in red, green and blue (Christensen
/// and Burley's), and the ears pass it red.
fn skin() -> Material {
    Material {
        ior: 1.4,
        ..Material::new("Skin", [0.50, 0.285, 0.195], 0.42)
    }
}

fn head() -> Model {
    let mut model = Model::default();
    // Fine over each ear whole, whose rim is 5 mm thick, and over the features between them.
    let ears = 0.0875;
    let grid = [
        fine(
            -0.27,
            0.27,
            &[
                (-ears, 0.0165),
                (-0.031, 0.015),
                (0.0, 0.012),
                (0.031, 0.015),
                (ears, 0.0165),
            ],
        ),
        fine(
            -0.335,
            0.145,
            &[(-0.094, 0.004), (-0.056, 0.010), (-0.001, 0.035)],
        ),
        fine(-0.16, 0.135, &[(-0.0135, 0.0215), (0.090, 0.012)]),
    ];
    let mesh = sculpted(&grid, far);
    model.add(&skin(), mesh.at(HEAD.x, HEAD.y, HEAD.z));
    model
}

/// Lines from `from` to `to`, 2.5 mm apart in each of `about`'s ranges, a middle and how far it
/// goes each way, and farther apart the farther off.
fn fine(from: f64, to: f64, about: &[(f64, f64)]) -> Vec<f64> {
    lines(from, to, about, 0.0025, 0.015)
}

/// How far a point is from the bust: Y up, facing +Z, its sides alike.
fn far(at: DVec3) -> f64 {
    // Both halves alike, and round where they meet: `soft` is how wide that is.
    let half = |soft: f64| dvec3((at.x * at.x + soft * soft).sqrt(), at.y, at.z);
    let skin = join(face(half(0.002)), ear(half(0.0)), 0.006);
    let skin = join(skin, neck(half(0.012)), 0.022);
    let skin = join(skin, chest(half(0.016)), 0.034);
    // Cut in a round, as busts are.
    let whole = ellipsoid(at, [0.0, -0.045, -0.02], [0.225, 0.252, 0.2]);
    -join(-skin, -whole, 0.016)
}

fn face(at: DVec3) -> f64 {
    let mut skin = ellipsoid(at, [0.0, 0.041, -0.014], [0.0745, 0.085, 0.094]);
    // The forehead, the face's mass under the brow, and the jaw to the chin.
    skin = join(
        skin,
        ellipsoid(at, [0.0, 0.052, 0.030], [0.058, 0.050, 0.055]),
        0.03,
    );
    skin = join(
        skin,
        ellipsoid(at, [0.0, -0.026, 0.026], [0.0625, 0.074, 0.060]),
        0.03,
    );
    skin = join(
        skin,
        rod(
            at,
            [0.050, -0.050, -0.006],
            [0.014, -0.096, 0.054],
            [0.017, 0.013],
        ),
        0.036,
    );
    skin = join(
        skin,
        ellipsoid(at, [0.0, -0.098, 0.068], [0.0165, 0.014, 0.0155]),
        0.03,
    );
    // Cheeks, cheekbones, the brow and the mound the lips lie on.
    skin = join(
        skin,
        ellipsoid(at, [0.036, -0.038, 0.050], [0.024, 0.030, 0.026]),
        0.03,
    );
    skin = join(
        skin,
        ellipsoid(at, [0.045, -0.008, 0.055], [0.019, 0.014, 0.018]),
        0.026,
    );
    skin = join(
        skin,
        rod(
            at,
            [0.0, 0.027, 0.0820],
            [0.045, 0.031, 0.062],
            [0.0085, 0.008],
        ),
        0.026,
    );
    skin = join(
        skin,
        ellipsoid(at, [0.0, -0.058, 0.068], [0.030, 0.024, 0.0225]),
        0.022,
    );
    // Sockets, then closed eyes in them.
    skin = cut(
        skin,
        ellipsoid(at, [0.031, 0.009, 0.101], [0.0195, 0.0125, 0.0185]),
        0.018,
    );
    let eye = at - dvec3(0.0315, 0.0065, 0.0672);
    skin = join(
        skin,
        ellipsoid(eye, [0.0; 3], [0.0178, 0.0140, 0.0152]),
        0.009,
    );
    // The lids meet in an arc that hangs low and fades out toward the eye's corners.
    let arc = eye.y + 0.0054 - 20.0 * eye.x * eye.x;
    let fades = 1.0 - (eye.x / 0.0190) * (eye.x / 0.0190);
    let past = (eye.x.abs() - 0.0165).max(0.0);
    let seam = groove(arc, eye.z - 0.0142 + 32.0 * eye.x * eye.x, past);
    skin = furrow(skin, seam, 0.0016, 0.004, fades);
    let fold = groove(
        eye.y - 0.0080 + 20.0 * eye.x * eye.x,
        eye.z - 0.0142 + 32.0 * eye.x * eye.x,
        past,
    );
    skin = furrow(skin, fold, 0.0002, 0.008, fades * fades);
    // The nose: its bridge, tip, wings and nostrils.
    let mut nose = rod(
        at,
        [0.0, 0.021, 0.0855],
        [0.0, -0.018, 0.1055],
        [0.0068, 0.0082],
    );
    // What's under it, so that no way is left through between it and the face.
    nose = join(
        nose,
        rod(
            at,
            [0.0, 0.016, 0.078],
            [0.0, -0.021, 0.091],
            [0.0085, 0.0115],
        ),
        0.006,
    );
    nose = join(
        nose,
        ellipsoid(at, [0.0, -0.0245, 0.1065], [0.0102, 0.0090, 0.0100]),
        0.009,
    );
    nose = join(
        nose,
        ellipsoid(at, [0.0108, -0.0282, 0.0965], [0.0060, 0.0064, 0.0095]),
        0.006,
    );
    skin = join(skin, nose, 0.0135);
    skin = cut(
        skin,
        ellipsoid(at, [0.0058, -0.0378, 0.1005], [0.0026, 0.0048, 0.0044]),
        0.003,
    );
    // Lips, the line between them, and the hollow under the nose.
    let upper = join(
        ellipsoid(at, [0.0055, -0.0526, 0.0890], [0.0105, 0.0050, 0.0066]),
        ellipsoid(at, [0.0140, -0.0558, 0.0840], [0.0095, 0.0036, 0.0056]),
        0.006,
    );
    skin = join(skin, upper, 0.0045);
    let lower = ellipsoid(at, [0.0, -0.0632, 0.0874], [0.0160, 0.0068, 0.0084]);
    skin = join(skin, lower, 0.006);
    let front = 0.0965 - 20.0 * at.x * at.x;
    // Highest a little to each side of its middle, and low and faint at its corners.
    let line = at.y + 0.0582 + 2.2 * at.x * (at.x - 0.009);
    let past = (at.x - 0.0225).max(0.0);
    let faint = 1.0 - (at.x / 0.027) * (at.x / 0.027);
    let mouth = groove(line, (at.z - front) * 0.5, past);
    skin = furrow(skin, mouth, 0.0018, 0.004, faint);
    let hollow = rod(
        at,
        [0.0, -0.0400, 0.0985],
        [0.0, -0.0480, 0.0975],
        [0.0014, 0.0020],
    );
    skin = cut(skin, hollow, 0.006);
    cut(
        skin,
        ellipsoid(at, [0.0, -0.0760, 0.0960], [0.0130, 0.0040, 0.0060]),
        0.012,
    )
}

/// `skin` with a furrow `deep` along the line `line` is how far off, its edges blended by `soft`. It
/// fades out as `there` goes from 1 to 0, so that it ends in no pit.
fn furrow(skin: f64, line: f64, deep: f64, soft: f64, there: f64) -> f64 {
    let there = there.max(0.0).sqrt();
    cut(skin, line - ((deep + soft) * there - soft), soft)
}

/// How far a point is from a line: `across` it one way and the other, and `past` its end.
fn groove(across: f64, other: f64, past: f64) -> f64 {
    dvec3(across, other, past).length()
}

/// An ear: a leaf that stands off the head, with its rim, its inner fold, its bowl and its lobe.
fn ear(at: DVec3) -> f64 {
    let turn = DQuat::from_rotation_y(-0.38)
        * DQuat::from_rotation_z(-0.12)
        * DQuat::from_rotation_x(-0.16);
    // X out from the head, Y up it and Z toward the face.
    let ear = turn.inverse() * (at - dvec3(0.0790, -0.002, -0.014));
    if ear.length() > 0.06 {
        return ear.length() - 0.04;
    }
    // Its outline is an egg's, narrower toward the lobe.
    let narrow = 1.0 + 7.0 * (ear.y - 0.006).min(0.0).abs();
    let flat = dvec2(ear.y / 1.62, ear.z * narrow).length();
    let mut leaf = dvec2((flat - 0.0165).max(0.0), ear.x).length() - 0.0027;
    let open = 0.0030 + 0.0012 * libm::cos(ear.y * 60.0);
    leaf = join(
        leaf,
        dvec2(flat - 0.0170, ear.x - open).length() - 0.0027,
        0.0030,
    );
    let inner = dvec2(ear.y / 1.45, (ear.z - 0.0015) * narrow).length();
    leaf = join(
        leaf,
        dvec2(inner - 0.0098, ear.x - 0.0022).length() - 0.0021,
        0.0032,
    );
    leaf = join(
        leaf,
        ellipsoid(ear, [0.0006, -0.0285, 0.0030], [0.0036, 0.0075, 0.0066]),
        0.006,
    );
    leaf = join(
        leaf,
        ellipsoid(ear, [0.0030, -0.0030, 0.0145], [0.0032, 0.0055, 0.0038]),
        0.004,
    );
    // The leaf's root, so that no slit is left behind it.
    join(
        leaf,
        rod(
            ear,
            [-0.006, 0.012, 0.008],
            [-0.006, -0.018, 0.008],
            [0.006, 0.005],
        ),
        0.006,
    )
}

fn neck(at: DVec3) -> f64 {
    let mut neck = rod(
        at,
        [0.0, -0.05, -0.028],
        [0.0, -0.2, -0.038],
        [0.051, 0.056],
    );
    // The two cords from behind the ears to the breastbone, and the throat.
    let cord = rod(
        at,
        [0.054, -0.050, -0.030],
        [0.013, -0.212, 0.020],
        [0.010, 0.0075],
    );
    neck = join(neck, cord, 0.026);
    join(
        neck,
        ellipsoid(at, [0.0, -0.135, 0.016], [0.0090, 0.0130, 0.0095]),
        0.03,
    )
}

fn chest(at: DVec3) -> f64 {
    let mut chest = ellipsoid(at, [0.0, -0.325, -0.030], [0.168, 0.118, 0.090]);
    let shoulder = rod(
        at,
        [0.02, -0.172, -0.052],
        [0.165, -0.262, -0.044],
        [0.034, 0.046],
    );
    chest = join(chest, shoulder, 0.05);
    let collarbone = rod(
        at,
        [0.016, -0.228, 0.034],
        [0.130, -0.224, -0.006],
        [0.0060, 0.0070],
    );
    chest = join(chest, collarbone, 0.022);
    cut(chest, ball(at, [0.0, -0.218, 0.052], 0.008), 0.022)
}

/// The turned foot the bust stands on.
fn stand() -> Model {
    let mut model = Model::default();
    let stone = Material::new("Black stone", [0.045, 0.045, 0.048], 0.22);
    let foot = rounded(
        &[
            [0.0, 0.0, 0.0],
            [0.095, 0.0, 0.003],
            [0.095, 0.022, 0.004],
            [0.05, 0.05, 0.03],
            [0.034, 0.09, 0.03],
            [0.046, 0.135, 0.02],
            [0.06, 0.15, 0.0],
        ],
        6,
    );
    model.add(
        &stone,
        Mesh::turned_from(&foot, 64).at(0.0, HEAD.y - 0.445, -0.02),
    );
    let limestone = Material {
        colors: Some("stone"),
        ..Material::new("Limestone", srgb(0xcdc1aa), 0.75)
    };
    let plinth = Mesh::block(dvec3(0.34, HEAD.y - 0.445, 0.34), 0.008, 3);
    let plinth = plinth.texels(1.2, dvec2(0.3, 0.1));
    model.add(&limestone, plinth.at(0.0, 0.0, -0.02));
    // A high room, whose tall window lets the sun in from behind the bust's left.
    let (left, right, far, near, tall) = (-2.4, 1.3, -1.9, 2.6, 3.9);
    let window = Opening {
        x: -0.95,
        width: 1.5,
        sill: 0.45,
        top: 3.62,
        arched: false,
    };
    let walls = Material {
        normals: Some(("plaster", 0.7)),
        ..paint("Dark plaster", 0x6d6a62, 0.88)
    };
    let sides: [Option<&[Opening]>; 4] = [Some(&[]), Some(&[]), Some(&[]), Some(&[window])];
    let thick = [0.2, 0.2, 0.2, 0.25];
    model.add(
        &walls,
        shell([left, far], [right, near], tall, thick, sides),
    );
    model.add(&oak_wood(), boards([left, far], [right, near], 0.16));
    let gaps = Material::new("Gaps", [0.045, 0.032, 0.022], 0.9);
    let under = Mesh::plate(dvec2(right - left + 0.2, near - far + 0.2));
    model.add(
        &gaps,
        under.at((left + right) / 2.0, -0.004, (near + far) / 2.0),
    );
    let gloss = paint("White gloss", 0xdcd8cc, 0.3);
    let high = window.top - window.sill;
    let mut frame = Mesh::default();
    for x in [-0.725, 0.725] {
        frame.add(bar([0.05, high, 0.06], [x, 0.0, 0.0]));
    }
    for y in [0.0, high - 0.05] {
        frame.add(bar([1.5, 0.05, 0.06], [0.0, y, 0.0]));
    }
    let at = (near + far) / 2.0 + window.x;
    model.add(&gloss, frame.turned(-90.0).at(right + 0.2, window.sill, at));
    let yard = Material::new("Yard", [0.22, 0.2, 0.17], 0.9);
    model.add(
        &yard,
        Mesh::plate(dvec2(40.0, 40.0)).at(right + 20.3, -0.3, at),
    );
    model
}
