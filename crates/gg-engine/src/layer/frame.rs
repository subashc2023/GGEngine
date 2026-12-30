//! What a frame draws: the view's settings, the layers' draws and picks, and its render data.

use std::mem;

use bytemuck::NoUninit;
use gg_core::math::{DVec3, Mat4, Quat, Vec2, Vec3, Vec4};
use gg_renderer::{
    Antialiasing, Circle, ColorGrading, Lens, Line, MAX_PICKS, MIN_RENDER_SCALE, Mesh, Projection,
    Shader, Shaders, Sprite, Tonemapper, Viewpoint, Viewport,
};
use gg_world::WorldInternal;
use tracing::warn;

#[cfg(feature = "dev")]
use super::Outlining;
use super::{Context, LookMotion, Pick, Seer};
#[cfg(doc)]
use crate::audio::Place;
use crate::camera;
use crate::camera::Camera;
use crate::canvas::{self, CANVAS_HEIGHT, Canvas};
#[cfg(feature = "dev")]
use crate::cells::{CellState, WorldCellsInternal};
use crate::codes;
#[cfg(feature = "dev")]
use crate::debug_overlays::{self, Overlay};
use crate::draw;
use crate::environment;
#[cfg(doc)]
use crate::environment::Environment;
use crate::font::{Align, TextStyle};
use crate::game_ui::{self, GameUi};
use crate::grid::{self, Plane};
use crate::interpolation::DrawnTransforms;
use crate::light::{FrustumPlanes, LightQuery};
#[cfg(doc)]
use crate::navigation::{NavAgent, NavMeshVolume, NavMeshVolume2D};
#[cfg(doc)]
use crate::physics::{
    BoxCollider3D, CapsuleCollider3D, CircleCollider2D, RigidBody3D, SphereCollider3D,
};
use crate::render_thread::Extracted;
#[cfg(doc)]
use crate::{BoxCollider2D, Input, RigidBody2D, Transform};
use crate::{EntityId, MeshDraw, Panel};

impl Context {
    /// The color each frame clears to, in linear RGBA.
    pub fn clear_color(&self) -> [f32; 4] {
        self.view.clear_color
    }

    /// Sets the color each frame clears to, in linear RGBA.
    pub fn set_clear_color(&mut self, color: [f32; 4]) {
        self.view.clear_color = color;
    }

    /// The antialiasing a layer set for the game's view, if any: see
    /// [`set_antialiasing`](Self::set_antialiasing).
    pub fn antialiasing(&self) -> Option<Antialiasing> {
        self.view.antialiasing
    }

    /// Sets the game's view's antialiasing from this frame on.
    ///
    /// The setting overrides the world's [`Environment`], and applies without one too. `None`
    /// returns to the environment's. Like a player's display settings, it's the run's own. No
    /// hash, scene, snapshot or recording holds it, so lockstep peers choosing differently, and
    /// their replays, are unaffected.
    pub fn set_antialiasing(&mut self, antialiasing: Option<Antialiasing>) {
        self.view.antialiasing = antialiasing;
    }

    /// The share of the game's view's pixels rendered across and down: see
    /// [`set_render_scale`](Self::set_render_scale).
    pub fn render_scale(&self) -> f32 {
        self.view.render_scale
    }

    /// Whether the last frame saw through a camera's [`PixelArt`](crate::PixelArt), which fits it
    /// to the view's pixels.
    pub(crate) fn sees_pixel_art(&self) -> bool {
        let Some((Seer::Camera(camera), false)) = self.view.seer else {
            return false;
        };
        camera::pixel_art(&self.world, camera).is_some_and(|art| art.texels_per_unit > 0.0)
    }

    /// Renders the game's view at `scale` of its pixels across and down from this frame on.
    ///
    /// `scale` is from [`MIN_RENDER_SCALE`] to 1, and the render is upscaled to the view's size,
    /// like a game's graphics settings do. 1 renders every pixel. A run starts at 1, or where it
    /// opens its menus, at the scale of the player's settings
    /// ([`PlayerSettings::render_scale`](crate::PlayerSettings::render_scale)), and
    /// `--render-scale` holds over both. The GPU's work on most of a frame shrinks with the scale's
    /// square. The game's UI, picks and captures keep the view's own pixels, as
    /// [`RenderData::render_scale`](gg_renderer::RenderData::render_scale) says. Like
    /// [`set_antialiasing`](Self::set_antialiasing), the scale is the run's own.
    ///
    /// # Panics
    ///
    /// - If `scale` is outside [`MIN_RENDER_SCALE`] to 1, or not a number.
    pub fn set_render_scale(&mut self, scale: f32) {
        assert!(
            (MIN_RENDER_SCALE..=1.0).contains(&scale),
            "a render scale is from {MIN_RENDER_SCALE} to 1, not {scale}"
        );
        self.view.render_scale = scale;
        self.ui.front.scales = false;
    }

    /// The view pixels per world unit below which root sprites draw as a map: see
    /// [`set_map_view`](Self::set_map_view).
    pub fn map_view(&self) -> Option<f32> {
        self.drawing.scratch.map.below
    }

    /// Draws root sprites as a map from this frame on, in views showing fewer than `below` view
    /// pixels per world unit. `None`, the default, draws them one by one at any zoom.
    ///
    /// - Only views seen straight down without perspective show the map, because only they cull
    ///   sprites by chunk.
    /// - The map is of the sprites of tables whose only drawing is root sprites. It draws each
    ///   chunk of 32 by 32 units as an image of a texel a unit, colored by the topmost sprite over
    ///   each texel's middle: by its color and [`Tint`](crate::Tint), not its texture or light. A
    ///   chunk's image is drawn again only when a sprite in it joins, leaves or changes.
    /// - The map draws after the world's other blended draws, with no entity's ID, so picks find
    ///   nothing on it.
    /// - Like [`set_render_scale`](Self::set_render_scale), the setting is the run's own.
    pub fn set_map_view(&mut self, below: Option<f32>) {
        self.drawing.scratch.map.below = below;
    }

    /// The viewpoint a layer set for this frame, if any.
    pub fn viewpoint(&self) -> Option<Viewpoint> {
        self.view.viewpoint
    }

    /// Sets where the game's view sees the world from this frame.
    ///
    /// Frames where no layer sets a viewpoint use the primary entity with a [`Camera`] and a
    /// [`Transform`], else [`Viewpoint::default`]. A projection that can't project (see
    /// [`Projection`]) is drawn as the last projection that could, or the default's, and warns
    /// once (`camera.bad_projection`).
    pub fn set_viewpoint(&mut self, viewpoint: Viewpoint) {
        self.view.viewpoint = Some(viewpoint);
    }

    /// Marks the next frame's view as a cut: the camera jumped there, rather than moved.
    ///
    /// Call it as a layer jumps the [`set_viewpoint`](Self::set_viewpoint) it sets. A tick that
    /// jumps the world's camera calls [`World::teleport`](crate::World::teleport) instead. The
    /// frame then keeps nothing of the view before it, as
    /// [`RenderData::cut`](gg_renderer::RenderData::cut) says, so TAA shows no blur of the old
    /// view. Without it, a jump is drawn as a fast move.
    ///
    /// The engine cuts on its own as the primary [`Camera`] changes, a layer starts or stops
    /// setting a viewpoint, or the projection changes kind. A tool's viewport ignores it, because
    /// that view didn't jump.
    pub fn cut_camera(&mut self) {
        self.view.camera_cut = true;
    }

    /// What every matrix and position a frame draws is relative to, in `f32`.
    ///
    /// See [`RenderData::origin`](gg_renderer::RenderData::origin). The world and the layers'
    /// draws ([`draw`](Self::draw) and the rest) are drawn from it. So what's near the view is as
    /// precise 1,000 km from the world's origin as at it, within a layer's own `f32`s.
    ///
    /// The origin is a multiple of 1,024 on each axis. It's near the previous frame's view or, in a
    /// development build, the viewport's viewpoint. It moves to the nearest multiple once the view
    /// is more than 1,024 from it on an axis. So it never moves while the view stays within 1,024
    /// of the world's origin.
    pub fn origin(&self) -> DVec3 {
        self.view.origin
    }

    /// Moves the [origin](Self::origin) to the viewport's viewpoint before the layers draw.
    ///
    /// It doesn't in a bare frame. Moving it makes a tool's far-off viewpoint as precise as later
    /// frames.
    #[cfg(feature = "dev")]
    pub(crate) fn follow_viewport(&mut self) {
        if let Some(set) = self
            .dev
            .viewport
            .viewpoint
            .filter(|_| !self.dev.viewport.bare)
        {
            self.view.origin = followed(self.view.origin, set.position);
        }
    }

    /// Nothing: a build without `dev` has no viewport.
    #[cfg(not(feature = "dev"))]
    pub(crate) fn follow_viewport(&mut self) {}

    /// Where the game's view was in the main window as the last frame was handed off.
    ///
    /// It's in physical pixels from the window's top left, like [`Input::cursor`]. The view is
    /// the main window's central area or the [`App::view_panel`](crate::App::view_panel). `None`
    /// while the view has no area (a dockspace's first frame, another tab over it) and in
    /// replays. Use it for what's presented, such as a camera keeping the point under the cursor
    /// still, not for the world.
    pub fn view(&self) -> Option<Viewport> {
        self.view.area
    }

    /// Shows `size` pixels in the game's view instead of what's drawn.
    ///
    /// The pixels show from this frame until the next call or [`hide_pixels`](Self::hide_pixels).
    /// The editor uses this to show another process's game. `fill` writes the pixels: RGBA8 rows,
    /// sRGB, tightly packed, top row first, one per view pixel from the top left. The rest of the
    /// view is the clear color. [`place_pixels`](Self::place_pixels) shows them elsewhere in the
    /// view, scaled. Meanwhile nothing drawn shows and picks find nothing.
    ///
    /// # Panics
    ///
    /// - If a side is 0 or more than [`MAX_TEXTURE_SIZE`](gg_renderer::MAX_TEXTURE_SIZE).
    pub fn show_pixels(&mut self, size: [u32; 2], fill: impl FnOnce(&mut [u8])) {
        let sides = 1..=gg_renderer::MAX_TEXTURE_SIZE;
        assert!(
            size.iter().all(|side| sides.contains(side)),
            "{size:?} pixels; each side is 1 to {} pixels",
            gg_renderer::MAX_TEXTURE_SIZE
        );
        let bytes = size[0] as usize * size[1] as usize * 4;
        self.frame.shown_bytes.resize(bytes, 0);
        fill(&mut self.frame.shown_bytes);
        self.frame.shown = Some(size);
        self.frame.shown_new = true;
    }

    /// Shows the pixels of [`show_pixels`](Self::show_pixels) placed in the view, from this frame
    /// until the next call or [`hide_pixels`](Self::hide_pixels).
    ///
    /// `Some((at, shown))` puts their top left `at` pixels from the view's, negative where they're
    /// cut off, scaled to `shown` pixels across and down. A pixel blends the four texels round it
    /// where they're scaled. `None` shows them a pixel each from the view's top left. The rest of
    /// the view is the clear color either way.
    ///
    /// # Panics
    ///
    /// - If a side of `shown` is 0.
    pub fn place_pixels(&mut self, placed: Option<([i32; 2], [u32; 2])>) {
        if let Some((_, shown)) = placed {
            assert!(shown.iter().all(|&side| side > 0), "{shown:?} shown");
        }
        self.frame.shown_placed = placed;
    }

    /// Undoes [`show_pixels`](Self::show_pixels) and [`place_pixels`](Self::place_pixels) from
    /// this frame.
    pub fn hide_pixels(&mut self) {
        self.frame.shown = None;
        self.frame.shown_new = false;
        self.frame.shown_placed = None;
    }

    /// Has the Performance panel ([`PerfPanel`](crate::PerfPanel)) show `times`.
    ///
    /// `times` is a frame of the game whose pixels this app shows, as the view's memory gives it
    /// ([`Frame::times`](gg_api::view::Frame::times)). The panel then shows the game's frames
    /// first, and this app's frames a click away. A frame with the same number as the last is
    /// skipped: it's the same times, carried by two frames.
    #[cfg(feature = "dev")]
    pub fn show_frame_times(&mut self, times: &gg_api::view::Times) {
        let (perf, last) = self.dev.game_perf.get_or_insert_default();
        if mem::replace(last, times.number) != times.number {
            perf.add_times(times);
        }
    }

    /// Asks which entity the game's view shows at `at` in this frame.
    ///
    /// `at` is in main-window physical pixels, like [`Input::cursor`]. The entity is the one
    /// whose sprite, circle, mesh or collider outline
    /// ([`set_colliders_shown`](Self::set_colliders_shown)) is on top there.
    ///
    /// Returns the ticket for [`picked`](Self::picked). Returns `None` after 64 picks in a frame,
    /// which is as many as a frame reads back. The answer arrives four frames later, about 67 ms at
    /// 60 Hz. The main thread runs a frame ahead of the render thread, and the GPU finishes the
    /// render thread's readback two frames after.
    ///
    /// The answer is `None` where a layer's own draw ([`draw`](Self::draw) and the like) is on
    /// top, and over the clear color. It's `None` sooner outside the view. A fully transparent
    /// sprite, circle, line or blended model is discarded by its shader, so the pick finds what's
    /// behind it. A frame with nothing to render into (no swapchain image), or made bare by a
    /// tool's capture, leaves its picks to the next frame that renders. Replays answer no pick.
    pub fn pick(&mut self, at: [f64; 2]) -> Option<Pick> {
        if self.frame.picks.len() == MAX_PICKS {
            return None;
        }
        let pick = self.pick_ticket();
        self.frame.picks.push((pick, at));
        Some(pick)
    }

    fn pick_ticket(&mut self) -> Pick {
        let pick = Pick(self.frame.tickets);
        self.frame.tickets += 1;
        pick
    }

    /// Answers from the frame last taken back from the render thread.
    ///
    /// Each answer is a [`pick`](Self::pick) ticket with the entity shown at its pixel, or `None`.
    /// The answers last one frame, and are replaced after the next frame's updates and UI. The
    /// entity may have gone since.
    pub fn picked(&self) -> &[(Pick, Option<EntityId>)] {
        &self.frame.picked
    }

    /// Draws `mesh` with `shader` and its `params` this frame, placed by `transform`, in the game's
    /// view.
    ///
    /// An opaque `shader` draws with the opaque draws, first, hiding what's behind. A shader that
    /// isn't opaque draws over earlier draws and the opaque ones, but under a nearer opaque draw.
    /// Consecutive draws of one mesh and shader render as one instanced draw, at any transforms
    /// and parameters. The draw is of no entity: a [pick](Self::pick) finds none there.
    pub fn draw<V, P: NoUninit>(
        &mut self,
        mesh: Mesh<V>,
        shader: Shader<V, P>,
        transform: Mat4,
        params: P,
    ) {
        let transform = relative(transform, self.view.origin);
        self.frame.draws.push(mesh, shader, transform, params);
    }

    /// Draws `sprite` this frame, placed by `transform`.
    ///
    /// It's layered like a non-opaque [`draw`](Self::draw), and is of no entity. Unscaled, it's a
    /// unit square around the translation ([`Sprite`]).
    pub fn draw_sprite(&mut self, transform: Mat4, sprite: Sprite) {
        // A sheet may have loaded since the world last drew.
        (self.frame.draws).set_packed_sheets(self.project.assets.packed().0);
        (self.frame.draws).push_sprite(relative(transform, self.view.origin), sprite);
    }

    /// Draws `circle` this frame, placed by `transform`.
    ///
    /// It's layered like a non-opaque [`draw`](Self::draw), and is of no entity. Unscaled, it's a
    /// unit across, around the translation ([`Circle`]).
    pub fn draw_circle(&mut self, transform: Mat4, circle: Circle) {
        let transform = relative(transform, self.view.origin);
        (self.frame.draws).push_circle(&mut self.gpu.shaders, transform, circle);
    }

    /// Draws `text` this frame in `style`, layered like a non-opaque [`draw`](Self::draw), of no
    /// entity.
    ///
    /// - `transform` places the origin, in its XY plane, +Y up, facing +Z, as for a sprite.
    /// - Lines end at `\n` or `\r\n`, laid out left to right, kerned, without glyph-replacing
    ///   features such as ligatures.
    /// - The em is `style.size` of the transform's units; the origin is the point of the text's
    ///   box `style.align` says.
    /// - Glyphs are crisp at any size ([`Glyph`](gg_renderer::Glyph)), by straight alpha.
    /// - Only a text's first 64 KiB draw, cut at a character's start (`engine.text_too_long`).
    /// - A frame lays out at most 1 MiB of text in the order drawn, the canvas's and the world's
    ///   [`Text`](crate::Text)s included. A text that would pass it draws nothing that frame
    ///   (`engine.too_much_text`). Each code warns once a run.
    ///
    /// A style with no font draws in Inter, like the UI. A run bakes Inter on the job system's
    /// threads as it starts. Text drawn in Inter before that's done bakes it here: about 50 ms in
    /// release, 140 ms in debug. Once a text as long has been drawn, drawing text allocates
    /// nothing.
    ///
    /// # Panics
    ///
    /// - If `style.font` is another context's.
    pub fn draw_text(&mut self, transform: Mat4, text: &str, style: &TextStyle) {
        let transform = relative(transform, self.view.origin);
        let glyphs = self.gpu.fonts.lay_out(transform, text, style, 0);
        (self.frame.draws).extend_glyphs(&mut self.gpu.shaders, glyphs);
    }

    /// Draws a line from `from` to `to` in the world this frame, `width` view pixels wide at any
    /// distance.
    ///
    /// A line thinner than a pixel draws a pixel wide and fainter by as much. Its ends are squared
    /// off half its width past its points. `color` is linear RGBA, alpha not multiplied in.
    ///
    /// It draws over everything else except a nearer opaque mesh, as debugging wants. A face it
    /// lies on hides none of it, unless the face is more than 76 degrees from facing the camera.
    /// It's of no entity: [picks](Self::pick) find none there.
    pub fn draw_line(&mut self, from: Vec3, to: Vec3, color: Vec4, width: f32) {
        let origin = self.view.origin.as_vec3();
        let line = Line {
            from: from - origin,
            to: to - origin,
            color,
            width,
        };
        (self.frame.over).push_line(&mut self.gpu.shaders, Mat4::IDENTITY, line, 0);
    }

    /// Draws the outline of the unit square `transform` places, like a sprite's, this frame.
    ///
    /// The outline is four [`draw_line`](Self::draw_line) sides meeting at the corners.
    pub fn draw_rect(&mut self, transform: Mat4, color: Vec4, width: f32) {
        let transform = relative(transform, self.view.origin);
        (self.frame.over).push_rect(&mut self.gpu.shaders, transform, color, width, 0);
    }

    /// Darkens all that's drawn so far this frame, from 0 for not at all to 1 for black, as evenly as
    /// it's seen. What the canvas takes afterwards isn't darkened.
    ///
    /// A black picture loads faster: its frames copy more to the GPU, and trace no reflections until
    /// all is there and bounce light has settled.
    ///
    /// Alphas blend in linear light, where half as much light looks three quarters as bright. So the
    /// light left is squared, or the dark would come all at the end.
    pub fn darken(&mut self, dark: f32) {
        if dark <= 0.0 {
            return;
        }
        self.frame.dark |= dark >= 1.0;
        let light = 1.0 - dark.min(1.0);
        let size = self.view().map_or([1, 1], |view| view.size);
        let wide = size[0] as f32 / size[1].max(1) as f32 * CANVAS_HEIGHT;
        let panel = Panel {
            // Past the edges, so no rounding leaves a line of light.
            size: Vec2::new(wide, CANVAS_HEIGHT) + 4.0,
            colors: [Vec4::new(0.0, 0.0, 0.0, 1.0 - light * light); 4],
            ..Panel::default()
        };
        self.canvas([Align::Center; 2])
            .draw_panel(Mat4::IDENTITY, &panel);
    }

    /// Draws on the game's view's canvas this frame, from `anchor`.
    ///
    /// The canvas holds a game's own UI, HUDs and menus. A layer lays them out each update in the
    /// view's own space, apart from the development UI.
    ///
    /// `anchor` picks a view edge, corner or middle, across then down, like text alignment:
    /// `[Align::End, Align::Start]` is the top right. The canvas's origin is there, +Y up. The
    /// canvas scales with the view: [`CANVAS_HEIGHT`] units to the view's
    /// height as handed off, at any pixel count.
    ///
    /// The canvas draws in order over everything else, nearest entities and lines too, so captures
    /// and the editor's view show it. It draws under the development UI. Its state, such as the
    /// focused button, is the layer's, so each lockstep peer has its own. A choice that changes
    /// the game queues a command, like input.
    pub fn canvas(&mut self, anchor: [Align; 2]) -> Canvas<'_> {
        let part = self.ui.uis.open_canvas_part();
        let drawn = if part == 0 {
            &mut self.frame.canvas
        } else {
            &mut self.ui.uis.extra_canvas[part - 1]
        };
        let (view, cursor) = (self.view.area, self.player.input.cursor());
        let shaders = &mut self.gpu.shaders;
        Canvas::new(drawn, &mut self.gpu.fonts, shaders, anchor, view, cursor)
            .of(&self.project.assets)
    }

    /// Whether the cursor is over something a pointer works on in any input-taking UI drawn last
    /// frame ([`GameUi::pointer_over`]).
    ///
    /// A game reading the mouse itself, to aim, pick or drag, leaves the mouse alone while this is
    /// true.
    pub fn pointer_over_ui(&mut self) -> bool {
        (self.ui.uis).pointer_over(self.view.area, self.player.input.cursor())
    }

    /// The layers' UIs, lent with what's read beside them: the view as the last frame handed it
    /// off, and the input as layers are sent it.
    pub(crate) fn ui_parts(&mut self) -> game_ui::Parts<'_> {
        self.ui.uis.player = self.session.player.unwrap_or(0);
        game_ui::Parts {
            uis: &mut self.ui.uis,
            view: self.view.area,
            input: &self.player.input,
        }
    }

    /// The game's UIs, to set and read through [`GameUi`], lent beside the world, to read.
    ///
    /// So a layer sets its UI from what it reads of the world, without copying that out first.
    pub fn uis_and_world(&mut self) -> (game_ui::GameUis<'_>, &crate::World) {
        let parts = game_ui::Parts {
            uis: &mut self.ui.uis,
            view: self.view.area,
            input: &self.player.input,
        };
        (game_ui::GameUis(parts), &self.world)
    }

    /// The layers' UIs, and what one takes input and moves by.
    pub(crate) fn ui_lent(&mut self) -> (&mut game_ui::Uis, game_ui::Lent<'_>) {
        let (uis, lent, ..) = self.ui_canvas();
        (uis, lent)
    }

    /// Like [`ui_lent`](Self::ui_lent), with what a UI draws on.
    pub(crate) fn ui_canvas(
        &mut self,
    ) -> (
        &mut game_ui::Uis,
        game_ui::Lent<'_>,
        &mut canvas::Drawn,
        &mut Shaders,
    ) {
        let ambient = gg_ui::Ambient {
            text_scale: self.ui.front.settings.text_size,
            reduce_motion: self.ui.front.settings.reduce_motion,
            device: game_ui::device(self.input_device()),
            bindings: self.player.bindings.prompts(),
            paper_white: match self.display_output().hdr {
                Some(hdr) if self.shows_hdr() => hdr.paper_white,
                _ => 0.0,
            },
        };
        let lent = game_ui::Lent {
            fonts: &mut self.gpu.fonts,
            assets: &self.project.assets,
            bindings: &self.player.bindings,
            input: &self.player.input,
            view: self.view.area,
            ambient,
        };
        (
            &mut self.ui.uis,
            lent,
            &mut self.frame.canvas,
            &mut self.gpu.shaders,
        )
    }

    /// Brings `ui` up to this frame, with what it names loaded. Returns whether it has anything to
    /// draw.
    pub(crate) fn step_ui(&mut self, ui: GameUi) -> bool {
        // An image loads the first time data names it. The UI then asks again, and may ask for
        // more, such as after an `if` turned.
        const MOST: usize = 4;
        self.load_wanted();
        let mut draws = false;
        for _ in 0..MOST {
            let (uis, mut lent) = self.ui_lent();
            draws = uis.step(ui, &mut lent);
            if !self.load_wanted() {
                break;
            }
        }
        self.play_ui_sounds();
        draws
    }

    /// Paints `ui` into canvas part `part` (`0` = `self.frame.canvas`, `>= 1` = `extra_canvas`).
    pub(crate) fn paint_ui_into(&mut self, ui: GameUi, part: usize) {
        let (uis, mut lent, part0, shaders) = self.ui_canvas();
        uis.paint_into(ui, part, part0, &mut lent, shaders);
    }

    /// The layers' UIs. For tests.
    #[cfg(test)]
    pub(crate) fn uis(&self) -> &game_ui::Uis {
        &self.ui.uis
    }

    /// The UI sets that the world's ticks queued
    /// ([`World::set_ui_for`](crate::game_ui::WorldUi::set_ui_for)).
    ///
    /// [`set_queued_ui`](Self::set_queued_ui) applies them.
    pub(crate) fn ui_sets(&mut self) -> Option<&mut game_ui::Sets> {
        self.world.resource_mut()
    }

    /// Each UI the layers added, as the tool API's `ui` lists them.
    ///
    /// Each is laid out for the view as the last frame handed it off.
    #[cfg(feature = "dev")]
    pub(crate) fn ui_list(&mut self) -> gg_api::UiList {
        let (uis, mut lent) = self.ui_lent();
        uis.listed(&mut lent)
    }

    /// Where the tool API's `press` clicks the button or widget named `node`.
    ///
    /// The node is of the UI named `ui`, if given. Returns the UI's name and a view pixel. Fails
    /// like [`Uis::aim`](game_ui::Uis::aim).
    #[cfg(feature = "dev")]
    pub(crate) fn ui_aim(
        &mut self,
        ui: Option<&str>,
        node: &str,
    ) -> gg_core::Result<(String, [f64; 2])> {
        let (uis, mut lent) = self.ui_lent();
        uis.aim(&mut lent, ui, node)
    }

    /// Whether Enter steps node `node` of a UI named `ui` now, like
    /// [`Uis::steps`](game_ui::Uis::steps) says.
    #[cfg(feature = "dev")]
    pub(crate) fn ui_steps(&self, ui: &str, node: &str) -> bool {
        self.ui.uis.steps(ui, node)
    }

    /// The events, as gg-api's, that the layers' UIs give while `events` runs.
    #[cfg(feature = "dev")]
    pub(crate) fn ui_heard(&mut self, events: impl FnOnce(&mut Self)) -> Vec<gg_api::UiEvent> {
        self.ui.uis.heed();
        events(self);
        self.ui.uis.heard()
    }

    /// Draws a grid this frame as `viewpoint` sees it (the frame's, from
    /// [`set_viewpoint`](Self::set_viewpoint)), fitted to the last handed-off view
    /// ([`view`](Self::view)).
    ///
    /// Lines are a power of ten apart on axis plane `plane`, or on the plane an axis-aligned
    /// orthographic viewpoint faces ([`grid::shown`]). The plane's two axes are in
    /// [`grid::RED`], [`grid::GREEN`] and [`grid::BLUE`]. Lines show once they're 8 pixels apart.
    /// They're a crisp pixel each through an orthographic viewpoint that's [`grid::square`]. They
    /// fade toward grazing angles.
    ///
    /// The grid draws by straight alpha, layered like a non-opaque [`draw`](Self::draw), before the
    /// world. It's of no entity, so picks go to what's on top. Nothing draws while the view has no
    /// area (a dockspace's first frame) or the plane is too near edge-on.
    pub fn draw_grid(&mut self, viewpoint: &Viewpoint, plane: Plane) {
        let Some(view) = self.view.area else {
            return;
        };
        let shown = grid::shown(viewpoint, plane);
        if let Some((transform, grid)) = grid::quad(viewpoint, view, shown, self.view.origin) {
            (self.frame.draws).push_grid(
                &mut self.gpu.meshes,
                &mut self.gpu.shaders,
                transform,
                grid,
            );
        }
    }

    /// Outlines what the game's view shows of entity `id` and its subtree this frame.
    ///
    /// The editor outlines what's picked this way. The subtree includes a model's nodes and a
    /// prefab's entities.
    ///
    /// The outline runs round the whole shape the subtree's draws and its colliders' outlines make
    /// together, whatever is in front of it. So outlining the ground rings the ground's own edges,
    /// not what stands on it or the HUD over it. It's over what the view shows and under egui's UI.
    /// It's a solid band `width` view pixels wide, at most 8, with its outer edge smoothed. A glow
    /// follows, at up to half the band's alpha, fading over as far again. `color` is linear RGBA,
    /// alpha not multiplied in.
    ///
    /// An entity that's gone outlines nothing. There's one outline a frame: a later call replaces
    /// an earlier one.
    pub fn outline(&mut self, id: EntityId, color: Vec4, width: f32) {
        self.frame.outline_root.clear();
        self.frame.outline_root.push(id);
        self.frame.outline = Some((color, width));
    }

    /// What a layer has [outlined](Self::outline) this frame, if anything: the entity, the color
    /// and the width.
    pub fn outlined(&self) -> Option<(EntityId, Vec4, f32)> {
        let (color, width) = self.frame.outline?;
        Some((*self.frame.outline_root.first()?, color, width))
    }

    /// Whether the game's own debug overlay `name` is on, such as `"Enemy aim"`.
    ///
    /// The game asks so it can draw the overlay this frame. The first ask lists the overlay in the
    /// [`DebugOverlays`](crate::DebugOverlays)' Game menu and the tool API's `overlays`, which
    /// turn it on and off. It's off until then, unless `--overlays` or the last run turned it on.
    /// A name the engine's overlays have, such as `"Colliders"`, gives that overlay's state.
    /// Always `false` without `dev`.
    pub fn debug_overlay(&mut self, name: &str) -> bool {
        #[cfg(feature = "dev")]
        return self.dev.overlays.asked(name);
        #[cfg(not(feature = "dev"))]
        {
            let _ = name;
            false
        }
    }

    /// Whether the world's colliders' outlines draw: see
    /// [`set_colliders_shown`](Self::set_colliders_shown). False at first.
    pub fn colliders_shown(&self) -> bool {
        self.view.colliders
    }

    /// Draws the world's colliders' outlines each frame from now on, or not.
    ///
    /// Each [`BoxCollider2D`], [`CircleCollider2D`], [`BoxCollider3D`], [`SphereCollider3D`] and
    /// [`CapsuleCollider3D`] whose entity has a [`Transform`] is outlined as physics shapes it.
    /// The outline is 2 points wide in light green, where its entity draws, like lines. A
    /// [pick](Self::pick) of an outline finds its entity. Outlines draw whether or not physics
    /// moves the entity. Physics doesn't move it without a [`RigidBody2D`] or [`RigidBody3D`], or
    /// under a parent.
    pub fn set_colliders_shown(&mut self, shown: bool) {
        self.view.colliders = shown;
    }

    /// Whether the world's navmesh and its agents' paths draw: see
    /// [`set_navmesh_shown`](Self::set_navmesh_shown). False at first.
    pub fn navmesh_shown(&self) -> bool {
        self.view.navmesh
    }

    /// Has the world's navmesh and its agents' paths draw each frame from then on, or not.
    ///
    /// They draw as the last [`step_navigation`](crate::step_navigation) left them:
    ///
    /// - each navmesh polygon outlined in sky blue along its cells' floors, with its
    ///   [`NavMeshVolume`]'s or [`NavMeshVolume2D`]'s entity's ID;
    /// - each [`NavAgent`]'s path in amber from where its entity draws through the corners it has
    ///   left, its destination marked, with the agent's ID.
    ///
    /// A [pick](Self::pick) of a line finds its entity. Lines are 2 points wide, a little above
    /// the floors, drawn like other lines.
    pub fn set_navmesh_shown(&mut self, shown: bool) {
        self.view.navmesh = shown;
    }

    /// Whether the world's hitboxes draw: see [`set_hitboxes_shown`](Self::set_hitboxes_shown).
    /// False at first.
    pub fn hitboxes_shown(&self) -> bool {
        self.view.hitboxes
    }

    /// Draws the boxes each [`Hitboxes`](crate::Hitboxes) has out each frame from now on, or not.
    ///
    /// Hurt boxes draw in blue and attack boxes in red, 2 points wide, where their entities draw,
    /// as the step of hits places them. A [pick](Self::pick) of an outline finds its entity.
    pub fn set_hitboxes_shown(&mut self, shown: bool) {
        self.view.hitboxes = shown;
    }

    /// Whether the world's texts draw: see [`set_texts_shown`](Self::set_texts_shown). True at
    /// first.
    pub fn texts_shown(&self) -> bool {
        !self.drawing.scratch.hides_texts
    }

    /// Draws the world's [`Text`](crate::Text)s each frame from now on, or not.
    ///
    /// A game whose scenes have captions or names hides them behind its menus, whose own words
    /// they'd run through ([`in_menus`](Self::in_menus)).
    pub fn set_texts_shown(&mut self, shown: bool) {
        self.drawing.scratch.hides_texts = !shown;
    }

    /// Copies where the world's entities are as a tick starts, for the frames after it to draw
    /// them from, if they draw `between` ticks.
    ///
    /// Also moves the world's change tick on, so what the tick changes is marked as changed since
    /// it started.
    pub(crate) fn capture(&mut self, between: bool) {
        if between {
            self.drawing.past.capture(&mut self.world);
        } else {
            self.drawing.past.pass(&mut self.world);
        }
        self.drawing.tick_started = self.world.change_tick();
    }

    /// Has frames from now on draw their views turned by the motion the layers look by that the
    /// world they draw lacks, `motion`, as [`camera::led`] says. `None` draws them as the ticks
    /// turned them.
    pub(crate) fn look_ahead(&mut self, motion: Option<LookMotion>) {
        self.drawing.look_motion = motion;
    }

    /// Draws the world's entities, after what the layers drew this frame.
    ///
    /// Each entity draws `alpha` of the way from where it was as the latest of the `ticks` ticks
    /// run started to where that tick left it. `time` is the simulation's time, in seconds.
    /// Emitters' particles draw too. Colliders' outlines draw over the rest while shown, or while
    /// the viewport shows them. It also finds the world's camera, shaken by its
    /// [`CameraShake`](crate::CameraShake), environment and lights. Before
    /// the entities, a development build draws the viewport's grid, unless the frame is bare. The
    /// grid is drawn as seen from the viewpoint the frame sees from so far.
    pub(crate) fn draw_world(&mut self, alpha: f32, time: f32, ticks: u64) {
        let _region = crate::hang::region(crate::hang::Region::Draw);
        // A stopped game's generated maps and grids show too.
        crate::tile_gen::fill(&mut self.world);
        crate::sand::show(&mut self.world);
        (self.drawing.scratch.sand).prepare(&self.world, &mut self.gpu.textures);
        self.drawing.past.resolve(&self.world);
        if let Some(motion) = self.drawing.look_motion {
            let mut led = mem::take(&mut self.drawing.led);
            led.clear();
            camera::led(&self.world, &self.drawing.past, alpha, motion, &mut led);
            self.drawing.past.instead(&self.world, &led);
            self.drawing.led = led;
        }
        let held = self.world.component::<MeshDraw>();
        self.drawing.placed.place(&self.world, held);
        (self.drawing.placed).draw(
            &self.world,
            &self.drawing.past,
            alpha,
            self.drawing.tick_started,
            held,
        );
        let (made, meshes, draws) = (
            &self.project.loaded.made,
            &mut self.gpu.meshes,
            &mut self.frame.draws,
        );
        let skins = &mut self.drawing.scratch.skins;
        skins.find(&self.world, &self.drawing.placed, made, meshes, draws);
        let origin = self.view.origin;
        let materials = self.gpu.materials.count();
        (self.drawing.opaque).hold(
            &self.world,
            &self.drawing.placed,
            (&self.drawing.scratch.skins, &self.gpu.shaders, materials),
            &mut self.drawing.scene,
            origin,
        );
        let (world, past, placed) = (&self.world, &self.drawing.past, &self.drawing.placed);
        self.drawing.seen = camera::seen(
            world,
            past,
            placed,
            alpha,
            self.session.player,
            &mut self.drawing.camera_tie,
        );
        let strength = self.ui.front.settings.camera_shake;
        let shaken = |(id, seen)| {
            let seen = camera::shaken(world, id, seen, time, strength);
            (id, seen)
        };
        self.drawing.seen = self.drawing.seen.map(shaken);
        let (serial, jumps) = mem::replace(
            &mut self.drawing.jumps,
            (world.serial(), world.interpolation_resets()),
        );
        self.drawing.jumped = serial == world.serial()
            && (self.drawing.seen.and_then(|(id, _)| world.entity(id)))
                .is_some_and(|camera| world.jumped_since(camera, jumps));
        // A camera's own environment, then the world's. A development viewport sees through no
        // camera, so it shows the game's view's.
        let camera = (self.drawing.seen).and_then(|(id, _)| world.entity(id));
        let is_camera = |entity| world.get::<Camera>(entity).is_some();
        let tie = &mut self.drawing.environment_tie;
        self.drawing.environment = environment::seen(world, camera, is_camera, tie);
        (self.drawing.lit).sync(world, past, placed, alpha, self.drawing.tick_started);
        self.drawing.time = time;
        #[cfg(feature = "dev")]
        {
            self.drawing.draw = (ticks, alpha);
        }
        // Counts what each World overlay draws, for the tool API's `overlays`.
        #[cfg(feature = "dev")]
        let mut drew = [0; Overlay::ALL.len()];
        #[cfg(feature = "dev")]
        if let Some(plane) = self.dev.viewport.grid.filter(|_| !self.dev.viewport.bare) {
            let seen = self.drawing.seen.map(|(_, seen)| seen);
            let viewpoint = self.dev.viewport.viewpoint.or(self.view.viewpoint).or(seen);
            self.draw_grid(&viewpoint.unwrap_or_default(), plane);
            let before = self.frame.over.len();
            self.draw_cells();
            drew[Overlay::Cells as usize] = count(before, self.frame.over.len());
        } else if !self.dev.viewport.bare && self.dev.overlays.on(Overlay::Cells) {
            let before = self.frame.over.len();
            self.draw_cells();
            drew[Overlay::Cells as usize] = count(before, self.frame.over.len());
        }
        let (world, past, placed) = (&self.world, &self.drawing.past, &self.drawing.placed);
        let (draws, shaders, fonts) = (
            &mut self.frame.draws,
            &mut self.gpu.shaders,
            &mut self.gpu.fonts,
        );
        let scratch = &mut self.drawing.scratch;
        scratch.fogs.shown = !self.run.stopped;
        scratch.materials = materials;
        let drawn = (alpha, self.view.origin);
        // Parallax scrolls by the game's own view, not a development viewport's.
        let view = ((self.view.viewpoint).or(self.drawing.seen.map(|(_, seen)| seen)))
            .map(|view| view.position);
        // Depths and billboards follow what the frame sees from, a development viewport too, except
        // in a bare frame, which is the game's own view.
        #[cfg(feature = "dev")]
        let from = (self.dev.viewport.viewpoint)
            .filter(|_| !self.dev.viewport.bare)
            .or(self.view.viewpoint);
        #[cfg(not(feature = "dev"))]
        let from = self.view.viewpoint;
        // A camera's own view is fitted to its pixel art, as the frame will draw it.
        let camera = (from.is_none()).then_some(self.drawing.seen).flatten();
        let fitted = camera.map(|(id, seen)| {
            let art = camera::pixel_art(world, id);
            let size = self.view.area.map(|view| view.size);
            (art.zip(size)).map_or(seen, |(art, size)| art.fitted(seen, size))
        });
        let from = from.or(fitted);
        let facing = from.map_or(Quat::IDENTITY, |from| from.rotation);
        let size = self.view.area.map(|view| view.size);
        scratch.view = from.and_then(|from| view_rect(&from, size, self.view.origin));
        scratch.map.scale = (from.zip(size))
            .filter(|_| scratch.view.is_some())
            .and_then(|(from, [_, down])| match from.projection {
                Projection::Orthographic { height, .. } => Some(down as f32 / height),
                Projection::Perspective { .. } => None,
            });
        (scratch.map).prepare(&mut self.gpu.textures, scratch.chunks.len());
        draw::draw_world(
            world, past, placed, drawn, view, facing, ticks, draws, shaders, fonts, scratch,
        );
        (self.drawing.scratch.map).flush(&mut self.gpu.textures, &self.drawing.scratch.chunks);
        let (colliders, navmesh) = (self.colliders_drawn(), self.navmesh_drawn());
        let hitboxes = self.hitboxes_drawn();
        #[cfg(feature = "dev")]
        let overlays = !self.dev.viewport.bare && self.dev.overlays.world();
        #[cfg(not(feature = "dev"))]
        let overlays = false;
        // What the frame will draw from, and whether that's a camera's own view.
        #[cfg(feature = "dev")]
        let set = (self.dev.viewport.viewpoint)
            .filter(|_| !self.dev.viewport.bare)
            .or(self.view.viewpoint);
        #[cfg(not(feature = "dev"))]
        let set = self.view.viewpoint;
        let seen = self.drawing.seen;
        let viewpoint = set.or(seen.map(|(_, seen)| seen));
        let eye = (viewpoint.filter(|v| matches!(v.projection, Projection::Perspective { .. })))
            .map(|v| (v.position - self.view.origin).as_vec3());
        if (colliders || navmesh || hitboxes || overlays)
            && let Some(drawn_transforms) =
                DrawnTransforms::new(world, past, placed, alpha, self.view.origin)
        {
            let scale = self.scale() as f32;
            let (over, shaders) = (&mut self.frame.over, &mut self.gpu.shaders);
            if colliders {
                let _before = over.len();
                draw::draw_colliders(world, &drawn_transforms, scale, eye, over, shaders);
                #[cfg(feature = "dev")]
                {
                    drew[Overlay::Colliders as usize] = count(_before, over.len());
                }
            }
            if navmesh {
                let _before = over.len();
                draw::draw_navigation(world, &drawn_transforms, scale, over, shaders);
                #[cfg(feature = "dev")]
                {
                    drew[Overlay::Navigation as usize] = count(_before, over.len());
                }
            }
            if hitboxes {
                let _before = over.len();
                draw::draw_hitboxes(world, &drawn_transforms, scale, over, shaders);
                #[cfg(feature = "dev")]
                {
                    drew[Overlay::Hitboxes as usize] = count(_before, over.len());
                }
            }
            #[cfg(feature = "dev")]
            if overlays {
                let state = &self.dev.overlays;
                let mut frame = debug_overlays::world::Frame {
                    meshes: &self.gpu.meshes,
                    fonts: &mut self.gpu.fonts,
                    audio: &self.output.audio,
                    viewpoint,
                    from: seen.map(|(id, _)| id).filter(|_| set.is_none()),
                    view: self.view.area,
                };
                let own = debug_overlays::world::draw(
                    state,
                    world,
                    &drawn_transforms,
                    &mut frame,
                    scale,
                    over,
                    shaders,
                );
                for (drew, own) in drew.iter_mut().zip(own) {
                    *drew += own;
                }
            }
        }
        #[cfg(feature = "dev")]
        {
            self.dev.overlays.drew = drew;
        }
        self.draw_minimaps(alpha);
        // Marks what changes from now until the next frame draws as newer than what this frame saw.
        self.world.advance();
    }

    /// Draws each [`Minimap`](crate::Minimap) on the canvas, from the game's own view.
    fn draw_minimaps(&mut self, alpha: f32) {
        if self.world.component::<crate::Minimap>().is_none() {
            return;
        }
        let (world, past, placed) = (&self.world, &self.drawing.past, &self.drawing.placed);
        let Some(drawn_transforms) =
            DrawnTransforms::new(world, past, placed, alpha, self.view.origin)
        else {
            return;
        };
        let width = self.view.area.map_or(1920.0, |view| {
            let [width, height] = view.size.map(|side| side as f32);
            width / height * crate::CANVAS_HEIGHT
        });
        let seen = crate::minimap::Seen {
            drawn_transforms: &drawn_transforms,
            fogs: &self.drawing.scratch.fogs,
            viewpoint: (self.view.viewpoint).or(self.drawing.seen.map(|(_, seen)| seen)),
            width,
        };
        let middle = [Align::Center; 2];
        let part = self.ui.uis.open_canvas_part();
        let drawn = if part == 0 {
            &mut self.frame.canvas
        } else {
            &mut self.ui.uis.extra_canvas[part - 1]
        };
        let shaders = &mut self.gpu.shaders;
        let mut canvas = Canvas::new(drawn, &mut self.gpu.fonts, shaders, middle, None, None)
            .of(&self.project.assets);
        crate::minimap::draw(&seen, &mut canvas);
    }

    /// Draws each of the world's cells' cubes as twelve lines, so the editor's view shows where the
    /// cells are.
    ///
    /// Cells in draw in [`CELL_IN`] and refused cells in [`CELL_REFUSED`]. They draw as the
    /// viewport's grid draws.
    #[cfg(feature = "dev")]
    fn draw_cells(&mut self) {
        let Some((_, cells, _)) = self.world.world_cells() else {
            return;
        };
        let size = cells.size;
        let state = self.world.resource::<CellState>();
        let Some(state) = state.filter(|_| size.is_finite() && size > 0.0) else {
            return;
        };
        let cells_in = state.cells_in.iter().map(|&cell| (cell, CELL_IN));
        let refused = state.refused.iter().map(|&cell| (cell, CELL_REFUSED));
        for (cell, color) in cells_in.chain(refused) {
            let low = (cell.0.as_dvec3() * f64::from(size) - self.view.origin).as_vec3();
            // Along each axis, the four edges from the corners low on it.
            for (axis, corner) in (0..3).flat_map(|axis| (0..4).map(move |corner| (axis, corner))) {
                let mut from = low;
                let across = [(axis + 1) % 3, (axis + 2) % 3];
                for (bit, across) in across.into_iter().enumerate() {
                    if corner & (1 << bit) != 0 {
                        from[across] += size;
                    }
                }
                let mut to = from;
                to[axis] += size;
                let line = Line {
                    from,
                    to,
                    color,
                    width: CELL_WIDTH * self.scale() as f32,
                };
                (self.frame.over).push_line(&mut self.gpu.shaders, Mat4::IDENTITY, line, 0);
            }
        }
    }

    /// Whether the frame draws the colliders' outlines.
    ///
    /// In a frame that isn't bare, the viewport decides if it says. If it doesn't, the Colliders
    /// overlay turns them on. Otherwise the layers' setting decides.
    fn colliders_drawn(&self) -> bool {
        #[cfg(feature = "dev")]
        if !self.dev.viewport.bare {
            if let Some(shown) = self.dev.viewport.colliders {
                return shown;
            }
            if self.dev.overlays.on(Overlay::Colliders) {
                return true;
            }
        }
        self.view.colliders
    }

    /// Whether the frame draws the navmesh and the agents' paths.
    ///
    /// The layers' setting turns them on. So does the Navigation overlay, except in a bare frame.
    fn navmesh_drawn(&self) -> bool {
        #[cfg(feature = "dev")]
        if !self.dev.viewport.bare && self.dev.overlays.on(Overlay::Navigation) {
            return true;
        }
        self.view.navmesh
    }

    /// Whether the frame draws the hitboxes.
    ///
    /// The layers' setting turns them on. So does the Hitboxes overlay, except in a bare frame.
    fn hitboxes_drawn(&self) -> bool {
        #[cfg(feature = "dev")]
        if !self.dev.viewport.bare && self.dev.overlays.on(Overlay::Hitboxes) {
            return true;
        }
        self.view.hitboxes
    }

    /// Fills in `frame` with this frame's render data, with the game's view at `viewport`.
    ///
    /// [`view`](Self::view) gives `viewport` from then on. The render data is:
    ///
    /// - the world's environment's settings and lights as last drawn, and the time. Without an
    ///   environment there's no tonemapper, antialiasing (unless a layer set one), auto exposure,
    ///   sky, ambient occlusion, fog, reflections or camera effects, and the default's exposure;
    /// - the draws, with the draws over the rest last, and the canvas placed from its anchors in
    ///   the view's pixels, a software pointer last. The last frame's draws are forgotten, but
    ///   their memory is kept;
    /// - the viewpoint a layer set this frame, else the world's camera's, else the default. The
    ///   frame is cut to it if it comes from elsewhere than the last frame's, as [`Seer`] says.
    ///   After frames nobody saw ([`forget_frame`](Self::forget_frame)), it's jumped to.
    ///   Audio hears from it, as [`Place`] says. The [origin](Self::origin) then follows it;
    /// - what a layer outlined this frame;
    /// - the pixels the view shows, if any, swapped for those `frame` had;
    /// - what's been added since a frame last took it, after what `frame` holds. This includes
    ///   images the loader has decoded and how many it's still decoding;
    /// - the picks asked this frame, each at the view's pixel under it. That pixel is the floor of
    ///   where the pick was asked, less the view's origin. Picks outside the view are answered
    ///   `None` with the next answers to come back.
    ///
    /// The viewpoint, outline and picks are forgotten once taken.
    ///
    /// In a development build:
    ///
    /// - the viewport's viewpoint, outline and render scale replace the layers';
    /// - the passes the viewport leaves out are left out;
    /// - the frame carries the viewport's revision, and whether it's seen from the viewport's
    ///   viewpoint. The viewport's viewpoint's exposure adapts apart from the game's own.
    ///
    /// A bare frame leaves the viewport out. Only its capture can pick. Other picks wait for
    /// the next frame that isn't bare.
    pub(crate) fn extract(&mut self, frame: &mut Extracted, viewport: Viewport) {
        frame.clear_color = self.view.clear_color;
        // A world without an environment isn't tonemapped, nor antialiased except as a layer sets.
        // Its light is exposed like the default environment's.
        frame.tonemapper =
            (self.drawing.environment).map_or(Tonemapper::None, |seen| seen.tonemapper);
        frame.antialiasing = self.view.antialiasing.unwrap_or_else(|| {
            (self.drawing.environment).map_or(Antialiasing::None, |seen| seen.antialiasing)
        });
        frame.render_scale = self.view.render_scale;
        frame.frame_time = self.dynamic_frame_time();
        self.view.display.extract(frame);
        frame.exposure = self.drawing.environment.unwrap_or_default().light_scale();
        frame.emission_luminance =
            (self.drawing.environment).and_then(|seen| seen.emission_luminance);
        frame.auto_exposure = self.drawing.environment.and_then(|seen| seen.auto_exposure);
        frame.adapt_from = self.gpu.adapt_from.take();
        let sky = self.drawing.environment.and_then(|seen| seen.sky());
        let broken = sky.and_then(|sky| Some((sky, sky.non_finite()?)));
        if let Some((sky, field)) = broken
            && !mem::replace(&mut self.view.sky_warned, true)
        {
            warn!(
                code = codes::SKY_NOT_FINITE.as_str(),
                field,
                "the world's environment has a sky_{field} that isn't finite, {sky:?}: the view \
                 draws without its sky"
            );
        }
        // The next streak of a broken sky warns anew.
        self.view.sky_warned &= broken.is_some();
        frame.sky = sky.filter(|_| broken.is_none());
        // Without an environment, it isn't bloomed or graded either.
        frame.bloom = self.drawing.environment.map_or(0.0, |seen| seen.bloom);
        frame.color_grading = self
            .drawing
            .environment
            .map_or(ColorGrading::IDENTITY, |seen| seen.color_grading);
        frame.ambient_occlusion =
            (self.drawing.environment).and_then(|seen| seen.ambient_occlusion);
        frame.bounce_light = (self.drawing.environment).and_then(|seen| seen.bounce_light);
        let fog = self.drawing.environment.and_then(|seen| seen.fog);
        let broken = fog.and_then(|fog| Some((fog, fog.non_finite()?)));
        if let Some((fog, field)) = broken
            && !mem::replace(&mut self.view.fog_warned, true)
        {
            warn!(
                code = codes::FOG_NOT_FINITE.as_str(),
                field,
                "the world's fog has a {field} that isn't finite, {fog:?}: the view draws without \
                 fog"
            );
        }
        // The next streak of broken fog warns anew.
        self.view.fog_warned &= broken.is_some();
        frame.fog = fog.filter(|_| broken.is_none());
        frame.reflections = self.drawing.environment.and_then(|seen| seen.reflections);
        #[cfg(feature = "dev")]
        if self.dev.untraced {
            let bounces = (frame.bounce_light).is_some_and(|light| light.spacing > 0.0);
            let traces = frame
                .reflections
                .is_some_and(|reflections| reflections.ray_traced);
            if bounces || traces {
                self.dev.untraced = false;
                warn!(
                    code = codes::ENGINE_UNTRACED.as_str(),
                    bounce_light = bounces,
                    ray_traced_reflections = traces,
                    "the world's environment asks for light that only development builds of this \
                     app trace: shipped, it has no bounce light and reflects only what's on \
                     screen; call `App::bounce_light` in its `main` to ship both"
                );
            }
        }
        frame.atmosphere = self.drawing.environment.and_then(|seen| seen.atmosphere());
        frame.depth_of_field = (self.drawing.environment).and_then(|seen| seen.depth_of_field);
        frame.motion_blur = self.drawing.environment.and_then(|seen| seen.motion_blur);
        frame.lens = (self.drawing.environment).map_or(Lens::NONE, |seen| seen.lens);
        frame.time = self.drawing.time;
        frame.viewport = viewport;
        frame.hidden = mem::take(&mut self.frame.dark);
        let prev_area = self.view.area;
        self.view.area = (viewport.size[0] > 0 && viewport.size[1] > 0).then_some(viewport);
        let (viewpoint, outline) = (self.view.viewpoint.take(), self.frame.outline.take());
        let seen = match (viewpoint, self.drawing.seen) {
            (Some(viewpoint), _) => (Seer::Layer, viewpoint),
            (None, Some((camera, viewpoint))) => (Seer::Camera(camera), viewpoint),
            (None, None) => (Seer::Default, Viewpoint::default()),
        };
        let layers = outline.map(|(color, width)| (&self.frame.outline_root[..], color, width));
        #[cfg(feature = "dev")]
        let (seen, outline) = if self.dev.viewport.bare {
            (seen, layers)
        } else {
            let set = (self.dev.viewport.viewpoint).map(|set| (Seer::Viewport(set), set));
            let wanted = (self.dev.viewport.outline.as_ref())
                .map(|Outlining { ids, color, width }| (&ids[..], *color, *width));
            (set.unwrap_or(seen), wanted.or(layers))
        };
        #[cfg(not(feature = "dev"))]
        let outline = layers;
        let (seer, viewpoint) = seen;
        let viewpoint = camera::checked(viewpoint, seer, &mut self.view.projection);
        // A camera's pixel art fits it to the view, and draws without antialiasing unless a layer
        // set one.
        let pixel_art = match seer {
            Seer::Camera(camera) => camera::pixel_art(&self.world, camera),
            _ => None,
        };
        let viewpoint = pixel_art.map_or(viewpoint, |art| art.fitted(viewpoint, viewport.size));
        if pixel_art.is_some() && self.view.antialiasing.is_none() {
            frame.antialiasing = Antialiasing::None;
        }
        self.ui.front.settings.limit(frame);
        frame.viewpoint = viewpoint;
        self.view.drawn = Some(viewpoint);
        frame.origin = self.view.origin;
        self.view.origin = followed(self.view.origin, viewpoint.position);
        let perspective = matches!(viewpoint.projection, crate::Projection::Perspective { .. });
        // The game's camera cutting doesn't cut a tool's viewport, which saw no jump.
        let camera_cut = mem::take(&mut self.view.camera_cut)
            && matches!(seer, Seer::Layer | Seer::Camera(_) | Seer::Default);
        frame.cut = camera_cut || self.view.seer != Some((seer, perspective));
        let jumped = mem::take(&mut self.drawing.jumped) && matches!(seer, Seer::Camera(_));
        frame.jumped = mem::take(&mut self.view.went_unseen) || jumped;
        self.view.seer = Some((seer, perspective));
        (self.output.audio).hear_from(&frame.viewpoint, viewport.size, &self.world);
        frame.outline = outline.map(|(roots, color, width)| {
            let (walk, ids) = (&mut self.frame.outline_walk, &mut frame.outline_ids);
            self.world.fill_subtree_ids(roots, walk, ids);
            (color, width)
        });
        #[cfg(feature = "dev")]
        {
            self.dev.viewport.seen = Some(frame.viewpoint);
            frame.dev.viewport_revision = self.dev.viewport.revision;
            frame.dev.bare = self.dev.viewport.bare;
            // Shows the viewport's view mode, else the overlays' Render menu's.
            let bare = self.dev.viewport.bare;
            let channel = (self.dev.overlays.view_mode).filter(|_| !bare);
            frame.dev.view_mode =
                (self.dev.viewport.for_frame()).or(channel.map(crate::api::ViewMode::Shading));
            // The game's own scale stays in `render_scale`, which a layer reads back.
            if let Some(scale) = self
                .dev
                .viewport
                .render_scale
                .filter(|_| !self.dev.viewport.bare)
            {
                frame.render_scale = scale;
                frame.frame_time = None;
            }
            self.dev.viewport.leave_out(frame);
            if !bare {
                crate::api::leave_out(&self.dev.overlays.skip, frame);
            }
            // Whether the viewport's viewpoint shows, so that a frame that turns to or from it is
            // cut to.
            frame.from_viewport = matches!(seer, Seer::Viewport(_));
        }
        let query = light_query(frame, viewport);
        (self.drawing.lit).collect(frame.origin, Some(query), &mut frame.lights);
        if frame.lights.is_empty() && !self.drawing.lit.is_empty() {
            // Keep lighting active when every world light is frustum-culled; an empty light list
            // tells the renderer to shade skyless scenes unlit.
            frame.lights.push(crate::api::BLACK_LIGHT);
        }
        #[cfg(feature = "dev")]
        if !self.dev.viewport.bare {
            for skip in [&self.dev.viewport.skip, &self.dev.overlays.skip] {
                crate::api::leave_out_of_lights(skip, &mut frame.lights);
            }
        }
        frame.pixels = self.frame.shown;
        frame.pixels_placed = self.frame.shown_placed;
        if mem::take(&mut self.frame.shown_new) {
            mem::swap(&mut frame.pixel_bytes, &mut self.frame.shown_bytes);
            frame.pixels_new = true;
        }
        self.frame.draws.append(&mut self.frame.over);
        self.frame.draws.hand_off(&mut frame.draws);
        if self.view.area.is_some()
            && game_ui::units(prev_area) != game_ui::units(self.view.area)
            && !self.ui.uis.drawn_uis.is_empty()
        {
            self.ui.uis.canvas_room = gg_renderer::Room::default();
            for i in 0..self.ui.uis.canvas_order.len() {
                let game_ui::CanvasEntry::Uis { part, start, end } = self.ui.uis.canvas_order[i]
                else {
                    continue;
                };
                if part == 0 {
                    self.frame
                        .canvas
                        .place([1, 1], &mut self.ui.uis.canvas_scratch);
                } else {
                    self.ui.uis.extra_canvas[part - 1]
                        .place([1, 1], &mut self.ui.uis.canvas_scratch);
                }
                self.ui.uis.canvas_scratch.clear();
                for j in start..end {
                    let ui = self.ui.uis.drawn_uis[j];
                    if self.step_ui(ui) {
                        self.paint_ui_into(ui, part);
                    } else {
                        self.ui.uis.set_runs(ui, 0);
                    }
                }
            }
        }
        if self.ui.uis.canvas_order.len() <= 1 {
            self.frame.canvas.place(viewport.size, &mut frame.canvas);
        } else {
            frame.canvas.clear();
            frame.canvas.reserve(self.ui.uis.canvas_room);
            for entry in &self.ui.uis.canvas_order {
                let part = match *entry {
                    game_ui::CanvasEntry::Canvas(part) | game_ui::CanvasEntry::Uis { part, .. } => {
                        part
                    }
                };
                let drawn = if part == 0 {
                    &mut self.frame.canvas
                } else {
                    &mut self.ui.uis.extra_canvas[part - 1]
                };
                drawn.place(viewport.size, &mut self.ui.uis.canvas_scratch);
                frame.canvas.append(&mut self.ui.uis.canvas_scratch);
            }
        }
        // Over everything the layers drew, where the cursor was last seen.
        let scale = self.scale();
        (self.player.pointers).draw(&mut self.gpu.textures, &mut frame.canvas, viewport, scale);
        self.ui.uis.handed_off();
        self.gpu.loader.take(&mut self.gpu.textures);
        let glyphs = self.gpu.fonts.place(&mut self.gpu.textures);
        let decoding = self.gpu.loader.pending();
        frame.loading = decoding + glyphs;
        frame.decoding = decoding > 0;
        (frame.uploads).take(
            &mut self.gpu.meshes,
            &mut self.gpu.shaders,
            &mut self.gpu.textures,
            &mut self.gpu.materials,
        );
        frame.uploads.take_scene(&mut self.drawing.scene);
        (frame.uploads).take_kept_sprites(&mut self.drawing.scratch.kept_sprites);
        frame.picks.clear();
        #[cfg(feature = "dev")]
        if let Some(probe) = &mut frame.dev.probe {
            probe.tag = self.pick_ticket().0;
        }
        #[cfg(feature = "dev")]
        if self.dev.viewport.bare {
            return;
        }
        let [left, top] = viewport.origin.map(f64::from);
        let [width, height] = viewport.size.map(f64::from);
        for (pick, [x, y]) in self.frame.picks.drain(..) {
            // A NaN isn't in the view, because no range contains it.
            let [x, y] = [x.floor() - left, y.floor() - top];
            if (0.0..width).contains(&x) && (0.0..height).contains(&y) {
                let pixel = [x as u32, y as u32];
                frame
                    .picks
                    .push(gg_renderer::PixelPick { tag: pick.0, pixel });
            } else {
                self.frame.unseen.push(pick);
            }
        }
    }

    /// Ends a frame that isn't handed off, because nobody sees it: forgets what the layers drew and
    /// asked of its view.
    ///
    /// Its picks are answered `None`. Audio hears from where the view would have seen. What's been
    /// added waits for the next frame handed off, which keeps nothing of the view before it
    /// ([`RenderData::jumped`](gg_renderer::RenderData::jumped)).
    pub(crate) fn forget_frame(&mut self) {
        let viewpoint = self
            .view
            .viewpoint
            .take()
            .or_else(|| self.unseen_viewpoint());
        if let (Some(viewpoint), Some(area)) = (viewpoint, self.view.area) {
            (self.output.audio).hear_from(&viewpoint, area.size, &self.world);
        }
        self.frame.draws.clear();
        self.frame.over.clear();
        self.frame.canvas.clear();
        for canvas in &mut self.ui.uis.extra_canvas {
            canvas.clear();
        }
        self.ui.uis.handed_off();
        self.frame.dark = false;
        self.frame.outline = None;
        self.view.went_unseen = true;
        let picks = self.frame.picks.drain(..).map(|(pick, _)| pick);
        self.frame.unseen.extend(picks);
        self.take_answers(&[]);
    }

    /// The last viewpoint drawn from, once one was, moved to where its camera is now.
    fn unseen_viewpoint(&self) -> Option<Viewpoint> {
        let drawn = self.view.drawn?;
        let camera = match self.view.seer {
            Some((Seer::Camera(camera), _)) => self.world.entity(camera),
            _ => None,
        };
        let now = camera.and_then(|camera| self.world.global_transform(camera).ok());
        Some(now.map_or(drawn, |now| Viewpoint {
            position: now.matrix.translation,
            rotation: now.rotation,
            ..drawn
        }))
    }

    /// Takes `answers`, which came back with the frame taken back from the render thread.
    ///
    /// Each answer is a pick's ticket number with the ID the view showed at its pixel. They replace
    /// the earlier answers. Picks the last frame handed off outside the view are answered `None`.
    pub(crate) fn take_answers(&mut self, answers: &[(u64, u64)]) {
        self.frame.picked.clear();
        for &(tag, id) in answers {
            self.frame.picked.push((Pick(tag), EntityId::new(id)));
        }
        for pick in self.frame.unseen.drain(..) {
            self.frame.picked.push((pick, None));
        }
    }
}

/// Spatial query for gathering `frame`'s lights against `viewport`.
fn light_query(frame: &Extracted, viewport: Viewport) -> LightQuery {
    #[cfg(feature = "dev")]
    let path_traced = matches!(
        frame
            .dev
            .view_mode
            .as_ref()
            .map(crate::api::ViewMode::renderer),
        Some(gg_renderer::ViewMode::PathTraced { .. })
    );
    #[cfg(not(feature = "dev"))]
    let path_traced = false;
    let has_bounce = frame
        .bounce_light
        .is_some_and(|b| b.spacing.is_finite() && b.spacing > 0.0);
    let rt_refl_dist = frame
        .reflections
        .filter(|r| {
            r.ray_traced && r.distance > 0.0 && r.thickness.is_finite() && r.thickness > 0.0
        })
        .map(|r| r.distance);
    if path_traced
        || has_bounce
        || viewport.size[0] == 0
        || viewport.size[1] == 0
        || rt_refl_dist.is_some_and(|d| !d.is_finite())
    {
        LightQuery::Unbounded {
            eye: frame.viewpoint.position,
        }
    } else {
        LightQuery::Frustum {
            frustum: FrustumPlanes::from_viewpoint(&frame.viewpoint, viewport.aspect()),
            expand: f64::from(rt_refl_dist.unwrap_or(0.0)),
            eye: frame.viewpoint.position,
        }
    }
}

/// The step between a frame's possible [origin](Context::origin)s on each axis.
///
/// It's also how far the view goes from the origin on one axis before the origin moves. It's a
/// power of two, so the origin is exact in `f32`. Positions within a step of the origin differ by
/// less than 0.25 mm in `f32`.
const ORIGIN_STEP: f64 = 1024.0;

/// What `viewpoint` sees of a view `size` pixels across and down, from `origin`, if it looks
/// straight down without perspective: its least and most corners on the XY plane, a unit wider
/// each way.
///
/// The view's size is the last frame's. Before a frame, it's taken as four times as wide as
/// high, which no view is wider than.
fn view_rect(viewpoint: &Viewpoint, size: Option<[u32; 2]>, origin: DVec3) -> Option<[Vec2; 2]> {
    let Projection::Orthographic { height, .. } = viewpoint.projection else {
        return None;
    };
    let rotation = viewpoint.rotation;
    let back = rotation * Vec3::Z;
    if !(back.z > 0.9999 && height.is_finite() && height > 0.0) {
        return None;
    }
    let aspect = match size {
        Some([across, down]) if across > 0 && down > 0 => across as f32 / down as f32,
        _ => 4.0,
    };
    let half = Vec2::new(height * aspect, height) / 2.0;
    let (right, up) = (
        (rotation * Vec3::X).truncate(),
        (rotation * Vec3::Y).truncate(),
    );
    let extent = right.abs() * half.x + up.abs() * half.y + Vec2::ONE;
    let middle = (viewpoint.position - origin).truncate().as_vec2();
    let rect = [middle - extent, middle + extent];
    rect.iter().all(|corner| corner.is_finite()).then_some(rect)
}

/// The origin of the next frame, after a frame drawn from `origin` whose view saw from `at`.
///
/// It's `origin` while `at` is within [`ORIGIN_STEP`] of it on every axis, or `at` isn't finite.
/// Otherwise it's `at` rounded to a multiple of the step on each axis. So it moves at most once
/// per half step the view travels, and never for a view within a step of the world's origin.
pub(super) fn followed(origin: DVec3, at: DVec3) -> DVec3 {
    let near = (at - origin).abs().cmple(DVec3::splat(ORIGIN_STEP)).all();
    if near || !at.is_finite() {
        return origin;
    }
    (at / ORIGIN_STEP).round() * ORIGIN_STEP
}

/// `transform`, which places something in the world, placed relative to `origin` instead.
fn relative(transform: Mat4, origin: DVec3) -> Mat4 {
    let mut relative = transform;
    relative.w_axis -= origin.as_vec3().extend(0.0);
    relative
}

/// How wide the edges of cells draw, in points: as wide as colliders' outlines.
#[cfg(feature = "dev")]
const CELL_WIDTH: f32 = 2.0;

/// How many draws a part of a frame added, from `before` to `after`.
#[cfg(feature = "dev")]
fn count(before: usize, after: usize) -> u32 {
    u32::try_from(after.saturating_sub(before)).unwrap_or(u32::MAX)
}

/// The color of the edges of a cell that's in, as [`Context::draw_cells`] draws them.
///
/// It's a light blue, distinct from the grid's axes' colors.
#[cfg(feature = "dev")]
const CELL_IN: Vec4 = Vec4::new(0.3, 0.7, 1.0, 0.9);

/// The color of the edges of a refused cell, as [`Context::draw_cells`] draws them.
#[cfg(feature = "dev")]
const CELL_REFUSED: Vec4 = Vec4::new(1.0, 0.25, 0.2, 0.9);
