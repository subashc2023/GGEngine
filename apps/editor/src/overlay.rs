//! What the editor draws over its view, and the title bar's run controls and Render
//! ([`show_run`]):
//!
//! - the toolbar, at the top left or where its grip moves it ([`Toolbar::show`]);
//! - the gizmo, at the top right, which shows and turns the camera's facing ([`gizmo`]);
//! - the name of what's under the cursor, at the bottom left;
//! - an outline round its edges while an asset from the Assets panel is held over it.

use std::f32::consts::{PI, TAU};

use gg_api::pixel::Pixel;
use gg_api::{Failure, FrameImage, ImageKind, Pass, ViewMode};
use gg_engine::Context;
use gg_engine::egui::{
    self, Align2, Atom, Button, Color32, CursorIcon, FontId, Frame, Id, Margin, Painter, Popup,
    PopupCloseBehavior, Pos2, Rect, Response, Rgba, Sense, Shape, Stroke, StrokeKind, TextStyle,
    Visuals, vec2,
};
use gg_engine::grid::{self, Plane};
use gg_engine::math::{self, Quat, libm};
use serde_json::{Value, json};
use tracing::warn;

use crate::camera::{OrbitCamera, Side, Space, Tool};
use crate::codes;
use crate::handles::Pivot;
use crate::shortcuts::{Does, SHORTCUTS};

/// Where [`Context::read_state`] keeps the toolbar's [`Placement`].
const FILE: &str = "toolbar.json";
/// The side of a toolbar icon, in points.
const ICON: f32 = 16.0;
/// The side of the toolbar's buttons, in points, and the height of all it holds.
const BUTTON: f32 = 24.0;
/// The size of the toolbar's grip, and of the button beside it that folds the toolbar. As they're
/// as wide, the folded toolbar's two marks are as far from its ends.
const HANDLE: egui::Vec2 = vec2(16.0, BUTTON);
/// The gap between the toolbar's controls, and between its rows, in points.
const APART: egui::Vec2 = vec2(2.0, 4.0);
/// The size of the run controls' buttons, in points: the title bar's own buttons'.
const RUN: egui::Vec2 = vec2(28.0, 20.0);
/// The gap between the run controls, and what's added to it before Render, in points.
const RUN_APART: f32 = 4.0;
const RENDER_APART: f32 = 12.0;
/// How far the gizmo's balls are from its middle, in points.
const REACH: f32 = 34.0;
/// The radius of the gizmo's balls, in points.
const BALL: f32 = 8.0;
/// Half the side of the gizmo's cube, in points.
const CUBE: f32 = 10.0;
/// The gizmo's side, in points.
const GIZMO: f32 = 2.0 * (REACH + BALL) + 4.0;
/// The height of the label under the gizmo, in points.
const LABEL: f32 = 18.0;
/// How far in from the view's edges a [`label`] shows, in points. It's as far in as
/// [`DevUi::over_view`](gg_engine::DevUi::over_view) places the toolbar and the gizmo.
const INSET: f32 = 8.0;

/// The list of what the view shows, before its images, with the toolbar's names.
/// It starts with the game's own light, `None`, then the parts of its shading. Paths traced are the
/// title bar's Render.
const CHANNELS: &[(&str, Option<ViewMode>)] = &[
    ("Lit", None),
    ("Base color", Some(ViewMode::BaseColor)),
    ("Normal", Some(ViewMode::Normal)),
    ("Vertex normal", Some(ViewMode::VertexNormal)),
    ("Metallic", Some(ViewMode::Metallic)),
    ("Roughness", Some(ViewMode::Roughness)),
    // A bare "Occlusion" reads as occlusion culling.
    ("AO", Some(ViewMode::Occlusion)),
    ("Emissive", Some(ViewMode::Emissive)),
    ("Specular color", Some(ViewMode::SpecularColor)),
    ("Direct light", Some(ViewMode::DirectLight)),
    ("Sky light", Some(ViewMode::SkyLight)),
    ("Bounce light", Some(ViewMode::BounceLight)),
    ("Reflection", Some(ViewMode::Reflection)),
    ("Traced reflection", Some(ViewMode::TracedReflection)),
    ("Reflection rays", Some(ViewMode::ReflectionRays)),
    ("Diffuse light", Some(ViewMode::DiffuseLight)),
    ("Specular light", Some(ViewMode::SpecularLight)),
];

/// The list's own names for the frame's images, by debug name. The other images go by theirs.
const IMAGE_LABELS: &[(&str, &str)] = &[
    ("view depth", "Depth"),
    ("view motion", "Motion"),
    ("view ids", "IDs"),
    ("view visibility", "Visibility buffer"),
    ("ambient occlusion", "Ambient occlusion"),
    ("shadow cascade 0", "Shadow cascade 0"),
    ("shadow cascade 1", "Shadow cascade 1"),
    ("shadow cascade 2", "Shadow cascade 2"),
    ("shadow cascade 3", "Shadow cascade 3"),
    ("shadow past cascades", "Shadow past cascades"),
    ("view colors", "Before tonemapping"),
    ("view lit", "Lit mask"),
];

fn image_label(name: &str) -> &str {
    IMAGE_LABELS
        .iter()
        .find(|(named, _)| *named == name)
        .map_or(name, |(_, label)| label)
}

/// What a frame image holds, as its entry's tooltip says.
fn kind_label(kind: ImageKind) -> &'static str {
    match kind {
        ImageKind::Color => "colors",
        ImageKind::Hdr => "colors of high dynamic range",
        ImageKind::Ids => "IDs, a color for each",
        ImageKind::Motion => "motion, shown as normals are",
        ImageKind::Visibility => "a visibility buffer, a color for each value",
        ImageKind::Depth => "depth",
        ImageKind::Scalar => "a value a pixel",
        ImageKind::Normals => "normals, each axis's -1 to 1 as 0 to 1",
    }
}

fn pass_label(pass: Pass) -> &'static str {
    match pass {
        Pass::AmbientOcclusion => "Ambient occlusion",
        Pass::BounceLight => "Bounce light",
        Pass::Reflections => "Reflections",
        Pass::Shadows => "Shadows",
        Pass::Fog => "Fog",
        Pass::Bloom => "Bloom",
        Pass::DepthOfField => "Depth of field",
        Pass::MotionBlur => "Motion blur",
        Pass::Antialiasing => "Antialiasing",
        Pass::ColorGrading => "Color grading",
        Pass::Lens => "Lens",
        Pass::AutoExposure => "Auto exposure",
        Pass::Lights => "Lights",
        Pass::Sky => "Sky",
    }
}

/// What the toolbar sets, and where it sits over the view.
pub struct Toolbar {
    pub tool: Tool,
    /// The entity's own axes or the world's, for Move's and Rotate's handles.
    pub space: Space,
    /// What the others picked turn and scale about.
    pub pivot: Pivot,
    pub grid: bool,
    pub plane: Plane,
    /// Whether the view sees through the game's own camera, showing neither the grid nor the gizmo.
    /// While the game plays, this is Play instead of Simulate.
    world_camera: bool,
    /// Whether the view sees through the game's camera only for the editor's camera to adopt its
    /// viewpoint ([`adopt_world_camera`](Self::adopt_world_camera)).
    ///
    /// It holds only while `world_camera` does. Every turn ends it, so a turn away and back
    /// between two frames ends it too.
    adopting: bool,
    /// Whether the game's colliders' outlines show, over everything except a nearer opaque mesh,
    /// through either camera.
    pub colliders: bool,
    /// What the view shows in place of its light, through either camera. `None` shows the game's
    /// own.
    pub view_mode: Option<ViewMode>,
    /// The images of the game's frame the view can show, as last answered. They're listed after the
    /// parts. Empty until the game answers.
    pub images: Vec<FrameImage>,
    /// Why the game refused to list the images, like an older game without `images` does. The list
    /// says why in their place.
    pub images_refused: Option<String>,
    /// Whether the pointer came over the list's button, or clicked it, since this was last taken.
    /// If so, the images are asked for again.
    pub ask_images: bool,
    /// The passes the view leaves out, through either camera, to find which pass makes what it
    /// shows.
    ///
    /// They're in [`Pass::ALL`]'s order, like the game answers them, and empty for none. They
    /// aren't kept between runs, so no pass is left out unawares.
    pub skip: Vec<Pass>,
    pub placement: Placement,
    /// How wide the toolbar may be, left of the gizmo, in points ([`place`](Self::place)).
    room: f32,
    /// How wide the toolbar last was, or would have been, in one row. Wider than `room`, it takes
    /// two.
    across: f32,
}

impl Default for Toolbar {
    fn default() -> Self {
        Self {
            tool: Tool::default(),
            space: Space::default(),
            pivot: Pivot::default(),
            grid: true,
            plane: Plane::XY,
            world_camera: false,
            adopting: false,
            colliders: false,
            view_mode: None,
            images: Vec::new(),
            images_refused: None,
            ask_images: false,
            skip: Vec::new(),
            placement: Placement::default(),
            room: f32::INFINITY,
            across: 0.0,
        }
    }
}

/// Where the toolbar is over the view, and whether it's folded to its grip.
/// A drag of its grip moves it ([`Toolbar::place`]). It's kept per user across runs
/// ([`Toolbar::save`]).
#[derive(Debug, Default, PartialEq)]
pub struct Placement {
    /// Where its grip's drag last left it, from the view's top left, where
    /// [`DevUi::over_view`](gg_engine::DevUi::over_view) places it, in points.
    offset: egui::Vec2,
    folded: bool,
    /// Its size as it last showed, in points.
    size: egui::Vec2,
    /// The offset as the grip's drag started, while it lasts.
    from: Option<egui::Vec2>,
    /// Whether it's moved or folded since it was saved.
    changed: bool,
}

impl Placement {
    /// What file `text` holds: where the toolbar was and whether it was folded.
    /// Each part that doesn't read is left as it starts.
    fn parse(text: &str) -> serde_json::Result<Self> {
        let value: Value = serde_json::from_str(text)?;
        let offset = value["offset"]
            .as_array()
            .and_then(|xy| match xy.as_slice() {
                [x, y] => Some(vec2(x.as_f64()? as f32, y.as_f64()? as f32)),
                _ => None,
            });
        Ok(Self {
            offset: offset.unwrap_or_default(),
            folded: value["folded"].as_bool().unwrap_or(false),
            ..Self::default()
        })
    }

    /// Its file's text, for [`parse`](Self::parse).
    fn text(&self) -> String {
        let value = json!({"offset": [self.offset.x, self.offset.y], "folded": self.folded});
        format!("{value:#}\n")
    }
}

/// How the game runs, as the title bar's Play, Simulate and Stop set it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Stopped: its world is the world as edited. Only edits, scene files' saves, and File > New
    /// and Open change it.
    Edit,
    /// A copy of the world as edited plays in its place. The view sees through the game's camera,
    /// which gets the view's input.
    Play,
    /// A copy plays as in Play, but the view sees through the editor's camera, and the game gets no
    /// input.
    Simulate,
}

impl Toolbar {
    /// Whether the view sees through the game's own camera.
    pub fn world_camera(&self) -> bool {
        self.world_camera
    }

    /// Turns the view to the game's camera (`true`) or the editor's, and ends an adoption.
    ///
    /// The switch, the editor's camera, Play and Simulate, a stop and another client turn the view
    /// this way.
    pub fn set_world_camera(&mut self, world_camera: bool) {
        self.world_camera = world_camera;
        self.adopting = false;
    }

    /// Turns the view to the game's camera only for the editor's camera to adopt its viewpoint.
    ///
    /// This happens at start and after a New or an Open, so the view frames the game's scene. In
    /// Edit, the first frame drawn through the game's camera turns the view to the editor's camera.
    pub fn adopt_world_camera(&mut self) {
        self.world_camera = true;
        self.adopting = true;
    }

    /// Whether the view sees through the game's camera only to adopt its viewpoint, as
    /// [`adopt_world_camera`](Self::adopt_world_camera) turned it, with no turn since.
    pub fn adopting(&self) -> bool {
        self.adopting
    }

    /// Reads the toolbar's [`Placement`], kept per user. Warns `editor.toolbar` if it can't. The
    /// toolbar then starts at the view's top left, unfolded.
    pub fn read(&mut self, cx: &Context) {
        let read = match cx.read_state(FILE) {
            Ok(None) => return,
            Ok(Some(bytes)) => String::from_utf8(bytes).map_err(|error| error.to_string()),
            Err(error) => Err(format!("{error:#}")),
        };
        let parsed = |text: String| Placement::parse(&text).map_err(|error| error.to_string());
        match read.and_then(parsed) {
            Ok(placement) => self.placement = placement,
            Err(why) => warn!(
                code = codes::EDITOR_TOOLBAR.as_str(),
                file = FILE,
                "can't read where the toolbar was: {why}; it starts at the view's top left"
            ),
        }
    }

    /// Saves the toolbar's [`Placement`] per user, if changed. Warns `editor.toolbar` if it can't.
    pub fn save(&mut self, cx: &Context) {
        let placement = &mut self.placement;
        if !placement.changed {
            return;
        }
        placement.changed = false;
        if let Err(error) = cx.save_state(FILE, placement.text().as_bytes()) {
            warn!(
                code = codes::EDITOR_TOOLBAR.as_str(),
                file = FILE,
                "{error:#}"
            );
        }
    }

    /// Moves the toolbar by the pointer's travel since its grip's drag started, as egui saw it at
    /// the frame's start.
    ///
    /// The toolbar stays within `view`, as far in from its edges as from its top left. Returns the
    /// offset for [`DevUi::over_view`](gg_engine::DevUi::over_view), kept within the view as it is
    /// now. Unfolded, or in a smaller view, the toolbar shows further in than its grip left it. It
    /// goes back as it folds or the view grows. Call this before the toolbar shows, so it keeps up
    /// with the pointer, and takes a second row where one would run under the gizmo.
    pub fn place(&mut self, egui: &egui::Context, view: Rect) -> egui::Vec2 {
        self.room = view.width() - 3.0 * INSET - GIZMO;
        let placement = &mut self.placement;
        let room = view.size() - egui::Vec2::splat(2.0 * INSET) - placement.size;
        let room = room.max(egui::Vec2::ZERO);
        let within = |offset: egui::Vec2| offset.clamp(egui::Vec2::ZERO, room);
        let dragged = egui.read_response(grip_id());
        match dragged.and_then(|grip| grip.total_drag_delta()) {
            // From where it shows.
            Some(by) => {
                let from = *placement.from.get_or_insert(within(placement.offset));
                placement.offset = within(from + by);
            }
            None => placement.changed |= placement.from.take().is_some(),
        }
        within(placement.offset)
    }

    /// Draws the toolbar in a row, or in two where the view is too narrow for one. Each control has
    /// a tooltip:
    ///
    /// - Its grip ([`place`](Self::place)) and the button that folds and unfolds it.
    /// - The tools, Pixel last. Their tooltips name their keys.
    /// - The space of Move's and Rotate's axes, Local or World. A click or X switches it.
    /// - The pivot of Rotate and Scale, Individual or Group ([`Pivot`]). A click switches it.
    /// - The camera's projection, the grid's switch and plane, the game's camera's switch, and the
    ///   colliders' switch.
    /// - The list of what the view shows in place of its light.
    /// - Passes, lit while any pass is left out. Its list ticks each pass while drawn, and stays
    ///   open as passes are ticked, until a click outside it.
    ///
    /// While the view sees through the game's camera, the projection's and the grid's buttons are
    /// off, because what they change doesn't show. The two lists are popups that take the view's
    /// keys while open.
    pub fn show(&mut self, ui: &mut egui::Ui, camera: &mut OrbitCamera) {
        let stacked = self.across > self.room;
        let shown = panel(ui.visuals()).show(ui, |ui| {
            let spacing = ui.spacing_mut();
            spacing.interact_size.y = BUTTON;
            spacing.item_spacing = egui::Vec2::ZERO;
            ui.horizontal_top(|ui| {
                grip(ui);
                // Beside the grip, so that it stays under the pointer as it folds and unfolds.
                let placement = &mut self.placement;
                let (icon, tip) = if placement.folded {
                    (Icon::Unfold, "Unfold the toolbar")
                } else {
                    (Icon::Fold, "Fold the toolbar to its grip")
                };
                if sized_button(ui, icon, false, HANDLE)
                    .on_hover_text(tip)
                    .clicked()
                {
                    placement.folded = !placement.folded;
                    placement.changed = true;
                }
                if placement.folded {
                    return;
                }
                let line = divider(ui);
                let lead = ui.min_rect().width();
                ui.spacing_mut().item_spacing = APART;
                let (tools, rest) = if stacked {
                    let rows = ui.vertical(|ui| {
                        let tools = ui.horizontal(|ui| self.show_tools(ui)).response;
                        (
                            tools,
                            ui.horizontal(|ui| self.show_view(ui, camera)).response,
                        )
                    });
                    // Beside both rows.
                    let rows_y = rows.response.rect.y_range();
                    paint_divider(ui, line.with_max_y(rows_y.max));
                    rows.inner
                } else {
                    paint_divider(ui, line);
                    let tools = ui.horizontal(|ui| self.show_tools(ui)).response;
                    let line = divider(ui);
                    paint_divider(ui, line);
                    (
                        tools,
                        ui.horizontal(|ui| self.show_view(ui, camera)).response,
                    )
                };
                let between = DIVIDER + 2.0 * APART.x;
                self.across = lead
                    + tools.rect.width()
                    + between
                    + rest.rect.width()
                    + panel(ui.visuals()).total_margin().sum().x;
                if stacked != (self.across > self.room) {
                    ui.request_discard("the toolbar changed how many rows it takes");
                }
            });
        });
        self.placement.size = shown.response.rect.size();
    }

    /// Draws the tools, then what Move's, Rotate's and Scale's handles go by.
    fn show_tools(&mut self, ui: &mut egui::Ui) {
        // The key that snaps a drag of the handles, which egui's shortcuts take as the command key.
        let snaps = if cfg!(target_os = "macos") {
            "Cmd"
        } else {
            "Ctrl"
        };
        for (tool, icon, tip) in [
            (
                Tool::Select,
                Icon::Select,
                "Select (Q): the left button picks what the view shows there".to_owned(),
            ),
            (
                Tool::Move,
                Icon::Move,
                format!(
                    "Move (W): the handles move what's picked along its axes, across its \
                     planes, or in the view's plane; {snaps} snaps to the grid's half units"
                ),
            ),
            (
                Tool::Rotate,
                Icon::Rotate,
                format!(
                    "Rotate (E): the rings turn what's picked about its axes, and the \
                     outer one about the view's; {snaps} snaps to 45°"
                ),
            ),
            (
                Tool::Scale,
                Icon::Scale,
                format!(
                    "Scale (R): the handles scale what's picked along its axes, and the \
                     middle one all three ways; {snaps} snaps to halves"
                ),
            ),
            (
                Tool::Pan,
                Icon::Pan,
                "Pan: the left button trucks and pedestals, as the middle button does".to_owned(),
            ),
            (
                Tool::Orbit,
                Icon::Orbit,
                "Orbit: the left button turns the view about its pivot, as Alt and the \
                 left button do"
                    .to_owned(),
            ),
            (
                Tool::Paint,
                Icon::Paint,
                format!(
                    "Paint (B): the left button draws, fills or erases the picked tile \
                     map's tiles, as the palette chooses; {snaps}-click takes the tile \
                     clicked. Off the map, it picks"
                ),
            ),
            (
                Tool::Pixel,
                Icon::Pixel,
                "Pixel: the left button reads what shading took and made at the pixel \
                 clicked, as `gg pixel` does: its material's values, its normal, its light \
                 and its depth, beside it; Escape closes them"
                    .to_owned(),
            ),
        ] {
            if icon_button(ui, icon, self.tool == tool)
                .on_hover_text(tip)
                .clicked()
            {
                self.tool = tool;
            }
        }
        let (label, tip) = match self.space {
            Space::Local => (
                "Local",
                "Local (X): Move's and Rotate's handles go along the picked entity's own \
                 axes; click, or press X, for the world's",
            ),
            Space::World => (
                "World",
                "World (X): Move's and Rotate's handles go along the world's axes; click, \
                 or press X, for the entity's own. Scale's always go along its own",
            ),
        };
        ui.add_space(4.0);
        if switch(ui, ["Local", "World"], label)
            .on_hover_text(tip)
            .clicked()
        {
            self.space = self.space.flipped();
        }
        let (label, tip) = match self.pivot {
            Pivot::Individual => (
                "Individual",
                "Individual: Rotate and Scale turn and scale each picked entity about its \
                 own origin; click for the group's",
            ),
            Pivot::Group => (
                "Group",
                "Group: Rotate and Scale turn and scale the picked entities as one, about \
                 the active pick's origin, where the handles are; click for each one's own",
            ),
        };
        if switch(ui, ["Individual", "Group"], label)
            .on_hover_text(tip)
            .clicked()
        {
            self.pivot = self.pivot.flipped();
        }
    }

    /// Draws what the view shows, and through which camera.
    fn show_view(&mut self, ui: &mut egui::Ui, camera: &mut OrbitCamera) {
        ui.add_enabled_ui(!self.world_camera, |ui| {
            let (label, tip) = projection(camera);
            if switch(ui, ["Persp", "Ortho"], label)
                .on_hover_text(tip)
                .clicked()
            {
                camera.perspective = !camera.perspective;
            }
            ui.add_space(4.0);
            if icon_button(ui, Icon::Grid, self.grid)
                .on_hover_text("Grid")
                .clicked()
            {
                self.grid = !self.grid;
            }
            let tip = "The grid's plane; a view along an axis without perspective shows \
                       the plane facing it";
            for (plane, name) in [(Plane::XY, "XY"), (Plane::XZ, "XZ"), (Plane::YZ, "YZ")] {
                let button = Button::selectable(self.plane == plane, name);
                if ui.add(button).on_hover_text(tip).clicked() {
                    self.plane = plane;
                }
            }
        });
        let line = divider(ui);
        paint_divider(ui, line);
        if icon_button(ui, Icon::Camera, self.world_camera)
            .on_hover_text(
                "Game camera: while the game plays, the view sees through its camera, \
                 which gets the view's input, as Play; the editor's camera is Simulate. \
                 Stopped, the view shows what the game's camera sees, the input staying \
                 the editor's; moving the editor's camera comes back to it",
            )
            .clicked()
        {
            self.set_world_camera(!self.world_camera);
        }
        if icon_button(ui, Icon::Colliders, self.colliders)
            .on_hover_text(
                "Colliders: outlines each collider where its entity draws, as physics \
                 shapes it, whether the game plays or not",
            )
            .clicked()
        {
            self.colliders = !self.colliders;
        }
        // An image shows by its label, or its name, whether the list has it or not. An
        // image another client shows may not be listed. Render's paths aren't listed.
        let selected = match (CHANNELS.iter()).find(|(_, shown)| *shown == self.view_mode) {
            Some((label, _)) => (*label).to_owned(),
            None => match &self.view_mode {
                Some(ViewMode::Image(name)) => image_label(name).to_owned(),
                Some(ViewMode::PathTraced) => "Path traced".to_owned(),
                _ => "Lit".to_owned(),
            },
        };
        // As tall as the window, past egui's default, so that the parts and the first
        // images show without scrolling. egui opens an area no taller than its style's
        // default area, 400 points, at any height the list asks. So the default area is as
        // tall as the window while this list opens.
        let ctx = ui.ctx().clone();
        let tall = ctx.content_rect().height();
        let default_area = ctx.global_style().spacing.default_area_size;
        ctx.global_style_mut(|style| style.spacing.default_area_size.y = tall);
        ui.add_space(4.0);
        let list = egui::ComboBox::from_id_salt("toolbar view mode")
            .selected_text(selected)
            .height(tall)
            .show_ui(ui, |ui| {
                for (label, shown) in CHANNELS {
                    ui.selectable_value(&mut self.view_mode, shown.clone(), *label);
                }
                ui.separator();
                if self.images.is_empty() {
                    let none = match &self.images_refused {
                        Some(why) => format!("No images listed: {why}"),
                        None => "No images listed".to_owned(),
                    };
                    // In line with the items' text.
                    let [x, y] = ui.spacing().button_padding.into();
                    let margin = Margin::symmetric(x as i8, y as i8);
                    Frame::NONE
                        .inner_margin(margin)
                        .show(ui, |ui| ui.weak(none));
                }
                for FrameImage { name, kind, size } in &self.images {
                    let image = Some(ViewMode::Image(name.clone()));
                    let [width, height] = size;
                    let tip = format!("{name}: {}, {width}×{height}", kind_label(*kind));
                    (ui.selectable_value(&mut self.view_mode, image, image_label(name)))
                        .on_hover_text(tip);
                }
            })
            .response;
        ctx.global_style_mut(|style| style.spacing.default_area_size = default_area);
        let list = list.on_hover_text(
            "What the view shows in place of its light, to see how it's made: a part of \
             its shading, or an image its frame makes, as the game lists them as the list \
             opens; agents can set it too",
        );
        // The images are asked for when the pointer comes over the list, so they're there
        // when it opens, and the list sizes to them. They're asked for again as it opens.
        let hovered = list.hovered();
        let was_hovered = (ui.ctx()).data(|data| data.get_temp(list.id).unwrap_or(false));
        ui.ctx().data_mut(|data| data.insert_temp(list.id, hovered));
        self.ask_images |= (hovered && !was_hovered) || list.clicked();
        let label = match self.skip.len() {
            0 => "Passes".to_owned(),
            off => format!("Passes: {off} off"),
        };
        let passes = ui
            .add(Button::selectable(!self.skip.is_empty(), label))
            .on_hover_text(
                "The passes the view draws, to narrow down which one makes what it shows: \
                 untick one to leave it out, as the game would draw without it, the game \
                 itself unchanged; agents can set them too",
            );
        Popup::menu(&passes)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| self.show_passes(ui));
    }

    /// Draws the passes, each ticked while drawn, then Draw all. A click toggles a pass.
    fn show_passes(&mut self, ui: &mut egui::Ui) {
        for pass in Pass::ALL {
            let mut drawn = !self.skip.contains(&pass);
            if ui.checkbox(&mut drawn, pass_label(pass)).changed() {
                if drawn {
                    self.skip.retain(|left_out| *left_out != pass);
                } else {
                    self.skip.push(pass);
                    self.skip.sort_unstable();
                }
            }
        }
        ui.separator();
        let all = ui.add_enabled(!self.skip.is_empty(), Button::new("Draw all"));
        if all.clicked() {
            self.skip.clear();
        }
    }
}

/// The id of the toolbar's grip. [`Toolbar::place`] reads the grip's drag before the toolbar shows.
fn grip_id() -> Id {
    Id::unique("gg editor toolbar grip")
}

/// The width of the toolbar's dividers, in points: the line and the room beside it.
const DIVIDER: f32 = 9.0;

/// Takes the place of a line between two groups of the toolbar's controls, a row tall. Paint it
/// with [`paint_divider`].
fn divider(ui: &mut egui::Ui) -> Rect {
    ui.allocate_exact_size(vec2(DIVIDER, BUTTON), Sense::hover())
        .0
}

/// Paints a divider's line down the middle of `rect`, short of its ends.
fn paint_divider(ui: &egui::Ui, rect: Rect) {
    let stroke = ui.visuals().widgets.noninteractive.bg_stroke;
    ui.painter()
        .vline(rect.center().x, rect.y_range().shrink(4.0), stroke);
}

/// A button of the toolbar that shows `label`, one of two, and switches to the other. It's as wide
/// as the wider needs, so that a click moves none of the controls after it.
fn switch(ui: &mut egui::Ui, labels: [&str; 2], label: &str) -> Response {
    let font = TextStyle::Button.resolve(ui.style());
    let width = labels.map(|label| {
        let galley = ui
            .painter()
            .layout_no_wrap(label.to_owned(), font.clone(), Color32::WHITE);
        galley.size().x
    });
    let width = width[0].max(width[1]) + 2.0 * ui.spacing().button_padding.x;
    ui.add(Button::new(label).min_size(vec2(width.ceil(), BUTTON)))
}

/// Draws the grip: two columns of dots, as tall as the buttons, lit under the pointer like a
/// button.
fn grip(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(HANDLE, Sense::hover());
    let response = ui.interact(rect, grip_id(), Sense::drag());
    let color = ui.style().interact(&response).fg_stroke.color;
    for x in [-2.0, 2.0] {
        for y in [-4.0, 0.0, 4.0] {
            ui.painter()
                .circle_filled(rect.center() + vec2(x, y), 1.25, color);
        }
    }
    if response.dragged() {
        ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
    } else if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::Grab);
    }
    response.on_hover_text("Move the toolbar: drag it within the view");
}

/// What a click of the run controls asks.
///
/// - Play or Simulate play the game, or switch between them while it plays.
/// - Stop asks for [`Mode::Edit`].
/// - A pause, a resume or a step.
/// - Render's asks for the view path traced, or, with `false`, lit again.
/// - Play-only edits' turns them on, or, with `false`, off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clicked {
    To(Mode),
    Pause,
    Resume,
    Step,
    Render(bool),
    PlayOnly(bool),
}

/// Draws the run controls in the title bar's middle, like other editors', each with a tooltip.
///
/// The controls are for `current` and `paused`. Render follows them, lit while `traced`. Returns
/// what a click asks. Play's and Stop's tooltips name their shortcuts ([`SHORTCUTS`]).
///
/// - Play: plays the game while it's stopped. While it plays, Play pauses it, or resumes it while
///   paused.
/// - Simulate: lit while the game plays through the editor's camera. It plays the game that way
///   while stopped, and switches between Play and Simulate while the game plays.
/// - Stop: on while the game plays.
/// - Step: on while the game is paused or stopped.
/// - Render: the view's light path traced, or lit again, whether the game plays or not.
/// - Play-only edits, last, only while the game plays: lit while `play_only`, when edits change
///   only the copy that plays.
pub fn show_run(
    ui: &mut egui::Ui,
    current: Mode,
    paused: bool,
    traced: bool,
    play_only: bool,
) -> Option<Clicked> {
    let stopped = current == Mode::Edit;
    ui.spacing_mut().item_spacing.x = RUN_APART;
    let icon_button = |ui: &mut egui::Ui, icon, lit| sized_button(ui, icon, lit, RUN);
    let ctx = ui.ctx().clone();
    let keyed = |tip: &str, does: Does| {
        let shortcut = SHORTCUTS.iter().find(|shortcut| shortcut.does == does);
        let shortcut = shortcut
            .expect("the run's shortcuts are in the table")
            .egui();
        format!("{tip} ({})", ctx.format_shortcut(&shortcut))
    };
    let (icon, tip, play) = match (stopped, paused) {
        (true, _) => (
            Icon::Play,
            "Play: a copy of the world as edited plays in its place, through the game's camera, \
             which gets the view's input, until Stop; what's edited meanwhile goes with the copy, \
             but a scene file's save",
            Clicked::To(Mode::Play),
        ),
        (false, false) => (Icon::Pause, "Pause the game's simulation", Clicked::Pause),
        (false, true) => (
            Icon::Play,
            "Resume: runs the game's simulation in real time again",
            Clicked::Resume,
        ),
    };
    let mut clicked = icon_button(ui, icon, false)
        .on_hover_text(keyed(tip, Does::PlayPause))
        .clicked()
        .then_some(play);
    let simulating = current == Mode::Simulate;
    let (tip, to) = match current {
        Mode::Edit => (
            "Simulate: a copy plays as in Play, through the editor's camera, the game getting no \
             input",
            Mode::Simulate,
        ),
        Mode::Play => (
            "Simulate: the game plays on through the editor's camera, getting no input",
            Mode::Simulate,
        ),
        Mode::Simulate => (
            "Simulating: a click plays on through the game's camera, which gets the view's input",
            Mode::Play,
        ),
    };
    if icon_button(ui, Icon::Simulate, simulating)
        .on_hover_text(tip)
        .clicked()
    {
        clicked = Some(Clicked::To(to));
    }
    let stop = ui.add_enabled_ui(!stopped, |ui| icon_button(ui, Icon::Stop, false));
    let stop = (stop.inner)
        .on_hover_text(keyed(
            "Stop: brings back the world as edited, with its edits' history",
            Does::Stop,
        ))
        .on_disabled_hover_text("Stopped: the world is the world as edited");
    if stop.clicked() {
        clicked = Some(Clicked::To(Mode::Edit));
    }
    let tip = if stopped {
        "Step: plays the game paused, as the view's camera shows it, and runs a tick"
    } else {
        "Step: runs a tick of the game's simulation"
    };
    let step = ui.add_enabled_ui(stopped || paused, |ui| icon_button(ui, Icon::Step, false));
    let step = (step.inner)
        .on_hover_text(tip)
        .on_disabled_hover_text("Pause first: a step runs a tick of a paused game");
    if step.clicked() {
        clicked = Some(Clicked::Step);
    }
    // Set apart: it changes what the view shows, not how the game runs.
    ui.add_space(RENDER_APART);
    let tip = if traced {
        "Rendering: the view's light is path traced. A click shows the game's own again"
    } else {
        "Render: the view's light path traced, less noisy frame by frame, starting over as the \
         camera or the world moves. It leaves out fog, haze, skinned meshes and games' own shaders"
    };
    if icon_button(ui, Icon::Render, traced)
        .on_hover_text(tip)
        .clicked()
    {
        clicked = Some(Clicked::Render(!traced));
    }
    if !stopped {
        let tip = if play_only {
            "Play-only edits: what's edited now changes only the copy that plays, and Stop drops \
             it. A click keeps edits in the world as edited again"
        } else {
            "Play-only edits: what's edited from now changes only the copy that plays, as \
             `gg set --play` does, and Stop drops it. Off, edits are kept in the world as edited"
        };
        let button = Button::selectable(play_only, "Play-only edits");
        if ui.add(button).on_hover_text(tip).clicked() {
            clicked = Some(Clicked::PlayOnly(!play_only));
        }
    }
    clicked
}

/// A frame for what floats over the view, like a window's.
pub fn panel(visuals: &Visuals) -> Frame {
    Frame::NONE
        .fill(visuals.window_fill)
        .stroke(visuals.window_stroke)
        .corner_radius(8)
        .inner_margin(Margin::same(4))
}

/// [`panel`] round text, which has no padding of its own.
fn text_panel(visuals: &Visuals) -> Frame {
    panel(visuals).inner_margin(Margin::symmetric(8, 4))
}

/// A square button of the toolbar, showing `icon`, lit while `selected`.
fn icon_button(ui: &mut egui::Ui, icon: Icon, selected: bool) -> Response {
    sized_button(ui, icon, selected, egui::Vec2::splat(BUTTON))
}

/// A button of `size` with `icon` in its middle, lit while `selected`.
///
/// Its padding is what `size` leaves round the icon. A text button's would be four times as wide
/// at its sides as over it.
fn sized_button(ui: &mut egui::Ui, icon: Icon, selected: bool, size: egui::Vec2) -> Response {
    let atom = Atom::paint(egui::Vec2::splat(ICON), move |ui, args| {
        icon.paint(ui.painter(), args.rect, args.fallback_text_color);
    });
    let around = (size - egui::Vec2::splat(ICON)) / 2.0;
    let padding = std::mem::replace(&mut ui.spacing_mut().button_padding, around);
    let response = ui.add(Button::selectable(selected, atom).min_size(size));
    ui.spacing_mut().button_padding = padding;
    response
}

/// The toolbar's icons, painted as shapes instead of drawn from a font.
#[derive(Clone, Copy)]
enum Icon {
    /// A pointer.
    Select,
    /// Two arrows out of a corner, right and up, with a square between them, like Move's handles.
    Move,
    /// A ring, and another seen at a slant across it, like Rotate's.
    Rotate,
    /// Two lines out of a corner, right and up, each ending in a square, with one in the corner,
    /// like Scale's handles.
    Scale,
    /// Arrows each way.
    Pan,
    /// A circular arrow.
    Orbit,
    /// A crosshair: a ring with a line in from each side, and a dot at its middle.
    Pixel,
    /// A brush: its handle at a slant, and its tip.
    Paint,
    /// Lines across and down.
    Grid,
    /// A film camera: its body, and its lens.
    Camera,
    /// A square's outline and a circle's across its corner, like colliders' outlines.
    Colliders,
    /// A triangle pointing right, like a player's.
    Play,
    /// Two bars, like a player's.
    Pause,
    /// A ball falling onto the ground, smaller where it was.
    Simulate,
    /// A square, like a player's.
    Stop,
    /// A triangle pointing right against a bar, like a player's skip.
    Step,
    /// A disc, like a rendered ball.
    Render,
    /// A chevron pointing left, toward the grip.
    Fold,
    /// A chevron pointing right, away from the grip.
    Unfold,
}

impl Icon {
    /// Paints it in square `rect`, in `color`.
    fn paint(self, painter: &Painter, rect: Rect, color: Color32) {
        let scale = rect.width() / 16.0;
        // From the top left of a square 16 across.
        let at = |x: f32, y: f32| rect.min + vec2(x, y) * scale;
        let line = Stroke::new(1.5, color);
        let triangle = |points: [Pos2; 3]| {
            painter.add(Shape::convex_polygon(points.to_vec(), color, Stroke::NONE));
        };
        match self {
            Self::Select => {
                triangle([at(4.0, 1.5), at(4.0, 13.0), at(12.0, 9.5)]);
                painter.line_segment([at(7.5, 10.0), at(10.0, 15.0)], Stroke::new(2.5, color));
            }
            Self::Move => {
                painter.line_segment([at(3.0, 13.0), at(11.0, 13.0)], line);
                painter.line_segment([at(3.0, 13.0), at(3.0, 5.0)], line);
                triangle([at(15.0, 13.0), at(10.5, 10.5), at(10.5, 15.5)]);
                triangle([at(3.0, 1.0), at(0.5, 5.5), at(5.5, 5.5)]);
                let square = Rect::from_min_max(at(5.5, 7.5), at(8.5, 10.5));
                painter.rect_filled(square, 0.0, color);
            }
            Self::Rotate => {
                let center = at(8.0, 8.0);
                painter.circle_stroke(center, 6.5 * scale, line);
                // Seen at a slant: squashed across, like a ring about the view's up looks.
                let way = |angle: f32| vec2(libm::cosf(angle) * 2.5, libm::sinf(angle) * 6.5);
                let slant = (0..=24).map(|i| center + way(TAU * i as f32 / 24.0) * scale);
                painter.add(Shape::line(slant.collect(), line));
            }
            Self::Scale => {
                painter.line_segment([at(3.5, 12.5), at(11.0, 12.5)], line);
                painter.line_segment([at(3.5, 12.5), at(3.5, 5.0)], line);
                for (x, y) in [(13.0, 12.5), (3.5, 3.0), (3.5, 12.5)] {
                    let square = Rect::from_center_size(at(x, y), vec2(4.0, 4.0) * scale);
                    painter.rect_filled(square, 0.0, color);
                }
            }
            Self::Pan => {
                painter.line_segment([at(8.0, 4.0), at(8.0, 12.0)], line);
                painter.line_segment([at(4.0, 8.0), at(12.0, 8.0)], line);
                triangle([at(8.0, 1.0), at(5.5, 4.5), at(10.5, 4.5)]);
                triangle([at(8.0, 15.0), at(5.5, 11.5), at(10.5, 11.5)]);
                triangle([at(1.0, 8.0), at(4.5, 5.5), at(4.5, 10.5)]);
                triangle([at(15.0, 8.0), at(11.5, 5.5), at(11.5, 10.5)]);
            }
            Self::Orbit => {
                let center = at(8.0, 8.0);
                let radius = 5.5 * scale;
                let way = |angle: f32| vec2(libm::cosf(angle), libm::sinf(angle));
                // Clockwise on the screen, whose y goes down, most of the way round.
                let (from, to) = (0.35, 0.35 + 1.7 * PI);
                let arc =
                    (0..=24).map(|i| center + way(from + (to - from) * i as f32 / 24.0) * radius);
                painter.add(Shape::line(arc.collect(), line));
                // Its head, on along the circle from where it ends.
                let end = center + way(to) * radius;
                let (along, out) = (way(to + PI / 2.0) * 3.0 * scale, way(to) * 2.5 * scale);
                triangle([
                    end + along,
                    end + out - along * 0.3,
                    end - out - along * 0.3,
                ]);
            }
            Self::Pixel => {
                painter.circle_stroke(at(8.0, 8.0), 4.5 * scale, line);
                for [from, to] in [
                    [at(8.0, 0.5), at(8.0, 5.0)],
                    [at(8.0, 11.0), at(8.0, 15.5)],
                    [at(0.5, 8.0), at(5.0, 8.0)],
                    [at(11.0, 8.0), at(15.5, 8.0)],
                ] {
                    painter.line_segment([from, to], line);
                }
                painter.circle_filled(at(8.0, 8.0), 1.0 * scale, color);
            }
            Self::Paint => {
                painter.line_segment([at(14.5, 1.5), at(7.5, 8.5)], Stroke::new(2.0, color));
                let tip = [
                    at(8.5, 9.5),
                    at(6.5, 7.5),
                    at(3.0, 10.0),
                    at(1.5, 14.5),
                    at(6.0, 13.0),
                ];
                painter.add(Shape::convex_polygon(tip.to_vec(), color, Stroke::NONE));
            }
            Self::Grid => {
                let thin = Stroke::new(1.0, color);
                for i in 0..4 {
                    let t = 2.0 + 4.0 * i as f32;
                    painter.line_segment([at(t, 2.0), at(t, 14.0)], thin);
                    painter.line_segment([at(2.0, t), at(14.0, t)], thin);
                }
            }
            Self::Camera => {
                let body = [at(1.5, 4.5), at(10.0, 4.5), at(10.0, 11.5), at(1.5, 11.5)];
                painter.add(Shape::closed_line(body.to_vec(), line));
                triangle([at(10.5, 8.0), at(15.0, 4.5), at(15.0, 11.5)]);
            }
            Self::Colliders => {
                let square = Rect::from_min_max(at(1.5, 1.5), at(10.5, 10.5));
                painter.rect_stroke(square, 0.0, line, StrokeKind::Middle);
                painter.circle_stroke(at(10.5, 10.5), 4.5 * scale, line);
            }
            Self::Play => triangle([at(3.5, 2.0), at(3.5, 14.0), at(14.0, 8.0)]),
            Self::Pause => {
                for x in [3.5, 9.5] {
                    let bar = Rect::from_min_max(at(x, 2.5), at(x + 3.0, 13.5));
                    painter.rect_filled(bar, 1.0, color);
                }
            }
            Self::Step => {
                triangle([at(2.5, 2.5), at(2.5, 13.5), at(10.5, 8.0)]);
                let bar = Rect::from_min_max(at(11.0, 2.5), at(13.5, 13.5));
                painter.rect_filled(bar, 1.0, color);
            }
            Self::Simulate => {
                painter.line_segment([at(1.0, 14.5), at(15.0, 14.5)], line);
                painter.circle_filled(at(10.5, 9.5), 3.5 * scale, color);
                painter.circle_filled(at(6.0, 4.5), 1.75 * scale, color);
                painter.circle_filled(at(3.0, 2.0), 1.0 * scale, color);
            }
            Self::Stop => {
                let square = Rect::from_min_max(at(3.0, 3.0), at(13.0, 13.0));
                painter.rect_filled(square, 1.0, color);
            }
            Self::Render => {
                painter.circle_filled(at(8.0, 8.0), 6.0 * scale, color);
            }
            Self::Fold => {
                let chevron = vec![at(10.0, 4.0), at(6.0, 8.0), at(10.0, 12.0)];
                painter.add(Shape::line(chevron, line));
            }
            Self::Unfold => {
                let chevron = vec![at(6.0, 4.0), at(10.0, 8.0), at(6.0, 12.0)];
                painter.add(Shape::line(chevron, line));
            }
        }
    }
}

/// Draws the gizmo: the world's axes and a cube as `camera` sees them, without perspective.
///
/// Under them is a label of the projection and of `aligned`, the side the camera looks squarely
/// from, if any.
///
/// - A click on an axis eases the camera to look back along it, or from the other side if it
///   already does.
/// - A click on the cube or the label switches the projection.
/// - A drag orbits the camera's pivot.
pub fn gizmo(ui: &mut egui::Ui, camera: &mut OrbitCamera, aligned: Option<Side>) {
    let (rect, _) = ui.allocate_exact_size(vec2(GIZMO, GIZMO + LABEL), Sense::hover());
    let (axes, label) = rect.split_top_bottom_at_y(rect.min.y + GIZMO);
    let response = ui.interact(axes, Id::unique("gg editor gizmo"), Sense::click_and_drag());
    let center = axes.center();
    let rotation = camera.viewpoint().rotation;
    let hovered = (response.hover_pos()).and_then(|pos| hit(rotation, pos - center));
    let painter = ui.painter_at(rect);
    let visuals = ui.visuals();
    if response.hovered() || response.dragged() {
        let fill = visuals.window_fill.gamma_multiply(0.6);
        painter.circle_filled(center, GIZMO / 2.0, fill);
    }
    let balls = balls(rotation);
    let paint_ball = |ball: &Ball| {
        let at = center + ball.at;
        let color = color(ball.side);
        match letter(ball.side) {
            Some(letter) => {
                let from = center + ball.at * (CUBE / REACH);
                painter.line_segment([from, at], Stroke::new(2.0, color));
                painter.circle_filled(at, BALL, color);
                let font = FontId::proportional(11.0);
                painter.text(at, Align2::CENTER_CENTER, letter, font, Color32::BLACK);
            }
            None => {
                painter.circle_filled(at, BALL, color.gamma_multiply(0.25));
                painter.circle_stroke(at, BALL - 0.75, Stroke::new(1.5, color));
            }
        }
        if hovered == Some(Hit::Ball(ball.side)) {
            painter.circle_stroke(at, BALL + 1.5, Stroke::new(1.5, Color32::WHITE));
        }
    };
    for ball in balls.iter().filter(|ball| ball.near < 0.0) {
        paint_ball(ball);
    }
    let lit = if hovered == Some(Hit::Cube) {
        60.0
    } else {
        0.0
    };
    for (corners, facing) in faces(rotation) {
        let corners = corners.map(|corner| center + corner).to_vec();
        let fill = Color32::from_gray((50.0 + 70.0 * facing + lit) as u8);
        let edge = Stroke::new(1.0, Color32::from_gray(150));
        painter.add(Shape::convex_polygon(corners, fill, edge));
    }
    for ball in balls.iter().filter(|ball| ball.near >= 0.0) {
        paint_ball(ball);
    }
    if response.clicked()
        && let Some(pos) = response.interact_pointer_pos()
    {
        match hit(rotation, pos - center) {
            Some(Hit::Ball(side)) => camera.snap(side),
            Some(Hit::Cube) => camera.perspective = !camera.perspective,
            None => {}
        }
    }
    if response.dragged() {
        let by = response.drag_delta();
        camera.orbit(math::Vec2::new(by.x, by.y));
        ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
    } else if hovered.is_some() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    } else if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::Grab);
    }

    let (name, tip) = projection(camera);
    let text = match aligned {
        Some(side) => format!("{side:?} · {name}"),
        None => name.to_owned(),
    };
    let switch = ui.interact(label, Id::unique("gg editor gizmo label"), Sense::click());
    let color = if switch.hovered() {
        visuals.strong_text_color()
    } else {
        visuals.text_color()
    };
    // On a ground of its own, as the scene behind it may be as light or as dark as the text.
    let text = painter.layout_no_wrap(text, FontId::proportional(12.0), color);
    let ground = Rect::from_center_size(label.center(), vec2(text.size().x + 12.0, LABEL));
    painter.rect_filled(ground, 4.0, visuals.window_fill.gamma_multiply(0.75));
    painter.galley(ground.center() - text.size() / 2.0, text, color);
    if switch
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(tip)
        .clicked()
    {
        camera.perspective = !camera.perspective;
    }
}

/// The short name of `camera`'s projection, and the tip of a switch to the other, for the toolbar's
/// button and the gizmo's label.
fn projection(camera: &OrbitCamera) -> (&'static str, &'static str) {
    if camera.perspective {
        ("Persp", "Perspective: click for orthographic")
    } else {
        ("Ortho", "Orthographic: click for perspective")
    }
}

/// What's at a point of the gizmo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    Ball(Side),
    Cube,
}

/// One of the gizmo's axes, as the camera sees it.
#[derive(Clone, Copy, Debug)]
struct Ball {
    side: Side,
    /// Where it shows, from the gizmo's middle, in points down the screen.
    at: egui::Vec2,
    /// How far it points toward the viewer, from -1 to 1.
    near: f32,
}

/// The gizmo's six axes as a camera turned by `rotation` sees them, the furthest first.
fn balls(rotation: Quat) -> [Ball; 6] {
    let inverse = rotation.inverse();
    let mut balls = Side::ALL.map(|side| {
        let axis = inverse * side.axis();
        Ball {
            side,
            at: vec2(axis.x, -axis.y) * REACH,
            near: axis.z,
        }
    });
    balls.sort_by(|a, b| a.near.total_cmp(&b.near));
    balls
}

/// The faces of the gizmo's cube that face a camera turned by `rotation`.
/// Each gives its corners, from the gizmo's middle in points down the screen, and how squarely it
/// faces the camera, from 0 to 1.
fn faces(rotation: Quat) -> impl Iterator<Item = ([egui::Vec2; 4], f32)> {
    let inverse = rotation.inverse();
    Side::ALL.into_iter().filter_map(move |side| {
        let facing = (inverse * side.axis()).z;
        if facing <= 0.0 {
            return None;
        }
        let (across, down) = side.axis().any_orthonormal_pair();
        let corners = [(1.0, 1.0), (1.0, -1.0), (-1.0, -1.0), (-1.0, 1.0)].map(|(a, b)| {
            let corner = inverse * ((side.axis() + across * a + down * b) * CUBE);
            vec2(corner.x, -corner.y)
        });
        Some((corners, facing))
    })
}

/// What's at `at`, from the gizmo's middle in points down the screen, for a camera turned by
/// `rotation`.
///
/// It tries the balls in front of the cube, the nearest first, then the cube, then the balls behind
/// it.
fn hit(rotation: Quat, at: egui::Vec2) -> Option<Hit> {
    let balls = balls(rotation);
    let on = |ball: &&Ball| (ball.at - at).length() <= BALL;
    let (front, back): (Vec<&Ball>, Vec<&Ball>) = balls.iter().rev().partition(|b| b.near >= 0.0);
    if let Some(ball) = front.into_iter().find(on) {
        return Some(Hit::Ball(ball.side));
    }
    if faces(rotation).any(|(corners, _)| inside(&corners, at)) {
        return Some(Hit::Cube);
    }
    back.into_iter().find(on).map(|ball| Hit::Ball(ball.side))
}

/// Whether `at` is in the convex polygon `corners`, wound either way.
fn inside(corners: &[egui::Vec2; 4], at: egui::Vec2) -> bool {
    let crosses = (0..4).map(|i| {
        let (a, b) = (corners[i], corners[(i + 1) % 4]);
        (b - a).x * (at - a).y - (b - a).y * (at - a).x
    });
    let (mut left, mut right) = (false, false);
    for cross in crosses {
        left |= cross > 0.0;
        right |= cross < 0.0;
    }
    !(left && right)
}

/// The color of `side`'s axis, as the grid draws it: X red, Y green, Z blue.
fn color(side: Side) -> Color32 {
    let linear = match side {
        Side::Right | Side::Left => grid::RED,
        Side::Top | Side::Bottom => grid::GREEN,
        Side::Front | Side::Back => grid::BLUE,
    };
    Rgba::from_rgb(linear.x, linear.y, linear.z).into()
}

/// The letter on a positive axis's ball. A negative axis's ball has none.
fn letter(side: Side) -> Option<&'static str> {
    match side {
        Side::Right => Some("X"),
        Side::Top => Some("Y"),
        Side::Front => Some("Z"),
        _ => None,
    }
}

/// Names `name`, what's under the cursor, at `view`'s bottom left, as a [`label`].
pub fn name_hovered(egui: &egui::Context, view: &Response, name: String) {
    label(egui, view, Align2::LEFT_BOTTOM, name, TextStyle::Body);
}

/// Shows `text` in `style` at `corner` of `view`, framed like the toolbar. It paints on the view's
/// own layer, over the world and the handles, so the cursor over it is still over the view.
pub fn label(
    egui: &egui::Context,
    view: &Response,
    corner: Align2,
    text: String,
    style: TextStyle,
) {
    let painter = egui.layer_painter(view.layer_id).with_clip_rect(view.rect);
    let global = egui.global_style();
    let color = global.visuals.text_color();
    let galley = painter.layout_no_wrap(text, style.resolve(&global), color);
    let frame = text_panel(&global.visuals);
    let margin = frame.total_margin();
    let at = corner.pos_in_rect(&view.rect.shrink(INSET));
    let outer = corner.anchor_size(at, galley.size() + margin.sum());
    let inner = outer - margin;
    painter.add(frame.paint(inner));
    painter.galley(inner.min, galley, color);
}

/// The Pixel tool's text for `answer`, or a note that it waits while `None`.
///
/// The text has a line per part, named like the view's list names them. Numbers are as [`Pixel`]
/// says: values and colors linear, and light as the view's sRGB bytes. It shows `-` outside the
/// view.
pub fn pixel_text(answer: Option<&Result<Pixel, Failure>>) -> String {
    let read = match answer {
        None => return "PixelReading…".to_owned(),
        Some(Err(Failure { code, message, .. })) => {
            return format!("Pixel failed: [{code}] {message}");
        }
        Some(Ok(read)) => read,
    };
    let none = || "-".to_owned();
    let color = |color: Option<[f64; 3]>| {
        color.map_or_else(none, |[r, g, b]| format!("{r:.3} {g:.3} {b:.3}"))
    };
    let value = |value: Option<f64>| value.map_or_else(none, |value| format!("{value:.3}"));
    let light =
        |light: Option<[u8; 3]>| light.map_or_else(none, |[r, g, b]| format!("{r} {g} {b}"));
    let entity = match (&read.entity.name, &read.entity.id) {
        (Some(name), Some(id)) => format!("{name} ({id})"),
        (None, Some(id)) => id.clone(),
        _ => none(),
    };
    let [x, y] = read.at;
    let lines = [
        ("Pixel", format!("{x:.0} {y:.0}")),
        ("Base color", color(read.base_color)),
        ("Normal", color(read.normal)),
        ("Vertex normal", color(read.vertex_normal)),
        ("Metallic", value(read.metallic)),
        ("Roughness", value(read.roughness)),
        ("AO", value(read.occlusion)),
        ("Emissive", color(read.emissive)),
        ("Specular color", color(read.specular_color)),
        ("Direct light", light(read.direct_light)),
        ("Sky light", light(read.sky_light)),
        ("Reflection", light(read.reflection)),
        ("Diffuse light", light(read.diffuse_light)),
        ("Specular light", light(read.specular_light)),
        (
            "Depth",
            (read.depth).map_or_else(none, |depth| format!("{depth:.3e}")),
        ),
        ("Distance", value(read.distance)),
        ("Entity", entity),
    ];
    let mut text: String = (lines.iter())
        .map(|(label, value)| format!("{label:<16}{value}\n"))
        .collect();
    text.push_str("Light as the view's sRGB bytes; all read from 8-bit pixels");
    text
}

/// Shows [`pixel_text`]'s `text` beside pixel `at`, in points, kept inside `view`.
/// A ring goes round the pixel. Both paint on the view's own layer, like a [`label`].
pub fn pixel_readout(egui: &egui::Context, view: &Response, at: Pos2, text: String) {
    let painter = egui.layer_painter(view.layer_id).with_clip_rect(view.rect);
    let global = egui.global_style();
    let color = global.visuals.text_color();
    painter.circle_stroke(
        at,
        5.0,
        Stroke::new(1.5, global.visuals.selection.stroke.color),
    );
    let galley = painter.layout_no_wrap(text, TextStyle::Monospace.resolve(&global), color);
    let frame = text_panel(&global.visuals);
    let margin = frame.total_margin();
    let size = galley.size() + margin.sum();
    // Below and to the right of the pixel, moved back inside the view where it would leave it.
    let room = view.rect.shrink(INSET);
    let min = (at + vec2(12.0, 12.0)).min(room.max - size).max(room.min);
    let inner = Rect::from_min_size(min, size) - margin;
    painter.add(frame.paint(inner));
    painter.galley(inner.min, galley, color);
}

/// Outlines `view` inside its edges in the selection's color, like egui lights drop zones.
///
/// The outline shows while an asset from the Assets panel is held over the view, and in Play while
/// the view has the keys, which go to the game. It's painted on the view's own layer.
pub fn outline_view(egui: &egui::Context, view: &Response) {
    let painter = egui.layer_painter(view.layer_id).with_clip_rect(view.rect);
    let color = egui.global_style().visuals.selection.stroke.color;
    painter.rect_stroke(view.rect, 0.0, Stroke::new(2.0, color), StrokeKind::Inside);
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use egui::{Modifiers, PointerButton, RawInput, UiBuilder, pos2};

    use super::*;
    use gg_engine::math::{EulerRot, Vec3};

    /// From the front, as the camera starts.
    const FRONT: Quat = Quat::IDENTITY;

    #[test]
    fn from_the_front_x_is_right_y_up_and_z_nearest() {
        let balls = balls(FRONT);
        let nearest = balls[5];
        assert_eq!(nearest.side, Side::Front);
        assert!(nearest.at.length() < 1e-5);
        let at = |side| balls.iter().find(|ball| ball.side == side).unwrap().at;
        assert!((at(Side::Right) - vec2(REACH, 0.0)).length() < 1e-4);
        assert!((at(Side::Top) - vec2(0.0, -REACH)).length() < 1e-4);
        // Only its front face faces the viewer, squarely.
        let faces: Vec<_> = faces(FRONT).collect();
        assert_eq!(faces.len(), 1);
        assert!((faces[0].1 - 1.0).abs() < 1e-6);
    }

    #[test]
    fn a_click_hits_the_balls_in_front_then_the_cube_then_the_balls_behind() {
        for (rotation, at, want) in [
            // The nearer of the two balls in the middle.
            (FRONT, vec2(0.0, 0.0), Some(Hit::Ball(Side::Front))),
            (
                Quat::from_rotation_y(PI),
                vec2(0.0, 0.0),
                Some(Hit::Ball(Side::Back)),
            ),
            // The cube's corner, clear of the ball in front of it.
            (FRONT, vec2(9.0, 9.0), Some(Hit::Cube)),
            (FRONT, vec2(REACH, 0.0), Some(Hit::Ball(Side::Right))),
            (FRONT, vec2(0.0, REACH), Some(Hit::Ball(Side::Bottom))),
            (FRONT, vec2(30.0, 30.0), None),
        ] {
            assert_eq!(hit(rotation, at), want, "{rotation} at {at:?}");
        }
        // Turned a little to the right, -Z's ball shows on the cube's right face, which hides the
        // ball.
        let turned = Quat::from_rotation_y(0.2);
        let back = balls(turned)
            .into_iter()
            .find(|ball| ball.side == Side::Back)
            .unwrap();
        assert!((back.at - vec2(9.0, 0.0)).length() < BALL);
        assert_eq!(hit(turned, vec2(9.0, 0.0)), Some(Hit::Cube));
    }

    /// Runs passes of the gizmo at (100, 100): the pointer moves to `from`, presses, moves to `to`
    /// and lets go.
    ///
    /// That's a click where `from` and `to` are the same, and a drag where they're further apart
    /// than a click goes.
    fn press(camera: &mut OrbitCamera, from: Pos2, to: Pos2) {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 400.0));
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let moved = egui::Event::PointerMoved;
        for event in [
            moved(from),
            button(from, true),
            moved(to),
            button(to, false),
        ] {
            let input = RawInput {
                screen_rect: Some(screen),
                events: vec![event],
                ..RawInput::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                let place = Rect::from_min_size(pos2(100.0, 100.0), vec2(200.0, 200.0));
                ui.scope_builder(UiBuilder::new().max_rect(place), |ui| {
                    gizmo(ui, camera, None);
                });
            });
            // As the renderer would have.
            output.textures_delta.clear();
        }
    }

    fn click(camera: &mut OrbitCamera, at: Pos2) {
        press(camera, at, at);
    }

    #[test]
    fn clicking_an_axis_snaps_and_the_cube_or_the_label_switch_the_projection() {
        let middle = pos2(100.0, 100.0) + vec2(GIZMO, GIZMO) / 2.0;
        let mut camera = OrbitCamera::new();
        click(&mut camera, middle + vec2(REACH, 0.0));
        camera.update(Duration::from_secs(1));
        let forward = camera.viewpoint().rotation * Vec3::NEG_Z;
        assert_eq!(Side::facing(forward), Some(Side::Right), "{forward}");

        let mut camera = OrbitCamera::new();
        click(&mut camera, middle + vec2(9.0, 9.0));
        assert!(camera.perspective);
        click(&mut camera, middle + vec2(0.0, GIZMO / 2.0 + LABEL / 2.0));
        assert!(!camera.perspective);
    }

    #[test]
    fn dragging_it_orbits_the_pivot_as_far_as_the_drag_goes() {
        let middle = pos2(100.0, 100.0) + vec2(GIZMO, GIZMO) / 2.0;
        let mut camera = OrbitCamera::new();
        // Far enough in one move that egui counts all of it as the drag's.
        press(&mut camera, middle, middle + vec2(20.0, 10.0));
        let mut orbited = OrbitCamera::new();
        orbited.orbit(math::Vec2::new(20.0, 10.0));
        let (seen, want) = (camera.viewpoint(), orbited.viewpoint());
        assert!(
            seen.rotation.abs_diff_eq(want.rotation, 1e-6),
            "{} against {}",
            seen.rotation,
            want.rotation
        );
        assert!(seen.position.abs_diff_eq(want.position, 1e-5));
    }

    /// A pass of `toolbar` over `view`, placed as [`DevUi::over_view`](gg_engine::DevUi::over_view)
    /// places it, with `events`. Returns its grip's middle.
    fn show_toolbar(
        ctx: &egui::Context,
        toolbar: &mut Toolbar,
        view: Rect,
        events: Vec<egui::Event>,
    ) -> Pos2 {
        let input = RawInput {
            screen_rect: Some(view),
            events,
            ..RawInput::default()
        };
        let mut grip = None;
        let mut output = ctx.run_ui(input, |ui| {
            let offset = toolbar.place(ui.ctx(), view);
            egui::Area::new(Id::unique("gg editor test toolbar"))
                .fixed_pos(view.min + egui::Vec2::splat(INSET) + offset)
                .constrain_to(view)
                .show(ui.ctx(), |ui| toolbar.show(ui, &mut OrbitCamera::new()));
            // Read before the pass ends. After it ends, egui reads the pass before.
            grip = ui.ctx().read_response(grip_id());
        });
        output.textures_delta.clear();
        grip.expect("it shows").rect.center()
    }

    #[test]
    fn dragging_the_grip_moves_the_toolbar_with_the_pointer_within_the_view() {
        let ctx = egui::Context::default();
        // Wider than the toolbar, which has no room to move in a view as wide as it is.
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 400.0));
        let mut toolbar = Toolbar::default();
        // The first pass sizes it.
        show_toolbar(&ctx, &mut toolbar, view, Vec::new());
        let grip = show_toolbar(&ctx, &mut toolbar, view, Vec::new());
        let moved = egui::Event::PointerMoved;
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        show_toolbar(
            &ctx,
            &mut toolbar,
            view,
            vec![moved(grip), button(grip, true)],
        );
        // In the pass the pointer moves in.
        let by = vec2(100.0, 50.0);
        let shown = show_toolbar(&ctx, &mut toolbar, view, vec![moved(grip + by)]);
        assert_eq!(shown, grip + by);
        // Past the view's far corner, it stops as far in from it as from the top left.
        show_toolbar(&ctx, &mut toolbar, view, vec![moved(pos2(5000.0, 5000.0))]);
        let far = toolbar.placement.offset + toolbar.placement.size;
        let room = view.size() - egui::Vec2::splat(2.0 * INSET);
        assert!((far - room).length() < 1e-3, "{far:?} in {room:?}");
        // Back, it's where the pointer holds it again.
        let shown = show_toolbar(&ctx, &mut toolbar, view, vec![moved(grip + by)]);
        assert_eq!(shown, grip + by);
        // Let go, it stays, and is saved where it is.
        assert!(!toolbar.placement.changed, "while dragged");
        show_toolbar(&ctx, &mut toolbar, view, vec![button(grip + by, false)]);
        assert!(toolbar.placement.changed, "let go");
        let shown = show_toolbar(&ctx, &mut toolbar, view, vec![moved(grip)]);
        assert_eq!(shown, grip + by);
        // In a smaller view it shows further in. Once the view is as big again, it's where it was.
        let smaller = Rect::from_min_size(Pos2::ZERO, vec2(700.0, 60.0));
        let shown = show_toolbar(&ctx, &mut toolbar, smaller, Vec::new());
        assert!(
            shown.x < grip.x + by.x && shown.y < grip.y + by.y,
            "{shown:?}"
        );
        let shown = show_toolbar(&ctx, &mut toolbar, view, Vec::new());
        assert_eq!(shown, grip + by);
    }

    /// Where a row would run under the gizmo, the toolbar takes two, and shows whole left of it.
    #[test]
    fn a_toolbar_too_wide_for_the_view_takes_two_rows_clear_of_the_gizmo() {
        let ctx = egui::Context::default();
        let mut toolbar = Toolbar::default();
        for (width, rows) in [(1200.0, 1.0), (700.0, 2.0), (1200.0, 1.0)] {
            let view = Rect::from_min_size(Pos2::ZERO, vec2(width, 400.0));
            // The first pass finds how wide a row is.
            show_toolbar(&ctx, &mut toolbar, view, Vec::new());
            show_toolbar(&ctx, &mut toolbar, view, Vec::new());
            let size = toolbar.placement.size;
            assert_eq!((size.y / BUTTON).floor(), rows, "{size:?} in {width}");
            let gizmo = view.max.x - INSET - GIZMO;
            assert!(INSET + size.x <= gizmo - INSET, "{size:?} in {width}");
        }
    }

    /// What a click of title bar control `i` (Play, Simulate, Stop, Step, Render) asks, for
    /// `current`, `paused` and `traced`. It runs a pass each to move, press and let go, with the
    /// controls from (10, 10).
    fn click_control(current: Mode, paused: bool, traced: bool, i: usize) -> Option<Clicked> {
        let ctx = egui::Context::default();
        let [width, height] = RUN.into();
        let apart = if i == 4 { RENDER_APART } else { 0.0 };
        let across = i as f32 * (width + RUN_APART) + apart + width / 2.0;
        let at = pos2(10.0 + across, 10.0 + height / 2.0);
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let mut clicked = None;
        for event in [egui::Event::PointerMoved(at), button(true), button(false)] {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 100.0))),
                events: vec![event],
                ..RawInput::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                let place = Rect::from_min_size(pos2(10.0, 10.0), vec2(300.0, height));
                let row = UiBuilder::new()
                    .max_rect(place)
                    .layout(egui::Layout::left_to_right(egui::Align::Center));
                let run = |ui: &mut egui::Ui| show_run(ui, current, paused, traced, false);
                let shown = ui.scope_builder(row, run);
                clicked = clicked.or(shown.inner);
            });
            output.textures_delta.clear();
        }
        clicked
    }

    /// The run controls work like other editors'.
    ///
    /// - Stopped: Play and Simulate play, Stop is off, Step steps.
    /// - Playing: Play pauses, Simulate switches cameras, Stop stops, Step is off.
    /// - Paused: Play resumes, Step steps.
    ///
    /// Render switches paths traced on and off throughout.
    #[test]
    fn the_title_bars_controls_play_pause_stop_step_and_render_as_the_game_runs() {
        use Clicked::{Pause, Render, Resume, Step, To};
        let stopped = [
            Some(To(Mode::Play)),
            Some(To(Mode::Simulate)),
            None,
            Some(Step),
        ];
        for (current, paused, expected) in [
            (Mode::Edit, false, stopped),
            (Mode::Edit, true, stopped),
            (
                Mode::Play,
                false,
                [
                    Some(Pause),
                    Some(To(Mode::Simulate)),
                    Some(To(Mode::Edit)),
                    None,
                ],
            ),
            (
                Mode::Play,
                true,
                [
                    Some(Resume),
                    Some(To(Mode::Simulate)),
                    Some(To(Mode::Edit)),
                    Some(Step),
                ],
            ),
            (
                Mode::Simulate,
                false,
                [
                    Some(Pause),
                    Some(To(Mode::Play)),
                    Some(To(Mode::Edit)),
                    None,
                ],
            ),
        ] {
            let clicked = [0, 1, 2, 3].map(|i| click_control(current, paused, false, i));
            assert_eq!(clicked, expected, "{current:?}, paused {paused}");
            let rendered = [false, true].map(|traced| click_control(current, paused, traced, 4));
            assert_eq!(rendered, [Some(Render(true)), Some(Render(false))]);
        }
    }

    /// Play-only edits show only while the game plays, after Render. A click turns them on, or
    /// off while lit.
    #[test]
    fn play_only_edits_switch_only_while_the_game_plays() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 100.0));
        // A pass of the controls with `events`: where the switch's label shows, and the click.
        let pass = |current, play_only, events| {
            let input = RawInput {
                screen_rect: Some(screen),
                events,
                ..RawInput::default()
            };
            let mut clicked = None;
            let mut output = ctx.run_ui(input, |ui| {
                ui.horizontal(|ui| {
                    clicked = show_run(ui, current, false, false, play_only);
                });
            });
            output.textures_delta.clear();
            let label = output
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) if text.galley.text() == "Play-only edits" => {
                        Some(text.visual_bounding_rect().center())
                    }
                    _ => None,
                });
            (label, clicked)
        };
        assert_eq!(pass(Mode::Edit, false, Vec::new()).0, None, "stopped");
        for current in [Mode::Play, Mode::Simulate] {
            for play_only in [false, true] {
                let (label, _) = pass(current, play_only, Vec::new());
                let at = label.expect("shown while the game plays");
                let button = |pressed| egui::Event::PointerButton {
                    pos: at,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                };
                let mut clicked = None;
                for event in [egui::Event::PointerMoved(at), button(true), button(false)] {
                    clicked = clicked.or(pass(current, play_only, vec![event]).1);
                }
                assert_eq!(clicked, Some(Clicked::PlayOnly(!play_only)), "{current:?}");
            }
        }
    }

    /// Runs a pass of `toolbar` with `events`, and returns what it drew.
    /// The toolbar is at the top left of a 1400 by 800 point view, tall enough for the view's list.
    fn toolbar_pass(
        ctx: &egui::Context,
        toolbar: &mut Toolbar,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 800.0));
        let input = RawInput {
            screen_rect: Some(view),
            events,
            ..RawInput::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            egui::Area::new(Id::unique("gg editor test toolbar"))
                .fixed_pos(view.min + egui::Vec2::splat(INSET))
                .show(ui.ctx(), |ui| toolbar.show(ui, &mut OrbitCamera::new()));
        });
        output.textures_delta.clear();
        output
    }

    /// Clicks `toolbar` at `at` over three passes: move, press, let go. Returns what the last drew.
    fn click_toolbar(ctx: &egui::Context, toolbar: &mut Toolbar, at: Pos2) -> egui::FullOutput {
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        toolbar_pass(ctx, toolbar, vec![egui::Event::PointerMoved(at)]);
        toolbar_pass(ctx, toolbar, vec![button(true)]);
        toolbar_pass(ctx, toolbar, vec![button(false)])
    }

    /// The middle of where `output` drew `text`, a text of its own, if it did.
    fn text_at(output: &egui::FullOutput, text: &str) -> Option<Pos2> {
        output
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                Shape::Text(shape) if shape.galley.text() == text => {
                    Some(shape.pos + shape.galley.rect.center().to_vec2())
                }
                _ => None,
            })
    }

    /// The Passes button opens the passes, each ticked while drawn.
    ///
    /// A click leaves a pass out, and the list stays open. The passes left out are kept in the
    /// game's order. Another click draws the pass again. Draw all draws them all. The button counts
    /// those left out.
    #[test]
    fn the_passes_list_leaves_passes_out_and_draws_them_all_again() {
        let ctx = egui::Context::default();
        let mut toolbar = Toolbar::default();
        // Each pass after the first that shows the toolbar, then the list, which only sizes them.
        let drawn = [(); 2].map(|()| toolbar_pass(&ctx, &mut toolbar, Vec::new()));
        let button = text_at(&drawn[1], "Passes").expect("the button");
        click_toolbar(&ctx, &mut toolbar, button);
        let opened = toolbar_pass(&ctx, &mut toolbar, Vec::new());
        let [shadows, reflections, all] =
            ["Shadows", "Reflections", "Draw all"].map(|text| text_at(&opened, text).expect(text));
        click_toolbar(&ctx, &mut toolbar, shadows);
        click_toolbar(&ctx, &mut toolbar, reflections);
        assert_eq!(toolbar.skip, [Pass::Reflections, Pass::Shadows]);
        let listed = toolbar_pass(&ctx, &mut toolbar, Vec::new());
        assert!(text_at(&listed, "Passes: 2 off").is_some(), "counted");
        click_toolbar(&ctx, &mut toolbar, reflections);
        assert_eq!(toolbar.skip, [Pass::Shadows], "drawn again");
        click_toolbar(&ctx, &mut toolbar, all);
        assert_eq!(toolbar.skip, [], "all drawn again");
    }

    /// The view's list asks for the game's images when the pointer comes over it, and again when it
    /// opens.
    ///
    /// It lists the images after the parts, by label or name, and shows the one clicked. Where the
    /// game refused, it says why there are none.
    #[test]
    fn the_list_shows_the_images_the_game_lists() {
        let ctx = egui::Context::default();
        let mut toolbar = Toolbar::default();
        let drawn = [(); 2].map(|()| toolbar_pass(&ctx, &mut toolbar, Vec::new()));
        let list = text_at(&drawn[1], "Lit").expect("the list");
        toolbar_pass(&ctx, &mut toolbar, vec![egui::Event::PointerMoved(list)]);
        assert!(
            std::mem::take(&mut toolbar.ask_images),
            "asked as the pointer comes"
        );
        toolbar_pass(&ctx, &mut toolbar, Vec::new());
        assert!(!toolbar.ask_images, "once while it's over the list");
        toolbar.images = vec![
            FrameImage {
                name: "view depth".to_owned(),
                kind: ImageKind::Depth,
                size: [64, 32],
            },
            FrameImage {
                name: "bloom 1".to_owned(),
                kind: ImageKind::Hdr,
                size: [32, 16],
            },
        ];
        // A pass for the list to size its longer scroll, then one that draws it all.
        click_toolbar(&ctx, &mut toolbar, list);
        assert!(std::mem::take(&mut toolbar.ask_images), "asked as it opens");
        let opened = toolbar_pass(&ctx, &mut toolbar, Vec::new());
        assert!(text_at(&opened, "Depth").is_some(), "by its label");
        let bloom = text_at(&opened, "bloom 1").expect("by its name");
        click_toolbar(&ctx, &mut toolbar, bloom);
        assert_eq!(
            toolbar.view_mode,
            Some(ViewMode::Image("bloom 1".to_owned()))
        );
        toolbar.images.clear();
        toolbar.images_refused = Some("[api.unknown_method] no `images`".to_owned());
        let drawn = toolbar_pass(&ctx, &mut toolbar, Vec::new());
        let list = text_at(&drawn, "bloom 1").expect("the list, showing its image");
        click_toolbar(&ctx, &mut toolbar, list);
        let opened = toolbar_pass(&ctx, &mut toolbar, Vec::new());
        let why = "No images listed: [api.unknown_method] no `images`";
        assert!(text_at(&opened, why).is_some(), "says why");
    }

    /// The Pixel numbers: waiting, why it failed, or a line per part.
    ///
    /// Values and colors show to three places, light as bytes, and depth as an exponent. `-` stands
    /// for none, and the entity shows by name and ID.
    #[test]
    fn a_readings_numbers_read_as_the_list_names_them() {
        assert_eq!(pixel_text(None), "PixelReading…");
        let failed = Err(Failure::new("api.no_view", "no view"));
        assert_eq!(
            pixel_text(Some(&failed)),
            "Pixel failed: [api.no_view] no view"
        );
        let text = pixel_text(Some(&Ok(crate::tests::pixel([300.0, 200.0]))));
        for line in [
            "Pixel           300 200",
            "Base color      0.500 0.250 1.000",
            "Metallic        0.250",
            "Specular color  0.155 0.092 0.280",
            "Direct light    12 30 40",
            "Specular light  4 6 8",
            "Depth           2.441e-4",
            "Distance        -",
            "Entity          Crate (2b7e151628aed2a6)",
        ] {
            assert!(text.lines().any(|got| got == line), "{line:?} in:\n{text}");
        }
    }

    /// The view's list names each part by its label, on the closed list too while shown.
    #[test]
    fn the_list_names_what_the_view_shows() {
        let ctx = egui::Context::default();
        for (view_mode, label) in [
            (ViewMode::SpecularColor, "Specular color"),
            (ViewMode::BounceLight, "Bounce light"),
            (ViewMode::DiffuseLight, "Diffuse light"),
            (ViewMode::SpecularLight, "Specular light"),
            (ViewMode::TracedReflection, "Traced reflection"),
            (ViewMode::ReflectionRays, "Reflection rays"),
        ] {
            let mut toolbar = Toolbar {
                view_mode: Some(view_mode),
                ..Toolbar::default()
            };
            let drawn = [(); 2].map(|()| toolbar_pass(&ctx, &mut toolbar, Vec::new()));
            assert!(text_at(&drawn[1], label).is_some(), "{label}");
        }
    }

    /// The toolbar's place and fold read back. Any part of a file that doesn't read is left as it
    /// starts.
    #[test]
    fn where_the_toolbar_is_and_whether_it_s_folded_read_back() {
        let placement = Placement {
            offset: vec2(120.5, 40.0),
            folded: true,
            ..Placement::default()
        };
        assert_eq!(
            Placement::parse(&placement.text()).expect("read"),
            placement
        );
        let partly = Placement::parse(r#"{"offset": [1, "a"], "folded": true}"#).expect("read");
        let folded = Placement {
            folded: true,
            ..Placement::default()
        };
        assert_eq!(partly, folded);
        assert!(Placement::parse("not json").is_err());
    }

    #[test]
    fn its_axes_follow_the_camera_s_turn() {
        // Looking down from above and turned, as the camera's own Euler angles turn it.
        let rotation = Quat::from_euler(EulerRot::YXZ, 0.0, -PI / 2.0, 0.0);
        let balls = balls(rotation);
        assert_eq!(balls[5].side, Side::Top);
        let front = balls.iter().find(|ball| ball.side == Side::Front).unwrap();
        // The world's front, toward the viewer from above, is down the screen.
        assert!(
            (front.at - vec2(0.0, REACH)).length() < 1e-4,
            "{:?}",
            front.at
        );
    }
}
