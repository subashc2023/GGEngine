//! Text laid out: its glyphs placed in aligned lines, measured, wrapped, and its carets.

use std::mem;
use std::vec::Drain;

use gg_core::math::{Mat4, Vec2};
use gg_renderer::{Glyph, Texture};
use tracing::warn;

use super::bake::RANGE;
use super::baked::{Bake, Baked, INTER, Lines};
#[cfg(doc)]
use super::shapes::Shapes;
use super::shapes::{MOST_FRAME_TEXT, Shaped, shape};
use super::{Align, Font, Fonts, Slot, TextEffects, TextStyle};
use crate::EntityId;
use crate::codes;

/// The most bytes of a text that draw, measure and wrap: 64 KiB.
///
/// A longer text does so only for its start, cut at a character's start, and warns
/// `engine.text_too_long` once a run. Shaping keeps 56 bytes a glyph (with glam's `scalar-math`),
/// so a text from a stranger, such as a server's state, keeps about 3.5 MiB. The cut also keeps a
/// glyph's byte offset, [`Shaped::at`], within its `u32`. The engine's and the repo's games' texts
/// are at most 0.5 KiB.
pub(crate) const MOST_TEXT: usize = 1 << 16;

impl Fonts {
    /// The glyphs drawing `text` in `style` with its origin at `transform`.
    ///
    /// Each is a transform and glyph, for entity `id` (0 for none), as [`Context::draw_text`] says.
    /// A text drawn in the same font in recent frames isn't shaped again: [`Shapes`] keeps it.
    /// Inter draws if the style names no font, or for a stand-in. Inter loads the first time, and
    /// its field waits for [`place`](Self::place).
    ///
    /// Only `text`'s first [`MOST_TEXT`] bytes draw. A text that would take the frame past
    /// [`MOST_FRAME_TEXT`] bytes draws nothing, and is neither hashed nor shaped.
    ///
    /// # Panics
    ///
    /// If `style`'s font is another context's.
    ///
    /// [`Context::draw_text`]: crate::Context::draw_text
    pub(crate) fn lay_out(
        &mut self,
        transform: Mat4,
        text: &str,
        style: &TextStyle,
        id: u64,
    ) -> Drain<'_, (Mat4, Glyph, u64)> {
        let effects = TextEffects::default();
        self.lay_out_with(transform, text, style, id, text.len(), &effects)
    }

    /// Like [`lay_out`](Self::lay_out), with `effects` and only the glyphs of `text`'s first
    /// `shown` bytes.
    ///
    /// They go where the whole text puts them, so a text typed out a character at a time stays
    /// still as it grows. The shadow's glyphs come first, then the outline's, then the text's own.
    /// A line's width counts the tracking between its glyphs, not after its last, so centered and
    /// right aligned text stays true.
    pub(crate) fn lay_out_with(
        &mut self,
        transform: Mat4,
        text: &str,
        style: &TextStyle,
        id: u64,
        shown: usize,
        effects: &TextEffects,
    ) -> Drain<'_, (Mat4, Glyph, u64)> {
        let text = self.cut(text, id);
        if self.laid_out + text.len() > MOST_FRAME_TEXT {
            if !mem::replace(&mut self.warned_full, true) {
                warn!(
                    code = codes::ENGINE_TOO_MUCH_TEXT.as_str(),
                    entity = EntityId::new(id).map(|id| id.to_string()),
                    bytes = text.len(),
                    most = MOST_FRAME_TEXT,
                    "A text of {} bytes would take the frame past the {MOST_FRAME_TEXT} bytes of \
                     text a frame draws, so it draws nothing this frame. Later frames past it \
                     aren't warned of",
                    text.len()
                );
            }
            return self.glyphs.drain(..);
        }
        self.laid_out += text.len();
        let shaped_in = self.shaped_in(style);
        let Self {
            inter,
            unplaced,
            fonts,
            buffer,
            glyphs,
            shapes,
            baseline: first,
            ..
        } = self;
        let (field, baked) = baked(inter, unplaced, fonts, style.font);
        let at = shapes.of(baked, shaped_in, text, buffer);
        let shape = &shapes.entries[at as usize];
        let lines = baked.lines;
        let advance = lines.advance_of(effects.line);
        let widths = &shapes.widths[shape.widths.clone()];
        let height = lines.height(widths.len(), advance);
        let top = match style.align[1] {
            Align::Start => 0.0,
            Align::Center => height / 2.0,
            Align::End => height,
        };
        let start = |width: f32| match style.align[0] {
            Align::Start => 0.0,
            Align::Center => -width / 2.0,
            Align::End => -width,
        };
        *first = (top - lines.ascent) * style.size;
        let laid = &shapes.glyphs[shape.glyphs.clone()];
        // Of line `line`, whose glyphs start at `from`.
        let width = |line: u32, from: usize| {
            widths[line as usize] + tracked(&laid[from..], line, effects.tracking)
        };
        // A line's alpha, by how far down the box its middle is.
        let [above, below] = effects.fade;
        let faded = |line: u32| {
            let middle = (lines.ascent - lines.descent) / 2.0 + line as f32 * advance;
            above + (below - above) * middle / height
        };
        for coat in effects.coats(style.color) {
            // Each line's pen and baseline go on glyph by glyph and line by line, as shaping left
            // them, so a kept text draws bit for bit as one shaped afresh.
            let (mut line, mut baseline) = (0, top - lines.ascent);
            let (mut pen, mut alpha) = (start(width(0, 0)), faded(0));
            for (i, shaped) in laid.iter().enumerate() {
                while line < shaped.line {
                    line += 1;
                    baseline -= advance;
                    (pen, alpha) = (start(width(line, i)), faded(line));
                }
                let origin = Vec2::new(pen + shaped.offset.x, baseline + shaped.offset.y);
                pen += shaped.advance + effects.tracking;
                let Some(placed) = shaped.placed.filter(|_| (shaped.at as usize) < shown) else {
                    continue;
                };
                let [low, high] = placed.plane;
                let middle = (origin + coat.set_off + (low + high) / 2.0) * style.size;
                let size = (high - low) * style.size;
                let quad =
                    Mat4::from_translation(middle.extend(0.0)) * Mat4::from_scale(size.extend(1.0));
                let glyph = Glyph {
                    color: coat.color.with_w(coat.color.w * alpha),
                    field,
                    rect: placed.rect,
                    range: RANGE as f32,
                    grow: coat.grow,
                    softness: coat.softness,
                    under: coat.under.map(|over| over * alpha),
                };
                glyphs.push((transform * quad, glyph, id));
            }
        }
        glyphs.drain(..)
    }

    /// The first line's baseline of the text [`lay_out`](Self::lay_out) laid out last, up from its
    /// origin, in the units of its style's size.
    ///
    /// A text the frame's [`MOST_FRAME_TEXT`] refuses lays nothing out, so it leaves the baseline
    /// at the text before it. Read it only after a text drew glyphs.
    pub(crate) fn baseline(&self) -> f32 {
        self.baseline
    }

    /// `text`'s first [`MOST_TEXT`] bytes, cut at a character's start: what of it draws.
    ///
    /// The first text cut warns `engine.text_too_long`, naming entity `id` (0 for none), and the
    /// text by its first bytes, as a game's UI measures and wraps text no entity holds.
    fn cut<'t>(&mut self, text: &'t str, id: u64) -> &'t str {
        let cut = &text[..text.floor_char_boundary(MOST_TEXT)];
        if cut.len() < text.len() && !mem::replace(&mut self.warned_long, true) {
            let start = crate::reflect::shown(text);
            warn!(
                code = codes::ENGINE_TEXT_TOO_LONG.as_str(),
                entity = EntityId::new(id).map(|id| id.to_string()),
                text = start,
                bytes = text.len(),
                most = MOST_TEXT,
                "A text of {} bytes starting {start:?} is past the {MOST_TEXT} bytes a text \
                 draws, so only its first {} draw, measure and wrap. Later texts past it aren't \
                 warned of",
                text.len(),
                cut.len()
            );
        }
        cut
    }

    /// The font `style`'s text is shaped in, as [`Shapes`] keeps it: `None` for Inter, drawn for no
    /// font or a stand-in.
    fn shaped_in(&self, style: &TextStyle) -> Option<u32> {
        let font = style.font?;
        let slot = self.fonts.get(font.index())?;
        slot.baked.is_some().then_some(font.index() as u32)
    }

    /// What `read` makes of `text` shaped in `style`'s font: its line metrics, glyphs and lines'
    /// widths, in ems.
    ///
    /// The text is kept shaped for drawing and the next read, like one drawn. Where that would keep
    /// more than [`MOST_FRAME_TEXT`], it's shaped for this read alone, because reads aren't counted
    /// against the frame's text.
    ///
    /// # Panics
    ///
    /// If `style`'s font is another context's.
    fn read<R>(
        &mut self,
        text: &str,
        style: &TextStyle,
        read: impl FnOnce(Lines, &[Shaped], &[f32]) -> R,
    ) -> R {
        let shaped_in = self.shaped_in(style);
        let Self {
            inter,
            unplaced,
            fonts,
            buffer,
            shapes,
            ..
        } = self;
        let (_, baked) = baked(inter, unplaced, fonts, style.font);
        if shapes.live.max(shapes.live_text) + text.len() <= MOST_FRAME_TEXT {
            let at = shapes.of(baked, shaped_in, text, buffer);
            let shape = &shapes.entries[at as usize];
            let glyphs = &shapes.glyphs[shape.glyphs.clone()];
            return read(baked.lines, glyphs, &shapes.widths[shape.widths.clone()]);
        }
        let (glyphs, widths) = (shapes.glyphs.len(), shapes.widths.len());
        let into = (&mut shapes.glyphs, &mut shapes.widths);
        shape(baked, text, buffer, into);
        let made = read(
            baked.lines,
            &shapes.glyphs[glyphs..],
            &shapes.widths[widths..],
        );
        shapes.glyphs.truncate(glyphs);
        shapes.widths.truncate(widths);
        made
    }

    /// [`measure_with`](Self::measure_with) no effects.
    #[cfg(test)]
    pub(crate) fn measure(&mut self, text: &str, style: &TextStyle) -> Vec2 {
        self.measure_with(text, style, &TextEffects::default())
    }

    /// The size of `text` in `style` with `effects`' tracking and line, across then down, in
    /// `style.size` units.
    ///
    /// It is the widest line's advance and the box's height, which [`lay_out`](Self::lay_out)
    /// aligns by. A game's UI fits nodes to text with it. It shares `lay_out`'s memory and baking.
    /// It measures only what draws: `text`'s first [`MOST_TEXT`] bytes.
    ///
    /// # Panics
    ///
    /// If `style`'s font is another context's.
    pub(crate) fn measure_with(
        &mut self,
        text: &str,
        style: &TextStyle,
        effects: &TextEffects,
    ) -> Vec2 {
        let text = self.cut(text, 0);
        let size = self.read(text, style, |lines, glyphs, widths| {
            let (mut widest, mut from) = (0.0_f32, 0);
            for (line, width) in (0..).zip(widths) {
                widest = widest.max(width + tracked(&glyphs[from..], line, effects.tracking));
                from += on_line(&glyphs[from..], line);
            }
            let height = lines.height(widths.len(), lines.advance_of(effects.line));
            Vec2::new(widest, height)
        });
        size * style.size
    }

    /// How far across its line byte `at` of `text` starts, in `style.size` units, with `tracking`
    /// ems more between letters: where a caret goes.
    ///
    /// It reads the whole text's shape, so asking for each byte of a text shapes it once.
    ///
    /// # Panics
    ///
    /// If `style`'s font is another context's.
    pub(crate) fn caret(&mut self, text: &str, style: &TextStyle, tracking: f32, at: usize) -> f32 {
        let text = self.cut(text, 0);
        let start = &text.as_bytes()[..at.min(text.len())];
        let line = start.iter().filter(|&&byte| byte == b'\n').count();
        let across = self.read(text, style, |_, glyphs, _| {
            let glyphs = glyphs.iter().filter(|glyph| glyph.line as usize == line);
            let before = glyphs.take_while(|glyph| (glyph.at as usize) < at);
            before.map(|glyph| glyph.advance + tracking).sum::<f32>()
        });
        across * style.size
    }

    /// Writes `text` into `into` with a space made a line break wherever the line would be wider
    /// than `width` canvas units in `style`, with `tracking` ems more between letters.
    ///
    /// Only spaces break, each into a `\n`, so `into` has the same characters at the same bytes.
    /// A word wider than `width` overflows its own line. Allocates nothing once `into` has grown.
    /// It writes only what draws: `text`'s first [`MOST_TEXT`] bytes.
    pub(crate) fn wrap(
        &mut self,
        text: &str,
        style: &TextStyle,
        tracking: f32,
        width: f32,
        into: &mut String,
    ) {
        let text = self.cut(text, 0);
        into.clear();
        into.push_str(text);
        let width = width / style.size;
        self.read(text, style, |_, glyphs, _| {
            // The glyphs not passed yet, how far the line has come, tracking after its last glyph
            // included, and its last space: its byte and how far the line came past it.
            let (mut glyphs, mut pen, mut space) = (glyphs, 0.0, None::<(usize, f32)>);
            let mut pass = |pen: &mut f32, end: usize| {
                let count = glyphs.partition_point(|glyph| (glyph.at as usize) < end);
                for glyph in &glyphs[..count] {
                    *pen += glyph.advance + tracking;
                }
                glyphs = &glyphs[count..];
            };
            let ends = text.match_indices([' ', '\n']).map(|(at, _)| at);
            for end in ends.chain([text.len()]) {
                pass(&mut pen, end);
                if pen - tracking > width
                    && let Some((at, past)) = space.take()
                {
                    into.replace_range(at..=at, "\n");
                    // The word may be too wide still: it's alone on its line now, and overflows it.
                    pen -= past;
                }
                match text.as_bytes().get(end) {
                    Some(b'\n') => (pen, space) = (0.0, None),
                    Some(_) => {
                        pass(&mut pen, end + 1);
                        space = Some((end, pen));
                    }
                    None => {}
                }
            }
        });
    }
}

/// How many glyphs `glyphs` starts with that are on `line`.
fn on_line(glyphs: &[Shaped], line: u32) -> usize {
    glyphs.iter().take_while(|glyph| glyph.line == line).count()
}

/// What `tracking` adds to the width of `line`, whose glyphs `glyphs` starts with: the room between
/// them.
fn tracked(glyphs: &[Shaped], line: u32, tracking: f32) -> f32 {
    if tracking == 0.0 {
        return 0.0;
    }
    tracking * on_line(glyphs, line).saturating_sub(1) as f32
}

/// The field and baked font of `font` in `fonts`, or `inter`'s for none or a stand-in.
///
/// It loads Inter the first time, and Inter's field waits in `unplaced` for [`Fonts::place`].
///
/// # Panics
///
/// If `font` is another context's.
fn baked<'f>(
    inter: &'f mut Slot,
    unplaced: &mut Option<([u32; 2], Vec<u8>)>,
    fonts: &'f [Slot],
    font: Option<Font>,
) -> (Texture, &'f Baked) {
    let slot = font.map(|font| match fonts.get(font.index()) {
        Some(slot) => slot,
        None => panic!("{font:?} is a font of another context"),
    });
    if let Some(found) = slot.and_then(|slot| Some((slot.field, slot.baked.as_ref()?))) {
        return found;
    }
    let baked = inter.baked.get_or_insert_with(|| {
        let Bake {
            size,
            pixels,
            baked,
        } = INTER.load();
        *unplaced = Some((size, pixels));
        baked
    });
    (inter.field, &*baked)
}
