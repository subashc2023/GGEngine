//! Pages: data textures that every font's glyphs share, a cell each, baked as text first draws them.
//!
//! - The pages' textures are [reserved](Textures::reserve_written) as a context is made, so no
//!   other texture's index depends on when text is first drawn. Each takes the GPU's memory from
//!   its first glyph on.
//! - A page holds cells on shelves, each shelf as tall as its cells, up to [`SHELF_STEP`] texels
//!   more. Cells are [`GAP`] apart, and a frame writes each with a texel of zeros round it.
//! - Once every page is full, the page drawn least lately is emptied for the glyphs wanted. Its
//!   glyphs bake again when next drawn. A page drawn this frame is never emptied, so what a frame
//!   draws is what its pages hold.

use std::collections::HashMap;

use gg_core::math::Vec2;
use gg_renderer::{Texels, Texture, Textures};

use super::bake::{Cell, EM, GAP};
use crate::ecs::hasher::Mixed;

/// Texels a page is across and down: 4 MiB of RGBA8, room for some 500 letters.
pub(super) const PAGE: u32 = 1024;

/// The most pages: 64 MiB of the GPU's memory, room for some 8,000 letters.
pub(super) const MOST_PAGES: usize = 16;

/// Shelves' heights are multiples of this, so cells of about one height share a shelf.
const SHELF_STEP: u32 = 8;

/// A glyph by its face and its ID in it: `face << 32 | id`.
pub(super) type Key = u64;

/// The key of glyph `id` of face `face`.
pub(super) fn key(face: u32, id: u32) -> Key {
    u64::from(face) << 32 | u64::from(id)
}

/// Where a baked glyph's cell is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Placed {
    pub(super) page: u16,
    /// The cell in its page: top left, then bottom right, in texture coordinates.
    pub(super) rect: [Vec2; 2],
    /// The cell about the origin on the baseline: bottom left, then top right, in ems, +Y up.
    pub(super) plane: [Vec2; 2],
}

/// Whether a glyph is baked.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum State {
    /// Never baked, or not since its page was emptied.
    Unbaked,
    /// Waiting for the frame's end to bake.
    Wanted,
    /// Baked: its cell, or `None` for a glyph that draws nothing.
    Baked(Option<Placed>),
}

/// A glyph text has been shaped into.
pub(super) struct Glyph {
    pub(super) key: Key,
    pub(super) state: State,
}

/// A page's shelves, and the last frame that drew a glyph on it.
struct Page {
    shelves: Vec<Shelf>,
    /// Where the next shelf would start.
    bottom: u32,
    drawn: u64,
}

/// A row of cells: its top, its height and how far across its cells reach, in texels.
struct Shelf {
    y: u32,
    height: u32,
    x: u32,
}

/// The pages, and the glyphs that text has been shaped into, baked or not.
///
/// A glyph keeps its place in `glyphs` for the run, so kept shapes name it by that place: its
/// cell may move as pages empty, and its state says where it is.
pub(super) struct Pages {
    textures: Vec<Texture>,
    pages: Vec<Page>,
    by_key: HashMap<Key, u32, Mixed>,
    pub(super) glyphs: Vec<Glyph>,
    /// The glyphs to bake at the frame's end, by their places in `glyphs`, in the order wanted.
    pub(super) wanted: Vec<u32>,
    /// Counts frames.
    frame: u64,
    /// A cell's texels and the zeros round it, top row first, as its page takes them.
    rows: Vec<u8>,
}

impl Pages {
    /// No glyphs, and the pages' textures reserved in `textures`.
    ///
    /// # Panics
    ///
    /// If `textures` hasn't room for them, as no context's textures lack it as it's made.
    pub(super) fn new(textures: &mut Textures) -> Self {
        let textures = (0..MOST_PAGES).map(|page| {
            let name = format!("glyph page {page}");
            let reserved = textures.reserve_written(&name, [PAGE; 2], Texels::Data);
            reserved.expect("a context's textures have room for its glyphs' pages as it's made")
        });
        Self {
            textures: textures.collect(),
            pages: Vec::new(),
            by_key: HashMap::default(),
            glyphs: Vec::new(),
            wanted: Vec::new(),
            frame: 0,
            rows: Vec::new(),
        }
    }

    /// The pages' textures, every one, made or not.
    pub(super) fn textures(&self) -> &[Texture] {
        &self.textures
    }

    /// The place of glyph `key` in [`glyphs`](Self::glyphs), added unbaked if it's new.
    pub(super) fn glyph(&mut self, key: Key) -> u32 {
        let next = u32::try_from(self.glyphs.len()).expect("fewer than 2^32 glyphs");
        let at = *self.by_key.entry(key).or_insert(next);
        if at == next {
            self.glyphs.push(Glyph {
                key,
                state: State::Unbaked,
            });
        }
        at
    }

    /// Whether glyph `at` is baked. If it isn't, it's wanted for the frame's end.
    pub(super) fn ready(&mut self, at: u32) -> bool {
        let glyph = &mut self.glyphs[at as usize];
        match glyph.state {
            State::Baked(_) => true,
            State::Wanted => false,
            State::Unbaked => {
                glyph.state = State::Wanted;
                self.wanted.push(at);
                false
            }
        }
    }

    /// Glyph `at`'s page and cell, if it's baked with one, its page marked drawn this frame.
    pub(super) fn drawn(&mut self, at: u32) -> Option<(Texture, Placed)> {
        let State::Baked(Some(placed)) = self.glyphs[at as usize].state else {
            return None;
        };
        self.pages[usize::from(placed.page)].drawn = self.frame;
        Some((self.textures[usize::from(placed.page)], placed))
    }

    /// Ends a frame.
    pub(super) fn end_frame(&mut self) {
        self.frame += 1;
    }

    /// Puts glyph `at`'s `cell`, baked, in a page, and writes it there through `textures`.
    ///
    /// `None` is a glyph that draws nothing. Returns `false`, leaving the glyph wanted, if no page
    /// has room and every page holds a glyph this frame drew.
    pub(super) fn put(&mut self, at: u32, cell: Option<&Cell>, textures: &mut Textures) -> bool {
        let Some(cell) = cell else {
            self.glyphs[at as usize].state = State::Baked(None);
            return true;
        };
        let Some((page, corner)) = self.room(cell.size) else {
            return false;
        };
        self.write(textures, page, corner, cell);
        // So no glyph baked after it this frame empties its page.
        self.pages[page].drawn = self.frame;
        let [x, y] = corner.map(|side| side as f32);
        let [w, h] = cell.size.map(|side| side as f32);
        let side = PAGE as f32;
        let placed = Placed {
            page: page as u16,
            rect: [Vec2::new(x, y) / side, Vec2::new(x + w, y + h) / side],
            plane: [cell.low, cell.low + Vec2::new(w, h) / EM as f32],
        };
        self.glyphs[at as usize].state = State::Baked(Some(placed));
        true
    }

    /// Forgets every glyph of face `face`, as when its file changes: each bakes again when next
    /// drawn. Their cells stay taken until their pages empty.
    #[cfg(feature = "dev")]
    pub(super) fn forget(&mut self, face: u32) {
        for glyph in &mut self.glyphs {
            if glyph.key >> 32 == u64::from(face) && glyph.state != State::Wanted {
                glyph.state = State::Unbaked;
            }
        }
    }

    /// A page and a corner in it with room for a cell of `size` texels and its gaps.
    ///
    /// It's a shelf of the cell's height with room left, else a new shelf, a new page, or the
    /// page drawn least lately emptied, if a frame before this one drew it.
    fn room(&mut self, size: [u32; 2]) -> Option<(usize, [u32; 2])> {
        let [width, height] = size.map(|side| side + GAP);
        let height = height.next_multiple_of(SHELF_STEP).min(PAGE);
        for (page, held) in self.pages.iter_mut().enumerate() {
            let mut shelves = held.shelves.iter_mut();
            if let Some(shelf) =
                shelves.find(|shelf| shelf.height == height && shelf.x + width <= PAGE)
            {
                let corner = [shelf.x, shelf.y];
                shelf.x += width;
                return Some((page, corner));
            }
        }
        let page = match self
            .pages
            .iter()
            .position(|held| held.bottom + height <= PAGE)
        {
            Some(page) => page,
            None if self.pages.len() < self.textures.len() => {
                self.pages.push(Page {
                    shelves: Vec::new(),
                    bottom: 0,
                    drawn: self.frame,
                });
                self.pages.len() - 1
            }
            None => {
                let frame = self.frame;
                let stale = self.pages.iter().enumerate();
                let stale = stale.filter(|(_, held)| held.drawn < frame);
                let (page, _) = stale.min_by_key(|(_, held)| held.drawn)?;
                self.empty(page);
                page
            }
        };
        let held = &mut self.pages[page];
        let corner = [0, held.bottom];
        held.shelves.push(Shelf {
            y: held.bottom,
            height,
            x: width,
        });
        held.bottom += height;
        Some((page, corner))
    }

    /// Empties page `page`: its glyphs are unbaked.
    fn empty(&mut self, page: usize) {
        let held = &mut self.pages[page];
        held.shelves.clear();
        held.bottom = 0;
        for glyph in &mut self.glyphs {
            if let State::Baked(Some(placed)) = glyph.state
                && usize::from(placed.page) == page
            {
                glyph.state = State::Unbaked;
            }
        }
    }

    /// Writes `cell` at `corner` of page `page`, with a texel of zeros round it within the page.
    fn write(&mut self, textures: &mut Textures, page: usize, corner: [u32; 2], cell: &Cell) {
        let ([x, y], [w, h]) = (corner, cell.size);
        let [left, top] = [x.saturating_sub(GAP), y.saturating_sub(GAP)];
        let [right, bottom] = [(x + w + GAP).min(PAGE), (y + h + GAP).min(PAGE)];
        let across = (right - left) as usize;
        self.rows.clear();
        self.rows.resize(across * (bottom - top) as usize * 4, 0);
        // A cell's rows go bottom up, and a page's top down.
        let rows = cell.texels.chunks_exact(w as usize);
        for (row, texels) in (y..y + h).rev().zip(rows) {
            let start = ((row - top) as usize * across + (x - left) as usize) * 4;
            self.rows[start..][..w as usize * 4].copy_from_slice(texels.as_flattened());
        }
        let size = [right - left, bottom - top];
        textures.write(self.textures[page], [left, top], size, &self.rows);
    }
}
