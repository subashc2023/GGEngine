//! A camera's ray through a window pixel, and the pixel where it shows a point.

use gg_core::math::{DVec3, Quat, Vec3, libm};
use gg_renderer::{Projection, Viewpoint, Viewport};

use super::Context;
use crate::Ray;

impl Context {
    /// The ray from the view's camera through `pixel`: the cursor as a point in the world.
    ///
    /// The ray is for [`World::cast_ray`](crate::WorldPhysics::cast_ray) or [`Ray::meets_plane`].
    /// It is unlimited and goes through every collider.
    ///
    /// - `pixel` is in the main window's physical pixels from its top left, like
    ///   [`Input::cursor`](crate::Input::cursor) and
    ///   [`Event::CursorMoved`](crate::Event::CursorMoved) give.
    /// - It reads the viewpoint and [`view`](Self::view) that the last frame handed off drew with.
    ///   So a viewpoint set since, or a camera moved by a tick since, shows from the next frame. In
    ///   a development build the view may be a panel of the editor's window, or seen from the
    ///   viewport's viewpoint, as drawn.
    /// - A perspective ray starts at the camera and goes through the pixel. An orthographic ray
    ///   starts at the pixel's point on the near plane and goes the way the camera faces.
    ///
    /// `None` outside the view (including a `pixel` that isn't a number), before a frame has
    /// drawn, and in replays.
    pub fn ray(&self, pixel: [f64; 2]) -> Option<Ray> {
        through(&self.view.drawn?, self.view.area?, pixel)
    }

    /// The window pixel where the view shows `point`: where a marker over an entity goes.
    ///
    /// The pixel is in the same terms [`ray`](Self::ray) reads. It's given whether the point is
    /// hidden or not, and it may be past the view's edges.
    ///
    /// `None` for a point nearer than the near plane, behind the camera, or outside an
    /// orthographic view's depth. Also `None` wherever `ray` has none.
    pub fn world_to_screen(&self, point: DVec3) -> Option<[f64; 2]> {
        onto(&self.view.drawn?, self.view.area?, point)
    }

    /// Where the view shows `point`, as the tool API's `world_to_screen` answers it.
    ///
    /// `None` wherever [`ray`](Self::ray) has none.
    #[cfg(feature = "dev")]
    pub(crate) fn sighting(&self, point: DVec3) -> Option<Sighting> {
        let (viewpoint, view) = (self.view.drawn?, self.view.area?);
        let [left, top] = view.origin.map(f64::from);
        let [width, height] = view.size.map(f64::from);
        let at = onto(&viewpoint, view, point).map(|[x, y]| [x - left, y - top]);
        let inside = |[x, y]: &[f64; 2]| (0.0..width).contains(x) && (0.0..height).contains(y);
        Some(Sighting {
            at: at.filter(inside),
            turn: turn(&viewpoint, point),
            distance: point.distance(viewpoint.position),
        })
    }
}

/// Where the view shows a point.
#[cfg(feature = "dev")]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Sighting {
    /// Its pixel from the view's top left, inside the view.
    pub(crate) at: Option<[f64; 2]>,
    /// How far the camera turns right and up to face it, in radians. None without perspective.
    pub(crate) turn: Option<[f64; 2]>,
    /// Its distance from the camera, in units.
    pub(crate) distance: f64,
}

/// Where `point` is, seen from `viewpoint`: right, up and back, in `f64`.
fn seen(viewpoint: &Viewpoint, point: DVec3) -> DVec3 {
    viewpoint.rotation.as_dquat().inverse() * (point - viewpoint.position)
}

/// The window pixel where a view at `view`, from `viewpoint`, shows `point`.
///
/// This is the inverse of [`through`].
fn onto(viewpoint: &Viewpoint, view: Viewport, point: DVec3) -> Option<[f64; 2]> {
    if !viewpoint.projection.projects() || view.size.contains(&0) {
        return None;
    }
    let local = seen(viewpoint, point);
    let depth = -local.z;
    let aspect = f64::from(view.aspect());
    // Half the view's height in world units, at the point's depth.
    let half = match viewpoint.projection {
        Projection::Perspective { fov, near } => {
            (depth >= f64::from(near)).then(|| depth * f64::from(libm::tanf(fov * 0.5)))?
        }
        Projection::Orthographic { height, near, far } => {
            let (near, far) = (f64::from(near.min(far)), f64::from(near.max(far)));
            (near..=far)
                .contains(&depth)
                .then_some(f64::from(height) * 0.5)?
        }
    };
    // From -1 at the view's left and bottom to 1 at its right and top, as `through` reads them.
    let across = local.x / (half * aspect);
    let up = local.y / half;
    let [left, top] = view.origin.map(f64::from);
    let [width, height] = view.size.map(f64::from);
    let pixel = [
        left + (across + 1.0) * 0.5 * width,
        top + (1.0 - up) * 0.5 * height,
    ];
    pixel.iter().all(|x| x.is_finite()).then_some(pixel)
}

/// How far a camera at `viewpoint` turns right and up to face `point`, in radians.
#[cfg(feature = "dev")]
fn turn(viewpoint: &Viewpoint, point: DVec3) -> Option<[f64; 2]> {
    let Projection::Perspective { .. } = viewpoint.projection else {
        return None;
    };
    let local = seen(viewpoint, point);
    let right = libm::atan2(local.x, -local.z);
    let up = libm::atan2(local.y, libm::hypot(local.x, local.z));
    let turn = [right, up];
    turn.iter().all(|x| x.is_finite()).then_some(turn)
}

/// The ray from `viewpoint` through `pixel` of a view at `view` in the window.
fn through(viewpoint: &Viewpoint, view: Viewport, pixel: [f64; 2]) -> Option<Ray> {
    let [left, top] = view.origin.map(f64::from);
    let [width, height] = view.size.map(f64::from);
    let [x, y] = [pixel[0] - left, pixel[1] - top];
    // This also rejects a NaN, because no range contains one.
    let inside = (0.0..width).contains(&x) && (0.0..height).contains(&y);
    if !inside || !viewpoint.projection.projects() {
        return None;
    }
    // From -1 at the view's left and bottom to 1 at its right and top.
    let across = (x / width * 2.0 - 1.0) as f32;
    let up = (1.0 - y / height * 2.0) as f32;
    let aspect = view.aspect();
    let (origin, direction) = match viewpoint.projection {
        Projection::Perspective { fov, .. } => {
            let half = libm::tanf(fov * 0.5);
            let direction = Vec3::new(across * half * aspect, up * half, -1.0);
            (viewpoint.position, direction)
        }
        Projection::Orthographic { height, near, far } => {
            let half = height * 0.5;
            let on_plane = Vec3::new(across * half * aspect, up * half, -near.min(far));
            let origin = viewpoint.position + rotated(viewpoint.rotation, on_plane);
            (origin, Vec3::NEG_Z)
        }
    };
    Some(Ray::new(origin, viewpoint.rotation * direction))
}

/// `vector` turned by `rotation`, in `f64`.
fn rotated(rotation: Quat, vector: Vec3) -> DVec3 {
    (rotation * vector).as_dvec3()
}

#[cfg(test)]
mod tests {
    use gg_core::math::Vec3;

    use super::*;

    fn view(origin: [u32; 2], size: [u32; 2]) -> Viewport {
        Viewport { origin, size }
    }

    fn perspective(position: DVec3, rotation: Quat) -> Viewpoint {
        Viewpoint {
            position,
            rotation,
            projection: Projection::Perspective {
                fov: std::f32::consts::FRAC_PI_2,
                near: 0.1,
            },
        }
    }

    fn close(a: Vec3, b: Vec3) -> bool {
        a.abs_diff_eq(b, 1e-5)
    }

    /// The middle of a perspective view goes straight ahead from the camera.
    ///
    /// Its edges go as far aside as the field of view says, wider across by the aspect ratio.
    #[test]
    fn perspective_rays_start_at_the_camera_through_the_pixel() {
        let eye = DVec3::new(1.0, 2.0, 3.0);
        let seen = perspective(eye, Quat::IDENTITY);
        let window = view([0, 0], [200, 100]);
        let middle = through(&seen, window, [100.0, 50.0]).expect("the middle");
        assert_eq!(middle.origin, eye);
        assert!(
            close(middle.direction.normalize(), Vec3::NEG_Z),
            "{middle:?}"
        );
        assert_eq!(middle.max_distance, f32::INFINITY);
        // A right-angle field of view: tan 45 degrees is 1 at the top, 2 at the right.
        let corner = through(&seen, window, [0.0, 0.0]).expect("top left");
        let want = Vec3::new(-2.0, 1.0, -1.0).normalize();
        assert!(close(corner.direction.normalize(), want), "{corner:?}");
        // Turned a quarter left about Y, it looks down -X.
        let left = perspective(eye, Quat::from_rotation_y(std::f32::consts::FRAC_PI_2));
        let ahead = through(&left, window, [100.0, 50.0]).expect("the middle");
        assert!(close(ahead.direction.normalize(), Vec3::NEG_X), "{ahead:?}");
    }

    /// An orthographic view's rays are parallel, from the pixel's point on the near plane.
    #[test]
    fn orthographic_rays_start_at_the_pixel_on_the_near_plane() {
        let seen = Viewpoint {
            position: DVec3::new(10.0, 20.0, 30.0),
            rotation: Quat::IDENTITY,
            projection: Projection::Orthographic {
                height: 4.0,
                near: -1.0,
                far: 1.0,
            },
        };
        let window = view([0, 0], [200, 100]);
        let middle = through(&seen, window, [100.0, 50.0]).expect("the middle");
        // The near plane of -1 is a unit behind the camera.
        assert_eq!(middle.origin, DVec3::new(10.0, 20.0, 31.0));
        assert_eq!(middle.direction, Vec3::NEG_Z);
        // Four units from bottom to top, eight across.
        let corner = through(&seen, window, [200.0 - 1e-9, 0.0]).expect("top right");
        assert!(
            corner
                .origin
                .abs_diff_eq(DVec3::new(14.0, 22.0, 31.0), 1e-6),
            "{corner:?}"
        );
        assert_eq!(corner.direction, Vec3::NEG_Z);
        let ground = middle.meets_plane(DVec3::new(0.0, 0.0, 5.0), Vec3::Z);
        assert_eq!(ground, Some(DVec3::new(10.0, 20.0, 5.0)));
        // Turned a quarter about X to look down, +Y up the screen is -Z in the world.
        let down = Viewpoint {
            rotation: Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
            ..seen
        };
        let top = through(&down, window, [100.0, 0.0]).expect("the top");
        assert!(close(top.direction, Vec3::NEG_Y), "{top:?}");
        let hit = top.meets_plane(DVec3::ZERO, Vec3::Y).expect("the ground");
        assert!(hit.abs_diff_eq(DVec3::new(10.0, 0.0, 28.0), 1e-4), "{hit}");
    }

    /// A view offset from the window's corner, like a dock panel, reads pixels from its own corner.
    ///
    /// Pixels outside the view, or that aren't numbers, have no ray.
    #[test]
    fn a_view_offset_in_the_window_reads_its_own_pixels() {
        let seen = perspective(DVec3::ZERO, Quat::IDENTITY);
        let panel = view([300, 40], [200, 100]);
        let middle = through(&seen, panel, [400.0, 90.0]).expect("the middle");
        assert!(
            close(middle.direction.normalize(), Vec3::NEG_Z),
            "{middle:?}"
        );
        let corner = through(&seen, panel, [300.0, 40.0]).expect("its top left");
        assert!(
            corner.direction.x < 0.0 && corner.direction.y > 0.0,
            "{corner:?}"
        );
        for outside in [
            [299.9, 90.0],
            [500.0, 90.0],
            [400.0, 39.9],
            [400.0, 140.0],
            [5.0, 5.0],
            [f64::NAN, 90.0],
        ] {
            assert_eq!(through(&seen, panel, outside), None, "{outside:?}");
        }
    }

    /// A projection that can't project has no ray, rather than a bad one.
    #[test]
    fn a_projection_that_cannot_project_has_no_ray() {
        let seen = Viewpoint {
            projection: Projection::Perspective {
                fov: 0.0,
                near: 0.1,
            },
            ..Viewpoint::default()
        };
        assert_eq!(through(&seen, view([0, 0], [10, 10]), [5.0, 5.0]), None);
    }

    /// A point projects onto the pixel whose ray goes through it.
    ///
    /// This holds in either projection, in a view offset in the window. A point behind the camera
    /// or out of an orthographic view's depth projects onto no pixel.
    #[test]
    fn points_project_onto_the_pixels_whose_rays_meet_them() {
        let turned = Quat::from_rotation_y(0.4) * Quat::from_rotation_x(-0.3);
        let panel = view([300, 40], [200, 100]);
        let ortho = Viewpoint {
            position: DVec3::new(10.0, 20.0, 30.0),
            rotation: turned,
            projection: Projection::Orthographic {
                height: 4.0,
                near: -1.0,
                far: 5.0,
            },
        };
        for seen in [perspective(DVec3::new(1.0, 2.0, 3.0), turned), ortho] {
            for pixel in [[400.0, 90.0], [310.5, 41.0], [480.0, 130.25]] {
                let ray = through(&seen, panel, pixel).expect("inside the view");
                let point = ray.origin + ray.direction.normalize().as_dvec3() * 3.0;
                let back = onto(&seen, panel, point).expect("in front");
                let near = (back[0] - pixel[0]).abs() < 1e-3 && (back[1] - pixel[1]).abs() < 1e-3;
                assert!(near, "{pixel:?} came back as {back:?}");
            }
            let behind = seen.position + (seen.rotation * Vec3::Z).as_dvec3() * 10.0;
            assert_eq!(onto(&seen, panel, behind), None);
        }
        // A point off to the side still has its pixel, past the view's edge.
        let ahead = perspective(DVec3::ZERO, Quat::IDENTITY);
        let aside = onto(
            &ahead,
            view([0, 0], [200, 100]),
            DVec3::new(-5.0, 0.0, -1.0),
        );
        assert!(aside.is_some_and(|[x, _]| x < 0.0), "{aside:?}");
    }

    /// A camera turns right and up by the angles to a point, about its own axes.
    ///
    /// To a point behind it, the camera turns about a half turn. Without perspective it has no
    /// turn.
    #[cfg(feature = "dev")]
    #[test]
    fn a_camera_turns_by_the_angles_to_a_point() {
        use std::f64::consts::{FRAC_PI_4, PI};
        let eye = DVec3::new(1.0, 2.0, 3.0);
        let seen = perspective(eye, Quat::IDENTITY);
        let [right, up] = turn(&seen, eye + DVec3::new(1.0, 0.0, -1.0)).expect("a turn");
        assert!(
            (right - FRAC_PI_4).abs() < 1e-9 && up.abs() < 1e-9,
            "{right} {up}"
        );
        let [right, up] = turn(&seen, eye + DVec3::new(0.0, 1.0, -1.0)).expect("a turn");
        assert!(
            right.abs() < 1e-9 && (up - FRAC_PI_4).abs() < 1e-9,
            "{right} {up}"
        );
        let [right, _] = turn(&seen, eye + DVec3::new(0.0, 0.0, 1.0)).expect("a turn");
        assert!((right.abs() - PI).abs() < 1e-9, "{right}");
        // Turned a quarter left, a point down -X is straight ahead.
        let left = perspective(eye, Quat::from_rotation_y(std::f32::consts::FRAC_PI_2));
        let [right, up] = turn(&left, eye - DVec3::X).expect("a turn");
        assert!(right.abs() < 1e-6 && up.abs() < 1e-6, "{right} {up}");
        assert_eq!(turn(&Viewpoint::default(), DVec3::NEG_Z), None);
    }

    /// A context's ray reads the view and viewpoint the last frame handed off, and has none before.
    #[test]
    fn a_context_rays_through_the_last_frame_drawn() {
        let mut cx = Context::seeded(1);
        assert_eq!(cx.ray([5.0, 5.0]), None);
        cx.view.area = Some(view([0, 0], [10, 10]));
        assert_eq!(cx.ray([5.0, 5.0]), None);
        cx.view.drawn = Some(perspective(DVec3::new(0.0, 5.0, 0.0), Quat::IDENTITY));
        let ray = cx.ray([5.0, 5.0]).expect("the middle");
        assert_eq!(ray.origin, DVec3::new(0.0, 5.0, 0.0));
        let ahead = DVec3::new(0.0, 5.0, -2.0);
        assert_eq!(cx.world_to_screen(ahead), Some([5.0, 5.0]));
        cx.view.area = Some(view([100, 20], [10, 10]));
        assert_eq!(cx.world_to_screen(ahead), Some([105.0, 25.0]));
        cx.view.area = None;
        assert_eq!(cx.ray([5.0, 5.0]), None);
        assert_eq!(cx.world_to_screen(ahead), None);
    }

    /// A context's sighting reads like its ray does.
    ///
    /// It gives the pixel from the view's corner, only inside the view, with the turn and distance
    /// from the camera.
    #[cfg(feature = "dev")]
    #[test]
    fn a_context_sights_a_point_from_the_last_frame_drawn() {
        let mut cx = Context::seeded(1);
        let ahead = DVec3::new(0.0, 5.0, -2.0);
        assert_eq!(cx.sighting(ahead), None);
        cx.view.drawn = Some(perspective(DVec3::new(0.0, 5.0, 0.0), Quat::IDENTITY));
        cx.view.area = Some(view([100, 20], [10, 10]));
        let sighting = Sighting {
            at: Some([5.0, 5.0]),
            turn: Some([0.0, 0.0]),
            distance: 2.0,
        };
        assert_eq!(cx.sighting(ahead), Some(sighting));
        let aside = (cx.sighting(DVec3::new(-5.0, 5.0, -2.0))).expect("a sighting");
        assert_eq!(aside.at, None);
        let left = aside.turn.is_some_and(|[right, _]| right < 0.0);
        assert!(left, "{aside:?}");
        cx.view.area = None;
        assert_eq!(cx.sighting(ahead), None);
    }
}
