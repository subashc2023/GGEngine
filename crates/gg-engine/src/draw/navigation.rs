//! Navigation overlays: baked navmesh polygon outlines, flow-field arrows, and agents' paths.

use gg_core::math::{Mat4, Vec3, Vec4};
use gg_renderer::{Draws, Line, Shaders};

use crate::interpolation::DrawnTransforms;
use crate::navigation::{NavView, to_world, view};
use crate::{NavAgent, Transform, World};

/// Polygons' linear color: sky blue, apart from colliders' green.
const POLYGONS: Vec4 = Vec4::new(0.1, 0.55, 1.0, 1.0);

/// Paths' linear color: amber, over the blue.
const PATHS: Vec4 = Vec4::new(1.0, 0.5, 0.05, 1.0);

/// Line width in points, like colliders' outlines.
const WIDTH: f32 = 2.0;

/// How far above floors lines draw, to show over their meshes.
const LIFT: Vec3 = Vec3::new(0.0, 0.04, 0.0);

/// How far each way of a destination its mark reaches, in units.
const MARK: f32 = 0.2;

/// Flow fields' linear color: mint, apart from paths' amber.
const FIELDS: Vec4 = Vec4::new(0.2, 1.0, 0.6, 1.0);

/// At most about how many arrows a flow field draws: it draws every few cells past it.
const ARROWS: u32 = 2500;

/// The polygons of the navmesh `world` holds, and the lines that outline them, as
/// [`draw_navigation`] draws them, for tests of what draws.
#[cfg(test)]
pub(crate) fn outlines_of(world: &World) -> Option<(usize, usize)> {
    let nav = view(world)?;
    if !nav.has_mesh() {
        return None;
    }
    let polygons = nav.polygons();
    let mut lines = 0;
    for polygon in 0..polygons as u32 {
        outline(&nav, polygon, |_, _| lines += 1);
    }
    Some((polygons, lines))
}

/// Draws the navmesh and each agent's path.
///
/// - The navmesh is each polygon's outline along its cells' floors, picked as the volume's entity.
///   A 2D navmesh's lie in the XY plane, a little toward the camera.
/// - Each flow field agents followed at the last step is arrows down it, every few cells, also
///   picked as the volume's entity.
/// - An agent's path runs from where `drawn_transforms` has the agent through the corners it has
///   left. Its destination is marked by a diamond. The path is picked as the agent.
///
/// Lines are [`WIDTH`] points wide at `scale` pixels a point, a little above the floor. `shaders`
/// adds the line shader on first use.
pub(crate) fn draw_navigation(
    world: &World,
    drawn_transforms: &DrawnTransforms<'_>,
    scale: f32,
    draws: &mut Draws,
    shaders: &mut Shaders,
) {
    let _zone = gg_core::zone!();
    let Some(nav) = view(world) else {
        return;
    };
    let width = WIDTH * scale;
    let from_origin = Mat4::from_translation(-drawn_transforms.origin().as_vec3());
    let flat = nav.flat();
    // A 2D navmesh's lines lie in the XY plane, toward the camera from the sprites at z 0.
    let lift = if flat {
        Vec3::new(0.0, 0.0, LIFT.y)
    } else {
        LIFT
    };
    let mut line = |from: Vec3, to: Vec3, color: Vec4, id: u64| {
        let line = Line {
            from: from + lift,
            to: to + lift,
            color,
            width,
        };
        // The navmesh is the world's, in `f32`, drawn from the frame's origin.
        draws.push_line(shaders, from_origin, line, id);
    };
    if !nav.has_mesh() {
        return;
    }
    let volume = nav.volume();
    for polygon in 0..nav.polygons() as u32 {
        outline(&nav, polygon, |from, to| {
            let (from, to) = if flat {
                (to_world(from), to_world(to))
            } else {
                (from, to)
            };
            line(from, to, POLYGONS, volume);
        });
    }
    arrows(&nav, |from, to| {
        let (from, to) = if flat {
            (to_world(from), to_world(to))
        } else {
            (from, to)
        };
        line(from, to, FIELDS, volume);
    });
    let (Some(transform), Some(agents)) = (
        world.component::<Transform>(),
        world.component::<NavAgent>(),
    ) else {
        return;
    };
    for (index, table) in world.tables().iter().enumerate() {
        let Some(column) = table.column::<NavAgent>(agents) else {
            continue;
        };
        if !table.has(transform) {
            continue;
        }
        for (row, (&entity, agent)) in table.entities().iter().zip(column).enumerate() {
            let left = agent
                .corners
                .get(agent.corner as usize..)
                .unwrap_or_default();
            let (Some(first), Some(&last)) = (left.first(), left.last()) else {
                continue;
            };
            let id = world.id(entity).expect("a table's rows are alive").get();
            let (at, _) = drawn_transforms.position_rotation(index, row);
            let at = at.as_vec3();
            let mut from = if flat {
                Vec3::new(at.x, at.y, 0.0)
            } else {
                Vec3::new(at.x, nav.floor_under(at).unwrap_or(first.y), at.z)
            };
            for &corner in left {
                line(from, corner, PATHS, id);
                from = corner;
            }
            let ways = if flat {
                [Vec3::X, Vec3::Y, Vec3::NEG_X, Vec3::NEG_Y]
            } else {
                [Vec3::X, Vec3::Z, Vec3::NEG_X, Vec3::NEG_Z]
            };
            let ways = ways.map(|way| last + way * MARK);
            for (i, &point) in ways.iter().enumerate() {
                line(point, ways[(i + 1) % ways.len()], PATHS, id);
            }
        }
    }
}

/// Gives `each` the lines of `nav`'s active flow fields' arrows: one every few cells, down each
/// field, on each floor the field reaches there.
fn arrows(nav: &NavView<'_>, mut each: impl FnMut(Vec3, Vec3)) {
    let Some((_, cell_size, _, width, depth)) = nav.grid() else {
        return;
    };
    let places = u64::from(width) * u64::from(depth);
    let mut stride = 1;
    while places / u64::from(stride * stride) > u64::from(ARROWS) {
        stride += 1;
    }
    let length = stride as f32 * cell_size * 0.7;
    nav.for_each_field_way(stride, |middle, way| {
        let way = Vec3::new(way.x, 0.0, way.y) * length;
        let (tail, head) = (middle - way * 0.5, middle + way * 0.5);
        each(tail, head);
        let side = Vec3::new(-way.z, 0.0, way.x) * 0.25;
        each(head, head - way * 0.35 + side);
        each(head, head - way * 0.35 - side);
    });
}

/// Gives `each` the lines outlining polygon `polygon`.
///
/// The lines run along each edge from grid corner to grid corner, at the cells' floors. Between two
/// cells, a line is halfway between their floors. A run rising evenly, such as a flat floor or
/// ramp, is one line.
fn outline(nav: &NavView<'_>, polygon: u32, mut each: impl FnMut(Vec3, Vec3)) {
    let Some((min, _, cell_height, _, _)) = nav.grid() else {
        return;
    };
    let [x, z, width, depth] = nav.polygon(polygon);
    // Each edge, -X, +Z, +X and -Z: its length in cells, and its cell and grid corner at a step.
    for edge in 0..4 {
        let length = if edge % 2 == 0 { depth } else { width };
        let cell = |k: u32| match edge {
            0 => (x, z + k),
            1 => (x + k, z + depth - 1),
            2 => (x + width - 1, z + k),
            _ => (x + k, z),
        };
        let corner = |k: u32| match edge {
            0 => [x, z + k],
            1 => [x + k, z + depth],
            2 => [x + width, z + k],
            _ => [x + k, z],
        };
        // Twice the floor at each grid corner along the edge, in levels, so halves are whole.
        let twice = |k: u32| {
            let below = |k: u32| {
                let (cx, cz) = cell(k);
                nav.polygon_floor(polygon, cx, cz)
            };
            match k {
                0 => 2 * below(0),
                k if k == length => 2 * below(length - 1),
                k => below(k - 1) + below(k),
            }
        };
        let point = |k: u32, twice: i32| {
            let across = nav.corner(corner(k));
            let y = min.y + twice as f32 * 0.5 * cell_height;
            Vec3::new(across.x, y, across.y)
        };
        let (mut start, mut start_twice) = (0, twice(0));
        let mut last = start_twice;
        let mut rise = None;
        for k in 1..=length {
            let height = twice(k);
            let step = height - last;
            match rise {
                None => rise = Some(step),
                Some(rise_by) if rise_by == step => {}
                Some(_) => {
                    each(point(start, start_twice), point(k - 1, last));
                    (start, start_twice) = (k - 1, last);
                    rise = Some(step);
                }
            }
            last = height;
        }
        each(point(start, start_twice), point(length, last));
    }
}
