//! Lays a tree out, and puts what moves where it draws.
//!
//! [`lay_out`] makes four passes, so that a text wraps to the width it's given: widths are asked
//! for from the children up and given from the parents down, then heights the same way. Nodes are
//! in pre-order, so a pass is a loop, and a tree of any depth takes no stack.
//!
//! [`settle`] then moves what's laid out by scrolls, glides, offsets and scales, in each frame that
//! one of them does.

use std::ops::Range;

use gg_core::math::Vec2;

use crate::host::{Align, FontId, Measure, Rect};
use crate::node::{
    Highlight, Kind, Leaving, Life, Look, Measured, Node, Part, Role, Size, Tree, Widget,
};
use crate::value::MOST_UNITS;
use crate::widgets;

/// The most that a text or an image may measure, and the furthest that motion may move a node. It's
/// past any list's end, and sums of it stay finite.
const FAR: f32 = 1e9;

/// The most that scales come to, one in another. Past it, places would overflow.
const MOST_SCALE: f32 = 1e4;

/// How much wider than its room a text may be and still fit, in canvas units: what rounding loses.
const SLACK: f32 = 0.01;

/// How far from its end a motion counts as over, in canvas units or in scale.
const REST: f32 = 1e-3;

/// What layout keeps of a tree between its passes and its runs. It's this module's to change.
#[derive(Debug, Default)]
pub(crate) struct Laid {
    /// The view of the last layout, `None` before the first.
    view: Option<Vec2>,
    stands: Vec<Stands>,
    /// Across, then down.
    wants: Vec<[Want; 2]>,
    /// How far open options are scrolled, where they're taller than the view, and the most they can
    /// be.
    pub(crate) options_at: f32,
    pub(crate) options_most: f32,
    /// Where each node's `base` will be once nothing is on its way: no text's size, no value and no
    /// highlight. It's `base` itself for what's there.
    pub(crate) ends: Vec<Rect>,
    settled: Vec<Settled>,
    /// The broken texts of the layout before, which those that stay are copied from.
    before: String,
    /// The soft breaks of the layout before, which those that stay are copied from.
    before_soft: Vec<u32>,
    /// A text on its way to being measured or cut.
    pub(crate) scratch: String,
    /// Inherited parent scales for parentless roots in the leaving tree, indexed by node.
    root_scales: Vec<f32>,
    /// Visual selection rectangles in `base` coordinates for `Part::Selection` nodes.
    pub(crate) selection_spans: Vec<Rect>,
    /// Each node's range into `selection_spans`.
    pub(crate) selection_ranges: Vec<Range<u32>>,
    /// Reusable scratch buffer for `Measure::selection`.
    pub(crate) selection_scratch: Vec<(f32, f32)>,
}

impl Laid {
    /// The view of the last layout. `None` before the first.
    pub(crate) fn view(&self) -> Option<Vec2> {
        self.view
    }

    /// Whether `node` has [settled](settle) since the tree had it.
    pub(crate) fn has_settled(&self, node: usize) -> bool {
        node < self.settled.len()
    }

    /// Whether `node` was still as it settled, so its edges are on pixels.
    pub(crate) fn still(&self, node: usize) -> bool {
        self.settled[node].still
    }

    /// Where `node` will be once nothing moves, its edges on pixels, and its scale then. What's
    /// [still](Self::still) is there.
    pub(crate) fn rest(&self, node: usize) -> (Rect, f32) {
        let Settled {
            rest, rest_scale, ..
        } = self.settled[node];
        (rest, rest_scale)
    }

    /// The scroll whose edges `node` fades at, if it's in one that fades.
    pub(crate) fn fades(&self, node: usize) -> Option<usize> {
        self.settled[node].fades.map(|scroll| scroll as usize)
    }

    /// Visual selection rectangles in `base` coordinates for `Part::Selection` node `i`.
    pub(crate) fn selection_spans(&self, i: usize) -> &[Rect] {
        let Some(range) = self.selection_ranges.get(i) else {
            return &[];
        };
        &self.selection_spans[range.start as usize..range.end as usize]
    }
}

/// Where a node stands in a layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Stands {
    /// It, or a node above it, takes no room.
    #[default]
    Out,
    Shown,
    /// It's hidden and keeps its room, or is in a node that does. What's in it is laid out by what
    /// each node's own `show` says, as if it showed.
    Kept,
}

/// What a node asks for along an axis: padding counted, margin not, held to its `min` and `max`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Want {
    /// What it takes with room to spare.
    pub(crate) fit: f32,
    /// What it can do with. It's less than `fit` only where a text wraps or is cut, or a scroll
    /// scrolls.
    pub(crate) least: f32,
}

impl Want {
    pub(crate) fn of(units: f32) -> Self {
        Self {
            fit: units,
            least: units,
        }
    }

    pub(crate) fn max(self, other: Self) -> Self {
        Self {
            fit: self.fit.max(other.fit),
            least: self.least.max(other.least),
        }
    }

    /// What it takes of `room`: its fit, or what there is, but never less than it can do with.
    fn in_room(self, room: f32) -> f32 {
        self.fit.min(room).max(self.least)
    }
}

/// Where a node settled, and what it does to what's in it.
#[derive(Clone, Copy, Debug, Default)]
struct Settled {
    /// How its subtree moved: `base`, times its scale, plus this.
    shift: Vec2,
    still: bool,
    fades: Option<u32>,
    /// Where it'll be once nothing moves, on pixels, then its scale and its shift, from
    /// [`Laid::ends`].
    rest: Rect,
    rest_scale: f32,
    rest_shift: Vec2,
    /// The same for its children, which it may scroll and clip.
    inner_shift: Vec2,
    inner_rest_shift: Vec2,
    inner_still: bool,
    inner_fades: Option<u32>,
    inner_clip: Option<Rect>,
}

/// A length from a style or from data: what isn't a number is 0.
pub(crate) fn length(units: f32) -> f32 {
    match units.is_nan() {
        true => 0.0,
        false => units.clamp(0.0, MOST_UNITS),
    }
}

/// A place or a distance: what isn't finite is 0.
fn distance(units: Vec2) -> Vec2 {
    match units.is_finite() {
        true => units.clamp(Vec2::splat(-FAR), Vec2::splat(FAR)),
        false => Vec2::ZERO,
    }
}

/// Two lengths that may be past any a file gives, such as a size that the host gave.
fn tame(size: Vec2) -> Vec2 {
    let one = |units: f32| match units.is_nan() {
        true => 0.0,
        false => units.clamp(0.0, FAR),
    };
    Vec2::new(one(size.x), one(size.y))
}

/// The first child of node `i`.
pub(crate) fn first(nodes: &[Node], i: usize) -> Option<usize> {
    Some(i + 1).filter(|&child| child < nodes[i].end as usize)
}

/// The child of node `i` after `child`.
fn following(nodes: &[Node], i: usize, child: usize) -> Option<usize> {
    Some(nodes[child].end as usize).filter(|&next| next < nodes[i].end as usize)
}

/// The children of node `i`, in order. Each follows the subtree of the one before.
pub(crate) fn children(nodes: &[Node], i: usize) -> impl Iterator<Item = usize> + '_ {
    std::iter::successors(first(nodes, i), move |&child| following(nodes, i, child))
}

/// What `sides` (left, top, right, bottom) are before and after a node along `axis`.
fn ends(sides: &[f32; 4], axis: usize) -> [f32; 2] {
    [length(sides[axis]), length(sides[axis + 2])]
}

/// Those same sides, each a length.
pub(crate) fn lengths(sides: &[f32; 4]) -> [f32; 4] {
    sides.map(length)
}

/// How a node puts its children.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lays {
    /// One after another along this axis.
    Line(usize),
    /// Each where it's aligned, over the others.
    Pile,
}

fn lays(node: &Node) -> Lays {
    match node.kind {
        Kind::Column => Lays::Line(1),
        Kind::Scroll => Lays::Line(scroll_axis(node).unwrap_or(1)),
        Kind::Row => Lays::Line(0),
        kind if kind.is_control() => Lays::Line(0),
        _ => Lays::Pile,
    }
}

/// The axis that `node` scrolls along, if it's a scroll.
pub(crate) fn scroll_axis(node: &Node) -> Option<usize> {
    match node.widget {
        Widget::Scroll { axis, .. } => Some(axis.min(1)),
        _ => None,
    }
}

/// Whether `node` is what holds an open drop-down's options.
fn opens(node: &Node) -> bool {
    matches!(node.role, Role::Part(Part::Options, _))
}

/// How far scroll `node` is scrolled, and the most it can be.
pub(crate) fn scrolled(node: &Node) -> Option<[f32; 2]> {
    match node.widget {
        // What isn't a number is the start.
        Widget::Scroll { at, most, .. } => Some(tame(Vec2::new(at, most)).into()),
        _ => None,
    }
}

/// How far scroll `node` is going to be scrolled.
pub(crate) fn scrolls_to(node: &Node) -> Option<f32> {
    match node.widget {
        Widget::Scroll { to, most, .. } => Some(tame(Vec2::new(to, most)).min_element()),
        _ => None,
    }
}

/// Whether `node` takes its place among its parent's children. A highlight, and the parts that show
/// a value or a caret, lie over them instead.
fn flows(node: &Node) -> bool {
    match node.role {
        Role::Written => true,
        Role::Highlight(_) => false,
        Role::Part(part, _) => !widgets::lies_over(part),
    }
}

/// What layout reads of a node along an axis, every number in range.
struct Side {
    size: Size,
    min: f32,
    max: f32,
    margin: [f32; 2],
    want: Want,
}

impl Side {
    fn of(tree: &Tree, i: usize, axis: usize) -> Self {
        let boxed = &tree.boxes[i];
        let max = boxed.max[axis];
        Self {
            size: widgets::size(tree, i, axis),
            min: length(boxed.min[axis]),
            max: if max.is_nan() {
                f32::INFINITY
            } else {
                max.max(0.0)
            },
            margin: ends(&boxed.margin, axis),
            want: tree.laid.wants[i][axis],
        }
    }

    /// `units` held to its `min` and `max`. `min` wins.
    fn held(&self, units: f32) -> f32 {
        units.min(self.max).max(self.min)
    }

    /// Where it goes in a room that starts at `at` and is `room` long: its start and its length.
    ///
    /// A fill takes all of the room, less its margin. One larger than the room goes past it, round
    /// the point that `align` puts it at.
    fn placed(&self, at: f32, room: f32, align: Align) -> [f32; 2] {
        let reach = (room - self.margin[0] - self.margin[1]).max(0.0);
        let long = self.held(match self.size {
            Size::Fit => self.want.in_room(reach),
            Size::Fixed(units) => length(units),
            Size::Fill(_) => reach.max(self.want.least),
            Size::Of(share) => fraction(share) * room,
        });
        let start = at + self.margin[0] + (reach - long) * align.share();
        [start, long]
    }
}

fn fraction(share: f32) -> f32 {
    match share.is_nan() {
        true => 0.0,
        false => share.clamp(0.0, 1.0),
    }
}

/// Step 6: writes `base` from the nodes' boxes and texts, in a view of `view` canvas units.
///
/// What a node asks for, from the children up:
///
/// - A text asks for its size, an image for its texture's, at a unit a pixel. An image with one
///   side given keeps its texture's shape.
/// - A row asks for its children side by side, a column for them one under another, with gaps. The
///   other way, and both ways in a stack, a node asks for its largest child's size.
/// - A text that wraps can do with its longest word, one with `lines` with nothing, a scroll with
///   nothing along it, and an image with nothing where it fills. So they give way where others
///   can't.
///
/// What it's given, from the parent down:
///
/// - A fit takes what it asks for, or the room there is, if it can do with less.
/// - A length is that length. A percentage is of the parent's whole room, gaps and margins in it.
/// - Along a row or a column, fills share what the others leave, none below what it can do with.
///   The other way, and in a stack, a fill takes all the room.
/// - `min` and `max` hold all of these. `min` wins over `max`.
/// - Room that nothing takes goes where the parent's `align` says. What's larger than its parent's
///   room goes past it.
///
/// What stays and what goes:
///
/// - `base` goes to `was` first, for nodes that were laid out before. A new view clears `was`, so
///   nothing glides as a window is resized.
/// - It reads a text's size and tracking from `shown`, which a transition may be moving.
/// - A node whose life is `Leaving` or `Gone` takes no room, unless it keeps it. A leaving one and
///   what's under it keep their `base`.
/// - Highlights' nodes are laid out in [`Highlight::rect`](crate::node::Highlight), which motion
///   moves, as [`settle`] does again each frame.
///
/// While a transition moves a text's size, everything is also laid out as it will be once the size
/// is there ([`Laid::ends`]).
pub(crate) fn lay_out(tree: &mut Tree, measure: &mut dyn Measure, view: Vec2) {
    let view = Vec2::new(length(view.x), length(view.y));
    begin(tree, view);
    let sizing = swap_sizes(tree);
    if sizing {
        pass(tree, measure);
        tree.laid.ends.clone_from(&tree.base);
        swap_sizes(tree);
    }
    pass(tree, measure);
    if !sizing {
        tree.laid.ends.clone_from(&tree.base);
    }
}

/// Swaps what's shown of each text's size and tracking with where it's going. False if each is
/// there.
fn swap_sizes(tree: &mut Tree) -> bool {
    let mut any = false;
    for (i, (shown, target)) in tree.shown.iter_mut().zip(&mut tree.target).enumerate() {
        let size = [shown.text_size, shown.text.tracking];
        let to = [target.text_size, target.text.tracking];
        if size != to && tree.laid.stands[i] != Stands::Out {
            any = true;
            [shown.text_size, shown.text.tracking] = to;
            [target.text_size, target.text.tracking] = size;
        }
    }
    any
}

/// Sizes and places everything for the texts as they show.
fn pass(tree: &mut Tree, measure: &mut dyn Measure) {
    let count = tree.nodes.len();
    tree.laid.selection_spans.clear();
    tree.laid.selection_ranges.clear();
    tree.laid.selection_ranges.resize(count, 0..0);
    for axis in 0..2 {
        for i in (0..count).rev() {
            if tree.laid.stands[i] != Stands::Out {
                tree.laid.wants[i][axis] = want(tree, measure, i, axis);
            }
        }
        for i in 0..count {
            if tree.nodes[i].parent.is_none() && tree.laid.stands[i] != Stands::Out {
                top(tree, i, axis);
            }
            give(tree, i, axis);
        }
    }
    for i in 0..count {
        if tree.laid.stands[i] != Stands::Out {
            widgets::place_caret(tree, measure, i);
        }
    }
}

/// Finds what's laid out, and keeps what the last layout found for `was` and for texts.
fn begin(tree: &mut Tree, view: Vec2) {
    let count = tree.nodes.len();
    let laid = &mut tree.laid;
    let resized = laid.view.is_some_and(|last| last != view);
    laid.view = Some(view);
    laid.stands.clear();
    laid.stands.resize(count, Stands::Out);
    laid.wants.clear();
    laid.wants.resize(count, [Want::default(); 2]);
    std::mem::swap(&mut tree.wrapped, &mut laid.before);
    tree.wrapped.clear();
    std::mem::swap(&mut tree.soft_breaks, &mut laid.before_soft);
    tree.soft_breaks.clear();
    for (i, node) in tree.nodes.iter().enumerate() {
        let prev_soft = std::mem::replace(&mut tree.line_soft[i], 0..0);
        tree.lines[i] = tree.lines[i].take().and_then(|lines| {
            let kept = laid.before.get(lines.start as usize..lines.end as usize)?;
            let range = append(&mut tree.wrapped, |into| into.push_str(kept));
            if let Some(soft) = laid
                .before_soft
                .get(prev_soft.start as usize..prev_soft.end as usize)
            {
                let start = tree.soft_breaks.len() as u32;
                tree.soft_breaks.extend_from_slice(soft);
                tree.line_soft[i] = start..tree.soft_breaks.len() as u32;
            }
            Some(range)
        });
        let above = node
            .parent
            .map_or(Stands::Shown, |above| laid.stands[above as usize]);
        let shows = match above {
            Stands::Out => false,
            // A highlight comes and goes by motion, in a place that motion gives it.
            Stands::Shown => {
                matches!(node.life, Life::Entering { .. } | Life::Alive)
                    || matches!(node.role, Role::Highlight(_))
            }
            Stands::Kept => node.visible,
        };
        laid.stands[i] = match above {
            Stands::Out => Stands::Out,
            _ if !(shows || node.keeps_room) || widgets::says_nothing(&tree.nodes, i) => {
                Stands::Out
            }
            Stands::Shown if shows => Stands::Shown,
            _ => Stands::Kept,
        };
        // One never laid out has no `base` yet, and may have a `was` that a rebuild carried.
        let had = tree.base[i] != Rect::default();
        if laid.stands[i] == Stands::Out && !matches!(node.life, Life::Leaving { .. }) {
            (tree.base[i], tree.was[i]) = (Rect::default(), None);
        } else if resized {
            tree.was[i] = None;
        } else if had {
            tree.was[i] = Some(tree.base[i]);
        }
        if !had && opens(node) {
            laid.options_at = 0.0;
        }
        if let Some(rect) = highlighted(&tree.highlights, node, i) {
            tree.base[i] = rect;
        }
    }
}

/// Where motion has the highlight whose top node is `node`, at `i`.
fn highlighted(highlights: &[Highlight], node: &Node, i: usize) -> Option<Rect> {
    let Role::Highlight(which) = node.role else {
        return None;
    };
    // Every node of a highlight has its role in some trees: only the top one has its place.
    let highlight = highlights.get(usize::from(which))?;
    (highlight.node as usize == i).then(|| Rect {
        at: distance(highlight.rect.at),
        size: distance(highlight.rect.size).max(Vec2::ZERO),
    })
}

/// Appends what `write` writes to `into`, and gives where it is.
fn append(into: &mut String, write: impl FnOnce(&mut String)) -> Range<u32> {
    let start = into.len() as u32;
    write(into);
    start..into.len() as u32
}

/// What node `i` asks for along `axis`. Its children's are known, and its width for its height.
fn want(tree: &mut Tree, measure: &mut dyn Measure, i: usize, axis: usize) -> Want {
    let content = match tree.nodes[i].kind {
        Kind::Text => text(tree, measure, i, axis),
        Kind::Image => {
            let want = Want::of(picture(tree, i, axis));
            match tree.boxes[i].size[axis] {
                Size::Fill(_) => Want { least: 0.0, ..want },
                _ => want,
            }
        }
        _ => {
            let held = held(tree, i, axis);
            widgets::content(tree, i, axis, held)
        }
    };
    let side = Side::of(tree, i, axis);
    let [before, after] = ends(&tree.boxes[i].padding, axis);
    let want = match side.size {
        Size::Fixed(units) => Want::of(length(units)),
        _ => Want {
            fit: content.fit + before + after,
            least: content.least + before + after,
        },
    };
    Want {
        fit: side.held(want.fit),
        least: side.held(want.least),
    }
}

/// What node `i`'s children ask for together along `axis`.
fn held(tree: &Tree, i: usize, axis: usize) -> Want {
    let node = &tree.nodes[i];
    let along = lays(node) == Lays::Line(axis);
    let mut all = Want::default();
    let mut count = 0_usize;
    for child in children(&tree.nodes, i) {
        if tree.laid.stands[child] == Stands::Out || !flows(&tree.nodes[child]) {
            continue;
        }
        let [before, after] = ends(&tree.boxes[child].margin, axis);
        let want = tree.laid.wants[child][axis];
        let want = Want {
            fit: want.fit + before + after,
            least: want.least + before + after,
        };
        all = match along {
            true => Want {
                fit: all.fit + want.fit,
                least: all.least + want.least,
            },
            false => all.max(want),
        };
        count += 1;
    }
    if along {
        let gaps = length(tree.boxes[i].gap) * count.saturating_sub(1) as f32;
        all.fit += gaps;
        all.least += gaps;
    }
    if scroll_axis(node) == Some(axis) {
        all.least = 0.0;
    }
    all
}

/// How long image `i` is along `axis`, its padding left out.
fn picture(tree: &Tree, i: usize, axis: usize) -> f32 {
    let Widget::Image { natural, .. } = tree.nodes[i].widget else {
        return 0.0;
    };
    let natural = tame(natural);
    // What its other side is, if that's known: heights come after widths.
    let other = match (axis, tree.boxes[i].size[1]) {
        (1, _) => Some(tree.base[i].size.x),
        (_, Size::Fixed(units)) => Some(Side::of(tree, i, 1).held(length(units))),
        _ => None,
    };
    match other {
        Some(other) if natural.cmpgt(Vec2::ZERO).all() => {
            let [before, after] = ends(&tree.boxes[i].padding, 1 - axis);
            let shaped = (other - before - after).max(0.0) * natural[axis] / natural[1 - axis];
            shaped.min(FAR)
        }
        _ => natural[axis],
    }
}

/// Puts top node `i` in the view along `axis`, in the middle without an anchor.
fn top(tree: &mut Tree, i: usize, axis: usize) {
    let view = tree.laid.view.unwrap_or_default()[axis];
    let side = Side::of(tree, i, axis);
    let anchor = tree.boxes[i].anchor.unwrap_or([Align::Center; 2])[axis];
    let [at, long] = match tree.nodes[i].role {
        // `settle` puts them by their drop-down, and they're at least as wide.
        Role::Part(Part::Options, _) => {
            let by =
                widgets::opens_by(tree, i, |at| tree.base.get(at).copied()).filter(|_| axis == 0);
            let wide = by.map_or(0.0, |by| by.size.x);
            [0.0, side.held(side.want.fit.max(wide)).min(view)]
        }
        _ => side.placed(0.0, view, anchor),
    };
    (tree.base[i].at[axis], tree.base[i].size[axis]) = (at, long);
}

/// Gives node `i`'s children their places along `axis`, in what it has of it.
fn give(tree: &mut Tree, i: usize, axis: usize) {
    if tree.laid.stands[i] == Stands::Out || first(&tree.nodes, i).is_none() {
        return;
    }
    let [before, after] = ends(&tree.boxes[i].padding, axis);
    let at = tree.base[i].at[axis] + before;
    let room = (tree.base[i].size[axis] - before - after).max(0.0);
    if lays(&tree.nodes[i]) == Lays::Line(axis) {
        line(tree, i, axis, [at, room]);
        return;
    }
    let align = widgets::align(tree, i)[axis];
    let types = widgets::types(tree, i);
    let mut next = first(&tree.nodes, i);
    while let Some(child) = next {
        next = following(&tree.nodes, i, child);
        if tree.laid.stands[child] == Stands::Out || !flows(&tree.nodes[child]) {
            continue;
        }
        let side = Side::of(tree, child, axis);
        let align = match tree.boxes[child].anchor {
            Some(anchor) => anchor[axis],
            None if types && side.want.fit > room => Align::Start,
            None => align,
        };
        let [at, long] = side.placed(at, room, align);
        (tree.base[child].at[axis], tree.base[child].size[axis]) = (at, long);
    }
}

/// Puts the children of row, column or scroll `i` one after another along `axis`, in a room that
/// starts at `start` and is `room` long.
fn line(tree: &mut Tree, i: usize, axis: usize, [start, room]: [f32; 2]) {
    // A scroll has all the room its children ask for, so none gives way.
    let scrolls = scroll_axis(&tree.nodes[i]).is_some();
    let floor = |side: &Side| match scrolls {
        true => side.want.fit,
        false => side.want.least,
    };
    let gap = length(tree.boxes[i].gap);
    let (mut used, mut floors, mut spares, mut count) = (0.0, 0.0, 0.0, 0_usize);
    for side in sides(tree, i, axis) {
        used += side.margin[0] + side.margin[1];
        match side.size {
            Size::Fill(_) => floors += floor(&side),
            Size::Fit => {
                used += floor(&side);
                spares += side.want.fit - floor(&side);
            }
            Size::Fixed(units) => used += side.held(length(units)),
            Size::Of(share) => used += side.held(fraction(share) * room),
        }
        count += 1;
    }
    used += gap * count.saturating_sub(1) as f32;
    // Fits that can give way all do by the same part of what they can.
    let kept = match spares > 0.0 {
        true => ((room - used - floors) / spares).clamp(0.0, 1.0),
        false => 1.0,
    };
    let each = share_out(room - used - spares * kept, || {
        sides(tree, i, axis).filter_map(|side| match side.size {
            Size::Fill(share) => Some(Filling {
                share: share_of(share),
                least: floor(&side),
                most: side.max,
            }),
            _ => None,
        })
    });
    let long = |side: &Side| match side.size {
        Size::Fit if kept == 1.0 => side.want.fit,
        Size::Fit => floor(side) + (side.want.fit - floor(side)) * kept,
        Size::Fixed(units) => side.held(length(units)),
        Size::Fill(share) => (each * share_of(share)).min(side.max).max(floor(side)),
        Size::Of(share) => side.held(fraction(share) * room),
    };
    let total: f32 = (sides(tree, i, axis))
        .map(|side| long(&side) + side.margin[0] + side.margin[1])
        .sum();
    let total = total + gap * count.saturating_sub(1) as f32;
    let past = (total - room).max(0.0);
    if opens(&tree.nodes[i]) {
        tree.laid.options_most = past;
    }
    if let Widget::Scroll { most, .. } = &mut tree.nodes[i].widget {
        *most = past;
    }
    // A scroll's children start at its start, however few they are.
    let align = match scrolls {
        true => Align::Start,
        false => widgets::align(tree, i)[axis],
    };
    let mut at = start + (room - total) * align.share();
    let mut next = first(&tree.nodes, i);
    while let Some(child) = next {
        next = following(&tree.nodes, i, child);
        if !lines_up(tree, child) {
            continue;
        }
        let side = Side::of(tree, child, axis);
        let long = long(&side);
        at += side.margin[0];
        (tree.base[child].at[axis], tree.base[child].size[axis]) = (at, long);
        at += long + side.margin[1] + gap;
    }
}

/// Whether `child` is laid out among its parent's children.
fn lines_up(tree: &Tree, child: usize) -> bool {
    tree.laid.stands[child] != Stands::Out && flows(&tree.nodes[child])
}

/// What layout reads of each of node `i`'s children that [line up](lines_up).
fn sides(tree: &Tree, i: usize, axis: usize) -> impl Iterator<Item = Side> + '_ {
    let children = children(&tree.nodes, i).filter(|&child| lines_up(tree, child));
    children.map(move |child| Side::of(tree, child, axis))
}

fn share_of(share: f32) -> f32 {
    match share.is_nan() {
        true => 1.0,
        false => share.clamp(0.001, MOST_UNITS),
    }
}

/// A node that fills, as its row or column shares out room.
struct Filling {
    share: f32,
    least: f32,
    most: f32,
}

impl Filling {
    /// What it takes at `each` units a share.
    fn takes(&self, each: f32) -> f32 {
        (each * self.share).min(self.most).max(self.least)
    }
}

/// How many units each share is, so that `fills` take `left` together.
///
/// None takes less than its least or more than its most, and the others share the rest. The answer
/// takes a set number of passes over them, however many of them are held.
fn share_out<I: Iterator<Item = Filling>>(left: f32, fills: impl Fn() -> I) -> f32 {
    let shares: f32 = fills().map(|fill| fill.share).sum();
    if shares <= 0.0 || left <= 0.0 {
        return 0.0;
    }
    let each = left / shares;
    let free = |fill: &Filling, each: f32| {
        (fill.least..=fill.most.max(fill.least)).contains(&(each * fill.share))
    };
    if fills().all(|fill| free(&fill, each)) {
        return each;
    }
    // They take more the more each share is, so halving finds which are held.
    let mut low = 0.0;
    let mut high = (fills().map(|fill| fill.most.min(left) / fill.share)).fold(0.0, f32::max);
    for _ in 0..40 {
        let middle = (low + high) / 2.0;
        let taken: f32 = fills().map(|fill| fill.takes(middle)).sum();
        match taken < left {
            true => low = middle,
            false => high = middle,
        }
    }
    let (mut rest, mut shares) = (left, 0.0);
    for fill in fills() {
        match free(&fill, high) {
            true => shares += fill.share,
            false => rest -= fill.takes(high),
        }
    }
    match shares > 0.0 && rest > 0.0 {
        true => rest / shares,
        false => high,
    }
}

/// What text is measured in, every number in range.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Face {
    pub(crate) font: FontId,
    pub(crate) size: f32,
    tracking: f32,
    line: f32,
}

impl Face {
    /// Node `i`'s, as it shows now.
    pub(crate) fn of(tree: &Tree, i: usize) -> Self {
        let look = &tree.shown[i];
        let ems = |ems: f32| if ems.is_finite() { ems } else { 0.0 };
        Self {
            font: tree.boxes[i].font,
            size: length(look.text_size),
            tracking: ems(look.text.tracking),
            line: ems(look.text.line),
        }
    }

    pub(crate) fn measure(&self, measure: &mut dyn Measure, text: &str) -> Vec2 {
        match self.size > 0.0 {
            true => tame(measure.measure(text, self.font, self.size, self.tracking, self.line)),
            false => Vec2::ZERO,
        }
    }

    fn measure_wrapped(&self, measure: &mut dyn Measure, text: &str, soft_breaks: &[u32]) -> Vec2 {
        match self.size > 0.0 {
            true => tame(measure.measure_wrapped(
                text,
                soft_breaks,
                self.font,
                self.size,
                self.tracking,
                self.line,
            )),
            false => Vec2::ZERO,
        }
    }

    fn wrap(&self, measure: &mut dyn Measure, text: &str, width: f32, into: &mut String) {
        match self.size > 0.0 {
            true => measure.wrap(text, self.font, self.size, self.tracking, width, into),
            false => into.push_str(text),
        }
    }

    /// How far across a line of text byte `at` is.
    pub(crate) fn caret(&self, measure: &mut dyn Measure, text: &str, at: usize) -> f32 {
        if self.size <= 0.0 {
            return 0.0;
        }
        let at = text.floor_char_boundary(at);
        let across = measure.caret(text, self.font, self.size, self.tracking, at);
        tame(Vec2::splat(across)).x
    }

    /// Appends the visual selection spans of bytes `range` in a single-line `text` to `into`.
    pub(crate) fn selection(
        &self,
        measure: &mut dyn Measure,
        text: &str,
        range: Range<usize>,
        into: &mut Vec<(f32, f32)>,
    ) {
        into.clear();
        if self.size <= 0.0 || range.start >= range.end {
            return;
        }
        let start = text.floor_char_boundary(range.start);
        let end = text.floor_char_boundary(range.end);
        if start >= end {
            return;
        }
        measure.selection(text, self.font, self.size, self.tracking, start..end, into);
        for (lo, hi) in into.iter_mut() {
            let lo_t = tame(Vec2::splat(*lo)).x;
            let hi_t = tame(Vec2::splat(*hi)).x;
            (*lo, *hi) = (lo_t.min(hi_t), lo_t.max(hi_t));
        }
        into.retain(|(lo, hi)| hi > lo);
    }
}

/// What node `i` says, no line broken.
pub(crate) fn said(tree: &Tree, i: usize) -> &str {
    let range = &tree.nodes[i].text;
    let text = tree.text.get(range.start as usize..range.end as usize);
    text.unwrap_or_default()
}

/// What node `i` draws of its text: its lines broken and cut as layout had them.
pub(crate) fn broken_text(tree: &Tree, i: usize) -> &str {
    let lines = tree.lines[i].as_ref();
    let lines = lines.and_then(|at| tree.wrapped.get(at.start as usize..at.end as usize));
    lines.unwrap_or_else(|| said(tree, i))
}

/// Soft-break byte offsets for node `i`'s wrapped text, relative to [`broken_text`].
pub(crate) fn soft_breaks(tree: &Tree, i: usize) -> &[u32] {
    let Some(range) = tree.line_soft.get(i) else {
        return &[];
    };
    tree.soft_breaks
        .get(range.start as usize..range.end as usize)
        .unwrap_or_default()
}

/// What text `i` asks for along `axis`, its padding left out.
fn text(tree: &mut Tree, measure: &mut dyn Measure, i: usize, axis: usize) -> Want {
    if axis == 1 {
        let [before, after] = ends(&tree.boxes[i].padding, 0);
        let room = (tree.base[i].size.x - before - after).max(0.0);
        return Want::of(broken(tree, measure, i, room));
    }
    read(tree, measure, i);
    let wide = tree.measured[i].natural.x;
    let least = match breaks(tree, i) {
        (true, _) => longest_word(tree, measure, i),
        (false, 0) => wide,
        (false, _) => 0.0,
    };
    Want {
        fit: wide.max(widgets::widest(tree, measure, i)),
        least,
    }
}

/// Whether text `i` breaks at spaces, and into how many lines at most, 0 for any number.
fn breaks(tree: &Tree, i: usize) -> (bool, u32) {
    match tree.nodes[i].widget {
        Widget::Text { wrap, most, .. } => (wrap, most),
        _ => (false, 0),
    }
}

/// Whether `text` has more than `most` lines of its own.
fn too_long(text: &str, most: u32) -> bool {
    most > 0 && text.split(['\n', '\u{2028}']).nth(most as usize).is_some()
}

/// Measures text `i`, unless it's as it was measured last.
fn read(tree: &mut Tree, measure: &mut dyn Measure, i: usize) {
    let face = Face::of(tree, i);
    let version = tree.nodes[i].text_version;
    let was = &tree.measured[i];
    let read_as = Face {
        font: was.font,
        size: was.size,
        tracking: was.tracking,
        line: was.line,
    };
    let broke = breaks(tree, i);
    if was.version != 0 && was.version == version && read_as == face && was.broke == broke {
        return;
    }
    let rtl = measure.right_to_left(said(tree, i));
    let mut shown = std::mem::take(&mut tree.laid.scratch);
    let natural = match said(tree, i) {
        text if too_long(text, broke.1) => {
            shown.clear();
            cut(
                &face,
                measure,
                text,
                None,
                broke.1,
                f32::INFINITY,
                &mut shown,
                None,
            );
            face.measure(measure, &shown)
        }
        text => face.measure(measure, text),
    };
    tree.laid.scratch = shown;
    tree.lines[i] = None;
    tree.line_soft[i] = 0..0;
    tree.measured[i] = Measured {
        version,
        font: face.font,
        size: face.size,
        tracking: face.tracking,
        line: face.line,
        within: f32::INFINITY,
        is: natural,
        broke,
        natural,
        rtl,
        ..Measured::default()
    };
}

/// How wide the longest word of text `i` is, measured once.
fn longest_word(tree: &mut Tree, measure: &mut dyn Measure, i: usize) -> f32 {
    let Measured { natural, word, .. } = tree.measured[i];
    if let Some(word) = word {
        return word;
    }
    let mut broken = std::mem::take(&mut tree.laid.scratch);
    let word = match said(tree, i) {
        text if text.contains(' ') => {
            let face = Face::of(tree, i);
            broken.clear();
            face.wrap(measure, text, 0.0, &mut broken);
            face.measure(measure, &broken).x.min(natural.x)
        }
        _ => natural.x,
    };
    tree.laid.scratch = broken;
    tree.measured[i].word = Some(word);
    word
}

/// Breaks text `i` at spaces to `room` units, if it wraps, and cuts what's past its most lines. It
/// gives its height.
///
/// One on its way to another size breaks as it will there, so that its words don't change lines as
/// it shrinks or grows. Nothing is asked of the host again while the text, its face and its room
/// stay.
fn broken(tree: &mut Tree, measure: &mut dyn Measure, i: usize, room: f32) -> f32 {
    let [size, to] = [tree.shown[i].text_size, tree.target[i].text_size].map(length);
    let room = match size != to && to > 0.0 {
        true => room * size / to,
        false => room,
    };
    let (wrap, most) = breaks(tree, i);
    let Measured {
        natural,
        within: was,
        ..
    } = tree.measured[i];
    let fits = natural.x <= room + SLACK;
    // Every room that it fits in is the same to it.
    let within = match fits || !wrap && most == 0 {
        true => f32::INFINITY,
        false => room,
    };
    if within == f32::INFINITY {
        (tree.measured[i].within, tree.measured[i].is) = (within, natural);
        if !too_long(said(tree, i), most) {
            tree.lines[i] = None;
            tree.line_soft[i] = 0..0;
            return natural.y;
        }
    }
    if was == within && tree.lines[i].is_some() {
        return tree.measured[i].is.y;
    }
    let face = Face::of(tree, i);
    let mut into = std::mem::take(&mut tree.wrapped);
    let mut soft_into = std::mem::take(&mut tree.soft_breaks);
    let mut broken = std::mem::take(&mut tree.laid.scratch);
    let text = said(tree, i);
    let soft_start = soft_into.len() as u32;
    let lines = append(&mut into, |into| {
        if most == 0 {
            let out_start = into.len();
            face.wrap(measure, text, within, into);
            let wrapped = &into[out_start..];
            let orig = text.as_bytes();
            for (b, &byte) in wrapped.as_bytes().iter().enumerate() {
                if byte == b'\n' && orig.get(b) != Some(&b'\n') {
                    soft_into.push(b as u32);
                }
            }
            return;
        }
        broken.clear();
        let did_wrap = wrap && !fits;
        match did_wrap {
            true => face.wrap(measure, text, within, &mut broken),
            false => broken.push_str(text),
        }
        cut(
            &face,
            measure,
            &broken,
            did_wrap.then_some(text),
            most,
            within,
            into,
            Some(&mut soft_into),
        );
    });
    let soft_range = soft_start..soft_into.len() as u32;
    // A rebuild may have dropped the lines of a text whose size it kept.
    if was != within && !fits {
        let soft = &soft_into[soft_range.start as usize..soft_range.end as usize];
        let is = face.measure_wrapped(measure, &into[lines.start as usize..], soft);
        (tree.measured[i].within, tree.measured[i].is) = (within, is);
    }
    (tree.wrapped, tree.soft_breaks, tree.laid.scratch) = (into, soft_into, broken);
    tree.lines[i] = Some(lines);
    tree.line_soft[i] = soft_range;
    tree.measured[i].is.y
}

/// What stands for the rest of a line that's cut.
const ELLIPSIS: &str = "\u{2026}";

/// Appends the first `most` lines of `text` to `into`. One wider than `width`, and the last if more
/// follow, ends in an ellipsis.
#[expect(
    clippy::too_many_arguments,
    reason = "internal layout helper threading optional soft-break tracking buffers"
)]
fn cut(
    face: &Face,
    measure: &mut dyn Measure,
    text: &str,
    orig: Option<&str>,
    most: u32,
    width: f32,
    into: &mut String,
    mut soft_out: Option<&mut Vec<u32>>,
) {
    let out_start = into.len();
    let dots = face.measure(measure, ELLIPSIS).x;
    let mut lines = text.split(['\n', '\u{2028}']);
    let mut src_pos = 0usize;
    for at in 0..most {
        let Some(line) = lines.next() else {
            return;
        };
        if at > 0 {
            let sep = src_pos;
            let delim = text[sep..]
                .chars()
                .next()
                .expect("split delimiter is present");
            src_pos += delim.len_utf8();
            if let Some(soft_out) = soft_out.as_deref_mut()
                && (delim == '\u{2028}'
                    || orig.is_some_and(|orig| orig.as_bytes().get(sep) != Some(&b'\n')))
            {
                soft_out.push((into.len() - out_start) as u32);
            }
            into.push('\n');
        }
        src_pos += line.len();
        let more = at + 1 == most && lines.clone().next().is_some();
        if !more && face.measure(measure, line).x <= width + SLACK {
            into.push_str(line);
            continue;
        }
        let room = width - dots + SLACK;
        if room < 0.0 {
            continue;
        }
        // The longest start that fits, measured as its own text: a caret's place isn't a start's
        // width in text that runs both ways.
        let (mut fits, mut over) = (0, line.len() + 1);
        while over - fits > 1 {
            let middle = line.floor_char_boundary((fits + over) / 2).max(fits + 1);
            let middle = (middle..over).find(|&at| line.is_char_boundary(at));
            match middle {
                Some(at) if face.measure(measure, &line[..at]).x <= room => fits = at,
                Some(at) => over = at,
                None => break,
            }
        }
        into.push_str(line[..fits].trim_end_matches(' '));
        into.push_str(ELLIPSIS);
    }
}

/// The accumulated scale of what's above `node`, or `1.0` for a root node.
pub(crate) fn scale_above(tree: &Tree, node: usize) -> f32 {
    tree.nodes[node]
        .parent
        .map_or(1.0, |above| tree.scales[above as usize])
}

/// How far what's above `node` has moved it, in `base` units before its parent's scale: scrolls,
/// glides, offsets, and scales above it. For open options, how far they are from where layout had
/// them.
///
/// The leaving tree has none of what's above, and carries [`scale_above`] on its departure root.
/// Shifting each leaving node's `base` by this vector preserves both its exact position and size.
pub(crate) fn moved_above(tree: &Tree, node: usize) -> Vec2 {
    let base = tree.base[node];
    let Some(above) = tree.nodes[node].parent.map(|above| above as usize) else {
        let by = widgets::opens_by(tree, node, |at| tree.rects.get(at).copied());
        let opened = by.and_then(|by| widgets::opened(tree, node, by));
        return opened.map_or(Vec2::ZERO, |at| at - base.at);
    };
    let settled = tree.laid.settled.get(above);
    settled.map_or(Vec2::ZERO, |settled| {
        let scale = tree.scales[above];
        if scale > 1e-6 {
            settled.inner_shift / scale
        } else {
            Vec2::ZERO
        }
    })
}

/// `units` rounded to a whole number of pixels, `pixel` to a unit.
///
/// Edges that meet are sums that differ in their last bits, and many are at half a pixel. So the
/// point that rounds up is a little past the half, where few are.
fn snapped(units: Vec2, pixel: f32) -> Vec2 {
    // By `f32`'s floor, an instruction. glam's calls libm's.
    let Vec2 { x, y } = units * pixel + 0.4871;
    Vec2::new(x.floor(), y.floor()) / pixel
}

/// `rect` with its edges on pixels. What has a width or a height keeps a pixel of it at least.
pub(crate) fn on_pixels(rect: Rect, pixel: f32) -> Rect {
    let at = snapped(rect.at, pixel);
    let size = snapped(rect.end(), pixel) - at;
    let seen = rect.size.cmpgt(Vec2::splat(SLACK));
    let least = Vec2::select(seen, Vec2::splat(1.0 / pixel), Vec2::ZERO);
    Rect {
        at,
        size: size.max(least),
    }
}

/// `now`, moved by as much as `rest` moves to be at `on`, its place on pixels.
///
/// So what moves goes smoothly and, as `now` comes to `rest`, lands on pixels without a jump. Two
/// nodes that move together stay as far apart as they'll rest. What's still small is sized by as
/// much less.
pub(crate) fn landing(now: Rect, rest: Rect, on: Rect) -> Rect {
    let grown = now.size / rest.size.max(Vec2::splat(SLACK));
    Rect {
        at: now.at + (on.at - rest.at),
        size: (now.size + (on.size - rest.size) * grown.min(Vec2::ONE)).max(Vec2::ZERO),
    }
}

/// A number of pixels in a unit that places can be divided by.
pub(crate) fn pixels(pixel: f32) -> f32 {
    match pixel.is_finite() && pixel > 1e-3 {
        true => pixel.min(1e3),
        false => 1.0,
    }
}

/// Writes `rects`, `clips`, `scales` and `opacities` from `base`, with scrolls, glides, offsets and
/// scales. `pixel` is the view's pixels in a unit.
///
/// - Edges are rounded to pixels where nothing moves. What moves keeps the fractions of a pixel of
///   its way, offset as it'll be at its end ([`landing`]).
/// - It runs in each frame that something moves in, on the tree and on the leaving one. It measures
///   nothing.
/// - A scale is about the node's middle.
/// - A scroll's children move together, so a scroll lays nothing out.
/// - It puts the parts that show a value where the value has them, a highlight's nodes in its
///   rectangle, and an open drop-down's options by the drop-down.
/// - A node without a parent keeps the clip it has: none in the tree, and in the leaving one what
///   clipped it as it left.
pub(crate) fn settle(tree: &mut Tree, pixel: f32) {
    settle_with_roots(tree, pixel, false);
}

/// Settles the leaving tree, applying each active departure's inherited parent scale to its root.
pub(crate) fn settle_leaving(tree: &mut Tree, departures: &[Leaving], pixel: f32) {
    let count = tree.nodes.len();
    tree.laid.root_scales.clear();
    tree.laid.root_scales.resize(count, 1.0);
    for departure in departures {
        if !departure.done && (departure.first as usize) < count {
            tree.laid.root_scales[departure.first as usize] = departure.scale;
        }
    }
    settle_with_roots(tree, pixel, true);
}

/// Transforms a single visual selection `span` (in `base` coordinates) of `Part::Selection` node
/// `i` into settled canvas coordinates, matching [`settle`].
pub(crate) fn settle_selection_span(tree: &Tree, i: usize, span: Rect, pixel: f32) -> Rect {
    let pixel = pixels(pixel);
    let scale = tree.scales[i];
    let settled = tree.laid.settled[i];
    let moved = |rect: Rect, scale: f32, shift: Vec2| Rect {
        at: rect.at * scale + shift,
        size: rect.size * scale,
    };
    let now = moved(span, scale, settled.shift);
    if settled.still {
        return on_pixels(now, pixel);
    }
    let rest = moved(span, settled.rest_scale, settled.rest_shift);
    landing(now, rest, on_pixels(rest, pixel))
}

fn settle_with_roots(tree: &mut Tree, pixel: f32, use_roots: bool) {
    let _zone = gg_core::zone!("ui settle");
    let pixel = pixels(pixel);
    let count = tree.nodes.len();
    // The leaving tree is never laid out. What's in it stays where it left from.
    if tree.laid.view.is_none() || tree.laid.ends.len() != count {
        tree.laid.ends.clone_from(&tree.base);
    }
    // Each node reads only those before it.
    tree.laid.settled.resize(count, Settled::default());
    for i in 0..count {
        arrange(tree, i);
        let node = &tree.nodes[i];
        let look = &tree.shown[i];
        let root_scale = if use_roots {
            tree.laid.root_scales[i]
        } else {
            1.0
        };
        let (mut scale, mut shift, mut opacity) = (root_scale, Vec2::ZERO, 1.0);
        let (mut rest_scale, mut rest_shift) = (root_scale, Vec2::ZERO);
        let (mut still, mut fades, mut clip) = (true, None, tree.clips[i]);
        if let Some(above) = node.parent.map(|above| above as usize) {
            let settled = &tree.laid.settled[above];
            (scale, opacity) = (tree.scales[above], tree.opacities[above]);
            rest_scale = settled.rest_scale;
            // A scroll's bar stays where the scroll is.
            (shift, rest_shift, still, fades, clip) = match node.role {
                Role::Part(Part::Bar, _) => (
                    settled.shift,
                    settled.rest_shift,
                    settled.still,
                    settled.fades,
                    tree.clips[above],
                ),
                _ => (
                    settled.inner_shift,
                    settled.inner_rest_shift,
                    settled.inner_still,
                    settled.inner_fades,
                    settled.inner_clip,
                ),
            };
        }
        let (base, end) = (tree.base[i], tree.laid.ends[i]);
        if let Some(dropdown) = node.control.filter(|_| opens(node)) {
            let goes = |by: Option<Rect>| by.and_then(|by| widgets::opened(tree, i, by));
            if let Some(at) = goes(widgets::opens_by(tree, i, |at| Some(tree.rects[at]))) {
                shift = at - base.at;
                still = tree.laid.settled[dropdown as usize].still;
            }
            let rests = |at: usize| Some(tree.laid.settled[at].rest);
            if let Some(at) = goes(widgets::opens_by(tree, i, rests)) {
                rest_shift = at - end.at;
            }
        }
        let grows = |look: &Look| match look.scale.is_nan() {
            true => 1.0,
            false => look.scale.clamp(0.0, 100.0),
        };
        let own = grows(look);
        let by = distance(tree.glide[i]) + distance(look.offset);
        shift += scale * (base.middle() * (1.0 - own) + by);
        scale = (scale * own).min(MOST_SCALE);
        let target = &tree.target[i];
        let own = grows(target);
        rest_shift += rest_scale * (end.middle() * (1.0 - own) + distance(target.offset));
        rest_scale = (rest_scale * own).min(MOST_SCALE);
        still = still && rests(tree, i);
        opacity *= fraction(look.opacity);
        let moved = |rect: Rect, scale: f32, shift: Vec2| Rect {
            at: rect.at * scale + shift,
            size: rect.size * scale,
        };
        let on = |rect: Rect| match node.role {
            // It's the same size wherever it is.
            Role::Part(Part::Knob | Part::Caret, _) => Rect {
                at: snapped(rect.at, pixel),
                size: snapped(rect.size, pixel).max(Vec2::splat(1.0 / pixel)),
            },
            _ => on_pixels(rect, pixel),
        };
        // Where what's at `base` now and will be at `end` is, and where that will be.
        let placed = |base: Rect, end: Rect, on: &dyn Fn(Rect) -> Rect| {
            let now = moved(base, scale, shift);
            if still {
                let now = on(now);
                return (now, now);
            }
            let rest = moved(end, rest_scale, rest_shift);
            let landed = on(rest);
            (landing(now, rest, landed), landed)
        };
        let (rect, rest) = placed(base, end, &on);
        tree.rects[i] = rect;
        let mut settled = Settled {
            shift,
            still,
            fades,
            rest,
            rest_scale: if still { scale } else { rest_scale },
            rest_shift: if still { shift } else { rest_shift },
            inner_shift: shift,
            inner_rest_shift: if still { shift } else { rest_shift },
            inner_still: still,
            inner_fades: fades,
            inner_clip: clip,
        };
        let opens = opens(node);
        if tree.boxes[i].clips || opens || widgets::types(tree, i) {
            let padding = lengths(&tree.boxes[i].padding);
            let (room, _) = placed(base.inside(padding), end.inside(padding), &|rect| {
                on_pixels(rect, pixel)
            });
            settled.inner_clip = Some(clip.map_or(room, |clip| room.within(clip)));
        }
        if let (Widget::Scroll { at, to, fade, .. }, Some([gone, _]), Some(goes)) =
            (&node.widget, scrolled(node), scrolls_to(node))
        {
            let axis = scroll_axis(node).unwrap_or(1);
            settled.inner_shift[axis] -= gone * scale;
            settled.inner_rest_shift[axis] -= goes * settled.rest_scale;
            settled.inner_still &= (at - to).abs() < REST;
            if *fade > 0.0 {
                settled.inner_fades = Some(i as u32);
            }
        }
        if opens {
            tree.laid.options_at = widgets::scroll_options(tree, i);
            settled.inner_shift.y -= tree.laid.options_at * scale;
            settled.inner_rest_shift.y -= tree.laid.options_at * settled.rest_scale;
        }
        let past = widgets::typed_past(tree, i);
        settled.inner_shift.x -= past * scale;
        settled.inner_rest_shift.x -= past * settled.rest_scale;
        tree.laid.settled[i] = settled;
        (tree.clips[i], tree.scales[i], tree.opacities[i]) = (clip, scale, opacity);
    }
}

/// Puts node `i` where motion has it, and where it will, before anything in it settles, if motion
/// has a say.
fn arrange(tree: &mut Tree, i: usize) {
    if let Some(rect) = highlighted(&tree.highlights, &tree.nodes[i], i) {
        let end = highlights_end(tree, i).unwrap_or(rect);
        let there = tree.base[i] == rect && tree.laid.ends[i] == end;
        if there || tree.laid.stands.len() != tree.nodes.len() {
            return;
        }
        fill(tree, i, end);
        let inside = i..tree.nodes[i].end as usize;
        tree.laid.ends[inside.clone()].copy_from_slice(&tree.base[inside]);
        fill(tree, i, rect);
    }
    widgets::place(tree, i);
}

/// Puts node `i` at `rect`, and what's in it where that has it.
fn fill(tree: &mut Tree, i: usize, rect: Rect) {
    tree.base[i] = rect;
    for axis in 0..2 {
        for inside in i..tree.nodes[i].end as usize {
            give(tree, inside, axis);
        }
    }
}

/// Where the highlight whose top node is `i` is going: its child's place, scrolled as that will be.
fn highlights_end(tree: &Tree, i: usize) -> Option<Rect> {
    let highlight = (tree.highlights.iter()).find(|highlight| highlight.node as usize == i)?;
    let child = highlight.child?;
    let mut end = *tree.laid.ends.get(child as usize)?;
    let mut above = Some(child);
    while let Some(i) = above.filter(|&i| i != highlight.of) {
        let node = &tree.nodes[i as usize];
        if let (Some(axis), Some(goes)) = (scroll_axis(node), scrolls_to(node)) {
            end.at[axis] -= goes;
        }
        above = node.parent;
    }
    Some(end)
}

/// Whether node `i` is where it's going: neither its place and size, its glide, its offset nor its
/// scale is on its way.
fn rests(tree: &Tree, i: usize) -> bool {
    let (shown, target) = (&tree.shown[i], &tree.target[i]);
    let near = |a: Vec2, b: Vec2| (a - b).abs().cmplt(Vec2::splat(REST)).all();
    let (base, end) = (tree.base[i], tree.laid.ends[i]);
    near(base.at, end.at)
        && near(base.size, end.size)
        && near(tree.glide[i], Vec2::ZERO)
        && near(shown.offset, target.offset)
        && (shown.scale - target.scale).abs() < REST
}

#[cfg(test)]
mod tests;
