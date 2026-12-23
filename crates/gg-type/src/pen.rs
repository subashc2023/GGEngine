//! Strokes: the path a pen takes, and the outline of what it leaves.
//!
//! A path is words apart by spaces, in the font's units, hundredths of an em. Each point may be
//! followed by `*1.2`, how wide the pen is there, and by how the stroke ends there: `round`,
//! `flat` (square to the stroke), `level` (cut across) or `upright` (cut up and down).
//!
//! | Word | Draws |
//! |---|---|
//! | `M x y` | Nothing: starts a stroke |
//! | `L x y` | A straight line |
//! | `V x y` | A quarter turn that leaves up or down and arrives going across |
//! | `H x y` | A quarter turn that leaves going across and arrives up or down |
//! | `C x y x y x y` | A cubic Bézier curve, by its two handles and its end |
//! | `Z` | Back to the stroke's start |
//! | `D x y` | A dot: the pen set down, or a square of it if ends aren't round |
//! | `@n` | All of the letter n's strokes |
//!
//! A stroke that crosses itself leaves a hole there if it's closed: draw an 8 as two rings.

use std::iter;

use gg_core::math::DVec2;

/// How a stroke's end is cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub(crate) enum End {
    /// Round, as the pen is.
    Round,
    /// Straight, square to the stroke.
    Flat,
    /// Straight and level.
    Level,
    /// Straight, up and down.
    Upright,
}

/// A pen: an ellipse, so what goes across can be thinner than what goes up.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pen {
    /// Half its width, which stems take, and half its height, which bars take.
    pub(crate) half: DVec2,
    /// The way its width goes, a unit vector: a broad nib leans.
    pub(crate) way: DVec2,
    pub(crate) ends: End,
    /// Whether corners are round, as the pen leaves them, or sharp.
    pub(crate) round: bool,
}

impl Pen {
    /// From the pen's middle to its edge where the edge's normal is `normal`, a unit vector.
    fn reach(&self, normal: DVec2) -> DVec2 {
        let across = DVec2::new(normal.dot(self.way), normal.dot(self.way.perp()));
        let far = across * self.half * self.half;
        let far = far / (across * self.half).length().max(1e-9);
        self.way * far.x + self.way.perp() * far.y
    }

    /// Half how wide a line it draws that goes `way`.
    pub(crate) fn half_width(&self, way: DVec2) -> f64 {
        self.reach(way.perp()).dot(way.perp()).abs()
    }
}

/// A place on a path: where, how wide the pen is, and the end if the path starts or stops here.
#[derive(Clone, Copy, Debug)]
struct Node {
    at: DVec2,
    wide: f64,
    end: Option<End>,
}

/// From one node to the next, by a cubic's handles.
#[derive(Clone, Copy, Debug)]
struct Piece {
    from: Node,
    to: Node,
    handles: Option<[DVec2; 2]>,
}

/// A stroke, as [`read`] reads it.
#[derive(Clone, Debug)]
pub(crate) struct Stroke {
    pieces: Vec<Piece>,
    closed: bool,
    /// Whether it's a dot, at its one piece's start.
    dot: bool,
}

/// A path's words, from the one to read next.
type Words<'a> = iter::Peekable<std::str::SplitWhitespace<'a>>;

/// `circle`: how far a quarter turn's handles reach, of the way to its corner. 0.55 is a circle's.
pub(crate) fn read(
    path: &str,
    circle: f64,
    of: &mut dyn FnMut(char) -> Result<Vec<Stroke>, String>,
) -> Result<Vec<Stroke>, String> {
    let mut words = path.split_whitespace().peekable();
    let mut strokes: Vec<Stroke> = Vec::new();
    // The stroke's pen now: none before its first `M`, or after `Z`.
    let mut at: Option<Node> = None;
    let mut pieces: Vec<Piece> = Vec::new();
    let finish = |pieces: &mut Vec<Piece>, closed: bool, strokes: &mut Vec<Stroke>| {
        let pieces = std::mem::take(pieces);
        match pieces.is_empty() {
            true => Err("has a stroke of no length".to_owned()),
            false => {
                strokes.push(Stroke {
                    pieces,
                    closed,
                    dot: false,
                });
                Ok(())
            }
        }
    };
    while let Some(word) = words.next() {
        if let Some(letter) = word.strip_prefix('@') {
            let mut letters = letter.chars();
            let (Some(letter), None) = (letters.next(), letters.next()) else {
                return Err(format!("has {word:?}: `@n` draws the letter n"));
            };
            if at.take().is_some() {
                finish(&mut pieces, false, &mut strokes)?;
            }
            strokes.extend(of(letter)?);
            continue;
        }
        if word == "M" || word == "D" {
            if at.take().is_some() {
                finish(&mut pieces, false, &mut strokes)?;
            }
            let node = node(&mut words)?;
            if word == "M" {
                at = Some(node);
            } else {
                let still = Piece {
                    from: node,
                    to: node,
                    handles: None,
                };
                strokes.push(Stroke {
                    pieces: vec![still],
                    closed: false,
                    dot: true,
                });
            }
            continue;
        }
        let from = at.ok_or_else(|| format!("has {word:?} before a stroke's `M`"))?;
        let turn = |from: DVec2, to: DVec2, up: bool| {
            let (along, across) = (
                DVec2::new(0.0, (to.y - from.y) * circle),
                DVec2::new((to.x - from.x) * circle, 0.0),
            );
            match up {
                true => [from + along, to - across],
                false => [from + across, to - along],
            }
        };
        let (handles, to) = match word {
            "L" => (None, node(&mut words)?),
            "V" | "H" => {
                let to = node(&mut words)?;
                (Some(turn(from.at, to.at, word == "V")), to)
            }
            "C" => {
                let handles = [place(&mut words)?, place(&mut words)?];
                (Some(handles), node(&mut words)?)
            }
            "Z" => {
                let first = pieces.first().map(|piece| piece.from);
                let first = first.ok_or("has a `Z` with nothing to close")?;
                if from.at.distance(first.at) > 1e-6 {
                    pieces.push(Piece {
                        from,
                        to: first,
                        handles: None,
                    });
                }
                at = None;
                finish(&mut pieces, true, &mut strokes)?;
                continue;
            }
            word => {
                return Err(format!(
                    "has {word:?}, which is none of `M`, `L`, `V`, `H`, `C`, `Z`, `D` and `@`"
                ));
            }
        };
        if from.at.distance(to.at) < 1e-6 {
            return Err(format!("goes nowhere at {} {}", to.at.x, to.at.y));
        }
        pieces.push(Piece { from, to, handles });
        at = Some(to);
    }
    if at.is_some() {
        finish(&mut pieces, false, &mut strokes)?;
    }
    Ok(strokes)
}

fn number(words: &mut Words<'_>) -> Result<f64, String> {
    let word = words.next().ok_or("ends where a number should be")?;
    match word.parse::<f64>() {
        Ok(number) if number.abs() <= 1000.0 => Ok(number),
        _ => Err(format!("has {word:?} where a number should be")),
    }
}

fn place(words: &mut Words<'_>) -> Result<DVec2, String> {
    Ok(DVec2::new(number(words)?, number(words)?))
}

fn node(words: &mut Words<'_>) -> Result<Node, String> {
    let mut node = Node {
        at: place(words)?,
        wide: 1.0,
        end: None,
    };
    while let Some(word) = words.peek() {
        if let Some(wide) = word.strip_prefix('*') {
            node.wide = match wide.parse::<f64>() {
                Ok(wide) if (0.05..=8.0).contains(&wide) => wide,
                _ => return Err(format!("has {word:?}: `*` takes a width from 0.05 to 8")),
            };
        } else {
            node.end = Some(match *word {
                "round" => End::Round,
                "flat" => End::Flat,
                "level" => End::Level,
                "upright" => End::Upright,
                _ => break,
            });
        }
        words.next();
    }
    Ok(node)
}

impl Piece {
    fn at(&self, t: f64) -> DVec2 {
        let (a, d, s) = (self.from.at, self.to.at, 1.0 - t);
        match self.handles {
            None => a * s + d * t,
            Some([b, c]) => {
                a * (s * s * s) + b * (3.0 * s * s * t) + c * (3.0 * s * t * t) + d * (t * t * t)
            }
        }
    }

    /// The way it goes at `t`, a unit vector. It's its chord's where a handle is on its end.
    fn way(&self, t: f64) -> DVec2 {
        let (a, d, s) = (self.from.at, self.to.at, 1.0 - t);
        let chord = (d - a).normalize_or(DVec2::X);
        match self.handles {
            None => chord,
            Some([b, c]) => {
                let way = (b - a) * (s * s) + (c - b) * (2.0 * s * t) + (d - c) * (t * t);
                way.normalize_or(chord)
            }
        }
    }

    /// How wide the pen is at `t`. A curve eases from one width to the next. A line flares to its
    /// wider end, from straight at the other.
    fn wide(&self, t: f64) -> f64 {
        let (from, to) = (self.from.wide, self.to.wide);
        match self.handles {
            Some(_) => from + (to - from) * (t * t * (3.0 - 2.0 * t)),
            None if from < to => from + (to - from) * t * t,
            None => to + (from - to) * (1.0 - t) * (1.0 - t),
        }
    }

    /// The edge on the `side` (1 the left, -1 the right) of what `pen` draws at `t`.
    fn edge(&self, pen: &Pen, side: f64, t: f64) -> DVec2 {
        self.at(t) + pen.reach(self.way(t).perp() * side) * self.wide(t)
    }

    /// How many steps its edges take: a straight line of one width, one.
    fn steps(&self) -> usize {
        match self.handles {
            Some(_) => 6,
            None if (self.from.wide - self.to.wide).abs() > 1e-9 => 4,
            None => 1,
        }
    }
}

/// A place on an outline: where, and the ways the outline arrives and leaves, unit vectors.
#[derive(Clone, Copy, Debug)]
struct Knot {
    at: DVec2,
    arrives: DVec2,
    leaves: DVec2,
}

/// An outline going round what's filled, each point on it or between two that are, as TrueType's
/// quadratic curves have them.
pub(crate) type Outline = Vec<(DVec2, bool)>;

impl Stroke {
    /// It with each place as `to` maps it.
    pub(crate) fn map(&self, to: &impl Fn(DVec2) -> DVec2) -> Self {
        let mut stroke = self.clone();
        for piece in &mut stroke.pieces {
            piece.from.at = to(piece.from.at);
            piece.to.at = to(piece.to.at);
            piece.handles = piece.handles.map(|handles| handles.map(to));
        }
        stroke
    }

    /// Widens its straight ends by a `share` of the pen, over the last `long` of them.
    pub(crate) fn flare(&mut self, share: f64, long: f64) {
        if share == 0.0 || self.closed || self.dot {
            return;
        }
        for last in [false, true] {
            let at = if last { self.pieces.len() - 1 } else { 0 };
            let piece = self.pieces[at];
            if piece.handles.is_some() {
                continue;
            }
            let reach = long / piece.from.at.distance(piece.to.at);
            let end = if last { piece.to } else { piece.from };
            let wider = Node {
                wide: end.wide * (1.0 + share),
                ..end
            };
            // A line shorter than two flares ends the first where the last starts.
            let from_end = reach.min(0.5);
            let t = if last { 1.0 - from_end } else { from_end };
            let middle = Node {
                at: piece.at(t),
                wide: piece.from.wide + (piece.to.wide - piece.from.wide) * t,
                end: None,
            };
            let [mut first, mut second] = [piece; 2];
            (first.to, second.from) = (middle, middle);
            if last {
                second.to = wider;
            } else {
                first.from = wider;
            }
            self.pieces.splice(at..=at, [first, second]);
        }
    }

    /// The least and greatest places of its nodes and handles.
    pub(crate) fn bounds(&self) -> [DVec2; 2] {
        let places = self.pieces.iter().flat_map(|piece| {
            let handles = piece.handles.into_iter().flatten();
            [piece.from.at, piece.to.at].into_iter().chain(handles)
        });
        places.fold([DVec2::INFINITY, DVec2::NEG_INFINITY], |[low, high], at| {
            [low.min(at), high.max(at)]
        })
    }

    /// The outlines of what `pen` leaves along it, each clockwise round what it fills.
    pub(crate) fn outlines(&self, pen: &Pen) -> Vec<Outline> {
        if self.dot {
            let node = self.pieces[0].from;
            if node.end.unwrap_or(pen.ends) != End::Round {
                let half = pen.half * node.wide;
                let corners = [(-1.0, -1.0), (-1.0, 1.0), (1.0, 1.0), (1.0, -1.0)];
                let corner = |(x, y)| (node.at + half * DVec2::new(x, y), true);
                return vec![corners.map(corner).to_vec()];
            }
            // As round as the pen is wide, whatever its nib.
            let pen = &Pen {
                half: DVec2::splat(pen.half.x),
                ..*pen
            };
            let mut knots = Vec::new();
            swept(pen, node, [DVec2::X, DVec2::NEG_X], -1.0, &mut knots);
            swept(pen, node, [DVec2::NEG_X, DVec2::X], -1.0, &mut knots);
            return vec![curved(knots)];
        }
        if self.closed {
            let sides = [1.0, -1.0].map(|side| {
                let mut knots = Vec::new();
                self.side(pen, side, &mut knots);
                knots
            });
            // The longer is the outer, and goes clockwise. The other goes round its hole.
            let areas = sides.each_ref().map(|knots| area(knots));
            let outer = usize::from(areas[1].abs() > areas[0].abs());
            return iter::zip(sides, areas)
                .enumerate()
                .map(|(at, (knots, area))| {
                    let clockwise = area < 0.0;
                    curved(if clockwise == (at == outer) {
                        knots
                    } else {
                        reversed(knots)
                    })
                })
                .collect();
        }
        let mut knots = Vec::new();
        self.side(pen, 1.0, &mut knots);
        let last = self.pieces[self.pieces.len() - 1];
        ended(pen, last.to, last.way(1.0), &mut knots);
        let mut back = Vec::new();
        self.side(pen, -1.0, &mut back);
        knots.extend(reversed(back));
        let first = self.pieces[0];
        ended(pen, first.from, -first.way(0.0), &mut knots);
        let clockwise = area(&knots) < 0.0;
        vec![curved(if clockwise { knots } else { reversed(knots) })]
    }

    /// Adds the edge along its `side` to `knots`, joined where its pieces meet.
    fn side(&self, pen: &Pen, side: f64, knots: &mut Vec<Knot>) {
        for (at, piece) in self.pieces.iter().enumerate() {
            let steps = piece.steps();
            for step in 0..=steps {
                let t = step as f64 / steps as f64;
                let (before, after) = ((t - 1e-3).max(0.0), (t + 1e-3).min(1.0));
                let way = piece.edge(pen, side, after) - piece.edge(pen, side, before);
                let way = way.normalize_or(piece.way(t));
                knots.push(Knot {
                    at: piece.edge(pen, side, t),
                    arrives: way,
                    leaves: way,
                });
            }
            let next = match self.pieces.get(at + 1) {
                Some(next) => next,
                None if self.closed => &self.pieces[0],
                None => break,
            };
            let (arrives, leaves) = (piece.way(1.0), next.way(0.0));
            let turn = arrives.perp_dot(leaves);
            if turn.abs() < 0.02 && arrives.dot(leaves) > 0.0 {
                continue;
            }
            let middle = piece.to;
            if turn * side > 0.0 {
                // The inside of the corner: by its middle, which what's drawn covers.
                knots.push(Knot {
                    at: middle.at,
                    arrives: DVec2::ZERO,
                    leaves: DVec2::ZERO,
                });
            } else if pen.round {
                let normals = [arrives.perp() * side, leaves.perp() * side];
                swept(pen, middle, normals, -side, knots);
            } else {
                let [a, b] = [piece.edge(pen, side, 1.0), next.edge(pen, side, 0.0)];
                // Where the two edges meet, if that isn't far past the corner, as a V's is.
                let along = (b - a).perp_dot(leaves) / turn;
                let corner = a + arrives * along;
                let out = arrives - leaves;
                let still = |at| Knot {
                    at,
                    arrives: DVec2::ZERO,
                    leaves: DVec2::ZERO,
                };
                // A point up or down is cut level where the pen's own edge is, so it stops at the
                // letter's line.
                let level = middle.at.y + pen.reach(DVec2::Y * out.y.signum()).y * middle.wide;
                let past = (corner.y - level) * out.y.signum() > 1e-6;
                let steep = arrives.y.abs() > 0.2 && leaves.y.abs() > 0.2;
                if out.y.abs() > out.x.abs() / 2.0 && past && steep {
                    knots.push(still(a + arrives * ((level - a.y) / arrives.y)));
                    knots.push(still(b + leaves * ((level - b.y) / leaves.y)));
                } else if corner.distance(middle.at) < 2.2 * pen.half.max_element() * middle.wide {
                    knots.push(still(corner));
                } else {
                    // Cut straight across, by a point between them that no curve reaches.
                    knots.push(still((a + b) / 2.0));
                }
            }
        }
    }
}

/// Adds the pen's edge at `node` between two `normals`, turning `turn`'s way, to `knots`.
fn swept(pen: &Pen, node: Node, normals: [DVec2; 2], turn: f64, knots: &mut Vec<Knot>) {
    // Halved until each step is an eighth of a turn or less.
    let mut to = vec![normals[1]];
    let mut from = normals[0];
    while let Some(&next) = to.last() {
        if from.dot(next) < 0.7 {
            // Halfway is square to both across half a turn, where their sum is nothing, and the
            // other way from their sum past it.
            let sum = from + next;
            let middle = if sum.length_squared() < 1e-6 {
                from.perp() * turn
            } else if from.perp_dot(sum) * turn < 0.0 {
                -sum.normalize()
            } else {
                sum.normalize()
            };
            to.push(middle);
            continue;
        }
        to.pop();
        from = next;
        if to.is_empty() {
            break;
        }
        let way = next.perp() * turn;
        knots.push(Knot {
            at: node.at + pen.reach(next) * node.wide,
            arrives: way,
            leaves: way,
        });
    }
}

/// Adds the end of a stroke that arrives at `node` going `way` to `knots`, whose last is the
/// stroke's left edge there. The right edge comes next.
fn ended(pen: &Pen, node: Node, way: DVec2, knots: &mut Vec<Knot>) {
    let normal = way.perp();
    // A straight end goes as far as the pen's own edge does, so letters end where they're drawn to.
    let out = pen.reach(way).dot(way) * node.wide;
    let (cut, through) = match node.end.unwrap_or(pen.ends) {
        End::Round => return swept(pen, node, [normal, -normal], -1.0, knots),
        End::Flat => (normal, node.at + way * out),
        End::Level => (
            DVec2::X,
            node.at + pen.reach(DVec2::Y * way.y.signum()) * node.wide,
        ),
        End::Upright => (
            DVec2::Y,
            node.at + pen.reach(DVec2::X * way.x.signum()) * node.wide,
        ),
    };
    // Each edge goes on, or stops short, to the cut.
    let lean = way.perp_dot(cut);
    if lean.abs() < 0.2 {
        return;
    }
    for normal in [normal, -normal] {
        let edge = node.at + pen.reach(normal) * node.wide;
        knots.push(Knot {
            at: edge + way * ((through - edge).perp_dot(cut) / lean),
            arrives: DVec2::ZERO,
            leaves: DVec2::ZERO,
        });
    }
}

fn reversed(knots: Vec<Knot>) -> Vec<Knot> {
    let turned = knots.into_iter().rev().map(|knot| Knot {
        arrives: -knot.leaves,
        leaves: -knot.arrives,
        ..knot
    });
    turned.collect()
}

/// Twice the area `knots` go round, less than 0 if they go clockwise.
fn area(knots: &[Knot]) -> f64 {
    let next = knots.iter().cycle().skip(1);
    iter::zip(knots, next)
        .map(|(a, b)| a.at.perp_dot(b.at))
        .sum()
}

/// The outline through `knots`: two quadratic curves between each two that a curve joins, which
/// meet halfway between their handles, and lines between the rest.
fn curved(knots: Vec<Knot>) -> Outline {
    let mut outline: Outline = Vec::new();
    for (at, knot) in knots.iter().enumerate() {
        let next = &knots[(at + 1) % knots.len()];
        let chord = next.at - knot.at;
        let long = chord.length();
        if long < 1e-4 {
            continue;
        }
        outline.push((knot.at, true));
        let chord = chord / long;
        let straight = |way: DVec2| way.dot(chord) > 0.99999 || way == DVec2::ZERO;
        if straight(knot.leaves) || straight(next.arrives) {
            continue;
        }
        // As far as makes both curves touch a circle's arc between these ways.
        let half = ((1.0 + knot.leaves.dot(next.arrives)) / 2.0)
            .max(0.0)
            .sqrt();
        let reach = long / (2.0 * (1.0 + half));
        outline.push((knot.at + knot.leaves * reach, false));
        outline.push((next.at - next.arrives * reach, false));
    }
    outline
}
