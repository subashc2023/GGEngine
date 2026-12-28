//! The canvas: a game's own UI (HUDs, menus), apart from the development UI.
//!
//! Layers lay it out each frame as text and sprites in the view's space, anchored to the view's
//! edges and scaled with the view. The engine draws it over the world.

use std::ops::Range;

use gg_core::math::{Mat4, Vec2, Vec3};
use gg_renderer::{Draws, Panel, Room, Shaders, Sprite, Viewport};

use crate::assets::Assets;
use crate::font::Fonts;
use crate::{Align, TextEffects, TextStyle};

/// The view's height in canvas units, at any pixel size. Drawings scale with the height. The
/// width follows the aspect ratio: 1,920 at 16:9.
pub const CANVAS_HEIGHT: f32 = 1080.0;

/// This frame's canvas draws until they're handed off.
///
/// It holds the draws, each in canvas units from its anchor; where each anchor's run starts; and
/// the clip of later draws. It also holds each text's draws, with where its first baseline starts
/// once the text rests, in canvas units from the anchor.
#[derive(Default)]
pub(crate) struct Drawn {
    draws: Draws,
    anchors: Vec<(usize, [Align; 2])>,
    clip: Option<[Vec2; 2]>,
    texts: Vec<(Range<usize>, Vec2)>,
    /// Where [`reserve`](Self::reserve)'s callers this frame may have ended `texts` and
    /// `anchors`.
    promised: [usize; 2],
}

impl Drawn {
    /// Makes room for `room` after what it holds and what earlier calls made room for this frame,
    /// with as much again to spare: its draws, a text's place for each text, and an anchor.
    fn reserve(&mut self, room: Room) {
        let [texts, anchors] = &mut self.promised;
        *texts = (*texts).max(self.texts.len()) + room.texts;
        *anchors = (*anchors).max(self.anchors.len()) + 1;
        hold(&mut self.texts, *texts);
        hold(&mut self.anchors, *anchors);
        self.draws.reserve(room);
    }

    /// Places later draws from `anchor` and clips them to `clip` (canvas units from the anchor).
    /// A new anchor starts a run and sets the clip again, so the clip is placed with its run.
    fn anchor(&mut self, anchor: [Align; 2], clip: Option<[Vec2; 2]>) {
        let moved = self.anchors.last().is_none_or(|&(_, last)| last != anchor);
        if moved {
            self.anchors.push((self.draws.len(), anchor));
        }
        if clip != self.clip || moved && clip.is_some() {
            self.draws.clip(clip);
            self.clip = clip;
        }
    }

    /// Places this frame's draws in the pixels of a view `size`, from its bottom left.
    ///
    /// Each text then moves by half a pixel at most each way, so its first baseline starts on a
    /// pixel's corner. Its stems then fall across pixel rows as they would at the view's origin.
    /// One that's on its way moves by as much as it will at its end, so it never steps from pixel
    /// to pixel.
    ///
    /// It then swaps them into `into`. It forgets `into`'s old draws but keeps their memory for the
    /// next frame.
    pub(crate) fn place(&mut self, size: [u32; 2], into: &mut Draws) {
        let len = self.draws.len();
        let mut texts = self.texts.iter().peekable();
        for (i, &(start, anchor)) in self.anchors.iter().enumerate() {
            let end = self.anchors.get(i + 1).map_or(len, |&(next, _)| next);
            let placed = from_anchor(anchor, size);
            self.draws.place(start..end, placed);
            while let Some((glyphs, baseline)) = texts.next_if(|(glyphs, _)| glyphs.start < end) {
                let at = placed.transform_point3(baseline.extend(0.0)).truncate();
                self.draws
                    .translate(glyphs.clone(), (at.round() - at).extend(0.0));
            }
        }
        self.draws.hand_off(into);
        self.clear();
    }

    /// Forgets this frame's draws, but keeps their memory.
    pub(crate) fn clear(&mut self) {
        self.draws.clear();
        self.texts.clear();
        self.anchors.clear();
        self.clip = None;
        self.promised = [0; 2];
    }
}

/// Makes `vec` hold `end` items without growing, twice as many when it's short.
fn hold<T>(vec: &mut Vec<T>, end: usize) {
    if vec.capacity() < end {
        vec.reserve((2 * end).saturating_sub(vec.len()));
    }
}

/// Where `anchor` is on a view `size`, from its bottom left, and the pixels a canvas unit spans.
///
/// The view's height spans [`CANVAS_HEIGHT`] units.
fn anchored(anchor: [Align; 2], size: [u32; 2]) -> (Vec2, f32) {
    let [width, height] = size.map(|side| side as f32);
    let across = match anchor[0] {
        Align::Start => 0.0,
        Align::Center => width / 2.0,
        Align::End => width,
    };
    let up = match anchor[1] {
        Align::Start => height,
        Align::Center => height / 2.0,
        Align::End => 0.0,
    };
    (Vec2::new(across, up), height / CANVAS_HEIGHT)
}

/// The matrix from canvas space at `anchor` to a view `size`'s pixels, per [`anchored`].
fn from_anchor(anchor: [Align; 2], size: [u32; 2]) -> Mat4 {
    let (at, scale) = anchored(anchor, size);
    Mat4::from_translation(at.extend(0.0)) * Mat4::from_scale(Vec3::new(scale, scale, 1.0))
}

/// Where a layer draws on the game view's canvas, from an edge, corner or the middle of the view.
/// [`Context::canvas`](crate::Context::canvas) gives it.
pub struct Canvas<'a> {
    drawn: &'a mut Drawn,
    fonts: &'a mut Fonts,
    shaders: &'a mut Shaders,
    anchor: [Align; 2],
    /// Set by [`set_clip`](Self::set_clip).
    clip: Option<[Vec2; 2]>,
    /// The view as the last frame handed it off, and the cursor, in the main window's pixels.
    view: Option<Viewport>,
    cursor: Option<[f64; 2]>,
}

impl<'a> Canvas<'a> {
    pub(crate) fn new(
        drawn: &'a mut Drawn,
        fonts: &'a mut Fonts,
        shaders: &'a mut Shaders,
        anchor: [Align; 2],
        view: Option<Viewport>,
        cursor: Option<[f64; 2]>,
    ) -> Self {
        Self {
            drawn,
            fonts,
            shaders,
            anchor,
            clip: None,
            view,
            cursor,
        }
    }

    /// The same canvas, drawing the trimmed sheets among `assets` as their textures hold them.
    pub(crate) fn of(self, assets: &Assets) -> Self {
        self.drawn.draws.set_packed_sheets(assets.packed().0);
        self
    }

    /// Shows later draws only within `clip`.
    ///
    /// `clip` is a rectangle in canvas units from the anchor, +Y up, least corner then greatest.
    /// Edges snap to the nearest pixel. `None` clips nothing, and is the start. Each clip is its
    /// own scissor. So changing it at each draw costs a draw each instead of one instanced draw.
    pub fn set_clip(&mut self, clip: Option<[Vec2; 2]>) {
        self.clip = clip;
    }

    /// Makes room for drawing `room`, none of its texts of more than `longest` glyphs, after what
    /// this frame's canvas holds and what earlier calls made room for. So drawing no more than
    /// that allocates nothing, wherever the draws before ended ([`Draws::reserve`]).
    pub(crate) fn reserve(&mut self, room: Room, longest: usize) {
        self.fonts.reserve_glyphs(longest);
        self.drawn.reserve(room);
    }

    /// Draws `sprite` this frame, placed by `transform` from the anchor.
    ///
    /// It draws within the clip, over everything drawn before, the world too. Unscaled it's a unit
    /// square ([`Sprite`]), so 400 units across is scale 400. It belongs to no entity: a
    /// [pick](crate::Context::pick) on top of it finds none.
    pub fn draw_sprite(&mut self, transform: Mat4, sprite: Sprite) {
        self.drawn.anchor(self.anchor, self.clip);
        self.drawn.draws.push_sprite(transform, sprite);
    }

    /// Like [`draw_sprite`](Self::draw_sprite) for `panel`, its middle placed by `transform`.
    ///
    /// A panel has its own size ([`Panel`]), so an unscaled transform gives it in canvas units.
    pub fn draw_panel(&mut self, transform: Mat4, panel: &Panel) {
        self.drawn.anchor(self.anchor, self.clip);
        self.drawn.draws.push_panel(self.shaders, transform, panel);
    }

    /// Like [`draw_sprite`](Self::draw_sprite) for `text` in `style`, its origin placed by
    /// `transform`.
    ///
    /// It's laid out like [`Context::draw_text`](crate::Context::draw_text), with an em of
    /// `style.size` canvas units.
    ///
    /// # Panics
    ///
    /// If `style.font` is another context's.
    pub fn draw_text(&mut self, transform: Mat4, text: &str, style: &TextStyle) {
        self.draw_text_with(transform, text, style, &TextEffects::default());
    }

    /// Like [`draw_text`](Self::draw_text), with `effects`: tracking, line height, a fade, an
    /// outline or a shadow.
    ///
    /// # Panics
    ///
    /// If `style.font` is another context's.
    pub fn draw_text_with(
        &mut self,
        transform: Mat4,
        text: &str,
        style: &TextStyle,
        effects: &TextEffects,
    ) {
        self.draw_glyphs(transform, text, style, effects, text.len());
    }

    /// The size `text` draws at in `style` with `effects`, across then down, in canvas units.
    ///
    /// It's the box the text is aligned by, which its outline and shadow reach out of.
    ///
    /// # Panics
    ///
    /// If `style.font` is another context's.
    pub fn text_size(&mut self, text: &str, style: &TextStyle, effects: &TextEffects) -> Vec2 {
        self.fonts.measure_with(text, style, effects)
    }

    /// [`draw_text_with`](Self::draw_text_with), with only the glyphs of `text`'s first `shown`
    /// bytes, where the whole text puts them.
    pub(crate) fn draw_glyphs(
        &mut self,
        transform: Mat4,
        text: &str,
        style: &TextStyle,
        effects: &TextEffects,
        shown: usize,
    ) {
        self.draw_moving_glyphs(
            transform,
            text,
            style,
            effects,
            shown,
            (transform, style.size),
        );
    }

    /// [`draw_glyphs`](Self::draw_glyphs) of a text on its way to `rest`: the transform and the
    /// size that it'll be drawn by at its end.
    pub(crate) fn draw_moving_glyphs(
        &mut self,
        transform: Mat4,
        text: &str,
        style: &TextStyle,
        effects: &TextEffects,
        shown: usize,
        rest: (Mat4, f32),
    ) {
        self.drawn.anchor(self.anchor, self.clip);
        let start = self.drawn.draws.len();
        let glyphs = (self.fonts).lay_out_with(transform, text, style, 0, shown, effects);
        self.drawn.draws.extend_glyphs(self.shaders, glyphs);
        // It's as many ems from the origin at any size.
        let baseline = match rest.1 == style.size {
            true => self.fonts.baseline(),
            false => self.fonts.baseline() / style.size * rest.1,
        };
        let baseline = (rest.0).transform_point3(Vec3::new(0.0, baseline, 0.0));
        let baseline = baseline.truncate();
        let glyphs = start..self.drawn.draws.len();
        if !glyphs.is_empty() {
            self.drawn.texts.push((glyphs, baseline));
        }
    }

    /// The cursor in canvas units from the anchor, +Y up, over the view as the last frame handed
    /// it off.
    ///
    /// `None` when:
    ///
    /// - the cursor isn't over the view ([`Context::view`](crate::Context::view));
    /// - the view has no area;
    /// - the run is headless, unless the tool API's `input` moved the cursor.
    pub fn cursor(&self) -> Option<Vec2> {
        let view = self.view?;
        let [x, y] = self.cursor?;
        let [left, top] = view.origin.map(f64::from);
        let [width, height] = view.size.map(f64::from);
        let [x, y] = [x - left, y - top];
        if !((0.0..width).contains(&x) && (0.0..height).contains(&y)) {
            return None;
        }
        let (at, scale) = anchored(self.anchor, view.size);
        Some((Vec2::new(x as f32, (height - y) as f32) - at) / scale)
    }
}

#[cfg(test)]
mod tests {
    use gg_core::math::Vec4;
    use gg_renderer::Textures;

    use super::*;

    /// Handing off places interleaved draws from each anchor, scaled to the view's height. It does
    /// so again for a view of another size. The next frame starts afresh in the last's memory.
    #[test]
    fn handing_off_places_each_draw_from_its_anchor() {
        let mut textures = Textures::default();
        let mut fonts = Fonts::new(&mut textures);
        let mut shaders = Shaders::default();
        let mut drawn = Drawn::default();
        // A sprite 100 units across, 10 right of and 20 above each anchor.
        let at = Mat4::from_translation(Vec3::new(10.0, 20.0, 0.0))
            * Mat4::from_scale(Vec3::splat(100.0));
        let anchors = [
            [Align::Start, Align::Start],
            [Align::Center, Align::Center],
            [Align::Start, Align::Start],
            [Align::End, Align::End],
        ];
        let mut draw = |drawn: &mut Drawn| {
            for anchor in anchors {
                let mut canvas = Canvas::new(drawn, &mut fonts, &mut shaders, anchor, None, None);
                canvas.draw_sprite(at, Sprite::default());
            }
        };
        let mut handed = Draws::default();
        for (size, scale, points) in [
            // 1,080 high, a pixel a unit: top left, middle, top left, bottom right.
            (
                [1920, 1080],
                1.0,
                [[0.0, 1080.0], [960.0, 540.0], [0.0, 1080.0], [1920.0, 0.0]],
            ),
            // Half as high and narrower, half a pixel a unit.
            (
                [600, 540],
                0.5,
                [[0.0, 540.0], [300.0, 270.0], [0.0, 540.0], [600.0, 0.0]],
            ),
        ] {
            draw(&mut drawn);
            drawn.place(size, &mut handed);
            let mut want = Draws::default();
            for [x, y] in points {
                let anchor = Mat4::from_translation(Vec3::new(x, y, 0.0));
                let scaled = Mat4::from_scale(Vec3::new(scale, scale, 1.0));
                want.push_sprite(anchor * scaled * at, Sprite::default());
            }
            assert_eq!(handed, want, "a view of {size:?}");
            assert!(drawn.draws.is_empty() && drawn.anchors.is_empty());
        }
        // Text joins its anchor's run; another anchor's sprite ends it.
        let style = TextStyle {
            font: None,
            size: 50.0,
            color: Vec4::ONE,
            align: [Align::Start; 2],
        };
        let top_right = [Align::End, Align::Start];
        // Its glyphs baked, so it draws.
        fonts
            .lay_out(Mat4::IDENTITY, "Hi", &style, 0)
            .for_each(drop);
        fonts.place(&mut textures);
        let mut canvas = Canvas::new(&mut drawn, &mut fonts, &mut shaders, top_right, None, None);
        canvas.draw_text(Mat4::IDENTITY, "Hi", &style);
        canvas.draw_sprite(at, Sprite::default());
        let middle = [Align::Center; 2];
        Canvas::new(&mut drawn, &mut fonts, &mut shaders, middle, None, None)
            .draw_sprite(at, Sprite::default());
        assert_eq!(drawn.anchors, [(0, top_right), (3, middle)]);
    }

    /// Moving text keeps the same fractional correction as its final baseline, even as it grows.
    #[test]
    fn text_snaps_its_baseline_only_at_rest() {
        let mut textures = Textures::default();
        let mut fonts = Fonts::new(&mut textures);
        let mut shaders = Shaders::default();
        let mut drawn = Drawn::default();
        let mut handed = Draws::default();
        let style = |size, vertical| TextStyle {
            font: None,
            size,
            color: Vec4::ONE,
            align: [Align::Start, vertical],
        };
        let at = |x| Mat4::from_translation(Vec3::new(x, -20.7, 0.0));
        let end = at(10.3);
        let size = [1280, 720];
        // The first layout only requests glyphs. Bake them before comparing the two draws.
        fonts
            .lay_out(end, "Hi", &style(27.0, Align::Start), 0)
            .for_each(drop);
        fonts.place(&mut textures);

        let mut check = |anchor, vertical, moving: Option<(f32, f32)>| {
            let (x, em) = moving.unwrap_or((10.3, 27.0));
            let placed = from_anchor(anchor, size);
            fonts
                .lay_out(end, "Hi", &style(27.0, vertical), 0)
                .for_each(drop);
            let baseline = end.transform_point3(Vec3::new(0.0, fonts.baseline(), 0.0));
            let exact = placed.transform_point3(baseline).truncate();
            let moved = exact.round() - exact;
            assert_ne!(moved, Vec2::ZERO, "{exact} needs no correction");

            let current = style(em, vertical);
            let mut canvas = Canvas::new(&mut drawn, &mut fonts, &mut shaders, anchor, None, None);
            if moving.is_some() {
                canvas.draw_moving_glyphs(
                    at(x),
                    "Hi",
                    &current,
                    &TextEffects::default(),
                    2,
                    (end, 27.0),
                );
            } else {
                canvas.draw_text(end, "Hi", &current);
            }
            drawn.place(size, &mut handed);
            assert_eq!(handed.len(), 2, "both glyphs must draw");
            let shift = Mat4::from_translation(moved.extend(0.0));
            let glyphs = fonts.lay_out(at(x), "Hi", &current, 0);
            let mut want = Draws::default();
            want.extend_glyphs(
                &mut shaders,
                glyphs.map(|(t, glyph, id)| (shift * (placed * t), glyph, id)),
            );
            assert_eq!(handed, want, "{vertical:?}, {em} at {x}");
        };
        check([Align::Center, Align::Start], Align::Start, None);
        for step in [(10.3, 27.0), (10.4, 27.0), (12.9, 27.0), (10.3, 20.0)] {
            check([Align::Start; 2], Align::Center, Some(step));
        }
    }

    /// A clip is placed with its draws. One rectangle from two anchors is two clips, each placed
    /// from its own anchor. Draws after the clip is cleared are unclipped.
    #[test]
    fn a_clip_is_placed_with_its_draws() {
        let mut textures = Textures::default();
        let mut fonts = Fonts::new(&mut textures);
        let mut shaders = Shaders::default();
        let mut drawn = Drawn::default();
        let at = Mat4::from_translation(Vec3::new(10.0, 20.0, 0.0))
            * Mat4::from_scale(Vec3::splat(100.0));
        let clip = Some([Vec2::new(-50.0, -20.0), Vec2::new(50.0, 20.0)]);
        let middle = [Align::Center; 2];
        let mut canvas = Canvas::new(&mut drawn, &mut fonts, &mut shaders, middle, None, None);
        canvas.set_clip(clip);
        canvas.draw_sprite(at, Sprite::default());
        let corner = [Align::Start, Align::Start];
        let mut canvas = Canvas::new(&mut drawn, &mut fonts, &mut shaders, corner, None, None);
        canvas.set_clip(clip);
        canvas.draw_sprite(at, Sprite::default());
        canvas.set_clip(None);
        canvas.draw_sprite(at, Sprite::default());
        let mut handed = Draws::default();
        // Half a pixel a unit, the middle at (480, 270) and the top left at (0, 540).
        drawn.place([960, 540], &mut handed);
        let mut want = Draws::default();
        let scaled = Mat4::from_scale(Vec3::new(0.5, 0.5, 1.0));
        for (x, y, clip) in [
            (
                480.0,
                270.0,
                Some([Vec2::new(455.0, 260.0), Vec2::new(505.0, 280.0)]),
            ),
            (
                0.0,
                540.0,
                Some([Vec2::new(-25.0, 530.0), Vec2::new(25.0, 550.0)]),
            ),
            (0.0, 540.0, None),
        ] {
            want.clip(clip);
            let anchor = Mat4::from_translation(Vec3::new(x, y, 0.0));
            want.push_sprite(anchor * scaled * at, Sprite::default());
        }
        assert_eq!(handed, want);
    }

    /// The cursor is where the canvas draws at its pixel, from any anchor, offset by the view's
    /// origin. Outside the view, or without a cursor or view, it's `None`.
    #[test]
    fn the_cursor_is_where_the_canvas_draws_under_it() {
        let mut textures = Textures::default();
        let mut fonts = Fonts::new(&mut textures);
        let mut shaders = Shaders::default();
        let mut drawn = Drawn::default();
        // 540 pixels high, two units to a pixel, at (100, 50) in the window.
        let view = Viewport {
            origin: [100, 50],
            size: [800, 540],
        };
        let mut found = |anchor, view, cursor| {
            Canvas::new(&mut drawn, &mut fonts, &mut shaders, anchor, view, cursor).cursor()
        };
        // 300 right of the view's left, 90 above its bottom.
        let over = Some([400.0, 500.0]);
        let at = [
            ([Align::Start, Align::Start], Vec2::new(600.0, -900.0)),
            ([Align::Center, Align::Center], Vec2::new(-200.0, -360.0)),
            ([Align::End, Align::End], Vec2::new(-1000.0, 180.0)),
        ];
        for (anchor, at) in at {
            assert_eq!(found(anchor, Some(view), over), Some(at), "{anchor:?}");
        }
        let anchor = [Align::Start; 2];
        assert_eq!(
            found(anchor, Some(view), Some([100.0, 50.0])),
            Some(Vec2::ZERO)
        );
        assert_eq!(
            found(anchor, Some(view), Some([899.75, 589.5])),
            Some(Vec2::new(1599.5, -1079.0))
        );
        for size in [[0, 540], [800, 0]] {
            assert_eq!(
                found(anchor, Some(Viewport { size, ..view }), Some([100.0, 50.0])),
                None
            );
        }
        for outside in [[99.0, 300.0], [900.0, 300.0], [400.0, 49.0], [400.0, 590.0]] {
            assert_eq!(
                found(anchor, Some(view), Some(outside)),
                None,
                "{outside:?}"
            );
        }
        assert_eq!(found(anchor, None, over), None);
        assert_eq!(found(anchor, Some(view), None), None);
    }
}
