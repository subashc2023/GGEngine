//! The game's pointer: its image, its size, and who draws it.
//!
//! - An app that gives no image ([`App::pointer`]), in a run that applies no player's settings
//!   ([`Context::set_player_settings`]), keeps the OS's cursor, and nothing here runs.
//! - A hardware pointer is a cursor the OS draws, made at the size it shows at.
//! - A software pointer is the same image on the canvas, over everything the layers drew, while the
//!   OS's cursor is hidden.
//! - Both show only over the game's view. The development UI keeps egui's cursors over its panels.
//! - A gamepad's stick can move it ([`Context::set_stick_as_mouse`]). The engine draws it then,
//!   because the OS's cursor stays where the mouse left it.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use gg_core::math::{Mat4, Vec2, Vec3};
use gg_core::{Error, Result};
use gg_renderer::{Draws, Sprite, Texture, Textures, Viewport};
use tracing::{debug, warn};
use winit::error::ExternalError;
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::{CursorGrabMode, CursorIcon, CustomCursor, Window};

#[cfg(doc)]
use crate::App;
use crate::codes;
use crate::image::Image;
use crate::{Context, Event, Pad, Stick};

/// The longer side of a pointer's image at its usual size, in logical pixels, as most systems'
/// cursors have it.
const SIDE: f64 = 32.0;

/// How many of the view's heights a stick pushed all the way moves the pointer in a second.
const STEERS: f64 = 1.3;

/// How many of the mouse's raw units such a stick is in a second. At the 0.002 radians a unit that
/// first-person games usually turn by, that's 160 degrees.
const TURNS: f64 = 1_400.0;

/// The longest step a stick takes in the mouse's place, in seconds, so a frame that took long
/// doesn't throw the pointer across the view.
const LONGEST_STEER: f64 = 0.05;

/// The engine's own pointer: a white arrow with a fine dark edge, and its tip in the image's
/// pixels.
static ARROW: &[u8] = include_bytes!("../assets/front_end/pointer.png");
const ARROW_TIP: [u32; 2] = [60, 48];

/// How the game's pointer shows ([`Context::pointer`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pointer {
    pub kind: PointerKind,
    /// How large it shows, from 1, its usual size, to 3 times that.
    ///
    /// At 1, the image's longer side is 32 logical pixels, however many the image has.
    pub size: f32,
    /// Whether it's kept inside the window while that's fullscreen, so it doesn't slip onto another
    /// monitor. Windows, X11 and Wayland can. macOS can't, and there it changes nothing.
    pub confined: bool,
}

impl Default for Pointer {
    /// The OS draws it, at its usual size, free to leave the window.
    fn default() -> Self {
        Self {
            kind: PointerKind::Hardware,
            size: 1.0,
            confined: false,
        }
    }
}

/// Who draws the game's pointer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PointerKind {
    /// The OS, apart from the frames, so it doesn't lag behind the mouse.
    ///
    /// On macOS its image has a pixel a point, so it's softer on a Retina display than a software
    /// pointer.
    #[default]
    Hardware,
    /// The engine, with the frame, so what's dragged stays under it and captures show it. It's a
    /// frame or so behind the mouse.
    ///
    /// The OS draws it while the window is out of focus, where frames come slower.
    Software,
}

/// What shows at the cursor, from [`Context::show_pointer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shown {
    /// The OS's own cursor, or the one egui asks for.
    Os,
    /// No cursor of the OS's: the engine draws the pointer, or it's hidden.
    Hidden,
    /// The pointer's image, as the OS's cursor ([`Pointers::cursor`]).
    Image,
    /// On Windows, a clear pixel as the OS's cursor while the pointer is hidden and no grab holds
    /// the cursor.
    ///
    /// There winit clips a confined cursor that's hidden to the window's middle pixel
    /// (`refresh_os_cursor` in its `window_state.rs`). The cursor would stay there and send no
    /// moves, so the mouse could bring no pointer back. A clear cursor is clipped to the window.
    Clear,
}

/// What shows of the OS's cursor while the pointer is hidden and no grab holds the cursor.
pub(crate) const HIDES: Shown = if cfg!(windows) {
    Shown::Clear
} else {
    Shown::Hidden
};

/// [`Shown::Clear`]'s image, a pixel of RGBA. egui-winit keeps the cursor it made of an image while
/// the image's allocation is the same, so it makes this one once.
static CLEAR: LazyLock<Arc<[u8]>> = LazyLock::new(|| Arc::from(&[0; 4][..]));

/// The pointer's image at a size it shows at, as RGBA8 rows, top first, alpha not multiplied in.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Made {
    pub(crate) size: [u16; 2],
    pub(crate) hotspot: [u16; 2],
    pub(crate) pixels: Arc<[u8]>,
}

/// A run's pointer.
#[derive(Default)]
pub(crate) struct Pointers {
    /// As a layer set it. `None` for an app without a pointer of its own.
    set: Option<Pointer>,
    /// The app's PNG and its hotspot. `None` for the engine's arrow.
    given: Option<(&'static [u8], [u32; 2])>,
    /// The image decoded, and its hotspot, from when it first shows.
    image: Option<(Image, [u32; 2])>,
    /// The image as the OS last took it, and as the engine last drew it.
    cursor: Option<Made>,
    drawn: Option<Made>,
    /// What the engine draws it from, a square this many pixels across, `drawn` at its top left.
    texture: Option<(Texture, u32)>,
    /// Whether the texture couldn't be made. The OS draws the pointer then.
    broken: bool,
    /// The cursor in the main window's physical pixels, while it's inside. Unlike
    /// [`Input::cursor`](crate::Input::cursor), it follows the cursor over egui too.
    at: Option<[f64; 2]>,
    /// `moves` as the cursor was last seen there. A window that moves or changes size under a
    /// still cursor sends no word of where the cursor now is in it.
    seen: u32,
    /// Whether the frame being made draws the pointer, and whether the OS's cursor is hidden for
    /// another reason than a grab, both as last decided.
    draws: bool,
    hidden: bool,
    /// The stick that stands in for the mouse while a pad is in use, and how far it's pushed.
    stick: Option<Stick>,
    tilt: Vec2,
    /// The pad that pushes it.
    pushes: Option<Pad>,
    /// Whether the event that the layers now hear is such a stick's, and not the mouse's.
    pub(crate) by_stick: bool,
    /// Where the stick has the pointer, in the window's physical pixels, since a pad was last used.
    steered: Option<[f64; 2]>,
    /// Whether the pointer is the stick's in this frame, and so drawn there.
    steers: bool,
    /// Counts the window's moves and resizes, after which it may be fullscreen, or no longer.
    moves: u32,
}

impl Pointers {
    /// Uses the app's own image, `png`, whose point is `hotspot`. `None` leaves the pointer as it
    /// is.
    pub(crate) fn give(&mut self, png: Option<(&'static [u8], [u32; 2])>) {
        if png.is_some() {
            self.given = png;
            self.set = Some(Pointer::default());
        }
    }

    /// Whether the OS's cursor is hidden, apart from a grab.
    pub(crate) fn hidden(&self) -> bool {
        self.hidden
    }

    /// Notes what `event` says of where the cursor and the window are.
    pub(crate) fn window_event(&mut self, event: &WindowEvent) {
        match event {
            WindowEvent::CursorMoved { position, .. } => self.put([position.x, position.y]),
            WindowEvent::CursorLeft { .. } => self.at = None,
            WindowEvent::Resized(_) | WindowEvent::Moved(_) => self.moves += 1,
            _ => {}
        }
    }

    /// Notes that the cursor is at `at` in the main window's physical pixels, as after the window
    /// put it there, which sends a move only on some platforms.
    pub(crate) fn put(&mut self, at: [f64; 2]) {
        (self.at, self.seen) = (Some(at), self.moves);
    }

    /// Where the cursor is in the main window's physical pixels, if it was seen inside since the
    /// window last moved or changed size.
    pub(crate) fn seen_at(&self) -> Option<[f64; 2]> {
        self.at.filter(|_| self.seen == self.moves)
    }

    /// Notes how far `event` has the stick that stands in for the mouse.
    pub(crate) fn tilt(&mut self, event: &Event<'_>) {
        match *event {
            Event::PadStick { pad, stick, value } if self.stick == Some(stick) => {
                // Another pad's, as it comes to rest, doesn't let go of this one's.
                if value != Vec2::ZERO || self.pushes == Some(pad) {
                    (self.tilt, self.pushes) = (value, Some(pad));
                }
            }
            Event::Focused(false) => self.tilt = Vec2::ZERO,
            _ => {}
        }
    }

    /// The image for the OS to show, in a window of `scale` physical pixels per logical pixel.
    pub(crate) fn cursor(&mut self, scale: f64) -> &Made {
        // winit has macOS show an image's pixel at a point each.
        let scale = if cfg!(target_os = "macos") {
            1.0
        } else {
            scale
        };
        let side = self.side(scale);
        if self.cursor.as_ref().is_none_or(|made| longer(made) != side) {
            // Made before the last one drops, so their pixels are at different addresses.
            // egui-winit tells cursors apart by that.
            let made = self.make(side);
            self.cursor = Some(made);
        }
        self.cursor.as_ref().expect("just made")
    }

    /// Draws the pointer on `canvas`, in the pixels of the view at `viewport`, if the frame draws
    /// it and the cursor is inside the view.
    ///
    /// The image's pixels fall on the view's, so it's as sharp as the OS's. It allocates only as
    /// the image first shows at a size.
    pub(crate) fn draw(
        &mut self,
        textures: &mut Textures,
        canvas: &mut Draws,
        viewport: Viewport,
        scale: f64,
    ) {
        let at = match self.steers {
            true => self.steered,
            false => self.at.filter(|_| self.draws),
        };
        let Some([x, y]) = at else {
            return;
        };
        let [x, y] = [
            x - f64::from(viewport.origin[0]),
            y - f64::from(viewport.origin[1]),
        ];
        let [across, down] = viewport.size.map(f64::from);
        if !((0.0..across).contains(&x) && (0.0..down).contains(&y)) {
            return;
        }
        let side = self.side(scale);
        if self.drawn.as_ref().is_none_or(|made| longer(made) != side) {
            let made = self.make(side);
            if let Err(error) = self.upload(textures, &made) {
                warn!(
                    code = error.code().as_str(),
                    "{error:#}; the OS draws the pointer"
                );
                self.broken = true;
                return;
            }
            self.drawn = Some(made);
        }
        let (Some(made), Some((texture, square))) = (&self.drawn, self.texture) else {
            return;
        };
        let size = Vec2::from(made.size.map(f32::from));
        let hotspot = Vec2::from(made.hotspot.map(f32::from));
        let corner = Vec2::new(x.floor() as f32, y.floor() as f32) - hotspot;
        let middle = corner + size / 2.0;
        let at = Vec3::new(middle.x, viewport.size[1] as f32 - middle.y, 0.0);
        canvas.clip(None);
        canvas.push_sprite(
            Mat4::from_translation(at) * Mat4::from_scale(size.extend(1.0)),
            Sprite {
                texture: Some(texture),
                rect: [Vec2::ZERO, size / square as f32],
                ..Sprite::default()
            },
        );
    }

    /// The image's longer side, in pixels, at `scale` physical pixels per logical pixel.
    fn side(&self, scale: f64) -> u32 {
        let size = self.set.unwrap_or_default().size;
        (SIDE * f64::from(size) * scale).round().clamp(1.0, 1024.0) as u32
    }

    /// Puts `made` in the texture, which is written rather than streamed, so no frame shows its
    /// stand-in.
    fn upload(&mut self, textures: &mut Textures, made: &Made) -> Result<()> {
        let square = longer(made).next_power_of_two();
        let texture = match self.texture {
            Some((texture, across)) if across >= square => texture,
            old => {
                let blank = vec![0; (square * square * 4) as usize];
                let texture = textures.add_written("pointer", [square; 2], &blank)?;
                if let Some((old, _)) = old {
                    textures.remove(old);
                }
                self.texture = Some((texture, square));
                texture
            }
        };
        textures.write(texture, [0, 0], made.size.map(u32::from), &made.pixels);
        Ok(())
    }

    /// The image with its longer side `side` pixels.
    fn make(&mut self, side: u32) -> Made {
        let (image, hotspot) = self.image.get_or_insert_with(|| {
            let given = self.given.map(|(png, hotspot)| decode(png, hotspot));
            let given = given.and_then(|image| {
                image
                    .inspect_err(|error| warn!(code = error.code().as_str(), "{error:#}"))
                    .ok()
            });
            given.unwrap_or_else(|| {
                decode(ARROW, ARROW_TIP).expect("the engine's pointer is a PNG with its tip inside")
            })
        });
        resized(image, *hotspot, side)
    }
}

/// `made`'s longer side, in pixels.
fn longer(made: &Made) -> u32 {
    u32::from(made.size[0].max(made.size[1]))
}

/// The pointer's image from `png`, with its `hotspot`.
///
/// Fails with `engine.pointer` if it doesn't decode, or its hotspot is outside it.
fn decode(png: &[u8], hotspot: [u32; 2]) -> Result<(Image, [u32; 2])> {
    let failed = |why: String| {
        let message = format!(
            "can't show the app's pointer, which {why}; the engine's own shows in its place"
        );
        Error::new(codes::ENGINE_POINTER, message)
    };
    let image = crate::image::decode_png(png).map_err(failed)?;
    let [width, height] = image.size;
    if hotspot[0] >= width || hotspot[1] >= height {
        return Err(failed(format!(
            "is {width} by {height} pixels, so its hotspot {hotspot:?} is outside it"
        )));
    }
    Ok((image, hotspot))
}

/// `image` with its longer side `side` pixels, and its hotspot at the same place in it.
///
/// Each pixel is the mean of what it covers, weighted by alpha, so transparent pixels' colors don't
/// bleed in.
fn resized(image: &Image, hotspot: [u32; 2], side: u32) -> Made {
    let long = f64::from(image.size[0].max(image.size[1]));
    let shrink = f64::from(side) / long;
    let size = (image.size).map(|from| (f64::from(from) * shrink).round().max(1.0) as u32);
    let [width, height] = image.size.map(|side| side as usize);
    // The span of source pixels that pixel `to` of `of` covers, and how much of each.
    let covers = |to: u32, of: u32, from: usize| {
        let step = from as f64 / f64::from(of);
        let (start, end) = (f64::from(to) * step, f64::from(to + 1) * step);
        let last = (end.ceil() as usize).min(from);
        (start as usize..last).map(move |at| {
            let cover = end.min(at as f64 + 1.0) - start.max(at as f64);
            (at, cover as f32)
        })
    };
    let columns: Vec<Vec<(usize, f32)>> = (0..size[0])
        .map(|x| covers(x, size[0], width).collect())
        .collect();
    let mut pixels = Vec::with_capacity((size[0] * size[1] * 4) as usize);
    for y in 0..size[1] {
        for column in &columns {
            let (mut color, mut alpha, mut whole) = ([0.0; 3], 0.0, 0.0);
            for (row, down) in covers(y, size[1], height) {
                for &(at, across) in column {
                    let from = &image.pixels[(row * width + at) * 4..][..4];
                    let cover = down * across;
                    let opaque = cover * f32::from(from[3]);
                    for (sum, &channel) in color.iter_mut().zip(from) {
                        *sum += opaque * f32::from(channel);
                    }
                    alpha += opaque;
                    whole += cover;
                }
            }
            let shown = color.map(|sum| match alpha > 0.0 {
                true => (sum / alpha).round() as u8,
                false => 0,
            });
            pixels.extend_from_slice(&shown);
            pixels.push((alpha / whole).round() as u8);
        }
    }
    let point = |axis: usize| {
        let at = (f64::from(hotspot[axis]) * shrink).round() as u32;
        at.min(size[axis] - 1) as u16
    };
    Made {
        size: size.map(|side| side as u16),
        hotspot: [point(0), point(1)],
        pixels: pixels.into(),
    }
}

impl Context {
    /// How the game's pointer shows in place of the OS's cursor, by the player's settings
    /// ([`set_player_settings`](Self::set_player_settings)). A run that never applied any, and keeps
    /// the OS's cursor, has the default.
    ///
    /// Its image is the app's ([`App::pointer`]), else the engine's white arrow. It shows over the
    /// game's view while the cursor isn't grabbed. It hides while the player last used a gamepad
    /// ([`input_device`](Self::input_device)), and comes back as the mouse moves. In the
    /// [front end](crate::FrontEnd)'s menus it hides while they use keys, too.
    ///
    /// The development UI keeps its own cursors over its panels. Headless and embedded runs have no
    /// pointer.
    pub fn pointer(&self) -> Pointer {
        self.player.pointers.set.unwrap_or_default()
    }

    /// Shows the game's pointer as `pointer` says, from the next frame. Only the player's settings
    /// set it, because they would write over a game's.
    ///
    /// # Panics
    ///
    /// - If the size isn't from 1 to 3.
    pub(crate) fn set_pointer(&mut self, pointer: Pointer) {
        assert!(
            (1.0..=3.0).contains(&pointer.size),
            "a pointer's size is from 1 to 3, not {}",
            pointer.size
        );
        self.player.pointers.set = Some(pointer);
    }

    /// Has a gamepad's `stick` stand in for the mouse, so that a game made for the mouse plays by
    /// gamepad, or no stick with `None`, as at first.
    ///
    /// It does while the player uses a gamepad and the [front end](crate::FrontEnd)'s menus don't
    /// show. The further it's pushed, the faster it goes, so small pushes aim finely.
    ///
    /// - While the cursor is free, it moves the pointer: [`Event::CursorMoved`] and
    ///   [`Input::cursor`]. The pointer starts in the view's middle and stays in the view. The engine
    ///   draws it there, in every kind of run. A layer that follows the world under it reads it
    ///   each frame, because the camera moves too.
    /// - While the cursor is grabbed, it looks about: [`Event::MouseMotion`], and so
    ///   [`Grab::Motion`](crate::Grab::Motion).
    ///
    /// The player has their own sensitivity for it. The layers still hear the stick, and the
    /// buttons are the game's own bindings.
    ///
    /// [`Input::cursor`]: crate::Input::cursor
    pub fn set_stick_as_mouse(&mut self, stick: Option<Stick>) {
        if self.player.pointers.stick != stick {
            (self.player.pointers.stick, self.player.pointers.tilt) = (stick, Vec2::ZERO);
        }
    }

    /// Goes on with the stick that stands in for the mouse, for a frame `dt` after the last.
    /// Returns what the layers hear, if anything moved.
    pub(crate) fn steer(&mut self, dt: Duration) -> Option<Event<'static>> {
        let view = self.view().filter(|_| !self.ui.front.takes_input);
        let (grabbed, speed) = (
            self.cursor_grabbed(),
            self.player_settings().stick_sensitivity,
        );
        let pointers = &mut self.player.pointers;
        pointers.steers = false;
        if pointers.stick.is_none() || !self.player.devices.on_pad() {
            pointers.steered = None;
            return None;
        }
        let Viewport { origin, size } = view?;
        let dt = dt.as_secs_f64().min(LONGEST_STEER);
        let pushed = pointers.tilt * pointers.tilt.length();
        let way = [pushed.x, -pushed.y].map(|way| f64::from(way) * dt);
        if grabbed {
            // The sensitivity is the grab's to apply.
            let [x, y] = way.map(|way| way * TURNS);
            return (way != [0.0; 2]).then_some(Event::MouseMotion { x, y });
        }
        let (origin, size) = (origin.map(f64::from), size.map(f64::from));
        let middle = [0, 1].map(|axis| origin[axis] + size[axis] / 2.0);
        let from = pointers.steered.unwrap_or(middle);
        let to = [0, 1].map(|axis| {
            let last = origin[axis] + (size[axis] - 1.0).max(0.0);
            let by = way[axis] * STEERS * size[1] * f64::from(speed);
            (from[axis] + by).clamp(origin[axis], last)
        });
        pointers.steers = true;
        let moved = pointers.steered.replace(to) != Some(to);
        moved.then_some(Event::CursorMoved { x: to[0], y: to[1] })
    }

    /// Decides what shows at the cursor, and whether the frame being made draws the pointer.
    ///
    /// `over` says whether the cursor is over the game's view, and not the development UI. The
    /// window's cursor may be `grabbed`, and the window `focused`.
    pub(crate) fn show_pointer(&mut self, over: bool, grabbed: bool, focused: bool) -> Shown {
        let away = self.player.devices.on_pad() || self.ui.front.hides_pointer;
        let pointers = &mut self.player.pointers;
        (pointers.draws, pointers.hidden) = (false, false);
        if pointers.steers && over {
            pointers.hidden = true;
            return if grabbed { Shown::Hidden } else { HIDES };
        }
        let Some(pointer) = pointers.set.filter(|_| over) else {
            return Shown::Os;
        };
        // Out of focus, frames come too slowly to draw it.
        let software = pointer.kind == PointerKind::Software && focused && !pointers.broken;
        pointers.draws = software && !away && !grabbed;
        pointers.hidden = software || away;
        if grabbed {
            Shown::Hidden
        } else if pointers.hidden {
            HIDES
        } else {
            Shown::Image
        }
    }

    /// Has egui's `output` show the pointer, where egui asks for no cursor of its own, and no
    /// cursor at all while the cursor is `grabbed`.
    ///
    /// `over`, `grabbed` and `focused` are as [`show_pointer`](Self::show_pointer) takes them.
    #[cfg(feature = "dev")]
    fn show_pointer_in_egui(
        &mut self,
        output: &mut egui::PlatformOutput,
        over: bool,
        grabbed: bool,
        focused: bool,
    ) {
        let over = over && output.cursor_icon == egui::CursorIcon::Default;
        match self.show_pointer(over, grabbed, focused) {
            Shown::Os => {}
            Shown::Hidden => output.cursor_icon = egui::CursorIcon::None,
            Shown::Clear => {
                output.cursor_image = Some(egui::CustomCursorImage {
                    rgba: Arc::clone(&CLEAR),
                    size: [1, 1],
                    hotspot: [0, 0],
                });
            }
            Shown::Image => {
                let scale = self.scale();
                let Made {
                    size,
                    hotspot,
                    pixels,
                } = self.player.pointers.cursor(scale).clone();
                output.cursor_image = Some(egui::CustomCursorImage {
                    rgba: pixels,
                    size,
                    hotspot,
                });
            }
        }
        // egui shows its widgets' hover cursor unless told it's hidden. It's told after the pointer
        // is decided, so `hidden` says what shows over the view as the grab ends. Otherwise the
        // window would show a cursor that egui-winit, having hidden it already, doesn't hide again.
        if grabbed {
            output.cursor_icon = egui::CursorIcon::None;
        }
    }
}

/// What the main window was last told of the pointer. It does nothing until an app has one.
#[derive(Default)]
pub(crate) struct WindowPointer {
    /// What it shows, its image's side, and whether the cursor was grabbed, which shows or hides it
    /// too.
    told: Option<(Shown, u32, bool)>,
    /// What [`confine`](Self::confine) last looked at, and whether it confined the cursor.
    looked: Option<(bool, bool, u32)>,
    confined: bool,
    /// [`Shown::Clear`]'s cursor, made the first time it shows.
    clear: Option<CustomCursor>,
}

impl WindowPointer {
    /// Shows `cx`'s pointer through `output`, in a frame that ran an egui pass: egui-winit then
    /// shows what the output says. A `grabbed` cursor shows nothing.
    ///
    /// `over` is whether the cursor is over the game's view, and not over egui.
    #[cfg(feature = "dev")]
    pub(crate) fn show_in_egui(
        &mut self,
        cx: &mut Context,
        output: &mut egui::PlatformOutput,
        over: bool,
        grabbed: bool,
        focused: bool,
    ) {
        self.told = None;
        cx.show_pointer_in_egui(output, over, grabbed, focused);
    }

    /// Shows `cx`'s pointer in `window`, in a frame that ran no egui pass.
    pub(crate) fn show(
        &mut self,
        event_loop: &ActiveEventLoop,
        window: &Window,
        cx: &mut Context,
        grabbed: bool,
        focused: bool,
    ) {
        let shown = cx.show_pointer(true, grabbed, focused);
        if shown == Shown::Os {
            // Only an app that had a pointer before its restart in place was told of one.
            if self.told.take().is_some() {
                window.set_cursor(CursorIcon::Default);
                window.set_cursor_visible(!grabbed);
            }
            return;
        }
        let made = cx.player.pointers.cursor(window.scale_factor());
        let told = (shown, longer(made), grabbed);
        if self.told.replace(told) == Some(told) {
            return;
        }
        if shown == Shown::Clear {
            let clear = self.clear.get_or_insert_with(|| {
                let source = CustomCursor::from_rgba(CLEAR.to_vec(), 1, 1, 0, 0);
                event_loop.create_custom_cursor(source.expect("a pixel is an image"))
            });
            window.set_cursor(clear.clone());
        }
        if shown == Shown::Image {
            let [width, height] = made.size;
            let [x, y] = made.hotspot;
            match CustomCursor::from_rgba(made.pixels.to_vec(), width, height, x, y) {
                Ok(source) => window.set_cursor(event_loop.create_custom_cursor(source)),
                Err(error) => warn!(
                    code = codes::ENGINE_POINTER.as_str(),
                    "The OS can't show the pointer: {error}; its own cursor shows"
                ),
            }
        }
        window.set_cursor_visible(shown != Shown::Hidden);
    }

    /// Keeps the cursor inside `window` while it's fullscreen, in focus and not `grabbed`, if the
    /// pointer asks, and lets it go otherwise.
    ///
    /// Call it after the grab has taken the cursor or let it go, which ends a confinement.
    pub(crate) fn confine(&mut self, window: &Window, cx: &Context, grabbed: bool, focused: bool) {
        let Some(pointer) = cx.player.pointers.set else {
            return;
        };
        if grabbed {
            (self.looked, self.confined) = (None, false);
            return;
        }
        // Asking the OS whether the window is fullscreen may allocate, so it isn't asked each
        // frame.
        let looked = Some((pointer.confined, focused, cx.player.pointers.moves));
        if self.looked == looked {
            return;
        }
        self.looked = looked;
        let confine = pointer.confined && focused && window.fullscreen().is_some();
        if confine == self.confined {
            return;
        }
        self.confined = confine;
        let mode = if confine {
            CursorGrabMode::Confined
        } else {
            CursorGrabMode::None
        };
        match window.set_cursor_grab(mode) {
            Ok(()) => debug!(confined = confine, "Cursor confined"),
            // An X server refuses while another client holds the pointer, such as a window
            // manager's switcher as the focus comes back. The next frame tries again.
            Err(ExternalError::Os(error)) => {
                (self.looked, self.confined) = (None, !confine);
                debug!("The cursor can't be confined yet: {error}");
            }
            // macOS, for one.
            Err(error) => debug!("The cursor can't be confined: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use winit::dpi::PhysicalPosition;
    use winit::event::DeviceId;

    use super::*;
    use crate::layer::Stack;
    use crate::render_thread::Extracted;
    use crate::{Align, InputDevice, Layer, Pad, PadButton};

    const VIEW: Viewport = Viewport {
        origin: [100, 50],
        size: [640, 360],
    };

    /// Draws a sprite on the canvas each update, clipped.
    struct Drawer;

    impl Layer for Drawer {
        fn update(&mut self, cx: &mut Context, _: Duration) {
            let mut canvas = cx.canvas([Align::Center; 2]);
            canvas.set_clip(Some([Vec2::splat(-10.0), Vec2::splat(10.0)]));
            canvas.draw_sprite(Mat4::IDENTITY, Sprite::default());
        }
    }

    fn software() -> Pointer {
        Pointer {
            kind: PointerKind::Software,
            ..Pointer::default()
        }
    }

    fn moved(cx: &mut Context, x: f64, y: f64) {
        cx.player.pointers.window_event(&WindowEvent::CursorMoved {
            device_id: DeviceId::dummy(),
            position: PhysicalPosition::new(x, y),
        });
    }

    /// What a frame draws on the canvas, after the layer draws.
    fn canvas(stack: &mut Stack, cx: &mut Context) -> Draws {
        stack.update(cx, Duration::ZERO);
        let mut frame = Extracted::default();
        cx.extract(&mut frame, VIEW);
        frame.canvas
    }

    /// The layer's draws, then the pointer's if it's at `at`, a pixel of the view from its top
    /// left.
    fn expected(stack: &mut Stack, cx: &Context, at: Option<[f32; 2]>) -> Draws {
        let mut bare = Context::new(None);
        let mut draws = canvas(stack, &mut bare);
        if let Some([x, y]) = at {
            // The arrow is 32 pixels square, its tip 5 in and 4 down.
            let middle = Vec3::new(x - 5.0 + 16.0, 360.0 - (y - 4.0 + 16.0), 0.0);
            let scale = Mat4::from_scale(Vec3::new(32.0, 32.0, 1.0));
            draws.clip(None);
            let (texture, _) = cx.player.pointers.texture.expect("uploaded");
            let sprite = Sprite {
                texture: Some(texture),
                ..Sprite::default()
            };
            draws.push_sprite(Mat4::from_translation(middle) * scale, sprite);
        }
        draws
    }

    /// The software pointer draws over what the layers drew, with its tip at the cursor, and only
    /// over the view, in focus, with no grab and no pad in use.
    #[test]
    fn the_software_pointer_draws_last_and_only_when_it_should() {
        let mut stack = Stack::default();
        stack.push_layer(Drawer);
        let mut cx = Context::new(None);
        moved(&mut cx, 300.5, 200.0);
        // An app without a pointer keeps the OS's cursor.
        assert_eq!(cx.show_pointer(true, false, true), Shown::Os);
        let drawn = canvas(&mut stack, &mut cx);
        assert_eq!(drawn, expected(&mut stack, &cx, None));

        cx.set_pointer(software());
        assert_eq!(cx.show_pointer(true, false, true), HIDES);
        let drawn = canvas(&mut stack, &mut cx);
        let there = expected(&mut stack, &cx, Some([200.0, 150.0]));
        assert_eq!(drawn, there, "in the view's own pixels");

        // It's where the cursor was last seen, though the cursor moved after the layers drew.
        stack.update(&mut cx, Duration::ZERO);
        moved(&mut cx, 320.0, 210.0);
        let mut frame = Extracted::default();
        cx.extract(&mut frame, VIEW);
        let there = expected(&mut stack, &cx, Some([220.0, 160.0]));
        assert_eq!(frame.canvas, there);

        // Over the development UI, grabbed, and out of focus, where the OS draws it.
        for (over, grabbed, focused, shown) in [
            (false, false, true, Shown::Os),
            (true, true, true, Shown::Hidden),
            (true, false, false, Shown::Image),
        ] {
            assert_eq!(cx.show_pointer(over, grabbed, focused), shown);
            let drawn = canvas(&mut stack, &mut cx);
            assert_eq!(drawn, expected(&mut stack, &cx, None), "{shown:?}");
        }

        // Outside the view, and outside the window.
        for (x, y) in [(99.0, 200.0), (740.0, 200.0), (300.0, 49.0), (300.0, 410.0)] {
            moved(&mut cx, x, y);
            cx.show_pointer(true, false, true);
            let drawn = canvas(&mut stack, &mut cx);
            assert_eq!(drawn, expected(&mut stack, &cx, None), "{x}, {y}");
        }
        moved(&mut cx, 300.0, 200.0);
        let left = WindowEvent::CursorLeft {
            device_id: DeviceId::dummy(),
        };
        cx.player.pointers.window_event(&left);
        cx.show_pointer(true, false, true);
        let drawn = canvas(&mut stack, &mut cx);
        assert_eq!(drawn, expected(&mut stack, &cx, None), "left the window");
    }

    /// A grabbed cursor shows nothing in egui's output, and the pointer is still decided as over
    /// the view. So the window, which shows the cursor again as the grab ends unless the pointer
    /// hides it, leaves hidden what the frame after hides.
    #[cfg(feature = "dev")]
    #[test]
    fn a_grab_hides_egui_s_cursor_once_the_pointer_is_decided() {
        use egui::CursorIcon;

        let mut cx = Context::new(None);
        let shown = |cx: &mut Context, over: bool, grabbed: bool| {
            let mut output = egui::PlatformOutput::default();
            cx.show_pointer_in_egui(&mut output, over, grabbed, true);
            // Windows hides the cursor by a clear image where egui asks for none ([`Shown::Clear`]).
            let image = output.cursor_image.as_ref();
            if image.is_some_and(|image| image.rgba[..] == [0; 4]) {
                output.cursor_icon = CursorIcon::None;
            }
            (output.cursor_icon, cx.player.pointers.hidden())
        };
        // An app without a pointer keeps the OS's cursor, which only the grab hides.
        assert_eq!(shown(&mut cx, true, false), (CursorIcon::Default, false));
        assert_eq!(shown(&mut cx, true, true), (CursorIcon::None, false));
        // The engine draws a software pointer, so the OS's cursor stays hidden as the grab ends.
        cx.set_pointer(software());
        assert_eq!(shown(&mut cx, true, true), (CursorIcon::None, true));
        assert_eq!(shown(&mut cx, true, false), (CursorIcon::None, true));
        // Over the development UI, the grab hides egui's cursor, and its end shows it.
        assert_eq!(shown(&mut cx, false, true), (CursorIcon::None, false));
        assert_eq!(shown(&mut cx, false, false), (CursorIcon::Default, false));
        // The OS draws a hardware pointer, which shows again unless a pad is in use.
        cx.set_pointer(Pointer::default());
        assert_eq!(shown(&mut cx, true, true), (CursorIcon::None, false));
        let press = Event::PadButton {
            pad: Pad(0),
            button: PadButton::South,
            pressed: true,
        };
        cx.player.devices.record(&press, 1.0);
        assert_eq!(shown(&mut cx, true, true), (CursorIcon::None, true));
    }

    /// The cursor is known in the window from a move in it, or from the window putting it there,
    /// until it leaves or the window moves or changes size under it. It's still drawn where it
    /// was.
    #[test]
    fn the_cursor_is_seen_until_it_leaves_or_the_window_moves_under_it() {
        use winit::dpi::PhysicalSize;

        let mut cx = Context::new(None);
        assert_eq!(cx.player.pointers.seen_at(), None);
        moved(&mut cx, 300.0, 200.0);
        assert_eq!(cx.player.pointers.seen_at(), Some([300.0, 200.0]));
        for event in [
            WindowEvent::Resized(PhysicalSize::new(800, 600)),
            WindowEvent::Moved(PhysicalPosition::new(40, 30)),
        ] {
            cx.player.pointers.window_event(&event);
            assert_eq!(cx.player.pointers.seen_at(), None, "{event:?}");
            assert_eq!(cx.player.pointers.at, Some([300.0, 200.0]));
            moved(&mut cx, 300.0, 200.0);
            assert_eq!(cx.player.pointers.seen_at(), Some([300.0, 200.0]));
        }
        cx.player
            .pointers
            .window_event(&WindowEvent::Resized(PhysicalSize::new(640, 360)));
        cx.player.pointers.put([320.0, 180.0]);
        assert_eq!(cx.player.pointers.seen_at(), Some([320.0, 180.0]));
        let left = WindowEvent::CursorLeft {
            device_id: DeviceId::dummy(),
        };
        cx.player.pointers.window_event(&left);
        assert_eq!(cx.player.pointers.seen_at(), None);
    }

    /// Either kind hides while a pad is in use, and comes back as the mouse moves.
    #[test]
    fn the_pointer_hides_while_a_pad_is_used_until_the_mouse_moves() {
        for pointer in [Pointer::default(), software()] {
            let mut stack = Stack::default();
            let mut cx = Context::new(None);
            cx.set_pointer(pointer);
            let shown = cx.show_pointer(true, false, true);
            let press = Event::PadButton {
                pad: Pad(0),
                button: PadButton::South,
                pressed: true,
            };
            let _ = stack.event(&mut cx, &press);
            assert_eq!(cx.show_pointer(true, false, true), HIDES);
            assert!(cx.player.pointers.hidden() && !cx.player.pointers.draws);
            assert_eq!(cx.show_pointer(false, false, true), Shown::Os, "over egui");
            for x in [10.0, 30.0] {
                let _ = stack.event(&mut cx, &Event::CursorMoved { x, y: 10.0 });
            }
            assert_eq!(cx.show_pointer(true, false, true), shown);
            assert_eq!(
                cx.player.pointers.draws,
                pointer.kind == PointerKind::Software
            );
        }
    }

    /// A stick moves the pointer from the view's middle and keeps it in the view, while a pad is in
    /// use. Pushed half as far, it's a quarter as fast. With the cursor grabbed, it looks about.
    #[test]
    fn a_stick_stands_in_for_the_mouse() {
        let mut stack = Stack::default();
        let mut cx = Context::new(None);
        cx.extract(&mut Extracted::default(), VIEW);
        cx.set_stick_as_mouse(Some(Stick::Right));
        let pushed = |x: f32, y: f32| Event::PadStick {
            pad: Pad(0),
            stick: Stick::Right,
            value: Vec2::new(x, y),
        };
        let step = Duration::from_millis(10);
        let steer = |stack: &mut Stack, cx: &mut Context| {
            let before = cx.input().cursor();
            stack.steer(cx, step);
            cx.input().cursor() != before
        };
        let _ = stack.event(&mut cx, &Event::CursorMoved { x: 110.0, y: 60.0 });
        assert!(!steer(&mut stack, &mut cx), "the mouse's");
        let _ = stack.event(&mut cx, &pushed(1.0, 0.0));
        assert!(steer(&mut stack, &mut cx));
        let way = STEERS * 360.0 * 0.01;
        let [x, y] = cx.input().cursor().expect("a pointer");
        assert!((x - 420.0 - way).abs() < 1e-3 && y == 230.0, "{x}, {y}");
        let _ = stack.event(&mut cx, &pushed(0.0, 0.5));
        steer(&mut stack, &mut cx);
        let [_, up] = cx.input().cursor().expect("a pointer");
        assert!((y - up - way / 4.0).abs() < 1e-3, "{up}");
        assert_ne!(cx.input_device(), InputDevice::KeyboardMouse);
        assert_eq!(cx.show_pointer(true, false, true), HIDES);
        let drawn = canvas(&mut stack, &mut cx);
        let there = [x - 100.0, up - 50.0].map(|at| at.floor() as f32);
        assert_eq!(drawn, expected(&mut Stack::default(), &cx, Some(there)));
        let _ = stack.event(&mut cx, &pushed(-1.0, -1.0));
        for _ in 0..500 {
            steer(&mut stack, &mut cx);
        }
        assert_eq!(cx.input().cursor(), Some([100.0, 409.0]), "the corner");
        // Another pad's stick at rest lets go of nothing.
        let _ = stack.event(&mut cx, &pushed(1.0, 0.0));
        let rests = Event::PadStick {
            pad: Pad(1),
            stick: Stick::Right,
            value: Vec2::ZERO,
        };
        let _ = stack.event(&mut cx, &rests);
        assert!(steer(&mut stack, &mut cx), "the first pad's");
        cx.set_cursor_grabbed(true);
        let _ = stack.event(&mut cx, &pushed(1.0, 1.0));
        assert!(!steer(&mut stack, &mut cx), "grabbed");
        let way = f64::from(2.0_f32.sqrt()) * TURNS * 0.01;
        match cx.steer(step) {
            Some(Event::MouseMotion { x, y }) => {
                assert!((x - way).abs() < 1e-3 && (y + way).abs() < 1e-3, "{x}, {y}");
            }
            other => panic!("{other:?}"),
        }
        cx.set_cursor_grabbed(false);
        assert!(steer(&mut stack, &mut cx));
        for x in [110.0, 150.0] {
            let _ = stack.event(&mut cx, &Event::CursorMoved { x, y: 60.0 });
        }
        assert!(!steer(&mut stack, &mut cx), "the mouse's again");
        assert_eq!(cx.input().cursor(), Some([150.0, 60.0]));
    }

    /// The image is made at the pixels it shows at, its hotspot with it.
    #[test]
    fn the_image_is_made_at_the_size_it_shows_at() {
        let mut cx = Context::new(None);
        for (size, scale, side, tip) in [
            (1.0, 1.0, 32, [5, 4]),
            (1.0, 1.5, 48, [8, 6]),
            (3.0, 2.0, 192, [30, 24]),
        ] {
            cx.set_pointer(Pointer {
                size,
                ..Pointer::default()
            });
            let across = cx.player.pointers.side(scale);
            let made = cx.player.pointers.make(across);
            assert_eq!((made.size, made.hotspot), ([side; 2], tip));
            assert_eq!(made.pixels.len(), usize::from(side).pow(2) * 4);
            // White just inside the tip, and nothing at the far corner.
            let side = usize::from(side);
            let pixel = |x: usize, y: usize| &made.pixels[(y * side + x) * 4..][..4];
            let inside = pixel(side * 7 / 32, side * 10 / 32);
            assert_eq!(inside, [255; 4]);
            assert_eq!(pixel(side - 1, side - 1)[3], 0);
        }
        let (mac, scaled) = (
            cfg!(target_os = "macos"),
            cx.player.pointers.cursor(2.0).size,
        );
        assert_eq!(scaled, [if mac { 96 } else { 192 }; 2]);
    }

    /// A shrunk image keeps its shape and its colors where part of it is transparent, and a grown
    /// one its pixels.
    #[test]
    fn an_image_is_resized_by_what_each_pixel_covers() {
        let image = Image {
            size: [4, 2],
            // A red column, a transparent green one, and two blue ones.
            pixels: [
                [200, 0, 0, 255],
                [0, 255, 0, 0],
                [0, 0, 100, 255],
                [0, 0, 100, 255],
            ]
            .concat()
            .repeat(2),
            format: crate::image::Format::Rgba8,
        };
        let half = resized(&image, [3, 1], 2);
        assert_eq!((half.size, half.hotspot), ([2, 1], [1, 0]));
        assert_eq!(half.pixels[..], [200, 0, 0, 128, 0, 0, 100, 255]);
        let twice = resized(&image, [3, 1], 8);
        assert_eq!((twice.size, twice.hotspot), ([8, 4], [6, 2]));
        assert_eq!(twice.pixels[..8], [200, 0, 0, 255, 200, 0, 0, 255]);
    }

    /// An image that doesn't decode, or whose hotspot is outside it, gives way to the engine's.
    #[test]
    fn a_broken_image_gives_way_to_the_engine_s() {
        for (png, hotspot) in [(&b"not a png"[..], [0, 0]), (ARROW, [384, 0])] {
            let refused = decode(png, hotspot).expect_err("refused");
            assert_eq!(refused.code(), "engine.pointer");
            let mut pointers = Pointers::default();
            pointers.give(Some((png, hotspot)));
            let made = pointers.make(32);
            assert_eq!((made.size, made.hotspot), ([32; 2], [5, 4]));
        }
    }

    /// A larger image takes a larger texture, and a smaller one goes in the corner of the last. A
    /// frame that draws it as the last did allocates nothing.
    #[test]
    fn the_texture_grows_with_the_pointer() {
        let mut textures = Textures::default();
        let mut pointers = Pointers {
            at: Some([300.0, 200.0]),
            draws: true,
            ..Pointers::default()
        };
        let mut squares = Vec::new();
        for size in [1.0, 2.5, 1.5] {
            pointers.set = Some(Pointer { size, ..software() });
            let mut canvas = Draws::default();
            pointers.draw(&mut textures, &mut canvas, VIEW, 1.0);
            assert_eq!(canvas.len(), 1);
            let again = crate::allocations::counted(|| {
                canvas.clear();
                pointers.draw(&mut textures, &mut canvas, VIEW, 1.0);
            });
            assert_eq!((again.0, canvas.len()), (0, 1));
            squares.push(pointers.texture.expect("uploaded").1);
        }
        assert_eq!(squares, [32, 128, 128]);
    }
}
