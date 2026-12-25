use std::fmt::Write;
use std::hash::BuildHasher;
use std::path::Path;
use std::sync::mpsc;

use gg_core::math::{DVec2, Vec3};
use gg_msdf::Curve;
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, GlyphId, MetadataProvider};

use super::bake::{Cell, Pen, RANGE, outline};
use super::pages::{PAGE, State};
use super::shapes::{KEPT_FRAMES, MOST_FRAME_TEXT, Shaped};
use super::*;

/// Inter, as it ships.
fn inter() -> Face {
    INTER.load()
}

impl Fonts {
    /// Bakes every glyph texts wait for, however many: frames' ends until none waits.
    fn bake_waiting(&mut self, textures: &mut Textures) {
        while self.place(textures) > 0 {}
    }

    /// The glyphs drawing `text`, once its glyphs are baked.
    fn baked(
        &mut self,
        textures: &mut Textures,
        text: &str,
        style: &TextStyle,
    ) -> Vec<(Mat4, Glyph, u64)> {
        self.lay_out(Mat4::IDENTITY, text, style, 0).for_each(drop);
        self.bake_waiting(textures);
        self.lay_out(Mat4::IDENTITY, text, style, 0).collect()
    }

    /// The faces each glyph of `text` in `style` draws from, as shown, left to right.
    fn faces_of(&mut self, text: &str, style: &TextStyle) -> Vec<FaceId> {
        let at = self.shaped(text, style);
        let shape = &self.shapes.entries[at as usize];
        let glyphs = self.shapes.glyphs[shape.glyphs.clone()].iter();
        let keys = glyphs.filter_map(|glyph| Some(self.pages.glyphs[glyph.glyph? as usize].key));
        keys.map(|key| (key >> 32) as FaceId).collect()
    }
}

/// A style of `font` at size 2, aligned at its start.
fn style_of(font: Option<Font>) -> TextStyle {
    TextStyle {
        font,
        size: 2.0,
        color: Vec4::ONE,
        align: [Align::Start; 2],
    }
}

/// Each glyph's middle, across and up.
fn middles(glyphs: &[(Mat4, Glyph, u64)]) -> Vec<Vec2> {
    let middles = glyphs
        .iter()
        .map(|(at, ..)| at.w_axis.truncate().truncate());
    middles.collect()
}

/// The cell's red, green and blue at `uv`, 0 to 1 across it from its bottom left, linearly
/// filtered and edge-clamped like the GPU's sampler.
fn sample(cell: &Cell, uv: Vec2) -> [f32; 3] {
    let [width, height] = cell.size;
    let texel = |x: i64, y: i64| {
        let x = x.clamp(0, i64::from(width) - 1) as usize;
        let y = y.clamp(0, i64::from(height) - 1) as usize;
        let texel = cell.texels[y * width as usize + x];
        [0, 1, 2].map(|c| f32::from(texel[c]) / 255.0)
    };
    let x = uv.x * width as f32 - 0.5;
    let y = uv.y * height as f32 - 0.5;
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let (x0, y0) = (x0 as i64, y0 as i64);
    let [a, b, c] = [texel(x0, y0), texel(x0 + 1, y0), texel(x0, y0 + 1)];
    let d = texel(x0 + 1, y0 + 1);
    [0, 1, 2].map(|i| {
        let bottom = a[i] + (b[i] - a[i]) * fx;
        let top = c[i] + (d[i] - c[i]) * fx;
        bottom + (top - bottom) * fy
    })
}

fn median([r, g, b]: [f32; 3]) -> f32 {
    r.min(g).max(r.max(g).min(b))
}

/// The contours of glyph `id` of `font`, in its units.
fn contours(font: &FontRef, id: u32) -> Vec<Vec<Curve>> {
    let mut pen = Pen::default();
    let outline = font.outline_glyphs().get(GlyphId::new(id));
    let settings = DrawSettings::unhinted(Size::unscaled(), LocationRef::default());
    let drawn = outline.expect("its outline").draw(settings, &mut pen);
    drawn.expect("its outline draws");
    pen.contours
}

/// How far what the text shader draws of `cell` is from what its `contours`, `units` an em, cover,
/// for each pixel either covers of a square `pixels` across an em.
fn misses(contours: &[Vec<Curve>], units: f64, cell: &Cell, pixels: u32) -> Vec<f32> {
    let per_em = pixels as f32;
    let per_unit = f64::from(per_em) / units;
    let low = cell.low;
    let high = low + Vec2::new(cell.size[0] as f32, cell.size[1] as f32) / EM as f32;
    let (from, to) = ((low * per_em).floor(), (high * per_em).ceil());
    let size = to - from;
    let [width, height] = [size.x as usize, size.y as usize];
    let place = |point: DVec2| point * per_unit - from.as_dvec2();
    let real = gg_msdf::truth::coverage(contours, place, [width, height]);
    // View pixels the cell's range spans, as the shader finds it.
    let range = (RANGE as f32 * per_em / EM as f32).max(1.0);
    let misses = real.into_iter().enumerate().filter_map(|(pixel, real)| {
        let at = Vec2::new((pixel % width) as f32, (pixel / width) as f32);
        // Coverage's rows go up from `from`, as a cell's do.
        let uv = ((from + at + 0.5) / per_em - low) / (high - low);
        let step = 0.25 / per_em / (high - low);
        let covered =
            |uv: Vec2, range: f32| ((median(sample(cell, uv)) - 0.5) * range + 0.5).clamp(0.0, 1.0);
        // The shader's four taps, each smoothed over its quarter of the pixel. It takes one where
        // that's as good.
        let taps = [[-1.0, -1.0], [1.0, -1.0], [-1.0, 1.0], [1.0, 1.0]];
        let taps = taps.map(|way| covered(uv + Vec2::from(way) * step, 2.0 * range));
        let drawn = taps.iter().sum::<f32>() / 4.0;
        (real > 0.0 || drawn > 0.0).then_some((drawn - real).abs())
    });
    misses.collect()
}

/// The engine's faces' cells draw their glyphs as their outlines cover pixels, from small text to
/// text far above the cells' own size, and so do the icons'.
///
/// The bounds are just above what the cells draw. A misplaced, flipped or misscaled cell, or a
/// wrong side of an edge, would be far past them. The glyphs are Windows-1252's printable
/// characters and some of Arabic's and Hebrew's.
#[test]
fn the_engines_glyphs_draw_as_their_outlines_cover() {
    // Inter has no soft hyphen, which draws nothing.
    let latin = (' '..='~')
        .chain('\u{a1}'..='\u{ff}')
        .filter(|&c| c != '\u{ad}');
    let arabic = "\u{627}\u{628}\u{62a}\u{62c}\u{62f}\u{631}\u{633}\u{639}\u{641}\u{642}\u{643}\u{644}\u{645}\u{646}\u{647}\u{648}\u{64a}";
    let hebrew = '\u{5d0}'..='\u{5ea}';
    let faces: [(&face::Own, Vec<char>); 4] = [
        (&INTER, latin.clone().collect()),
        (&INTER_BOLD, latin.collect()),
        (face::OWN[ARABIC_FACE as usize], arabic.chars().collect()),
        (face::OWN[HEBREW_FACE as usize], hebrew.collect()),
    ];
    let mut glyphs: Vec<(Vec<Vec<Curve>>, f64, Cell)> = Vec::new();
    for (own, characters) in faces {
        let font = FontRef::new(own.file).expect("it reads");
        let units = f64::from(own.load().units_per_em);
        for character in characters {
            let id = font
                .charmap()
                .map(character)
                .expect("it has the character")
                .to_u32();
            let outline = bake::glyph(own.file, id, units).expect("it bakes");
            if let Some(outline) = outline {
                let cell = bake::cell(&outline).expect("its cell is made");
                glyphs.push((contours(&font, id), units, cell));
            }
        }
    }
    for id in 0..48 {
        let outline = icons::outline(id).expect("it bakes").expect("it draws");
        // In ems about the origin, as the icon's cell is.
        let contours = icons::contours(id).expect("an icon");
        glyphs.push((
            contours,
            1.0,
            bake::cell(&outline).expect("its cell is made"),
        ));
    }
    for (pixels, mean, over_half) in [(12, 0.0075, 0.0), (48, 0.004, 0.0), (96, 0.0035, 2e-5)] {
        let misses: Vec<f32> = (glyphs.iter())
            .flat_map(|(contours, units, cell)| misses(contours, *units, cell, pixels))
            .collect();
        let count = misses.len() as f32;
        let missed = misses.iter().sum::<f32>() / count;
        let wrong = misses.iter().filter(|miss| **miss > 0.5).count() as f32 / count;
        assert!(
            missed <= mean && wrong <= over_half,
            "at {pixels} pixels an em: {missed} off on average, {wrong} over half"
        );
    }
}

/// A font reads back from what a package holds of it: its file, checked as a run reads it.
#[test]
fn a_cooked_font_reads_back_from_its_bytes() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts/Inter/Inter-Regular.ttf");
    let bytes = cook("Inter", &path).expect("it cooks");
    assert_eq!(bytes, INTER.file, "the file alone");
    let read = Face::new("Inter", bytes.into()).expect("it reads back");
    let inter = inter();
    assert_eq!(read.units_per_em, inter.units_per_em);
    assert_eq!(read.lines, inter.lines);
    assert_eq!(read.weight, 400.0);
    assert_eq!(INTER_BOLD.load().weight, 700.0);
}

/// Glyphs bake as text first draws them, a frame's at most [`MOST_BAKED`], and a text missing one
/// draws nothing until all of them are baked.
///
/// The frame's end says how many glyphs its texts waited for. A text drawn again draws from the
/// glyphs baked, and bakes nothing.
#[test]
fn glyphs_bake_as_text_first_draws_them() {
    let mut textures = Textures::default();
    let mut fonts = Fonts::new(&mut textures);
    let style = style_of(None);
    let drawn =
        |fonts: &mut Fonts, text: &str| fonts.lay_out(Mat4::IDENTITY, text, &style, 0).count();
    assert_eq!(drawn(&mut fonts, "Hi"), 0, "unbaked");
    assert_eq!(fonts.place(&mut textures), 2);
    assert_eq!(drawn(&mut fonts, "Hi"), 2, "baked at the frame's end");
    assert_eq!(fonts.place(&mut textures), 0, "nothing more to bake");
    assert_eq!(fonts.waited(), 0);
    // More new glyphs than a frame bakes take frames, and the text draws once all are baked.
    let many: String = ('\u{410}'..='\u{44f}')
        .chain('\u{391}'..='\u{3a1}')
        .collect();
    let count = many.chars().count();
    assert!(count > MOST_BAKED);
    assert_eq!(drawn(&mut fonts, &many), 0);
    assert_eq!(fonts.place(&mut textures) as usize, count);
    assert_eq!(drawn(&mut fonts, &many), 0, "some still unbaked");
    assert_eq!(fonts.place(&mut textures) as usize, count - MOST_BAKED);
    assert_eq!(drawn(&mut fonts, &many), count);
}

/// A character Inter lacks draws from the first face that has it: Noto Sans Arabic for Arabic,
/// Noto Sans Hebrew for Hebrew, the icons' for a button. The rest stays in the text's own face,
/// spaces, digits and marks with the letters they're among.
///
/// A bold font falls back to the engine's bold faces. A game's fallback font comes ahead of the
/// engine's. A character no face has draws the text's own face's `.notdef`, and whitespace and
/// control characters draw nothing.
#[test]
fn characters_a_font_lacks_draw_from_its_chain() {
    let mut textures = Textures::default();
    let mut fonts = Fonts::new(&mut textures);
    let regular = style_of(None);
    let [inter, arabic, hebrew] = [INTER_FACE, ARABIC_FACE, HEBREW_FACE];
    assert_eq!(fonts.faces_of("Hi", &regular), [inter; 2]);
    // Bayt, house. Noto Sans Arabic draws its letters' dots as glyphs of their own.
    let bayt = "\u{628}\u{64a}\u{62a}";
    let faces = fonts.faces_of(bayt, &regular);
    assert!(
        faces.len() >= 3 && faces.iter().all(|&face| face == arabic),
        "{faces:?}"
    );
    // The space between Arabic words is Arabic's face's, so they shape as one piece.
    let faces = fonts.faces_of(&format!("{bayt} {bayt}"), &regular);
    assert!(faces.iter().all(|&face| face == arabic), "{faces:?}");
    let faces = fonts.faces_of("\u{5e9}\u{5dc}\u{5d5}\u{5dd}", &regular);
    assert_eq!(faces, [hebrew; 4]);
    let a = icons::Icon::Button("A").character().expect("an icon");
    let faces = fonts.faces_of(&format!("Press {a}"), &regular);
    assert_eq!(faces.last(), Some(&ICONS_FACE));
    let bold = fonts.push_bold();
    let faces = fonts.faces_of("A\u{5d0}", &style_of(Some(bold)));
    assert_eq!(
        faces,
        [INTER_BOLD_FACE, hebrew + 1],
        "bold falls back to bold"
    );
    // A game's fallback comes first: Inter Bold, as a font of the game's, has Latin.
    let hebrew_font = fonts.push(Some(face::OWN[HEBREW_FACE as usize].load()));
    let own = fonts.fonts[hebrew_font.index()].expect("a face");
    let game = fonts.push(Some(INTER_BOLD.load()));
    let game_face = fonts.fonts[game.index()].expect("a face");
    fonts.set_fallback(&[game]);
    let in_hebrew = style_of(Some(hebrew_font));
    assert_eq!(fonts.faces_of("\u{5d0}", &in_hebrew), [own]);
    let faces = fonts.faces_of("A", &in_hebrew);
    assert_eq!(faces, [game_face], "the game's fallback ahead of Inter");
    // What no face has: the text's own `.notdef`; whitespace and controls draw nothing.
    let at = fonts.shaped("\u{6f22}\t\u{7}", &regular);
    let shape = &fonts.shapes.entries[at as usize];
    let glyphs = &fonts.shapes.glyphs[shape.glyphs.clone()];
    let notdef = glyphs[0]
        .glyph
        .map(|glyph| fonts.pages.glyphs[glyph as usize].key);
    assert_eq!(notdef, Some(pages::key(INTER_FACE, 0)));
    assert!(glyphs[1..].iter().all(|glyph| glyph.glyph.is_none()));
    // A glyph of no outline, a space, bakes to nothing, and draws nothing.
    assert_eq!(fonts.baked(&mut textures, "a b", &regular).len(), 2);
}

/// A text whose first strong character is right to left runs right to left: its first character
/// is shown rightmost, and its start alignment puts its right at the origin.
///
/// In a left-to-right text, a run of Hebrew shows from its end, between the words around it. A
/// number in Hebrew text runs left to right. Each line of a text runs its first strong
/// character's way.
#[test]
fn text_runs_both_ways_as_its_characters_do() {
    let mut textures = Textures::default();
    let mut fonts = Fonts::new(&mut textures);
    let style = style_of(None);
    let ats = |fonts: &mut Fonts, text: &str| -> Vec<u32> {
        let at = fonts.shaped(text, &style);
        let shape = &fonts.shapes.entries[at as usize];
        let glyphs = fonts.shapes.glyphs[shape.glyphs.clone()].iter();
        glyphs.map(|glyph| glyph.at).collect()
    };
    // Shalom: its bytes from the end.
    assert_eq!(
        ats(&mut fonts, "\u{5e9}\u{5dc}\u{5d5}\u{5dd}"),
        [6, 4, 2, 0]
    );
    // `ab`, then the Hebrew from its end, then `cd`.
    assert_eq!(
        ats(&mut fonts, "ab \u{5d0}\u{5d1} cd"),
        [0, 1, 2, 5, 3, 7, 8, 9]
    );
    // In Hebrew, `12` keeps its order, and the Hebrew around it runs from the right.
    assert_eq!(ats(&mut fonts, "\u{5d0} 12 \u{5d1}"), [6, 5, 3, 4, 2, 0]);
    // The second line runs right to left too, though it's Latin's.
    assert_eq!(ats(&mut fonts, "\u{5d0}\nab"), [0, 3, 4]);
    // Its right at the origin, at its start. Cells reach a little past letters.
    let text = "\u{5e9}\u{5dc}\u{5d5}\u{5dd}";
    let extent = |glyphs: Vec<(Mat4, Glyph, u64)>| {
        let sides = glyphs
            .iter()
            .map(|(at, ..)| (at.w_axis.x, at.x_axis.x / 2.0));
        let sides = sides.map(|(middle, half)| (middle - half, middle + half));
        sides.fold(
            (f32::INFINITY, f32::NEG_INFINITY),
            |(left, right), (low, high)| (left.min(low), right.max(high)),
        )
    };
    let (left, right) = extent(fonts.baked(&mut textures, text, &style));
    assert!(
        right.abs() < 0.3 && left < -2.0,
        "its right at the origin: {left} to {right}"
    );
    let ended = TextStyle {
        align: [Align::End, Align::Start],
        ..style
    };
    let (left, right) = extent(fonts.baked(&mut textures, text, &ended));
    assert!(
        left.abs() < 0.3 && right > 2.0,
        "its end, its left: {left} to {right}"
    );
}

/// A caret goes on the side its character starts on, and a click finds the nearest caret, in text
/// running either way.
///
/// Right to left, the first character's caret is the line's right, and the end's its left. Where
/// directions meet, a byte's caret is its own character's.
#[test]
fn carets_and_clicks_go_where_characters_start_both_ways() {
    let mut fonts = Fonts::new(&mut Textures::default());
    let style = style_of(None);
    let hebrew = "\u{5e9}\u{5dc}\u{5d5}\u{5dd}";
    let width = fonts.measure(hebrew, &style).x;
    let caret = |fonts: &mut Fonts, text: &str, at| fonts.caret(text, &style, 0.0, at);
    assert!(
        (caret(&mut fonts, hebrew, 0) - width).abs() < 1e-4,
        "its start, its right"
    );
    assert_eq!(
        caret(&mut fonts, hebrew, hebrew.len()),
        0.0,
        "its end, its left"
    );
    let (first, second) = (caret(&mut fonts, hebrew, 2), caret(&mut fonts, hebrew, 4));
    assert!(
        width > first && first > second && second > 0.0,
        "{first} {second}"
    );
    for at in [0, 2, 4, 6, 8] {
        let x = caret(&mut fonts, hebrew, at);
        assert_eq!(fonts.byte_at(hebrew, &style, 0.0, x), at, "clicked at {x}");
    }
    assert_eq!(
        fonts.byte_at(hebrew, &style, 0.0, width + 5.0),
        0,
        "past its right"
    );
    assert_eq!(
        fonts.byte_at(hebrew, &style, 0.0, -5.0),
        hebrew.len(),
        "past its left"
    );
    // `ab א`: the Hebrew's caret is its right, past the space.
    let mixed = "ab \u{5d0}";
    let ab = fonts.measure("ab ", &style).x;
    let aleph = fonts.measure(mixed, &style).x;
    assert!((caret(&mut fonts, mixed, 3) - aleph).abs() < 1e-4);
    assert!(
        (caret(&mut fonts, mixed, mixed.len()) - ab).abs() < 1e-4,
        "after it: its left"
    );
    assert_eq!(fonts.byte_at(mixed, &style, 0.0, 0.0), 0);
}

/// Text lays out in lines a line apart, aligned as the style says, and kerned.
///
/// `AV` is narrower than `A` and `V` apart.
#[test]
fn text_lays_out_in_aligned_lines_kerned() {
    let mut textures = Textures::default();
    let mut fonts = Fonts::new(&mut textures);
    let font = fonts.push(Some(inter()));
    let style = |align| TextStyle {
        align,
        ..style_of(Some(font))
    };
    let mut drawn = |fonts: &mut Fonts, text: &str, align| -> Vec<Vec2> {
        middles(&fonts.baked(&mut textures, text, &style(align)))
    };
    let start = [Align::Start; 2];
    let [a, v] = drawn(&mut fonts, "A V", start)[..] else {
        panic!("an A and a V, the space drawing nothing")
    };
    let [a_kerned, v_kerned] = drawn(&mut fonts, "AV", start)[..] else {
        panic!("an A and a V")
    };
    assert_eq!(a, a_kerned);
    assert!(v_kerned.x < v.x, "{v_kerned} is kerned toward the A");
    // The first line's ascent is at the top, and the next baseline is a line below.
    let lines = lines(&fonts, font);
    assert!(a.y < 0.0 && a.y > -lines.ascent * 2.0, "{a}");
    let [first, second] = drawn(&mut fonts, "A\nA", start)[..] else {
        panic!("two As")
    };
    assert_eq!(first, a);
    let below = first.y - lines.advance() * 2.0;
    assert!((second.y - below).abs() < 1e-5, "{second} on the next line");
    // Middle, then bottom, at the origin: the same box, a line tall.
    let middle = drawn(&mut fonts, "A", [Align::Center; 2])[0];
    let end = drawn(&mut fonts, "A", [Align::End; 2])[0];
    let tall = (lines.ascent - lines.descent) * 2.0;
    assert!((middle.y - (a.y + tall / 2.0)).abs() < 1e-5, "{middle}");
    assert!((end.y - (a.y + tall)).abs() < 1e-5, "{end}");
    // Across: half the width left of the start, then all of it.
    assert!(end.x < middle.x && middle.x < a.x, "{a} {middle} {end}");
    assert!(((a.x - middle.x) * 2.0 - (a.x - end.x)).abs() < 1e-5);
    // Each line aligns on its own: the shorter line's middle is the longer's.
    let [_, _, b] = drawn(&mut fonts, "AA\nB", [Align::Center, Align::Start])[..] else {
        panic!("three letters")
    };
    let centered = drawn(&mut fonts, "B", [Align::Center, Align::Start])[0];
    assert!((b.x - centered.x).abs() < 1e-5, "{b} {centered}");
}

/// Among capitals and digits, marks that a font draws level with its small letters go to the middle of
/// the capitals, and so does an arrow that a button has by itself.
#[test]
fn marks_are_level_with_capitals() {
    let mut textures = Textures::default();
    let mut fonts = Fonts::new(&mut textures);
    let font = fonts.push(Some(inter()));
    let style = TextStyle {
        align: [Align::Start; 2],
        ..style_of(Some(font))
    };
    let mut heights = |text: &str| -> Vec<f32> {
        let drawn = middles(&fonts.baked(&mut textures, text, &style));
        drawn.iter().map(|at| at.y / style.size).collect()
    };
    let close = |a: f32, b: f32| (a - b).abs() < 0.02;
    for mark in ["‹", "›", ":", "-", "+", "←", "("] {
        let [capital, beside] = heights(&format!("H{mark}"))[..] else {
            panic!("two glyphs, an H and {mark}")
        };
        assert!(close(capital, beside), "H{mark}: {capital}, {beside}");
        let alone = heights(mark)[0];
        assert!(close(capital, alone), "{mark} alone: {capital}, {alone}");
        // With a small letter in the text, it's as the font has it.
        let low = heights(&format!("H{mark}x"))[1];
        assert!(low < capital - 0.03, "H{mark}x: {capital}, {low}");
    }
}

/// The line metrics of `font`'s face.
fn lines(fonts: &Fonts, font: Font) -> face::Lines {
    let face = fonts.fonts[font.index()].expect("a face of its own");
    fonts.faces[face as usize].as_ref().expect("read").lines
}

/// Text kept shaped draws bit for bit as text shaped afresh, at any style, while texts come and
/// go, leave unused, and are compacted.
///
/// The fresh fonts forget each text by ending more frames than a text is kept.
#[test]
fn text_kept_shaped_draws_as_text_shaped_afresh() {
    // Each its own textures, so their pages are the same textures'.
    let (mut textures, mut fresh_textures) = (Textures::default(), Textures::default());
    let mut kept = Fonts::new(&mut textures);
    let mut fresh = Fonts::new(&mut fresh_textures);
    let font = kept.push(Some(inter()));
    fresh.push(Some(inter()));
    let aligns = [
        [Align::Start; 2],
        [Align::Center; 2],
        [Align::End, Align::Start],
    ];
    let drawn = |fonts: &mut Fonts, text: &str, size: f32, align| -> String {
        let style = TextStyle {
            font: Some(font),
            size,
            color: Vec4::new(1.0, 0.5, 0.25, 1.0),
            align,
        };
        let at = Mat4::from_translation(Vec3::new(3.0, -2.0, 0.5));
        format!(
            "{:?}",
            fonts.lay_out(at, text, &style, 7).collect::<Vec<_>>()
        )
    };
    let texts = ["AV", "A V\nWWW", "", "\n\nx", "Kept", "Ünïcode ½"];
    // Their glyphs baked, in the same pages' places for both.
    let all = format!(
        "{} frame 0123456789 draws this line and this",
        texts.concat()
    );
    kept.baked(&mut textures, &all, &style_of(Some(font)));
    fresh.baked(&mut fresh_textures, &all, &style_of(Some(font)));
    for frame in 0..200_u32 {
        // A text of its own each frame, so texts leave unused and the arenas compact.
        let own = format!("frame {frame} draws this line\nand this");
        for (i, text) in texts.iter().copied().chain([own.as_str()]).enumerate() {
            let align = aligns[(i + frame as usize) % aligns.len()];
            let size = 1.0 + (frame % 3) as f32;
            let got = drawn(&mut kept, text, size, align);
            let want = drawn(&mut fresh, text, size, align);
            assert_eq!(got, want, "{text:?} in frame {frame}");
            for _ in 0..=KEPT_FRAMES {
                fresh.place(&mut fresh_textures);
            }
        }
        kept.place(&mut textures);
    }
    let shapes = &kept.shapes;
    let in_use = shapes.entries.iter().filter(|shape| shape.used.is_some());
    assert!(in_use.count() <= texts.len() + KEPT_FRAMES as usize + 1);
    assert!(shapes.glyphs.len() <= 2 * shapes.live.max(256), "compacted");
}

/// Kept shapes allocate nothing in steady frames that each draw a text of their own, as a counter.
///
/// Each frame keeps a new text, and a text drawn [`KEPT_FRAMES`] frames before leaves. So each
/// frame inserts a key and removes one. Whether a table between half and full grows depends on
/// where its keys hash, and each `Shapes` keys its own, so the test runs many.
#[test]
fn kept_shapes_of_a_text_new_each_frame_allocate_nothing_once_steady() {
    const WARM_UP: u32 = 400;
    let glyph = Shaped {
        advance: 0.5,
        offset: Vec2::ZERO,
        line: 0,
        at: 0,
        glyph: None,
        rtl: false,
    };
    let mut text = String::with_capacity(32);
    for run in 0..256 {
        let mut shapes = Shapes::default();
        let mut frame = |shapes: &mut Shapes, frame: u32| {
            for constant in ["Score", "Lives"] {
                let key = shapes.keyed.hash_one((0_u32, constant));
                if shapes.find(key, 0, constant).is_none() {
                    let from = (shapes.glyphs.len(), shapes.widths.len());
                    shapes.glyphs.extend([glyph; 5]);
                    shapes.widths.push(2.5);
                    shapes.keep(key, 0, false, constant, from);
                }
            }
            text.clear();
            write!(text, "Frame {frame:06}").expect("a string takes text");
            let key = shapes.keyed.hash_one((0_u32, text.as_str()));
            assert!(shapes.find(key, 0, &text).is_none(), "a text of its own");
            let from = (shapes.glyphs.len(), shapes.widths.len());
            shapes.glyphs.extend([glyph; 12]);
            shapes.widths.push(6.0);
            shapes.keep(key, 0, false, &text, from);
            shapes.end_frame();
        };
        for at in 0..WARM_UP {
            frame(&mut shapes, at);
        }
        let (allocated, ()) = crate::allocations::counted(|| {
            for at in WARM_UP..2 * WARM_UP {
                frame(&mut shapes, at);
            }
        });
        assert_eq!(allocated, 0, "run {run}'s steady frames allocated");
    }
}

/// Text measures as it lays out.
///
/// Across, it measures its widest line's kerned advance. Down, it measures its box, a line more
/// per line. Empty text is a line tall, with no width.
#[test]
fn text_measures_as_it_lays_out() {
    let mut textures = Textures::default();
    let mut fonts = Fonts::new(&mut textures);
    let font = fonts.push(Some(inter()));
    let style = TextStyle {
        font: Some(font),
        size: 2.0,
        color: Vec4::ONE,
        align: [Align::Start; 2],
    };
    let lines = lines(&fonts, font);
    let [a, v, av] = ["A", "V", "AV"].map(|text| fonts.measure(text, &style));
    assert!(av.x < a.x + v.x, "kerned: {av} against {a} and {v}");
    let tall = (lines.ascent - lines.descent) * 2.0;
    assert!((a.y - tall).abs() < 1e-5, "{a}");
    let two = fonts.measure("AV\nA", &style);
    assert_eq!(two.x, av.x, "its widest line");
    assert!((two.y - tall - lines.advance() * 2.0).abs() < 1e-5, "{two}");
    assert_eq!(fonts.measure("", &style), Vec2::new(0.0, a.y));
    // Aligned right, it starts as far left of the origin as it's wide.
    let mut first = |fonts: &mut Fonts, align| {
        let style = TextStyle { align, ..style };
        let glyphs = fonts.baked(&mut textures, "AV", &style);
        let (at, ..) = glyphs.first().expect("an A");
        at.w_axis.x
    };
    let start = first(&mut fonts, [Align::Start; 2]);
    let end = first(&mut fonts, [Align::End, Align::Start]);
    assert!((start - end - av.x).abs() < 1e-4, "{start} {end} {av}");
}

/// Inter with `units` per em in its `head` table, outlines unchanged.
///
/// Its glyphs are `2048 / units` times as large.
fn inter_of(units: u16) -> Vec<u8> {
    let mut bytes = INTER.file.to_vec();
    let tables = usize::from(u16::from_be_bytes([bytes[4], bytes[5]]));
    // A table's record, past the font's 12 header bytes: tag, checksum, start and length.
    let record = (0..tables)
        .map(|table| 12 + 16 * table)
        .find(|&at| &bytes[at..at + 4] == b"head")
        .expect("a head table");
    let start = bytes[record + 8..record + 12].try_into().expect("4 bytes");
    let head = u32::from_be_bytes(start) as usize;
    // Past the version, font revision, checksum adjustment, magic number and flags.
    bytes[head + 18..head + 20].copy_from_slice(&units.to_be_bytes());
    bytes
}

/// A glyph too large for a page draws nothing, and warns `asset.bad_glyph` once for its font,
/// before its cell is made. So does an outline with a point that isn't a finite number.
///
/// Inter at 1 unit to the em has cells of tens of gigabytes each.
#[test]
fn a_glyph_too_large_for_a_page_draws_nothing_and_warns_once() {
    let bytes = inter_of(1);
    let a = FontRef::new(&bytes).expect("it reads").charmap().map('A');
    let a = a.expect("an A").to_u32();
    let error = bake::glyph(&bytes, a, 1.0).err().expect("refused");
    assert!(error.contains("too large for a page of glyphs"), "{error}");
    let contour = vec![Curve::Line([DVec2::ZERO, DVec2::new(f64::NAN, 1.0)])];
    let error = outline(1, &[contour], 2048.0).err().expect("refused");
    assert!(error.contains("isn't a finite number"), "{error}");
    let logged = crate::testing::logged();
    let mut textures = Textures::default();
    let mut fonts = Fonts::new(&mut textures);
    let large = fonts.push(Some(Face::new("large", bytes.into()).expect("it reads")));
    let drawn = fonts.baked(&mut textures, "AV", &style_of(Some(large)));
    assert!(drawn.is_empty(), "too large to draw");
    assert_eq!(codes(&logged), ["asset.bad_glyph"], "once for its font");
}

/// A file that isn't a font, or is one without outlines, is refused, saying why.
#[test]
fn what_isnt_a_font_of_outlines_is_refused() {
    let error = Face::new("text", b"not a font".to_vec().into()).err();
    let error = error.expect("refused");
    assert!(
        error.contains("isn't a TrueType or OpenType font"),
        "{error}"
    );
    let path = Path::new("no such folder/title.ttf");
    let error = face::read("title", path).err().expect("refused");
    assert_eq!(error.code(), "asset.bad_font");
    assert!(error.to_string().contains("\"title\""), "{error}");
}

/// A text wraps at spaces to stay within a width, keeping its bytes, and a word wider than the
/// width overflows its own line.
#[test]
fn text_wraps_at_spaces_within_a_width() {
    let mut textures = Textures::default();
    let mut fonts = Fonts::new(&mut textures);
    let font = fonts.push(Some(inter()));
    let style = TextStyle {
        font: Some(font),
        size: 2.0,
        color: Vec4::ONE,
        align: [Align::Start; 2],
    };
    let [quick, fox] = ["the quick", "brown fox"].map(|line| fonts.measure(line, &style).x);
    let width = quick.max(fox);
    assert!(width < fonts.measure("brown fox jumps", &style).x);
    let mut lines = String::new();
    let text = "the quick brown fox jumps";
    fonts.wrap(text, &style, 0.0, width, &mut lines);
    assert_eq!(lines, "the quick\nbrown fox\njumps");
    assert!(fonts.measure(&lines, &style).x <= width);

    fonts.wrap("a\nthe quick brown", &style, 0.0, width, &mut lines);
    assert_eq!(lines, "a\nthe quick\nbrown", "a break starts a line");
    fonts.wrap("enormously wide", &style, 0.0, 1.0, &mut lines);
    assert_eq!(lines, "enormously\nwide", "each word overflows alone");
    fonts.wrap("", &style, 0.0, width, &mut lines);
    assert_eq!(lines, "");
}

/// A caret goes where its byte's glyph starts on its line, as the text before it measures, and
/// wrapping counts tracking.
#[test]
fn carets_and_wraps_read_the_whole_texts_shape() {
    let mut textures = Textures::default();
    let mut fonts = Fonts::new(&mut textures);
    let font = fonts.push(Some(inter()));
    let style = TextStyle {
        font: Some(font),
        size: 2.0,
        color: Vec4::ONE,
        align: [Align::Start; 2],
    };
    let text = "wide\nwåve";
    let mut caret = |tracking, at| fonts.caret(text, &style, tracking, at);
    assert_eq!(
        [caret(0.0, 0), caret(0.0, 5)],
        [0.0; 2],
        "each line's start"
    );
    let end = caret(0.0, text.len());
    // `w` and the two bytes of `å` come before byte 8.
    let (middle, spaced) = (caret(0.0, 8), caret(0.5, 8));
    assert!(0.0 < middle && middle < end, "{middle} within {end}");
    assert!(
        (spaced - middle - 2.0).abs() < 1e-5,
        "two letters' tracking"
    );
    assert_eq!(caret(0.0, 99), end, "past the end is the end");
    assert!((end - fonts.measure("wåve", &style).x).abs() < 1e-5);

    let width = fonts.measure("the quick", &style).x;
    let mut lines = String::new();
    fonts.wrap("the quick fox", &style, 0.0, width, &mut lines);
    assert_eq!(lines, "the quick\nfox");
    fonts.wrap("the quick fox", &style, 0.1, width, &mut lines);
    assert_eq!(lines, "the\nquick\nfox", "wider by its tracking");
    let effects = TextEffects {
        tracking: 0.1,
        ..TextEffects::default()
    };
    let tracked = fonts.measure_with("the quick", &style, &effects).x;
    assert!((tracked - width - 8.0 * 0.1 * 2.0).abs() < 1e-4, "8 gaps");
}

/// Measuring past what a frame may keep keeps nothing more, and measures alike.
#[test]
fn measuring_past_the_cap_keeps_nothing() {
    let mut textures = Textures::default();
    let mut fonts = Fonts::new(&mut textures);
    let font = fonts.push(Some(inter()));
    let style = TextStyle {
        font: Some(font),
        size: 1.0,
        color: Vec4::ONE,
        align: [Align::Start; 2],
    };
    let wanted = fonts.measure("wave", &style);
    for text in 0..=MOST_FRAME_TEXT / MOST_TEXT {
        fonts.measure(&format!("{text:02}{}", "a".repeat(MOST_TEXT - 2)), &style);
    }
    let kept = (fonts.shapes.glyphs.len(), fonts.shapes.texts.len());
    assert!(fonts.shapes.live_text <= MOST_FRAME_TEXT, "{kept:?}");
    let long = "b".repeat(MOST_TEXT);
    let past = fonts.measure(&long, &style);
    assert_eq!(past, fonts.measure(&long, &style));
    assert!(past.x > wanted.x);
    let now = (fonts.shapes.glyphs.len(), fonts.shapes.texts.len());
    assert_eq!(now, kept, "shaped for the read alone");
}

/// A text's shadow draws first, then its outline, then its letters, all faded by line.
///
/// The second line's middle is further down the box, so it takes more of the bottom's alpha. A
/// hollow text, its letters clear, fades its outline too.
#[test]
fn effects_draw_under_the_whole_text_and_fade_by_line() {
    let mut textures = Textures::default();
    let mut fonts = Fonts::new(&mut textures);
    let font = fonts.push(Some(inter()));
    let style = TextStyle {
        font: Some(font),
        size: 10.0,
        color: Vec4::new(1.0, 1.0, 1.0, 0.5),
        align: [Align::Start; 2],
    };
    let effects = TextEffects {
        fade: [1.0, 0.0],
        outline: 0.05,
        outline_color: Vec4::new(0.0, 0.0, 1.0, 1.0),
        shadow: Vec2::new(0.1, -0.2),
        shadow_softness: 0.04,
        shadow_color: Vec4::new(0.0, 0.0, 0.0, 0.8),
        ..TextEffects::default()
    };
    let text = "AV\nW";
    fonts.baked(&mut textures, text, &style);
    let mut drawn = |style: &TextStyle, effects: &TextEffects| -> Vec<(Mat4, Glyph, u64)> {
        let shown = text.len();
        let glyphs = fonts.lay_out_with(Mat4::IDENTITY, text, style, 7, shown, effects);
        glyphs.collect()
    };
    let plain = drawn(&style, &TextEffects::default());
    let dressed = drawn(&style, &effects);
    let [shadow, outline, own] = [0, 3, 6].map(|from| &dressed[from..from + 3]);
    assert_eq!((plain.len(), dressed.len()), (3, 9));
    let faded = own[0].1.color.w / 0.5;
    let further = own[2].1.color.w / 0.5;
    assert!(1.0 > faded && faded > further && further > 0.0);
    assert!(
        (faded + further - 1.0).abs() < 1e-5,
        "even about its middle"
    );
    for i in 0..3 {
        let fade = [faded, faded, further][i];
        let set_off = shadow[i].0.w_axis - own[i].0.w_axis;
        assert!((set_off.truncate() - Vec3::new(1.0, -2.0, 0.0)).length() < 1e-4);
        assert_eq!((outline[i].0, own[i].0), (plain[i].0, plain[i].0));
        let near = |a: f32, b: f32| (a - b).abs() < 1e-5;
        assert!(near(shadow[i].1.color.w, 0.8 * fade) && near(outline[i].1.color.w, fade));
        let under = outline[i].1.under.expect("left out under its letter");
        assert_eq!(under, own[i].1.color, "the letter's own color, faded alike");
        assert!(near(shadow[i].1.grow, 0.05 * EM as f32), "from the outline");
        assert_eq!((own[i].1.grow, own[i].1.under), (0.0, None));
    }
    let hollow = TextStyle {
        color: Vec4::ZERO,
        ..style
    };
    let hollow = drawn(&hollow, &effects);
    assert!((hollow[3].1.color.w - faded).abs() < 1e-5);
    assert!((hollow[5].1.color.w - further).abs() < 1e-5);
}

/// A text's start draws only its first characters' glyphs, each where the whole text puts it.
#[test]
fn a_texts_start_draws_where_the_whole_text_puts_it() {
    let mut textures = Textures::default();
    let mut fonts = Fonts::new(&mut textures);
    let font = fonts.push(Some(inter()));
    let style = TextStyle {
        font: Some(font),
        size: 2.0,
        color: Vec4::ONE,
        align: [Align::Center; 2],
    };
    let text = "AV wave\nAV";
    fonts.baked(&mut textures, text, &style);
    let at = |fonts: &mut Fonts, shown: usize| -> Vec<Vec2> {
        let effects = TextEffects::default();
        let glyphs = fonts.lay_out_with(Mat4::IDENTITY, text, &style, 0, shown, &effects);
        glyphs
            .map(|(at, ..)| at.w_axis.truncate().truncate())
            .collect()
    };
    let whole = at(&mut fonts, text.len());
    assert_eq!(whole.len(), 8, "the spaces and the break draw nothing");
    assert_eq!(at(&mut fonts, 4), whole[..3], "`AV w`");
    assert_eq!(at(&mut fonts, 9), whole[..7], "into the second line");
    assert!(at(&mut fonts, 0).is_empty());
}

/// The codes logged, of events that have one.
fn codes(logged: &crate::testing::Logged) -> Vec<String> {
    let codes = logged.codes.try_iter().filter(|code| !code.is_empty());
    codes.collect()
}

/// A text past [`MOST_TEXT`] bytes draws, measures and wraps as its start does, cut at a
/// character's start, and warns once.
///
/// Its start is one line of words, and the cut falls inside an `é`, so it's cut before it.
#[test]
fn a_text_past_its_cap_draws_measures_and_wraps_as_its_start() {
    let mut textures = Textures::default();
    let mut fonts = Fonts::new(&mut textures);
    let font = fonts.push(Some(inter()));
    let style = TextStyle {
        font: Some(font),
        size: 1.0,
        color: Vec4::ONE,
        align: [Align::Center; 2],
    };
    let mut start = "abcdefg ".repeat(MOST_TEXT / 8);
    start.truncate(MOST_TEXT - 1);
    let long = format!("{start}é{}", "past it ".repeat(512));
    assert_eq!(long.floor_char_boundary(MOST_TEXT), start.len());
    fonts.baked(&mut textures, "abcdefg ", &style);
    // So what's kept is the long text's alone.
    fonts.shapes.forget();
    let logged = crate::testing::logged();
    let drawn = |fonts: &mut Fonts, text: &str| -> Vec<(Mat4, Glyph, u64)> {
        fonts.lay_out(Mat4::IDENTITY, text, &style, 7).collect()
    };
    let cut = drawn(&mut fonts, &long);
    assert_eq!(cut.len(), start.len() - start.matches(' ').count());
    assert!(
        fonts.shapes.live <= MOST_TEXT,
        "{} glyphs",
        fonts.shapes.live
    );
    assert!(fonts.shapes.texts.len() <= MOST_TEXT);
    assert_eq!(fonts.measure(&long, &style), fonts.measure(&start, &style));
    let width = fonts.measure("abcdefg abcdefg abcdefg", &style).x;
    let (mut wrapped, mut wrapped_start) = (String::new(), String::new());
    fonts.wrap(&long, &style, 0.0, width, &mut wrapped);
    fonts.wrap(&start, &style, 0.0, width, &mut wrapped_start);
    assert!(wrapped == wrapped_start, "wrapped as its start");
    assert_eq!(cut, drawn(&mut fonts, &start), "drawn as its start");
    let warned = codes(&logged);
    assert_eq!(warned, ["engine.text_too_long"], "once, for all its cuts");
}

/// A text cut where no entity draws it, as a game's UI measures it, is named in the warning by its
/// first bytes.
#[test]
fn a_cut_text_s_warning_names_its_start() {
    use tracing::field::{Field, Visit};
    use tracing_subscriber::layer;

    /// Sends each event's `text` field.
    struct Texts(mpsc::Sender<String>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Texts {
        fn on_event(&self, event: &tracing::Event<'_>, _: layer::Context<'_, S>) {
            struct Text(Option<String>);
            impl Visit for Text {
                fn record_str(&mut self, field: &Field, value: &str) {
                    if field.name() == "text" {
                        self.0 = Some(value.to_owned());
                    }
                }
                fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}
            }
            let mut text = Text(None);
            event.record(&mut text);
            if let Some(text) = text.0 {
                let _ = self.0.send(text);
            }
        }
    }

    let mut textures = Textures::default();
    let mut fonts = Fonts::new(&mut textures);
    let font = fonts.push(Some(inter()));
    let style = TextStyle {
        font: Some(font),
        size: 1.0,
        color: Vec4::ONE,
        align: [Align::Start; 2],
    };
    let long = format!("Chapter one. {}", "word ".repeat(MOST_TEXT / 4));
    let (sent, texts) = mpsc::channel();
    let _logged = crate::testing::logged_with(Texts(sent));
    fonts.measure(&long, &style);
    let named: Vec<String> = texts.try_iter().collect();
    assert_eq!(named, [crate::reflect::shown(&long)]);
    assert!(named[0].starts_with("Chapter one."), "{named:?}");
}

/// A frame lays out at most [`MOST_FRAME_TEXT`] bytes of text: a text past it draws nothing, and
/// the next frame draws it.
///
/// It warns once. The texts are [`MOST_TEXT`] bytes each, so 16 fill a frame.
#[test]
fn a_frames_text_past_its_cap_draws_nothing_until_the_next_frame() {
    let mut textures = Textures::default();
    let mut fonts = Fonts::new(&mut textures);
    let font = fonts.push(Some(inter()));
    let style = TextStyle {
        font: Some(font),
        size: 1.0,
        color: Vec4::ONE,
        align: [Align::Start; 2],
    };
    fonts.baked(&mut textures, "0123456789aHi", &style);
    // A frame of its own, so the bake's text isn't counted against it.
    fonts.place(&mut textures);
    let fill = MOST_FRAME_TEXT / MOST_TEXT;
    let texts: Vec<String> = (0..=fill)
        .map(|text| format!("{text:02}{}", "a".repeat(MOST_TEXT - 2)))
        .collect();
    let logged = crate::testing::logged();
    let drawn =
        |fonts: &mut Fonts, text: &str| fonts.lay_out(Mat4::IDENTITY, text, &style, 0).count();
    for text in &texts[..fill] {
        assert_eq!(
            drawn(&mut fonts, text),
            MOST_TEXT,
            "within the frame's text"
        );
    }
    assert_eq!(drawn(&mut fonts, &texts[fill]), 0, "past the frame's text");
    assert_eq!(drawn(&mut fonts, "Hi"), 0, "past it too");
    fonts.place(&mut textures);
    assert_eq!(drawn(&mut fonts, &texts[fill]), MOST_TEXT, "the next frame");
    assert_eq!(drawn(&mut fonts, "Hi"), 2);
    assert_eq!(codes(&logged), ["engine.too_much_text"], "once");
}

/// Texts kept past [`MOST_FRAME_TEXT`] glyphs or bytes keep only those the ending frame drew.
///
/// The glyphs are made up, so nothing is shaped.
#[test]
fn texts_kept_past_their_cap_keep_only_the_last_frames() {
    let glyph = Shaped {
        advance: 0.5,
        offset: Vec2::ZERO,
        line: 0,
        at: 0,
        glyph: None,
        rtl: false,
    };
    let keep = |shapes: &mut Shapes, text: &str, glyphs: usize| -> u64 {
        let key = shapes.keyed.hash_one((0_u32, text));
        let from = (shapes.glyphs.len(), shapes.widths.len());
        shapes.glyphs.extend(std::iter::repeat_n(glyph, glyphs));
        shapes.widths.push(0.5);
        shapes.keep(key, 0, false, text, from);
        key
    };
    let big = "b".repeat(MOST_FRAME_TEXT);
    for (first, glyphs) in [("glyphs", MOST_FRAME_TEXT), (big.as_str(), 0)] {
        let mut shapes = Shapes::default();
        let old = keep(&mut shapes, first, glyphs);
        shapes.end_frame();
        assert!(shapes.find(old, 0, first).is_some(), "at its cap");
        shapes.end_frame();
        let new = keep(&mut shapes, "new", 1);
        shapes.end_frame();
        assert!(shapes.find(old, 0, first).is_none(), "past its cap");
        assert!(
            shapes.find(new, 0, "new").is_some(),
            "drawn in the ending frame"
        );
        assert_eq!(shapes.live, 1);
        assert!(
            shapes.glyphs.len() <= 512 && shapes.texts.len() <= 1 << 13,
            "compacted"
        );
    }
}

/// Texts without glyphs, such as line breaks alone, keep their arenas compacted too.
///
/// Each frame keeps a text of its own: 1,000 bytes, 100 lines and no glyphs.
#[test]
fn texts_without_glyphs_keep_their_arenas_compacted() {
    let mut shapes = Shapes::default();
    let mut text = String::new();
    for frame in 0..400 {
        text.clear();
        write!(text, "{frame:04}").expect("a string takes text");
        text.push_str(&"\n".repeat(996));
        let key = shapes.keyed.hash_one((0_u32, text.as_str()));
        let from = (shapes.glyphs.len(), shapes.widths.len());
        shapes.widths.extend([0.0; 100]);
        shapes.keep(key, 0, false, &text, from);
        shapes.end_frame();
    }
    let kept = KEPT_FRAMES as usize + 1;
    let texts = shapes.texts.len();
    assert!(texts <= 2 * kept * 1000, "{texts} bytes of texts");
    let widths = shapes.widths.len();
    assert!(widths <= 2 * kept * 100, "{widths} widths");
}

/// Once every page is full, the page drawn least lately empties for the glyphs wanted, and its
/// glyphs bake again when next drawn. A page drawn this frame never empties.
#[test]
fn the_page_drawn_least_lately_empties_once_all_are_full() {
    let mut textures = Textures::default();
    let mut pages = Pages::new(&mut textures);
    // A cell as large as a page can hold takes a page.
    let side = PAGE - 2 * bake::GAP;
    let cell = Cell {
        size: [side, side],
        low: Vec2::ZERO,
        texels: vec![[0; 4]; (side * side) as usize],
    };
    let most = pages::MOST_PAGES;
    let glyphs: Vec<u32> = (0..=most as u32)
        .map(|id| pages.glyph(pages::key(7, id)))
        .collect();
    for &glyph in &glyphs[..most] {
        assert!(pages.put(glyph, Some(&cell), &mut textures), "a page each");
    }
    let last = glyphs[most];
    assert!(
        !pages.put(last, Some(&cell), &mut textures),
        "every page took one this frame"
    );
    pages.end_frame();
    // Every page but the third drawn this frame.
    for (at, &glyph) in glyphs[..most].iter().enumerate() {
        if at != 2 {
            pages.drawn(glyph).expect("baked");
        }
    }
    assert!(
        pages.put(last, Some(&cell), &mut textures),
        "the third emptied"
    );
    assert_eq!(pages.glyphs[glyphs[2] as usize].state, State::Unbaked);
    assert_eq!(pages.drawn(last).map(|(_, placed)| placed.page), Some(2));
}

const SMALL: &str = r####"(
    ascent: 3, descent: 1, gap: 1, spacing: 1, space: 2,
    glyphs: [(letters: "o/,", rows: ["### .#", "#.# #.", "### .."])],
)"####;

/// The outlines the engine reads are the pixels drawn, on lines as tall as the rows say.
#[test]
fn a_drawn_font_reads_as_its_pixels() {
    let text = SMALL.replace("o/,", "o/");
    let file = gg_type::read(&text).expect("a font").file();
    let font = FontRef::new(&file).expect("it reads");
    let place = LocationRef::default();
    let metrics = font.metrics(Size::unscaled(), place);
    assert_eq!(metrics.units_per_em, 5 * 64);
    assert_eq!((metrics.ascent, metrics.descent), (4.0 * 64.0, -64.0));
    let widths = font.glyph_metrics(Size::unscaled(), place);
    for (letter, width, contours) in [('o', 4.0, 2), ('/', 3.0, 2), (' ', 3.0, 0)] {
        let id = font.charmap().map(letter).expect("a glyph");
        assert_eq!(widths.advance_width(id), Some(width * 64.0), "{letter:?}");
        let mut pen = Pen::default();
        let settings = DrawSettings::unhinted(Size::unscaled(), place);
        let outline = font.outline_glyphs().get(id).expect("an outline");
        outline.draw(settings, &mut pen).expect("it draws");
        pen.close();
        assert_eq!(pen.contours.len(), contours, "{letter:?}");
        assert!(pen.contours.iter().all(|contour| contour.len() == 4));
        // The areas its contours wind round add up to its pixels, a hole's taken away.
        let area: f64 = (pen.contours.iter().flatten())
            .map(|curve| curve.points())
            .map(|points| points[0].perp_dot(points[1]) / 2.0)
            .sum();
        let pixels = text.matches('#').count() as f64;
        let pixels = if letter == 'o' { pixels - 2.0 } else { 2.0 };
        let pixels = if letter == ' ' { 0.0 } else { pixels };
        assert_eq!(-area, pixels * 4096.0, "{letter:?}");
        assert!(bake::glyph(&file, id.to_u32(), 320.0).is_ok());
    }
    assert!(Face::new("small", file.into()).is_ok());
}

/// A `.font` file loads as the font it draws, and a package holds that font.
#[test]
fn a_drawn_font_loads_and_packs() {
    let path = std::env::temp_dir().join(format!("gg-drawn-{}.font", std::process::id()));
    std::fs::write(&path, SMALL.replace("o/,", "o/")).expect("written");
    assert!(face::read("small", &path).is_ok());
    let packed = face::cook("small", &path).expect("it packs");
    assert!(FontRef::new(&packed).is_ok());
    std::fs::write(&path, "(").expect("written");
    let error = face::read("small", &path).err().expect("refused");
    assert_eq!(error.code(), crate::codes::ASSET_BAD_FONT);
    std::fs::remove_file(&path).expect("removed");
}

/// The engine's own fonts bake each of their letters, and text set in one is kerned: an A and a V
/// stand nearer than each alone would have them.
#[test]
fn the_engines_drawn_fonts_bake_and_kern() {
    for (name, text) in gg_type::OWN {
        let font = gg_type::read(text).expect(name);
        let file = font.file();
        let read = FontRef::new(&file).expect(name);
        for &letter in font.letters.keys() {
            let id = read.charmap().map(letter).expect("a glyph");
            let outline = bake::glyph(&file, id.to_u32(), f64::from(font.units)).expect(name);
            assert_eq!(
                outline.is_none(),
                letter.is_whitespace(),
                "{name} {letter:?}"
            );
            let cell = outline.map(|outline| bake::cell(&outline));
            assert!(cell.is_none_or(|cell| cell.is_ok()), "{name} {letter:?}");
        }
        let mut fonts = Fonts::new(&mut Textures::default());
        let face = Face::new(name, file.into()).expect(name);
        assert_eq!(face.weight, font.weight as f32, "{name}");
        let font = fonts.push(Some(face));
        let style = TextStyle {
            font: Some(font),
            size: 1.0,
            color: Vec4::ONE,
            align: [Align::Start; 2],
        };
        let mut wide = |text: &str| fonts.measure(text, &style).x;
        let apart = wide("A") + wide("V") - wide("AV");
        assert_eq!(
            apart > 0.02,
            !name.ends_with("pixel") && !name.ends_with("arcade"),
            "{name}"
        );
    }
}
