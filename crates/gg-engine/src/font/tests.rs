use std::fmt::Write;
use std::sync::{Barrier, mpsc};
use std::thread;
use std::time::Duration;

use gg_core::math::Vec3;

use super::*;

/// How long a test of asks at once waits for each answer before failing.
///
/// An ask that never ends fails its test instead of stalling the run.
const ANSWERED: Duration = Duration::from_secs(30);

/// Inter, baked once a process.
fn inter() -> (Baked, Field) {
    let (field, _) = field_of(INTER).expect("Inter bakes");
    let font = FontRef::new(INTER).expect("Inter reads");
    let shaping = ShaperData::new(&font);
    let shaper = shaping.shaper(&font).build();
    let latin = Some(harfrust::script::LATIN);
    let plan = ShapePlan::new(&shaper, Direction::LeftToRight, latin, None, &features());
    let baked = Baked {
        bytes: INTER.into(),
        shaping,
        plan,
        glyphs: field.glyphs.clone(),
        units_per_em: field.units_per_em,
        lines: field.lines,
    };
    (baked, field)
}

/// The field's red, green and blue at `uv`, 0 to 1, linearly filtered and edge-clamped like the
/// GPU's sampler.
fn sample(field: &Field, uv: Vec2) -> [f32; 3] {
    let [width, height] = field.size;
    let texel = |x: i64, y: i64| {
        let x = x.clamp(0, i64::from(width) - 1) as usize;
        let y = y.clamp(0, i64::from(height) - 1) as usize;
        let at = (y * width as usize + x) * 4;
        [0, 1, 2].map(|c| f32::from(field.pixels[at + c]) / 255.0)
    };
    let x = uv.x * width as f32 - 0.5;
    let y = uv.y * height as f32 - 0.5;
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let (x0, y0) = (x0 as i64, y0 as i64);
    let corners = [texel(x0, y0), texel(x0 + 1, y0), texel(x0, y0 + 1)];
    let [a, b, c] = corners;
    let d = texel(x0 + 1, y0 + 1);
    [0, 1, 2].map(|i| {
        let top = a[i] + (b[i] - a[i]) * fx;
        let bottom = c[i] + (d[i] - c[i]) * fx;
        top + (bottom - top) * fy
    })
}

fn median([r, g, b]: [f32; 3]) -> f32 {
    r.min(g).max(r.max(g).min(b))
}

/// Compares `character`'s coverage of each pixel of a square `pixels` across an em.
///
/// It compares the coverage the text shader draws from `field` with the outline's coverage
/// (sampled 4 by 4). Returns the pixels differing by over half, and the pixels covered.
fn coverage(baked: &Baked, field: &Field, character: char, pixels: u32) -> (usize, usize) {
    let font = FontRef::new(INTER).expect("Inter reads");
    let id = font.charmap().map(character).expect("Inter maps it");
    let placed = baked
        .placed(id.to_u32(), "", 0)
        .expect("its glyph is in the field");
    let mut pen = Pen::default();
    let outline = font.outline_glyphs().get(id).expect("its outline");
    let settings = DrawSettings::unhinted(Size::unscaled(), LocationRef::default());
    outline.draw(settings, &mut pen).expect("its outline draws");
    let units = f64::from(
        font.metrics(Size::unscaled(), LocationRef::default())
            .units_per_em,
    );
    let mut shape: Shape<Contour> = Shape::default();
    for contour in &pen.contours {
        let segments = contour
            .iter()
            .filter_map(|command| command.segment(|at| at));
        shape.contours.push(Contour {
            segments: segments.collect(),
        });
    }
    let prepared = shape.prepare();
    let [low, high] = placed.plane;
    // View pixels the field's range spans, as the shader finds it.
    let range = (RANGE as f32 * pixels as f32 / EM as f32).max(1.0);
    let (mut wrong, mut covered) = (0, 0);
    let per_em = pixels as f32;
    let (from, to) = ((low * per_em).floor(), (high * per_em).ceil());
    for py in from.y as i32..to.y as i32 {
        let lines: Vec<_> = (0..4)
            .map(|sy| {
                let y = (py as f64 + (sy as f64 + 0.5) / 4.0) / f64::from(pixels) * units;
                prepared.scanline(y)
            })
            .collect();
        for px in from.x as i32..to.x as i32 {
            let at = Vec2::new(px as f32 + 0.5, py as f32 + 0.5) / per_em;
            let across = (at - low) / (high - low);
            let [top_left, bottom_right] = placed.rect;
            let uv = Vec2::new(
                top_left.x + (bottom_right.x - top_left.x) * across.x,
                bottom_right.y + (top_left.y - bottom_right.y) * across.y,
            );
            let inside = (median(sample(field, uv)) - 0.5) * range;
            let drawn = (inside + 0.5).clamp(0.0, 1.0);
            let mut hits = 0;
            for line in &lines {
                let mut cursor = line.cursor();
                for sx in 0..4 {
                    let x = (px as f64 + (sx as f64 + 0.5) / 4.0) / f64::from(pixels) * units;
                    hits += usize::from(cursor.filled(x, FillRule::Nonzero));
                }
            }
            let real = hits as f32 / 16.0;
            covered += usize::from(real > 0.0);
            wrong += usize::from((drawn - real).abs() > 0.5);
        }
    }
    (wrong, covered)
}

/// A field draws glyphs as their outlines cover pixels, above and below its own size.
///
/// At most 1% of covered pixels are over half wrong (a corner rounding off). A misplaced, flipped
/// or misscaled cell, or a wrong distance sign, would get most pixels wrong.
#[test]
fn a_field_draws_its_glyphs_as_their_outlines_cover() {
    let (baked, field) = inter();
    for character in ['A', 'g', '&', '@', 'é', '€', 'W'] {
        for pixels in [16, 48, 160] {
            let (wrong, covered) = coverage(&baked, &field, character, pixels);
            assert!(
                wrong * 100 <= covered,
                "{character:?} at {pixels} pixels an em: {wrong} of {covered} drawn wrong"
            );
        }
    }
}

/// A baked font reads back from its package bytes.
///
/// Bytes cut short, bytes past the field, or under 1 unit per em (positions divide by it) are
/// refused.
#[test]
fn a_baked_font_reads_back_from_its_bytes() {
    let bake = bake_inter();
    let bytes = bake.bytes();
    let read = Bake::read(&bytes).expect("it reads back");
    assert_eq!(read.size, bake.size);
    assert_eq!(read.pixels, bake.pixels);
    assert_eq!(read.baked.glyphs, bake.baked.glyphs);
    assert_eq!(read.baked.units_per_em, bake.baked.units_per_em);
    assert_eq!(read.baked.lines, bake.baked.lines);
    assert_eq!(read.baked.bytes, bake.baked.bytes);
    assert_eq!(read.bytes(), bytes);
    assert!(Bake::read(&bytes[..bytes.len() - 1]).is_err(), "cut short");
    // Units per em, after the field's width and height.
    for units in [0.0_f32, -2048.0, 0.5] {
        let mut unitless = bytes.clone();
        unitless[8..12].copy_from_slice(&units.to_le_bytes());
        let error = Bake::read(&unitless).err();
        assert!(
            error.is_some_and(|error| error.contains("units per em")),
            "{units}"
        );
    }
    let mut longer = bytes;
    longer.push(0);
    assert!(Bake::read(&longer).is_err(), "a byte past its field");
}

/// A field holds a glyph per mapped Windows-1252 character, and the `.notdef`.
///
/// A space's glyph has no cell. The `.notdef` draws for a character the font lacks, except
/// whitespace or controls. The field fits a texture every device takes.
#[test]
fn a_field_holds_windows_1252s_glyphs() {
    let (baked, field) = inter();
    let font = FontRef::new(INTER).expect("Inter reads");
    let charmap = font.charmap();
    for character in characters() {
        let id = charmap
            .map(character)
            .expect("Inter maps Windows-1252")
            .to_u32();
        let held = baked.glyphs.binary_search_by_key(&id, |&(id, _)| id);
        assert!(held.is_ok(), "{character:?}");
    }
    let space = charmap.map(' ').expect("a space").to_u32();
    assert_eq!(baked.placed(space, " ", 0), None);
    let notdef = baked.placed(0, "漢", 0).expect("the .notdef");
    assert_eq!(baked.placed(0, "\t", 0), None);
    assert_eq!(baked.placed(0, "\u{7}", 0), None);
    let a = charmap.map('a').expect("an a").to_u32();
    assert_ne!(baked.placed(a, "a", 0), Some(notdef));
    let [width, height] = field.size;
    assert!(width <= 1024 && height <= 1024, "{width}x{height}");
    assert_eq!(field.pixels.len(), width as usize * height as usize * 4);
}

/// Text lays out in lines a line apart, aligned as the style says, and kerned.
///
/// `AV` is narrower than `A` and `V` apart.
#[test]
fn text_lays_out_in_aligned_lines_kerned() {
    let (baked, _) = inter();
    let mut fonts = Fonts::new(&mut Textures::default());
    let font = fonts.push(Texture::WHITE, Some(baked));
    let style = |align| TextStyle {
        font: Some(font),
        size: 2.0,
        color: Vec4::ONE,
        align,
    };
    // Each glyph's middle, across and up.
    let middles = |fonts: &mut Fonts, text: &str, align| -> Vec<Vec2> {
        let glyphs = fonts.lay_out(Mat4::IDENTITY, text, &style(align), 0);
        glyphs
            .map(|(at, ..)| at.w_axis.truncate().truncate())
            .collect()
    };
    let start = [Align::Start; 2];
    let [a, v] = middles(&mut fonts, "A V", start)[..] else {
        panic!("an A and a V, the space drawing nothing")
    };
    let [a_kerned, v_kerned] = middles(&mut fonts, "AV", start)[..] else {
        panic!("an A and a V")
    };
    assert_eq!(a, a_kerned);
    assert!(v_kerned.x < v.x, "{v_kerned} is kerned toward the A");
    // The first line's ascent is at the top, and the next baseline is a line below.
    let lines = fonts.fonts[0].baked.as_ref().expect("baked").lines;
    assert!(a.y < 0.0 && a.y > -lines.ascent * 2.0, "{a}");
    let [first, second] = middles(&mut fonts, "A\nA", start)[..] else {
        panic!("two As")
    };
    assert_eq!(first, a);
    let below = first.y - lines.advance() * 2.0;
    assert!((second.y - below).abs() < 1e-5, "{second} on the next line");
    // Middle, then bottom, at the origin: the same box, a line tall.
    let middle = middles(&mut fonts, "A", [Align::Center; 2])[0];
    let end = middles(&mut fonts, "A", [Align::End; 2])[0];
    let tall = (lines.ascent - lines.descent) * 2.0;
    assert!((middle.y - (a.y + tall / 2.0)).abs() < 1e-5, "{middle}");
    assert!((end.y - (a.y + tall)).abs() < 1e-5, "{end}");
    // Across: half the width left of the start, then all of it.
    assert!(end.x < middle.x && middle.x < a.x, "{a} {middle} {end}");
    assert!(((a.x - middle.x) * 2.0 - (a.x - end.x)).abs() < 1e-5);
    // Each line aligns on its own: the shorter line's middle is the longer's.
    let [_, _, b] = middles(&mut fonts, "AA\nB", [Align::Center, Align::Start])[..] else {
        panic!("three letters")
    };
    let centered = middles(&mut fonts, "B", [Align::Center, Align::Start])[0];
    assert!((b.x - centered.x).abs() < 1e-5, "{b} {centered}");
}

/// Text kept shaped draws bit for bit as text shaped afresh, at any style, while texts come and
/// go, leave unused, and are compacted.
///
/// The fresh fonts forget each text by ending more frames than a text is kept.
#[test]
fn text_kept_shaped_draws_as_text_shaped_afresh() {
    let (baked, _) = inter();
    let (more, _) = inter();
    let mut kept = Fonts::new(&mut Textures::default());
    let mut fresh = Fonts::new(&mut Textures::default());
    let font = kept.push(Texture::WHITE, Some(baked));
    fresh.push(Texture::WHITE, Some(more));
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
    let mut textures = Textures::default();
    let texts = ["AV", "A V\nWWW", "", "\n\nx", "Kept", "Ünïcode ½"];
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
                fresh.place(&mut textures);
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
        placed: None,
    };
    let mut text = String::with_capacity(32);
    for run in 0..256 {
        let mut shapes = Shapes::default();
        let mut frame = |shapes: &mut Shapes, frame: u32| {
            for constant in ["Score", "Lives"] {
                let key = shapes.keyed.hash_one((None::<u32>, constant));
                if shapes.find(key, None, constant).is_none() {
                    let from = (shapes.glyphs.len(), shapes.widths.len());
                    shapes.glyphs.extend([glyph; 5]);
                    shapes.widths.push(2.5);
                    shapes.keep(key, None, constant, from);
                }
            }
            text.clear();
            write!(text, "Frame {frame:06}").expect("a string takes text");
            let key = shapes.keyed.hash_one((None::<u32>, text.as_str()));
            assert!(shapes.find(key, None, &text).is_none(), "a text of its own");
            let from = (shapes.glyphs.len(), shapes.widths.len());
            shapes.glyphs.extend([glyph; 12]);
            shapes.widths.push(6.0);
            shapes.keep(key, None, &text, from);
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
    let (baked, _) = inter();
    let mut fonts = Fonts::new(&mut Textures::default());
    let font = fonts.push(Texture::WHITE, Some(baked));
    let style = TextStyle {
        font: Some(font),
        size: 2.0,
        color: Vec4::ONE,
        align: [Align::Start; 2],
    };
    let lines = fonts.fonts[0].baked.as_ref().expect("baked").lines;
    let [a, v, av] = ["A", "V", "AV"].map(|text| fonts.measure(text, &style));
    assert!(av.x < a.x + v.x, "kerned: {av} against {a} and {v}");
    let tall = (lines.ascent - lines.descent) * 2.0;
    assert!((a.y - tall).abs() < 1e-5, "{a}");
    let two = fonts.measure("AV\nA", &style);
    assert_eq!(two.x, av.x, "its widest line");
    assert!((two.y - tall - lines.advance() * 2.0).abs() < 1e-5, "{two}");
    assert_eq!(fonts.measure("", &style), Vec2::new(0.0, a.y));
    // Aligned right, it starts as far left of the origin as it's wide.
    let first = |fonts: &mut Fonts, align| {
        let style = TextStyle { align, ..style };
        let mut glyphs = fonts.lay_out(Mat4::IDENTITY, "AV", &style, 0);
        let (at, ..) = glyphs.next().expect("an A");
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
    let mut bytes = INTER.to_vec();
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

/// A font too large for a field is refused with `engine.bad_font` before any cell is made, saying
/// which.
///
/// Too large means a cell larger than a field can be, or cells totaling more than one holds. Inter
/// at 1 unit to the em has cells of tens of gigabytes each. At 64, its cells are megabytes each and
/// gigabytes together. Either would otherwise be made, or fail and abort. A non-finite outline
/// point is refused too.
#[test]
fn a_font_too_large_for_a_field_is_refused_before_its_cells_are_made() {
    let path = Path::new("large.ttf");
    let refused = bake_bytes("large", path, inter_of(1).into());
    let error = refused.err().expect("refused");
    assert_eq!(error.code(), "engine.bad_font");
    let message = error.to_string();
    let alone = "too large for a field of 8192 texels square: its cell, at 48 texels an em";
    assert!(message.contains(alone), "{message}");
    let error = super::field(&inter_of(64)).err().expect("refused");
    assert!(
        error.contains("has glyphs too large together for a field of 8192 texels square"),
        "{error}"
    );
    let nowhere = Point::new(f64::NAN, 1.0);
    let contour = vec![Command::Line(Point::new(0.0, 0.0), nowhere)];
    let error = outline(1, &[contour], 2048.0).err().expect("refused");
    assert!(error.contains("isn't a finite number"), "{error}");
}

/// A process bakes a font's bytes once, and other bytes bake apart.
///
/// The test uses Inter at 8,192 and 16,384 units to the em (quick to bake). No other test bakes
/// those, so each first bake here is the process's first.
#[test]
fn a_process_bakes_a_fonts_bytes_once() {
    let bytes = inter_of(8192);
    let (first, cached) = field_of(&bytes).expect("it bakes");
    assert!(!cached, "the process's first bake of these bytes");
    let (again, cached) = field_of(&bytes).expect("it bakes again");
    assert!(cached, "the field the first bake made");
    assert_eq!(again.size, first.size);
    assert_eq!(again.pixels, first.pixels);
    assert_eq!(again.glyphs, first.glyphs);
    assert_eq!(again.units_per_em, first.units_per_em);
    assert_eq!(again.lines, first.lines);
    let (other, cached) = field_of(&inter_of(16384)).expect("it bakes");
    assert!(!cached, "other bytes bake apart");
    assert_ne!(other.units_per_em, first.units_per_em);
}

/// Threads asking for two fonts at once share one bake a font.
///
/// Each font bakes once, by the first asker. The rest wait for that bake and take its field: its
/// units, its texels. The test uses Inter at 4,096 and 12,288 units to the em, which no other test
/// bakes.
#[test]
fn threads_asking_at_once_share_one_bake_a_font() {
    let fonts = [inter_of(4096), inter_of(12288)].map(Arc::new);
    let asking = Arc::new(Barrier::new(8));
    let (answer, answers) = mpsc::channel();
    for ask in 0..8 {
        let font = ask % 2;
        let (bytes, asking) = (Arc::clone(&fonts[font]), Arc::clone(&asking));
        let answer = answer.clone();
        thread::spawn(move || {
            asking.wait();
            answer.send((font, field_of(&bytes)))
        });
    }
    let asked: Vec<_> = (0..8)
        .map(|_| answers.recv_timeout(ANSWERED).expect("an ask ends"))
        .collect();
    for (font, units) in [4096.0, 12288.0].into_iter().enumerate() {
        let fields: Vec<_> = (asked.iter().filter(|(of, _)| *of == font))
            .map(|(_, asked)| asked.as_ref().expect("it bakes"))
            .collect();
        let bakes = fields.iter().filter(|(_, cached)| !cached).count();
        assert_eq!(bakes, 1, "font {font}'s bakes");
        for (field, _) in &fields {
            assert_eq!(field.units_per_em, units, "font {font}'s own field");
            assert!(field.pixels == fields[0].0.pixels, "font {font}'s texels");
        }
    }
}

/// A bake in flight is waited for off the pool, and a failed one isn't kept.
///
/// Threads outside the job system's pool that ask meanwhile wait for the bake, and take its error
/// when it fails. A pool thread that asks bakes on its own instead, because it may be running that
/// bake itself. The next ask after the failure bakes again.
#[test]
fn a_bake_in_flight_is_waited_for_off_the_pool_and_a_failed_one_isnt_kept() {
    fn tiny() -> Field {
        Field {
            size: [1, 1],
            pixels: vec![0; 4],
            glyphs: Vec::new(),
            units_per_em: 1.0,
            lines: Lines {
                ascent: 1.0,
                descent: 0.0,
                gap: 0.0,
            },
        }
    }
    let bytes: &'static [u8] = b"a font's bytes that only this test bakes";
    let (started, baking) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let baker = thread::spawn(move || {
        bake_once(bytes, |_| {
            started.send(()).expect("the test waits");
            released.recv().expect("the test releases it");
            Err("it failed".to_owned())
        })
    });
    baking.recv().expect("it bakes");
    let fields = FIELDS.lock().expect("no thread panics holding it");
    let found = fields.iter().find(|flight| *flight.bytes == *bytes);
    let flight = Arc::clone(found.expect("in flight"));
    drop(fields);

    let (answer, answers) = mpsc::channel();
    for _ in 0..3 {
        let answer = answer.clone();
        let waited = move || answer.send(bake_once(bytes, |_| Err("a waiter baked".to_owned())));
        thread::spawn(waited);
    }
    let (pooled, pool_answer) = mpsc::channel();
    let on_pool = move || pooled.send(jobs::on_threads(2, || bake_once(bytes, |_| Ok(tiny()))));
    thread::spawn(on_pool);
    let on_pool = pool_answer
        .recv_timeout(ANSWERED)
        .expect("a pool thread doesn't wait");
    assert_eq!(
        on_pool.map(|(_, cached)| cached),
        Ok(false),
        "it baked alone"
    );
    // The flight is held by the cache, the baker, this test and each waiter.
    let deadline = Instant::now() + ANSWERED;
    while Arc::strong_count(&flight) < 6 {
        assert!(Instant::now() < deadline, "the waiters never asked");
        thread::yield_now();
    }

    release.send(()).expect("the baker waits");
    for _ in 0..3 {
        let waited = answers.recv_timeout(ANSWERED).expect("a waiter wakes");
        assert_eq!(waited.err().as_deref(), Some("it failed"));
    }
    let baked = baker.join().expect("it baked");
    assert_eq!(baked.err().as_deref(), Some("it failed"));
    let again = bake_once(bytes, |_| Ok(tiny()));
    assert_eq!(again.map(|(_, cached)| cached), Ok(false), "baked again");
}

/// A file that isn't a font, or is one without outlines, is refused, saying why.
#[test]
fn what_isnt_a_font_of_outlines_is_refused() {
    let error = super::field(b"not a font").err().expect("refused");
    assert!(
        error.contains("isn't a TrueType or OpenType font"),
        "{error}"
    );
    let path = Path::new("no such folder/title.ttf");
    let error = bake("title", path).err().expect("refused");
    assert_eq!(error.code(), "engine.bad_font");
    assert!(error.to_string().contains("\"title\""), "{error}");
}

/// A text wraps at spaces to stay within a width, keeping its bytes, and a word wider than the
/// width overflows its own line.
#[test]
fn text_wraps_at_spaces_within_a_width() {
    let (baked, _) = inter();
    let mut fonts = Fonts::new(&mut Textures::default());
    let font = fonts.push(Texture::WHITE, Some(baked));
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
    let (baked, _) = inter();
    let mut fonts = Fonts::new(&mut Textures::default());
    let font = fonts.push(Texture::WHITE, Some(baked));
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
    let (baked, _) = inter();
    let mut fonts = Fonts::new(&mut Textures::default());
    let font = fonts.push(Texture::WHITE, Some(baked));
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
    let (baked, _) = inter();
    let mut fonts = Fonts::new(&mut Textures::default());
    let font = fonts.push(Texture::WHITE, Some(baked));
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
        assert!(near(under, own[i].1.color.w), "the letter's own alpha");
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
    let (baked, _) = inter();
    let mut fonts = Fonts::new(&mut Textures::default());
    let font = fonts.push(Texture::WHITE, Some(baked));
    let style = TextStyle {
        font: Some(font),
        size: 2.0,
        color: Vec4::ONE,
        align: [Align::Center; 2],
    };
    let text = "AV wave\nAV";
    let at = |fonts: &mut Fonts, shown: usize| -> Vec<Vec2> {
        let glyphs = fonts.lay_out_start(Mat4::IDENTITY, text, &style, 0, shown);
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
    let (baked, _) = inter();
    let mut fonts = Fonts::new(&mut Textures::default());
    let font = fonts.push(Texture::WHITE, Some(baked));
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
    use tracing_subscriber::layer::{self, SubscriberExt};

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

    let (baked, _) = inter();
    let mut fonts = Fonts::new(&mut Textures::default());
    let font = fonts.push(Texture::WHITE, Some(baked));
    let style = TextStyle {
        font: Some(font),
        size: 1.0,
        color: Vec4::ONE,
        align: [Align::Start; 2],
    };
    let long = format!("Chapter one. {}", "word ".repeat(MOST_TEXT / 4));
    let _logged = crate::testing::logged();
    let (sent, texts) = mpsc::channel();
    let subscriber = tracing_subscriber::registry().with(Texts(sent));
    let _texts = tracing::subscriber::set_default(subscriber);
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
    let (baked, _) = inter();
    let mut textures = Textures::default();
    let mut fonts = Fonts::new(&mut textures);
    let font = fonts.push(Texture::WHITE, Some(baked));
    let style = TextStyle {
        font: Some(font),
        size: 1.0,
        color: Vec4::ONE,
        align: [Align::Start; 2],
    };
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
        placed: None,
    };
    let keep = |shapes: &mut Shapes, text: &str, glyphs: usize| -> u64 {
        let key = shapes.keyed.hash_one((None::<u32>, text));
        let from = (shapes.glyphs.len(), shapes.widths.len());
        shapes.glyphs.extend(std::iter::repeat_n(glyph, glyphs));
        shapes.widths.push(0.5);
        shapes.keep(key, None, text, from);
        key
    };
    let big = "b".repeat(MOST_FRAME_TEXT);
    for (first, glyphs) in [("glyphs", MOST_FRAME_TEXT), (big.as_str(), 0)] {
        let mut shapes = Shapes::default();
        let old = keep(&mut shapes, first, glyphs);
        shapes.end_frame();
        assert!(shapes.find(old, None, first).is_some(), "at its cap");
        shapes.end_frame();
        let new = keep(&mut shapes, "new", 1);
        shapes.end_frame();
        assert!(shapes.find(old, None, first).is_none(), "past its cap");
        assert!(
            shapes.find(new, None, "new").is_some(),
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
        let key = shapes.keyed.hash_one((None::<u32>, text.as_str()));
        let from = (shapes.glyphs.len(), shapes.widths.len());
        shapes.widths.extend([0.0; 100]);
        shapes.keep(key, None, &text, from);
        shapes.end_frame();
    }
    let kept = KEPT_FRAMES as usize + 1;
    let texts = shapes.texts.len();
    assert!(texts <= 2 * kept * 1000, "{texts} bytes of texts");
    let widths = shapes.widths.len();
    assert!(widths <= 2 * kept * 100, "{widths} widths");
}
