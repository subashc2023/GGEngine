//! A grid's cells, and what the step keeps beside them: which chunks are awake, and which cells
//! are solid.

use std::fmt::Write as _;

use crate::Entity;
use crate::codes;
use crate::reflect::{Digest, Error, Reflect, Result, Type, Types, Value, wrong_kind};

use super::CHUNK;

/// The most cells a grid holds: 4,096 by 4,096.
pub(crate) const MOST_CELLS: u64 = 1 << 24;

/// What `cells` cells measure in the world ([`World::measure`](crate::World::measure)): two bytes
/// each, and a bit for whether each is solid.
pub(crate) fn cells_bytes(cells: u64) -> u64 {
    cells.saturating_mul(2).saturating_add(cells.div_ceil(8))
}

/// A [`Sand`](super::Sand) grid's cells: each a material's index and a shade, row by row from the
/// top.
///
/// - **Text.** Scenes, snapshots and tools read it as a string: `"WxH:"` and runs of materials'
///   indices, row by row from the top left, each `index` or `index*count`, separated by commas.
///   `"4x2:0*5,2*3"` is a grid 4 wide and 2 tall whose last 3 cells are material 2. An empty
///   string is a grid of no cells, which the grid's size and shapes fill.
/// - **Shades.** Each cell's shade varies its material's color, and moves with it. Shades are
///   drawing's alone: the text, the world's hash and `==` read only materials, and cells read from
///   text take shades by their places.
/// - **Kept beside it.** Which chunks the next step looks at and which cells are solid. Neither is
///   the simulation's: a grid read from text wakes every chunk, which steps as the sleeping ones
///   would have, and finds its solid cells again.
#[derive(Debug, Default)]
pub struct SandCells {
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// Row by row from the top: the material's index in the low byte, the shade in the high.
    pub(crate) cells: Vec<u16>,
    /// By chunk, row by row: the cells the next step looks at. Empty wakes every chunk.
    pub(crate) awake: Vec<Rect>,
    /// By chunk, row by row: a word per row of the chunk's cells, a bit per solid cell from the
    /// least. Empty while unknown.
    pub(crate) solid: Vec<u64>,
    /// The materials whose cells `solid` counts as solid, a bit each by index.
    pub(crate) solid_of: [u64; 4],
    /// The digest of the materials the awake chunks were found by. Another wakes every chunk.
    pub(crate) materials_seen: u64,
}

/// Copies into the memory it holds, as a world's copies do.
impl Clone for SandCells {
    fn clone(&self) -> Self {
        let mut copy = Self::default();
        copy.clone_from(self);
        copy
    }

    fn clone_from(&mut self, source: &Self) {
        let Self {
            width,
            height,
            cells,
            awake,
            solid,
            solid_of,
            materials_seen,
        } = source;
        (self.width, self.height) = (*width, *height);
        self.cells.clone_from(cells);
        self.awake.clone_from(awake);
        self.solid.clone_from(solid);
        self.solid_of = *solid_of;
        self.materials_seen = *materials_seen;
    }
}

/// Equal when their sizes and materials are: shades and what's kept beside them don't count.
impl PartialEq for SandCells {
    fn eq(&self, other: &Self) -> bool {
        self.width == other.width
            && self.height == other.height
            && self.cells.len() == other.cells.len()
            && (self.cells.iter().zip(&other.cells)).all(|(a, b)| (a ^ b) & 0xff == 0)
    }
}

/// A rectangle of cells, from its least corner up to its most: `x1` and `y1` are past it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rect {
    pub(crate) x0: u32,
    pub(crate) y0: u32,
    pub(crate) x1: u32,
    pub(crate) y1: u32,
}

impl Rect {
    /// No cells.
    pub(crate) const EMPTY: Self = Self {
        x0: u32::MAX,
        y0: u32::MAX,
        x1: 0,
        y1: 0,
    };

    /// The smallest rectangle holding both.
    pub(crate) fn add(&mut self, other: Self) {
        self.x0 = self.x0.min(other.x0);
        self.y0 = self.y0.min(other.y0);
        self.x1 = self.x1.max(other.x1);
        self.y1 = self.y1.max(other.y1);
    }

    pub(crate) fn has_row(self, y: u32) -> bool {
        self.y0 <= y && y < self.y1
    }
}

impl SandCells {
    /// A grid of `width` by `height` cells of air.
    pub(crate) fn air(width: u32, height: u32) -> Self {
        let mut cells = Self {
            width,
            height,
            cells: vec![0; width as usize * height as usize],
            ..Self::default()
        };
        cells.shade_by_place();
        cells
    }

    /// Cells across.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Cells down.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Whether it has no cells.
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    /// The index of the material at `x` of row `y` from the top, if the grid reaches it.
    pub fn material(&self, x: u32, y: u32) -> Option<u8> {
        (x < self.width && y < self.height)
            .then(|| self.cells[y as usize * self.width as usize + x as usize] as u8)
    }

    /// Chunks across and down.
    pub(crate) fn chunks(&self) -> [u32; 2] {
        [self.width.div_ceil(CHUNK), self.height.div_ceil(CHUNK)]
    }

    /// Gives each cell the shade its place picks, as cells read from text take.
    fn shade_by_place(&mut self) {
        for (i, cell) in (0u64..).zip(&mut self.cells) {
            *cell = (*cell & 0xff) | shade_of(super::mix(i ^ 0x5a5d_c311_5a4d_0001)) << 8;
        }
    }

    /// The grid `width` by `height`, keeping the cells both hold at their places and filling the
    /// rest with air.
    pub(crate) fn resize(&mut self, width: u32, height: u32) {
        let mut resized = Self::air(width, height);
        let (across, down) = (width.min(self.width), height.min(self.height));
        for y in 0..down as usize {
            let from = &self.cells[y * self.width as usize..][..across as usize];
            resized.cells[y * width as usize..][..across as usize].copy_from_slice(from);
        }
        *self = resized;
    }

    /// Its text: the size and runs of materials.
    #[doc(hidden)]
    pub fn text(&self) -> String {
        let mut text = String::new();
        if self.cells.is_empty() {
            return text;
        }
        write!(text, "{}x{}:", self.width, self.height).expect("a string takes any text");
        let mut runs = self.cells.chunk_by(|a, b| (a ^ b) & 0xff == 0).peekable();
        while let Some(run) = runs.next() {
            let material = run[0] & 0xff;
            match run.len() {
                1 => write!(text, "{material}"),
                count => write!(text, "{material}*{count}"),
            }
            .expect("a string takes any text");
            if runs.peek().is_some() {
                text.push(',');
            }
        }
        text
    }

    /// The cells `text` holds, as [`text`](Self::text) writes them.
    ///
    /// Fails with `sand.bad_cells` for text that isn't a size and runs, or whose runs don't fill
    /// the size, or a size past 4,096 by 4,096 cells.
    pub(crate) fn from_text(text: &str) -> Result<Self> {
        let bad = |why: String| Error::new(codes::SAND_BAD_CELLS, why);
        let text = text.trim();
        if text.is_empty() {
            return Ok(Self::default());
        }
        let Some((size, runs)) = text.split_once(':') else {
            return Err(bad(format!(
                "cells start with their size, as `64x32:`, but are {:?}",
                text.get(..24).unwrap_or(text)
            )));
        };
        let Some((width, height)) = grid_size(size) else {
            return Err(bad(
                "a grid's size is its width and height, as `64x32`, each at most 4096".to_owned(),
            ));
        };
        let total = width as usize * height as usize;
        let mut cells = Vec::with_capacity(total);
        for run in runs.split(',') {
            let run = run.trim();
            if run.is_empty() {
                continue;
            }
            let (material, count) = run.split_once('*').unwrap_or((run, "1"));
            let (Ok(material), Ok(count)) =
                (material.trim().parse::<u8>(), count.trim().parse::<usize>())
            else {
                return Err(bad(format!(
                    "a run of cells is a material's index from 0 to 255 and a count, as `3*40`, \
                     not {run:?}"
                )));
            };
            if cells.len().saturating_add(count) > total {
                return Err(bad(format!(
                    "a {width}x{height} grid's runs fill {total} cells, but these pass {total}"
                )));
            }
            cells.resize(cells.len() + count, u16::from(material));
        }
        if cells.len() != total {
            return Err(bad(format!(
                "a {width}x{height} grid's runs fill {total} cells, but these fill {}",
                cells.len()
            )));
        }
        let mut read = Self {
            width,
            height,
            cells,
            ..Self::default()
        };
        read.shade_by_place();
        Ok(read)
    }

    /// What cells read from `text` would measure in the world, as [`Reflect::digest`] counts
    /// them, read from the size the text starts with. So a script's short text counts the grid it
    /// makes before it's made. Text that isn't cells counts as none, since it makes none.
    #[doc(hidden)]
    pub fn text_bytes(text: &[u8]) -> u64 {
        // The size is what comes before the first `:`, as `from_text` splits the text.
        let size = text.iter().position(|&byte| byte == b':').and_then(|end| {
            let size = std::str::from_utf8(&text[..end]).ok()?;
            grid_size(size.trim_start())
        });
        let cells = size.map_or(0, |(width, height)| u64::from(width) * u64::from(height));
        16 + cells_bytes(cells)
    }
}

/// The width and height `size`, the text before a grid's `:`, gives: each at most 4,096.
fn grid_size(size: &str) -> Option<(u32, u32)> {
    let (width, height) = size.split_once('x')?;
    let width = width.trim().parse::<u32>().ok()?;
    let height = height.trim().parse::<u32>().ok()?;
    let fits = width <= 4096 && height <= 4096;
    (fits && u64::from(width) * u64::from(height) <= MOST_CELLS).then_some((width, height))
}

/// A shade from a roll's top byte.
pub(crate) fn shade_of(roll: u64) -> u16 {
    (roll >> 56) as u16
}

/// Read and written as text, which scenes keep compact by runs.
impl Reflect for SandCells {
    fn describe(_: &mut Types) -> Result<Type> {
        Ok(Type::String)
    }

    fn to_value(&self) -> Value {
        Value::String(self.text())
    }

    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::String(text) => Self::from_text(text),
            other => Err(wrong_kind("String", other)),
        }
    }

    fn with_value(&self, value: &Value) -> Result<Self> {
        Self::from_value(value)
    }

    fn set_value(&mut self, value: &Value) -> Result<()> {
        *self = self.with_value(value)?;
        Ok(())
    }

    fn part(&self, _: u32) -> Option<&dyn Reflect> {
        None
    }

    fn part_mut(&mut self, _: u32) -> Option<&mut dyn Reflect> {
        None
    }

    /// Text reads as the grid its size makes (`SandCells::text_bytes`).
    fn text_measure(&self) -> Option<fn(&[u8]) -> u64> {
        Some(Self::text_bytes)
    }

    /// The size, then the materials eight to a word: what the text holds. A measure counts the
    /// cells as the grid holds them, two bytes and a bit each, without reading them.
    fn digest(&self, to: &mut Digest<'_>) {
        if to.measuring() {
            to.count(16 + cells_bytes(self.cells.len() as u64));
            return;
        }
        to.word(u64::from(self.width));
        to.word(u64::from(self.height));
        let (words, rest) = self.cells.as_chunks::<8>();
        for word in words {
            to.word(u64::from_le_bytes(word.map(|cell| cell as u8)));
        }
        for &cell in rest {
            to.word(u64::from(cell & 0xff));
        }
    }

    fn entities_mut(&mut self, _: &mut dyn FnMut(&mut Entity)) {}

    fn placeholder() -> Result<Self> {
        Ok(Self::default())
    }

    fn clone_reflected(&self) -> Result<Self> {
        Ok(self.clone())
    }

    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
        self.clone_from(crate::reflect::downcast_ref::<Self>(source)?);
        Ok(())
    }

    fn set_str(&mut self, text: &str) -> Result<usize> {
        *self = Self::from_text(text)?;
        Ok(self.cells.len() * size_of::<u16>())
    }
}
