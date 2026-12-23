use std::collections::HashMap;
use std::sync::Arc;

use gg_core::math::{Quat, Vec2, Vec3, Vec4};

use super::*;

fn solid(shape: Shape) -> Part {
    Part::Solid { shape, step: None }
}

fn built(shape: &Shape, step: f32) -> Built {
    let model = Model {
        parts: vec![solid(shape.clone())],
        step: Some(step),
        ..Model::default()
    };
    model.build(Fineness::Usual).expect("a model")
}

/// The volume `built` holds, by the divergence theorem, which only a closed surface wound outward
/// gives.
fn volume(built: &Built) -> f32 {
    let mut volume = 0.0;
    for mesh in &built.meshes {
        for corners in mesh.indices.as_chunks::<3>().0 {
            let [a, b, c] = [0, 1, 2].map(|i| mesh.positions[corners[i] as usize]);
            volume += a.dot(b.cross(c)) / 6.0;
        }
    }
    volume
}

/// How many sides of triangles, told by their ends' places, aren't shared by a triangle going the
/// other way.
fn open_sides(built: &Built) -> usize {
    let mut sides: HashMap<[[u32; 3]; 2], i32> = HashMap::new();
    for mesh in &built.meshes {
        let at = |index: u32| mesh.positions[index as usize].to_array().map(f32::to_bits);
        for corners in mesh.indices.as_chunks::<3>().0 {
            for (a, b) in [(0, 1), (1, 2), (2, 0)] {
                let (a, b) = (at(corners[a]), at(corners[b]));
                *sides.entry([a.min(b), a.max(b)]).or_default() += if a < b { 1 } else { -1 };
            }
        }
    }
    sides.values().filter(|&&count| count != 0).count()
}

#[test]
fn surfaces_are_closed_and_hold_their_volume() {
    let ball = Shape::sphere(Vec3::new(0.1, 0.2, 0.3), 0.5, 1);
    let brick = Shape::block(Vec3::ZERO, Vec3::new(1.0, 0.6, 0.4), 0.0, 1);
    let rod = Shape::cylinder(Vec3::ZERO, Vec3::Z, Vec2::new(0.3, 0.2), 0.0, 1);
    let ring = Shape::torus(Vec3::ZERO, 0.4, 0.1, Axis::X, 1);
    let cases = [
        ("ball", ball, std::f32::consts::FRAC_PI_6),
        ("brick", brick, 0.24),
        ("rod", rod, 0.198_97),
        ("ring", ring, 0.078_96),
    ];
    for (name, shape, whole) in cases {
        let built = built(&shape, 0.021);
        assert_eq!(open_sides(&built), 0, "{name}");
        let volume = volume(&built);
        let off = (volume / whole - 1.0).abs();
        assert!(off < 0.01, "{name} holds {volume}, not {whole}");
    }
}

/// A box's corners are where they were asked for though no grid line meets them, and each side is
/// lit flat up to its edge.
#[test]
fn edges_stay_sharp() {
    let half = Vec3::new(0.337, 0.211, 0.153);
    let built = built(&Shape::block(Vec3::ZERO, half * 2.0, 0.0, 1), 0.05);
    let [mesh] = &built.meshes[..] else {
        panic!("one surface")
    };
    for sign in [Vec3::ONE, Vec3::new(-1.0, 1.0, -1.0)] {
        let near = (mesh.positions.iter())
            .map(|at| (*at - half * sign).length())
            .fold(f32::INFINITY, f32::min);
        assert!(
            near < 0.002,
            "the nearest vertex to a corner is {near} m off"
        );
    }
    for normal in &mesh.normals {
        assert!(
            normal.abs().max_element() > 0.999,
            "{normal} isn't square to a side"
        );
    }
}

/// Sides at round numbers meet the grid no worse than others, whichever way rounding falls.
#[test]
fn corners_at_round_numbers_are_kept() {
    for steps in [16.0, 32.0, 100.0, 110.0, 128.0] {
        let built = built(&Shape::block(Vec3::ZERO, Vec3::ONE, 0.0, 1), 1.0 / steps);
        assert_eq!(open_sides(&built), 0);
        for k in 0..8 {
            let sign = |bit: u32| if k & bit == 0 { 0.5 } else { -0.5 };
            let corner = Vec3::new(sign(1), sign(2), sign(4));
            let near = (built.meshes[0].positions.iter())
                .map(|at| (*at - corner).length())
                .fold(f32::INFINITY, f32::min);
            assert!(
                near < 0.05 / steps,
                "{corner} is {near} m off at {steps} steps"
            );
        }
    }
}

/// Leaving out what's far from a block changes nothing: every distance near a surface is the whole
/// shape's.
#[test]
fn a_block_asks_for_all_that_matters() {
    let noise = Noise {
        seed: 4,
        ..Noise::default()
    };
    let limb = [
        Vec4::new(0.0, 0.0, 0.6, 0.1),
        Vec4::new(0.5, 0.1, 0.4, 0.03),
    ];
    let shape = Shape::ellipsoid(Vec3::new(0.0, 0.0, 0.3), Vec3::new(0.3, 0.1, 0.35), 1)
        .blend(&Shape::tube(&limb, 2).mirrored(Axis::X), 0.08)
        .cut(&Shape::sphere(Vec3::new(0.0, -0.1, 0.4), 0.07, 3), 0.02)
        .bumpy(noise, 0.01)
        .with_also(
            &Shape::block(Vec3::new(0.0, 0.0, -0.1), Vec3::new(0.4, 0.2, 0.3), 0.02, 4)
                .twisted(120.0, Vec2::ZERO)
                .scaled(Vec3::new(1.0, 1.4, 0.8), Vec3::ZERO)
                .hollow(0.03),
        );
    let mut checked = 0;
    for i in 0..4000_u32 {
        let roll = |k: u32| gg_core::math::lowbias32(i * 4 + k) as f32 / u32::MAX as f32;
        let at = Vec3::new(
            roll(0) * 1.6 - 0.8,
            roll(1) * 0.8 - 0.4,
            roll(2) * 1.6 - 0.6,
        );
        let reach = 0.02 + roll(3) * 0.2;
        let (near, low, high) = shape.near(at, reach);
        for k in 0..6 {
            let axis = [Vec3::X, Vec3::Y, Vec3::Z][k / 2] * if k % 2 == 0 { 1.0 } else { -1.0 };
            let p = at + axis * reach;
            let whole = shape.at(p);
            assert!(
                low <= whole + 1e-4 && whole <= high + 1e-4,
                "{low} {whole} {high} at {p}"
            );
            assert!(
                (near.at(p) - whole).abs() < 1e-4,
                "{} isn't {whole} at {p}",
                near.at(p)
            );
            checked += 1;
        }
    }
    assert_eq!(checked, 24_000);
}

/// Colors meet in a line where shapes meet in a crease, and by degrees where they melt together.
#[test]
fn shapes_keep_their_paint() {
    let (red, blue) = (Vec3::X, Vec3::Z);
    let low = Shape::sphere(Vec3::ZERO, 0.3, 1).paint(red);
    let high = Shape::sphere(Vec3::Z * 0.35, 0.25, 2).paint(blue);
    let mixed = |built: &Built| {
        let colors = built.meshes[0].colors.iter();
        colors
            .filter(|color| color.x > 0.02 && color.z > 0.02)
            .count()
    };
    assert_eq!(mixed(&built(&low.with_also(&high), 0.02)), 0);
    assert!(mixed(&built(&low.blend(&high, 0.15), 0.02)) > 50);
}

#[test]
fn what_hides_floats_sinks_or_is_too_thin_is_told() {
    let head = Shape::sphere(Vec3::ZERO, 0.3, 1);
    let shape = head
        .with_also(&Shape::sphere(Vec3::Y * -0.1, 0.05, 2))
        .with_also(&Shape::sphere(Vec3::Z * 0.6, 0.1, 3))
        .with_also(&Shape::tube(
            &[
                Vec4::new(0.2, 0.007, 0.011, 4e-4),
                Vec4::new(0.5, 0.007, 0.011, 4e-4),
            ],
            4,
        ));
    let found: Vec<(&str, u32)> = (built(&shape, 0.02).findings.iter())
        .map(|finding| (finding.kind, finding.line))
        .collect();
    assert_eq!(
        found,
        [("hidden", 2), ("thin", 4), ("floats", 3), ("below", 1)]
    );
}

/// What grows on a shape faces out from it: seen from outside, its triangles go counterclockwise.
#[test]
fn leaves_and_blades_face_out() {
    let over = Shape::sphere(Vec3::ZERO, 1.0, 1);
    let leaves = Leaves {
        over: over.clone(),
        count: 200,
        size: 0.1,
        droop: 0.3,
        vary: 0.1,
        seed: 1,
        lot: None,
    };
    let blades = Blades {
        over: over.clone(),
        count: 100,
        height: 0.2,
        width: 0.03,
        lean: 0.3,
        tip: None,
        seed: 1,
        lot: None,
    };
    let leaves = leaves.mesh(&over, &[]).expect("leaves");
    for corners in leaves.indices.as_chunks::<3>().0 {
        let [a, b, c] = [0, 1, 2].map(|i| leaves.positions[corners[i] as usize]);
        let out = leaves.normals[corners[0] as usize];
        assert!((b - a).cross(c - a).dot(out) > 0.0);
    }
    // A blade is a closed cone but for its foot, so it holds a volume that is over 0.
    let blades = blades.mesh(&over, &[]).expect("blades");
    let held = Built {
        meshes: vec![blades],
        ..Built::default()
    };
    assert!(volume(&held) > 0.0);
}

/// A thin part gets a finer mesh than its model's, and one that's still lost is told, not an error,
/// unless nothing is left.
#[test]
fn thin_parts_mesh_finer() {
    let strap = Shape::block(
        Vec3::new(0.0, 0.0, 0.51),
        Vec3::new(0.4, 0.05, 0.02),
        0.0,
        2,
    );
    let wire = Shape::tube(
        &[
            Vec4::new(0.0, 0.003, 0.6, 1e-3),
            Vec4::new(0.0, 0.003, 0.7, 1e-3),
        ],
        3,
    );
    let ball = Shape::sphere(Vec3::Z * 0.25, 0.25, 1);
    let model = |parts: Vec<Shape>| Model {
        parts: parts.into_iter().map(solid).collect(),
        step: Some(0.03),
        ..Model::default()
    };
    let built = model(vec![ball, strap, wire.clone()])
        .build(Fineness::Usual)
        .expect("a model");
    let shown = |line: u32| built.meshes.iter().any(|mesh| mesh.lines.contains(&line));
    assert!(shown(1) && shown(2) && !shown(3));
    let found: Vec<_> = built
        .findings
        .iter()
        .map(|found| (found.kind, found.line))
        .collect();
    assert_eq!(found, [("thin", 3)]);
    assert!(model(vec![wire]).build(Fineness::Usual).is_err());
}

fn bone(name: &str, ends: [Vec3; 2], parent: Option<&str>) -> Named {
    Named {
        name: name.into(),
        ends,
        parent: parent.map(Arc::from),
        loose: 0.0,
        shows: Shows::Always,
    }
}

fn leg() -> Rig {
    let bone =
        |name: &str, from: Vec3, to: Vec3, parent: Option<&str>| bone(name, [from, to], parent);
    Rig {
        bones: vec![
            bone(
                "shin.l",
                Vec3::new(0.1, 0.0, 0.5),
                Vec3::new(0.1, 0.0, 0.1),
                Some("thigh.l"),
            ),
            bone(
                "thigh.l",
                Vec3::new(0.1, 0.0, 0.9),
                Vec3::new(0.1, 0.0, 0.5),
                Some("hips"),
            ),
            bone(
                "hips",
                Vec3::new(0.0, 0.0, 0.9),
                Vec3::new(0.0, 0.0, 1.0),
                None,
            ),
            bone(
                "foot.l",
                Vec3::new(0.1, 0.0, 0.1),
                Vec3::new(0.1, -0.2, 0.05),
                Some("shin.l"),
            ),
        ],
    }
}

/// A limb that reaches ends where it's told all through a clip, its knee to the front, and the foot
/// it holds stays level.
#[test]
fn a_limb_reaches_its_point() {
    let bones = leg().bones().expect("bones");
    let to = [Vec3::new(0.1, -0.3, 0.15), Vec3::new(0.1, 0.2, 0.3)];
    let key = |when: f32, to: Vec3, drop: f32| Key {
        when,
        poses: vec![
            (
                "shin.l".into(),
                Pose {
                    to: Some(to),
                    ..Pose::default()
                },
            ),
            (
                "hips".into(),
                Pose {
                    shift: Vec3::Z * drop,
                    ..Pose::default()
                },
            ),
        ],
    };
    let clip = Clip {
        name: "step".into(),
        keys: vec![key(0.0, to[0], -0.05), key(0.5, to[1], 0.0)],
        ..Clip::default()
    };
    let track = clip.sample(&bones).expect("a track");
    let whole = |frame: usize| {
        let mut places: Vec<gg_core::math::Affine3A> = Vec::new();
        for (at, bone) in bones.iter().enumerate() {
            let (place, turn, size) = track.bones[at][frame];
            let own = gg_core::math::Affine3A::from_scale_rotation_translation(size, turn, place);
            places.push(bone.parent.map_or(own, |parent| places[parent] * own));
        }
        places
    };
    let named = |name: &str| {
        bones
            .iter()
            .position(|bone| &*bone.name == name)
            .expect("a bone")
    };
    for (frame, to) in [(0, to[0]), (15, to[1]), (30, to[0])] {
        let places = whole(frame);
        let shin = places[named("shin.l")];
        let ankle = shin.transform_point3(Vec3::Y * 0.4);
        assert!(
            (ankle - to).length() < 1e-3,
            "the ankle is at {ankle}, not {to}"
        );
        let knee: Vec3 = shin.translation.into();
        assert!(knee.y < ankle.y.max(0.0), "the knee bends back, to {knee}");
        let foot = places[named("foot.l")];
        let along = foot.transform_vector3(Vec3::Y).normalize();
        assert!(
            along.dot(Vec3::new(0.0, -0.2, -0.05).normalize()) > 0.999,
            "{along}"
        );
        let start: Vec3 = foot.translation.into();
        assert!((start - ankle).length() < 1e-3);
    }
}

/// A mirrored clip's second half is its first on the other side, and a loop ends as it starts.
/// The ground of a set of `joining`.
fn pieces_lot(joining: Joining) -> Lot {
    Lot {
        corners: 0,
        upright: joining == Joining::Ledge,
        thick: if joining == Joining::Ground {
            0.04
        } else {
            0.5
        },
        rounded: 0.2,
        soft: 0.02,
        edge: 0.05,
        waves: 3.0,
        seed: 4,
    }
}

/// A set of `joining`, each piece what `make` makes of its lot.
fn set(joining: Joining, make: impl Fn(&Lot) -> Vec<Part>) -> Set {
    let pieces = (0..16).map(|corners| {
        let lot = Lot {
            corners,
            ..pieces_lot(joining)
        };
        (corners != 0).then(|| Model {
            parts: make(&lot),
            ..Model::default()
        })
    });
    Set::new(joining, Some(pieces_lot(joining)), pieces.collect())
}

/// Ground made of noise, patterns, scattered stones and grass is the same on both sides of any line
/// where two pieces may meet. A thing placed by hand across one isn't, and is told by its line.
#[test]
fn pieces_that_share_tiles_meet() {
    let noise = Noise {
        scale: 5.0,
        drawn: Some((Axis::X, 3.0)),
        ..Noise::default()
    };
    let up = |joining| match joining {
        Joining::Ledge => Vec3::Z,
        _ => Vec3::Y,
    };
    for joining in [Joining::Ground, Joining::Cliff, Joining::Ledge] {
        let made = |odd: Option<Shape>| {
            let set = set(joining, |lot| {
                // Thinner than a step, so it's meshed finer.
                let stone = Shape::ellipsoid(Vec3::ZERO, Vec3::new(0.05, 0.05, 0.02), 2);
                let stone = stone.paint(Vec3::ONE);
                let how = Strewn {
                    places: Strewn::by_chance(5, 3),
                    on: On::Face,
                    vary: 0.4,
                    turned: true,
                    inset: None,
                    onto: None,
                    colors: Vec::new(),
                    seed: 3,
                };
                let bricks = Pattern::new(
                    Pieces::Blocks {
                        size: Vec3::splat(0.3),
                        up: None,
                    },
                    0.03,
                    1,
                );
                let ground = (lot.whole(1).paint(Vec3::splat(0.3)))
                    .mottled(noise, 0.4)
                    .varied(Pattern::new(Pieces::Cells(0.3), 0.03, 1), 0.4)
                    .spot(&lot.inside(0.2, 1), Vec3::X, 0.2)
                    .carved(bricks, 0.01)
                    .bumpy(noise, 0.008)
                    .with_also(&lot.strewn(&stone, &how));
                let ground = match &odd {
                    Some(odd) => ground.with_also(odd),
                    None => ground,
                };
                let grass = Blades {
                    over: lot.whole(1),
                    count: 20,
                    height: 0.1,
                    width: 0.02,
                    lean: 0.3,
                    tip: None,
                    seed: 1,
                    lot: Some(*lot),
                };
                vec![solid(ground), Part::Blades(grass)]
            });
            set.build(Fineness::Step(1.0 / 32.0)).expect("a set")
        };
        let whole = made(None);
        assert!(whole.pieces[0].is_none() && whole.pieces[1..].iter().all(Option::is_some));
        assert_eq!(whole.findings, [], "{joining:?}");
        let middle = if joining == Joining::Ledge { 0.5 } else { 0.0 };
        let stray = Vec3::new(0.5, 0.0, middle) + up(joining) * 0.2;
        let odd = made(Some(Shape::sphere(stray, 0.3, 9).paint(Vec3::Y)));
        let told: Vec<_> = odd.findings.iter().map(|f| (f.kind, f.line)).collect();
        assert_eq!(told, [("floats", 9), ("seam", 9)], "{joining:?}");
    }
}

/// What hangs from a ledge's tops or its undersides is where those are, and nowhere else.
#[test]
fn things_hang_where_there_is_an_edge() {
    let drip = [
        Vec4::new(0.0, 0.0, 0.0, 0.03),
        Vec4::new(0.0, 0.0, -0.1, 0.01),
    ];
    let drip = Shape::tube(&drip, 5);
    let hung = |corners: u8, on: On| {
        let lot = Lot {
            corners,
            ..pieces_lot(Joining::Ledge)
        };
        let how = Strewn {
            places: vec![Vec2::ZERO, Vec2::new(0.25, 0.0)],
            on,
            vary: 0.0,
            turned: false,
            inset: None,
            onto: None,
            colors: Vec::new(),
            seed: 1,
        };
        let hung = lot.strewn(&drip, &how);
        (!hung.is_nothing()).then(|| hung.bounds())
    };
    // Bits 1 and 2 are the tiles above, 4 and 8 those below.
    let (floor, ceiling, whole) = (12, 3, 15);
    for (on, some, none) in [(On::Rim, floor, ceiling), (On::Under, ceiling, floor)] {
        let (low, high) = hung(some, on).expect("an edge");
        assert!(
            (high.z - 0.5).abs() < 0.12 && low.z < high.z - 0.1,
            "{low} {high}"
        );
        assert!(low.y < -0.2, "at the front");
        assert!(
            hung(none, on).is_none() && hung(whole, on).is_none(),
            "{on:?}"
        );
    }
}

/// Where a layer and the ground it's cut from lie on one plane, the later part alone shows, but for a
/// step along its rim.
#[test]
fn the_later_of_two_on_one_plane_shows() {
    let step = 1.0 / 32.0;
    let set = set(Joining::Ground, |lot| {
        let under = lot.whole(1).paint(Vec3::X);
        vec![solid(under), solid(lot.whole(2).paint(Vec3::Y))]
    });
    let built = set.build(Fineness::Step(step)).expect("a set");
    for (index, piece) in built.pieces.iter().enumerate() {
        let lot = Lot {
            corners: index as u8,
            ..pieces_lot(Joining::Ground)
        };
        let within = lot.inside(step * 2.0, 0);
        for mesh in piece.iter().flat_map(|piece| &piece.meshes) {
            for (at, color) in mesh.positions.iter().zip(&mesh.colors) {
                let shows = *color == Vec3::Y || within.at(*at) > 0.0;
                assert!(shows, "piece {index} shows what's under at {at}");
            }
        }
    }
}

/// A thin thing on the ground hides what's under it, and no ring of the ground round it.
#[test]
fn a_flat_stone_leaves_no_gap_round_it() {
    let step = 1.0 / 64.0;
    let set = set(Joining::Ground, |lot| {
        let raft = Shape::ellipsoid(Vec3::new(0.0, 0.0, 0.043), Vec3::new(0.12, 0.09, 0.006), 5);
        vec![solid(lot.whole(1)), solid(raft)]
    });
    let built = set.build(Fineness::Step(step)).expect("a set");
    let piece = built.pieces[15].as_ref().expect("the whole piece");
    // Seen from above, something is at each place.
    let mut seen = std::collections::HashSet::new();
    for mesh in &piece.meshes {
        for corners in mesh.indices.as_chunks::<3>().0 {
            let [a, b, c] = [0, 1, 2].map(|i| mesh.positions[corners[i] as usize]);
            for (u, v) in (0..36).map(|t| ((t % 6) as f32 / 5.0, (t / 6) as f32 / 5.0)) {
                if u + v <= 1.01 {
                    let at = a + (b - a) * u + (c - a) * v;
                    seen.insert([at.x, at.y].map(|x| (x / step).floor() as i32));
                }
            }
        }
    }
    for at in 0..24 * 24 {
        let at = [at % 24 - 12, at / 24 - 12];
        assert!(seen.contains(&at), "nothing at {at:?}");
    }
}

/// What a map would draw over a row it shouldn't is cut: a cliff ends at its tile and at the ground.
#[test]
fn a_cliff_ends_at_its_tile() {
    let set = set(Joining::Cliff, |lot| vec![solid(lot.whole(1))]);
    let built = set.build(Fineness::Step(1.0 / 32.0)).expect("a set");
    for piece in built.pieces.iter().flatten() {
        let places = || piece.meshes.iter().flat_map(|mesh| &mesh.positions);
        assert!(places().all(|at| at.z >= -1e-6 && at.y.abs() < 0.502));
        assert!(places().any(|at| (at.z - 0.5).abs() < 1e-4), "its top");
        // It goes on past its sides, where its neighbors' light falls on it.
        assert!(places().any(|at| at.x.abs() > 0.7));
    }
}

/// A wall's arm that reaches past its tile ends there, closed, in its own paint.
#[test]
fn an_arm_is_closed_where_its_tile_ends() {
    let arm = Shape::block(Vec3::new(0.0, 0.4, 0.2), Vec3::new(0.3, 1.4, 0.4), 0.0, 1);
    let set = Set::new(
        Joining::Sides,
        None,
        vec![Some(Model {
            parts: vec![solid(arm.paint(Vec3::X))],
            ..Model::default()
        })],
    );
    let built = set.build(Fineness::Step(1.0 / 32.0)).expect("a set");
    assert_eq!(built.findings, []);
    let piece = built.pieces.into_iter().flatten().next().expect("a piece");
    assert_eq!(open_sides(&piece), 0);
    // From -0.3 to 0.5, by its width and height.
    assert!((volume(&piece) - 0.8 * 0.3 * 0.4).abs() < 1e-3);
    let mut colors = piece.meshes.iter().flat_map(|mesh| &mesh.colors);
    assert!(colors.all(|color| *color == Vec3::X));
}

/// Noise and patterns made to repeat do, a metre on, whatever sizes they were given.
#[test]
fn what_repeats_is_the_same_a_metre_on() {
    let noise = Noise {
        scale: 4.3,
        period: Some(1.0),
        drawn: Some((Axis::Z, 5.0)),
        ..Noise::default()
    };
    let patterns = [
        Pieces::Blocks {
            size: Vec3::new(0.3, 0.28, 0.19),
            up: None,
        },
        Pieces::Cells(0.23),
        Pieces::Bands(Axis::X, 0.13),
    ];
    let patterns =
        patterns.map(|pieces| Pattern::new(pieces, 0.04, 2).repeating(1.0, Axis::Y, None));
    for i in 0..200 {
        let t = i as f32 / 200.0;
        let at = Vec3::new(t * 1.3 - 0.6, (t * 7.0) % 1.0 - 0.5, (t * 3.0) % 1.0);
        for step in [Vec3::X, Vec3::Y, Vec3::Z] {
            let near = |a: f32, b: f32| (a - b).abs() < 2e-3;
            assert!(near(noise.at(at), noise.at(at + step)), "{at} {step}");
            for pattern in &patterns {
                let [here, there] = [at, at + step].map(|at| pattern.at(at, Vec3::ZERO));
                // The middle of a gap is of either piece.
                let same = here.1 == there.1 || here.0 == 1.0;
                assert!(
                    (here.0 - there.0).abs() < 0.01 && same,
                    "{pattern:?} at {at} is {here:?}, and {there:?} {step} on"
                );
            }
        }
    }
}

/// A shape made toward one side turns toward each that a piece joins, and toward none is nothing.
#[test]
fn arms_reach_the_sides_a_piece_joins() {
    let arm = Shape::block(Vec3::new(0.0, 0.3, 0.1), Vec3::new(0.2, 0.4, 0.2), 0.0, 1);
    assert!(toward(&arm, 0).is_nothing());
    let sides = [Vec3::Y, Vec3::X, Vec3::NEG_Y, Vec3::NEG_X].map(|way| way * 0.4 + Vec3::Z * 0.1);
    for joins in 1..16_u8 {
        let arms = toward(&arm, joins);
        for (bit, side) in sides.into_iter().enumerate() {
            assert_eq!(arms.at(side) < 0.0, joins >> bit & 1 != 0, "{joins} {side}");
        }
    }
    // Nothing leaves what it's put with as it was.
    let post = Shape::sphere(Vec3::ZERO, 0.2, 1);
    let nothing = toward(&arm, 0);
    for same in [
        post.with_also(&nothing),
        post.blend(&nothing, 0.1),
        post.cut(&nothing, 0.1),
    ] {
        assert_eq!(volume(&built(&same, 0.02)), volume(&built(&post, 0.02)));
    }
}

#[test]
fn a_mirrored_clip_changes_sides() {
    let arm = |x: f32| [Vec3::new(x, 0.0, 1.0), Vec3::new(x, 0.0, 0.5)];
    let rig = Rig {
        bones: vec![
            bone("arm.l", arm(0.2), None),
            bone("arm.r", arm(-0.2), None),
        ],
    };
    let bones = rig.bones().expect("bones");
    let swing = |x: f32| Pose {
        turn: Vec3::new(x, 0.0, 10.0),
        ..Pose::default()
    };
    let clip = Clip {
        name: "walk".into(),
        mirrored: true,
        keys: vec![Key {
            when: 0.0,
            poses: vec![
                ("arm.l".into(), swing(30.0)),
                ("arm.r".into(), swing(-30.0)),
            ],
        }],
        ..Clip::default()
    };
    let track = clip.sample(&bones).expect("a track");
    let turn = |bone: usize, frame: usize| track.bones[bone][frame].1 * bones[bone].turn.inverse();
    let across = |q: Quat| Quat::from_xyzw(q.x, -q.y, -q.z, q.w);
    for frame in 0..15 {
        assert!(
            turn(0, frame).abs_diff_eq(across(turn(1, frame + 15)), 1e-4),
            "{frame}"
        );
    }
    assert!(turn(0, 0).abs_diff_eq(turn(0, 30), 1e-5));
    assert!(!turn(0, 0).abs_diff_eq(turn(0, 15), 1e-1));
}

/// A bone that aims points where it's told, whatever its parent does.
#[test]
fn a_bone_points_where_it_aims() {
    let arm = [Vec3::new(0.2, 0.0, 1.0), Vec3::new(0.5, 0.0, 0.6)];
    let rig = Rig {
        bones: vec![
            bone("chest", [Vec3::Z * 0.6, Vec3::Z], None),
            bone("arm.l", arm, Some("chest")),
        ],
    };
    let bones = rig.bones().expect("bones");
    let aims = [Vec3::NEG_Y, Vec3::new(1.0, 0.0, 1.0).normalize()];
    let key = |when: f32, aim: Vec3| Key {
        when,
        poses: vec![
            (
                "chest".into(),
                Pose {
                    turn: Vec3::new(30.0, 20.0, 50.0),
                    ..Pose::default()
                },
            ),
            (
                "arm.l".into(),
                Pose {
                    aim: Some(aim),
                    roll: 40.0,
                    ..Pose::default()
                },
            ),
        ],
    };
    let clip = Clip {
        keys: vec![key(0.0, aims[0]), key(0.5, aims[1])],
        ..Clip::default()
    };
    let track = clip.sample(&bones).expect("a track");
    for (frame, aim) in [(0, aims[0]), (15, aims[1])] {
        let points = track.bones[0][frame].1 * track.bones[1][frame].1 * Vec3::Y;
        assert!(
            (points - aim).length() < 1e-4,
            "it points {points}, not {aim}"
        );
    }
}

/// A shape that names no bone follows the nearest that always shows, not one that comes and goes.
#[test]
fn a_shape_follows_no_bone_that_comes_and_goes() {
    let built = Model {
        parts: vec![solid(Shape::sphere(Vec3::Z, 0.2, 1))],
        rig: Rig {
            bones: vec![
                bone("body", [Vec3::ZERO, Vec3::Z * 0.5], None),
                Named {
                    shows: Shows::Only(vec!["wink".into()]),
                    ..bone("lid", [Vec3::Z, Vec3::Z * 1.1], Some("body"))
                },
            ],
        },
        ..Model::default()
    };
    let built = built.build(Fineness::Usual).expect("built");
    let body = built.bones.iter().position(|bone| &*bone.name == "body");
    let mut joints = built.meshes[0].joints.iter().zip(&built.meshes[0].weights);
    assert!(
        joints.all(|(joints, weights)| Some(usize::from(joints[0])) == body && weights[0] == 1.0)
    );
}

/// A loose bone trails what turns it, swings past, goes round without a jump, and trails back as
/// its model goes forward.
#[test]
fn a_loose_bone_swings_after_its_parent() {
    let tail = |loose: f32| Rig {
        bones: vec![
            bone("hips", [Vec3::Z, Vec3::Z * 1.2], None),
            Named {
                loose,
                ..bone("tail", [Vec3::Z, Vec3::Z * 0.6], Some("hips"))
            },
        ],
    };
    let key = |when: f32, turn: f32| Key {
        when,
        poses: vec![(
            "hips".into(),
            Pose {
                turn: Vec3::X * turn,
                ..Pose::default()
            },
        )],
    };
    let clip = Clip {
        keys: vec![key(0.0, -25.0), key(0.5, 25.0)],
        ..Clip::default()
    };
    // How far back its end is in each frame.
    let back = |clip: &Clip, loose: f32| -> Vec<f32> {
        let track = clip
            .sample(&tail(loose).bones().expect("bones"))
            .expect("a track");
        let turns = track.bones[0].iter().zip(&track.bones[1]);
        turns
            .map(|(hips, tail)| (hips.1 * tail.1 * Vec3::Y).y)
            .collect()
    };
    let most = |of: &[f32]| {
        (0..30)
            .max_by(|&a, &b| of[a].total_cmp(&of[b]))
            .expect("frames")
    };
    let (stiff, loose) = (back(&clip, 0.0), back(&clip, 0.6));
    assert_ne!(most(&stiff), most(&loose));
    assert!((loose[0] - loose[30]).abs() < 1e-5);
    // Its step over the seam is like those beside it.
    let step = |at: usize| loose[(at + 1) % 30] - loose[at];
    assert!((step(29) - (step(28) + step(0)) / 2.0).abs() < 0.02);
    let still = Clip {
        keys: vec![key(0.0, 0.0)],
        ..Clip::default()
    };
    let goes = Clip {
        speed: 4.0,
        ..still.clone()
    };
    assert!(back(&still, 0.6)[0].abs() < 1e-3);
    let trails = back(&goes, 0.6)[0];
    assert!((0.2..0.95).contains(&trails), "it trails by {trails}");
}

/// Mirroring a part gives its image to the bone across.
#[test]
fn a_mirrored_part_follows_the_bone_across() {
    let arm = |x: f32| [Vec3::new(x, 0.0, 0.0), Vec3::new(x * 2.0, 0.0, 0.0)];
    let model = Model {
        parts: vec![solid(
            Shape::sphere(Vec3::X * 0.5, 0.1, 1)
                .bone(vec!["arm.l".into()], 0.1)
                .mirrored(Axis::X),
        )],
        rig: Rig {
            bones: vec![
                bone("arm.l", arm(0.3), None),
                bone("arm.r", arm(-0.3), None),
            ],
        },
        ..Model::default()
    };
    let built = model.build(Fineness::Step(0.02)).expect("a model");
    let mesh = &built.meshes[0];
    for (at, joints) in mesh.positions.iter().zip(&mesh.joints) {
        assert_eq!(
            &*built.bones[usize::from(joints[0])].name,
            if at.x > 0.0 { "arm.l" } else { "arm.r" }
        );
    }
}

#[test]
#[ignore = "a timing, not a check"]
fn time_a_character() {
    let mut shape = Shape::ellipsoid(Vec3::Z * 0.6, Vec3::new(0.25, 0.2, 0.35), 1);
    for i in 0..40 {
        let t = i as f32 / 40.0;
        let at = Vec3::new(t * 0.8 - 0.4, (t * 9.0) % 0.3 - 0.15, (t * 5.0) % 1.4);
        shape = shape.blend(
            &Shape::sphere(at, 0.08, i + 2).paint(Vec3::new(t, 0.5, 1.0 - t)),
            0.05,
        );
    }
    let shape = shape.mottled(Noise::default(), 0.1);
    let steps = match std::env::var("GG_MODEL_STEP") {
        Ok(step) => vec![step.parse().expect("a step")],
        Err(_) => vec![0.02, 0.01, 0.005],
    };
    for step in steps {
        let start = std::time::Instant::now();
        let built = built(&shape, step);
        let vertices: usize = built.meshes.iter().map(|mesh| mesh.positions.len()).sum();
        println!("step {step}: {vertices} vertices in {:?}", start.elapsed());
    }
}

/// Skin under a sleeve that bends with it is left out, and shows where the sleeve ends. What moves
/// apart from what covers it stays, as a sword in its sheath does.
#[test]
fn what_clothes_cover_is_left_out() {
    let arm = |radius: f32, from: f32| {
        Shape::tube(
            &[
                Vec4::new(from, 0.0, 0.0, radius),
                Vec4::new(1.0, 0.0, 0.0, radius),
            ],
            1,
        )
    };
    let bones = vec![
        bone("arm", [Vec3::ZERO, Vec3::X], None),
        bone("blade", [Vec3::ZERO, Vec3::X], Some("arm")),
    ];
    let within = |inner: &str| {
        let part = |shape: Shape, bone: &str| solid(shape.bone(vec![bone.into()], 0.1));
        let model = Model {
            parts: vec![part(arm(0.08, 0.0), inner), part(arm(0.14, 0.4), "arm")],
            rig: Rig {
                bones: bones.clone(),
            },
            ..Model::default()
        };
        let built = model.build(Fineness::Step(0.02)).expect("a model");
        let mesh = &built.meshes[0];
        let far = mesh.positions.iter().map(|at| at.x);
        (far.fold(f32::NEG_INFINITY, f32::max), mesh.positions.len())
    };
    let ((skin, few), (blade, many)) = (within("arm"), within("blade"));
    assert!((0.26..0.36).contains(&skin), "the skin goes on to {skin}");
    assert!(blade > 1.0 && many > few * 2, "the blade ends at {blade}");
}

/// What a box leaves of a shape moves with the shape, on the faces the box made too, however near
/// another bone is.
#[test]
fn a_trimmed_shape_keeps_its_bones() {
    let bones = vec![
        bone("trunk", [Vec3::ZERO, Vec3::Z], None),
        bone(
            "hand",
            [Vec3::X * 0.32, Vec3::new(0.32, 0.0, 1.0)],
            Some("trunk"),
        ),
    ];
    let trunk = Shape::tube(
        &[Vec4::new(0.0, 0.0, 0.0, 0.3), Vec4::new(0.0, 0.0, 1.0, 0.3)],
        1,
    );
    let slice = Shape::block(Vec3::Z * 0.5, Vec3::new(2.0, 2.0, 0.1), 0.0, 2);
    let belt = trunk.bone(vec!["trunk".into()], 0.1).meet(&slice, 0.01);
    let model = Model {
        parts: vec![solid(belt.paint(Vec3::X))],
        rig: Rig { bones },
        ..Model::default()
    };
    let built = model.build(Fineness::Step(0.02)).expect("a model");
    let mesh = &built.meshes[0];
    let own = built.bones.iter().position(|bone| &*bone.name == "trunk");
    let own = own.expect("a trunk") as u16;
    for (joints, weights) in mesh.joints.iter().zip(&mesh.weights) {
        assert_eq!((joints[0], weights[0]), (own, 1.0));
    }
}

/// A long part with something small on it is meshed as finely as a mesh goes, where only a step it was
/// given is told to be too fine.
#[test]
fn a_long_part_with_small_things_is_meshed() {
    let rail = Shape::block(Vec3::ZERO, Vec3::new(16.0, 0.2, 0.2), 0.0, 1);
    let bolt = Shape::ellipsoid(Vec3::Z * 0.1, Vec3::splat(0.01), 2);
    let long = rail.with_also(&bolt);
    let model = |step: Option<f32>| Model {
        parts: vec![Part::Solid {
            shape: long.clone(),
            step,
        }],
        ..Model::default()
    };
    let built = model(None).build(Fineness::Step(0.05)).expect("a model");
    assert!(!built.meshes[0].positions.is_empty());
    let why = model(Some(0.01))
        .build(Fineness::Usual)
        .expect_err("too fine");
    assert!(why.starts_with("a step of 0.01 m is too fine"), "{why}");
}

/// Shapes that are apart have a surface each, whatever is done to them after, where one surface goes
/// over both of two that aren't. What they're joined to joins the first.
#[test]
fn shapes_that_are_apart_have_a_surface_each() {
    let [left, right] = [-0.9, 0.9].map(|x| Shape::sphere(Vec3::X * x, 1.0, 1));
    let hat = Shape::sphere(Vec3::new(-0.9, 0.0, 1.0), 0.5, 2);
    let meshes = |shape: &Shape| {
        let done = shape.grown(0.05).moved(Vec3::Y).paint(Vec3::X);
        let model = Model {
            parts: vec![solid(done.with_also(&hat.moved(Vec3::Y)))],
            ..Model::default()
        };
        model.build(Fineness::Step(0.1)).expect("a model").meshes
    };
    // How far right the first goes, and how far left the others do.
    let reach = |meshes: &[Mesh]| {
        let across = |mesh: &Mesh| mesh.positions.iter().map(|at| at.x).collect::<Vec<_>>();
        let first = across(&meshes[0]).into_iter().fold(f32::MIN, f32::max);
        let others = meshes[1..].iter().flat_map(across);
        (first, others.fold(f32::MAX, f32::min))
    };
    let whole = meshes(&left.with_also(&right));
    assert!(whole.len() == 1 && reach(&whole).0 > 1.9);
    let apart = meshes(&Shape::apart(vec![left, right]));
    let (first, others) = reach(&apart);
    assert!((first - 0.15).abs() < 0.05, "the left one ends at {first}");
    assert!(
        (others + 0.15).abs() < 0.05,
        "the right one starts at {others}"
    );
}

/// Flat solids, joined and cut, are their faces alone: closed, on the shape's surface, and as few
/// triangles as they need.
#[test]
fn flat_shapes_are_meshed_as_their_faces() {
    let block = |at: Vec3, size: Vec3| Shape::block(at, size, 0.0, 1);
    let one = block(Vec3::ZERO, Vec3::ONE);
    let chamfered = Shape::faceted(Vec3::ZERO, Vec3::ONE, 0.1, 1, Shading::Usual, 1);
    let round = Shape::faceted(Vec3::ZERO, Vec3::ONE, 0.1, 2, Shading::Usual, 1);
    let post = |sides: f32| {
        let outline = [[0.0, 0.0], [0.5, 0.0], [0.3, 1.0], [0.0, 1.0]].map(Vec2::from);
        Shape::sided(
            Vec3::ZERO,
            Vec3::Z,
            outline.to_vec(),
            [sides, 10.0],
            Shading::Usual,
            1,
        )
    };
    let through = one.cut(&block(Vec3::ZERO, Vec3::new(0.4, 0.4, 2.0)), 0.0);
    let turned = block(Vec3::new(0.0, 0.0, 0.4), Vec3::new(0.3, 0.3, 1.0));
    let turned = turned.turned(Axis::Z, 30.0, Vec3::ZERO);
    for (shape, triangles) in [
        (one.clone(), 12),
        (chamfered, 44),
        (round.clone(), 92),
        (post(8.0), 28),
        (through, 32),
        (one.with_also(&turned), 28),
        (round.cut(&post(12.0), 0.0), usize::MAX),
    ] {
        let built = built(&shape, 0.02);
        let mesh = &built.meshes[0];
        assert!(mesh.exact, "{triangles}");
        assert_eq!(open_sides(&built), 0, "{triangles}");
        let made = mesh.indices.len() / 3;
        assert!(
            made == triangles || triangles == usize::MAX,
            "{made} for {triangles}"
        );
        for (at, normal) in mesh.positions.iter().zip(&mesh.normals) {
            assert!(shape.at(*at).abs() < 1e-4, "{at} is off the surface");
            assert!((normal.length() - 1.0).abs() < 1e-3);
        }
    }
    let ball = Shape::sphere(Vec3::ZERO, 0.5, 1);
    assert!(
        flat::mesh(&one.with_also(&ball), false).is_none(),
        "a ball isn't flat"
    );
}

/// A mask that shows nowhere isn't told as hidden, nor blades that stand apart on the ground as floating.
#[test]
fn masks_and_what_stands_apart_are_no_mistakes() {
    let post = |x: f32, line: u32| {
        Shape::block(Vec3::new(x, 0.0, 0.5), Vec3::new(0.1, 0.1, 1.0), 0.0, line)
    };
    let mask = Shape::block(Vec3::ZERO, Vec3::splat(9.0), 0.0, 7);
    let model = Model {
        parts: vec![solid(post(0.0, 1).meet(&mask, 0.0)), solid(post(1.0, 2))],
        ..Model::default()
    };
    assert_eq!(model.build(Fineness::Usual).expect("a model").findings, []);
}

/// Paint splits a face only where it must: at a spot's edge, sharply, and at a ramp's ends.
#[test]
fn flat_faces_split_where_their_paint_does() {
    let one = Shape::block(Vec3::ZERO, Vec3::ONE, 0.0, 1);
    let ramp = one.ramp(Axis::Z, [-0.5, 0.5], [Vec3::X, Vec3::Y]);
    let mesh = &flat::mesh(&ramp, false).expect("flat")[0];
    assert_eq!(mesh.indices.len() / 3, 12);
    for (at, color) in mesh.positions.iter().zip(&mesh.colors) {
        assert!((color.y - (at.z + 0.5)).abs() < 2e-3, "{at} is {color}");
    }
    let half = Shape::block(Vec3::X, Vec3::new(2.0, 2.0, 2.0), 0.0, 1);
    let spotted = one.paint(Vec3::X).spot(&half, Vec3::Y, 0.001);
    let mesh = &flat::mesh(&spotted, false).expect("flat")[0];
    assert_eq!(mesh.indices.len() / 3, 20);
    for corners in mesh.indices.as_chunks::<3>().0 {
        let colors = corners.map(|at| mesh.colors[at as usize]);
        assert!(
            colors
                .iter()
                .all(|color| (*color - colors[0]).length() < 1e-3)
        );
    }
}

/// Light runs over a round of facets with no seam: each place has one normal, the round's own.
#[test]
fn rounds_of_facets_are_lit_as_rounds() {
    let half = Vec3::new(0.5, 0.4, 0.3);
    for facets in 2..=MOST_FACETS {
        let shape = Shape::faceted(Vec3::ZERO, half * 2.0, 0.1, facets, Shading::Usual, 1);
        let cut = shape.cut(
            &Shape::block(Vec3::Z, Vec3::new(2.0, 2.0, 1.9), 0.0, 1),
            0.0,
        );
        for shape in [shape, cut] {
            let mesh = &flat::mesh(&shape, false).expect("flat")[0];
            let mut lit: HashMap<[u32; 3], Vec3> = HashMap::new();
            for (at, normal) in mesh.positions.iter().zip(&mesh.normals) {
                let round = (*at - at.clamp(0.1 - half, half - 0.1)).normalize();
                if normal.z > 0.999 {
                    continue; // The cut.
                }
                assert!(
                    normal.dot(round) > 0.95,
                    "{facets}: {at} faces {normal}, not {round}"
                );
                let one = *lit
                    .entry(at.to_array().map(f32::to_bits))
                    .or_insert(*normal);
                assert!(
                    one.dot(*normal) > 0.9999,
                    "{facets}: {at} faces {one} and {normal}"
                );
            }
        }
    }
}

/// A floor of `parts` seen from above, `side` pixels across.
fn floor_of(parts: Vec<Part>, side: usize) -> Above {
    let model = Model {
        parts,
        ..Model::default()
    };
    let set = Set::new(Joining::Floor, Some(FLOOR), vec![Some(model)]);
    let mut seen = set.from_above(side).expect("it has a surface");
    seen.remove(0).expect("its one piece")
}

const FLOOR: Lot = Lot {
    corners: 15,
    upright: false,
    thick: 0.03,
    rounded: 0.0,
    soft: 0.0,
    edge: 0.0,
    waves: 3.0,
    seed: 0,
};

#[test]
fn ground_from_above_shows_what_its_shapes_say() {
    let (gray, red) = (Vec3::splat(0.5), Vec3::new(0.8, 0.1, 0.1));
    let ground = FLOOR.whole(1).paint(gray);
    let ball = Shape::sphere(Vec3::new(0.0, 0.0, 0.03), 0.195, 2).paint(red);
    let ball = ball.surface(Surface {
        roughness: 0.2,
        ..Surface::default()
    });
    let seen = floor_of(vec![solid(ground), solid(ball)], 64);
    let at = |x: usize, y: usize| seen.pixels[y * 64 + x];
    let (top, flat) = (at(32, 32), at(2, 2));
    assert!((top.height - 0.225).abs() < 1e-3 && (flat.height - 0.03).abs() < 1e-4);
    assert!((top.color - red).length() < 1e-4 && (flat.color - gray).length() < 1e-4);
    assert!((top.roughness - 0.2).abs() < 1e-4 && flat.normal.z > 0.999);
    // Halfway out, a ball's side leans 30°, to its left here.
    let side = at(32 - 7, 32).normal;
    assert!((side.x + 0.5).abs() < 0.06, "{side}");
    // Where the two meet, a pixel is a mix.
    let edge = (0..64).map(|x| at(x, 32).color.y);
    assert!(edge.into_iter().any(|green| green > 0.12 && green < 0.48));
}

#[test]
fn ground_from_above_repeats() {
    let bumps = |scale| Noise {
        scale,
        ..Noise::default()
    };
    let pieces = Pieces::Blocks {
        size: Vec3::new(0.25, 0.125, 1.0),
        up: None,
    };
    let mut pavers = Pattern::new(pieces, 0.03, 3);
    pavers.jitter = 0.3;
    pavers.warp = Some((bumps(9.0), 0.01));
    let ground = FLOOR
        .whole(1)
        .carved(pavers, 0.01)
        .bumpy(bumps(20.0), 0.002);
    let ground = ground.colored(pavers, vec![Vec3::splat(0.2), Vec3::splat(0.6)]);
    let grit = Leaves {
        over: ground.clone(),
        count: 3000,
        size: 0.02,
        droop: 0.0,
        vary: 0.4,
        seed: 1,
        lot: Some(FLOOR),
    };
    let seen = floor_of(vec![solid(ground), Part::Leaves(grit)], 128);
    // Across the tile's sides, colors and heights change no more than they do inside it.
    let step = |a: usize, b: usize| {
        let each = (0..128).map(|row| {
            let [a, b] = [a, b].map(|x| seen.pixels[row * 128 + x]);
            (a.color - b.color).length() + (a.height - b.height).abs() * 20.0
        });
        each.sum::<f32>()
    };
    let inside = (0..127).map(|x| step(x, x + 1)).fold(0.0, f32::max);
    assert!(step(127, 0) <= inside, "{} over {inside}", step(127, 0));
}

#[test]
fn hollows_settle_and_edges_wear() {
    let [dirt, worn] = [Vec3::X, Vec3::Y];
    let coat = |color| Coat {
        color,
        rough: Some(1.0),
    };
    let ground = FLOOR.whole(1);
    let block = Shape::block(Vec3::new(0.0, 0.0, 0.03), Vec3::new(0.5, 0.5, 0.1), 0.0, 2);
    let both = ground.with_also(&block).paint(Vec3::ZERO);
    let both = both
        .settled(coat(dirt), 0.05, 1.0)
        .worn(coat(worn), 0.05, 1.0);
    let seen = floor_of(vec![solid(both)], 100);
    let at = |x: usize| seen.pixels[50 * 100 + x];
    // Its side is at pixel 25: dirt lies by its foot and wear is on its rim, and neither is farther off.
    assert!(
        at(23).color.x > 0.5 && at(23).roughness > 0.8,
        "{:?}",
        at(23)
    );
    assert!(at(26).color.y > 0.2, "{:?}", at(26));
    assert!(at(10).color.length() < 1e-3 && at(45).color.length() < 1e-3);
}

#[test]
fn what_is_strewn_lands_and_keeps_apart() {
    let places = Strewn::apart(400, 0.08, 5);
    assert!(places.len() > 60, "{}", places.len());
    for (index, a) in places.iter().enumerate() {
        for b in &places[..index] {
            let way = (*a - *b).abs();
            assert!(way.min(Vec2::ONE - way).length() >= 0.08);
        }
    }
    let hill = FLOOR.whole(1).with_also(&Shape::sphere(Vec3::ZERO, 0.3, 2));
    let how = Strewn {
        places: vec![Vec2::ZERO],
        on: On::Top,
        vary: 0.0,
        turned: false,
        inset: None,
        onto: Some(hill),
        colors: vec![Vec3::X],
        seed: 0,
    };
    let stone = Shape::sphere(Vec3::ZERO, 0.01, 3);
    let (low, high) = FLOOR.strewn(&stone, &how).bounds();
    assert!(((low.z + high.z) / 2.0 - 0.3).abs() < 2e-3, "{low} {high}");
}

#[test]
fn every_noise_stays_within_one_and_repeats() {
    for grain in [Grain::Smooth, Grain::Ridged, Grain::Cells] {
        let noise = Noise {
            scale: 7.0,
            period: Some(1.0),
            grain,
            ..Noise::default()
        };
        let (mut low, mut high) = (f32::INFINITY, f32::NEG_INFINITY);
        for at in 0..2000 {
            let p = Vec3::new(at as f32 * 0.0137, at as f32 * 0.0071, 0.2);
            let value = noise.at(p);
            assert!((value - noise.at(p + Vec3::X)).abs() < 0.02, "{grain:?}");
            (low, high) = (low.min(value), high.max(value));
        }
        assert!(
            low >= -1.0 && high <= 1.0 && high - low > 0.9,
            "{grain:?} {low} {high}"
        );
    }
}
