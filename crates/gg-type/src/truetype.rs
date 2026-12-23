//! TrueType files: the tables of the OpenType specification that shaping and outlines read.

use std::iter;

use crate::{Letter, Point, Typeface};

/// Big-endian words, as a font's tables hold them.
#[derive(Default)]
struct Table(Vec<u8>);

impl Table {
    /// Adds each of `words` as 16 bits. Every number here fits, signed or not.
    fn words(&mut self, words: impl IntoIterator<Item = i32>) -> &mut Self {
        for word in words {
            self.0.extend((word as u16).to_be_bytes());
        }
        self
    }

    fn longs(&mut self, longs: impl IntoIterator<Item = u32>) -> &mut Self {
        for long in longs {
            self.0.extend(long.to_be_bytes());
        }
        self
    }
}

/// The most pairs a subtable of kerning holds, whose length is 16 bits.
const MOST_PAIRS: usize = 10_000;

/// `font`'s file.
pub(crate) fn file(font: &Typeface) -> Vec<u8> {
    let [mut glyf, mut loca, mut hmtx, mut cmap] = [(); 4].map(|()| Table::default());
    let version = 0x0001_0000;
    let count = font.letters.len() as u32;
    cmap.words([0, 1, 3, 10]).longs([12]).words([12, 0]);
    cmap.longs([16 + 12 * count, 0, count]);
    // Glyph 0 stands for letters the font lacks. Text draws those from other fonts.
    let lacks = Letter::default();
    let (mut most_points, mut most_outlines, mut widest) = (0, 0, 0);
    let (mut low, mut high) = ((0, 0), (0, 0));
    for letter in iter::once(&lacks).chain(font.letters.values()) {
        loca.longs([glyf.0.len() as u32]);
        let points: Vec<Point> = letter.outlines.iter().flatten().copied().collect();
        let least = |of: fn(&Point) -> i32| points.iter().map(of).min().unwrap_or(0);
        let most = |of: fn(&Point) -> i32| points.iter().map(of).max().unwrap_or(0);
        let (from, to) = (
            (least(|at| at.x), least(|at| at.y)),
            (most(|at| at.x), most(|at| at.y)),
        );
        hmtx.words([letter.advance, from.0]);
        widest = widest.max(letter.advance);
        if points.is_empty() {
            continue;
        }
        (low, high) = (
            (low.0.min(from.0), low.1.min(from.1)),
            (high.0.max(to.0), high.1.max(to.1)),
        );
        most_points = most_points.max(points.len() as i32);
        most_outlines = most_outlines.max(letter.outlines.len() as i32);
        glyf.words([letter.outlines.len() as i32, from.0, from.1, to.0, to.1]);
        glyf.words(letter.outlines.iter().scan(-1, |last, outline| {
            *last += outline.len() as i32;
            Some(*last)
        }));
        // No instructions. Each point is 16 bits from the last each way.
        glyf.words([0])
            .0
            .extend(points.iter().map(|at| u8::from(at.on)));
        let apart = |of: fn(&Point) -> i32| {
            (points.iter().map(of)).scan(0, |last, at| Some(at - std::mem::replace(last, at)))
        };
        glyf.words(apart(|at| at.x)).words(apart(|at| at.y));
        glyf.0.resize(glyf.0.len().next_multiple_of(4), 0);
    }
    loca.longs([glyf.0.len() as u32]);
    for (glyph, &letter) in (1..).zip(font.letters.keys()) {
        cmap.longs([letter.into(), letter.into(), glyph]);
    }
    let [mut head, mut hhea, mut maxp, mut os2] = [(); 4].map(|()| Table::default());
    head.longs([version, 0, 0, 0x5f0f_3cf5])
        .words([0, font.units]);
    head.longs([0; 4]).words([low.0, low.1, high.0, high.1]);
    head.words([0, 8, 2, 1, 0]);
    hhea.longs([version]);
    hhea.words([font.ascent, font.descent, 0, widest]);
    hhea.words([0, 0, high.0, 1, 0, 0, 0, 0, 0, 0, 0, count as i32 + 1]);
    maxp.longs([version]);
    maxp.words([count as i32 + 1, most_points, most_outlines, 0, 0, 2]);
    maxp.words([0; 8]);
    // Of version 0: how heavy it is, and lines as `hhea` has them.
    os2.words([0, widest / 2, font.weight as i32, 5])
        .words([0; 28]);
    os2.words([0x20, 0xffff, font.ascent, font.descent, 0]);
    os2.words([font.ascent, -font.descent]);
    let mut tables = vec![
        (b"OS/2", os2),
        (b"cmap", cmap),
        (b"glyf", glyf),
        (b"head", head),
        (b"hhea", hhea),
        (b"hmtx", hmtx),
    ];
    if !font.kerning.is_empty() {
        tables.push((b"kern", kern(font)));
    }
    tables.push((b"loca", loca));
    tables.push((b"maxp", maxp));
    let mut file = Table::default();
    let count = tables.len() as i32;
    let log = count.ilog2() as i32;
    file.longs([version])
        .words([count, 16 << log, log, 16 * (count - (1 << log))]);
    let mut at = 12 + 16 * tables.len();
    for (tag, table) in &tables {
        file.0.extend(*tag);
        // No checksum: nothing here reads it.
        file.longs([0, at as u32, table.0.len() as u32]);
        at += table.0.len().next_multiple_of(4);
    }
    for (_, table) in tables {
        file.0.extend(table.0);
        file.0.resize(file.0.len().next_multiple_of(4), 0);
    }
    file.0
}

/// The kerning's table: pairs in order, in as many subtables as they take.
fn kern(font: &Typeface) -> Table {
    let glyph = |letter: char| 1 + font.letters.range(..letter).count() as i32;
    let pairs: Vec<[i32; 3]> = font
        .kerning
        .iter()
        .map(|(&(first, second), &by)| [glyph(first), glyph(second), by])
        .collect();
    let mut kern = Table::default();
    kern.words([0, pairs.len().div_ceil(MOST_PAIRS) as i32]);
    for pairs in pairs.chunks(MOST_PAIRS) {
        let count = pairs.len() as i32;
        let log = count.ilog2() as i32;
        kern.words([0, 14 + 6 * count, 1]);
        kern.words([count, 6 << log, log, 6 * (count - (1 << log))]);
        kern.words(pairs.iter().flatten().copied());
    }
    kern
}
