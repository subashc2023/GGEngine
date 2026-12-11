//! Colliders' outlines and joints' lines, drawn where their entities draw.

use std::f32::consts::TAU;

use gg_core::math::{Mat4, Vec3, Vec4, libm};
use gg_renderer::{Draws, Line, Shaders};

use crate::interpolation::DrawnTransforms;
use crate::physics::capsule_shape;
use crate::tile_map::solid_boxes;
use crate::{
    BoxCollider2D, BoxCollider3D, CapsuleCollider3D, CircleCollider2D, Entity, Joint2D, Joint3D,
    SphereCollider3D, TileMap, Transform, World,
};

/// The color of colliders' outlines, linear: a light green, apart from the grid's darker axis.
pub(crate) const OUTLINE: Vec4 = Vec4::new(0.3, 1.0, 0.3, 1.0);

/// The color of joints' lines, linear: an orange, apart from the colliders' green.
const JOINT: Vec4 = Vec4::new(1.0, 0.55, 0.1, 1.0);

/// How wide colliders' outlines draw, in points: pixels of a window at a scale of 1.
const OUTLINE_WIDTH: f32 = 2.0;

/// Lines in a circle's outline, and in each ring of a sphere's or capsule's. They're round to
/// within a pixel up to some 800 pixels across.
const SEGMENTS: usize = 64;

/// A unit circle around the origin in the XY plane, from +X counterclockwise and back.
type Ring = [Vec3; SEGMENTS + 1];

fn ring() -> Ring {
    std::array::from_fn(|i| {
        let (sin, cos) = libm::sincosf(TAU * i as f32 / SEGMENTS as f32);
        Vec3::new(cos, sin, 0.0)
    })
}

/// A collider's outline, as the matrix that places its shape.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Outline {
    /// A [`BoxCollider2D`]'s: the unit square around the origin in its XY plane.
    Rect(Mat4),
    /// A [`CircleCollider2D`]'s: the unit circle in its XY plane.
    Circle(Mat4),
    /// A [`BoxCollider3D`]'s: the unit cube around the origin.
    Cuboid(Mat4),
    /// A [`SphereCollider3D`]'s: the unit sphere around the origin.
    Sphere(Mat4),
    /// A [`CapsuleCollider3D`]'s: what's within `radius` of the segment along Y from `-half` to
    /// `half`, which `placed` turns and moves.
    Capsule {
        placed: Mat4,
        radius: f32,
        half: f32,
    },
}

impl Outline {
    /// Whether it holds `point`, in the space its matrix places it in: a 2D shape holds none.
    fn holds(&self, point: Vec3) -> bool {
        let local = |placed: &Mat4| placed.inverse().transform_point3(point);
        match *self {
            Self::Rect(_) | Self::Circle(_) => false,
            Self::Cuboid(placed) => local(&placed).abs().max_element() <= 0.5,
            Self::Sphere(placed) => local(&placed).length() <= 1.0,
            Self::Capsule {
                placed,
                radius,
                half,
            } => {
                let at = local(&placed);
                (at - Vec3::Y * at.y.clamp(-half, half)).length() <= radius
            }
        }
    }
}

/// Draws into `draws` the outline of each 2D and 3D collider in `world` whose entity has a
/// [`Transform`], then each joint's lines.
///
/// - Outlines are 2 points wide in a window of `scale` pixels a point. They draw where
///   `drawn_transforms` draws their entity, with the entity's ID so a pick finds it. 2D colliders
///   come first.
/// - Each joint's [`lines_between`] draw next, with its own entity's ID. 2D joints come first.
/// - Lines use the engine's line shader, which `shaders` adds the first time any draw.
///
/// They draw over the view except where an opaque mesh is nearer. They aren't nudged toward the
/// camera. Sprites test depth without writing it, so an outline shows from behind a sprite like
/// from in front. A joint inside its bodies' meshes shows only where the meshes don't hide it.
///
/// A 3D collider holding `eye` is left out. `eye` is where a viewpoint with perspective is, from
/// the `drawn_transforms`' origin. Seen from inside, such as a first-person player's own collider,
/// the collider would span the view.
pub(crate) fn draw_colliders(
    world: &World,
    drawn_transforms: &DrawnTransforms<'_>,
    scale: f32,
    eye: Option<Vec3>,
    draws: &mut Draws,
    shaders: &mut Shaders,
) {
    let _zone = gg_core::zone!();
    let width = OUTLINE_WIDTH * scale;
    let ring = ring();
    let mut each = |outline: Outline, id| match outline {
        _ if eye.is_some_and(|eye| outline.holds(eye)) => {}
        Outline::Rect(placed) => draws.push_rect(shaders, placed, OUTLINE, width, id),
        outline => lines(outline, &ring, |placed, from, to| {
            let line = Line {
                from,
                to,
                color: OUTLINE,
                width,
            };
            draws.push_line(shaders, placed, line, id);
        }),
    };
    outlines_2d(world, drawn_transforms, &mut each);
    outlines_3d(world, drawn_transforms, &mut each);
    let mut joined = |from, to, id| {
        let line = Line {
            from,
            to,
            color: JOINT,
            width,
        };
        draws.push_line(shaders, Mat4::IDENTITY, line, id);
    };
    joint_lines_2d(world, drawn_transforms, &mut joined);
    joint_lines_3d(world, drawn_transforms, &mut joined);
}

/// Gives `each` the outline and entity ID of each [`BoxCollider2D`], [`CircleCollider2D`] and
/// [`TileMap`]'s solid rectangle on an entity with a [`Transform`], by table, then row.
fn outlines_2d(
    world: &World,
    drawn_transforms: &DrawnTransforms<'_>,
    each: &mut impl FnMut(Outline, u64),
) {
    let (Some(transform), boxed, round, tiled) = (
        world.component::<Transform>(),
        world.component::<BoxCollider2D>(),
        world.component::<CircleCollider2D>(),
        world.component::<TileMap>(),
    ) else {
        return;
    };
    for (index, table) in world.tables().iter().enumerate() {
        let boxes = boxed.and_then(|id| table.column::<BoxCollider2D>(id));
        let circles = round.and_then(|id| table.column::<CircleCollider2D>(id));
        let maps = tiled.and_then(|id| table.column::<TileMap>(id));
        if boxes.is_none() && circles.is_none() && maps.is_none() || !table.has(transform) {
            continue;
        }
        for (row, &entity) in table.entities().iter().enumerate() {
            let matrix = drawn_transforms.matrix(index, row);
            let id = world.id(entity).expect("a table's rows are alive").get();
            if let Some(boxes) = boxes {
                let BoxCollider2D { offset, size, .. } = boxes[row];
                let placed = matrix
                    * Mat4::from_translation(offset.extend(0.0))
                    * Mat4::from_scale(size.extend(1.0));
                each(Outline::Rect(placed), id);
            }
            if let Some(circles) = circles {
                let CircleCollider2D { offset, radius, .. } = circles[row];
                let (scales, rotation, _) = matrix.to_scale_rotation_translation();
                let middle = matrix.transform_point3(offset.extend(0.0));
                let radius = radius * scales.truncate().abs().max_element();
                let placed = Mat4::from_scale_rotation_translation(
                    Vec3::new(radius, radius, 1.0),
                    rotation,
                    middle,
                );
                each(Outline::Circle(placed), id);
            }
            if let Some(maps) = maps {
                for (middle, size) in solid_boxes(&maps[row], Vec3::ONE) {
                    let placed = matrix
                        * Mat4::from_translation(middle.extend(0.0))
                        * Mat4::from_scale(size.extend(1.0));
                    each(Outline::Rect(placed), id);
                }
            }
        }
    }
}

/// Gives `each` the outline and entity ID of each [`BoxCollider3D`], [`SphereCollider3D`] and
/// [`CapsuleCollider3D`] on an entity with a [`Transform`], by table, then row.
fn outlines_3d(
    world: &World,
    drawn_transforms: &DrawnTransforms<'_>,
    each: &mut impl FnMut(Outline, u64),
) {
    let (Some(transform), boxed, round, capsuled) = (
        world.component::<Transform>(),
        world.component::<BoxCollider3D>(),
        world.component::<SphereCollider3D>(),
        world.component::<CapsuleCollider3D>(),
    ) else {
        return;
    };
    for (index, table) in world.tables().iter().enumerate() {
        let boxes = boxed.and_then(|id| table.column::<BoxCollider3D>(id));
        let spheres = round.and_then(|id| table.column::<SphereCollider3D>(id));
        let capsules = capsuled.and_then(|id| table.column::<CapsuleCollider3D>(id));
        if boxes.is_none() && spheres.is_none() && capsules.is_none() || !table.has(transform) {
            continue;
        }
        for (row, &entity) in table.entities().iter().enumerate() {
            let matrix = drawn_transforms.matrix(index, row);
            let id = world.id(entity).expect("a table's rows are alive").get();
            if let Some(boxes) = boxes {
                let BoxCollider3D { offset, size, .. } = boxes[row];
                let placed = matrix * Mat4::from_translation(offset) * Mat4::from_scale(size);
                each(Outline::Cuboid(placed), id);
            }
            let (scales, rotation, _) = matrix.to_scale_rotation_translation();
            if let Some(spheres) = spheres {
                let SphereCollider3D { offset, radius, .. } = spheres[row];
                let middle = matrix.transform_point3(offset);
                let radius = radius * scales.abs().max_element();
                let placed =
                    Mat4::from_scale_rotation_translation(Vec3::splat(radius), rotation, middle);
                each(Outline::Sphere(placed), id);
            }
            if let Some(capsules) = capsules {
                let capsule = capsules[row];
                let middle = matrix.transform_point3(capsule.offset);
                let (radius, half) = capsule_shape(&capsule, scales);
                let placed = Mat4::from_rotation_translation(rotation, middle);
                each(
                    Outline::Capsule {
                        placed,
                        radius,
                        half,
                    },
                    id,
                );
            }
        }
    }
}

/// Gives `each` the [`lines_between`] of each [`Joint2D`] in `world`, with its entity's ID, in
/// query order.
fn joint_lines_2d(
    world: &World,
    drawn_transforms: &DrawnTransforms<'_>,
    each: &mut impl FnMut(Vec3, Vec3, u64),
) {
    for (entity, joint) in world.query::<(Entity, &Joint2D)>() {
        let id = world.id(entity).expect("found alive").get();
        let bodies = [joint.body_a, joint.body_b];
        let anchors = [joint.anchor_a.extend(0.0), joint.anchor_b.extend(0.0)];
        lines_between(world, drawn_transforms, bodies, anchors, id, each);
    }
}

/// Gives `each` the [`lines_between`] of each [`Joint3D`] in `world`, with its entity's ID, in
/// query order.
fn joint_lines_3d(
    world: &World,
    drawn_transforms: &DrawnTransforms<'_>,
    each: &mut impl FnMut(Vec3, Vec3, u64),
) {
    for (entity, joint) in world.query::<(Entity, &Joint3D)>() {
        let id = world.id(entity).expect("found alive").get();
        let bodies = [joint.body_a, joint.body_b];
        let anchors = [joint.anchor_a, joint.anchor_b];
        lines_between(world, drawn_transforms, bodies, anchors, id, each);
    }
}

/// Gives `each` a joint's lines in the world's space, with `id`, its entity's.
///
/// The lines go from where `drawn_transforms` draws its first body to its first anchor, second
/// anchor, and second body. `anchors` are in each body's space. There are no lines where either
/// body is gone or has no [`Transform`].
fn lines_between(
    world: &World,
    drawn_transforms: &DrawnTransforms<'_>,
    bodies: [Option<Entity>; 2],
    anchors: [Vec3; 2],
    id: u64,
    each: &mut impl FnMut(Vec3, Vec3, u64),
) {
    let transform = world.component::<Transform>();
    let matrix = |body: Option<Entity>| {
        let (table, row) = world.table_row(body?)?;
        let (table, row) = (table as usize, row as usize);
        world.tables()[table]
            .has(transform?)
            .then(|| drawn_transforms.matrix(table, row))
    };
    let (Some(a), Some(b)) = (matrix(bodies[0]), matrix(bodies[1])) else {
        return;
    };
    let points = [
        a.transform_point3(Vec3::ZERO),
        a.transform_point3(anchors[0]),
        b.transform_point3(anchors[1]),
        b.transform_point3(Vec3::ZERO),
    ];
    for pair in points.windows(2) {
        each(pair[0], pair[1], id);
    }
}

/// Gives `each` the lines `outline` draws with: the placing matrix and the ends in its space.
///
/// A rect has none, because it draws as one rect. A sphere is three rings. A capsule has rings
/// where the caps meet the side, the side's lines along X and Z, and the caps' arcs across them.
fn lines(outline: Outline, ring: &Ring, mut each: impl FnMut(Mat4, Vec3, Vec3)) {
    // A line from each of `points` to the next, each where `at` puts it.
    let mut join = |placed: Mat4, points: &[Vec3], at: &dyn Fn(Vec3) -> Vec3| {
        for pair in points.windows(2) {
            each(placed, at(pair[0]), at(pair[1]));
        }
    };
    let same = |point| point;
    match outline {
        Outline::Rect(_) => {}
        Outline::Circle(placed) => join(placed, ring, &same),
        Outline::Cuboid(placed) => {
            // Each corner is named by its bits, X's the lowest. An edge joins corners differing in
            // one bit.
            let corner = |bits: usize| {
                let half = |bit: usize| if bits & bit == 0 { -0.5 } else { 0.5 };
                Vec3::new(half(1), half(2), half(4))
            };
            for bit in [1, 2, 4] {
                for bits in (0..8).filter(|bits| bits & bit == 0) {
                    join(placed, &[corner(bits), corner(bits | bit)], &same);
                }
            }
        }
        Outline::Sphere(placed) => {
            join(placed, ring, &same);
            join(placed, ring, &|p| Vec3::new(0.0, p.x, p.y));
            join(placed, ring, &|p| Vec3::new(p.y, 0.0, p.x));
        }
        Outline::Capsule {
            placed,
            radius,
            half,
        } => {
            for y in [-half, half] {
                join(placed, ring, &|p| Vec3::new(p.x * radius, y, p.y * radius));
            }
            for side in [Vec3::X, Vec3::NEG_X, Vec3::Z, Vec3::NEG_Z] {
                let side = side * radius;
                join(
                    placed,
                    &[side - Vec3::Y * half, side + Vec3::Y * half],
                    &same,
                );
            }
            // The ring's upper half, from +X round to -X, arcs over the top. Its lower half arcs
            // over the bottom.
            let middle = SEGMENTS / 2;
            for (arc, y) in [(&ring[..=middle], half), (&ring[middle..], -half)] {
                join(placed, arc, &|p| {
                    Vec3::new(p.x * radius, y + p.y * radius, 0.0)
                });
                join(placed, arc, &|p| {
                    Vec3::new(0.0, y + p.y * radius, p.x * radius)
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use gg_core::math::{DVec3, Quat, Vec2};

    use super::*;
    use crate::interpolation::Past;
    use crate::placed::Placements;
    use crate::{BodyType, RigidBody3D};

    /// The lines of a shape's outline, in the space its matrix places them in.
    fn drawn(outline: Outline) -> Vec<(Vec3, Vec3)> {
        let mut found = Vec::new();
        lines(outline, &ring(), |placed, from, to| {
            assert_eq!(placed, Mat4::IDENTITY);
            found.push((from, to));
        });
        found
    }

    /// A cube's outline is its 12 unit edges between corners. A sphere's is three rings about its
    /// axes, every point a unit from the middle. A capsule's is two rings, four side lines and
    /// four cap arcs, every point a radius from its segment, every side reached. A rect has none.
    #[test]
    fn outlines_draw_as_their_shapes_lines() {
        let near = |a: f32, b: f32| (a - b).abs() < 1e-5;
        let cube = drawn(Outline::Cuboid(Mat4::IDENTITY));
        assert_eq!(cube.len(), 12);
        for (from, to) in &cube {
            assert!(near(from.distance(*to), 1.0), "{from} {to}");
            for end in [from, to] {
                assert_eq!(end.abs(), Vec3::splat(0.5), "a corner: {end}");
            }
        }
        let sphere = drawn(Outline::Sphere(Mat4::IDENTITY));
        assert_eq!(sphere.len(), 3 * SEGMENTS);
        for end in sphere.iter().flat_map(|(from, to)| [from, to]) {
            assert!(near(end.length(), 1.0), "{end}");
        }
        let (radius, half) = (0.5, 0.75);
        let capsule = Outline::Capsule {
            placed: Mat4::IDENTITY,
            radius,
            half,
        };
        let capsule = drawn(capsule);
        assert_eq!(capsule.len(), 2 * SEGMENTS + 4 + 4 * SEGMENTS / 2);
        let mut reach = [f32::MAX, f32::MIN];
        for end in capsule.iter().flat_map(|(from, to)| [from, to]) {
            let on_segment = Vec3::new(0.0, end.y.clamp(-half, half), 0.0);
            assert!(near(end.distance(on_segment), radius), "{end}");
            reach = [reach[0].min(end.y), reach[1].max(end.y)];
        }
        assert!(near(reach[0], -1.25) && near(reach[1], 1.25), "{reach:?}");
        assert!(drawn(Outline::Rect(Mat4::IDENTITY)).is_empty());
    }

    /// 2D outlines go where their entity draws, with its ID: boxes scale on each axis, circles by
    /// the larger of X and Y, entities with both get box first, parents carry children, and
    /// entities without a transform get none.
    #[test]
    fn colliders_2d_outline_where_their_entities_draw() {
        let mut world = World::default();
        let stretched = Transform {
            translation: DVec3::new(1.0, 2.0, 0.5),
            rotation: Quat::from_rotation_z(0.4),
            scale: Vec3::new(2.0, 0.5, 1.0),
        };
        let boxed = BoxCollider2D {
            offset: Vec2::new(0.25, -0.5),
            size: Vec2::new(1.5, 2.0),
            ..BoxCollider2D::default()
        };
        let round = CircleCollider2D {
            offset: Vec2::new(0.5, 1.0),
            radius: 0.75,
            ..CircleCollider2D::default()
        };
        let both = world.spawn((stretched, boxed, round));
        let parent = world.spawn(Transform {
            translation: DVec3::new(-3.0, 0.0, 0.0),
            ..Transform::IDENTITY
        });
        let child = world.spawn((Transform::IDENTITY, round));
        world.set_parent(child, Some(parent)).expect("no cycle");
        world.spawn(boxed);
        let past = Past::default();
        let placed = Placements::of(&world, &past, 1.0);
        let drawn_transforms =
            DrawnTransforms::new(&world, &past, &placed, 1.0, DVec3::ZERO).expect("transforms");
        let mut found = Vec::new();
        outlines_2d(&world, &drawn_transforms, &mut |outline, id| {
            found.push((outline, id))
        });
        let id = |entity| world.id(entity).expect("alive").get();
        let [
            (Outline::Rect(boxy), first),
            (Outline::Circle(ring), second),
            (Outline::Circle(carried), third),
        ] = found[..]
        else {
            panic!("{found:?}");
        };
        assert_eq!([first, second, third], [id(both), id(both), id(child)]);
        let near = |a: Vec3, b: Vec3| a.abs_diff_eq(b, 1e-5);
        let corner = boxy.transform_point3(Vec3::new(0.5, 0.5, 0.0));
        let entitys = stretched.matrix();
        assert!(near(
            corner,
            (entitys.transform_point3(DVec3::new(1.0, 0.5, 0.0))).as_vec3()
        ));
        let middle = ring.transform_point3(Vec3::ZERO);
        assert!(near(
            middle,
            (entitys.transform_point3(DVec3::new(0.5, 1.0, 0.0))).as_vec3()
        ));
        for axis in [Vec3::X, Vec3::Y] {
            let reach = ring.transform_point3(axis).distance(middle);
            assert!((reach - 1.5).abs() < 1e-5, "{reach}");
        }
        let middle = carried.transform_point3(Vec3::ZERO);
        assert!(near(middle, Vec3::new(-2.5, 1.0, 0.0)), "{middle}");
        let reach = carried.transform_point3(Vec3::X).distance(middle);
        assert!((reach - 0.75).abs() < 1e-5, "{reach}");
    }

    /// 3D outlines go where their entity draws, with its ID: boxes scale per axis, spheres by the
    /// largest, capsules along Y and by the larger of X and Z, and entities with all three get all
    /// three in order.
    #[test]
    fn colliders_3d_outline_where_their_entities_draw() {
        let mut world = World::default();
        let turned = Quat::from_rotation_x(0.4) * Quat::from_rotation_y(0.7);
        let stretched = Transform {
            translation: DVec3::new(1.0, 2.0, 0.5),
            rotation: turned,
            scale: Vec3::new(2.0, 0.5, 1.5),
        };
        let boxed = BoxCollider3D {
            offset: Vec3::new(0.25, -0.5, 0.5),
            size: Vec3::new(1.5, 2.0, 0.5),
            ..BoxCollider3D::default()
        };
        let round = SphereCollider3D {
            offset: Vec3::new(0.5, 1.0, -1.0),
            radius: 0.75,
            ..SphereCollider3D::default()
        };
        let capsuled = CapsuleCollider3D {
            offset: Vec3::new(0.0, 1.0, 0.0),
            height: 6.0,
            radius: 0.5,
            ..CapsuleCollider3D::default()
        };
        let all = world.spawn((stretched, boxed, round, capsuled));
        world.spawn(boxed);
        let past = Past::default();
        let placed = Placements::of(&world, &past, 1.0);
        let drawn_transforms =
            DrawnTransforms::new(&world, &past, &placed, 1.0, DVec3::ZERO).expect("transforms");
        let mut found = Vec::new();
        outlines_3d(&world, &drawn_transforms, &mut |outline, id| {
            found.push((outline, id))
        });
        let id = world.id(all).expect("alive").get();
        let [
            (Outline::Cuboid(cube), first),
            (Outline::Sphere(sphere), second),
            (
                Outline::Capsule {
                    placed: capsule,
                    radius,
                    half,
                },
                third,
            ),
        ] = found[..]
        else {
            panic!("{found:?}");
        };
        assert_eq!([first, second, third], [id; 3]);
        let near = |a: Vec3, b: Vec3| a.abs_diff_eq(b, 1e-5);
        let entitys = stretched.matrix();
        let corner = cube.transform_point3(Vec3::splat(0.5));
        let want = entitys.transform_point3(DVec3::new(1.0, 0.5, 0.75));
        assert!(near(corner, want.as_vec3()), "{corner} {want}");
        let middle = sphere.transform_point3(Vec3::ZERO);
        assert!(near(
            middle,
            entitys.transform_point3(round.offset.as_dvec3()).as_vec3()
        ));
        for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
            let reach = sphere.transform_point3(axis).distance(middle);
            assert!((reach - 1.5).abs() < 1e-5, "{reach}");
        }
        let middle = capsule.transform_point3(Vec3::ZERO);
        assert!(near(
            middle,
            entitys
                .transform_point3(capsuled.offset.as_dvec3())
                .as_vec3()
        ));
        assert!((radius - 1.0).abs() < 1e-6 && (half - 0.5).abs() < 1e-6);
        let along = capsule.transform_vector3(Vec3::Y);
        assert!(near(along, turned * Vec3::Y), "{along}");
    }

    /// A joint's lines run from its first body to its anchor there, on to its second anchor, and
    /// to its second body, with the joint's entity's ID. A joint naming a body gone has no lines.
    #[test]
    fn a_joints_lines_go_from_its_bodies_to_its_anchors() {
        let mut world = World::default();
        let post = |world: &mut World, at: Vec3| {
            let at = Transform::from_translation(at.as_dvec3());
            let body = RigidBody3D {
                body_type: BodyType::Static,
                ..RigidBody3D::default()
            };
            world.spawn((at, body, BoxCollider3D::default()))
        };
        let crate_at = |world: &mut World, at: Vec3, rotation: Quat| {
            let at = Transform {
                translation: at.as_dvec3(),
                rotation,
                ..Transform::IDENTITY
            };
            world.spawn((at, RigidBody3D::default(), BoxCollider3D::default()))
        };
        let join = |world: &mut World, a: Entity, b: Entity, joint: Joint3D| {
            world.spawn(Joint3D {
                body_a: Some(a),
                body_b: Some(b),
                ..joint
            })
        };
        let a = post(&mut world, Vec3::new(0.0, 4.0, 0.0));
        let b = crate_at(
            &mut world,
            Vec3::new(2.0, 1.0, 0.0),
            Quat::from_rotation_z(0.5),
        );
        let joint = Joint3D {
            anchor_a: Vec3::new(0.5, 0.0, 0.0),
            anchor_b: Vec3::new(0.0, 0.5, 0.0),
            ..Joint3D::default()
        };
        let jointed = join(&mut world, a, b, joint);
        let gone = crate_at(&mut world, Vec3::ZERO, Quat::IDENTITY);
        join(&mut world, a, gone, joint);
        world.despawn(gone).expect("alive");
        let past = Past::default();
        let placed = Placements::of(&world, &past, 1.0);
        let drawn_transforms =
            DrawnTransforms::new(&world, &past, &placed, 1.0, DVec3::ZERO).expect("transforms");
        let mut found = Vec::new();
        joint_lines_3d(&world, &drawn_transforms, &mut |from, to, id| {
            found.push((from, to, id))
        });
        let id = world.id(jointed).expect("alive").get();
        let b_transform = *world.get::<Transform>(b).expect("alive");
        let anchored_b = b_transform
            .matrix()
            .transform_point3(joint.anchor_b.as_dvec3())
            .as_vec3();
        let points = [
            Vec3::new(0.0, 4.0, 0.0),
            Vec3::new(0.5, 4.0, 0.0),
            anchored_b,
            Vec3::new(2.0, 1.0, 0.0),
        ];
        let want: Vec<_> = points
            .windows(2)
            .map(|pair| (pair[0], pair[1], id))
            .collect();
        assert_eq!(found, want);
    }
}
