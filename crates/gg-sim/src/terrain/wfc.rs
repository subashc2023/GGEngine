//! Wave function collapse: rectangles of tiles made to look like an example, learned as text.
//!
//! It's Maxim Gumin's overlapping model. Every 3 by 3 window of the example is a pattern, counted
//! as often as it shows. A rectangle made is a grid of windows that overlap, each one pattern,
//! where every two overlapping agree. So every 3 by 3 window of the result shows in the example,
//! turned or mirrored if the example may be.
//!
//! - **Solving.** Each window starts as every pattern. The window with the fewest left takes one,
//!   picked by how often it shows; patterns that no longer agree with a neighbor's leave, and so
//!   on out. A window left with none is a contradiction: the solve starts over with the next
//!   seed, up to [`ATTEMPTS`] times.
//! - **Borders.** A rectangle's border may be held to one character, such as a site's character
//!   for the terrain round it, so what's made meets what's round it.
//! - **Determinism.** Integer counts, weights and hashes only: every platform makes the same
//!   rectangle from the same seed.

use std::collections::HashMap;

use crate::tile_gen::mix;

/// A pattern's side, in tiles.
const N: usize = 3;

/// Cells of a pattern.
const CELLS: usize = N * N;

/// Solves tried before a rectangle is given up on.
pub(crate) const ATTEMPTS: u64 = 8;

/// The most padded cells an example may hold: 256 by 256.
pub(crate) const MOST_EXAMPLE_CELLS: usize = 65_536;

/// The most patterns a model keeps: an index fits in a `u16`, and `beside` compares every pair
/// four times.
pub(crate) const MOST_PATTERNS: usize = 4_096;

/// The most `windows * patterns` a solve allocates: about 72 MiB at 9 bytes each.
pub(crate) const MOST_WAVE: usize = 8 << 20;

/// Left, down, right and up, a column and a row away: `d` and `(d + 2) % 4` are opposite.
const STEPS: [(isize, isize); 4] = [(-1, 0), (0, 1), (1, 0), (0, -1)];

/// The patterns of an example and which may lie beside which.
#[derive(Debug)]
pub(crate) struct Model {
    /// Each character of the example, by its index in patterns.
    palette: Vec<char>,
    /// Each pattern's cells, row by row, as indices of `palette`.
    patterns: Vec<[u8; CELLS]>,
    /// How often each pattern shows in the example.
    weights: Vec<u32>,
    /// For each step and pattern, the patterns that may lie that step from it.
    beside: [Vec<Vec<u16>>; 4],
}

impl Model {
    /// The model of `example`, its rows top first, mirrored and turned as well if `turns`. Rows
    /// shorter than the longest are filled out with `fill`.
    ///
    /// `None` for an example of fewer than 3 rows or columns, of more than [`MOST_EXAMPLE_CELLS`]
    /// padded cells, or of more than 256 characters or [`MOST_PATTERNS`] patterns.
    pub(crate) fn learn(example: &[String], turns: bool, fill: char) -> Option<Self> {
        let width = example.iter().map(|row| row.chars().count()).max()?;
        let height = example.len();
        let cells = width.checked_mul(height)?;
        if width < N || height < N || cells > MOST_EXAMPLE_CELLS {
            return None;
        }
        let mut palette: Vec<char> = Vec::new();
        let mut grid = Vec::with_capacity(cells);
        for row in example {
            let filled = row.chars().chain(std::iter::repeat(fill));
            for symbol in filled.take(width) {
                let index = match palette.iter().position(|&it| it == symbol) {
                    Some(index) => index,
                    None => {
                        palette.push(symbol);
                        palette.len() - 1
                    }
                };
                grid.push(u8::try_from(index).ok()?);
            }
        }
        let mut found: HashMap<[u8; CELLS], usize> = HashMap::new();
        let mut patterns = Vec::new();
        let mut weights = Vec::new();
        for y in 0..=height - N {
            for x in 0..=width - N {
                let mut window = [0; CELLS];
                for (cell, at) in window.iter_mut().enumerate() {
                    *at = grid[(y + cell / N) * width + x + cell % N];
                }
                let looks = if turns {
                    symmetries(window)
                } else {
                    [window; 8]
                };
                let count = if turns { 8 } else { 1 };
                for look in &looks[..count] {
                    let next = patterns.len();
                    let index = *found.entry(*look).or_insert_with(|| {
                        patterns.push(*look);
                        weights.push(0);
                        next
                    });
                    if patterns.len() > MOST_PATTERNS {
                        return None;
                    }
                    weights[index] += 1;
                }
            }
        }
        let beside = std::array::from_fn(|step| {
            let (dx, dy) = STEPS[step];
            (patterns.iter())
                .map(|a| {
                    (0u16..)
                        .zip(&patterns)
                        .filter(|(_, b)| agree(a, b, dx, dy))
                        .map(|(index, _)| index)
                        .collect()
                })
                .collect()
        });
        Some(Self {
            palette,
            patterns,
            weights,
            beside,
        })
    }

    /// The example's characters, by the indices [`solve`](Self::solve) gives.
    pub(crate) fn palette(&self) -> &[char] {
        &self.palette
    }

    /// How many patterns it learned.
    #[cfg(test)]
    pub(crate) fn patterns(&self) -> usize {
        self.patterns.len()
    }

    /// Whether `window`, 3 by 3 indices of the palette row by row, is one of its patterns.
    #[cfg(test)]
    pub(crate) fn learned(&self, window: &[u8; CELLS]) -> bool {
        self.patterns.contains(window)
    }

    /// A rectangle of `width` by `height` tiles, row by row, as indices of the
    /// [`palette`](Self::palette), made from `seed`, its border all `border` if given.
    ///
    /// `None` if it's smaller than 3 by 3, if its `windows * patterns` passes [`MOST_WAVE`], if
    /// `border` isn't in the example, or if [`ATTEMPTS`] solves all end in contradictions.
    pub(crate) fn solve(
        &self,
        [width, height]: [usize; 2],
        seed: u64,
        border: Option<char>,
    ) -> Option<Vec<u8>> {
        if width < N || height < N || self.patterns.is_empty() {
            return None;
        }
        let windows = (width - N + 1).checked_mul(height - N + 1)?;
        if windows
            .checked_mul(self.patterns.len())
            .is_none_or(|wave| wave > MOST_WAVE)
        {
            return None;
        }
        let border = match border {
            Some(symbol) => Some(self.palette.iter().position(|&it| it == symbol)? as u8),
            None => None,
        };
        let mut wave = Wave::new(self, [width - N + 1, height - N + 1]);
        (0..ATTEMPTS).find_map(|attempt| {
            wave.clear(self);
            let seed = mix(seed ^ mix(attempt));
            let solved = wave.hold_border(self, [width, height], border) && wave.run(self, seed);
            solved.then(|| wave.tiles(self, [width, height]))
        })
    }
}

/// Checks that `example` and a solve of `[across, down]` tiles stay within [`MOST_EXAMPLE_CELLS`],
/// [`MOST_PATTERNS`] and [`MOST_WAVE`], and returns the bytes a solve's wave allocates.
pub(crate) fn check_example(
    example: &[String],
    turns: bool,
    fill: char,
    [across, down]: [usize; 2],
) -> Result<u64, String> {
    let Some(width) = example.iter().map(|row| row.chars().count()).max() else {
        return Ok(0);
    };
    let height = example.len();
    if width < N || height < N {
        return Ok(0);
    }
    let Some(cells) = width
        .checked_mul(height)
        .filter(|&cells| cells <= MOST_EXAMPLE_CELLS)
    else {
        return Err(format!(
            "a site's example is {width} by {height} cells, past the most a load takes, \
             {MOST_EXAMPLE_CELLS}"
        ));
    };
    let mut palette: Vec<char> = Vec::new();
    let mut grid = Vec::with_capacity(cells);
    for row in example {
        let filled = row.chars().chain(std::iter::repeat(fill));
        for symbol in filled.take(width) {
            let index = match palette.iter().position(|&it| it == symbol) {
                Some(index) => index,
                None => {
                    palette.push(symbol);
                    palette.len() - 1
                }
            };
            let Ok(byte) = u8::try_from(index) else {
                return Ok(0);
            };
            grid.push(byte);
        }
    }
    let mut found: HashMap<[u8; CELLS], ()> = HashMap::new();
    for y in 0..=height - N {
        for x in 0..=width - N {
            let mut window = [0; CELLS];
            for (cell, at) in window.iter_mut().enumerate() {
                *at = grid[(y + cell / N) * width + x + cell % N];
            }
            let looks = if turns {
                symmetries(window)
            } else {
                [window; 8]
            };
            let count = if turns { 8 } else { 1 };
            for look in &looks[..count] {
                found.insert(*look, ());
                if found.len() > MOST_PATTERNS {
                    return Err(format!(
                        "a site's example has more than {MOST_PATTERNS} patterns, the most a load \
                         takes"
                    ));
                }
            }
        }
    }
    let windows = (across.saturating_sub(N - 1)).saturating_mul(down.saturating_sub(N - 1));
    let states = windows.saturating_mul(found.len());
    if states > MOST_WAVE {
        return Err(format!(
            "a site of {across} by {down} tiles with {} patterns takes {states} wave states, past \
             the most a load takes, {MOST_WAVE}",
            found.len()
        ));
    }
    let patterns = found.len() as u64;
    let model_bytes = patterns * patterns * 8 + patterns * 109;
    let wave_bytes = (states as u64) * 17 + (windows as u64) * 8;
    Ok(model_bytes + wave_bytes)
}

/// Whether pattern `b`, `dx` columns and `dy` rows from `a`, agrees with it where they overlap.
fn agree(a: &[u8; CELLS], b: &[u8; CELLS], dx: isize, dy: isize) -> bool {
    let n = N as isize;
    for y in dy.max(0)..(n + dy).min(n) {
        for x in dx.max(0)..(n + dx).min(n) {
            let in_a = (y * n + x) as usize;
            let in_b = ((y - dy) * n + x - dx) as usize;
            if a[in_a] != b[in_b] {
                return false;
            }
        }
    }
    true
}

/// `window` turned a quarter at a time, then mirrored and turned: eight looks, some alike.
fn symmetries(window: [u8; CELLS]) -> [[u8; CELLS]; 8] {
    // A quarter turn clockwise: column `x` of row `y` was column `y` of row `N - 1 - x`.
    let turn = |w: [u8; CELLS]| std::array::from_fn(|cell| w[(N - 1 - cell % N) * N + cell / N]);
    let mirror = |w: [u8; CELLS]| std::array::from_fn(|cell| w[(cell / N) * N + N - 1 - cell % N]);
    let mut looks = [window; 8];
    for at in 1..4 {
        looks[at] = turn(looks[at - 1]);
    }
    looks[4] = mirror(window);
    for at in 5..8 {
        looks[at] = turn(looks[at - 1]);
    }
    looks
}

/// A solve's state: what each window may still be.
struct Wave {
    /// Windows across and down.
    size: [usize; 2],
    /// Whether each window may still be each pattern, window by window.
    open: Vec<bool>,
    /// How many patterns each window may still be.
    left: Vec<u32>,
    /// For each window, pattern and step, how many patterns the window that step away may be
    /// that let this one lie here: at 0, it can't.
    support: Vec<u16>,
    /// Windows and patterns ruled out whose neighbors haven't heard.
    banned: Vec<(u32, u16)>,
}

impl Wave {
    fn new(model: &Model, size: [usize; 2]) -> Self {
        let windows = size[0] * size[1];
        let patterns = model.patterns.len();
        Self {
            size,
            open: vec![true; windows * patterns],
            left: vec![patterns as u32; windows],
            support: vec![0; windows * patterns * 4],
            banned: Vec::new(),
        }
    }

    /// Opens every window to every pattern.
    fn clear(&mut self, model: &Model) {
        let patterns = model.patterns.len();
        self.open.fill(true);
        self.left.fill(patterns as u32);
        self.banned.clear();
        for window in 0..self.left.len() {
            for pattern in 0..patterns {
                for step in 0..4 {
                    // A pattern here is supported by those that may lie the opposite step away.
                    let count = model.beside[(step + 2) % 4][pattern].len();
                    self.support[(window * patterns + pattern) * 4 + step] = count as u16;
                }
            }
        }
    }

    /// Rules out pattern `pattern` of `window`. Says whether the window may still be something.
    fn ban(&mut self, model: &Model, window: usize, pattern: usize) -> bool {
        let patterns = model.patterns.len();
        let at = window * patterns + pattern;
        if self.open[at] {
            self.open[at] = false;
            self.support[at * 4..at * 4 + 4].fill(0);
            self.left[window] -= 1;
            self.banned.push((window as u32, pattern as u16));
        }
        self.left[window] > 0
    }

    /// Rules out every pattern that would put another character than `border` on the border of
    /// a rectangle of `size` tiles. Says whether a solve is still possible.
    fn hold_border(&mut self, model: &Model, size: [usize; 2], border: Option<u8>) -> bool {
        let Some(border) = border else {
            return true;
        };
        let [across, down] = self.size;
        for wy in 0..down {
            for wx in 0..across {
                let window = wy * across + wx;
                for (pattern, cells) in model.patterns.iter().enumerate() {
                    let off = cells.iter().enumerate().any(|(cell, &symbol)| {
                        let [x, y] = [wx + cell % N, wy + cell / N];
                        let edge = x == 0 || y == 0 || x == size[0] - 1 || y == size[1] - 1;
                        edge && symbol != border
                    });
                    if off && !self.ban(model, window, pattern) {
                        return false;
                    }
                }
            }
        }
        self.propagate(model)
    }

    /// Tells the neighbors of each pattern ruled out, and theirs in turn. Says whether every
    /// window may still be something.
    fn propagate(&mut self, model: &Model) -> bool {
        let patterns = model.patterns.len();
        let [across, down] = self.size;
        while let Some((window, pattern)) = self.banned.pop() {
            let (x, y) = (window as usize % across, window as usize / across);
            for (step, &(dx, dy)) in STEPS.iter().enumerate() {
                let (nx, ny) = (x as isize + dx, y as isize + dy);
                if nx < 0 || ny < 0 || nx as usize >= across || ny as usize >= down {
                    continue;
                }
                let neighbor = ny as usize * across + nx as usize;
                for &other in &model.beside[step][usize::from(pattern)] {
                    let other = usize::from(other);
                    let at = (neighbor * patterns + other) * 4 + step;
                    if self.support[at] == 0 {
                        continue;
                    }
                    self.support[at] -= 1;
                    if self.support[at] == 0 && !self.ban(model, neighbor, other) {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// Collapses window after window from `seed` until each is one pattern. Says whether it got
    /// there without a contradiction.
    fn run(&mut self, model: &Model, seed: u64) -> bool {
        let patterns = model.patterns.len();
        for step in 0u64.. {
            // The undecided window with the fewest patterns left, ties broken by a hash.
            let pick = (0..self.left.len())
                .filter(|&window| self.left[window] > 1)
                .min_by_key(|&window| (self.left[window], mix(seed ^ window as u64)));
            let Some(window) = pick else {
                return true;
            };
            let open = &self.open[window * patterns..(window + 1) * patterns];
            let total: u64 = (open.iter().zip(&model.weights))
                .filter(|&(&open, _)| open)
                .map(|(_, &weight)| u64::from(weight))
                .sum();
            let mut roll = mix(seed ^ mix(step)) % total.max(1);
            let mut chosen = 0;
            for (pattern, (&open, &weight)) in open.iter().zip(&model.weights).enumerate() {
                if !open {
                    continue;
                }
                if roll < u64::from(weight) {
                    chosen = pattern;
                    break;
                }
                roll -= u64::from(weight);
            }
            for pattern in 0..patterns {
                if pattern != chosen && self.open[window * patterns + pattern] {
                    self.ban(model, window, pattern);
                }
            }
            if !self.propagate(model) {
                return false;
            }
        }
        unreachable!("a solve ends once every window is decided")
    }

    /// The rectangle of `size` tiles the solved windows make, row by row.
    fn tiles(&self, model: &Model, [width, height]: [usize; 2]) -> Vec<u8> {
        let patterns = model.patterns.len();
        let [across, down] = self.size;
        let mut out = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                let (wx, wy) = (x.min(across - 1), y.min(down - 1));
                let window = wy * across + wx;
                let open = &self.open[window * patterns..(window + 1) * patterns];
                let pattern = open.iter().position(|&open| open).unwrap_or(0);
                out.push(model.patterns[pattern][(y - wy) * N + x - wx]);
            }
        }
        out
    }
}
