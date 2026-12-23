//! Pixel art's rules, checked: what an artist would send back, with the pixels it's about.
//!
//! | Code | The rule it breaks |
//! |---|---|
//! | `px.stray` | A pixel belongs to a cluster of its color, unless it's an accent, softens a step or rounds a corner |
//! | `px.noise` | Shapes are read from clusters, so few pixels stand in ones or twos |
//! | `px.jagged` | A slope's steps lengthen or shorten evenly. A corner cut between straight sides is fine |
//! | `px.corners` | An outline fills the corners of all its steps or of none, and a line inside cuts its corners as the outline does |
//! | `px.pillow` | Shade follows a light, not the distance from the edge |
//! | `px.banding` | Neighboring shades don't end at the same pixels, which draws the grid |
//! | `px.ramp` | A ramp goes from dark to light in steps that show, and shifts its hue |
//! | `px.near` | Two colors that touch differ enough to tell apart |
//! | `px.colors` | A frame has few colors |
//! | `px.unused` | A color is used, and a clip's frames are all in it |
//! | `px.flicker` | A still pixel doesn't change for one frame and back |
//! | `px.volume` | A shape keeps its size as it moves and squashes |
//!
//! They're thresholds on measures, so each finding is for the artist to judge. The outline is every
//! ramp's darkest shade: a darker corner beside it softens a step, and it makes no pillow.

use gg_diag::Code;

use crate::codes;
use crate::draw::lined;
use crate::pixel::{Picture, oklab};
use crate::view::{Finding, found};

/// The colors past which a frame has too many.
const MOST_COLORS: usize = 32;
/// The least two colors that touch differ, in OKLab, to be told apart.
const APART: f32 = 0.02;
/// The least a ramp's step lightens.
const STEP: f32 = 0.04;
/// The least a ramp's ends differ in hue, in radians: 8°.
const SHIFT: f32 = 0.14;
/// The chroma under which a color is grey, whose hue doesn't show.
const GREY: f32 = 0.03;
/// The share of a frame's pixels in clusters of one or two that reads as noise.
const NOISE: f32 = 0.12;
/// The fewest such pixels that do: a tiny sprite is mostly eyes, hands and corners.
const SCATTERED: usize = 60;
/// How closely lightness follows the distance from the edge to be a pillow's, as a correlation.
const PILLOW: f32 = 0.55;
/// How far a lit shape's light stands from its shade, in the square root of its area.
const LIT: f32 = 0.12;
/// How much of a shape's area one frame's step may add or take.
const SWELL: f32 = 0.25;
/// How many pixels in from an edge another color begins, if the edge is an outline: past a thick
/// line's 2, and its steps.
const OUTLINE: i64 = 5;
/// The most places a finding names.
const NAMED: usize = 6;

/// A frame: a color a pixel, 0 clear and `n` the set's color `n - 1`.
pub(crate) struct Cell {
    pub name: String,
    pub size: [u32; 2],
    pub keys: Vec<u8>,
    /// Where each pixel is in its source, if it has one, such as a part's row and column.
    pub from: Vec<Option<String>>,
}

/// What's checked together: frames of one palette, and the clips that play them.
pub(crate) struct Set {
    pub name: String,
    /// Each color's name and sRGB.
    pub colors: Vec<(String, [u8; 3])>,
    /// Shades of one material, dark to light, as pixels hold them.
    pub ramps: Vec<Vec<u8>>,
    /// Colors that may stand as single pixels.
    pub accents: Vec<u8>,
    /// Colors of a kit that others use too, so this one needn't.
    pub shared: Vec<u8>,
    /// The outline's colors, darker than every ramp's shades.
    pub line: Vec<u8>,
    pub cells: Vec<Cell>,
    /// Each clip's name, its cells in order, and whether it loops.
    pub clips: Vec<(String, Vec<usize>, bool)>,
    /// Whether it's a drawing, whose palette and accents its artist can change.
    pub drawn: bool,
    /// How many pixels wide its outline is, 0 without one.
    pub wide: u32,
    /// Whether the cells are tiles, whose shapes go on past their sides.
    pub tiles: bool,
}

type At = [i64; 2];

impl Cell {
    fn get(&self, [x, y]: At) -> u8 {
        let [wide, tall] = self.size.map(i64::from);
        match (0..wide).contains(&x) && (0..tall).contains(&y) {
            true => self.keys[(y * wide + x) as usize],
            false => 0,
        }
    }

    /// Its opaque pixels.
    fn places(&self) -> impl Iterator<Item = At> + '_ {
        let [wide, tall] = self.size.map(i64::from);
        (0..tall)
            .flat_map(move |y| (0..wide).map(move |x| [x, y]))
            .filter(|&at| self.get(at) != 0)
    }

    /// The first of `places`, as an artist finds them.
    fn told(&self, places: &[At]) -> String {
        let named = places.iter().take(NAMED).map(|&[x, y]| {
            let from = &self.from[(y * i64::from(self.size[0]) + x) as usize];
            from.clone().unwrap_or_else(|| format!("({x}, {y})"))
        });
        let mut named: Vec<String> = named.collect();
        if places.len() > NAMED {
            named.push(format!("{} more", places.len() - NAMED));
        }
        named.join("; ")
    }
}

const BESIDE: [At; 4] = [[0, -1], [1, 0], [0, 1], [-1, 0]];

fn plus([x, y]: At, [across, down]: At) -> At {
    [x + across, y + down]
}

/// The 8 places round `at`.
fn around(at: At) -> impl Iterator<Item = At> {
    (-1..=1)
        .flat_map(|down| (-1..=1).map(move |across| [across, down]))
        .filter(|&step| step != [0, 0])
        .map(move |step| plus(at, step))
}

/// What breaks the rules in `set`. The same fault in several frames is told once.
pub(crate) fn check(set: &Set) -> Vec<Finding> {
    let labs: Vec<[f32; 3]> = set.colors.iter().map(|&(_, color)| oklab(color)).collect();
    let mut findings = Vec::new();
    palette(set, &labs, &mut findings);
    let mut told: Vec<(Code, String, Vec<String>)> = Vec::new();
    for cell in &set.cells {
        for (code, message) in frame(set, cell, &labs) {
            match (told.iter_mut()).find(|(of, said, _)| *of == code && *said == message) {
                Some((.., cells)) => cells.push(cell.name.clone()),
                None => told.push((code, message, vec![cell.name.clone()])),
            }
        }
    }
    findings.extend(told.into_iter().map(|(code, message, mut cells)| {
        let mut finding = found(code, format!("{}: {}", set.name, cells.remove(0)), message);
        finding.also = cells;
        finding
    }));
    for (clip, cells, loops) in &set.clips {
        moves(set, clip, cells, *loops, &mut findings);
    }
    findings
}

/// The set of a finished picture's cells: its colors are its palette, and nothing says its ramps.
///
/// `None` past 255 colors, which no palette has.
pub(crate) fn of_picture(
    name: &str,
    picture: &Picture,
    cells: Vec<(String, [u32; 4])>,
) -> Option<Set> {
    let mut colors: Vec<[u8; 3]> = Vec::new();
    let mut keys = Vec::with_capacity(picture.pixels.len() / 4);
    for &[r, g, b, a] in picture.pixels.as_chunks::<4>().0 {
        if a < 128 {
            keys.push(0);
            continue;
        }
        let at = colors.iter().position(|&held| held == [r, g, b]);
        let at = at.unwrap_or_else(|| {
            colors.push([r, g, b]);
            colors.len() - 1
        });
        keys.push(u8::try_from(at + 1).ok()?);
    }
    let cells = cells.into_iter().map(|(name, [left, top, wide, tall])| {
        let rows = (top..top + tall).flat_map(|y| {
            let start = (y * picture.size[0] + left) as usize;
            keys[start..start + wide as usize].iter().copied()
        });
        Cell {
            name,
            size: [wide, tall],
            keys: rows.collect(),
            from: vec![None; (wide * tall) as usize],
        }
    });
    Some(Set {
        name: name.to_owned(),
        cells: cells.collect(),
        colors: (colors.into_iter())
            .map(|color| (gg_api::Hex(color).to_string(), color))
            .collect(),
        ramps: Vec::new(),
        accents: Vec::new(),
        shared: Vec::new(),
        line: Vec::new(),
        clips: Vec::new(),
        drawn: false,
        wide: 0,
        tiles: false,
    })
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    let square: f32 = a.iter().zip(b).map(|(a, b)| (a - b) * (a - b)).sum();
    square.sqrt()
}

/// What's wrong with the colors themselves.
fn palette(set: &Set, labs: &[[f32; 3]], findings: &mut Vec<Finding>) {
    let mut tell = |code, message| findings.push(found(code, set.name.clone(), message));
    let name = |key: u8| {
        let (name, color) = &set.colors[usize::from(key) - 1];
        match set.drawn {
            true => format!("'{name}' {}", gg_api::Hex(*color)),
            false => name.clone(),
        }
    };
    let keys = 1..=set.colors.len() as u8;
    // Two that never touch, such as skin and sand, may be close: no border is lost.
    let count = set.colors.len() + 1;
    let mut touch = vec![false; count * count];
    for cell in &set.cells {
        for at in cell.places() {
            for step in BESIDE {
                let [a, b] = [at, plus(at, step)].map(|at| usize::from(cell.get(at)));
                touch[a * count + b] = true;
            }
        }
    }
    let near: Vec<String> = (keys.clone())
        .flat_map(|a| (a + 1..=set.colors.len() as u8).map(move |b| (a, b)))
        .filter(|&(a, b)| distance(labs[usize::from(a) - 1], labs[usize::from(b) - 1]) < APART)
        .filter(|&(a, b)| touch[usize::from(a) * count + usize::from(b)])
        .map(|(a, b)| format!("{} and {}", name(a), name(b)))
        .collect();
    if !near.is_empty() {
        let more = near.len().saturating_sub(NAMED);
        let mut message = format!(
            "colors that touch are too close to tell apart: {}",
            near[..near.len().min(NAMED)].join("; ")
        );
        if more > 0 {
            message += &format!("; {more} more pairs");
        }
        tell(codes::PX_NEAR, message);
    }
    let used = |key: &u8| set.cells.iter().any(|cell| cell.keys.contains(key));
    if set.drawn {
        let unused: Vec<String> = keys
            .filter(|key| !used(key) && !set.shared.contains(key))
            .map(name)
            .collect();
        if !unused.is_empty() {
            tell(
                codes::PX_UNUSED,
                format!("no frame uses {}", unused.join(", ")),
            );
        }
    }
    for ramp in set.ramps.iter().filter(|ramp| ramp.iter().any(used)) {
        let names: String = (ramp.iter())
            .map(|key| set.colors[usize::from(*key) - 1].0.as_str())
            .collect();
        let of = |key: u8| labs[usize::from(key) - 1];
        let flat = ramp
            .windows(2)
            .find(|pair| of(pair[1])[0] - of(pair[0])[0] < STEP);
        if let Some(pair) = flat {
            tell(
                codes::PX_RAMP,
                format!(
                    "ramp \"{names}\" doesn't lighten enough from {} to {}: list it from dark to \
                     light, each step at least {STEP} lighter in OKLab, not {:.3}",
                    name(pair[0]),
                    name(pair[1]),
                    of(pair[1])[0] - of(pair[0])[0]
                ),
            );
            continue;
        }
        let (Some(&dark), Some(&light)) = (ramp.first(), ramp.last()) else {
            continue;
        };
        let hue = |[_, a, b]: [f32; 3]| (libm::hypotf(a, b), libm::atan2f(b, a));
        let ((dark, from), (light, to)) = (hue(of(dark)), hue(of(light)));
        let turn = (from - to).abs();
        let turn = turn.min(std::f32::consts::TAU - turn);
        if ramp.len() > 2 && dark.min(light) > GREY && turn < SHIFT {
            tell(
                codes::PX_RAMP,
                format!(
                    "ramp \"{names}\" keeps one hue from dark to light, which looks dull: turn \
                     its shades toward blue or purple and its lights toward yellow"
                ),
            );
        }
    }
}

/// What's wrong in one frame.
fn frame(set: &Set, cell: &Cell, labs: &[[f32; 3]]) -> Vec<(Code, String)> {
    let mut told = Vec::new();
    let places: Vec<At> = cell.places().collect();
    let mut used: Vec<u8> = places.iter().map(|&at| cell.get(at)).collect();
    used.sort_unstable();
    used.dedup();
    if used.len() > MOST_COLORS {
        told.push((
            codes::PX_COLORS,
            format!(
                "{} colors, where {MOST_COLORS} are many: share ramps between materials",
                used.len()
            ),
        ));
    }
    let accent = |at: &At| set.accents.contains(&cell.get(*at));
    // A shade between those at its sides softens a step, as an artist does by hand. The outline is
    // every ramp's darkest, so a darker corner beside it does too.
    let softens = |at: At| {
        set.ramps.iter().any(|ramp| {
            let rank = |at: At| match set.line.contains(&cell.get(at)) {
                true => Some(0),
                false => ramp
                    .iter()
                    .position(|&key| key == cell.get(at))
                    .map(|at| at + 1),
            };
            let beside = || BESIDE.iter().filter_map(|&step| rank(plus(at, step)));
            rank(at).is_some_and(|of| beside().any(|it| it < of) && beside().any(|it| it > of))
        })
    };
    // The next darker shade at a light block's corner rounds it, whatever lies past the corner.
    let rounds = |at: At| {
        set.ramps.iter().any(|ramp| {
            let rank = |at: At| ramp.iter().position(|&key| key == cell.get(at));
            let Some(of) = rank(at) else { return false };
            let lit = |step: At| rank(plus(at, step)) == Some(of + 1);
            lit([-1, 0]) != lit([1, 0]) && lit([0, -1]) != lit([0, 1])
        })
    };
    let meant = |at: At| accent(&at) || softens(at) || rounds(at);
    let strays: Vec<At> = (places.iter().copied())
        .filter(|&at| !meant(at))
        .filter(|&at| !around(at).any(|near| cell.get(near) == cell.get(at)))
        .collect();
    if !strays.is_empty() {
        let or = match set.drawn {
            true => ", or name the color in `accents` if it's meant",
            false => "",
        };
        told.push((
            codes::PX_STRAY,
            format!(
                "single pixels of their own color: {}. Join them to a cluster{or}",
                cell.told(&strays)
            ),
        ));
    }
    let small = small_clusters(cell);
    let small = places.iter().filter(|&&at| !meant(at) && small(at)).count();
    let share = small as f32 / places.len().max(1) as f32;
    if share > NOISE && small >= SCATTERED {
        told.push((
            codes::PX_NOISE,
            format!(
                "{:.0}% of its pixels stand in ones and twos, which reads as noise: draw larger \
                 clusters of each shade",
                share * 100.0
            ),
        ));
    }
    let (jagged, filled, open) = outline(cell, set.tiles);
    if !jagged.is_empty() {
        told.push((
            codes::PX_JAGGED,
            format!(
                "its edge steps unevenly at {}: let the steps of a curve lengthen or shorten one \
                 way, as 1, 1, 2, 3, 5 do",
                cell.told(&jagged)
            ),
        ));
    }
    // A drawing that names no outline has a shaded edge there. A PNG can't say which it is.
    let ringed = !set.drawn || !set.line.is_empty();
    let (few, many) = (filled.len().min(open.len()), filled.len() + open.len());
    if ringed && few >= 3 && few * 4 >= many {
        let (odd, how) = match filled.len() < open.len() {
            true => (&filled, "filled"),
            false => (&open, "open"),
        };
        told.push((
            codes::PX_CORNERS,
            format!(
                "its outline fills the corners of some steps and not of others: {how} at {}",
                cell.told(odd)
            ),
        ));
    }
    let deep = deep_corners(cell, &set.line, i64::from(set.wide));
    if !deep.is_empty() {
        told.push((
            codes::PX_CORNERS,
            format!(
                "a line inside it cuts its corners deeper than the outline does, at {}: give what \
                 it rings `lined: true`, which draws it",
                cell.told(&deep)
            ),
        ));
    }
    let ramps: Vec<Vec<u8>> = match set.ramps.is_empty() {
        true => vec![used],
        false => set.ramps.clone(),
    };
    for ramp in &ramps {
        if !set.tiles && pillowed(cell, ramp, &set.line, labs, set.ramps.is_empty()) {
            let names: Vec<&str> = (ramp.iter())
                .map(|key| set.colors[usize::from(*key) - 1].0.as_str())
                .collect();
            let of = match set.ramps.is_empty() {
                true => "it".to_owned(),
                false => format!("ramp \"{}\"", names.concat()),
            };
            told.push((
                codes::PX_PILLOW,
                format!(
                    "{of} darkens toward every edge, like a pillow: put its lights on the side \
                     the light comes from, and its shades on the other"
                ),
            ));
        }
    }
    let bands: Vec<At> = set
        .ramps
        .iter()
        .flat_map(|ramp| banded(cell, ramp))
        .collect();
    if bands.len() >= 2 {
        told.push((
            codes::PX_BANDING,
            format!(
                "shades of one ramp lie in strips that end at the same pixels: {}. Make one \
                 longer or shorter than the next",
                cell.told(&bands)
            ),
        ));
    }
    told
}

/// Whether a pixel is in a cluster of one or two of its color. Pixels that touch at a corner are of
/// one cluster, as a thin line's are.
fn small_clusters(cell: &Cell) -> impl Fn(At) -> bool + '_ {
    move |at| {
        let key = cell.get(at);
        let alike = |of: At| {
            around(of)
                .filter(|&near| cell.get(near) == key)
                .collect::<Vec<_>>()
        };
        match alike(at)[..] {
            [] => true,
            [other] => alike(other).len() == 1,
            _ => false,
        }
    }
}

/// Where a line drawn by hand inside a shape, in the outline's colors `line` and as `wide`, leaves
/// out more of a corner than the outline does: only its far pixel.
///
/// Only between straight sides, as a door's: flames and leaves step as they like. A line 1 wide has
/// no more to leave out.
fn deep_corners(cell: &Cell, line: &[u8], wide: i64) -> Vec<At> {
    let lines = |at: At| line.contains(&cell.get(at));
    let colored = |at: At| cell.get(at) != 0 && !lines(at);
    let mut deep = Vec::new();
    if wide < 2 {
        return deep;
    }
    for at in cell.places().filter(|&at| colored(at)) {
        for [across, down] in [[-1, -1], [1, -1], [-1, 1], [1, 1]] {
            // `x` and `y` pixels past the corner it may be.
            let past = |x: i64, y: i64| plus(at, [across * x, down * y]);
            let straight = (0..4).all(|back| {
                colored(past(-back, 0))
                    && colored(past(0, -back))
                    && (1..=wide).all(|out| lines(past(-back, out)) && lines(past(out, -back)))
            });
            if straight {
                let own = lined(wide).filter(|step| step.iter().all(|&along| along > 0));
                let left = own.map(|[x, y]| past(x, y)).filter(|&near| colored(near));
                // From outside the line, the corner within it is the one left out: told once.
                deep.extend(left.map(|near| std::cmp::min_by_key(near, at, |&[x, y]| [y, x])));
            }
        }
    }
    deep.sort_unstable_by_key(|&[x, y]| [y, x]);
    deep.dedup();
    deep
}

/// Along the shape's edge seen from each side: steps out of order, and the outline's steps whose
/// inner corner is filled and open.
fn outline(cell: &Cell, tiles: bool) -> (Vec<At>, Vec<At>, Vec<At>) {
    let [wide, tall] = cell.size.map(i64::from);
    let (mut jagged, mut filled, mut open) = (Vec::new(), Vec::new(), Vec::new());
    // Each side: along it, and inward from it.
    for side in 0..4 {
        let (along, deep) = match side {
            0 | 1 => (wide, tall),
            _ => (tall, wide),
        };
        let place = |at: i64, depth: i64| match side {
            0 => [at, depth],
            1 => [at, tall - 1 - depth],
            2 => [depth, at],
            _ => [wide - 1 - depth, at],
        };
        let depth = |at: i64| {
            let first = (0..deep).find(|&depth| cell.get(place(at, depth)) != 0);
            // A tile's edge along its side is a cut, not a shape's.
            first.filter(|&first| !(tiles && first == 0))
        };
        // Runs of one depth: where each starts, its length and its depth.
        let mut runs: Vec<(i64, i64, Option<i64>)> = Vec::new();
        for at in 0..along {
            let depth = depth(at);
            match runs.last_mut() {
                Some((_, long, held)) if *held == depth => *long += 1,
                _ => runs.push((at, 1, depth)),
            }
        }
        let step = |pair: &[(i64, i64, Option<i64>)]| match (pair[0].2, pair[1].2) {
            (Some(from), Some(to)) if (to - from).abs() == 1 => Some(to - from),
            _ => None,
        };
        let way = |at: usize| runs.get(at..at + 2).and_then(step);
        let long = |at: usize| runs[at].1;
        // A shorter run between two of a slope that steps one way.
        let dent = |at: usize| {
            at > 0
                && way(at).is_some_and(|on| way(at - 1) == Some(on))
                && long(at) + 2 <= long(at - 1).min(long(at + 1))
        };
        // Between straight sides it's a cut corner, so the slope must go on past one of them.
        let goes_on = |side: usize, next: usize| long(next) >= long(side) || dent(next);
        for at in (0..runs.len()).filter(|&at| dent(at)) {
            let after = way(at + 1) == way(at) && goes_on(at + 1, at + 2);
            let before = at > 1 && way(at - 2) == way(at) && goes_on(at - 1, at - 2);
            if after || before {
                jagged.push(place(runs[at].0, runs[at].2.expect("a depth")));
            }
        }
        for pair in runs.windows(2) {
            let Some(way) = step(pair) else {
                continue;
            };
            let (from, to) = (pair[0].2.expect("a depth"), pair[1].2.expect("a depth"));
            let last = pair[1].0 - 1;
            let (a, b) = (place(last, from), place(last + 1, to));
            let corner = match way > 0 {
                true => place(last, to),
                false => place(last + 1, from),
            };
            // One color through and through has no outline, as 1-bit art hasn't.
            let lines = |at: i64, depth: i64| {
                let mut inward = (0..OUTLINE).map(|deeper| cell.get(place(at, depth + deeper)));
                let key = cell.get(place(at, depth));
                inward.find(|&it| it != key).is_some_and(|it| it != 0)
            };
            if cell.get(a) == cell.get(b) && (lines(last, from) || lines(last + 1, to)) {
                match cell.get(corner) == cell.get(a) {
                    true => filled.push(corner),
                    false => open.push(corner),
                }
            }
        }
    }
    for places in [&mut jagged, &mut filled, &mut open] {
        places.sort_unstable_by_key(|&[x, y]| [y, x]);
        places.dedup();
    }
    (jagged, filled, open)
}

/// Whether `ramp`'s lightness follows how far a pixel is from its edge, with no side lit.
///
/// Its outline, of the colors `line`, counts as outside. Of a `whole` picture, whose ramps nobody
/// named, that's the color most of its outermost pixels have, else those pixels.
fn pillowed(cell: &Cell, ramp: &[u8], line: &[u8], labs: &[[f32; 3]], whole: bool) -> bool {
    let [wide, tall] = cell.size.map(i64::from);
    let mut line = line.to_vec();
    if whole {
        let edge = |&at: &At| BESIDE.iter().any(|&step| cell.get(plus(at, step)) == 0);
        let mut edge: Vec<u8> = cell.places().filter(edge).map(|at| cell.get(at)).collect();
        edge.sort_unstable();
        line.extend(
            (edge.chunk_by(|a, b| a == b))
                .find(|alike| alike.len() * 2 > edge.len())
                .map(|alike| alike[0]),
        );
    }
    let whole = whole && line.is_empty();
    let within = |at: At| ramp.contains(&cell.get(at)) && !line.contains(&cell.get(at));
    let mut depth = vec![0u32; cell.keys.len()];
    let index = |[x, y]: At| (y * wide + x) as usize;
    let get = |depth: &[u32], [x, y]: At| match (0..wide).contains(&x) && (0..tall).contains(&y) {
        true => depth[index([x, y])],
        false => 0,
    };
    // Passes from the edge in: a pixel is one deeper than its least neighbor.
    let mut changed = true;
    let mut round = 0;
    while changed {
        changed = false;
        round += 1;
        let was = depth.clone();
        for at in cell.places().filter(|&at| within(at)) {
            let least = BESIDE.map(|step| get(&was, plus(at, step)));
            if was[index(at)] == round - 1 && least.iter().all(|&least| least >= round - 1) {
                depth[index(at)] = round;
                changed = true;
            }
        }
    }
    let pixels: Vec<(At, f32, f32)> = (cell.places())
        .filter(|&at| within(at) && (!whole || depth[index(at)] > 1))
        .map(|at| {
            let light = labs[usize::from(cell.get(at)) - 1][0];
            (at, light, depth[index(at)] as f32)
        })
        .collect();
    let mut tones: Vec<u8> = pixels.iter().map(|&(at, ..)| cell.get(at)).collect();
    tones.sort_unstable();
    let count = pixels.len() as f32;
    let tones = tones
        .chunk_by(|a, b| a == b)
        .filter(|tone| tone.len() as f32 > count * 0.05);
    if pixels.len() < 40 || tones.count() < 3 {
        return false;
    }
    let mean = |of: &dyn Fn(&(At, f32, f32)) -> f32| pixels.iter().map(of).sum::<f32>() / count;
    let (light, deep) = (mean(&|it| it.1), mean(&|it| it.2));
    let both = mean(&|it| (it.1 - light) * (it.2 - deep));
    let spread = [
        mean(&|it| (it.1 - light) * (it.1 - light)),
        mean(&|it| (it.2 - deep) * (it.2 - deep)),
    ];
    let follows = both / (spread[0] * spread[1]).sqrt().max(f32::EPSILON);
    let middle = |of: &dyn Fn(f32) -> bool| {
        let mut sum = ([0.0; 2], 0.0f32);
        for (at, light, _) in &pixels {
            if of(*light) {
                sum.0 = [sum.0[0] + at[0] as f32, sum.0[1] + at[1] as f32];
                sum.1 += 1.0;
            }
        }
        sum.0.map(|along| along / sum.1.max(1.0))
    };
    let (bright, dark) = (middle(&|it| it > light), middle(&|it| it <= light));
    let apart = libm::hypotf(bright[0] - dark[0], bright[1] - dark[1]) / count.sqrt();
    follows > PILLOW && apart < LIT
}

/// Where strips of neighboring shades of `ramp`, one pixel thick, begin and end alike.
fn banded(cell: &Cell, ramp: &[u8]) -> Vec<At> {
    let [wide, tall] = cell.size.map(i64::from);
    let rank = |at: At| ramp.iter().position(|&key| key == cell.get(at));
    let mut bands = Vec::new();
    for down in [false, true] {
        let (along, across) = if down { (tall, wide) } else { (wide, tall) };
        let place = |at: i64, line: i64| if down { [line, at] } else { [at, line] };
        // The strip of one shade from `start` in `line`: its length, if it ends inside the ramp.
        let strip = |start: i64, line: i64| {
            let shade = rank(place(start, line))?;
            let before = rank(place(start - 1, line)).filter(|&it| it != shade);
            let long = (start..along).take_while(|&at| rank(place(at, line)) == Some(shade));
            let long = long.count() as i64;
            let after = rank(place(start + long, line));
            (before.is_some() && after.is_some() && long >= 4).then_some((shade, long))
        };
        for line in 0..across - 1 {
            for start in 1..along {
                let (Some((a, long)), Some((b, other))) =
                    (strip(start, line), strip(start, line + 1))
                else {
                    continue;
                };
                let thin = [line - 1, line + 2].map(|beside| {
                    let shade = if beside < line { a } else { b };
                    (start..start + long).all(|at| rank(place(at, beside)) != Some(shade))
                });
                if long == other && a.abs_diff(b) == 1 && thin == [true, true] {
                    bands.push(place(start, line));
                }
            }
        }
    }
    bands
}

/// What's wrong as a clip plays.
fn moves(set: &Set, clip: &str, cells: &[usize], loops: bool, findings: &mut Vec<Finding>) {
    let about = || format!("{}: {clip}", set.name);
    // A frame held longer is one frame.
    let mut shown = cells.to_vec();
    shown.dedup();
    if loops && shown.len() > 1 && shown.first() == shown.last() {
        shown.pop();
    }
    let count = shown.len();
    let mut steps: Vec<usize> = (0..count).collect();
    if !loops {
        steps.pop();
    }
    let area = |cell: usize| set.cells[cell].places().count() as f32;
    let mut most: Option<(f32, usize)> = None;
    for &step in steps.iter().filter(|_| count > 1) {
        let (from, to) = (shown[step], shown[(step + 1) % count]);
        let grows = area(to) / area(from).max(1.0) - 1.0;
        if grows.abs() > most.map_or(SWELL, |(most, _)| most.abs()) {
            most = Some((grows, step));
        }
    }
    if let Some((grows, step)) = most {
        let (from, to) = (shown[step], shown[(step + 1) % count]);
        findings.push(found(
            codes::PX_VOLUME,
            about(),
            format!(
                "its shape has {:.0}% {} pixels in {} than in {}: a squash widens what it \
                 lowers, so the shape keeps its size",
                grows.abs() * 100.0,
                if grows > 0.0 { "more" } else { "fewer" },
                set.cells[to].name,
                set.cells[from].name
            ),
        ));
    }
    if count < 3 {
        return;
    }
    for &step in &steps {
        if !loops && step + 2 >= count {
            break;
        }
        let [before, at, after] = [0, 1, 2].map(|on| &set.cells[shown[(step + on) % count]]);
        if before.name == after.name {
            continue;
        }
        let same = |place: At| before.get(place) == after.get(place);
        let flicks: Vec<At> = (before.places())
            .filter(|&place| same(place) && at.get(place) != before.get(place))
            .filter(|&place| !set.accents.contains(&before.get(place)))
            .filter(|&place| {
                let held =
                    around(place).filter(|&near| same(near) && at.get(near) == before.get(near));
                held.count() >= 7
            })
            .collect();
        if flicks.len() >= 4 {
            findings.push(found(
                codes::PX_FLICKER,
                about(),
                format!(
                    "{} pixels change in {} alone and back, while all round them stands still: \
                     {}",
                    flicks.len(),
                    at.name,
                    at.told(&flicks)
                ),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A set of `frames`, rows of letters: `a` to `d` from dark to light, `w` an accent.
    fn set(frames: &[&str]) -> Set {
        let colors = [
            ("a", [0x3a, 0x20, 0x50]),
            ("b", [0x8a, 0x40, 0x50]),
            ("c", [0xd0, 0x80, 0x50]),
            ("d", [0xf8, 0xd8, 0x80]),
            ("w", [0xff, 0xff, 0xff]),
        ];
        let cells = frames.iter().zip(["one", "two", "three", "four"]);
        let cells = cells.map(|(rows, name)| {
            let rows: Vec<&str> = rows.split_whitespace().collect();
            let keys: Vec<u8> = (rows.iter().flat_map(|row| row.chars()))
                .map(|key| "abcdw".find(key).map_or(0, |at| at as u8 + 1))
                .collect();
            Cell {
                name: name.to_owned(),
                size: [rows[0].len() as u32, rows.len() as u32],
                from: vec![None; keys.len()],
                keys,
            }
        });
        Set {
            name: "it".to_owned(),
            colors: colors.map(|(name, color)| (name.to_owned(), color)).into(),
            ramps: vec![vec![1, 2, 3, 4]],
            accents: vec![5],
            shared: Vec::new(),
            line: Vec::new(),
            cells: cells.collect(),
            clips: Vec::new(),
            drawn: false,
            wide: 0,
            tiles: false,
        }
    }

    fn codes_of(set: &Set) -> Vec<&'static str> {
        check(set).iter().map(|finding| finding.code).collect()
    }

    /// A ball lit from its upper left, whose every shade is a cluster, breaks no rule. The same
    /// ball shaded inward from its edge is a pillow.
    #[test]
    fn a_lit_ball_passes_and_a_pillow_does_not() {
        let lit = "...cccc... .dddddcc.. .dddddccb. cddddcccbb cdddccccbb cddcccccbb ccccccbbba \
                   .cccbbbba. ..bbbbaa.. ...baaa...";
        assert_eq!(codes_of(&set(&[lit])), Vec::<&str>::new());
        let pillow = "...aaaa... .aabbbbaa. .abbccbba. abbccccbba abccddccba abccddccba abbccccbba \
                      .abbccbba. .aabbbbaa. ...aaaa...";
        assert_eq!(codes_of(&set(&[pillow])), ["px.pillow"]);
    }

    /// A lone pixel is found by its place, and an accent may stand alone.
    #[test]
    fn a_stray_pixel_is_found_and_an_accent_is_not() {
        let frame = "cccccc cccbcc cwcccc cccccc";
        let findings = check(&set(&[frame, frame]));
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!((findings[0].code, findings[0].also.len()), ("px.stray", 1));
        assert!(
            findings[0].message.contains("(3, 1)"),
            "{}",
            findings[0].message
        );
    }

    /// The next darker shade rounds a light block's corners, whatever lies past them. In its middle
    /// or along its side, it's a stray.
    #[test]
    fn a_darker_corner_is_no_stray() {
        let lamp = "wwwwwwww wbccccbw wccccccw wccccccw wccccccw wwwwwwww";
        assert_eq!(codes_of(&set(&[lamp])), Vec::<&str>::new());
        for speck in [
            "wwwwwwww wccccccw wccbcccw wccccccw wwwwwwww",
            "wwwwwwww wcbccccw wccccccw wccccccw wwwwwwww",
        ] {
            assert_eq!(codes_of(&set(&[speck])), ["px.stray"], "{speck}");
        }
    }

    /// The outline is every ramp's darkest: a darker pixel beside it is no stray, and its own dark
    /// all round makes no pillow of a ramp that names it.
    #[test]
    fn the_outline_is_the_darkest_shade() {
        let block = "aaaaaaaaaa acccbcccca acccccccca acccccccca acccccccca abbbbbbbba aaaaaaaaaa";
        let mut set = set(&[block]);
        set.ramps = vec![vec![2, 3, 4]];
        assert_eq!(codes_of(&set), ["px.stray"]);
        set.line = vec![1];
        assert_eq!(codes_of(&set), Vec::<&str>::new());
        let above = "aaaaaaaaaa aaccccccaa aaccccccaa aaccccccaa aaccccccaa aaccccccaa aabbbbbbaa \
                     aabbbbbbaa aaaaaaaaaa";
        set.cells = self::set(&[above]).cells;
        set.ramps = vec![vec![1, 2, 3]];
        assert_eq!(codes_of(&set), Vec::<&str>::new());
        set.line.clear();
        assert_eq!(codes_of(&set), ["px.pillow"]);
    }

    /// Two colors as good as one are found where they touch, and not on two things apart.
    #[test]
    fn close_colors_are_found_where_they_touch() {
        let of = |frame: &str| {
            let mut set = set(&[frame]);
            set.colors[1].1 = [0x3c, 0x22, 0x50];
            set.ramps.clear();
            codes_of(&set)
        };
        assert_eq!(of("aabb aabb"), ["px.near"]);
        assert_eq!(of("aaccbb aaccbb"), Vec::<&str>::new());
    }

    /// An outline fills all its steps' corners or none. A shape of one color has no outline, nor has
    /// a drawing that names none.
    #[test]
    fn an_outlines_corners_are_alike() {
        let mixed = "....aaa.... ...aacca... ..aacccca.. .aacccccca. aacccccccca aaaaaaaaaaa";
        assert_eq!(codes_of(&set(&[mixed])), ["px.corners"]);
        assert_eq!(codes_of(&set(&[&mixed.replace('c', "a")])), [""; 0]);
        let hollow = mixed.replace('c', ".");
        assert_eq!(codes_of(&set(&[&hollow])), [""; 0]);
        let open = "....aaa.... ...accca... ..accccca.. .accccccca. accccccccca aaaaaaaaaaa";
        assert_eq!(codes_of(&set(&[open])), [""; 0]);
        let mut drawn = set(&[mixed]);
        drawn.drawn = true;
        assert!(!codes_of(&drawn).contains(&"px.corners"));
        drawn.line = vec![1];
        assert!(codes_of(&drawn).contains(&"px.corners"));
    }

    /// Steps of 1, 1, 2, 4 make a curve. A step of 1 between longer ones is a dent, unless they are
    /// straight sides, as a head's and an arm's are.
    #[test]
    fn a_curves_uneven_step_is_found() {
        let even = "ccccc....... ccccccc..... cccccccc.... ccccccccc... cccccccccc..";
        assert_eq!(codes_of(&set(&[even])), Vec::<&str>::new());
        let shoulder = "..cccc.. ..cccc.. ..cccc.. ..cccc.. .cccccc. cccccccc cccccccc cccccccc";
        assert_eq!(codes_of(&set(&[shoulder])), Vec::<&str>::new());
        let dent = "cccc.......... ccccc......... ccccccccc..... cccccccccccccc cccccccccccccc";
        let findings = check(&set(&[dent]));
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].code, "px.jagged");
        assert!(
            findings[0].message.contains("(4, 1)"),
            "{}",
            findings[0].message
        );
    }

    /// Strips of neighboring shades that begin and end together are bands.
    #[test]
    fn strips_that_end_together_are_banding() {
        let bands = "cccccccccc caaaaaaccc cbbbbbbccc cccccccccc cccaaaaaac cccbbbbbbc cccccccccc";
        assert!(codes_of(&set(&[bands])).contains(&"px.banding"));
        let apart = "cccccccccc caaaaaaccc ccbbbbbbbc cccccccccc cccaaaaaac cbbbbbbccc cccccccccc";
        assert!(!codes_of(&set(&[apart])).contains(&"px.banding"));
    }

    /// Ramps lighten by steps that show and turn their hue, and colors differ.
    #[test]
    fn a_dull_or_disordered_ramp_is_found() {
        let of = |colors: [[u8; 3]; 3]| {
            let mut set = set(&["aabbcc aabbcc"]);
            for (held, color) in set.colors.iter_mut().zip(colors) {
                held.1 = color;
            }
            set.ramps = vec![vec![1, 2, 3]];
            let findings = check(&set).into_iter();
            findings.map(|it| (it.code, it.message)).collect::<Vec<_>>()
        };
        assert_eq!(
            of([[0x40, 0x20, 0x60], [0xa0, 0x40, 0x50], [0xf0, 0xb0, 0x60]]),
            []
        );
        let told = |colors| {
            let found = of(colors);
            assert_eq!(found[0].0, "px.ramp", "{found:?}");
            found[0].1.clone()
        };
        let dull = told([[0x60, 0x18, 0x18], [0xa0, 0x30, 0x30], [0xe0, 0x50, 0x50]]);
        assert!(dull.contains("one hue"), "{dull}");
        let back = told([[0xa0, 0x40, 0x50], [0x40, 0x20, 0x60], [0xf0, 0xb0, 0x60]]);
        assert!(back.contains("doesn't lighten"), "{back}");
        let near = of([[0x40, 0x20, 0x60], [0x42, 0x22, 0x60], [0xf0, 0xb0, 0x60]]);
        assert_eq!(near[0].0, "px.near");
    }

    /// A clip whose shape swells, or whose pixels blink for one frame, is told where.
    #[test]
    fn a_clip_that_swells_or_flickers_is_found() {
        let still = "cccccccccc cccccccccc cccccccccc cccccccccc cccccccccc cccccccccc";
        let blinks = "cccccccccc cbccbccbcc cccccccccc cbccbccbcc cccccccccc cccccccccc";
        let small = "cccccc.... cccccc.... cccccc.... cccccc.... cccccc.... cccccc....";
        let moved = "cccccccccc cccccccccc cccccccccc cccccccccc cccccccccc cccccccccb";
        let mut set = set(&[still, blinks, moved, small]);
        let mut of = |cells: &[usize]| {
            set.clips = vec![("run".to_owned(), cells.to_vec(), true)];
            let codes = codes_of(&set).into_iter();
            codes
                .filter(|code| matches!(*code, "px.flicker" | "px.volume"))
                .collect::<Vec<_>>()
        };
        assert_eq!(of(&[0, 0, 2]), Vec::<&str>::new());
        assert_eq!(of(&[0, 1, 2]), ["px.flicker"]);
        assert_eq!(of(&[0, 3]), ["px.volume"]);
    }

    /// A finished picture's colors are its palette, and one of too many isn't pixel art.
    #[test]
    fn a_pictures_colors_are_its_palette() {
        let of = |colors: u32| {
            let pixels = (0..400u32).flat_map(|at| {
                let [r, g, ..] = (at % colors * 40).to_le_bytes();
                [r, g, 0, 255]
            });
            let picture = Picture {
                size: [20, 20],
                pixels: pixels.collect(),
            };
            of_picture("it", &picture, vec![("all".to_owned(), [0, 0, 20, 20])])
        };
        assert_eq!(of(7).expect("a palette").colors.len(), 7);
        assert!(of(300).is_none());
    }
}
