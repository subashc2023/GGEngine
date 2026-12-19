//! The tools of the editor's view: its camera, the toolbar, the handles, picks, and what's under
//! the cursor.
//!
//! The handles pick and edit through the Inspector's link. The layer gives the tools what depends
//! on the world: what's picked, the picks' answers, and the name of what's under the cursor.

use std::ops::ControlFlow;

use gg_engine::egui::{self, Align2, CursorIcon};
use gg_engine::grid;
use gg_engine::inspector::InspectorLink;
use gg_engine::math::{DVec3, Vec2, Vec3, Vec4};
use gg_engine::{Context, DevUi, Event, Input, Key, Viewpoint, Viewport};

use crate::camera::{Move, OrbitCamera, Screen, Side, Tool};
use crate::handles::{Aim, Along, Handles, Picked, Reading, Reply, Sight};
use crate::overlay::{self, Toolbar};
use crate::paint::{self, Paint, Painted, Target};
use crate::shortcuts::{Does, SHORTCUTS, Shortcut};

/// The outline round what's picked, in linear RGBA: orange, like other editors outline a selection.
pub const OUTLINE: Vec4 = Vec4::new(1.0, 0.35, 0.02, 1.0);

/// The width of the outline's solid band, in points. Its glow reaches as far again. The width is
/// enough to read over a busy scene.
pub const OUTLINE_WIDTH: f32 = 3.0;

/// The view's tools.
/// A pick's ticket is a `T`, and what a pick finds is an `F`, because the layer asks for picks and
/// reads their answers.
pub struct ViewTools<T, F> {
    pub camera: OrbitCamera,
    pub toolbar: Toolbar,
    pub handles: Handles,
    pub paint: Paint,
    /// Says what's picked, and takes the handles' edits.
    pub link: InspectorLink,
    /// The view's viewpoint while the view is the editor's camera. The handles are hit against it.
    pub shown: Option<Viewpoint>,
    /// Where the last press off the handles asked to pick, in the main window's pixels, and whether
    /// Ctrl (Cmd on macOS) or Shift was held.
    ///
    /// It's set until the layer asks for the pick and keeps the ticket in `asked`. Ctrl or Shift
    /// toggles what the pick finds in what's picked, instead of picking only that.
    pub picking: Option<([f64; 2], bool)>,
    /// Where the last Pixel press asked to read, in the main window's pixels, until the layer
    /// asks.
    pub pixel_reading: Option<[f64; 2]>,
    /// The latest pick's ticket, until its answer comes back for the Inspector to pick
    /// ([`answer`]).
    ///
    /// `toggles` says whether the pick toggles. A later press's ticket replaces it. A grab of a
    /// handle drops it, so it picks nothing under the drag.
    pub asked: Option<T>,
    pub toggles: bool,
    /// What's under the cursor, from picks asked there while the cursor is over the view. It's
    /// named at the view's bottom left.
    pub hover: Hover<T, F>,
    /// Whether the view has the keys, as the last frame's UI left them
    /// ([`DevUi::view_focused`](gg_engine::DevUi::view_focused)). The view has them from the start.
    ///
    /// Keys reach the view's tools while the cursor is over the view too. Delete deletes only while
    /// the view has the keys, because the Entities panel's Delete may act on the same press.
    pub keys: bool,
}

impl<T, F> ViewTools<T, F> {
    /// The tools, with `toolbar`, picking and editing through `link`.
    pub fn new(link: InspectorLink, toolbar: Toolbar) -> Self {
        Self {
            camera: OrbitCamera::new(),
            toolbar,
            handles: Handles::default(),
            paint: Paint::default(),
            link,
            shown: None,
            picking: None,
            pixel_reading: None,
            asked: None,
            toggles: false,
            hover: Hover::default(),
            keys: true,
        }
    }

    /// Keeps the camera's pivot on the grid's plane ([`OrbitCamera::settle`]).
    pub fn settle(&mut self) {
        let plane = grid::shown(&self.camera.viewpoint(), self.toolbar.plane);
        self.camera.settle(plane.normal());
    }

    /// Does what `event` does, with `reading`, trying the takers below in this order.
    ///
    /// `picked` is the active pick, and `along` the other picks a drag moves. Returns `Break` for
    /// what the Paint tool, the handles, F or the camera took.
    ///
    /// 0. The Paint tool, while it's chosen ([`Paint::event`]). Its sets go through the link, and a
    ///    stroke's edit seals as the stroke ends. A press off the picked map asks for a pick.
    /// 1. The handles ([`Handles::event`](crate::handles::Handles::event)). Their sets go through
    ///    the link. A drag's edit seals when the drag ends, or when the pick, the world or the
    ///    Inspector's steps change. A press off the handles asks for a pick. Ctrl (Cmd on macOS)
    ///    or Shift makes the pick toggle in what's picked.
    /// 2. The tool keys ([`choose_tool`](Self::choose_tool)).
    /// 3. F, which frames what's picked ([`frame`](Self::frame)).
    /// 4. Delete or Backspace, which deletes what's picked through the link, while the view has
    ///    the keys. Backspace is a Mac keyboard's delete key.
    /// 5. The camera. The view goes back to the camera when it takes a press, the wheel or Home.
    pub fn take(
        &mut self,
        event: &Event<'_>,
        reading: &Reading,
        picked: Option<Picked>,
        along: &[Along],
    ) -> ControlFlow<()> {
        if self.handles.hold(picked.as_ref()) {
            self.link.seal();
        }
        if self.paint.hold(picked.as_ref()) {
            self.link.seal();
        }
        if self.toolbar.tool == Tool::Paint {
            let target = self.target(picked.as_ref());
            let sight = (self.shown.zip(reading.screen.view))
                .and_then(|(seen, view)| Sight::new(seen, view, reading.screen.scale));
            let camera = self.camera.moving().is_some();
            match (self.paint).event(event, reading, target.as_ref(), sight.as_ref(), camera) {
                Painted::Pass => {}
                Painted::Take => {
                    self.asked = None;
                    return ControlFlow::Break(());
                }
                // The camera still sees the event, such as the cursor's move.
                Painted::Set(entity, rows) => {
                    self.asked = None;
                    let rows = paint::rows_value(rows);
                    self.link.set(entity, "TileMap", "tiles", rows);
                }
                Painted::Seal => self.link.seal(),
                Painted::Pick(at) => {
                    self.picking = Some((at, reading.command || reading.shift));
                    return ControlFlow::Break(());
                }
            }
        }
        let aim = Aim {
            tool: self.toolbar.tool,
            space: self.toolbar.space,
            pivot: self.toolbar.pivot,
            viewpoint: self.shown,
            picked,
            along,
            camera: self.camera.moving().is_some(),
            easing: self.camera.eases(),
        };
        match self.handles.event(event, reading, &aim) {
            // The drag drops a pick asked for before it. That pick's answer would pick something
            // else under the drag.
            Reply::Take => {
                self.asked = None;
                return ControlFlow::Break(());
            }
            Reply::Set(..) => {
                for (entity, field) in self.handles.sets() {
                    self.link
                        .set(entity, "Transform", field.path(), field.value());
                }
            }
            Reply::Seal => self.link.seal(),
            // Kept for the layer to ask, because the layer asks for picks.
            Reply::Pick(at) => self.picking = Some((at, reading.command || reading.shift)),
            // Kept like a pick's spot, and the camera doesn't take the press.
            Reply::Pixel(at) => {
                self.pixel_reading = Some(at);
                return ControlFlow::Break(());
            }
            Reply::Pass => {}
        }
        self.choose_tool(event, reading.command);
        if let Some(picked) = picked.filter(|_| frames(event, reading.command))
            && !self.handles.dragging()
        {
            self.frame(&picked);
            return ControlFlow::Break(());
        }
        if self.keys && deletes(event, reading.command) && !self.handles.dragging() {
            self.link.delete();
            return ControlFlow::Break(());
        }
        let handled = self.camera.event(event, reading.screen, self.toolbar.tool);
        // What the editor's camera takes moves it from where it was, so the view goes back to it.
        if handled.is_break() {
            self.toolbar.set_world_camera(false);
        }
        handled
    }

    /// Has Q, W, E, R or B pick Select, Move, Rotate, Scale or Paint, and X flip Move's and Rotate's
    /// space
    /// ([`SHORTCUTS`]).
    ///
    /// Only a press counts, not a repeat. The keys do nothing:
    ///
    /// - With `command` held (Ctrl, or Cmd on macOS), because that's a shortcut's.
    /// - Through the game's camera, which shows no handles.
    /// - While the editor's camera flies, because its keys steer it.
    /// - During a drag of the handles, or a stroke of Paint.
    pub fn choose_tool(&mut self, event: &Event<'_>, command: bool) {
        let Event::Key {
            key,
            pressed: true,
            repeat: false,
        } = *event
        else {
            return;
        };
        let busy = self.toolbar.world_camera()
            || self.camera.flies()
            || self.handles.dragging()
            || self.paint.painting();
        if command || busy {
            return;
        }
        let view = SHORTCUTS
            .iter()
            .find(|shortcut| shortcut.key == key && !shortcut.command);
        match view.map(|shortcut| shortcut.does) {
            Some(Does::Tool(tool)) => self.toolbar.tool = tool,
            Some(Does::FlipSpace) => self.toolbar.space = self.toolbar.space.flipped(),
            _ => {}
        }
    }

    /// Eases the editor's camera to what's picked, and the view goes back to the editor's camera.
    ///
    /// F and the Entities panel ask for this. `picked` is the active pick. It frames
    /// ([`OrbitCamera::frame_sphere`]) a sphere round the spheres each picked entity and its
    /// descendants draw, and round the origins of those that draw nothing, as the game last read
    /// them. Where that sphere is a point, as for one entity that draws nothing, it frames the
    /// point ([`OrbitCamera::frame`]). It frames only the active pick until the others' reads come
    /// ([`InspectorLink::along`]).
    pub fn frame(&mut self, picked: &Picked) {
        let placed =
            (self.link.along()).unwrap_or_else(|| self.link.placed().into_iter().collect());
        let origin = |local: &gg_engine::Transform, parent: &gg_engine::ecs::GlobalTransform| {
            (parent.matrix).transform_point3(local.translation)
        };
        let spheres = placed
            .iter()
            .map(|placed| (placed.bounds).unwrap_or((origin(&placed.local, &placed.space), 0.0)));
        self.frame_bounds(picked, spheres.reduce(enclosing));
    }

    /// Frames `picked` by `bounds`, a sphere's center and radius.
    ///
    /// It frames the sphere where it has a radius. Otherwise it frames the sphere's center, or the
    /// pick's origin without `bounds`, from the camera's distance.
    fn frame_bounds(&mut self, picked: &Picked, bounds: Option<(DVec3, f32)>) {
        let origin = (picked.parent.matrix).transform_point3(picked.local.translation);
        match bounds {
            Some((center, radius)) if radius > 0.0 => self.camera.frame_sphere(center, radius),
            Some((center, _)) => self.camera.frame(center),
            None => self.camera.frame(origin),
        }
        self.toolbar.set_world_camera(false);
    }

    /// Ends a drag of the handles, or a stroke of Paint, and seals its edit.
    ///
    /// A drag ends when the pick changes or dies, the world is another, the Inspector undoes or
    /// redoes, or the view goes to the game's camera.
    pub fn hold(&mut self, picked: Option<&Picked>) {
        let ended = self.handles.hold(picked) | self.paint.hold(picked);
        let world = self.toolbar.world_camera();
        let left = world && (self.handles.end() | self.paint.end());
        if ended || left {
            self.link.seal();
        }
    }

    /// The tile map `picked` has, as the link last read it, while the Paint tool is chosen.
    ///
    /// The link reads the map only while something asks for it, so the Paint tool's first frames
    /// find none.
    pub fn target(&self, picked: Option<&Picked>) -> Option<Target> {
        if self.toolbar.tool != Tool::Paint {
            return None;
        }
        let value = self.link.component("TileMap")?;
        Target::read(picked?, &value)
    }

    /// Paints the handles over `picked` on the view's own layer, as `sight` sees them, while the
    /// view is the editor's camera.
    ///
    /// It lights the handle a press would grab, except while the camera drags or eases, or with
    /// `alt`, which orbits. With Paint chosen, it paints the picked tile map's grid instead, and
    /// the tile under the cursor. Over them, at the view's bottom left, it paints `name`, what's
    /// under the cursor, while the cursor is over the view.
    pub fn paint(
        &self,
        ui: &DevUi<'_>,
        sight: Option<Sight>,
        alt: bool,
        picked: Option<&Picked>,
        name: Option<String>,
    ) {
        let Some(view) = ui.view() else {
            return;
        };
        if let Some(sight) = sight {
            let egui = ui.egui();
            let ppp = egui.pixels_per_point();
            let painter = egui.layer_painter(view.layer_id).with_clip_rect(view.rect);
            let camera = &self.camera;
            let hover = view.hover_pos().filter(|_| view.hovered());
            let hover = hover.filter(|_| camera.moving().is_none() && !camera.eases() && !alt);
            let hover = hover.map(|at| Vec2::new(at.x, at.y) * ppp);
            let shown = (self.toolbar.tool, self.toolbar.space);
            match self.target(picked) {
                Some(target) => {
                    let hovered = view.hovered() && camera.moving().is_none();
                    (self.paint).paint_grid(&painter, ppp, &sight, &target, hovered);
                }
                None => self
                    .handles
                    .paint(&painter, ppp, &sight, shown, picked, hover),
            }
        }
        if let Some(name) = name.filter(|_| view.hovered()) {
            overlay::name_hovered(ui.egui(), &view, name);
        }
    }

    /// Shows the toolbar, and the gizmo while the view is the editor's camera.
    ///
    /// The gizmo names the side the camera looks squarely from ([`grid::square`]). With Paint
    /// chosen, the palette shows at the view's bottom right, for `picked`'s tile map. `view` is the
    /// view's place in the main window. Then the cursor over the view shows what the left button
    /// does. During a drag, the cursor shows what the drag does, wherever the cursor is.
    pub fn overlay(&mut self, ui: &mut DevUi<'_>, view: Option<Viewport>, picked: Option<&Picked>) {
        if self.toolbar.tool == Tool::Paint && !self.toolbar.world_camera() {
            let target = self.target(picked);
            let paint = &mut self.paint;
            let at = egui::Vec2::new(-8.0, -8.0);
            ui.over_view("palette", Align2::RIGHT_BOTTOM, at, |ui| {
                overlay::panel(ui.visuals()).show(ui, |ui| paint.palette(ui, target.as_ref()));
            });
        }
        let Self {
            camera, toolbar, ..
        } = self;
        let offset =
            (ui.view()).map_or(egui::Vec2::ZERO, |view| toolbar.place(ui.egui(), view.rect));
        ui.over_view("toolbar", Align2::LEFT_TOP, offset, |ui| {
            toolbar.show(ui, camera);
        });
        if !toolbar.world_camera() {
            let seen = camera.viewpoint();
            let square = view.is_some_and(|view| grid::square(&seen, view));
            let aligned = square
                .then(|| Side::facing(seen.rotation * Vec3::NEG_Z))
                .flatten();
            ui.over_view("gizmo", Align2::RIGHT_TOP, egui::Vec2::ZERO, |ui| {
                overlay::gizmo(ui, camera, aligned);
            });
        }
        let hovered = ui.view().is_some_and(|view| view.hovered());
        let icon = match camera.moving() {
            Some(Move::Pan) => Some(CursorIcon::Move),
            Some(Move::Orbit) => Some(CursorIcon::Grabbing),
            Some(Move::Look) => Some(CursorIcon::Crosshair),
            Some(Move::Dolly) => Some(CursorIcon::ZoomIn),
            None if hovered => match toolbar.tool {
                Tool::Select | Tool::Move | Tool::Rotate | Tool::Scale => None,
                Tool::Pixel | Tool::Paint => Some(CursorIcon::Crosshair),
                Tool::Pan => Some(CursorIcon::Move),
                Tool::Orbit => Some(CursorIcon::Grab),
            },
            None => None,
        };
        if let Some(icon) = icon {
            ui.egui().set_cursor_icon(icon);
        }
    }
}

/// What the editor reads of the window with an event, with the game's view at `view` in the main
/// window's pixels.
///
/// It reads the scale, Alt, the command key, Shift and the cursor. The command key is the one
/// egui's shortcuts take: Ctrl, or Cmd on macOS.
pub fn reading(cx: &Context, view: Option<Viewport>) -> Reading {
    let input = cx.input();
    let command = if cfg!(target_os = "macos") {
        [Key::SuperLeft, Key::SuperRight]
    } else {
        [Key::ControlLeft, Key::ControlRight]
    };
    let down = |keys: [Key; 2]| keys.into_iter().any(|key| input.key_down(key));
    Reading {
        screen: Screen {
            view,
            scale: cx.scale() as f32,
            alt: alt_down(input),
        },
        command: down(command),
        shift: down([Key::ShiftLeft, Key::ShiftRight]),
        cursor: input.cursor(),
    }
}

/// The smallest sphere round spheres `a` and `b`, each a center and a radius.
/// Where the larger of them holds the other, it's the larger.
fn enclosing(a: (DVec3, f32), b: (DVec3, f32)) -> (DVec3, f32) {
    let ((a, r), (b, s)) = (a, b);
    let (r, s) = (f64::from(r), f64::from(s));
    let apart = a.distance(b);
    if apart + s <= r {
        return (a, r as f32);
    }
    if apart + r <= s {
        return (b, s as f32);
    }
    let radius = (apart + r + s) / 2.0;
    (a + (b - a) * ((radius - r) / apart), radius as f32)
}

/// Whether `event` is a press of F ([`SHORTCUTS`]), not a repeat, without `command`.
/// A press with `command` is a shortcut's. Other editors frame a selection with F too.
fn frames(event: &Event<'_>, command: bool) -> bool {
    let Event::Key {
        key,
        pressed: true,
        repeat: false,
    } = *event
    else {
        return false;
    };
    let frame = |shortcut: &Shortcut| shortcut.does == Does::Frame && shortcut.key == key;
    SHORTCUTS.iter().any(frame) && !command
}

/// Whether `event` is a press of Delete or Backspace, not a repeat, without `command`.
///
/// A Mac keyboard's delete key is Backspace, and its Delete is fn+delete.
fn deletes(event: &Event<'_>, command: bool) -> bool {
    let delete = matches!(
        *event,
        Event::Key {
            key: Key::Delete | Key::Backspace,
            pressed: true,
            repeat: false,
        }
    );
    delete && !command
}

/// Whether `input` has Alt held, by either of its keys.
pub fn alt_down(input: &Input) -> bool {
    input.key_down(Key::AltLeft) || input.key_down(Key::AltRight)
}

/// What the picks' `answers` have the Inspector pick.
///
/// Each answer is a ticket and what the view showed there. `asked` is the latest pick. Once it has
/// its answer, it's forgotten, and what it found is picked. If it found nothing, the Inspector
/// unpicks, as for an entity no longer alive. Returns `None` while the pick waits. Answers to picks
/// a later press superseded pick nothing.
pub fn answer<T: Copy + PartialEq, F: Clone>(
    asked: &mut Option<T>,
    answers: &[(T, Option<F>)],
) -> Option<Option<F>> {
    let ticket = (*asked)?;
    let (_, found) = answers.iter().find(|(answered, _)| *answered == ticket)?;
    *asked = None;
    Some(found.clone())
}

/// What's under the cursor, from the answers to picks asked there while the cursor is over the
/// view.
///
/// A pick's ticket is a `T`, and what it finds is an `F`. The view's bottom left names what the
/// latest answer found, a few frames behind the cursor.
pub struct Hover<T, F> {
    /// The ticket of the first pick asked since the cursor last came over the view, while the
    /// cursor is over it. Picks asked before this one found what was under the cursor before it
    /// left.
    since: Option<T>,
    /// The latest answer to a pick asked since then: its ticket, and what it found under the
    /// cursor, if anything.
    ///
    /// Answers can come back out of the order their picks were asked in. A pick outside the view is
    /// answered sooner, so its answer can come before that of a pick inside the view asked earlier.
    latest: Option<(T, Option<F>)>,
}

impl<T, F> Default for Hover<T, F> {
    fn default() -> Self {
        Self {
            since: None,
            latest: None,
        }
    }
}

impl<T: Copy + Ord, F: Clone> Hover<T, F> {
    /// Takes the `answers` that came back with the frame, with the cursor `over` the view or not.
    ///
    /// While the cursor is over the view, an answer becomes the latest if its pick was asked since
    /// the cursor came over and is later than the latest. A press's answer counts too, because a
    /// press off the handles also asks at the cursor. While the cursor is off the view, the picks
    /// and their answers are forgotten.
    pub fn see(&mut self, over: bool, answers: &[(T, Option<F>)]) {
        let Some(since) = self.since.filter(|_| over) else {
            *self = Self::default();
            return;
        };
        for (pick, found) in answers {
            let later = (self.latest.as_ref()).is_none_or(|(latest, _)| pick > latest);
            if *pick >= since && later {
                self.latest = Some((*pick, found.clone()));
            }
        }
    }

    /// Keeps the ticket of a pick asked at the cursor over the view, if any, for [`see`](Self::see)
    /// to take its answer and those after.
    pub fn ask(&mut self, asked: Option<T>) {
        self.since = self.since.or(asked);
    }

    /// What's under the cursor, as the latest answer found.
    pub fn under(&self) -> Option<F> {
        self.latest.as_ref().and_then(|(_, found)| found.clone())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use std::f32::consts::FRAC_PI_4;

    use gg_engine::ecs::GlobalTransform;
    use gg_engine::math::{DAffine3, Quat};
    use gg_engine::reflect::Value;
    use gg_engine::{EntityId, Inspector, MouseButton, Pick, Projection, Scroll, Transform};

    use super::*;
    use crate::camera::Space;
    use crate::tests::reading;

    /// The view's tools as a test has them, with the engine's picks.
    type Tools = ViewTools<Pick, EntityId>;

    /// The tools, linked to an Inspector of their own, with the toolbar as it starts.
    fn fresh() -> Tools {
        ViewTools::new(Inspector::default().link(), Toolbar::default())
    }

    /// A pixel on Move's X arrow, for an entity at the origin, as the editor's camera starts.
    /// It's 105 of the arrow's 150 pixels, 70 points, right of the middle.
    const ON_X: [f64; 2] = [605.0, 350.0];

    /// An entity at the origin, unturned, at its own size, as the Inspector has picked it.
    fn at_the_origin() -> Option<Picked> {
        Some(Picked {
            entity: "0123456789abcdef".parse().expect("an ID"),
            serial: 1,
            local: Transform::IDENTITY,
            parent: GlobalTransform::IDENTITY,
            stepped: 0,
            waiting: false,
            moves: true,
        })
    }

    /// What `tools` do with the cursor moved to `at`, then `button` pressed or let go there, with
    /// `picked` picked.
    fn press_at(
        tools: &mut Tools,
        picked: Option<Picked>,
        at: [f64; 2],
        button: MouseButton,
        pressed: bool,
    ) -> ControlFlow<()> {
        let moved = Event::CursorMoved { x: at[0], y: at[1] };
        let _ = tools.take(&moved, &reading(at), picked, &[]);
        let event = Event::MouseButton { button, pressed };
        tools.take(&event, &reading(at), picked, &[])
    }

    /// Tools dragging Move's X arrow of `at_the_origin`, through the editor's camera as it starts.
    fn dragging() -> Tools {
        let mut tools = fresh();
        tools.toolbar.tool = Tool::Move;
        tools.shown = Some(tools.camera.viewpoint());
        let pressed = press_at(&mut tools, at_the_origin(), ON_X, MouseButton::Left, true);
        assert_eq!(pressed, ControlFlow::Break(()));
        assert!(tools.handles.dragging());
        tools
    }

    /// A drag of a handle sets one field of the pick through the link, and seals the edit when it
    /// ends. Only the latest value between the Inspector's passes is set. The camera sees the
    /// moves.
    #[test]
    fn a_drag_of_a_handle_sets_one_field_of_the_pick_and_seals() {
        let mut tools = dragging();
        let picked = at_the_origin();
        for x in [620.0, 650.0, 680.0] {
            let moved = Event::CursorMoved { x, y: 360.0 };
            let handled = tools.take(&moved, &reading([x, 360.0]), picked, &[]);
            assert_eq!(handled, ControlFlow::Continue(()));
        }
        let at = [680.0, 360.0];
        let _ = press_at(&mut tools, picked, at, MouseButton::Left, false);
        assert!(!tools.handles.dragging());
        let pending = tools.link.pending();
        let [Some((id, component, path, Value::DVec3(moved))), None] = &pending[..] else {
            panic!("a set and a seal: {pending:?}");
        };
        let entity = picked.expect("picked").entity;
        let field = (*id, component.as_str(), path.as_str());
        assert_eq!(field, (entity, "Transform", "translation"));
        // 75 pixels right, at 60 a unit.
        assert!(
            moved.abs_diff_eq(DVec3::new(1.25, 0.0, 0.0), 1e-4),
            "{moved}"
        );
        assert_eq!(tools.picking, None, "it picked nothing");
    }

    /// During a drag of the handles, the tools take the other buttons' presses, the wheel and Home
    /// from the camera. While the camera drags, a press on a handle grabs nothing and asks for no
    /// pick.
    #[test]
    fn the_handles_and_the_camera_keep_out_of_each_others_drags() {
        let mut tools = dragging();
        let picked = at_the_origin();
        // Away from where it starts, which Home would ease it back to.
        tools.camera.orbit(Vec2::new(40.0, 20.0));
        let seen = tools.camera.viewpoint();
        let press = |button| Event::MouseButton {
            button,
            pressed: true,
        };
        let home = Event::Key {
            key: Key::Home,
            pressed: true,
            repeat: false,
        };
        let wheel = Event::Scroll(Scroll::Lines { x: 0.0, y: 2.0 });
        for event in [
            press(MouseButton::Middle),
            press(MouseButton::Right),
            wheel,
            home,
        ] {
            let handled = tools.take(&event, &reading(ON_X), picked, &[]);
            assert_eq!(handled, ControlFlow::Break(()), "{event:?}");
        }
        tools.camera.update(Duration::from_secs(1));
        assert_eq!(tools.camera.moving(), None);
        assert_eq!(tools.camera.viewpoint(), seen);
        let _ = press_at(&mut tools, picked, ON_X, MouseButton::Left, false);
        let panning = press_at(&mut tools, picked, ON_X, MouseButton::Middle, true);
        assert_eq!(panning, ControlFlow::Break(()));
        assert_eq!(tools.camera.moving(), Some(Move::Pan));
        let left = press_at(&mut tools, picked, ON_X, MouseButton::Left, true);
        assert_eq!(left, ControlFlow::Continue(()));
        assert!(!tools.handles.dragging());
        assert_eq!(tools.picking, None);
    }

    /// F frames the pick at its origin, because it has no sphere, and turns the view to the
    /// editor's camera. F does nothing without a pick, when it repeats, with Ctrl held, or during a
    /// drag of the handles.
    #[test]
    fn f_frames_the_pick_turning_the_view_to_the_editors_camera() {
        let f = |repeat| Event::Key {
            key: Key::KeyF,
            pressed: true,
            repeat,
        };
        let mut placed = at_the_origin().expect("picked");
        placed.local.translation = DVec3::new(2.0, 0.0, 0.0);
        placed.parent.matrix = DAffine3::from_translation(DVec3::new(0.0, 3.0, 0.0));
        let mut tools = fresh();
        let seen = tools.camera.viewpoint();
        let mut ctrl = reading([0.0, 0.0]);
        ctrl.command = true;
        for (event, reading, picked) in [
            (f(false), reading([0.0, 0.0]), None),
            (f(true), reading([0.0, 0.0]), Some(placed)),
            (f(false), ctrl, Some(placed)),
        ] {
            let _ = tools.take(&event, &reading, picked, &[]);
            assert!(!tools.camera.eases(), "{event:?}");
        }
        let mut dragging = dragging();
        let _ = dragging.take(&f(false), &reading(ON_X), Some(placed), &[]);
        assert!(!dragging.camera.eases(), "dragging");
        tools.toolbar.set_world_camera(true);
        let handled = tools.take(&f(false), &reading([0.0, 0.0]), Some(placed), &[]);
        assert_eq!(handled, ControlFlow::Break(()));
        assert!(!tools.toolbar.world_camera(), "the editor's camera");
        tools.camera.update(Duration::from_secs(1));
        let framed = tools.camera.viewpoint();
        assert_eq!(framed.rotation, seen.rotation);
        let ahead = (framed.rotation * Vec3::NEG_Z).as_dvec3();
        let looked_at =
            framed.position + ahead * (DVec3::new(2.0, 3.0, 0.0) - framed.position).dot(ahead);
        assert!(
            looked_at.abs_diff_eq(DVec3::new(2.0, 3.0, 0.0), 1e-4),
            "{looked_at}"
        );
    }

    /// A press off the handles with Ctrl or Shift held asks for a pick that toggles what it finds
    /// in what's picked. Without them, it asks for a pick that picks only what it finds.
    #[test]
    fn a_press_with_ctrl_or_shift_asks_for_a_pick_that_toggles() {
        let off = [200.0, 500.0];
        for (command, shift) in [(false, false), (true, false), (false, true)] {
            let mut tools = fresh();
            tools.shown = Some(tools.camera.viewpoint());
            let held = Reading {
                command,
                shift,
                ..reading(off)
            };
            let moved = Event::CursorMoved {
                x: off[0],
                y: off[1],
            };
            let _ = tools.take(&moved, &held, at_the_origin(), &[]);
            let press = Event::MouseButton {
                button: MouseButton::Left,
                pressed: true,
            };
            let _ = tools.take(&press, &held, at_the_origin(), &[]);
            assert_eq!(tools.picking, Some((off, command || shift)));
        }
    }

    /// The sphere round several picks holds each pick's sphere.
    ///
    /// For two spheres apart, it's the smallest sphere round both. Where the larger holds the
    /// other, it's the larger. For two points, it's the sphere round both.
    #[test]
    fn the_sphere_round_two_holds_both() {
        let (center, radius) = enclosing((DVec3::ZERO, 1.0), (DVec3::new(4.0, 0.0, 0.0), 1.0));
        assert!(
            center.abs_diff_eq(DVec3::new(2.0, 0.0, 0.0), 1e-6),
            "{center}"
        );
        assert!((radius - 3.0).abs() < 1e-6, "{radius}");
        for (a, b) in [
            ((DVec3::ZERO, 5.0), (DVec3::X, 1.0)),
            ((DVec3::X, 1.0), (DVec3::ZERO, 5.0)),
        ] {
            assert_eq!(enclosing(a, b), (DVec3::ZERO, 5.0));
        }
        let (center, radius) = enclosing((DVec3::ZERO, 0.0), (DVec3::new(0.0, 2.0, 0.0), 0.0));
        assert!(center.abs_diff_eq(DVec3::Y, 1e-6) && (radius - 1.0).abs() < 1e-6);
    }

    /// Framing a pick the game gave a sphere for centers the sphere, from far enough back to fill
    /// the view, and turns the view to the editor's camera. A pick without a sphere is framed at
    /// its origin.
    #[test]
    fn framing_a_pick_with_a_sphere_looks_at_the_sphere() {
        let placed = at_the_origin().expect("picked");
        let center = DVec3::new(7.0, 8.0, 9.0);
        let mut tools = fresh();
        tools.toolbar.set_world_camera(true);
        tools.frame_bounds(&placed, Some((center, 2.0)));
        assert!(!tools.toolbar.world_camera(), "the editor's camera");
        tools.camera.update(Duration::from_secs(1));
        let framed = tools.camera.viewpoint();
        let ahead = (framed.rotation * Vec3::NEG_Z).as_dvec3();
        let looked_at = framed.position + ahead * (center - framed.position).dot(ahead);
        assert!(looked_at.abs_diff_eq(center, 1e-4), "{looked_at}");
        let Projection::Orthographic { height, .. } = framed.projection else {
            panic!("the camera starts orthographic");
        };
        assert!((height - 5.0).abs() < 1e-4, "2 * 2 / 0.8, not {height}");
        tools.frame_bounds(&placed, None);
        tools.camera.update(Duration::from_secs(1));
        let at_origin = tools.camera.viewpoint();
        let ahead = (at_origin.rotation * Vec3::NEG_Z).as_dvec3();
        let looked_at = at_origin.position + ahead * (-at_origin.position).dot(ahead);
        assert!(looked_at.abs_diff_eq(DVec3::ZERO, 1e-4), "{looked_at}");
        assert_eq!(at_origin.projection, framed.projection, "as far back");
    }

    /// Q, W, E and R pick their tools when they're pressed.
    /// They don't when they repeat, with Ctrl held, through the game's camera, while the editor's
    /// camera flies, or during a drag of the handles.
    #[test]
    fn q_w_e_r_and_b_pick_the_tools() {
        let mut tools = fresh();
        let key = |key, repeat| Event::Key {
            key,
            pressed: true,
            repeat,
        };
        for (pressed, tool) in [
            (Key::KeyW, Tool::Move),
            (Key::KeyE, Tool::Rotate),
            (Key::KeyR, Tool::Scale),
            (Key::KeyB, Tool::Paint),
            (Key::KeyQ, Tool::Select),
        ] {
            tools.choose_tool(&key(pressed, false), false);
            assert_eq!(tools.toolbar.tool, tool);
        }
        tools.choose_tool(&key(Key::KeyW, true), false);
        tools.choose_tool(&key(Key::KeyW, false), true);
        assert_eq!(tools.toolbar.tool, Tool::Select, "repeating, or with Ctrl");
        tools.toolbar.set_world_camera(true);
        tools.choose_tool(&key(Key::KeyW, false), false);
        assert_eq!(
            tools.toolbar.tool,
            Tool::Select,
            "through the game's camera"
        );
        tools.toolbar.set_world_camera(false);
        let right = |pressed| Event::MouseButton {
            button: MouseButton::Right,
            pressed,
        };
        let screen = reading(ON_X).screen;
        let _ = tools.camera.event(&right(true), screen, Tool::Select);
        assert!(tools.camera.flies());
        tools.choose_tool(&key(Key::KeyE, false), false);
        assert_eq!(tools.toolbar.tool, Tool::Select, "flying");
        let mut tools = dragging();
        let _ = tools.take(&key(Key::KeyR, false), &reading(ON_X), at_the_origin(), &[]);
        assert_eq!(tools.toolbar.tool, Tool::Move, "dragging");
        let _ = press_at(&mut tools, at_the_origin(), ON_X, MouseButton::Left, false);
        let _ = tools.take(&key(Key::KeyR, false), &reading(ON_X), at_the_origin(), &[]);
        assert_eq!(tools.toolbar.tool, Tool::Scale, "let go");
    }

    /// X flips Local and World when it's pressed, with the same exceptions as the tools' keys. The
    /// space starts Local.
    #[test]
    fn x_flips_the_handles_space() {
        let mut tools = fresh();
        let key = |repeat| Event::Key {
            key: Key::KeyX,
            pressed: true,
            repeat,
        };
        assert_eq!(tools.toolbar.space, Space::Local, "as it starts");
        tools.choose_tool(&key(false), false);
        assert_eq!(tools.toolbar.space, Space::World);
        tools.choose_tool(&key(true), false);
        tools.choose_tool(&key(false), true);
        assert_eq!(tools.toolbar.space, Space::World, "repeating, or with Ctrl");
        tools.choose_tool(&key(false), false);
        assert_eq!(tools.toolbar.space, Space::Local, "and back");
        tools.toolbar.set_world_camera(true);
        tools.choose_tool(&key(false), false);
        assert_eq!(
            tools.toolbar.space,
            Space::Local,
            "through the game's camera"
        );
        tools.toolbar.set_world_camera(false);
        let right = |pressed| Event::MouseButton {
            button: MouseButton::Right,
            pressed,
        };
        let screen = reading(ON_X).screen;
        let _ = tools.camera.event(&right(true), screen, Tool::Select);
        assert!(tools.camera.flies());
        tools.choose_tool(&key(false), false);
        assert_eq!(tools.toolbar.space, Space::Local, "flying");
        let mut tools = dragging();
        let _ = tools.take(&key(false), &reading(ON_X), at_the_origin(), &[]);
        assert_eq!(tools.toolbar.space, Space::Local, "dragging");
        let _ = press_at(&mut tools, at_the_origin(), ON_X, MouseButton::Left, false);
        let _ = tools.take(&key(false), &reading(ON_X), at_the_origin(), &[]);
        assert_eq!(tools.toolbar.space, Space::World, "let go");
    }

    /// For an entity turned 45° about Z, a press where the unturned entity's X arrow is grabs
    /// Move's X arrow in World.
    ///
    /// The arrow drags along the world's X. In Local the press grabs nothing, because the arrow is
    /// turned off it. The test goes through the tools as the editor feeds them, and the tools go by
    /// the toolbar's space.
    #[test]
    fn the_toolbars_space_sets_the_axes_the_handles_go_along() {
        let mut turned = at_the_origin().expect("picked");
        turned.local.rotation = Quat::from_rotation_z(FRAC_PI_4);
        let picked = Some(turned);
        let mut tools = fresh();
        tools.toolbar.tool = Tool::Move;
        tools.shown = Some(tools.camera.viewpoint());
        let pressed = press_at(&mut tools, picked, ON_X, MouseButton::Left, true);
        assert_eq!(pressed, ControlFlow::Continue(()), "Local");
        assert!(!tools.handles.dragging());
        let _ = press_at(&mut tools, picked, ON_X, MouseButton::Left, false);
        tools.toolbar.space = Space::World;
        let pressed = press_at(&mut tools, picked, ON_X, MouseButton::Left, true);
        assert_eq!(pressed, ControlFlow::Break(()), "World");
        let to = [ON_X[0] + 40.0, ON_X[1] + 25.0];
        let moved = Event::CursorMoved { x: to[0], y: to[1] };
        let _ = tools.take(&moved, &reading(to), picked, &[]);
        let pending = tools.link.pending();
        let [Some((_, _, _, Value::DVec3(moved)))] = &pending[..] else {
            panic!("a set: {pending:?}");
        };
        assert!(moved.x > 0.5 && moved.y == 0.0 && moved.z == 0.0, "{moved}");
    }

    /// With Pixel, a left press over the view asks for a reading at the cursor and takes it from
    /// the camera, picking nothing.
    #[test]
    fn a_press_with_pixel_asks_for_a_reading() {
        let off = [200.0, 500.0];
        let mut tools = fresh();
        tools.toolbar.tool = Tool::Pixel;
        tools.shown = Some(tools.camera.viewpoint());
        let pressed = press_at(&mut tools, at_the_origin(), off, MouseButton::Left, true);
        assert_eq!(pressed, ControlFlow::Break(()));
        assert_eq!((tools.pixel_reading, tools.picking), (Some(off), None));
    }

    /// A left press off the handles asks for a pick at the cursor with Select, Move, Rotate and
    /// Scale.
    ///
    /// It asks through the game's camera too, and keeps that camera. It asks for no pick with Alt,
    /// which orbits, with Pan or Orbit, or with nothing under it to pick, as a press on a handle
    /// has. A grab of a handle drops the pick asked before it.
    #[test]
    fn a_press_off_the_handles_asks_for_a_pick() {
        let off = [200.0, 500.0];
        for tool in [Tool::Select, Tool::Move, Tool::Rotate, Tool::Scale] {
            let mut tools = fresh();
            tools.toolbar.tool = tool;
            tools.shown = Some(tools.camera.viewpoint());
            let pressed = press_at(&mut tools, at_the_origin(), off, MouseButton::Left, true);
            assert_eq!(pressed, ControlFlow::Continue(()), "{tool:?}");
            assert_eq!(tools.picking, Some((off, false)), "{tool:?}");
        }
        let mut tools = fresh();
        tools.toolbar.set_world_camera(true);
        let pressed = press_at(&mut tools, at_the_origin(), ON_X, MouseButton::Left, true);
        assert_eq!(pressed, ControlFlow::Continue(()));
        assert_eq!(tools.picking, Some((ON_X, false)));
        assert!(tools.toolbar.world_camera());
        for tool in [Tool::Pan, Tool::Orbit] {
            let mut tools = fresh();
            tools.toolbar.tool = tool;
            let _ = press_at(&mut tools, at_the_origin(), off, MouseButton::Left, true);
            assert_eq!(tools.picking, None, "{tool:?}");
        }
        let mut tools = fresh();
        let alt = Event::MouseButton {
            button: MouseButton::Left,
            pressed: true,
        };
        let mut held = reading(off);
        held.screen.alt = true;
        let _ = tools.take(&alt, &held, at_the_origin(), &[]);
        assert_eq!(tools.picking, None, "with Alt");
        let tools = dragging();
        assert_eq!(tools.picking, None, "on a handle");
        let mut tools = fresh();
        tools.toolbar.tool = Tool::Move;
        tools.shown = Some(tools.camera.viewpoint());
        tools.asked = Context::seeded(0).pick([0.0, 0.0]);
        assert!(tools.asked.is_some());
        let grabbed = press_at(&mut tools, at_the_origin(), ON_X, MouseButton::Left, true);
        assert_eq!(grabbed, ControlFlow::Break(()));
        assert_eq!(tools.asked, None, "a grab drops the pick asked before it");
    }

    /// The latest pick's answer picks what it found, or unpicks for none. Answers to older picks,
    /// which a later press superseded, pick nothing. Once answered, a pick is forgotten.
    #[test]
    fn the_latest_picks_answer_picks() {
        let [a, b]: [EntityId; 2] =
            ["0123456789abcdef", "fedcba9876543210"].map(|id| id.parse().expect("an ID"));
        let mut asked = Some(2_u32);
        assert_eq!(
            answer::<_, EntityId>(&mut asked, &[]),
            None,
            "until it comes"
        );
        assert_eq!(answer(&mut asked, &[(1, Some(a))]), None, "an older pick's");
        assert_eq!(asked, Some(2));
        let answers = [(1, Some(a)), (2, Some(b))];
        assert_eq!(answer(&mut asked, &answers), Some(Some(b)));
        assert_eq!(asked, None);
        assert_eq!(answer(&mut asked, &answers), None, "answered");
        let mut asked = Some(3);
        let unpicked = answer::<_, EntityId>(&mut asked, &[(3, None)]);
        assert_eq!(unpicked, Some(None), "unpicks");
    }

    /// What's under the cursor is what the latest answer found, of picks asked since the cursor
    /// came over the view.
    ///
    /// Nothing is under it until an answer comes back, or where the answer found nothing. An answer
    /// that comes after a later pick's answer says nothing. Off the view, nothing is under the
    /// cursor. Back over the view, earlier picks' answers say nothing.
    #[test]
    fn the_latest_pick_since_the_cursor_came_over_the_view_finds_whats_under_it() {
        let [a, b]: [EntityId; 2] =
            ["0123456789abcdef", "fedcba9876543210"].map(|id| id.parse().expect("an ID"));
        let mut hover = Hover::default();
        hover.see(true, &[(1, Some(a))]);
        assert_eq!(hover.under(), None, "a pick from before it came over");
        hover.ask(Some(2_u32));
        hover.see(true, &[]);
        assert_eq!(hover.under(), None, "until one comes back");
        hover.ask(Some(3));
        hover.see(true, &[(1, Some(a)), (2, Some(b))]);
        assert_eq!(hover.under(), Some(b));
        hover.see(true, &[]);
        assert_eq!(hover.under(), Some(b), "until the next");
        // A pick outside the view, answered sooner, before one inside it asked earlier.
        hover.see(true, &[(5, None)]);
        assert_eq!(hover.under(), None, "nothing there");
        hover.see(true, &[(3, Some(a)), (4, Some(a))]);
        assert_eq!(hover.under(), None, "after a later one's");
        hover.see(true, &[(6, Some(a))]);
        assert_eq!(hover.under(), Some(a));
        hover.see(false, &[(7, Some(b))]);
        assert_eq!(hover.under(), None, "off the view");
        hover.see(true, &[(7, Some(b))]);
        hover.ask(Some(9));
        hover.see(true, &[(8, Some(b))]);
        assert_eq!(hover.under(), None, "asked before it came back over");
        hover.see(true, &[(9, Some(b))]);
        assert_eq!(hover.under(), Some(b));
    }

    /// A room of three rows at the origin: walls round a floor of three tiles.
    fn room() -> gg_engine::TileMap {
        gg_engine::TileMap {
            tiles: ["#####", "#...#", "#####"].map(str::to_owned).to_vec(),
            legend: vec![
                gg_engine::Tile::new('#', 0).solid(),
                gg_engine::Tile::new('.', 1),
            ]
            .into(),
            ..gg_engine::TileMap::default()
        }
    }

    /// Tools with Paint chosen, through the editor's camera as it starts, and `room` read as the
    /// picked entity's map.
    fn painting() -> Tools {
        use gg_engine::reflect::Reflect;

        let mut tools = fresh();
        tools.toolbar.tool = Tool::Paint;
        tools.shown = Some(tools.camera.viewpoint());
        let entity = at_the_origin().expect("picked").entity;
        tools
            .link
            .read_component(entity, "TileMap", room().to_value());
        tools
    }

    /// The pixel of the middle of tile `column` of `row` of a map at the origin, as the editor's
    /// camera starts: the origin at (500, 350), 60 pixels a unit.
    fn tile(column: u32, row: u32) -> [f64; 2] {
        let middle = gg_engine::TileMap::middle(column, row).as_dvec2();
        [500.0 + 60.0 * middle.x, 350.0 - 60.0 * middle.y]
    }

    /// The rows a set of the map's tiles gives.
    fn rows<'v>(value: &'v Value) -> Vec<&'v str> {
        let Value::List(rows) = value else {
            panic!("a list: {value:?}");
        };
        let row = |row: &'v Value| match row {
            Value::String(row) => row.as_str(),
            other => panic!("a string: {other:?}"),
        };
        rows.iter().map(row).collect()
    }

    /// A stroke draws each tile it crosses, the tiles between quick moves too, as one edit: the
    /// map's rows as the stroke left them, then a seal. The camera sees the moves.
    #[test]
    fn a_stroke_draws_the_tiles_it_crosses_as_one_edit() {
        let mut tools = painting();
        let picked = at_the_origin();
        tools.paint.symbol = Some('#');
        let pressed = press_at(&mut tools, picked, tile(1, 1), MouseButton::Left, true);
        assert!(tools.paint.painting());
        assert_eq!(
            pressed,
            ControlFlow::Continue(()),
            "the camera takes no left press"
        );
        let [x, y] = tile(3, 1);
        let moved = tools.take(&Event::CursorMoved { x, y }, &reading([x, y]), picked, &[]);
        assert_eq!(moved, ControlFlow::Continue(()));
        let _ = press_at(&mut tools, picked, tile(3, 1), MouseButton::Left, false);
        assert!(!tools.paint.painting());
        let pending = tools.link.pending();
        let [Some((id, component, path, value)), None] = &pending[..] else {
            panic!("a set and a seal: {pending:?}");
        };
        let entity = picked.expect("picked").entity;
        assert_eq!(
            (*id, component.as_str(), path.as_str()),
            (entity, "TileMap", "tiles")
        );
        assert_eq!(rows(value), ["#####", "#####", "#####"]);
        assert_eq!(tools.picking, None, "it picked nothing");
    }

    /// Fill takes the floor joined to the tile pressed, Erase clears, and a press with the command
    /// key takes the tile pressed as the brush's, setting nothing.
    #[test]
    fn fill_erase_and_taking_a_tile() {
        let picked = at_the_origin();
        let mut tools = painting();
        tools.paint.brush = paint::Brush::Fill;
        tools.paint.symbol = Some('#');
        let _ = press_at(&mut tools, picked, tile(2, 1), MouseButton::Left, true);
        let _ = press_at(&mut tools, picked, tile(2, 1), MouseButton::Left, false);
        let pending = tools.link.pending();
        let [Some((_, _, _, value)), None] = &pending[..] else {
            panic!("a set and a seal: {pending:?}");
        };
        assert_eq!(rows(value), ["#####", "#####", "#####"]);
        let mut tools = painting();
        tools.paint.brush = paint::Brush::Erase;
        let _ = press_at(&mut tools, picked, tile(0, 1), MouseButton::Left, true);
        let _ = press_at(&mut tools, picked, tile(0, 1), MouseButton::Left, false);
        let pending = tools.link.pending();
        let [Some((_, _, _, value)), None] = &pending[..] else {
            panic!("a set and a seal: {pending:?}");
        };
        assert_eq!(rows(value), ["#####", " ...#", "#####"]);
        let mut tools = painting();
        let mut held = reading(tile(2, 1));
        held.command = true;
        let at = tile(2, 1);
        let _ = tools.take(
            &Event::CursorMoved { x: at[0], y: at[1] },
            &held,
            picked,
            &[],
        );
        let press = Event::MouseButton {
            button: MouseButton::Left,
            pressed: true,
        };
        assert_eq!(
            tools.take(&press, &held, picked, &[]),
            ControlFlow::Break(())
        );
        assert_eq!(tools.paint.symbol, Some('.'));
        assert!(tools.link.pending().is_empty(), "nothing set");
    }

    /// A press off the map's grid, above or left of its origin, or with no map read, asks for a
    /// pick, as Select would.
    #[test]
    fn a_press_off_the_map_picks() {
        let picked = at_the_origin();
        let mut tools = painting();
        let off = [440.0, 320.0];
        let pressed = press_at(&mut tools, picked, off, MouseButton::Left, true);
        assert_eq!(pressed, ControlFlow::Break(()));
        assert_eq!(tools.picking, Some((off, false)));
        let mut tools = fresh();
        tools.toolbar.tool = Tool::Paint;
        tools.shown = Some(tools.camera.viewpoint());
        let _ = press_at(&mut tools, picked, tile(1, 1), MouseButton::Left, true);
        assert_eq!(tools.picking, Some((tile(1, 1), false)), "no map read");
        assert!(tools.link.pending().is_empty());
    }

    /// An undo during a stroke ends it and seals what it set, so the stroke's later moves set
    /// nothing.
    #[test]
    fn an_undo_ends_a_stroke() {
        let mut tools = painting();
        let mut picked = at_the_origin();
        tools.paint.symbol = Some('#');
        let _ = press_at(&mut tools, picked, tile(1, 1), MouseButton::Left, true);
        if let Some(picked) = &mut picked {
            picked.stepped += 1;
        }
        tools.hold(picked.as_ref());
        assert!(!tools.paint.painting());
        let [x, y] = tile(3, 1);
        let _ = tools.take(&Event::CursorMoved { x, y }, &reading([x, y]), picked, &[]);
        let pending = tools.link.pending();
        assert!(matches!(&pending[..], [Some(_), None]), "{pending:?}");
    }
}
