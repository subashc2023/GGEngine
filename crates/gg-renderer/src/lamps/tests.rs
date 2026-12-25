use gg_core::math::Quat;

use super::*;
use crate::{Projection, RenderLight, RenderLightKind, Viewpoint};

fn point(position: Vec3) -> RenderLight {
    RenderLight {
        kind: RenderLightKind::Point,
        position,
        direction: Vec3::NEG_Z,
        color: Vec3::splat(10.0),
        range: Some(10.0),
        shadow_distance: Some(100.0),
        size: 0.0,
    }
}

/// `count` lamps along a street that the view looks down, a unit apart: the first behind the view.
fn street(count: usize) -> Vec<RenderLight> {
    (0..count)
        .map(|i| {
            let along = if i == 0 { 20.0 } else { -1.0 - i as f32 };
            point(Vec3::new((i % 2) as f32 * 4.0 - 2.0, 1.0, along))
        })
        .collect()
}

fn seen(eye: Vec3, origin: DVec3) -> Seen {
    let viewpoint = Viewpoint {
        position: eye.as_dvec3(),
        rotation: Quat::IDENTITY,
        projection: Projection::Perspective {
            fov: 1.0,
            near: 0.1,
        },
    };
    let clip_from_world = viewpoint.view_projection(1.0);
    Seen {
        clip_from_world,
        lod: LodView::new(&clip_from_world, [1000; 2]),
        eye,
        origin,
        exposure: 1.0,
        quality: ShadowQuality::High,
        cut: false,
    }
}

/// Plans and submits a frame of `lights` in which nothing that holds still changed, and `movers`
/// move.
fn frame(lamps: &mut Lamps, lights: &[RenderLight], seen: &Seen, movers: &[Vec4]) -> LampShadows {
    changed(lamps, lights, seen, movers, &[])
}

/// Likewise, where `still` came or went of what holds still.
fn changed(
    lamps: &mut Lamps,
    lights: &[RenderLight],
    seen: &Seen,
    movers: &[Vec4],
    still: &[Vec4],
) -> LampShadows {
    let mut gpu: Vec<_> = lights.iter().map(GpuLight::new).collect();
    let moved = Moved {
        still,
        moved: movers,
        movers,
        ..Moved::default()
    };
    lamps.plan(&mut gpu, seen, Some(moved), movers);
    lamps.commit();
    lamps.did()
}

/// A tile's clip space and the row shaders read put a point at one texel and depth, on each face,
/// and each point within a face's sides falls inside its guard.
#[test]
fn a_faces_shader_rows_are_its_clip_space() {
    let at = DVec3::new(3.0, 2.0, -1.0);
    let origin = DVec3::new(1.0, 0.0, 0.0);
    let shape = Shape {
        position: at,
        direction: Vec3::ZERO,
        tan: 1.0,
        range: 10.0,
        size: 0.0,
    };
    let held = Held {
        shape,
        last: shape,
        light: 0,
        side: 256,
        wish: 256,
        at: [[4, 6]; FACES],
        fresh: 0,
        urgent: 0,
        moving: 0,
        shown: true,
        ramp: 1.0,
        used: 0,
        moved: 0,
        asked: 0,
    };
    let place = shape.place(origin);
    for face in 0..FACES {
        let [right, up, ahead] = shape.axes(face);
        assert!(
            (right.cross(up) + ahead).length() < 1.0e-6,
            "face {face} is right-handed"
        );
        let read = GpuFace::new(&held, face, 1.0, origin);
        let tile = read.tile.to_le_bytes();
        assert_eq!(tile, [4, 6, 4, 0], "its first cell, and its side in cells");
        for (x, y) in [(0.0, 0.0), (1.0, 1.0), (-1.0, 0.5)] {
            let p = place + (ahead + right * x + up * y) * 3.0;
            // As `in_tile` in `shaders/shading.slang` has it.
            let off = p - read.place;
            let along = read.ahead.dot(off);
            assert!((along - 3.0).abs() < 1.0e-4);
            let texel = [read.right, read.down]
                .map(|way| (way.dot(off) / (along * read.spread) * 0.5 + 0.5) * 256.0);
            let clip = held.shape.clip(face, 256, origin) * p.extend(1.0);
            for (axis, drawn) in [clip.x, clip.y].into_iter().enumerate() {
                let inside = texel[axis];
                assert!(
                    (GUARD - 0.1..=256.1 - GUARD).contains(&inside),
                    "{face}: {inside}"
                );
                let drawn = (drawn / clip.w * 0.5 + 0.5) * 256.0;
                assert!((drawn - inside).abs() < 0.01, "{drawn} and {inside}");
            }
            assert!((clip.z / clip.w - NEAR / along).abs() < 1.0e-7);
        }
    }
}

/// Tiles never overlap, and one that doesn't fit takes nothing.
#[test]
fn tiles_take_cells_apart() {
    let mut cells = Cells::new(1024);
    let large = cells.take_all(3, 512).expect("room for three quarters");
    assert_eq!(&large[..3], &[[0, 0], [8, 0], [0, 8]]);
    assert!(cells.take_all(2, 512).is_none());
    let small = cells.take_all(6, 128).expect("room beside");
    assert!(small.iter().all(|at| at[0] >= 8 && at[1] >= 8), "{small:?}");
    assert_eq!(cells.take(256), Some([8, 8]));
}

/// A frame draws a new lamp's six tiles, and later ones none: not as the view moves, nor as the
/// origin does, nor as the lamp drifts by less than a millimeter.
#[test]
fn a_lamp_that_holds_still_is_drawn_once() {
    let mut lamps = Lamps::default();
    let lights = [point(Vec3::new(0.0, 0.0, -4.0))];
    let view = |x: f32| seen(Vec3::new(x, 0.0, 0.0), DVec3::ZERO);
    let first = frame(&mut lamps, &lights, &view(0.0), &[]);
    assert_eq!((first.casting, first.drawn), (1, 6));
    for step in 1..10 {
        let did = frame(&mut lamps, &lights, &view(step as f32 * 0.05), &[]);
        assert_eq!(
            (did.casting, did.drawn, did.moving),
            (1, 0, 0),
            "at step {step}"
        );
    }
    let origin = DVec3::new(100.0, 0.0, 0.0);
    let moved = [point(Vec3::new(-100.0, 0.0005, -4.0))];
    let there = seen(Vec3::new(-99.5, 0.0, 0.0), origin);
    assert_eq!(frame(&mut lamps, &moved, &there, &[]).drawn, 0);
    // A step draws them all again, in their places.
    let moved = [point(Vec3::new(-99.8, 0.0, -4.0))];
    assert_eq!(frame(&mut lamps, &moved, &there, &[]).drawn, 6);
}

/// The atlases outlast a lamp that blinks, whose tiles are drawn again as it lights.
#[test]
fn a_lamp_that_blinks_keeps_the_atlas() {
    let mut lamps = Lamps::default();
    let lights = [point(Vec3::new(0.0, 0.0, -4.0))];
    let view = seen(Vec3::ZERO, DVec3::ZERO);
    frame(&mut lamps, &lights, &view, &[]);
    assert!((0..MOST_IDLE).all(|_| !lamps.rest()));
    assert_eq!(lamps.did(), LampShadows::default());
    assert_eq!(frame(&mut lamps, &lights, &view, &[]).drawn, 6);
    assert!((0..MOST_IDLE).all(|_| !lamps.rest()));
    assert!(lamps.rest(), "none cast for long");
}

/// What moves is drawn into the tiles it's over, and into none once it has left.
#[test]
fn what_moves_is_drawn_over_the_tiles_under_it() {
    let mut lamps = Lamps::default();
    let lights = [point(Vec3::new(0.0, 0.0, -4.0))];
    let view = seen(Vec3::ZERO, DVec3::ZERO);
    frame(&mut lamps, &lights, &view, &[]);
    let under = Vec4::new(0.0, -3.0, -4.0, 0.3);
    assert_eq!(frame(&mut lamps, &lights, &view, &[under]).moving, 1);
    let between = Vec4::new(2.0, -2.0, -4.0, 0.3);
    assert_eq!(frame(&mut lamps, &lights, &view, &[between]).moving, 2);
    let far = Vec4::new(0.0, -30.0, -4.0, 0.3);
    assert_eq!(frame(&mut lamps, &lights, &view, &[far]).moving, 0);
    assert!(
        lamps.held.iter().all(|held| held.moving == 0),
        "it reads the still atlas again"
    );
}

/// Many lamps take their tiles over several frames, none past what a frame may draw.
#[test]
fn many_lamps_are_drawn_over_several_frames() {
    let mut lamps = Lamps::default();
    let lights: Vec<_> = (0..30)
        .map(|i| {
            point(Vec3::new(
                (i % 6) as f32 * 2.0 - 5.0,
                0.0,
                -4.0 - (i / 6) as f32,
            ))
        })
        .collect();
    let view = seen(Vec3::ZERO, DVec3::ZERO);
    let mut drawn = 0;
    let mut frames = 0;
    loop {
        let did = frame(&mut lamps, &lights, &view, &[]);
        assert!(did.drawn as usize <= MOST_FACES);
        drawn += did.drawn;
        frames += 1;
        assert!(frames < 100, "unsettled: {did:?}");
        if !did.settling {
            assert_eq!(did.casting, 30);
            break;
        }
    }
    assert!(
        drawn >= 180 && frames > 3,
        "{drawn} tiles in {frames} frames"
    );
    assert_eq!(frame(&mut lamps, &lights, &view, &[]).drawn, 0);
}

/// A cut draws every new lamp's shadow at once, however many there are, coarse where a frame
/// can't draw them all fine. Once nothing settles, nothing more is drawn.
#[test]
fn a_cut_shows_every_lamps_shadow_at_once() {
    let mut lamps = Lamps::default();
    let lights = street(96);
    let mut view = seen(Vec3::ZERO, DVec3::ZERO);
    view.cut = true;
    let first = frame(&mut lamps, &lights, &view, &[]);
    assert_eq!((first.casting, first.drawn), (96, 576));
    assert!(lamps.held.iter().all(|held| held.shown && held.ramp == 1.0));
    view.cut = false;
    let frames = (0..40).position(|_| !frame(&mut lamps, &lights, &view, &[]).settling);
    assert!(frames.is_some_and(|frames| frames < 24), "{frames:?}");
    assert!(lamps.held.iter().any(|held| held.side >= 256));
    assert_eq!(frame(&mut lamps, &lights, &view, &[]).drawn, 0);
}

/// Where the atlas can't hold every lamp's tiles as fine as they'd be, those near the view keep
/// finer ones than those far away, and those out of view the least.
#[test]
fn near_lamps_have_finer_tiles_than_far_ones() {
    let mut lamps = Lamps::default();
    let lights = street(96);
    let view = seen(Vec3::ZERO, DVec3::ZERO);
    for _ in 0..60 {
        frame(&mut lamps, &lights, &view, &[]);
    }
    let side = |light: usize| {
        let held = lamps.held.iter().find(|held| held.light == light as u32);
        held.expect("it casts").side
    };
    // The first is 2 units ahead, the last 95, and the one behind the view out of it.
    let sides = [side(1), side(95), side(0)];
    assert!(sides[0] >= 4 * sides[1] && sides[2] == CELL, "{sides:?}");
    let cells = |held: &Held| (held.side / CELL).pow(2) * FACES as u32;
    let taken = lamps.held.iter().map(cells).sum::<u32>();
    assert!((2048..=3840).contains(&taken), "of 4,096 cells: {taken}");
}

/// Lamps that move each frame, more than a frame draws the tiles of, hold up no other: a caster
/// that leaves takes its shadow with it, and a lamp that comes gains its own.
#[test]
fn lamps_that_move_hold_up_no_others() {
    for movers in [8, 40] {
        let mut lamps = Lamps::default();
        let view = seen(Vec3::ZERO, DVec3::ZERO);
        let lights = |step: usize, late: bool| {
            let mut lights = vec![point(Vec3::new(0.0, 0.0, -4.0))];
            lights.extend((0..movers).map(|i| {
                let across = (i % 8) as f32 * 2.0 - 8.0 + step as f32 * 0.05;
                point(Vec3::new(across, 2.0, -6.0 - (i / 8) as f32))
            }));
            // First of all, so that it moves the others among the lights.
            if late {
                lights.insert(0, point(Vec3::new(1.0, 1.0, -5.0)));
            }
            lights
        };
        for step in 0..60 {
            frame(&mut lamps, &lights(step, false), &view, &[]);
        }
        let still = |lamps: &Lamps, z: f64| {
            let held = |held: &&Held| held.shown && held.shape.position.z == z;
            lamps.held.iter().find(held).copied()
        };
        assert!(still(&lamps, -4.0).is_some_and(|held| held.fresh == held.all()));
        // It leaves from under the lamp that holds still.
        let left = [Vec4::new(0.0, -2.0, -4.0, 0.3)];
        changed(&mut lamps, &lights(60, true), &view, &[], &left);
        let drawn = |lamps: &Lamps| {
            [-4.0, -5.0].iter().all(|&z| {
                still(lamps, z).is_some_and(|held| held.fresh == held.all() && held.ramp > 0.0)
            })
        };
        let took = (61..121).position(|step| {
            let did = frame(&mut lamps, &lights(step, true), &view, &[]);
            assert!(did.drawn as usize <= MOST_FACES);
            drawn(&lamps)
        });
        assert!(took.is_some_and(|took| took < 16), "{movers}: {took:?}");
    }
}

/// Lamps that move from their first frame on all gain shadows, and each is drawn from a place it
/// was at not long ago. Eight right by the view are drawn in every frame, half as fine.
#[test]
fn lamps_that_always_moved_cast_in_turn() {
    let mut lamps = Lamps::default();
    let view = seen(Vec3::ZERO, DVec3::ZERO);
    let at = |i: usize, step: usize| {
        let across = (i % 12) as f32 * 2.0 - 11.0 + step as f32 * 0.1;
        Vec3::new(across, 0.0, -4.0 - (i / 12) as f32 * 2.0)
    };
    let mut did = LampShadows::default();
    for step in 0..100 {
        let lights: Vec<_> = (0..96).map(|i| point(at(i, step))).collect();
        did = frame(&mut lamps, &lights, &view, &[]);
        assert!(did.drawn as usize <= MOST_FACES);
    }
    assert_eq!((did.casting, did.wanted), (96, 96));
    // 48 tiles are 8 lamps', so 96 take turns of 12 frames.
    for held in lamps.held.iter().filter(|held| held.shown) {
        let behind = held.last.position.x - held.shape.position.x;
        assert!((0.0..1.3).contains(&behind), "{behind} units behind");
    }
    let mut lamps = Lamps::default();
    for step in 0..20 {
        let near = |i| at(i, step).with_z(-2.0);
        let lights: Vec<_> = (2..10).map(|i| point(near(i))).collect();
        did = frame(&mut lamps, &lights, &view, &[]);
    }
    assert_eq!((did.casting, did.drawn), (8, 48));
}
