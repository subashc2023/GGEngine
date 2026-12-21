//! The editor's transform handles: Move's, Rotate's and Scale's.
//!
//! They sit at the origin of the entity the Inspector picked last. They point along the entity's
//! own axes as drawn, flipped by a negative scale, or along the world's, as the toolbar's space
//! says. They keep their size on screen.
//!
//! The left button drags them to move, turn or scale the entity and the others picked with it, by
//! the same change. A turn or scale is about each one's own origin, or about the active one's for
//! the group ([`Pivot`]). A drag is one Inspector edit. A press off them asks for a pick.

use std::f32::consts::{FRAC_PI_4, PI, TAU};

use gg_engine::ecs::GlobalTransform;
use gg_engine::egui::{self, Color32, Painter, Pos2, Rgba, Shape, Stroke};
use gg_engine::grid;
use gg_engine::math::{DMat3, DVec3, Mat3, Mat4, Quat, Vec2, Vec3, Vec4, libm};
use gg_engine::reflect::Value;
use gg_engine::{EntityId, Event, Key, MouseButton, Projection, Transform, Viewpoint, Viewport};

use crate::camera::{Screen, Space, Tool};

/// How long the handles are, in points.
///
/// A segment of the handles' length along the camera's right, at their origin, spans this many
/// points on screen.
const LENGTH: f32 = 100.0;
/// How near a handle a press or the cursor hits it, in points.
const HIT: f32 = 6.0;
/// How wide the handles' lines are, in points.
const WIDTH: f32 = 2.5;
/// The radius of Move's center handle, and half the side of Scale's, in points.
const CENTER: f32 = 6.0;
/// Half the side of the squares at the ends of Scale's axes, in points.
const SQUARE: f32 = 4.5;
/// Move's arrowheads' length and half their width, in points.
const HEAD: (f32, f32) = (14.0, 5.0);
/// Where Move's squares are along each of their plane's two axes from the origin, in handles'
/// lengths.
const PLANE: (f32, f32) = (0.2, 0.4);
/// The radius of Rotate's outer ring, in the handles' lengths.
const OUTER: f32 = 1.2;
/// How many segments a ring is drawn and hit in.
const SEGMENTS: usize = 64;
/// How much of a ring's far half shows, as a fraction of its near half.
const BACK: f32 = 0.35;
/// The angles that hide and show an axis or a plane: 8° and 20°, fading between.
///
/// Within 8°, an axis (from pointing at the camera) or a plane (from edge-on) isn't drawn or hit.
/// From 20°, it shows whole.
const HIDDEN: f32 = 8.0 * PI / 180.0;
const SHOWN: f32 = 20.0 * PI / 180.0;
/// Below this |a · d|, a drag turns a ring by the cursor's travel across it, not by the angle
/// about it.
///
/// Here a is the ring's axis and d the way to the camera. The value is cos 85°, Godot's.
const EDGE_ON: f32 = 0.087_155_74;
/// The least of a ray's direction across a plane, |r · n|, at which it meets the plane.
const GRAZE: f32 = 1e-6;
/// How far snapping steps: to multiples of half a unit along the handles' axes ([`on_grid`]), by
/// 45°, and by half the scale a drag started from.
const MOVE_STEP: f32 = 0.5;
const TURN_STEP: f32 = FRAC_PI_4;
const SCALE_STEP: f32 = 0.5;
/// The least a drag scales by, ImGuizmo's, so that no drag mirrors or flattens what it scales.
const LEAST: f32 = 0.001;
/// The most steps [`orthogonal`] takes.
///
/// It settles in a handful of steps however unevenly the matrix scales. The cap is for a matrix
/// that isn't finite, which never settles.
const STEPS: usize = 10;
/// The color of the handle under the cursor, or dragged.
const LIT: Color32 = Color32::from_rgb(255, 210, 0);
/// The color of the handles no axis has: Move's center, Scale's and Rotate's outer ring.
const PLAIN: Color32 = Color32::from_gray(220);

/// A handle: what a press grabs, lit under the cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    /// Along one of the entity's axes, 0 to 2 for X to Z: Move's arrows, Scale's axes.
    Axis(usize),
    /// Across the plane square to an axis: Move's squares.
    Plane(usize),
    /// At the origin: Move's, in the view's plane, and Scale's, all three ways at once.
    Center,
    /// About one of its axes: Rotate's rings.
    Ring(usize),
    /// About the view's axis: Rotate's outer ring.
    Outer,
}

/// The entity the Inspector picked last, the active one, as the link shows it.
///
/// It's set only while the entity is alive with a transform. The handles sit at it.
#[derive(Clone, Copy, Debug)]
pub struct Picked {
    pub entity: EntityId,
    /// Its world's serial, which another world changes.
    pub serial: u64,
    /// Its own transform, as the latest tick left it.
    pub local: Transform,
    /// Where its parent carries it: the parent's global transform, or the identity for a root.
    pub parent: GlobalTransform,
    /// How many undos and redos the Inspector has asked for. A drag ends when that changes.
    pub stepped: u64,
    /// Whether a set made through the link waits for the Inspector's tick.
    pub waiting: bool,
    /// Whether a drag moves it.
    ///
    /// A drag doesn't move it if it's under another picked entity, because that entity's drag
    /// carries it. The handles then show it as the link places it, ignoring a drag's value.
    pub moves: bool,
}

/// What Rotate and Scale turn and scale the others picked about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pivot {
    /// Each about its own origin.
    #[default]
    Individual,
    /// The group about the active pick's origin, where the handles are, as one.
    ///
    /// Each other entity moves about that origin as the active one's axes change in the world, as
    /// well as turning or scaling like Individual.
    Group,
}

impl Pivot {
    /// The other one.
    pub fn flipped(self) -> Self {
        match self {
            Self::Individual => Self::Group,
            Self::Group => Self::Individual,
        }
    }
}

/// Another picked entity, as the link places it.
///
/// A drag changes it with the active one, by the same change.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Along {
    pub entity: EntityId,
    pub local: Transform,
    pub parent: GlobalTransform,
}

/// What the handles read of the window with an event.
///
/// `command` (Ctrl, or Cmd on macOS) snaps. Like `shift`, it has a pick add to what's picked.
/// `cursor` is in the main window's pixels.
#[derive(Clone, Copy, Debug)]
pub struct Reading {
    pub screen: Screen,
    pub command: bool,
    pub shift: bool,
    pub cursor: Option<[f64; 2]>,
}

/// What else the handles go by.
///
/// - `viewpoint` is set while the view sees through the editor's camera.
/// - While the `camera` drags, no drag or pick starts.
/// - While the camera is `easing`, such as after Home or the gizmo's snaps, no drag starts,
///   because the view would turn under it.
#[derive(Clone, Copy, Debug)]
pub struct Aim<'a> {
    pub tool: Tool,
    pub space: Space,
    pub pivot: Pivot,
    pub viewpoint: Option<Viewpoint>,
    pub picked: Option<Picked>,
    pub along: &'a [Along],
    pub camera: bool,
    pub easing: bool,
}

/// What the editor does with an event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reply {
    /// Nothing of the handles': the camera has it.
    Pass,
    /// Takes it from the camera: a press that grabs a handle, or, during a drag, another press, the
    /// wheel or Home.
    Take,
    /// Sets the pick's field to the drag's value, and the others' same field ([`Handles::sets`]).
    /// The camera still sees the event, such as a cursor move.
    Set(EntityId, Field),
    /// Ends the drag's edit. The camera still sees the event, such as the release.
    Seal,
    /// Asks which entity the view shows at the cursor, in the main window's pixels.
    ///
    /// It comes from a left press over the view, off the handles, with a tool that picks. The
    /// camera still sees the press.
    Pick([f64; 2]),
    /// Asks what shading took and made at the cursor, in the main window's pixels.
    ///
    /// It comes from a left press over the view with Pixel, which shows no handles. The camera
    /// doesn't see the press.
    Pixel([f64; 2]),
}

/// A field of a transform, which a drag sets whole.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Field {
    /// In `f64`, as translations are.
    Translation(DVec3),
    /// A unit quaternion.
    Rotation(Quat),
    Scale(Vec3),
}

impl Field {
    /// The field of `transform` that `tool`'s handles drag, if they drag one.
    fn of(tool: Tool, transform: &Transform) -> Option<Self> {
        match tool {
            Tool::Move => Some(Self::Translation(transform.translation)),
            Tool::Rotate => Some(Self::Rotation(transform.rotation)),
            Tool::Scale => Some(Self::Scale(transform.scale)),
            Tool::Select | Tool::Pan | Tool::Orbit | Tool::Pixel | Tool::Paint => None,
        }
    }

    /// Its path in a transform, as the Inspector sets it.
    pub fn path(self) -> &'static str {
        match self {
            Self::Translation(_) => "translation",
            Self::Rotation(_) => "rotation",
            Self::Scale(_) => "scale",
        }
    }

    /// Its value, as reflection has it.
    pub fn value(self) -> Value {
        match self {
            Self::Translation(v) => Value::DVec3(v),
            Self::Scale(v) => Value::Vec3(v),
            Self::Rotation(q) => Value::Quat(q),
        }
    }

    /// `transform` with it set.
    fn set(self, transform: Transform) -> Transform {
        match self {
            Self::Translation(translation) => Transform {
                translation,
                ..transform
            },
            Self::Rotation(rotation) => Transform {
                rotation,
                ..transform
            },
            Self::Scale(scale) => Transform { scale, ..transform },
        }
    }

    /// Whether a transform takes it: finite, and a rotation a unit.
    fn takes(self) -> bool {
        match self {
            Self::Translation(v) => v.is_finite(),
            Self::Scale(v) => v.is_finite(),
            Self::Rotation(q) => q.is_finite() && q.is_normalized(),
        }
    }
}

/// The transform handles, which paint over the view.
///
/// The layer feeds them events, like it feeds its camera. They hold the drag under way, and the
/// value the last drag set. That value shows until the Inspector's tick has made it.
#[derive(Default)]
pub struct Handles {
    drag: Option<Drag>,
    kept: Option<Kept>,
}

/// The value a drag set last, and the entity, in its world, that the value was set for.
#[derive(Clone, Copy, Debug)]
struct Kept {
    entity: EntityId,
    serial: u64,
    transform: Transform,
}

impl Handles {
    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// Returns what the editor does with `event`. [`Reply`]'s variants say when each comes.
    ///
    /// With Alt held (which orbits), or while the camera drags, a press does nothing. While the
    /// camera eases, a press on a handle is taken but grabs nothing.
    ///
    /// A grab lasts until the left button's let go or the window loses focus. Each cursor move sets
    /// the field when the drag's value changes and a transform takes the value. So does the press
    /// or release of the command key, which snaps.
    pub fn event(&mut self, event: &Event<'_>, reading: &Reading, aim: &Aim) -> Reply {
        if let Some(drag) = &mut self.drag {
            return match *event {
                Event::CursorMoved { x, y } => {
                    drag.cursor = Vec2::new(x as f32, y as f32);
                    drag.snap = reading.command;
                    self.apply()
                }
                Event::MouseButton {
                    button: MouseButton::Left,
                    pressed: false,
                }
                | Event::Focused(false) => {
                    self.end();
                    Reply::Seal
                }
                Event::MouseButton { pressed: true, .. }
                | Event::Scroll(_)
                | Event::Key {
                    key: Key::Home,
                    pressed: true,
                    ..
                } => Reply::Take,
                Event::Key { .. } if reading.command != drag.snap => {
                    drag.snap = reading.command;
                    self.apply()
                }
                _ => Reply::Pass,
            };
        }
        let Event::MouseButton {
            button: MouseButton::Left,
            pressed: true,
        } = *event
        else {
            return Reply::Pass;
        };
        let picks = matches!(
            aim.tool,
            Tool::Select | Tool::Move | Tool::Rotate | Tool::Scale
        );
        let Some(cursor) = reading.cursor else {
            return Reply::Pass;
        };
        if aim.camera || reading.screen.alt {
            return Reply::Pass;
        }
        if aim.tool == Tool::Pixel {
            return Reply::Pixel(cursor);
        }
        if !picks {
            return Reply::Pass;
        }
        let at = Vec2::new(cursor[0] as f32, cursor[1] as f32);
        let Some((picked, grabbed)) = self.under(at, reading, aim) else {
            return Reply::Pick(cursor);
        };
        // Taken all the same, rather than a pick of what's behind the handle.
        if aim.easing {
            return Reply::Take;
        }
        // A handle that can't be dragged from there, as past its plane's horizon, takes the press
        // anyway.
        let start = self.shown(&picked);
        self.drag = Drag::start(grabbed, &picked, start, reading.command);
        if let Some(drag) = &mut self.drag {
            drag.along = aim.along.to_vec();
            drag.group = aim.pivot == Pivot::Group;
        }
        Reply::Take
    }

    /// Ends the drag, if any. Returns whether one ended, and the editor then seals its edit.
    ///
    /// For a pick the drag moved, the drag's value stays shown until the Inspector's tick has made
    /// it.
    pub fn end(&mut self) -> bool {
        let Some(drag) = self.drag.take() else {
            return false;
        };
        self.kept = drag.moves.then(|| Kept {
            entity: drag.entity,
            serial: drag.serial,
            transform: drag.last.set(drag.start),
        });
        true
    }

    /// The sets the drag made last ([`Reply::Set`]).
    ///
    /// The pick's field is set if the drag moves the pick. Each other entity's field changes from
    /// its own start the way the pick's does:
    ///
    /// - by the same move in the world, under a parent whose 3x3 has an inverse;
    /// - by the same [`Change::Turn`] about its own origin;
    /// - or by the same factors along its own axes.
    ///
    /// For the group ([`Pivot::Group`]), a turn or scale also sets each other's translation. Its
    /// origin moves about the pick's as the pick's axes change in the world.
    pub fn sets(&self) -> Vec<(EntityId, Field)> {
        let Some(drag) = &self.drag else {
            return Vec::new();
        };
        let own = drag.moves.then_some((drag.entity, drag.last));
        let Some(change) = drag.change else {
            return own.into_iter().collect();
        };
        let around = drag.around();
        let along = drag.along.iter().flat_map(|along| {
            let field = change.of(along).filter(|field| field.takes());
            let carried = around.and_then(|(pivot, by)| carried_about(along, pivot, by));
            let carried = carried.filter(|field| field.takes());
            [field, carried]
                .into_iter()
                .flatten()
                .map(|field| (along.entity, field))
        });
        own.into_iter().chain(along).collect()
    }

    /// Keeps the handles to `picked`.
    ///
    /// A drag ends as the pick changes or dies, the world is another, or the Inspector undoes or
    /// redoes. The handles then show the world's. Returns whether a drag ended, and the editor
    /// seals that drag's edit.
    pub fn hold(&mut self, picked: Option<&Picked>) -> bool {
        let same = |entity, serial| {
            picked.is_some_and(|picked| (picked.entity, picked.serial) == (entity, serial))
        };
        let waiting = picked.is_some_and(|picked| picked.waiting);
        self.kept = self
            .kept
            .filter(|kept| waiting && same(kept.entity, kept.serial));
        let Some(drag) = &self.drag else {
            return false;
        };
        let stepped = picked.is_some_and(|picked| picked.stepped != drag.stepped);
        if same(drag.entity, drag.serial) && !stepped {
            return false;
        }
        self.drag = None;
        true
    }

    /// Paints `tool`'s handles for `picked` as `sight` sees them. `ppp` is egui's pixels per point.
    ///
    /// Lights the dragged handle, or else the one at `hover`, in pixels. The editor gives `hover`
    /// while the cursor's over the view, the camera neither drags nor eases, and Alt isn't held.
    pub fn paint(
        &self,
        painter: &Painter,
        ppp: f32,
        sight: &Sight,
        (tool, space): (Tool, Space),
        picked: Option<&Picked>,
        hover: Option<Vec2>,
    ) {
        let Some(picked) = picked else {
            return;
        };
        let Some(placed) = self.placed(sight, tool, space, picked) else {
            return;
        };
        let lit = match &self.drag {
            Some(drag) => (drag.entity == picked.entity).then_some(drag.handle),
            None => hover.and_then(|at| placed.hit(sight, tool, at)),
        };
        let pen = Pen {
            painter,
            ppp,
            scale: sight.scale,
        };
        let hue = |handle: Handle, color: Color32, alpha: f32| {
            let color = if lit == Some(handle) { LIT } else { color };
            color.gamma_multiply(alpha)
        };
        let Placed {
            origin,
            center,
            axes,
            length,
            ..
        } = placed;
        let axis = |i: usize| sight.segment(origin, origin + axes[i] * length);
        match tool {
            Tool::Move => {
                for k in (0..3).filter(|&k| placed.plane[k] > 0.0) {
                    if let Some(corners) = placed.square(sight, k) {
                        let color = hue(Handle::Plane(k), color(k), placed.plane[k]);
                        pen.polygon(corners, color.gamma_multiply(0.35), color);
                    }
                }
                for i in (0..3).filter(|&i| placed.axis[i] > 0.0) {
                    if let Some((line, [_, end])) = axis(i) {
                        let color = hue(Handle::Axis(i), color(i), placed.axis[i]);
                        pen.line(line, color);
                        if end == 1.0 {
                            pen.head(line, color);
                        }
                    }
                }
                let color = hue(Handle::Center, PLAIN, 1.0);
                pen.circle(center, CENTER, color.gamma_multiply(0.3), color);
            }
            Tool::Rotate => {
                let outer = hue(Handle::Outer, PLAIN, 1.0);
                pen.circle(center, OUTER * LENGTH, Color32::TRANSPARENT, outer);
                for i in 0..3 {
                    for (front, line, _) in placed.ring(sight, i) {
                        let alpha = if front { 1.0 } else { BACK };
                        pen.line(line, hue(Handle::Ring(i), color(i), alpha));
                    }
                }
            }
            Tool::Scale => {
                for i in (0..3).filter(|&i| placed.axis[i] > 0.0) {
                    if let Some((line, [_, end])) = axis(i) {
                        let color = hue(Handle::Axis(i), color(i), placed.axis[i]);
                        pen.line(line, color);
                        if end == 1.0 {
                            pen.square(line[1], SQUARE, color);
                        }
                    }
                }
                pen.square(center, CENTER, hue(Handle::Center, PLAIN, 1.0));
            }
            Tool::Select | Tool::Pan | Tool::Orbit | Tool::Pixel | Tool::Paint => {}
        }
    }

    /// The set for the cursor's last place, if the value changed and a transform takes it.
    fn apply(&mut self) -> Reply {
        let Some(drag) = &mut self.drag else {
            return Reply::Pass;
        };
        match drag.value(drag.cursor, drag.snap) {
            Some((field, change)) if field.takes() && field != drag.last => {
                drag.last = field;
                drag.change = Some(change);
                Reply::Set(drag.entity, field)
            }
            _ => Reply::Pass,
        }
    }

    /// The transform the handles show `picked` at.
    ///
    /// It's the drag's value while the drag lasts. Then, for a pick the drag moves, it's the value
    /// the drag set, until the Inspector's tick has made it. Otherwise it's the pick's own.
    fn shown(&self, picked: &Picked) -> Transform {
        if let Some(drag) = &self.drag
            && drag.entity == picked.entity
            && drag.moves
        {
            return drag.last.set(drag.start);
        }
        match self.kept {
            Some(kept)
                if picked.waiting
                    && (kept.entity, kept.serial) == (picked.entity, picked.serial) =>
            {
                kept.transform
            }
            _ => picked.local,
        }
    }

    /// Where `tool`'s handles for `picked` are, as `sight` sees them.
    ///
    /// Move's and Rotate's handles go along `space`'s axes, and Scale's along the entity's own.
    /// None for a tool without handles, or for Move while the parent's space has no room to move
    /// in.
    fn placed(&self, sight: &Sight, tool: Tool, space: Space, picked: &Picked) -> Option<Placed> {
        let local = self.shown(picked);
        match tool {
            Tool::Move if carried(&picked.parent).is_none() => None,
            Tool::Move | Tool::Rotate => place(sight, space, &picked.parent, &local),
            Tool::Scale => place(sight, Space::Local, &picked.parent, &local),
            Tool::Select | Tool::Pan | Tool::Orbit | Tool::Pixel | Tool::Paint => None,
        }
    }

    /// The handle under `at`, in pixels, among those `aim` shows as the view sees them.
    ///
    /// Returns the pick, and what a press there grabs.
    fn under(&self, at: Vec2, reading: &Reading, aim: &Aim) -> Option<(Picked, Grabbed)> {
        let picked = aim.picked?;
        let sight = Sight::new(aim.viewpoint?, reading.screen.view?, reading.screen.scale)?;
        let placed = self.placed(&sight, aim.tool, aim.space, &picked)?;
        let handle = placed.hit(&sight, aim.tool, at)?;
        let grabbed = Grabbed {
            tool: aim.tool,
            handle,
            at,
            sight,
            placed,
        };
        Some((picked, grabbed))
    }
}

/// What a press grabbed: `tool`'s handle at `at`, in pixels, as `sight` saw it `placed`.
struct Grabbed {
    tool: Tool,
    handle: Handle,
    at: Vec2,
    sight: Sight,
    placed: Placed,
}

struct Drag {
    /// As the drag started: the entity, its world and the Inspector's steps.
    entity: EntityId,
    serial: u64,
    stepped: u64,
    tool: Tool,
    handle: Handle,
    /// The entity's transform as the drag started, and where its parent carries it.
    start: Transform,
    parent: GlobalTransform,
    /// The view and the handles as they were at the press. The camera stays while a drag lasts.
    sight: Sight,
    placed: Placed,
    grab: Grab,
    /// The press, in pixels.
    press: Vec2,
    /// The cursor's last place, in pixels, and whether the command key was held then. The drag
    /// applies them again as the key changes.
    cursor: Vec2,
    snap: bool,
    /// The value the drag set last, or else the start's, and the change from the start that gave
    /// the value. The others take that change too.
    last: Field,
    change: Option<Change>,
    /// Whether the drag moves the pick, and the others it moves, as at its start.
    moves: bool,
    along: Vec<Along>,
    /// Whether the others turn and scale about the pick's origin ([`Pivot::Group`]).
    group: bool,
}

/// A drag's change from its start, made to each entity it moves.
#[derive(Clone, Copy, Debug)]
enum Change {
    /// A move by this, in the world.
    Move(Vec3),
    /// A turn by `angle` about each entity's own origin.
    ///
    /// The turn is about the world's axis `about`, or about each entity's own rotation's axis, X to
    /// Z, like Local's rings turn. The latter is before its own scale's signs flip the axis.
    Turn { about: About, angle: f32 },
    /// A scale by these factors along each entity's own axes.
    Scale(Vec3),
}

/// The axis of a [`Change::Turn`].
#[derive(Clone, Copy, Debug)]
enum About {
    World(Vec3),
    Own(usize),
}

impl Change {
    /// The field this gives `along` from its start, as [`Handles::sets`] says. `None` for a move
    /// under a parent whose 3x3 has no inverse.
    fn of(self, along: &Along) -> Option<Field> {
        let Along { local, parent, .. } = along;
        Some(match self {
            Self::Move(by) => {
                let into = carried(parent)?.inverse();
                Field::Translation(local.translation + into * by.as_dvec3())
            }
            Self::Turn { about, angle } => {
                let carry = carry(parent);
                let handed = carry.determinant().signum();
                let start = local.rotation.normalize();
                let turned = match about {
                    // Like [`Placed::turn`] turns under the world's axes. That turn equals a turn
                    // of its own about the axis's projection onto its own axes.
                    About::World(axis) => {
                        let own = (carry.transpose() * axis).normalize();
                        Quat::from_axis_angle(own, handed * angle) * start
                    }
                    About::Own(i) => start * Quat::from_axis_angle(Vec3::AXES[i], handed * angle),
                };
                Field::Rotation(turned.normalize())
            }
            Self::Scale(by) => Field::Scale(local.scale * by),
        })
    }
}

/// What a drag goes by, as its press found it.
#[derive(Clone, Copy, Debug)]
enum Grab {
    /// A plane through the origin square to `normal`, which the press's ray met at `from`.
    Plane { normal: Vec3, from: Vec3 },
    /// A ring's point `grabbed`, with where the press's ray met two planes and which way the
    /// point goes.
    ///
    /// - `open`: where the ray met the ring's plane, while the plane isn't edge-on and the ray met
    ///   it.
    /// - `facing`: where the ray met the plane through the point facing the camera. An edge-on
    ///   ring's drag goes by it.
    /// - `tangent`: which way the point goes across the view as the ring turns.
    Ring {
        open: Option<Vec3>,
        grabbed: Vec3,
        facing: Vec3,
        tangent: Vec3,
    },
    /// Only the cursor on screen: about the origin for the outer ring, and how far right for
    /// Scale's center.
    Screen,
}

impl Drag {
    /// The drag of `picked` by its handle `grabbed`, from `start`, snapping if `snap`.
    ///
    /// `None` where the press's ray doesn't meet the plane the drag goes by.
    fn start(grabbed: Grabbed, picked: &Picked, start: Transform, snap: bool) -> Option<Self> {
        let Grabbed {
            tool,
            handle,
            at,
            sight,
            placed,
        } = grabbed;
        let ray = sight.ray(at);
        let Placed {
            origin,
            axes,
            toward,
            ..
        } = placed;
        let plane = |normal: Vec3| {
            let from = ray.meet(origin, normal)?;
            Some(Grab::Plane { normal, from })
        };
        let grab = match (tool, handle) {
            (Tool::Move | Tool::Scale, Handle::Axis(i)) => plane(facing(axes[i], toward))?,
            (Tool::Move, Handle::Plane(k)) => plane(axes[k])?,
            (Tool::Move, Handle::Center) => plane(toward)?,
            (Tool::Scale, Handle::Center) | (Tool::Rotate, Handle::Outer) => Grab::Screen,
            (Tool::Rotate, Handle::Ring(i)) => {
                let axis = axes[i];
                let grabbed = placed.grabbed(&sight, i, at)?;
                // The near half's points go the way the ring turns across the view, the far
                // half's the other way.
                let near = (grabbed - origin).dot(toward) >= 0.0;
                let tangent = axis.cross(toward).normalize() * if near { 1.0 } else { -1.0 };
                let open = axis.dot(toward).abs() >= EDGE_ON;
                Grab::Ring {
                    open: open.then(|| ray.meet(origin, axis)).flatten(),
                    grabbed,
                    facing: ray.meet(grabbed, toward)?,
                    tangent,
                }
            }
            _ => return None,
        };
        let last = Field::of(tool, &start)?;
        Some(Self {
            entity: picked.entity,
            serial: picked.serial,
            stepped: picked.stepped,
            tool,
            handle,
            start,
            parent: picked.parent,
            sight,
            placed,
            grab,
            press: at,
            cursor: at,
            snap,
            last,
            change: None,
            moves: picked.moves,
            along: Vec::new(),
            group: false,
        })
    }

    /// The pick's origin in the world, and how the drag changed the pick's axes in the world.
    ///
    /// The change is the pick's world 3x3 now times its inverse at the start. `None` unless the
    /// group turns or scales with the pick, and for a change that isn't finite.
    fn around(&self) -> Option<(DVec3, DMat3)> {
        let turns = matches!(self.change?, Change::Turn { .. } | Change::Scale(_));
        if !(self.group && self.moves && turns) {
            return None;
        }
        let axes = |transform: &Transform| {
            let own = Mat3::from_quat(transform.rotation) * Mat3::from_diagonal(transform.scale);
            self.parent.matrix.matrix3 * own.as_dmat3()
        };
        let by = axes(&self.last.set(self.start)) * axes(&self.start).inverse();
        let pivot = self.parent.matrix.transform_point3(self.start.translation);
        by.is_finite().then_some((pivot, by))
    }

    /// The field's value and the change that gives it, with the cursor at `cursor`, in pixels.
    ///
    /// It snaps if `snap`: a move to the grid ([`on_grid`]), a turn or scale from the start. `None`
    /// where there's no value, such as past the plane's horizon. The drag then keeps its last
    /// value.
    ///
    /// A move along an axis snaps along it, and a move across a plane along the plane's two axes.
    /// Move's center snaps along all three.
    fn value(&self, cursor: Vec2, snap: bool) -> Option<(Field, Change)> {
        let Placed {
            origin,
            center,
            axes,
            length,
            toward,
            ..
        } = self.placed;
        let ray = self.sight.ray(cursor);
        match (self.tool, self.handle, self.grab) {
            (Tool::Move, handle, Grab::Plane { normal, from }) => {
                let mut by = ray.meet(origin, normal)? - from;
                if let Handle::Axis(i) = handle {
                    by = axes[i] * by.dot(axes[i]);
                }
                if snap {
                    let at = self.parent.matrix.transform_point3(self.start.translation);
                    let snapped = match handle {
                        Handle::Axis(i) => [i == 0, i == 1, i == 2],
                        Handle::Plane(k) => [k != 0, k != 1, k != 2],
                        _ => [true; 3],
                    };
                    by = on_grid(at, by, &axes, snapped);
                }
                // Into the parent's space, which the translation is in. This runs in f64,
                // because f32's inverse of a parent turned and scaled very unevenly loses some of
                // the move.
                let into = self.parent.matrix.matrix3.inverse();
                let field = Field::Translation(self.start.translation + into * by.as_dvec3());
                Some((field, Change::Move(by)))
            }
            (Tool::Scale, Handle::Axis(i), Grab::Plane { normal, from }) => {
                let travel = (ray.meet(origin, normal)? - from).dot(axes[i]);
                let mut by = Vec3::ONE;
                by[i] = ratio(1.0 + travel / length, snap);
                Some((Field::Scale(self.start.scale * by), Change::Scale(by)))
            }
            (Tool::Scale, Handle::Center, Grab::Screen) => {
                let travel = (cursor.x - self.press.x) / self.sight.pixels(LENGTH);
                let by = Vec3::splat(ratio(1.0 + travel, snap));
                Some((Field::Scale(self.start.scale * by), Change::Scale(by)))
            }
            (
                Tool::Rotate,
                Handle::Ring(i),
                Grab::Ring {
                    open,
                    grabbed,
                    facing,
                    tangent,
                },
            ) => {
                let axis = axes[i];
                let opened = open.zip(ray.meet(origin, axis));
                let angle = match opened {
                    Some((from, to)) => angle_about(from - origin, to - origin, axis),
                    // Edge-on, or past the ring's plane's horizon: the angle goes by the travel
                    // across the ring, a radian for each radius, so that the point grabbed follows
                    // the cursor.
                    None => (ray.meet(grabbed, toward)? - facing).dot(tangent) / length,
                };
                let angle = if snap {
                    stepped(angle, TURN_STEP)
                } else {
                    angle
                };
                let turned = self.placed.turn(self.start.rotation, axis, angle);
                // A ring of axes flipped by the entity's own scale turns it about its rotation's
                // axis the other way.
                let change = match self.placed.space {
                    Space::Local => Change::Turn {
                        about: About::Own(i),
                        angle: self.placed.signs[i] * angle,
                    },
                    Space::World => Change::Turn {
                        about: About::World(axis),
                        angle,
                    },
                };
                Some((Field::Rotation(turned), change))
            }
            (Tool::Rotate, Handle::Outer, Grab::Screen) => {
                let [from, to] = [self.press, cursor].map(|at| {
                    let by = at - center;
                    libm::atan2f(by.y, by.x)
                });
                let angle = to - from;
                let angle = if snap {
                    stepped(angle, TURN_STEP)
                } else {
                    angle
                };
                // About the view's axis, pointing away from the camera.
                let turned = self.placed.turn(self.start.rotation, -toward, angle);
                let about = About::World(-toward);
                Some((Field::Rotation(turned), Change::Turn { about, angle }))
            }
            _ => None,
        }
    }
}

/// The translation that carries `along`'s origin about `pivot` by `by`, a change in the world.
///
/// `None` under a parent whose 3x3 has no inverse.
fn carried_about(along: &Along, pivot: DVec3, by: DMat3) -> Option<Field> {
    let parent = &along.parent.matrix;
    let origin = parent.transform_point3(along.local.translation);
    let to = pivot + by * (origin - pivot);
    let into = carried(&along.parent)?.inverse();
    Some(Field::Translation(into * (to - parent.translation)))
}

fn stepped(x: f32, step: f32) -> f32 {
    (x / step).round() * step
}

/// The move `by` of an origin at `at`, both in the world, changed to end on the grid of
/// [`MOVE_STEP`] along each of `axes` that `snapped` names.
///
/// The grid's lines run through the world's origin, so the end's coordinate along each such axis
/// becomes a multiple of the step. The move along the other axes is kept. The axes are units
/// square to each other, so putting the end on one axis's grid leaves its place along the others.
/// This runs in f64, because f32 loses the step far from the origin.
fn on_grid(at: DVec3, by: Vec3, axes: &[Vec3; 3], snapped: [bool; 3]) -> Vec3 {
    let step = f64::from(MOVE_STEP);
    let mut to = at + by.as_dvec3();
    for (axis, snapped) in axes.iter().zip(snapped) {
        if snapped {
            let axis = axis.as_dvec3();
            let along = to.dot(axis);
            to += axis * ((along / step).round() * step - along);
        }
    }
    (to - at).as_vec3()
}

/// A scale's ratio from a drag's travel, at least [`LEAST`].
///
/// If `snap`, the ratio goes in steps of [`SCALE_STEP`], and is at least one step.
fn ratio(ratio: f32, snap: bool) -> f32 {
    let ratio = ratio.max(LEAST);
    if snap {
        stepped(ratio, SCALE_STEP).max(SCALE_STEP)
    } else {
        ratio
    }
}

/// The normal of the plane through `axis` that faces `toward` most: `toward` with its part along
/// the axis taken out.
fn facing(axis: Vec3, toward: Vec3) -> Vec3 {
    (toward - axis * toward.dot(axis)).normalize()
}

/// The angle from `from` to `to` about `axis`, with both square to the axis.
///
/// It's counterclockwise as the axis points at the viewer.
fn angle_about(from: Vec3, to: Vec3, axis: Vec3) -> f32 {
    libm::atan2f(from.cross(to).dot(axis), from.dot(to))
}

/// How the view sees the world, for the handles: its viewpoint, its place in the main window, in
/// pixels, and pixels per point.
#[derive(Clone, Copy, Debug)]
pub struct Sight {
    /// Its viewpoint's place in the world. Every point it takes and gives is from here, in `f32`,
    /// so what's near the camera is as precise far from the world's origin as at it.
    eye: DVec3,
    /// Its viewpoint, relative to `eye`, so its position is the origin.
    viewpoint: Viewpoint,
    view: Viewport,
    scale: f32,
    /// From the world to Vulkan's clip space, as the renderer has it.
    clip: Mat4,
    aspect: f32,
}

/// A ray from the camera through a pixel: its origin and unit direction. In perspective it goes
/// only forward.
#[derive(Clone, Copy, Debug)]
struct Ray {
    origin: Vec3,
    direction: Vec3,
    perspective: bool,
}

impl Ray {
    /// Where the ray meets the plane through `point` square to `normal`.
    ///
    /// `None` where the ray runs along the plane. In perspective, also `None` behind the camera,
    /// which sees only in front of it.
    fn meet(&self, point: Vec3, normal: Vec3) -> Option<Vec3> {
        let across = self.direction.dot(normal);
        let along = (point - self.origin).dot(normal) / across;
        // A NaN meets nothing, because it fails both tests.
        let meets = across.abs() > GRAZE && (along > 0.0 || !self.perspective);
        let met = self.origin + self.direction * along;
        (meets && met.is_finite()).then_some(met)
    }
}

impl Sight {
    /// `viewpoint` seeing in `view`, at `scale` pixels a point.
    ///
    /// `None` for a view without an area, or a viewpoint whose projection can't project.
    pub fn new(viewpoint: Viewpoint, view: Viewport, scale: f32) -> Option<Self> {
        let [width, height] = view.size;
        let shows = width > 0 && height > 0 && viewpoint.projection.projects();
        if !shows || !(scale.is_finite() && scale > 0.0) {
            return None;
        }
        let aspect = view.aspect();
        let eye = viewpoint.position;
        let viewpoint = viewpoint.relative_to(eye);
        Some(Self {
            eye,
            viewpoint,
            view,
            scale,
            clip: viewpoint.view_projection(aspect),
            aspect,
        })
    }

    fn pixels(&self, points: f32) -> f32 {
        points * self.scale
    }

    /// The near plane's w in clip space, in perspective, short of which nothing shows.
    fn near(&self) -> Option<f32> {
        match self.viewpoint.projection {
            Projection::Perspective { near, .. } => Some(near),
            Projection::Orthographic { .. } => None,
        }
    }

    /// Where clip-space `at`, past the near plane, shows, in pixels.
    fn pixel(&self, at: Vec4) -> Vec2 {
        let [x, y] = self.view.origin.map(|at| at as f32);
        let [width, height] = self.view.size.map(|side| side as f32);
        // Vulkan's clip space has y down, as the window does.
        Vec2::new(
            x + (at.x / at.w + 1.0) / 2.0 * width,
            y + (at.y / at.w + 1.0) / 2.0 * height,
        )
    }

    /// Where `point` shows, in pixels, if it's past the near plane.
    fn project(&self, point: Vec3) -> Option<Vec2> {
        let at = self.clip * point.extend(1.0);
        let past = self.near().is_none_or(|near| at.w >= near);
        past.then(|| self.pixel(at))
    }

    /// Where the segment from `from` to `to` shows, in pixels.
    ///
    /// Returns the segment's part past the near plane, if any, and how far along the segment that
    /// part's ends are, from 0 to 1. It clips before the division by w, so that what's just in
    /// front of the camera doesn't show far off.
    fn segment(&self, from: Vec3, to: Vec3) -> Option<([Vec2; 2], [f32; 2])> {
        let (a, b) = (self.clip * from.extend(1.0), self.clip * to.extend(1.0));
        let (mut start, mut end) = (0.0, 1.0);
        if let Some(near) = self.near() {
            let cut = (near - a.w) / (b.w - a.w);
            match (a.w >= near, b.w >= near) {
                (false, false) => return None,
                (true, false) => end = cut,
                (false, true) => start = cut,
                (true, true) => {}
            }
        }
        let ends = [self.pixel(a.lerp(b, start)), self.pixel(a.lerp(b, end))];
        Some((ends, [start, end]))
    }

    /// Where the segment from world point `from` to `to` shows, in pixels: its part past the near
    /// plane, if any.
    pub fn shows_segment(&self, from: DVec3, to: DVec3) -> Option<[Vec2; 2]> {
        let near = |point: DVec3| (point - self.eye).as_vec3();
        self.segment(near(from), near(to)).map(|(ends, _)| ends)
    }

    /// The point pixel `at` shows on the plane through the world's origin square to `normal`, in
    /// `f64`.
    ///
    /// The plane lies like the grid. `None` where the ray runs along the plane, or in perspective
    /// meets it behind the camera.
    pub fn on_plane(&self, at: Vec2, normal: Vec3) -> Option<DVec3> {
        self.on_plane_through(at, DVec3::ZERO, normal.as_dvec3())
    }

    /// The point pixel `at` shows on the plane through `point` square to `normal`, in `f64`.
    ///
    /// `None` where the ray runs along the plane, or in perspective meets it behind the camera.
    pub fn on_plane_through(&self, at: Vec2, point: DVec3, normal: DVec3) -> Option<DVec3> {
        let ray = self.ray(at);
        let (origin, direction) = (self.eye + ray.origin.as_dvec3(), ray.direction.as_dvec3());
        let across = direction.dot(normal);
        let along = (point - origin).dot(normal) / across;
        // A NaN meets nothing, because it fails both tests.
        let meets = across.abs() > f64::from(GRAZE) && (along > 0.0 || !ray.perspective);
        let met = origin + direction * along;
        (meets && met.is_finite()).then_some(met)
    }

    fn ray(&self, at: Vec2) -> Ray {
        let [x0, y0] = self.view.origin.map(|at| at as f32);
        let [width, height] = self.view.size.map(|side| side as f32);
        let x = (at.x - x0) / width * 2.0 - 1.0;
        let y = (at.y - y0) / height * 2.0 - 1.0;
        let Viewpoint {
            position, rotation, ..
        } = self.viewpoint;
        match self.viewpoint.projection {
            Projection::Perspective { fov, .. } => {
                let tan = libm::tanf(fov / 2.0);
                let direction = Vec3::new(x * tan * self.aspect, -y * tan, -1.0);
                Ray {
                    origin: position.as_vec3(),
                    direction: (rotation * direction).normalize(),
                    perspective: true,
                }
            }
            Projection::Orthographic { height, .. } => {
                let half = height / 2.0;
                let across = Vec3::new(x * half * self.aspect, -y * half, 0.0);
                Ray {
                    origin: position.as_vec3() + rotation * across,
                    direction: rotation * Vec3::NEG_Z,
                    perspective: false,
                }
            }
        }
    }

    /// Which way the camera is from `point`, a unit vector.
    fn toward(&self, point: Vec3) -> Vec3 {
        match self.viewpoint.projection {
            Projection::Perspective { .. } => {
                (self.viewpoint.position.as_vec3() - point).normalize()
            }
            Projection::Orthographic { .. } => self.viewpoint.rotation * Vec3::Z,
        }
    }
}

/// The handles placed about an entity, as a sight sees them.
#[derive(Clone, Copy, Debug)]
struct Placed {
    /// Where its origin is, from its sight's eye, and in pixels.
    origin: Vec3,
    center: Vec2,
    /// Its axes, X to Z, a unit long and square to each other, as [`place`] places them.
    ///
    /// `signs` are what the axes are flipped by from its rotation's: its own scale's signs in
    /// [`Space::Local`], and ones in [`Space::World`].
    ///
    /// `handed` is 1 where its rotation's axes as carried are right-handed, and -1 where they're
    /// left-handed, such as under a parent that mirrors. It's the sign a turn of the entity's own
    /// about one of its rotation's axes takes to turn the entity the same way in the world.
    axes: [Vec3; 3],
    signs: Vec3,
    handed: f32,
    /// Which axes they are: the entity's own, or the world's, which Move's and Rotate's can be.
    ///
    /// `carry` is the orthogonal factor of the parent's 3x3 that carries the entity's own axes. A
    /// turn about the world's axes is taken into the entity's space by `carry`. `handed` is its
    /// determinant's sign in either.
    space: Space,
    carry: Mat3,
    length: f32,
    toward: Vec3,
    /// How much of each axis's handle shows, from 0 (hidden) to 1. A plane's goes by the axis
    /// square to it.
    axis: [f32; 3],
    plane: [f32; 3],
}

/// The handles about an entity at `local` under `parent`, as `sight` sees them.
///
/// They sit at the entity's origin. They point along the world's axes in [`Space::World`], or else
/// along the entity's own as drawn ([`carry`]), flipped by its own scale's signs. They're as long
/// in the world as [`LENGTH`] points along the camera's right there.
///
/// Under a parent scaling unevenly, a turned entity's drawn axes aren't square, and the handles
/// take the nearest axes that are. `None` while the origin isn't past the near plane, or the
/// origin, the axes or the length isn't finite.
fn place(
    sight: &Sight,
    space: Space,
    parent: &GlobalTransform,
    local: &Transform,
) -> Option<Placed> {
    let origin = (parent.matrix.transform_point3(local.translation) - sight.eye).as_vec3();
    let carry = carry(parent);
    let frame = match carried(parent) {
        Some(_) => carry * Mat3::from_quat(local.rotation.normalize()),
        None => Mat3::from_quat((parent.rotation * local.rotation).normalize()),
    };
    let signs = match space {
        Space::Local => signs(local.scale),
        Space::World => Vec3::ONE,
    };
    let axes = match space {
        Space::Local => [frame.x_axis, frame.y_axis, frame.z_axis],
        Space::World => [Vec3::X, Vec3::Y, Vec3::Z],
    };
    let axes = [0, 1, 2].map(|i| axes[i].normalize() * signs[i]);
    let handed = frame.determinant().signum();
    let center = sight.project(origin)?;
    let right = sight.viewpoint.rotation * Vec3::X;
    let length = sight.pixels(LENGTH) / sight.project(origin + right)?.distance(center);
    let toward = sight.toward(origin);
    let finite = origin.is_finite()
        && center.is_finite()
        && frame.is_finite()
        && axes.iter().all(|axis| axis.is_finite())
        && toward.is_finite();
    if !(finite && length.is_finite() && length > 0.0) {
        return None;
    }
    // From pointing at the camera, for an axis, and from edge-on, for a plane.
    let axis = axes.map(|axis| fade(libm::acosf(axis.dot(toward).abs().min(1.0))));
    let plane = axes.map(|normal| fade(libm::asinf(normal.dot(toward).abs().min(1.0))));
    Some(Placed {
        origin,
        center,
        axes,
        signs,
        handed,
        space,
        carry,
        length,
        toward,
        axis,
        plane,
    })
}

/// The signs of `scale`, which flip an entity's axes as drawn: -1 for a negative component, and 1
/// for a positive one or a zero of either sign.
fn signs(scale: Vec3) -> Vec3 {
    scale.map(|side| if side < 0.0 { -1.0 } else { 1.0 })
}

/// The parent's 3x3, in f64, or `None` for a flat parent, whose 3x3 has no inverse.
///
/// Move takes a move into the parent's space by this 3x3, and the handles' axes are factored from
/// it. Its determinant decides flatness in f64, where the determinant of a parent a
/// ten-thousandth as big each way is far from zero.
fn carried(parent: &GlobalTransform) -> Option<DMat3> {
    let carries = parent.matrix.matrix3;
    let determinant = carries.determinant();
    (determinant.is_finite() && determinant != 0.0).then_some(carries)
}

/// What carries an entity's own axes under `parent` ([`place`]).
///
/// It's the [`orthogonal`] factor of the parent's 3x3, or the parent's rotation for a flat parent.
fn carry(parent: &GlobalTransform) -> Mat3 {
    match carried(parent) {
        Some(carries) => orthogonal(carries),
        None => Mat3::from_quat(parent.rotation),
    }
}

/// The orthogonal polar factor of non-singular `matrix`.
///
/// It's the nearest matrix whose columns are a unit long and square to each other. That's a
/// rotation, and also a mirror where the determinant is negative. Of a rotation times a scale, it's
/// the rotation times the scale's signs: a mirror where one or three are negative, a half turn
/// where two are.
///
/// Higham's scaled Newton iteration (Computing the polar decomposition, with applications, 1986)
/// settles in a handful of steps however unevenly the matrix scales. It runs in f64, because f32's
/// inverse of a turned matrix scaled tens of thousands of times more one way can lose its
/// determinant's sign, and the factor can lose an axis.
fn orthogonal(matrix: DMat3) -> Mat3 {
    let squares = |m: DMat3| m.to_cols_array().iter().map(|x| x * x).sum::<f64>();
    let mut x = matrix;
    for _ in 0..STEPS {
        let inverse = x.inverse();
        // The square root of the ratio of their Frobenius norms.
        let gamma = (squares(inverse) / squares(x)).sqrt().sqrt();
        let next = (x * gamma + inverse.transpose() / gamma) / 2.0;
        // Once a step changes no entry by more than f32's epsilon, the next would change them by
        // about its square.
        if next.abs_diff_eq(x, f64::from(f32::EPSILON)) {
            return next.as_mat3();
        }
        x = next;
    }
    x.as_mat3()
}

/// How much of a handle shows at `angle` from where it's hidden.
///
/// None of it shows within [`HIDDEN`], and all of it from [`SHOWN`].
fn fade(angle: f32) -> f32 {
    ((angle - HIDDEN) / (SHOWN - HIDDEN)).clamp(0.0, 1.0)
}

impl Placed {
    /// The rotation `start`, an entity's own, turned in the world by `angle` about `about`.
    ///
    /// `about` is a unit axis in the world, and the turn is counterclockwise as it points at the
    /// viewer. Let F be the matrix that carries the entity's own axes, whose determinant's sign is
    /// `handed`. For an orthogonal F, F q(n, a) F^T is q(F n, a det F). So a turn of the entity's
    /// own about F^T `about` is the turn in the world, the other way where the axes are
    /// left-handed. Its own scale's signs S, which drawing applies after its rotation, stay as they
    /// are, so F^T `about` is taken along its rotation's axes: the axes' components times S. Under
    /// the world's axes, the same turn is made before the entity's rotation. With P the parent's
    /// factor, `carry`, P^T q(n, a) P is q(P^T n, a det P), and the entity's rotation R becomes
    /// that times R.
    fn turn(&self, start: Quat, about: Vec3, angle: f32) -> Quat {
        let turned = match self.space {
            Space::Local => {
                let own = Vec3::from_array(self.axes.map(|axis| axis.dot(about))) * self.signs;
                let own = own.normalize();
                start * Quat::from_axis_angle(own, self.handed * angle)
            }
            Space::World => {
                let own = (self.carry.transpose() * about).normalize();
                Quat::from_axis_angle(own, self.handed * angle) * start
            }
        };
        turned.normalize()
    }

    /// The handle `tool` shows at `at`, in pixels, among those that show within [`HIT`] points.
    ///
    /// For Move and Scale, the center comes first, then the nearest of the rest. For Rotate, the
    /// nearest ring's half toward the camera comes first, then the outer ring, then the rings'
    /// halves away from the camera.
    fn hit(&self, sight: &Sight, tool: Tool, at: Vec2) -> Option<Handle> {
        let reach = sight.pixels(HIT);
        // The best so far, by its rank, then how far it is.
        let mut best: Option<((u8, f32), Handle)> = None;
        let mut near = |rank: u8, distance: Option<f32>, handle: Handle| {
            if let Some(distance) = distance.filter(|&distance| distance <= reach)
                && best.is_none_or(|(key, _)| (rank, distance) < key)
            {
                best = Some(((rank, distance), handle));
            }
        };
        let Placed {
            origin,
            center,
            axes,
            length,
            ..
        } = *self;
        let shown = |i: &usize| self.axis[*i] > 0.0;
        let axis = |i: usize| sight.segment(origin, origin + axes[i] * length);
        match tool {
            Tool::Move => {
                let off = at.distance(center) - sight.pixels(CENTER);
                near(0, Some(off.max(0.0)), Handle::Center);
                for i in (0..3).filter(shown) {
                    let distance = axis(i).map(|(line, _)| nearest(at, line).0);
                    near(1, distance, Handle::Axis(i));
                }
                for k in (0..3).filter(|&k| self.plane[k] > 0.0) {
                    let distance = self.square(sight, k).map(|corners| outside(&corners, at));
                    near(1, distance, Handle::Plane(k));
                }
            }
            Tool::Rotate => {
                let off = at.distance(center) - sight.pixels(OUTER * LENGTH);
                near(1, Some(off.abs()), Handle::Outer);
                for i in 0..3 {
                    for (front, line, _) in self.ring(sight, i) {
                        let rank = if front { 0 } else { 2 };
                        near(rank, Some(nearest(at, line).0), Handle::Ring(i));
                    }
                }
            }
            Tool::Scale => {
                near(
                    0,
                    Some(off_square(at, center, sight.pixels(CENTER))),
                    Handle::Center,
                );
                for i in (0..3).filter(shown) {
                    let line = axis(i).map(|(line, _)| nearest(at, line).0);
                    let tip = sight.project(origin + axes[i] * length);
                    let end = tip.map(|tip| off_square(at, tip, sight.pixels(SQUARE)));
                    near(
                        1,
                        line.into_iter().chain(end).reduce(f32::min),
                        Handle::Axis(i),
                    );
                }
            }
            Tool::Select | Tool::Pan | Tool::Orbit | Tool::Pixel | Tool::Paint => {}
        }
        best.map(|(_, handle)| handle)
    }

    /// The corners of Move's square across the plane square to axis `k`, in pixels, if they're
    /// all past the near plane.
    fn square(&self, sight: &Sight, k: usize) -> Option<[Vec2; 4]> {
        let (u, v) = (self.axes[(k + 1) % 3], self.axes[(k + 2) % 3]);
        let (near, far) = (PLANE.0 * self.length, PLANE.1 * self.length);
        let corner = |a: f32, b: f32| sight.project(self.origin + u * a + v * b);
        Some([
            corner(near, near)?,
            corner(far, near)?,
            corner(far, far)?,
            corner(near, far)?,
        ])
    }

    /// The segments of ring `i`, about axis `i`, as far from the origin as the handles are long.
    ///
    /// Yields the segments' parts past the near plane, each in pixels and in the world, and
    /// whether each is on the half toward the camera. The ring runs counterclockwise as the axis
    /// points at the viewer, where the axes are right-handed.
    fn ring<'a>(
        &'a self,
        sight: &'a Sight,
        i: usize,
    ) -> impl Iterator<Item = (bool, [Vec2; 2], [Vec3; 2])> + 'a {
        let (u, v) = (self.axes[(i + 1) % 3], self.axes[(i + 2) % 3]);
        let point = move |k: usize| {
            let (sin, cos) = libm::sincosf(TAU * k as f32 / SEGMENTS as f32);
            self.origin + (u * cos + v * sin) * self.length
        };
        (0..SEGMENTS).filter_map(move |k| {
            let (from, to) = (point(k), point(k + 1));
            let (line, [start, end]) = sight.segment(from, to)?;
            let front = (from.lerp(to, 0.5) - self.origin).dot(self.toward) >= 0.0;
            Some((front, line, [from.lerp(to, start), from.lerp(to, end)]))
        })
    }

    /// The point of ring `i` that a press at `at`, in pixels, grabs.
    ///
    /// It's the nearest point on screen of the ring's half toward the camera, if that's within
    /// [`HIT`] points, like the press's hit prefers. Otherwise it's the nearest point of all.
    fn grabbed(&self, sight: &Sight, i: usize, at: Vec2) -> Option<Vec3> {
        let reach = sight.pixels(HIT);
        let mut best: Option<((bool, f32), Vec3)> = None;
        for (front, line, [from, to]) in self.ring(sight, i) {
            let (distance, along) = nearest(at, line);
            let key = (!(front && distance <= reach), distance);
            if best.is_none_or(|(best, _)| key < best) {
                best = Some((key, from.lerp(to, along)));
            }
        }
        best.map(|(_, point)| point)
    }
}

/// How far `at` is from the segment `line`, and how far along it the nearest point is, from 0 to 1.
fn nearest(at: Vec2, [from, to]: [Vec2; 2]) -> (f32, f32) {
    let along = to - from;
    let squared = along.length_squared();
    let t = if squared > 0.0 {
        ((at - from).dot(along) / squared).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (at.distance(from + along * t), t)
}

/// How far `at` is outside the convex polygon `corners`, wound either way: 0 inside it.
fn outside(corners: &[Vec2; 4], at: Vec2) -> f32 {
    let edges = (0..4).map(|i| [corners[i], corners[(i + 1) % 4]]);
    let crosses = edges.clone().map(|[a, b]| (b - a).perp_dot(at - a));
    let (left, right) = crosses.fold((false, false), |(left, right), cross| {
        (left || cross > 0.0, right || cross < 0.0)
    });
    if !(left && right) {
        return 0.0;
    }
    edges
        .map(|line| nearest(at, line).0)
        .fold(f32::INFINITY, f32::min)
}

/// How far `at` is outside the square about `center`, 0 inside it.
///
/// The square reaches `half` from its middle each way.
fn off_square(at: Vec2, center: Vec2, half: f32) -> f32 {
    ((at - center).abs().max_element() - half).max(0.0)
}

/// The color of axis `i`, as the grid and the gizmo draw it: X red, Y green, Z blue.
fn color(i: usize) -> Color32 {
    let linear = [grid::RED, grid::GREEN, grid::BLUE][i];
    Rgba::from_rgb(linear.x, linear.y, linear.z).into()
}

/// Paints shapes given in pixels with a painter, which takes egui's points.
struct Pen<'a> {
    painter: &'a Painter,
    /// egui's pixels per point, which places the shapes.
    ppp: f32,
    /// The window's scale, which sizes the shapes.
    scale: f32,
}

impl Pen<'_> {
    fn at(&self, pixel: Vec2) -> Pos2 {
        Pos2::new(pixel.x / self.ppp, pixel.y / self.ppp)
    }

    /// `points` points, in egui's.
    fn size(&self, points: f32) -> f32 {
        points * self.scale / self.ppp
    }

    fn line(&self, [from, to]: [Vec2; 2], color: Color32) {
        let stroke = Stroke::new(self.size(WIDTH), color);
        self.painter
            .line_segment([self.at(from), self.at(to)], stroke);
    }

    /// The head of an arrow along `line`, at its end.
    fn head(&self, [from, to]: [Vec2; 2], color: Color32) {
        let along = (to - from).normalize_or_zero();
        let (length, half) = (self.scale * HEAD.0, self.scale * HEAD.1);
        let base = to - along * length;
        let corners = [to, base + along.perp() * half, base - along.perp() * half];
        let corners = corners.map(|corner| self.at(corner)).to_vec();
        self.painter
            .add(Shape::convex_polygon(corners, color, Stroke::NONE));
    }

    fn polygon(&self, corners: [Vec2; 4], fill: Color32, stroke: Color32) {
        let corners = corners.map(|corner| self.at(corner)).to_vec();
        let stroke = Stroke::new(self.size(1.0), stroke);
        self.painter
            .add(Shape::convex_polygon(corners, fill, stroke));
    }

    fn circle(&self, center: Vec2, radius: f32, fill: Color32, stroke: Color32) {
        let stroke = Stroke::new(self.size(WIDTH), stroke);
        self.painter
            .circle(self.at(center), self.size(radius), fill, stroke);
    }

    fn square(&self, center: Vec2, half: f32, color: Color32) {
        let side = egui::Vec2::splat(2.0 * self.size(half));
        let rect = egui::Rect::from_center_size(self.at(center), side);
        self.painter.rect_filled(rect, 0.0, color);
    }
}

#[cfg(test)]
mod tests {
    use gg_engine::math::{DAffine3, EulerRot};

    use super::*;
    use crate::tests::{SCALE, VIEW, reading};

    /// A camera `distance` from `target`, turned by `yaw`, `pitch` and `roll` like the editor's.
    ///
    /// It sees 10 units from the bottom of the view to its top at the target, in either projection.
    fn camera(
        target: Vec3,
        [yaw, pitch, roll]: [f32; 3],
        distance: f32,
        perspective: bool,
    ) -> Viewpoint {
        let rotation = Quat::from_euler(EulerRot::YXZ, yaw, pitch, roll);
        let projection = if perspective {
            Projection::Perspective {
                fov: 2.0 * libm::atanf(5.0 / distance),
                near: 0.01,
            }
        } else {
            Projection::Orthographic {
                height: 10.0,
                near: -1000.0,
                far: 1000.0,
            }
        };
        Viewpoint {
            position: (target - rotation * Vec3::NEG_Z * distance).as_dvec3(),
            rotation,
            projection,
        }
    }

    /// From above and to the side, at 40 units. At that distance the rings stay well inside the
    /// outer ring in perspective too.
    fn aside(target: Vec3, perspective: bool) -> Viewpoint {
        camera(target, [0.6, -0.5, 0.0], 40.0, perspective)
    }

    fn sight(viewpoint: Viewpoint) -> Sight {
        Sight::new(viewpoint, VIEW, SCALE).expect("the view shows")
    }

    fn picked(local: Transform, parent: GlobalTransform) -> Picked {
        Picked {
            entity: "0123456789abcdef".parse().expect("an ID"),
            serial: 1,
            local,
            parent,
            stepped: 0,
            waiting: false,
            moves: true,
        }
    }

    /// Off the origin, turned every way and scaled unevenly.
    fn turned() -> Transform {
        Transform {
            translation: DVec3::new(0.5, 0.2, -0.3),
            rotation: Quat::from_euler(EulerRot::XYZ, 0.3, -0.2, 0.5),
            scale: Vec3::new(2.0, 1.0, 0.5),
        }
    }

    /// Where a root at `at` carries its children, as its global transform has it.
    fn carrying(at: Transform) -> GlobalTransform {
        GlobalTransform {
            matrix: at.matrix(),
            rotation: at.rotation,
        }
    }

    /// Parents that flip what they carry by scaling it negatively, as big each way.
    ///
    /// - Along X, a mirror.
    /// - Along X and Y, a half turn about Z, which their rotation leaves out.
    /// - Along X again, a ten-thousandth as big, whose 3x3's determinant in f32 is a trillionth.
    /// - Turned, moved and twice as big, along Z, a mirror.
    fn flipping() -> [GlobalTransform; 4] {
        let along = |scale| {
            carrying(Transform {
                scale,
                ..Transform::IDENTITY
            })
        };
        [
            along(Vec3::new(-1.0, 1.0, 1.0)),
            along(Vec3::new(-1.0, -1.0, 1.0)),
            along(Vec3::new(-1e-4, 1e-4, 1e-4)),
            carrying(Transform {
                translation: DVec3::new(1.0, 2.0, 0.5),
                rotation: Quat::from_rotation_z(0.6) * Quat::from_rotation_x(0.3),
                scale: Vec3::new(2.0, 2.0, -2.0),
            }),
        ]
    }

    /// The 3x3 by which drawing carries an entity turned by `rotation` under `parent`, except its
    /// own scale. Its columns run along the entity's axes as drawn.
    fn drawn(parent: &GlobalTransform, rotation: Quat) -> Mat3 {
        parent.matrix.matrix3.as_mat3() * Mat3::from_quat(rotation)
    }

    fn aim(tool: Tool, viewpoint: Viewpoint, picked: Picked) -> Aim<'static> {
        Aim {
            tool,
            space: Space::Local,
            pivot: Pivot::Individual,
            viewpoint: Some(viewpoint),
            picked: Some(picked),
            along: &[],
            camera: false,
            easing: false,
        }
    }

    fn moved(at: Vec2) -> Event<'static> {
        Event::CursorMoved {
            x: f64::from(at.x),
            y: f64::from(at.y),
        }
    }

    fn left(pressed: bool) -> Event<'static> {
        Event::MouseButton {
            button: MouseButton::Left,
            pressed,
        }
    }

    /// The replies to a drag: the cursor to `from`, a left press, moves to each of `to`, then a
    /// release, the command key held if `command`.
    fn drag(
        handles: &mut Handles,
        aim: &Aim,
        from: Vec2,
        to: &[Vec2],
        command: bool,
    ) -> Vec<Reply> {
        let read = |at: Vec2| Reading {
            command,
            ..reading(at)
        };
        let mut replies = vec![handles.event(&moved(from), &read(from), aim)];
        replies.push(handles.event(&left(true), &read(from), aim));
        let mut at = from;
        for &next in to {
            at = next;
            replies.push(handles.event(&moved(at), &read(at), aim));
        }
        replies.push(handles.event(&left(false), &read(at), aim));
        replies
    }

    /// The values `replies` set, in turn.
    fn sets(replies: &[Reply]) -> Vec<Field> {
        let sets = replies.iter().filter_map(|reply| match *reply {
            Reply::Set(_, field) => Some(field),
            _ => None,
        });
        sets.collect()
    }

    /// The one value a drag's `replies` set. The drag must have grabbed a handle and sealed as it
    /// ended.
    fn set(replies: &[Reply]) -> Field {
        assert_eq!(replies[1], Reply::Take, "{replies:?}");
        assert_eq!(replies.last(), Some(&Reply::Seal), "{replies:?}");
        let [field] = sets(replies)[..] else {
            panic!("one set: {replies:?}");
        };
        field
    }

    /// A point shows where the renderer's matrix puts it.
    ///
    /// The ray through that pixel goes through the point, away from the camera. A segment running
    /// behind the camera in perspective ends at the near plane.
    #[test]
    fn rays_and_pixels_agree_with_the_viewpoints_matrix() {
        for perspective in [false, true] {
            let viewpoint = camera(
                Vec3::new(1.0, -2.0, 0.5),
                [0.4, -0.3, 0.2],
                12.0,
                perspective,
            );
            let sight = sight(viewpoint);
            let clip = viewpoint.view_projection(800.0 / 600.0);
            for point in [
                Vec3::new(1.0, -2.0, 0.5),
                Vec3::new(3.0, 1.0, -2.0),
                Vec3::new(-4.0, 2.5, 3.0),
            ] {
                // As the renderer places it, with Vulkan's y down, and then from the sight's eye.
                let ndc = clip.project_point3(point);
                let point = point - sight.eye.as_vec3();
                let expected = Vec2::new(
                    100.0 + (ndc.x + 1.0) / 2.0 * 800.0,
                    50.0 + (ndc.y + 1.0) / 2.0 * 600.0,
                );
                let pixel = sight.project(point).expect("in front of it");
                assert!(pixel.abs_diff_eq(expected, 1e-3), "{pixel}, not {expected}");
                let ray = sight.ray(pixel);
                let along = (point - ray.origin).dot(ray.direction);
                let off = ray.origin + ray.direction * along - point;
                assert!(
                    off.length() < 1e-4,
                    "{perspective}: {point} is {off} off the ray"
                );
                let back = -sight.toward(point);
                assert!(
                    ray.direction.abs_diff_eq(back, 1e-4),
                    "{}, not {back}",
                    ray.direction
                );
            }
        }
        let viewpoint = camera(Vec3::ZERO, [0.4, -0.3, 0.0], 12.0, true);
        let sight = sight(viewpoint);
        let forward = viewpoint.rotation * Vec3::NEG_Z;
        // From the sight's eye, which its points are from: the world's origin, and 3 behind it.
        let (origin, behind) = (-sight.eye.as_vec3(), -forward * 3.0);
        let (_, [start, end]) = sight.segment(origin, behind).expect("partly in front");
        let cut = origin.lerp(behind, end);
        let depth = cut.dot(forward);
        assert!(
            start == 0.0 && (depth - 0.01).abs() < 1e-4,
            "{start}, {depth}"
        );
        assert!(sight.project(behind).is_none());
        assert!(sight.segment(behind, behind - forward).is_none());
    }

    /// A press on each handle of each tool hits it, in either projection.
    ///
    /// A press far off hits none, nor does one with a tool without handles. An axis pointing at the
    /// camera and a plane edge-on to it are hidden and unhit, fading in between. Move shows nothing
    /// for an entity under a flat parent, because no move would take the entity across it.
    #[test]
    fn presses_hit_each_handle_and_none_hidden() {
        for perspective in [false, true] {
            let sight = sight(aside(Vec3::ZERO, perspective));
            let placed = place(&sight, Space::Local, &GlobalTransform::IDENTITY, &turned())
                .expect("in view");
            let shown = placed.axis.iter().chain(&placed.plane);
            assert!(shown.into_iter().all(|&shown| shown > 0.5), "{placed:?}");
            let Placed {
                origin,
                center,
                axes,
                length,
                toward,
                ..
            } = placed;
            let at = |point: Vec3| sight.project(point).expect("in view");
            let hit = |tool, at| placed.hit(&sight, tool, at);
            for i in 0..3 {
                let (u, v) = (axes[(i + 1) % 3], axes[(i + 2) % 3]);
                let along = origin + axes[i] * length * 0.7;
                assert_eq!(hit(Tool::Move, at(along)), Some(Handle::Axis(i)), "{i}");
                let middle = origin + (u + v) * (PLANE.0 + PLANE.1) / 2.0 * length;
                assert_eq!(hit(Tool::Move, at(middle)), Some(Handle::Plane(i)), "{i}");
                let end = origin + axes[i] * length;
                assert_eq!(hit(Tool::Scale, at(end)), Some(Handle::Axis(i)), "{i}");
                // The ring's point nearest the camera.
                let near = origin + facing(axes[i], toward) * length;
                assert_eq!(hit(Tool::Rotate, at(near)), Some(Handle::Ring(i)), "{i}");
            }
            assert_eq!(hit(Tool::Move, center), Some(Handle::Center));
            assert_eq!(hit(Tool::Scale, center), Some(Handle::Center));
            let outer = center + Vec2::new(0.0, -sight.pixels(OUTER * LENGTH));
            assert_eq!(hit(Tool::Rotate, outer), Some(Handle::Outer));
            let far = center + Vec2::splat(sight.pixels(2.0 * LENGTH));
            for tool in [Tool::Move, Tool::Rotate, Tool::Scale] {
                assert_eq!(hit(tool, far), None, "{tool:?}");
            }
            for tool in [Tool::Select, Tool::Pan, Tool::Orbit] {
                assert_eq!(hit(tool, center), None, "{tool:?}");
            }
        }
        // From the front, Z points at the camera, and the planes through it are edge-on. A press
        // on their squares, slivers along X and Y, hits those axes. 14° off, Z is half shown.
        let front = sight(camera(Vec3::ZERO, [0.0; 3], 40.0, false));
        let placed = place(
            &front,
            Space::Local,
            &GlobalTransform::IDENTITY,
            &Transform::IDENTITY,
        )
        .expect("in view");
        assert_eq!(
            (placed.axis, placed.plane),
            ([1.0, 1.0, 0.0], [0.0, 0.0, 1.0])
        );
        let sliver = |u: Vec3| {
            let at = (u + Vec3::Z) * 0.3 * placed.length;
            front.project(at).expect("in view")
        };
        assert_eq!(
            placed.hit(&front, Tool::Move, sliver(Vec3::Y)),
            Some(Handle::Axis(1))
        );
        assert_eq!(
            placed.hit(&front, Tool::Move, sliver(Vec3::X)),
            Some(Handle::Axis(0))
        );
        let fourteen = sight(camera(
            Vec3::ZERO,
            [14.0 * PI / 180.0, 0.0, 0.0],
            40.0,
            false,
        ));
        let placed = place(
            &fourteen,
            Space::Local,
            &GlobalTransform::IDENTITY,
            &Transform::IDENTITY,
        )
        .expect("in view");
        assert!((placed.axis[2] - 0.5).abs() < 1e-3, "{:?}", placed.axis);
        let flat = GlobalTransform {
            matrix: DAffine3::from_scale(DVec3::new(1.0, 0.0, 1.0)),
            rotation: Quat::IDENTITY,
        };
        let on_flat = picked(Transform::IDENTITY, flat);
        let handles = Handles::default();
        assert!(
            handles
                .placed(&front, Tool::Move, Space::Local, &on_flat)
                .is_none()
        );
        assert!(
            handles
                .placed(&front, Tool::Rotate, Space::Local, &on_flat)
                .is_some()
        );
        // Nor anything for an entity out at infinity, or turned by what's no rotation.
        let infinite = Transform {
            translation: DVec3::new(f64::from(f32::INFINITY), 0.0, 0.0),
            ..Transform::IDENTITY
        };
        let lost = Transform {
            rotation: Quat::from_xyzw(f32::NAN, 0.0, 0.0, 1.0),
            ..Transform::IDENTITY
        };
        for local in [infinite, lost] {
            assert!(
                place(&front, Space::Local, &GlobalTransform::IDENTITY, &local).is_none(),
                "{local:?}"
            );
        }
    }

    /// Each move keeps the grabbed point under the cursor, in either projection.
    ///
    /// Along an axis, that holds wherever on screen the cursor goes. Across a plane, or the view's
    /// plane, it holds anywhere.
    #[test]
    fn a_move_keeps_the_point_grabbed_under_the_cursor() {
        for perspective in [false, true] {
            let viewpoint = aside(Vec3::ZERO, perspective);
            let sight = sight(viewpoint);
            let local = turned();
            let picked = picked(local, GlobalTransform::IDENTITY);
            let aim = aim(Tool::Move, viewpoint, picked);
            let placed = place(&sight, Space::Local, &picked.parent, &local).expect("in view");
            let Placed {
                origin,
                center,
                axes,
                length,
                toward,
                ..
            } = placed;
            let at = |point: Vec3| sight.project(point).expect("in view");
            for axis in axes {
                let grabbed = origin + axis * length * 0.7;
                let to = at(grabbed + axis * 1.5);
                let replies = drag(&mut Handles::default(), &aim, at(grabbed), &[to], false);
                let Field::Translation(moved) = set(&replies) else {
                    panic!("{replies:?}");
                };
                let expected = local.translation + (axis * 1.5).as_dvec3();
                assert!(
                    moved.abs_diff_eq(expected, 1e-3),
                    "{axis}: {moved}, not {expected}"
                );
            }
            let squares = (0..3).map(|k| {
                let (u, v) = (axes[(k + 1) % 3], axes[(k + 2) % 3]);
                let middle = origin + (u + v) * (PLANE.0 + PLANE.1) / 2.0 * length;
                (at(middle), axes[k])
            });
            for (from, normal) in squares.chain([(center, toward)]) {
                let to = from + Vec2::new(37.0, -23.0);
                let replies = drag(&mut Handles::default(), &aim, from, &[to], false);
                let Field::Translation(moved) = set(&replies) else {
                    panic!("{replies:?}");
                };
                let grabbed = sight.ray(from).meet(origin, normal).expect("on the plane");
                let now = at(grabbed + (moved - local.translation).as_vec3());
                assert!(now.abs_diff_eq(to, 0.05), "{normal}: {now}, not {to}");
            }
        }
    }

    /// Dragged up toward the ground's horizon in perspective, a move goes further the nearer the
    /// cursor gets.
    ///
    /// The move stays finite all the way. Past the horizon, where the ray meets the ground behind
    /// the camera, the drag keeps its last value instead of jumping.
    #[test]
    fn past_a_planes_horizon_a_drag_keeps_its_last_value() {
        // 15° down, which puts the ground's horizon 15° above the view's middle, in view.
        let distance = 5.0 / libm::tanf(PI / 6.0);
        let viewpoint = camera(Vec3::ZERO, [0.0, -15.0 * PI / 180.0, 0.0], distance, true);
        let sight = sight(viewpoint);
        let picked = picked(Transform::IDENTITY, GlobalTransform::IDENTITY);
        let aim = aim(Tool::Move, viewpoint, picked);
        let placed = place(
            &sight,
            Space::Local,
            &GlobalTransform::IDENTITY,
            &Transform::IDENTITY,
        )
        .expect("in view");
        let middle = (PLANE.0 + PLANE.1) / 2.0 * placed.length;
        let from = sight
            .project(Vec3::new(middle, 0.0, middle) + placed.origin)
            .expect("in view");
        let horizon = 50.0 + (1.0 - libm::tanf(15.0 * PI / 180.0) / libm::tanf(PI / 6.0)) * 300.0;
        let steps: Vec<Vec2> = (1..60)
            .map(|i| from - Vec2::new(0.0, 10.0 * i as f32))
            .collect();
        let replies = drag(&mut Handles::default(), &aim, from, &steps, false);
        assert_eq!(replies[1], Reply::Take);
        let mut away = 0.0;
        for (reply, at) in replies[2..replies.len() - 1].iter().zip(&steps) {
            match *reply {
                Reply::Set(_, Field::Translation(moved)) => {
                    assert!(at.y > horizon && moved.is_finite(), "{at}: {moved}");
                    assert!(-moved.z > away, "{at}: {moved} goes further");
                    away = -moved.z;
                }
                Reply::Pass => assert!(at.y < horizon, "{at} sets nothing"),
                other => panic!("{other:?}"),
            }
        }
        assert!(away > 10.0, "{away}");
    }

    /// A ring's drag turns by the angle the cursor goes round its axis, bringing the grabbed point
    /// along under the cursor.
    ///
    /// Edge-on, it turns by the cursor's travel across the view, bringing the near half's grabbed
    /// point along too. Both hold on either side of the switch, in either projection.
    #[test]
    fn a_ring_turns_by_the_angle_or_edge_on_by_the_travel() {
        // Turned off the axes about the world's up, so that ring Y's point nearest the camera is
        // on no other ring. The presses grab that point.
        for perspective in [false, true] {
            let viewpoint = camera(Vec3::ZERO, [0.5, -0.9, 0.0], 40.0, perspective);
            let sight = sight(viewpoint);
            let picked = picked(Transform::IDENTITY, GlobalTransform::IDENTITY);
            let aim = aim(Tool::Rotate, viewpoint, picked);
            let placed = place(
                &sight,
                Space::Local,
                &GlobalTransform::IDENTITY,
                &Transform::IDENTITY,
            )
            .expect("in view");
            let grabbed = facing(Vec3::Y, placed.toward) * placed.length;
            let turned = Quat::from_rotation_y(0.6) * grabbed;
            let [from, to] = [grabbed, turned]
                .map(|point| sight.project(placed.origin + point).expect("in view"));
            assert_eq!(
                placed.hit(&sight, Tool::Rotate, from),
                Some(Handle::Ring(1))
            );
            let replies = drag(&mut Handles::default(), &aim, from, &[to], false);
            let Field::Rotation(rotation) = set(&replies) else {
                panic!("{replies:?}");
            };
            assert!((rotation * grabbed).abs_diff_eq(turned, 1e-3), "{rotation}");
        }
        // Nearly level, so that ring Y is nearly edge-on: just inside cos 85° and just past.
        for perspective in [false, true] {
            for degrees in [4.9, 5.1] {
                let pitch = -degrees * PI / 180.0;
                let viewpoint = camera(Vec3::ZERO, [0.5, pitch, 0.0], 40.0, perspective);
                let sight = sight(viewpoint);
                let picked = picked(Transform::IDENTITY, GlobalTransform::IDENTITY);
                let aim = aim(Tool::Rotate, viewpoint, picked);
                let placed = place(
                    &sight,
                    Space::Local,
                    &GlobalTransform::IDENTITY,
                    &Transform::IDENTITY,
                )
                .expect("in view");
                let edge_on = Vec3::Y.dot(placed.toward).abs() < EDGE_ON;
                assert_eq!(edge_on, degrees < 5.0, "{degrees}°");
                let near = facing(Vec3::Y, placed.toward) * placed.length;
                let from = sight.project(placed.origin + near).expect("in view");
                assert_eq!(
                    placed.hit(&sight, Tool::Rotate, from),
                    Some(Handle::Ring(1))
                );
                // Along the ring's tangent there, which goes right across the view.
                let to = from + Vec2::new(6.0, 0.0);
                let replies = drag(&mut Handles::default(), &aim, from, &[to], false);
                let Field::Rotation(rotation) = set(&replies) else {
                    panic!("{replies:?}");
                };
                let now = sight
                    .project(placed.origin + rotation * near)
                    .expect("in view");
                assert!(now.distance(to) < 0.1, "{degrees}°: {now}, not {to}");
            }
        }
    }

    /// The outer ring turns about the view's axis by the angle the cursor goes round the origin on
    /// screen.
    ///
    /// So a point of the entity's at the press's angle follows the cursor round.
    #[test]
    fn the_outer_ring_turns_about_the_views_axis() {
        for perspective in [false, true] {
            let local = turned();
            // At the view's middle, where a turn about the view's axis turns the image about it.
            let viewpoint = aside(local.translation.as_vec3(), perspective);
            let sight = sight(viewpoint);
            let picked = picked(local, GlobalTransform::IDENTITY);
            let aim = aim(Tool::Rotate, viewpoint, picked);
            let placed =
                place(&sight, Space::Local, &GlobalTransform::IDENTITY, &local).expect("in view");
            let radius = sight.pixels(OUTER * LENGTH);
            let from = placed.center - Vec2::new(0.0, radius);
            // Clockwise on screen, whose y goes down.
            let way = Vec2::new(libm::sinf(0.5), -libm::cosf(0.5));
            let to = placed.center + way * radius;
            let replies = drag(&mut Handles::default(), &aim, from, &[to], false);
            let Field::Rotation(rotation) = set(&replies) else {
                panic!("{replies:?}");
            };
            let by = rotation * local.rotation.inverse();
            let above = viewpoint.rotation * Vec3::Y * 0.5;
            let now = sight.project(placed.origin + by * above).expect("in view") - placed.center;
            assert!(now.normalize().abs_diff_eq(way, 1e-3), "{now}, not {way}");
        }
    }

    /// Scale's axis scales its component by the drag's travel along it, a handles' length doubling
    /// it.
    ///
    /// Back past the origin, the component goes no lower than a thousandth. A 0 stays 0. The middle
    /// square scales all three by the cursor's travel right, a handles' length doubling them.
    #[test]
    fn scale_goes_by_the_travel() {
        let viewpoint = aside(Vec3::ZERO, false);
        let sight = sight(viewpoint);
        let local = Transform {
            scale: Vec3::new(2.0, 0.0, 0.5),
            ..turned()
        };
        let picked = picked(local, GlobalTransform::IDENTITY);
        let aim = aim(Tool::Scale, viewpoint, picked);
        let placed =
            place(&sight, Space::Local, &GlobalTransform::IDENTITY, &local).expect("in view");
        let Placed {
            origin,
            center,
            axes,
            length,
            ..
        } = placed;
        let at = |point: Vec3| sight.project(point).expect("in view");
        let end = origin + axes[0] * length;
        for (to, x) in [
            (end + axes[0] * length, 4.0),
            (origin - axes[0] * length, 0.002),
        ] {
            let replies = drag(&mut Handles::default(), &aim, at(end), &[at(to)], false);
            let Field::Scale(scaled) = set(&replies) else {
                panic!("{replies:?}");
            };
            let expected = Vec3::new(x, 0.0, 0.5);
            assert!(
                scaled.abs_diff_eq(expected, 1e-4),
                "{scaled}, not {expected}"
            );
        }
        let y = origin + axes[1] * length;
        let replies = drag(
            &mut Handles::default(),
            &aim,
            at(y),
            &[at(y + axes[1] * length)],
            false,
        );
        assert_eq!(replies[1], Reply::Take);
        assert_eq!(sets(&replies), []);
        let to = center + Vec2::new(sight.pixels(LENGTH), 40.0);
        let replies = drag(&mut Handles::default(), &aim, center, &[to], false);
        let Field::Scale(scaled) = set(&replies) else {
            panic!("{replies:?}");
        };
        let expected = Vec3::new(4.0, 0.0, 1.0);
        assert!(
            scaled.abs_diff_eq(expected, 1e-4),
            "{scaled}, not {expected}"
        );
    }

    /// With the command key held, a drag snaps.
    ///
    /// - A move ends on half units along the handles' axes, counted from the world's origin.
    /// - A turn snaps to 45° from its start.
    /// - A scale snaps to halves of its start, at least one half.
    ///
    /// Pressing or letting go of the key mid-drag sets the value again, snapped or not.
    #[test]
    fn the_command_key_snaps_moves_to_the_grid_and_turns_and_scales_from_their_start() {
        let viewpoint = aside(Vec3::ZERO, false);
        let sight = sight(viewpoint);
        let local = turned();
        let picked = picked(local, GlobalTransform::IDENTITY);
        let placed =
            place(&sight, Space::Local, &GlobalTransform::IDENTITY, &local).expect("in view");
        let Placed {
            origin,
            axes,
            length,
            toward,
            ..
        } = placed;
        let at = |point: Vec3| sight.project(point).expect("in view");
        let grabbed = origin + axes[0] * length * 0.7;
        let (from, to) = (at(grabbed), at(grabbed + axes[0] * 1.3));
        let moving = aim(Tool::Move, viewpoint, picked);
        let replies = drag(&mut Handles::default(), &moving, from, &[to], true);
        let Field::Translation(went) = set(&replies) else {
            panic!("{replies:?}");
        };
        // The end along X is the multiple of a half nearest 1.3 past the start.
        let start = local.translation.dot(axes[0].as_dvec3());
        let gridded = ((start + 1.3) / 0.5).round() * 0.5 - start;
        let on_grid = local.translation + axes[0].as_dvec3() * gridded;
        assert!(went.abs_diff_eq(on_grid, 1e-4), "{went}, not {on_grid}");
        // Ring Z, turned 50° round.
        let near = origin + facing(axes[2], toward) * length;
        let turned = origin + Quat::from_axis_angle(axes[2], 50.0 * PI / 180.0) * (near - origin);
        let turning = aim(Tool::Rotate, viewpoint, picked);
        let replies = drag(
            &mut Handles::default(),
            &turning,
            at(near),
            &[at(turned)],
            true,
        );
        let Field::Rotation(rotation) = set(&replies) else {
            panic!("{replies:?}");
        };
        let expected = local.rotation * Quat::from_rotation_z(FRAC_PI_4);
        assert!(
            rotation.abs_diff_eq(expected, 1e-4),
            "{rotation}, not {expected}"
        );
        // X's scale, by 1.3 and by 0.1 of itself.
        let end = origin + axes[0] * length;
        let scaling = aim(Tool::Scale, viewpoint, picked);
        for (by, snapped) in [(0.3, 1.5), (-0.9, 0.5)] {
            let to = at(end + axes[0] * length * by);
            let replies = drag(&mut Handles::default(), &scaling, at(end), &[to], true);
            let Field::Scale(scaled) = set(&replies) else {
                panic!("{replies:?}");
            };
            assert!((scaled.x - 2.0 * snapped).abs() < 1e-4, "{by}: {scaled}");
        }
        // Ctrl pressed as the move goes on, then let go.
        let mut handles = Handles::default();
        handles.event(&moved(from), &reading(from), &moving);
        handles.event(&left(true), &reading(from), &moving);
        let unsnapped = handles.event(&moved(to), &reading(to), &moving);
        let ctrl = |pressed| Event::Key {
            key: Key::ControlLeft,
            pressed,
            repeat: false,
        };
        let held = Reading {
            command: true,
            ..reading(to)
        };
        let snapped = handles.event(&ctrl(true), &held, &moving);
        let again = handles.event(&ctrl(false), &reading(to), &moving);
        let (Reply::Set(_, Field::Translation(first)), Reply::Set(_, Field::Translation(snap))) =
            (unsnapped, snapped)
        else {
            panic!("{unsnapped:?}, {snapped:?}");
        };
        assert!(first.abs_diff_eq(local.translation + (axes[0] * 1.3).as_dvec3(), 1e-4));
        assert!(snap.abs_diff_eq(on_grid, 1e-4), "{snap}, not {on_grid}");
        assert_eq!(again, unsnapped);
    }

    /// A snapped move lands an entity off the grid on the grid, in the world.
    ///
    /// A child at x = 0.37 in the world, under a moved parent, goes to 1 when dragged 0.6 along X.
    /// Dragged across the XY plane, it goes to the grid along X and Y, and keeps its Z.
    #[test]
    fn a_snapped_move_lands_on_the_worlds_grid() {
        let viewpoint = aside(Vec3::ZERO, false);
        let sight = sight(viewpoint);
        let parent = carrying(Transform {
            translation: DVec3::new(0.1, 0.0, 0.0),
            ..Transform::IDENTITY
        });
        let local = Transform {
            translation: DVec3::new(0.27, 0.2, -0.3),
            ..Transform::IDENTITY
        };
        let aim = Aim {
            space: Space::World,
            ..aim(Tool::Move, viewpoint, picked(local, parent))
        };
        let placed = place(&sight, Space::World, &parent, &local).expect("in view");
        let Placed {
            origin,
            axes,
            length,
            ..
        } = placed;
        let at = |point: Vec3| sight.project(point).expect("in view");
        let moved = |from: Vec3, by: Vec3| {
            let replies = drag(
                &mut Handles::default(),
                &aim,
                at(from),
                &[at(from + by)],
                true,
            );
            let Field::Translation(moved) = set(&replies) else {
                panic!("{replies:?}");
            };
            moved
        };
        // In the parent's space, 0.1 short of the world's along X.
        let along = moved(origin + axes[0] * length * 0.7, Vec3::X * 0.6);
        let expected = DVec3::new(0.9, 0.2, -0.3);
        assert!(along.abs_diff_eq(expected, 1e-4), "{along}, not {expected}");
        let square = origin + (axes[0] + axes[1]) * (PLANE.0 + PLANE.1) / 2.0 * length;
        let across = moved(square, Vec3::new(0.6, 0.45, 0.0));
        let expected = DVec3::new(0.9, 0.5, -0.3);
        assert!(
            across.abs_diff_eq(expected, 1e-4),
            "{across}, not {expected}"
        );
    }

    /// A child under a turned parent scaled unevenly moves in the world along its own axis as
    /// shown, as far as the cursor goes.
    ///
    /// The move is taken into the parent's space. The same holds for a child whose turned
    /// grandparent scales a hundred times more one way and a hundred times less another, skewing
    /// the 3x3 that carries it.
    #[test]
    fn a_child_under_a_turned_scaled_parent_moves_along_its_axis_in_the_world() {
        let parent_at = Transform {
            translation: DVec3::new(1.0, 2.0, 0.5),
            rotation: Quat::from_rotation_z(0.6) * Quat::from_rotation_x(0.3),
            scale: Vec3::new(2.0, 0.5, 1.5),
        };
        let grandparent_at = Transform {
            rotation: Quat::from_rotation_y(0.4) * Quat::from_rotation_z(-0.5),
            scale: Vec3::new(100.0, 1.0, 0.01),
            ..Transform::IDENTITY
        };
        let skewed = GlobalTransform {
            matrix: grandparent_at.matrix() * parent_at.matrix(),
            rotation: grandparent_at.rotation * parent_at.rotation,
        };
        let local = Transform {
            translation: DVec3::new(0.3, -0.4, 0.2),
            rotation: Quat::from_rotation_y(0.7),
            scale: Vec3::ONE,
        };
        for parent in [carrying(parent_at), skewed] {
            moves_along_its_axes(parent, local, Space::Local);
        }
    }

    /// In the world's space, Move's arrows run along the world's axes. A drag of the X arrow
    /// changes only world X for an entity turned 45° about Z, under a turned, unevenly scaled
    /// parent, itself under one that skews the 3x3 that carries it.
    #[test]
    fn in_the_worlds_space_a_move_goes_along_the_worlds_axes_under_a_turned_parent() {
        let parent_at = Transform {
            translation: DVec3::new(1.0, 2.0, 0.5),
            rotation: Quat::from_rotation_y(0.9) * Quat::from_rotation_x(-0.4),
            scale: Vec3::new(2.0, 0.5, 1.5),
        };
        let grandparent_at = Transform {
            rotation: Quat::from_rotation_y(0.4) * Quat::from_rotation_z(-0.5),
            scale: Vec3::new(100.0, 1.0, 0.01),
            ..Transform::IDENTITY
        };
        let skewed = GlobalTransform {
            matrix: grandparent_at.matrix() * parent_at.matrix(),
            rotation: grandparent_at.rotation * parent_at.rotation,
        };
        let local = Transform {
            translation: DVec3::new(0.3, -0.4, 0.2),
            rotation: Quat::from_rotation_z(FRAC_PI_4),
            scale: Vec3::ONE,
        };
        for parent in [carrying(parent_at), skewed] {
            moves_along_its_axes(parent, local, Space::World);
        }
    }

    /// Checks that `local` under `parent` moves in the world along each axis the handles show in
    /// `space`, as far as the cursor goes, in either projection.
    fn moves_along_its_axes(parent: GlobalTransform, local: Transform, space: Space) {
        let world = parent.matrix.transform_point3(local.translation);
        for perspective in [false, true] {
            let viewpoint = aside(world.as_vec3(), perspective);
            let sight = sight(viewpoint);
            let picked = picked(local, parent);
            let aim = Aim {
                space,
                ..aim(Tool::Move, viewpoint, picked)
            };
            let placed = place(&sight, space, &parent, &local).expect("in view");
            if space == Space::World {
                assert_eq!(placed.axes, [Vec3::X, Vec3::Y, Vec3::Z]);
            }
            let Placed {
                origin,
                axes,
                length,
                ..
            } = placed;
            assert!(origin.abs_diff_eq((world - sight.eye).as_vec3(), 1e-5));
            let at = |point: Vec3| sight.project(point).expect("in view");
            for axis in axes {
                let grabbed = origin + axis * length * 0.7;
                let to = at(grabbed + axis * 1.5);
                let replies = drag(&mut Handles::default(), &aim, at(grabbed), &[to], false);
                let Field::Translation(moved) = set(&replies) else {
                    panic!("{replies:?}");
                };
                let now = parent.matrix.transform_point3(moved);
                let expected = sight.eye + (origin + axis * 1.5).as_dvec3();
                assert!(
                    now.abs_diff_eq(expected, 1e-3),
                    "{axis}: {now}, not {expected}"
                );
            }
        }
    }

    /// Under a parent scaling negatively, the handles' axes run along the entity's axes as drawn.
    ///
    /// They're mirrored or turned half round, for an entity turned or not. Under a turned parent
    /// scaling unevenly, which skews a turned entity's axes, they're the entity's own axes turned
    /// by the parent's rotation. They're mirrored where the parent's scale mirrors.
    #[test]
    fn the_axes_run_along_the_drawn_ones() {
        let sight = sight(aside(Vec3::ZERO, false));
        let along = |parent: &GlobalTransform, rotation: Quat, expected: Mat3| {
            let local = Transform {
                rotation,
                ..Transform::IDENTITY
            };
            let placed = place(&sight, Space::Local, parent, &local).expect("in view");
            for (i, axis) in placed.axes.into_iter().enumerate() {
                let expected = expected.col(i).normalize();
                assert!(
                    axis.abs_diff_eq(expected, 1e-5),
                    "{parent:?}, {rotation}: {axis}, not {expected}"
                );
            }
        };
        for parent in flipping() {
            for rotation in [
                Quat::IDENTITY,
                Quat::from_rotation_z(PI / 6.0),
                turned().rotation,
            ] {
                along(&parent, rotation, drawn(&parent, rotation));
            }
        }
        let turn = Quat::from_rotation_z(0.6) * Quat::from_rotation_x(0.3);
        let rotation = turned().rotation;
        for scale in [Vec3::new(2.0, 0.5, 1.5), Vec3::new(-2.0, 0.5, 1.5)] {
            let parent = carrying(Transform {
                rotation: turn,
                scale,
                ..Transform::IDENTITY
            });
            let mirrored = Mat3::from_diagonal(scale.signum());
            let expected = Mat3::from_quat(turn) * mirrored * Mat3::from_quat(rotation);
            along(&parent, rotation, expected);
        }
    }

    /// Under a parent scaling negatively, a ring's drag turns the entity as drawn the way the
    /// cursor goes.
    ///
    /// A ring turns it about the ring's axis by the angle round it. The outer ring turns it about
    /// the view's axis by the angle round the origin on screen. This holds for an entity turned or
    /// not, in either projection.
    #[test]
    fn under_a_negative_scale_the_rings_turn_it_the_way_the_cursor_goes() {
        for perspective in [false, true] {
            for parent in flipping() {
                for rotation in [
                    Quat::IDENTITY,
                    Quat::from_rotation_z(PI / 6.0),
                    turned().rotation,
                ] {
                    let local = Transform {
                        rotation,
                        ..Transform::IDENTITY
                    };
                    let origin = parent.matrix.transform_point3(local.translation);
                    // As the ring test above sees it, from where no ring is edge-on here. The
                    // entity sits at the view's middle, where a turn about the view's axis turns
                    // the image about it.
                    let viewpoint = camera(origin.as_vec3(), [0.5, -0.9, 0.0], 40.0, perspective);
                    let sight = sight(viewpoint);
                    let origin = (origin - sight.eye).as_vec3();
                    let aim = aim(Tool::Rotate, viewpoint, picked(local, parent));
                    let placed = place(&sight, Space::Local, &parent, &local).expect("in view");
                    let Placed {
                        center,
                        axes,
                        length,
                        toward,
                        ..
                    } = placed;
                    let at = |point: Vec3| sight.project(point).expect("in view");
                    let before = drawn(&parent, rotation);
                    let turns = |from: Vec2, to: Vec2, expected: Mat3| {
                        let replies = drag(&mut Handles::default(), &aim, from, &[to], false);
                        let Field::Rotation(dragged) = set(&replies) else {
                            panic!("{replies:?}");
                        };
                        let now = drawn(&parent, dragged);
                        // As big as the parent is, a ten-thousandth of a unit for one of them.
                        let tolerance = 1e-3 * expected.x_axis.length();
                        assert!(
                            now.abs_diff_eq(expected, tolerance),
                            "{parent:?}, {local:?}: {now}, not {expected}"
                        );
                    };
                    for (i, axis) in axes.into_iter().enumerate() {
                        // From the ring's point nearest the camera, 0.6 round.
                        let turn = Quat::from_axis_angle(axis, 0.6);
                        let grabbed = facing(axis, toward) * length;
                        let from = at(origin + grabbed);
                        assert_eq!(
                            placed.hit(&sight, Tool::Rotate, from),
                            Some(Handle::Ring(i)),
                            "{parent:?}, {local:?}"
                        );
                        let to = at(origin + turn * grabbed);
                        turns(from, to, Mat3::from_quat(turn) * before);
                    }
                    // Clockwise on screen, whose y goes down, from the top: about the view's axis
                    // pointing away from the camera.
                    let radius = sight.pixels(OUTER * LENGTH);
                    let way = Vec2::new(libm::sinf(0.5), -libm::cosf(0.5));
                    let from = center - Vec2::new(0.0, radius);
                    let turn = Quat::from_axis_angle(-toward, 0.5);
                    turns(from, center + way * radius, Mat3::from_quat(turn) * before);
                }
            }
        }
    }

    /// Under a parent scaling negatively, Move's arrows and Scale's axes run along a turned
    /// entity's axes as drawn.
    ///
    /// A move along one keeps the grabbed point under the cursor. A scale along one scales the
    /// component that drawing scales it by. Both hold in either projection.
    #[test]
    fn under_a_negative_scale_move_and_scale_go_along_the_drawn_axes() {
        let local = turned();
        for perspective in [false, true] {
            for parent in flipping() {
                let origin = parent.matrix.transform_point3(local.translation);
                let viewpoint = aside(origin.as_vec3(), perspective);
                let sight = sight(viewpoint);
                let origin = (origin - sight.eye).as_vec3();
                let picked = picked(local, parent);
                let length = place(&sight, Space::Local, &parent, &local)
                    .expect("in view")
                    .length;
                let at = |point: Vec3| sight.project(point).expect("in view");
                let frame = drawn(&parent, local.rotation);
                for i in 0..3 {
                    let axis = frame.col(i).normalize();
                    let grabbed = origin + axis * length * 0.7;
                    let to = at(grabbed + axis * 1.5);
                    let moving = aim(Tool::Move, viewpoint, picked);
                    let replies = drag(&mut Handles::default(), &moving, at(grabbed), &[to], false);
                    let Field::Translation(moved) = set(&replies) else {
                        panic!("{replies:?}");
                    };
                    let now = parent.matrix.transform_point3(moved);
                    let expected = sight.eye + (origin + axis * 1.5).as_dvec3();
                    assert!(
                        now.abs_diff_eq(expected, 1e-3),
                        "{parent:?}, {i}: {now}, not {expected}"
                    );
                    // From the axis's end, a handles' length further along it, which doubles it.
                    let end = origin + axis * length;
                    let to = at(end + axis * length);
                    let scaling = aim(Tool::Scale, viewpoint, picked);
                    let replies = drag(&mut Handles::default(), &scaling, at(end), &[to], false);
                    let Field::Scale(scaled) = set(&replies) else {
                        panic!("{replies:?}");
                    };
                    let mut expected = local.scale;
                    expected[i] *= 2.0;
                    assert!(
                        scaled.abs_diff_eq(expected, 1e-4),
                        "{parent:?}, {i}: {scaled}, not {expected}"
                    );
                }
            }
        }
    }

    /// An entity flipped by its own negative scale shows its handles along its axes as drawn, and
    /// drags go the way they point.
    ///
    /// A move along an arrow keeps the grabbed point under the cursor. A scale along an axis
    /// doubles that component, keeping its sign. A ring turns the entity as drawn the way the
    /// cursor goes, and another picked entity like it by the same turn. This holds under a parent
    /// that mirrors or not, in either projection.
    #[test]
    fn an_entity_flipped_by_its_own_scale_drags_the_way_its_handles_point() {
        let parents = [GlobalTransform::IDENTITY, flipping()[0], flipping()[3]];
        let scales = [
            Vec3::new(-2.0, 1.0, 0.5),
            Vec3::new(-1.0, -1.0, 1.0),
            Vec3::new(1.5, 1.0, -0.5),
        ];
        // The 3x3 that draws an entity under `parent`, but for its own scale's sizes.
        let drawn = |parent: &GlobalTransform, rotation: Quat, scale: Vec3| {
            drawn(parent, rotation) * Mat3::from_diagonal(signs(scale))
        };
        for perspective in [false, true] {
            for parent in parents {
                for scale in scales {
                    let local = Transform { scale, ..turned() };
                    let picked = picked(local, parent);
                    let frame = drawn(&parent, local.rotation, scale);
                    let world = parent.matrix.transform_point3(local.translation);

                    let viewpoint = aside(world.as_vec3(), perspective);
                    let sight = sight(viewpoint);
                    let origin = (world - sight.eye).as_vec3();
                    let placed = place(&sight, Space::Local, &parent, &local).expect("in view");
                    let length = placed.length;
                    let at = |point: Vec3| sight.project(point).expect("in view");
                    for (i, axis) in placed.axes.into_iter().enumerate() {
                        let expected = frame.col(i).normalize();
                        assert!(
                            axis.abs_diff_eq(expected, 1e-5),
                            "{parent:?}, {scale}, {i}: {axis}, not {expected}"
                        );
                        // Past Move's squares, which can hide the arrow's near part on screen.
                        let grabbed = origin + axis * length * 0.9;
                        assert_eq!(
                            placed.hit(&sight, Tool::Move, at(grabbed)),
                            Some(Handle::Axis(i)),
                            "{parent:?}, {scale}"
                        );
                        let to = at(grabbed + axis * 1.5);
                        let moving = aim(Tool::Move, viewpoint, picked);
                        let replies =
                            drag(&mut Handles::default(), &moving, at(grabbed), &[to], false);
                        let Field::Translation(moved) = set(&replies) else {
                            panic!("{replies:?}");
                        };
                        let now = parent.matrix.transform_point3(moved);
                        let expected = sight.eye + (origin + axis * 1.5).as_dvec3();
                        assert!(
                            now.abs_diff_eq(expected, 1e-3),
                            "{parent:?}, {scale}, {i}: {now}, not {expected}"
                        );
                        let end = origin + axis * length;
                        let to = at(end + axis * length);
                        let scaling = aim(Tool::Scale, viewpoint, picked);
                        let replies =
                            drag(&mut Handles::default(), &scaling, at(end), &[to], false);
                        let Field::Scale(scaled) = set(&replies) else {
                            panic!("{replies:?}");
                        };
                        let mut expected = scale;
                        expected[i] *= 2.0;
                        assert!(
                            scaled.abs_diff_eq(expected, 1e-4),
                            "{parent:?}, {scale}, {i}: {scaled}, not {expected}"
                        );
                    }

                    // As the ring test above sees it, from where no ring is edge-on here.
                    let viewpoint = camera(world.as_vec3(), [0.5, -0.9, 0.0], 40.0, perspective);
                    let sight = self::sight(viewpoint);
                    let origin = (world - sight.eye).as_vec3();
                    let placed = place(&sight, Space::Local, &parent, &local).expect("in view");
                    let at = |point: Vec3| sight.project(point).expect("in view");
                    let along = [Along {
                        entity: "fedcba9876543210".parse().expect("an ID"),
                        local,
                        parent,
                    }];
                    let turning = Aim {
                        along: &along,
                        ..aim(Tool::Rotate, viewpoint, picked)
                    };
                    for (i, axis) in placed.axes.into_iter().enumerate() {
                        let turn = Quat::from_axis_angle(axis, 0.6);
                        let grabbed = facing(axis, placed.toward) * placed.length;
                        let (from, to) = (at(origin + grabbed), at(origin + turn * grabbed));
                        let mut handles = Handles::default();
                        handles.event(&moved(from), &reading(from), &turning);
                        assert_eq!(
                            handles.event(&left(true), &reading(from), &turning),
                            Reply::Take,
                            "{parent:?}, {scale}, {i}"
                        );
                        handles.event(&moved(to), &reading(to), &turning);
                        let sets = handles.sets();
                        assert_eq!(sets.len(), 2, "{sets:?}");
                        let expected = Mat3::from_quat(turn) * frame;
                        let tolerance = 1e-3 * expected.x_axis.length();
                        for (entity, field) in sets {
                            let Field::Rotation(dragged) = field else {
                                panic!("{field:?}");
                            };
                            let now = drawn(&parent, dragged, scale);
                            assert!(
                                now.abs_diff_eq(expected, tolerance),
                                "{parent:?}, {scale}, {i}, {entity:?}: {now}, not {expected}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// In the world's space, a ring's drag turns an entity about the ring's world axis by the angle
    /// the cursor goes round it.
    ///
    /// The outer ring turns it about the view's axis. The entity's world rotation becomes the turn
    /// times its own. This holds under a parent turned, mirrored or both, for an entity turned or
    /// not, in either projection.
    #[test]
    fn in_the_worlds_space_the_rings_turn_it_about_the_worlds_axes() {
        let turned_parent = carrying(Transform {
            translation: DVec3::new(1.0, 2.0, 0.5),
            rotation: Quat::from_rotation_z(0.6) * Quat::from_rotation_x(0.3),
            scale: Vec3::splat(2.0),
        });
        for perspective in [false, true] {
            for parent in flipping().into_iter().chain([turned_parent]) {
                for rotation in [Quat::IDENTITY, turned().rotation] {
                    let local = Transform {
                        rotation,
                        ..Transform::IDENTITY
                    };
                    let origin = parent.matrix.transform_point3(local.translation);
                    let viewpoint = camera(origin.as_vec3(), [0.5, -0.9, 0.0], 40.0, perspective);
                    let sight = sight(viewpoint);
                    let origin = (origin - sight.eye).as_vec3();
                    let aim = Aim {
                        space: Space::World,
                        ..aim(Tool::Rotate, viewpoint, picked(local, parent))
                    };
                    let placed = place(&sight, Space::World, &parent, &local).expect("in view");
                    assert_eq!(placed.axes, [Vec3::X, Vec3::Y, Vec3::Z]);
                    let (center, length, toward) = (placed.center, placed.length, placed.toward);
                    let at = |point: Vec3| sight.project(point).expect("in view");
                    let before = drawn(&parent, rotation);
                    let turns = |from: Vec2, to: Vec2, expected: Mat3| {
                        let replies = drag(&mut Handles::default(), &aim, from, &[to], false);
                        let Field::Rotation(dragged) = set(&replies) else {
                            panic!("{replies:?}");
                        };
                        let now = drawn(&parent, dragged);
                        let tolerance = 1e-3 * expected.x_axis.length();
                        assert!(
                            now.abs_diff_eq(expected, tolerance),
                            "{parent:?}, {local:?}: {now}, not {expected}"
                        );
                    };
                    for (i, axis) in [Vec3::X, Vec3::Y, Vec3::Z].into_iter().enumerate() {
                        let turn = Quat::from_axis_angle(axis, 0.6);
                        let grabbed = facing(axis, toward) * length;
                        let from = at(origin + grabbed);
                        assert_eq!(
                            placed.hit(&sight, Tool::Rotate, from),
                            Some(Handle::Ring(i)),
                            "{parent:?}, {local:?}"
                        );
                        let to = at(origin + turn * grabbed);
                        turns(from, to, Mat3::from_quat(turn) * before);
                    }
                    let radius = sight.pixels(OUTER * LENGTH);
                    let way = Vec2::new(libm::sinf(0.5), -libm::cosf(0.5));
                    let from = center - Vec2::new(0.0, radius);
                    let turn = Quat::from_axis_angle(-toward, 0.5);
                    turns(from, center + way * radius, Mat3::from_quat(turn) * before);
                }
            }
        }
    }

    /// Drags two picks, checking the active pick's edit and returning the other pick's fields.
    fn drag_pair(aim: &Aim, from: Vec2, to: Vec2) -> (Field, Vec<Field>) {
        let picked = aim.picked.expect("an active pick");
        let [other] = aim.along else {
            panic!("one other pick");
        };
        let mut handles = Handles::default();
        handles.event(&moved(from), &reading(from), aim);
        assert_eq!(handles.event(&left(true), &reading(from), aim), Reply::Take);
        let reply = handles.event(&moved(to), &reading(to), aim);
        let Reply::Set(entity, own) = reply else {
            panic!("{reply:?}");
        };
        assert_eq!(entity, picked.entity);
        let mut active = None;
        let mut fields = Vec::new();
        for (id, field) in handles.sets() {
            if id == picked.entity {
                assert_eq!(active.replace(field), None, "two edits of the active pick");
            } else {
                assert_eq!(id, other.entity);
                fields.push(field);
            }
        }
        assert_eq!(active, picked.moves.then_some(own));
        (own, fields)
    }

    /// A drag changes the others picked with the active one by the same change, about each one's
    /// own origin.
    ///
    /// Each other entity is under its own parent.
    ///
    /// - Move changes them by the same move in the world.
    /// - Rotate changes them by the same turn about the world's axis, or under Local about each
    ///   one's own axis, like the active one's ring.
    /// - Scale changes them by the same factor along each one's own axis.
    ///
    /// A pick the drag doesn't move, such as one under another picked entity, sets nothing. The
    /// others still do.
    #[test]
    fn a_drag_changes_the_others_picked_by_the_same_change() {
        let parent = carrying(Transform {
            translation: DVec3::new(1.0, 2.0, 0.5),
            rotation: Quat::from_rotation_z(0.6) * Quat::from_rotation_x(0.3),
            scale: Vec3::splat(2.0),
        });
        let theirs = carrying(Transform {
            translation: DVec3::new(-3.0, 0.0, 1.0),
            rotation: Quat::from_rotation_y(1.1),
            scale: Vec3::splat(0.5),
        });
        let other = Along {
            entity: "00000000000000ff".parse().expect("an ID"),
            local: turned(),
            parent: theirs,
        };
        let local = Transform::IDENTITY;
        let origin = parent.matrix.transform_point3(local.translation);
        let viewpoint = camera(origin.as_vec3(), [0.5, -0.9, 0.0], 40.0, false);
        let sight = sight(viewpoint);
        let origin = (origin - sight.eye).as_vec3();
        let at = |point: Vec3| sight.project(point).expect("in view");
        // What the drag from `from` to `to` sets, as the cursor reaches `to`: the active one's
        // field, and the other's.
        let dragged = |tool, space, moves, from, to| {
            let picked = Picked {
                moves,
                ..picked(local, parent)
            };
            let aim = Aim {
                space,
                along: &[other],
                ..aim(tool, viewpoint, picked)
            };
            let (own, fields) = drag_pair(&aim, from, to);
            let [theirs] = fields[..] else {
                panic!("one field on the other pick: {fields:?}");
            };
            (own, theirs)
        };
        let placed = |space| place(&sight, space, &parent, &local).expect("in view");
        // Along the world's X.
        let world = placed(Space::World);
        let grabbed = origin + Vec3::X * world.length * 0.6;
        let (own, set) = dragged(
            Tool::Move,
            Space::World,
            true,
            at(grabbed),
            at(grabbed + Vec3::X),
        );
        let (Field::Translation(mine), Field::Translation(its)) = (own, set) else {
            panic!("{own:?}, {set:?}");
        };
        let moved_by = parent.matrix.transform_point3(mine)
            - parent.matrix.transform_point3(local.translation);
        let its_by = theirs.matrix.transform_point3(its)
            - theirs.matrix.transform_point3(other.local.translation);
        assert!(moved_by.abs_diff_eq(DVec3::X, 1e-3), "{moved_by}");
        assert!(
            its_by.abs_diff_eq(moved_by, 1e-3),
            "{its_by}, not {moved_by}"
        );
        // About the world's Z, and about each one's own Z, by 0.6.
        for space in [Space::World, Space::Local] {
            let shown = placed(space);
            let axis = shown.axes[2];
            let grabbed = facing(axis, shown.toward) * shown.length;
            let turn = Quat::from_axis_angle(axis, 0.6);
            let (from, to) = (at(origin + grabbed), at(origin + turn * grabbed));
            for moves in [true, false] {
                let (_, set) = dragged(Tool::Rotate, space, moves, from, to);
                let Field::Rotation(its) = set else {
                    panic!("{set:?}");
                };
                let expected = match space {
                    Space::World => {
                        Mat3::from_quat(Quat::from_rotation_z(0.6))
                            * drawn(&theirs, other.local.rotation)
                    }
                    Space::Local => {
                        drawn(&theirs, other.local.rotation * Quat::from_rotation_z(0.6))
                    }
                };
                let now = drawn(&theirs, its);
                assert!(
                    now.abs_diff_eq(expected, 1e-3),
                    "{space:?}: {now}, not {expected}"
                );
            }
        }
        // Along each one's own X, twice as long.
        let shown = placed(Space::Local);
        let along = |by: f32| origin + shown.axes[0] * shown.length * by;
        let (own, set) = dragged(
            Tool::Scale,
            Space::Local,
            true,
            at(along(0.95)),
            at(along(1.9)),
        );
        let (Field::Scale(mine), Field::Scale(its)) = (own, set) else {
            panic!("{own:?}, {set:?}");
        };
        assert!(mine.abs_diff_eq(Vec3::new(1.95, 1.0, 1.0), 1e-2), "{mine}");
        let expected = other.local.scale * mine;
        assert!(its.abs_diff_eq(expected, 1e-4), "{its}, not {expected}");
    }

    /// With the group's pivot, a turn or a scale also carries each other picked entity's origin
    /// about the active pick's, as the active one's axes change in the world. Each turns or scales
    /// as with Individual's. A move sets only the same move, as Individual's does.
    #[test]
    fn the_group_turns_and_scales_about_the_active_picks_origin() {
        let parent = carrying(Transform {
            translation: DVec3::new(1.0, 2.0, 0.5),
            rotation: Quat::from_rotation_z(0.6) * Quat::from_rotation_x(0.3),
            scale: Vec3::splat(2.0),
        });
        let theirs = carrying(Transform {
            translation: DVec3::new(-3.0, 0.0, 1.0),
            rotation: Quat::from_rotation_y(1.1),
            scale: Vec3::splat(0.5),
        });
        let other = Along {
            entity: "00000000000000ff".parse().expect("an ID"),
            local: turned(),
            parent: theirs,
        };
        let local = Transform::IDENTITY;
        let pivot = parent.matrix.transform_point3(local.translation);
        let viewpoint = camera(pivot.as_vec3(), [0.5, -0.9, 0.0], 40.0, false);
        let sight = sight(viewpoint);
        let origin = (pivot - sight.eye).as_vec3();
        let at = |point: Vec3| sight.project(point).expect("in view");
        // The active one's field and the other's sets, as a drag from `from` reaches `to`.
        let dragged = |tool, space, from, to| {
            let aim = Aim {
                space,
                pivot: Pivot::Group,
                along: &[other],
                ..aim(tool, viewpoint, picked(local, parent))
            };
            drag_pair(&aim, from, to)
        };
        let before = theirs.matrix.transform_point3(other.local.translation);
        // Where the other's translation `field` puts its origin in the world.
        let carried_to = |field: &Field| match *field {
            Field::Translation(translation) => theirs.matrix.transform_point3(translation),
            _ => panic!("{field:?}"),
        };
        // About the world's Z by 0.6: the other's origin turns about the pivot alike.
        let placed = |space| place(&sight, space, &parent, &local).expect("in view");
        let shown = placed(Space::World);
        let grabbed = facing(shown.axes[2], shown.toward) * shown.length;
        let turn = Quat::from_rotation_z(0.6);
        let (_, sets) = dragged(
            Tool::Rotate,
            Space::World,
            at(origin + grabbed),
            at(origin + turn * grabbed),
        );
        assert!(
            matches!(sets[..], [Field::Rotation(_), Field::Translation(_)]),
            "{sets:?}"
        );
        let expected = pivot + turn.as_dquat() * (before - pivot);
        let now = carried_to(&sets[1]);
        assert!(now.abs_diff_eq(expected, 1e-2), "{now}, not {expected}");
        // Along the active one's X, about twice as long: the other's origin goes as far again
        // from the pivot along that axis.
        let shown = placed(Space::Local);
        let along = |by: f32| origin + shown.axes[0] * shown.length * by;
        let (own, sets) = dragged(Tool::Scale, Space::Local, at(along(0.95)), at(along(1.9)));
        let Field::Scale(mine) = own else {
            panic!("{own:?}");
        };
        assert!(
            matches!(sets[..], [Field::Scale(_), Field::Translation(_)]),
            "{sets:?}"
        );
        let axes = parent.matrix.matrix3;
        let by = axes * DMat3::from_diagonal(mine.as_dvec3()) * axes.inverse();
        let expected = pivot + by * (before - pivot);
        let now = carried_to(&sets[1]);
        assert!(now.abs_diff_eq(expected, 1e-6), "{now}, not {expected}");
        // A move is the same move for every pick.
        let shown = placed(Space::World);
        let grabbed = origin + Vec3::X * shown.length * 0.6;
        let (_, sets) = dragged(Tool::Move, Space::World, at(grabbed), at(grabbed + Vec3::X));
        assert_eq!(sets.len(), 1, "{sets:?}");
        let moved_by = carried_to(&sets[0]) - before;
        assert!(moved_by.abs_diff_eq(DVec3::X, 1e-3), "{moved_by}");
    }

    /// Scale shows and drags the entity's own axes in the world's space too.
    ///
    /// Scaling a turned entity along the world's axes would shear it. Move's and Rotate's handles
    /// go along the world's axes.
    #[test]
    fn in_the_worlds_space_scale_keeps_the_entitys_own_axes() {
        let parent = carrying(Transform {
            rotation: Quat::from_rotation_z(0.6) * Quat::from_rotation_x(0.3),
            ..Transform::IDENTITY
        });
        let local = turned();
        let origin = parent.matrix.transform_point3(local.translation);
        let viewpoint = aside(origin.as_vec3(), false);
        let sight = sight(viewpoint);
        let picked = picked(local, parent);
        let own = place(&sight, Space::Local, &parent, &local).expect("in view");
        assert_ne!(own.axes, [Vec3::X, Vec3::Y, Vec3::Z]);
        let handles = Handles::default();
        let space = Space::World;
        let scaling = handles.placed(&sight, Tool::Scale, space, &picked);
        assert_eq!(scaling.expect("in view").axes, own.axes);
        for tool in [Tool::Move, Tool::Rotate] {
            let placed = handles
                .placed(&sight, tool, space, &picked)
                .expect("in view");
            assert_eq!(placed.axes, [Vec3::X, Vec3::Y, Vec3::Z], "{tool:?}");
        }
        // From axis Y's end, a handles' length further along it, which doubles it.
        let at = |point: Vec3| sight.project(point).expect("in view");
        let axis = own.axes[1];
        let end = own.origin + axis * own.length;
        let to = at(end + axis * own.length);
        let aim = Aim {
            space,
            ..aim(Tool::Scale, viewpoint, picked)
        };
        let replies = drag(&mut Handles::default(), &aim, at(end), &[to], false);
        let Field::Scale(scaled) = set(&replies) else {
            panic!("{replies:?}");
        };
        let expected = Vec3::new(local.scale.x, 2.0 * local.scale.y, local.scale.z);
        assert!(
            scaled.abs_diff_eq(expected, 1e-4),
            "{scaled}, not {expected}"
        );
    }

    /// Each color `shape` paints with, filling or stroking.
    fn colors(shape: &Shape, found: &mut Vec<Color32>) {
        match shape {
            Shape::Vec(shapes) => {
                for shape in shapes {
                    colors(shape, found);
                }
            }
            Shape::LineSegment { stroke, .. } => found.push(stroke.color),
            Shape::Circle(circle) => found.extend([circle.fill, circle.stroke.color]),
            Shape::Rect(rect) => found.push(rect.fill),
            Shape::Path(path) => {
                found.push(path.fill);
                if let egui::epaint::ColorMode::Solid(color) = path.stroke.color {
                    found.push(color);
                }
            }
            _ => {}
        }
    }

    /// Each tool's handles paint with the one under the cursor lit, and none lit without a cursor.
    ///
    /// They paint at 1.5 egui pixels a point, like the window's do.
    #[test]
    fn the_handles_paint_the_one_under_the_cursor_lit() {
        let sight = sight(aside(Vec3::ZERO, true));
        let picked = picked(turned(), GlobalTransform::IDENTITY);
        let placed = place(
            &sight,
            Space::Local,
            &GlobalTransform::IDENTITY,
            &picked.local,
        )
        .expect("in view");
        let outer = placed.center - Vec2::new(0.0, sight.pixels(OUTER * LENGTH));
        let ctx = egui::Context::default();
        for (tool, under) in [
            (Tool::Move, placed.center),
            (Tool::Rotate, outer),
            (Tool::Scale, placed.center),
        ] {
            for hover in [Some(under), None] {
                let screen = egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(700.0, 500.0));
                let input = egui::RawInput {
                    screen_rect: Some(screen),
                    ..egui::RawInput::default()
                };
                let handles = Handles::default();
                let mut output = ctx.run_ui(input, |ui| {
                    let painter = ui.ctx().layer_painter(egui::LayerId::background());
                    let shown = (tool, Space::Local);
                    handles.paint(&painter, 1.5, &sight, shown, Some(&picked), hover);
                });
                output.textures_delta.clear();
                let mut found = Vec::new();
                for clipped in &output.shapes {
                    colors(&clipped.shape, &mut found);
                }
                assert!(found.len() > 3, "{tool:?}: {found:?}");
                assert_eq!(found.contains(&LIT), hover.is_some(), "{tool:?}, {hover:?}");
            }
        }
    }

    /// A drag ends as the Inspector undoes or redoes, the pick changes or dies, or the world is
    /// another. A drag's value shows, for its pick, until the Inspector's tick has made it.
    #[test]
    fn a_drag_ends_with_the_pick_the_world_or_a_step() {
        let viewpoint = aside(Vec3::ZERO, false);
        let sight = sight(viewpoint);
        let local = turned();
        let picked = picked(local, GlobalTransform::IDENTITY);
        let aim = aim(Tool::Move, viewpoint, picked);
        let placed =
            place(&sight, Space::Local, &GlobalTransform::IDENTITY, &local).expect("in view");
        let from = sight.project(placed.origin + placed.axes[0] * placed.length * 0.7);
        let from = from.expect("in view");
        let to = from + Vec2::new(30.0, 0.0);
        let start = |handles: &mut Handles| {
            handles.event(&moved(from), &reading(from), &aim);
            assert_eq!(
                handles.event(&left(true), &reading(from), &aim),
                Reply::Take
            );
            let set = handles.event(&moved(to), &reading(to), &aim);
            assert!(matches!(set, Reply::Set(..)), "{set:?}");
        };
        let other = Picked {
            entity: "fedcba9876543210".parse().expect("an ID"),
            ..picked
        };
        let stepped = Picked {
            stepped: 1,
            ..picked
        };
        let restored = Picked {
            serial: 2,
            ..picked
        };
        for ending in [Some(stepped), Some(other), Some(restored), None] {
            let mut handles = Handles::default();
            start(&mut handles);
            assert!(!handles.hold(Some(&picked)) && handles.dragging());
            assert!(handles.hold(ending.as_ref()), "{ending:?}");
            assert!(!handles.dragging());
            assert_eq!(
                handles.shown(&picked).translation,
                local.translation,
                "{ending:?}"
            );
        }
        // Let go, the drag shows what it set while that set waits for a tick, and then the world's.
        let mut handles = Handles::default();
        start(&mut handles);
        let dragged = handles.shown(&picked);
        assert_ne!(dragged.translation, local.translation);
        assert_eq!(handles.event(&left(false), &reading(to), &aim), Reply::Seal);
        let waiting = Picked {
            waiting: true,
            ..picked
        };
        assert!(!handles.hold(Some(&waiting)));
        assert_eq!(handles.shown(&waiting), dragged);
        handles.hold(Some(&picked));
        assert_eq!(handles.shown(&waiting), local);
    }

    /// While the camera eases, such as after Home, a press on a handle grabs nothing but is taken
    /// anyway.
    ///
    /// It grabs nothing because the view turns under it. A press off the handles still asks for a
    /// pick.
    #[test]
    fn a_press_while_the_camera_eases_grabs_nothing() {
        let viewpoint = aside(Vec3::ZERO, false);
        let sight = sight(viewpoint);
        let local = turned();
        let aim = Aim {
            easing: true,
            ..aim(
                Tool::Move,
                viewpoint,
                picked(local, GlobalTransform::IDENTITY),
            )
        };
        let placed =
            place(&sight, Space::Local, &GlobalTransform::IDENTITY, &local).expect("in view");
        let on = sight.project(placed.origin + placed.axes[0] * placed.length * 0.7);
        let mut handles = Handles::default();
        for (at, reply) in [
            (on.expect("in view"), Reply::Take),
            (Vec2::new(110.0, 60.0), Reply::Pick([110.0, 60.0])),
        ] {
            handles.event(&moved(at), &reading(at), &aim);
            assert_eq!(handles.event(&left(true), &reading(at), &aim), reply);
            assert!(!handles.dragging());
            handles.event(&left(false), &reading(at), &aim);
        }
    }

    /// With Pixel, a press over the view asks for a reading of its pixel.
    ///
    /// That holds even where a handle would be, because Pixel shows none. It doesn't hold with Alt
    /// held, which orbits.
    #[test]
    fn a_press_with_pixel_asks_for_a_reading_of_its_pixel() {
        let viewpoint = aside(Vec3::ZERO, false);
        let sight = sight(viewpoint);
        let local = turned();
        let aim = aim(
            Tool::Pixel,
            viewpoint,
            picked(local, GlobalTransform::IDENTITY),
        );
        let placed =
            place(&sight, Space::Local, &GlobalTransform::IDENTITY, &local).expect("in view");
        let on = sight.project(placed.origin + placed.axes[0] * placed.length * 0.7);
        let on = on.expect("in view");
        let mut handles = Handles::default();
        for at in [on, Vec2::new(110.0, 60.0)] {
            handles.event(&moved(at), &reading(at), &aim);
            let reply = handles.event(&left(true), &reading(at), &aim);
            assert_eq!(reply, Reply::Pixel([f64::from(at.x), f64::from(at.y)]));
            assert!(!handles.dragging());
            handles.event(&left(false), &reading(at), &aim);
        }
        let at = Vec2::new(110.0, 60.0);
        let alt = Reading {
            screen: Screen {
                alt: true,
                ..reading(at).screen
            },
            ..reading(at)
        };
        assert_eq!(handles.event(&left(true), &alt, &aim), Reply::Pass);
    }
}
