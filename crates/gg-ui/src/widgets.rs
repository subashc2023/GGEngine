//! The nodes that widgets are made of besides what a file writes: switches, tracks, arrows.
//!
//! [`parts`] is the table of them, which a rebuild makes and `part` blocks name. The rest is how
//! each is sized and placed where it isn't like any other node. What its style gives comes first.
//!
//! | Part | Without a size of its style's | Where it goes |
//! |---|---|---|
//! | the box of them all | its parts', or the rest of a widget that holds nothing else | a child |
//! | `switch` | 1.8 by 1 ems | in the box |
//! | `track` of a slider | 240 units, or what the box has, by 0.15 ems | in the box |
//! | `track` of a bar | the bar, which fits to 240 units by 0.3 ems | in the bar's middle |
//! | `filled`, `fill`, `trail` | the track's height | from the track's start to the value |
//! | `knob` of a slider | 0.65 ems | its middle at the value, from the track's start to its end |
//! | `knob` of a toggle | 0.7 of the switch's height | in the switch, as far from each end |
//! | `value` | the widest option's width, so arrows stay where they are | in the box |
//! | `caret` | 3 units by a line | before the character it's at |
//! | `selection` | a line's height | from the caret to the selection's other end |
//! | `bar` of a scroll | 6 units | at the scroll's far edge, as far along as it's scrolled |
//! | `options` | what it goes by ([`opens_by`]) at least | by that, in the view ([`opened`]) |
//!
//! Ems are of the widget's own text size. A widget's own text takes the room that its other
//! children leave, so its parts are at its end. What's typed in a field has the room there is, or 7
//! ems where another child of the field takes that: a label in a row of settings.

use gg_core::math::Vec2;

use crate::host::{Align, Measure, Rect};
use crate::layout::{
    Face, Want, children, length, lengths, said, scroll_axis, scrolled, scrolls_to,
};
use crate::node::{Kind, Node, Part, Role, Size, States, Tree, Widget, hash, mix};
use crate::template::cased;

/// A node of a widget's own, and those in it.
#[derive(Debug, PartialEq)]
pub(crate) struct PartNode {
    pub(crate) part: Part,
    /// Tells apart parts of one name: a stepper's arrows are 0 and 1.
    pub(crate) nth: u16,
    pub(crate) kind: Kind,
    /// What it says, unless its widget gives it text: a value, what's typed, a hint, a prompt's
    /// key.
    pub(crate) says: &'static str,
    pub(crate) inside: &'static [Self],
}

/// A part by its name: its kind and the parts in it, or its `nth` and what it says.
macro_rules! part {
    ($part:ident $kind:ident $($inside:expr),*) => {
        PartNode {
            part: Part::$part,
            nth: 0,
            kind: Kind::$kind,
            says: "",
            inside: &[$($inside),*],
        }
    };
    ($part:ident($nth:literal) $says:literal) => {
        PartNode {
            part: Part::$part,
            nth: $nth,
            kind: Kind::Text,
            says: $says,
            inside: &[],
        }
    };
}

/// The nodes that a `kind` has of its own, after its children, or before with `parts: first`.
///
/// Besides them, a control with a string has a [`Part::Label`] as its first child. An open
/// drop-down's options are at the end of the tree, so they draw over everything:
/// [`OPTIONS`], with a [`Part::Option`] in it for each, `nth` its place.
pub(crate) fn parts(kind: Kind) -> &'static [PartNode] {
    match kind {
        Kind::Toggle => &[part!(Own Stack part!(Switch Stack part!(Knob Stack)))],
        Kind::Slider => &[part!(Own Stack
            part!(Track Stack),
            part!(Filled Stack),
            part!(Knob Stack)
        )],
        Kind::Stepper => &[part!(Own Row
            part!(Arrow(0) "\u{2039}"),
            part!(Value Text),
            part!(Arrow(1) "\u{203a}")
        )],
        Kind::Dropdown => &[part!(Own Row part!(Value Text), part!(Arrow(0) "\u{2193}"))],
        Kind::Field => &[part!(Own Stack
            part!(Selection Stack),
            part!(Hint Text),
            part!(Label Text),
            part!(Caret Stack)
        )],
        Kind::Bar => &[part!(Track Stack), part!(Trail Stack), part!(Fill Stack)],
        Kind::Scroll => &[part!(Bar Stack)],
        // Its keys as on a keyboard, by their places in a `Legend::Keys`.
        Kind::Prompt => &[
            part!(Cap Text),
            part!(Icon Text),
            part!(Keys Row
                part!(Key(1) ""),
                part!(Keys Column part!(Key(0) ""), part!(Key(2) "")),
                part!(Key(3) "")
            ),
        ],
        Kind::Row
        | Kind::Column
        | Kind::Stack
        | Kind::Text
        | Kind::Image
        | Kind::Spacer
        | Kind::Area
        | Kind::Button => &[],
    }
}

/// How far `widget`'s value is from its least to its most, from 0 to 1: what its
/// [`Share`](Widget::Share) parts go to. `None` for a widget without such parts.
pub(crate) fn share(widget: &Widget) -> Option<f32> {
    match *widget {
        Widget::Bar { value } => Some(value.clamp(0.0, 1.0)),
        Widget::Toggle { on } => Some(if on { 1.0 } else { 0.0 }),
        Widget::Slider {
            min, max, value, ..
        } => Some(((value - min) / (max - min).max(1e-6)).clamp(0.0, 1.0)),
        _ => None,
    }
}

/// Whether `part` of a `kind` shows the [`share`] of its widget's value.
pub(crate) fn shares(kind: Kind, part: Part) -> bool {
    match kind {
        Kind::Bar => matches!(part, Part::Fill | Part::Trail),
        Kind::Slider => matches!(part, Part::Filled | Part::Knob),
        Kind::Toggle => part == Part::Knob,
        _ => false,
    }
}

/// What holds an open drop-down's options. Its `control` is the drop-down, which layout puts it by.
pub(crate) const OPTIONS: PartNode = part!(Options Column);

/// A toggle's switch, in ems.
const SWITCH: [f32; 2] = [1.8, 1.0];

/// How long a slider's or a bar's track is, in canvas units, and how thick each is, in ems.
const TRACK: f32 = 240.0;
const SLIDER: f32 = 0.15;
const BAR: f32 = 0.3;

/// A knob: a slider's, in ems, and a toggle's, in its switch's height.
const KNOB: f32 = 0.65;
const SWITCH_KNOB: f32 = 0.7;

/// How wide a text field fits, by itself and beside a label that fills its row, in ems. The second
/// is the library's tracks' and values', so that rows' values start in one line.
const FIELD: f32 = 10.0;
const FIELD_IN_ROW: f32 = 7.0;

/// How thick a text field's caret is, in canvas units.
const CARET: f32 = 3.0;

/// How thick a scroll's bar is, and the least it's long, in canvas units.
const THUMB: f32 = 6.0;
const SHORTEST: f32 = 24.0;

/// Whether `part` lies over its siblings instead of taking a place among them.
pub(crate) fn lies_over(part: Part) -> bool {
    matches!(
        part,
        Part::Filled
            | Part::Fill
            | Part::Trail
            | Part::Knob
            | Part::Bar
            | Part::Caret
            | Part::Selection
    )
}

/// Whether node `i` is a prompt's cap, icon or key with nothing on it, or holds only such keys. It
/// takes no room and draws nothing.
///
/// A prompt shows only one of the three, by how the host writes it, and none for an action bound to
/// nothing.
pub(crate) fn says_nothing(nodes: &[Node], i: usize) -> bool {
    let node = &nodes[i];
    match node.role {
        Role::Part(Part::Cap | Part::Icon | Part::Key, _) => node.text.is_empty(),
        Role::Part(Part::Keys, _) => (nodes[i + 1..node.end as usize].iter())
            .all(|inside| inside.kind != Kind::Text || inside.text.is_empty()),
        _ => false,
    }
}

/// The widget that node `i` is a part of.
fn owner(nodes: &[Node], mut i: usize) -> Option<usize> {
    while let Role::Part(..) = nodes[i].role {
        i = nodes[i].parent? as usize;
    }
    Some(i)
}

/// The text size of the widget that node `i` is a part of.
fn em(tree: &Tree, i: usize) -> f32 {
    let owner = owner(&tree.nodes, i).unwrap_or(i);
    length(tree.shown[owner].text_size)
}

/// The kind of node `i`'s parent.
fn parent_kind(tree: &Tree, i: usize) -> Option<Kind> {
    let parent = tree.nodes[i].parent?;
    Some(tree.nodes[parent as usize].kind)
}

/// The child of node `i` that is `part`.
fn child(tree: &Tree, i: usize, part: Part) -> Option<usize> {
    let is = |&child: &usize| matches!(tree.nodes[child].role, Role::Part(of, _) if of == part);
    children(&tree.nodes, i).find(is)
}

/// Node `i`'s size along `axis`: its style's, or what a part is where its style doesn't say.
pub(crate) fn size(tree: &Tree, i: usize, axis: usize) -> Size {
    let given = tree.boxes[i].size[axis];
    let Role::Part(part, _) = tree.nodes[i].role else {
        return given;
    };
    let all = Size::Fill(1.0);
    match (part, axis, given) {
        (Part::Own, ..) => box_size(tree, i, axis),
        (Part::Label, 0, _) => match parent_kind(tree, i) {
            Some(kind) if kind.is_control() && kind != Kind::Button => all,
            _ => given,
        },
        (Part::Track, _, Size::Fit) if parent_kind(tree, i) == Some(Kind::Bar) => all,
        // The box has the share of the widget that the part asks for, so the part has all of it.
        (Part::Track | Part::Value, 0, Size::Fit | Size::Of(_)) => all,
        (Part::Switch, 0, Size::Of(_)) => all,
        (Part::Option, 0, Size::Fit) => all,
        _ => given,
    }
}

/// The size of `i`, the box that a widget's parts are in, along `axis`.
fn box_size(tree: &Tree, i: usize, axis: usize) -> Size {
    let widget = match tree.nodes[i].parent {
        Some(widget) if axis == 0 => widget as usize,
        _ => return Size::Fit,
    };
    let kind = tree.nodes[widget].kind;
    if kind == Kind::Field {
        return match filled_beside(tree, i) {
            true => Size::Fit,
            false => Size::Fill(1.0),
        };
    }
    let main = [Part::Track, Part::Value, Part::Switch];
    let main = main.into_iter().find_map(|part| child(tree, i, part));
    let alone = i == widget + 1 && tree.nodes[i].end == tree.nodes[widget].end;
    match main.map_or(Size::Fit, |main| tree.boxes[main].size[0]) {
        Size::Fit if alone && kind != Kind::Toggle => Size::Fill(1.0),
        Size::Fit | Size::Fixed(_) => Size::Fit,
        shared => shared,
    }
}

/// Whether another child of the widget whose parts are in box `i` takes the room there is.
fn filled_beside(tree: &Tree, i: usize) -> bool {
    let fills = |child: usize| matches!(tree.boxes[child].size[0], Size::Fill(_));
    let widget = tree.nodes[i].parent;
    widget.is_some_and(|widget| {
        children(&tree.nodes, widget as usize).any(|child| child != i && fills(child))
    })
}

/// What node `i` holds along `axis`, where its children ask for `held`.
pub(crate) fn content(tree: &Tree, i: usize, axis: usize, held: Want) -> Want {
    let Role::Part(part, _) = tree.nodes[i].role else {
        return held;
    };
    let gives_way = |fit: f32| Want { fit, least: 0.0 };
    match (part, parent_kind(tree, i)) {
        (Part::Switch, _) => Want::of(SWITCH[axis] * em(tree, i)),
        (Part::Track, Some(Kind::Bar)) => gives_way([TRACK, BAR * em(tree, i)][axis]),
        (Part::Track, _) if axis == 0 => gives_way(TRACK),
        (Part::Track, _) => Want::of(SLIDER * em(tree, i)),
        (Part::Own, Some(Kind::Field)) if axis == 0 => {
            let ems = match filled_beside(tree, i) {
                true => FIELD_IN_ROW,
                false => FIELD,
            };
            gives_way(ems * em(tree, i))
        }
        (Part::Own, Some(Kind::Slider)) if axis == 1 => {
            let knob = child(tree, i, Part::Knob);
            let knob = knob.map_or(0.0, |knob| sized(tree, knob, KNOB * em(tree, i)).y);
            held.max(Want::of(knob))
        }
        _ => held,
    }
}

/// Where node `i` puts its children.
///
/// What's typed in a field is as wide as it is, so its `text.align` says where it goes, and the
/// hint with it.
pub(crate) fn align(tree: &Tree, i: usize) -> [Align; 2] {
    match tree.nodes[i].role {
        Role::Part(Part::Own, _) => {
            let typed = child(tree, i, Part::Label).filter(|_| types(tree, i));
            let across = typed.map_or(Align::Start, |typed| tree.boxes[typed].text_align);
            [across, Align::Center]
        }
        Role::Part(Part::Options, _) => [Align::Start; 2],
        _ if tree.nodes[i].kind == Kind::Bar => [Align::Start, Align::Center],
        _ => tree.boxes[i].align,
    }
}

/// Part `i`'s lengths, or `other` where its style gives none.
fn sized(tree: &Tree, i: usize, other: f32) -> Vec2 {
    let one = |axis: usize| match tree.boxes[i].size[axis] {
        Size::Fixed(units) => length(units),
        _ => other,
    };
    Vec2::new(one(0), one(1))
}

/// How wide the widest option is of the stepper or drop-down that node `i` shows the value of.
///
/// They're measured again only as one changes, or what they're written in.
pub(crate) fn widest(tree: &mut Tree, measure: &mut dyn Measure, i: usize) -> f32 {
    let node = &tree.nodes[i];
    let (Role::Part(Part::Value, _), Some(control)) = (node.role, node.control) else {
        return 0.0;
    };
    let Widget::Choice { options, .. } = &tree.nodes[control as usize].widget else {
        return 0.0;
    };
    let options = (tree.options).get(options.start as usize..options.end as usize);
    let options = options.unwrap_or_default().iter().map(|text| {
        let text = tree.text.get(text.start as usize..text.end as usize);
        text.unwrap_or_default()
    });
    let case = tree.boxes[i].case;
    let mark = (options.clone()).fold(case as u64 + 1, |mark, text| mix(mark, hash(text)));
    let (known, mut wide) = tree.measured[i].options;
    if known != mark {
        let face = Face::of(tree, i);
        let mut as_drawn = std::mem::take(&mut tree.laid.scratch);
        wide = options.fold(0.0, |wide: f32, text| {
            as_drawn.clear();
            cased(text, case, &mut as_drawn);
            wide.max(face.measure(measure, &as_drawn).x)
        });
        tree.laid.scratch = as_drawn;
        tree.measured[i].options = (mark, wide);
    }
    wide
}

/// Whether node `i` is the box that a text field's text is in. It clips it, and what's too wide for
/// it starts at its left.
pub(crate) fn types(tree: &Tree, i: usize) -> bool {
    matches!(tree.nodes[i].role, Role::Part(Part::Own, _))
        && parent_kind(tree, i) == Some(Kind::Field)
}

/// The text field whose text is in node `i`, if it has the focus.
fn typing(tree: &Tree, i: usize) -> Option<&Node> {
    let field = tree.nodes[i].parent.filter(|_| types(tree, i))?;
    let field = &tree.nodes[field as usize];
    field.states.has(States::FOCUS).then_some(field)
}

/// How far the text in node `i` is scrolled to the left, so its field's caret shows. A field
/// without the focus shows its text's start.
pub(crate) fn typed_past(tree: &Tree, i: usize) -> f32 {
    match typing(tree, i).map(|field| &field.widget) {
        Some(Widget::Field { scroll, .. }) => length(*scroll),
        _ => 0.0,
    }
}

/// Puts the caret and the selection of the field whose text is in node `i`, and scrolls the text as
/// little as shows the caret.
pub(crate) fn place_caret(tree: &mut Tree, measure: &mut dyn Measure, i: usize) {
    let Some(field) = tree.nodes[i].parent.filter(|_| types(tree, i)) else {
        return;
    };
    let field = field as usize;
    let (Widget::Field { caret, from, .. }, Some(label)) =
        (&tree.nodes[field].widget, child(tree, i, Part::Label))
    else {
        return;
    };
    let face = Face::of(tree, label);
    let (caret_byte, from_byte) = (*caret as usize, *from as usize);
    let at = face.caret(measure, said(tree, label), caret_byte);
    let wide = tree.measured[label].natural.x.max(at);
    let label_rect = tree.base[label];
    let start = label_rect.at.x - tree.base[i].at.x;
    let mut thick = CARET;
    if let Some(caret) = child(tree, i, Part::Caret) {
        let mut size = sized(tree, caret, CARET);
        if !matches!(tree.boxes[caret].size[1], Size::Fixed(_)) {
            size.y = label_rect.size.y;
        }
        thick = size.x;
        tree.base[caret] = Rect {
            at: Vec2::new(label_rect.at.x + at, label_rect.middle().y - size.y / 2.0),
            size,
        };
    }
    if let Some(selection) = child(tree, i, Part::Selection) {
        let tall = sized(tree, selection, label_rect.size.y).y;
        let y = label_rect.middle().y - tall / 2.0;
        let mut scratch = std::mem::take(&mut tree.laid.selection_scratch);
        let (lo, hi) = (caret_byte.min(from_byte), caret_byte.max(from_byte));
        face.selection(measure, said(tree, label), lo..hi, &mut scratch);
        let span_start = tree.laid.selection_spans.len() as u32;
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        for &(s0, s1) in &scratch {
            let x0 = label_rect.at.x + s0;
            let x1 = label_rect.at.x + s1;
            min_x = min_x.min(x0);
            max_x = max_x.max(x1);
            tree.laid.selection_spans.push(Rect {
                at: Vec2::new(x0, y),
                size: Vec2::new(x1 - x0, tall),
            });
        }
        let span_end = tree.laid.selection_spans.len() as u32;
        tree.laid.selection_ranges[selection] = span_start..span_end;
        tree.laid.selection_scratch = scratch;
        if span_end > span_start {
            tree.base[selection] = Rect {
                at: Vec2::new(min_x, y),
                size: Vec2::new((max_x - min_x).max(0.0), tall),
            };
        } else {
            tree.base[selection] = Rect {
                at: Vec2::new(label_rect.at.x + at, y),
                size: Vec2::new(0.0, tall),
            };
        }
    }
    let room = (tree.base[i].size.x - thick).max(0.0);
    if let Widget::Field { scroll, .. } = &mut tree.nodes[field].widget {
        let shows_caret = length(*scroll).max(start + at - room).min(start + at);
        *scroll = shows_caret.min(start + wide - room).max(0.0);
    }
}

/// Puts part `i` where its widget's value or its scroll has it, and where that will once it's
/// there. Both are from where layout put the rest.
pub(crate) fn place(tree: &mut Tree, i: usize) {
    let node = &tree.nodes[i];
    let (Role::Part(part, _), Some(parent)) = (node.role, node.parent) else {
        return;
    };
    let parent = parent as usize;
    match part {
        Part::Bar => {
            let [at, _] = scrolled(&tree.nodes[parent]).unwrap_or_default();
            let goes = scrolls_to(&tree.nodes[parent]).unwrap_or_default();
            tree.base[i] = thumb(tree, i, parent, &tree.base, at);
            tree.laid.ends[i] = thumb(tree, i, parent, &tree.laid.ends, goes);
        }
        Part::Filled | Part::Fill | Part::Trail | Part::Knob => {
            let within = |share: f32| {
                if share.is_nan() {
                    0.0
                } else {
                    share.clamp(0.0, 1.0)
                }
            };
            let shown = match node.widget {
                Widget::Share(share) => within(share),
                _ => 0.0,
            };
            // What's leaving goes nowhere.
            let owner = owner(&tree.nodes, i).filter(|_| tree.laid.view().is_some());
            let value = owner.and_then(|owner| share(&tree.nodes[owner].widget));
            let value = value.map_or(shown, within);
            tree.base[i] = at_share(tree, i, parent, &tree.base, shown);
            tree.laid.ends[i] = at_share(tree, i, parent, &tree.laid.ends, value);
        }
        _ => {}
    }
}

/// Where part `i` of `parent` is, for a value that's `share` of the way, among nodes at `places`.
fn at_share(tree: &Tree, i: usize, parent: usize, places: &[Rect], share: f32) -> Rect {
    let knob = matches!(tree.nodes[i].role, Role::Part(Part::Knob, _));
    let track = child(tree, parent, Part::Track).map(|track| places[track]);
    let room = match track {
        Some(track) => track,
        None => places[parent].inside(lengths(&tree.boxes[parent].padding)),
    };
    // How far its middle is from the room's start, and its size.
    let (across, size) = match track {
        Some(track) if knob => (track.size.x * share, sized(tree, i, KNOB * em(tree, i))),
        Some(track) => {
            let wide = track.size.x * share;
            let tall = sized(tree, i, track.size.y).y;
            (wide / 2.0, Vec2::new(wide, tall))
        }
        None => {
            let size = sized(tree, i, room.size.y * SWITCH_KNOB);
            let inset = ((room.size.y - size.y) / 2.0).max(0.0);
            let goes = (room.size.x - size.x - inset * 2.0).max(0.0);
            (inset + goes * share + size.x / 2.0, size)
        }
    };
    Rect {
        at: Vec2::new(room.at.x + across, room.middle().y) - size / 2.0,
        size,
    }
}

/// Where scroll `parent`'s bar `i` is with it scrolled to `at`, among nodes at `places`: as long a
/// part of the room as the room is of what's in it.
///
/// It has no size while there's nothing to scroll.
fn thumb(tree: &Tree, i: usize, parent: usize, places: &[Rect], at: f32) -> Rect {
    let [_, most] = scrolled(&tree.nodes[parent]).unwrap_or_default();
    let Some(axis) = scroll_axis(&tree.nodes[parent]).filter(|_| most > 0.0) else {
        return Rect::default();
    };
    let boxed = &tree.boxes[i];
    let across = 1 - axis;
    // One style serves both ways: its width is a bar's thickness.
    let thick = match (boxed.size[across], boxed.size[axis]) {
        (Size::Fixed(units), _) | (_, Size::Fixed(units)) => length(units),
        _ => THUMB,
    };
    let margin = lengths(&boxed.margin);
    let whole = places[parent];
    let room = whole.inside(lengths(&tree.boxes[parent].padding));
    let goes = (room.size[axis] - margin[axis] - margin[axis + 2]).max(0.0);
    let shown = room.size[axis] / (room.size[axis] + most);
    let long = (goes * shown)
        .max(length(boxed.min[axis]).max(SHORTEST))
        .min(goes);
    let mut rect = Rect::default();
    rect.size[axis] = long;
    rect.size[across] = thick;
    rect.at[axis] = room.at[axis] + margin[axis] + (goes - long) * (at / most).min(1.0);
    rect.at[across] = whole.end()[across] - margin[across + 2] - thick;
    rect
}

/// What open options `i` go by, of `rects`: their drop-down, or where it holds a label too, the end
/// of it that its value is in. The options then start where the value does.
pub(crate) fn opens_by(
    tree: &Tree,
    i: usize,
    rects: impl Fn(usize) -> Option<Rect>,
) -> Option<Rect> {
    let dropdown = tree.nodes[i].control? as usize;
    let mut by = rects(dropdown)?;
    let own = child(tree, dropdown, Part::Own)?;
    let alone = own == dropdown + 1 && tree.nodes[own].end == tree.nodes[dropdown].end;
    if !alone {
        let inset = |node: usize| lengths(&tree.boxes[node].padding)[0];
        let option = children(&tree.nodes, i).next();
        let before = inset(i) + option.map_or(0.0, inset);
        let start = (rects(own)?.at.x - before).max(by.at.x);
        by.size.x = by.end().x - start;
        by.at.x = start;
    }
    Some(by)
}

/// Where node `i` goes if it's open options, its top left: under `dropdown`, what they go by
/// ([`opens_by`]), or above it if they fit only there.
///
/// Where they fit in neither, they go on the side with more room. They're moved into the view then,
/// over the drop-down if they must be. The options' margin is how far they keep from it.
pub(crate) fn opened(tree: &Tree, i: usize, dropdown: Rect) -> Option<Vec2> {
    let is_options = matches!(tree.nodes[i].role, Role::Part(Part::Options, _));
    // The leaving tree, which is never laid out, has no drop-down for them: they stay.
    let view = tree.laid.view().filter(|_| is_options)?;
    let size = tree.base[i].size;
    let [_, over, _, under] = lengths(&tree.boxes[i].margin);
    let below = dropdown.end().y + over;
    let above = dropdown.at.y - under - size.y;
    let fits_below = below + size.y <= view.y;
    let more_below = view.y - dropdown.end().y >= dropdown.at.y;
    let down = match fits_below || above < 0.0 && more_below {
        true => below,
        false => above,
    };
    let at = Vec2::new(dropdown.at.x, down);
    Some(at.min(view - size).max(Vec2::ZERO))
}

/// How far open options `i` are scrolled: only where they're taller than the view, and as little
/// from where they were as shows the one with the focus, which confirm would choose.
pub(crate) fn scroll_options(tree: &Tree, i: usize) -> f32 {
    let room = tree.base[i].inside(lengths(&tree.boxes[i].padding));
    let lit = |&option: &usize| tree.nodes[option].states.has(States::FOCUS);
    let mut at = length(tree.laid.options_at);
    if let Some(option) = children(&tree.nodes, i).find(lit) {
        let option = tree.base[option];
        at = at
            .max(option.end().y - room.end().y)
            .min(option.at.y - room.at.y);
    }
    at.min(tree.laid.options_most).max(0.0)
}

/// Whether part `i` isn't drawn as its widget is: a field's caret and selection without the focus,
/// and its hint once something's typed.
pub(crate) fn hides(tree: &Tree, i: usize) -> bool {
    let node = &tree.nodes[i];
    let (Role::Part(part, _), Some(parent)) = (node.role, node.parent) else {
        return false;
    };
    let parent = parent as usize;
    match part {
        Part::Caret | Part::Selection => typing(tree, parent).is_none(),
        Part::Hint => {
            let typed = child(tree, parent, Part::Label);
            typed.is_some_and(|typed| !tree.nodes[typed].text.is_empty())
        }
        Part::Cap | Part::Icon | Part::Keys | Part::Key => says_nothing(&tree.nodes, i),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use gg_core::math::Vec4;

    use super::*;
    use crate::layout::{lay_out, settle};
    use crate::node::{Dirty, Life, Look, Measured};
    use crate::style::StyleId;
    use crate::testing::{Defaults, Host, grow};
    use crate::ui::UiState;

    /// The UI of `text` in a view of 1,920 by 1,080, at a pixel a unit. Its text is 20 units tall,
    /// so a letter is 10 units wide.
    fn laid(text: &str) -> UiState {
        let mut ui = grow(text);
        again(&mut ui);
        ui
    }

    fn again(ui: &mut UiState) -> usize {
        let mut host = Host::default();
        lay_out(&mut ui.tree, &mut host, Vec2::new(1920.0, 1080.0));
        settle(&mut ui.tree, 1.0);
        host.measured
    }

    /// The `nth` node that is `part`, in the tree's order.
    fn part(ui: &UiState, part: Part, nth: usize) -> usize {
        let is = |at: &usize| matches!(ui.tree.nodes[*at].role, Role::Part(of, _) if of == part);
        let mut found = (0..ui.tree.nodes.len()).filter(is);
        found.nth(nth).unwrap_or_else(|| panic!("a {part:?}"))
    }

    fn sides(rect: Rect) -> [f32; 4] {
        [rect.at.x, rect.at.y, rect.size.x, rect.size.y]
    }

    fn rect(ui: &UiState, part_: Part) -> [f32; 4] {
        sides(ui.tree.rects[part(ui, part_, 0)])
    }

    fn named(ui: &UiState, name: &str) -> [f32; 4] {
        sides(ui.tree.rects[ui.find(name).expect("a node") as usize])
    }

    /// Has every part show a value that's `share` of the way, with no layout.
    fn slide(ui: &mut UiState, share: f32) {
        for node in &mut ui.tree.nodes {
            if let Widget::Share(shown) = &mut node.widget {
                *shown = share;
            }
        }
        settle(&mut ui.tree, 1.0);
    }

    /// A toggle's text takes the room, so its switch is at the end. Its knob crosses the switch, as
    /// far from each end as from the top.
    #[test]
    fn a_toggle_s_knob_crosses_its_switch() {
        let file = |size: &str| {
            format!(
                "style t {{ text.size: 20; {size} }}
                toggle it \"abc\" {{ style: t; width: 200; padding: 10; anchor: start start }}"
            )
        };
        let mut ui = laid(&file(
            "part switch { width: 50; height: 26 }
                                 part knob { width: 18; height: 18 }",
        ));
        assert_eq!(named(&ui, "it"), [0.0, 0.0, 200.0, 46.0]);
        assert_eq!(rect(&ui, Part::Label), [10.0, 10.0, 130.0, 24.0]);
        assert_eq!(rect(&ui, Part::Switch), [140.0, 10.0, 50.0, 26.0]);
        assert_eq!(rect(&ui, Part::Knob), [144.0, 14.0, 18.0, 18.0]);
        slide(&mut ui, 0.5);
        assert_eq!(rect(&ui, Part::Knob)[0], 156.0);
        slide(&mut ui, 1.0);
        assert_eq!(rect(&ui, Part::Knob), [168.0, 14.0, 18.0, 18.0]);
        // Without sizes of a style's, they're sized by the toggle's text.
        let ui = laid(&file(""));
        assert_eq!(rect(&ui, Part::Switch), [154.0, 10.0, 36.0, 20.0]);
        assert_eq!(rect(&ui, Part::Knob), [157.0, 13.0, 14.0, 14.0]);
    }

    /// A slider's knob has its middle at the value, from the track's start to its end. A pointer at
    /// `x` is at `(x - track.x) / track.width` of the way.
    #[test]
    fn a_slider_s_knob_is_at_its_value_along_the_track() {
        let mut ui = laid(
            "style s { text.size: 20; gap: 10
                part track { width: 200; height: 4 }
                part filled { height: 6 }
                part knob { width: 20; height: 20 } }
            slider it { style: s; width: 500; value: 0.25; anchor: start start
                text label \"abc\" { width: fill; text.size: 20 }
            }",
        );
        assert_eq!(named(&ui, "label"), [0.0, 0.0, 290.0, 24.0]);
        assert_eq!(rect(&ui, Part::Track), [300.0, 8.0, 200.0, 4.0]);
        assert_eq!(rect(&ui, Part::Filled), [300.0, 7.0, 50.0, 6.0]);
        assert_eq!(rect(&ui, Part::Knob), [340.0, 0.0, 20.0, 20.0]);
        slide(&mut ui, 1.0);
        assert_eq!(rect(&ui, Part::Filled)[2], 200.0);
        assert_eq!(rect(&ui, Part::Knob)[0], 490.0);
        slide(&mut ui, f32::NAN);
        assert_eq!(rect(&ui, Part::Knob)[0], 290.0);
        // By itself, its track is as long as it is. One that asks for a share of the room gets it.
        let track = |width: &str| {
            let ui = laid(&format!(
                "style s {{ part track {{ {width} }} }}
                slider it {{ style: s; width: 500; padding: 20 0; anchor: start start }}"
            ));
            rect(&ui, Part::Track)[..3].to_vec()
        };
        assert_eq!(track("height: 4")[..], [20.0, 7.0, 460.0]);
        assert_eq!(track("height: 4; width: 50%")[..], [20.0, 7.0, 230.0]);
        assert_eq!(track("height: 4; width: 100")[..], [20.0, 7.0, 100.0]);
    }

    /// What shows a value is on its way while it isn't the widget's. Its end goes between pixels
    /// then, and comes to the one it rests on. Its other edges stay where they rest.
    #[test]
    fn a_part_on_its_way_to_the_value_is_not_still() {
        let mut ui = laid("style bar { }\nbar it { value: 0.5; width: 101; height: 9 }");
        let (fill, track) = (part(&ui, Part::Fill, 0), part(&ui, Part::Track, 0));
        assert!(ui.tree.laid.still(fill));
        let rest = ui.tree.rects[fill];
        assert_eq!(rest.size.x.fract(), 0.0);
        let mut last = 0.0;
        for share in [0.1, 0.333, 0.49, 0.4999] {
            slide(&mut ui, share);
            assert!(!ui.tree.laid.still(fill) && ui.tree.laid.still(track));
            let rect = ui.tree.rects[fill];
            assert!((rect.at, rect.size.y) == (rest.at, rest.size.y), "{rect:?}");
            let wide = rect.size.x;
            assert!((wide - 101.0 * share).abs() < 0.6 && wide > last, "{wide}");
            last = wide;
        }
        assert!((last - rest.size.x).abs() < 0.02, "{last}");
    }

    /// A bar's fill and trail start where its track does, each as long as its own value.
    #[test]
    fn a_bar_is_filled_to_its_value() {
        let mut ui = laid(
            "style b { width: 300; height: 10; part track { height: 4 } part trail { height: 2 } }
            bar it { style: b; value: 0.5; anchor: start start }",
        );
        assert_eq!(rect(&ui, Part::Track), [0.0, 3.0, 300.0, 4.0]);
        assert_eq!(rect(&ui, Part::Fill), [0.0, 3.0, 150.0, 4.0]);
        let trail = part(&ui, Part::Trail, 0);
        ui.tree.nodes[trail].widget = Widget::Share(0.75);
        settle(&mut ui.tree, 1.0);
        assert_eq!(rect(&ui, Part::Trail), [0.0, 4.0, 225.0, 2.0]);
        assert_eq!(rect(&ui, Part::Fill)[2], 150.0);
        let ui = laid("style bar { text.size: 20 }\nbar it { value: 1; anchor: start start }");
        assert_eq!(rect(&ui, Part::Fill), [0.0, 0.0, 240.0, 6.0]);
    }

    /// A stepper's arrows stay where they are whatever it shows: its value is as wide as its widest
    /// option, in the case it draws in.
    #[test]
    fn a_stepper_is_as_wide_as_its_widest_option() {
        let file = |choice: u32| {
            format!(
                "style s {{ text.size: 20
                    part value {{ text.size: 20 }} part arrow {{ text.size: 20 }} }}
                stepper it {{ style: s; options: [\"Low\", \"Medium\", \"ab\"]; choice: {choice}
                            anchor: start start }}"
            )
        };
        for choice in 0..3 {
            let ui = laid(&file(choice));
            assert_eq!(rect(&ui, Part::Value), [10.0, 0.0, 60.0, 24.0]);
            assert_eq!(sides(ui.tree.rects[part(&ui, Part::Arrow, 1)])[0], 70.0);
        }
        let mut ui = laid(&file(0));
        let again_with = |ui: &mut UiState, text: &str| {
            let option = ui.tree.options[1].clone();
            ui.tree
                .text
                .replace_range(option.start as usize..option.end as usize, text);
            again(ui)
        };
        assert_eq!(again_with(&mut ui, "Medium"), 0, "the same");
        assert_eq!(again_with(&mut ui, "Mostly"), 3, "each option, and no more");
        // With room to spare, the value takes it and the arrows are at the ends.
        let ui = laid(&file(0).replace("anchor", "width: 300; anchor"));
        assert_eq!(rect(&ui, Part::Value), [10.0, 0.0, 280.0, 24.0]);
        assert_eq!(sides(ui.tree.rects[part(&ui, Part::Arrow, 1)])[0], 290.0);
    }

    const FIELD_FILE: &str = "
        style f { text.size: 20; padding: 10; part hint { text.size: 20 } }
        field it \"abcdefghij\" { style: f; width: 120; hint: \"a name\"; anchor: start start }";

    fn edit(ui: &mut UiState, focus: bool, at: u32, other: u32) {
        let node = &mut ui.tree.nodes[0];
        node.states = node.states.with(States::FOCUS, focus);
        let Widget::Field { caret, from, .. } = &mut node.widget else {
            panic!("a field");
        };
        (*caret, *from) = (at, other);
        again(ui);
    }

    /// A field's text is a line tall and clipped to the field. With the focus, it's scrolled as
    /// little as shows the caret, which is before the character it's at.
    #[test]
    fn a_field_scrolls_to_its_caret() {
        // Letters of 10 in a room of 100, less 3 for the caret.
        let mut ui = laid(FIELD_FILE);
        let x = |ui: &UiState, of: Part| rect(ui, of)[0];
        assert_eq!(named(&ui, "it"), [0.0, 0.0, 120.0, 44.0]);
        assert_eq!(rect(&ui, Part::Label), [10.0, 10.0, 100.0, 24.0]);
        let label = part(&ui, Part::Label, 0);
        let clip = ui.tree.clips[label].expect("the field's");
        assert_eq!(sides(clip), [10.0, 10.0, 100.0, 24.0]);
        assert!(hides(&ui.tree, part(&ui, Part::Caret, 0)), "no focus");

        edit(&mut ui, true, 4, 4);
        assert_eq!(rect(&ui, Part::Caret), [50.0, 10.0, 3.0, 24.0]);
        assert!(!hides(&ui.tree, part(&ui, Part::Caret, 0)));
        edit(&mut ui, true, 10, 10);
        assert_eq!((x(&ui, Part::Label), x(&ui, Part::Caret)), (7.0, 107.0));
        edit(&mut ui, true, 2, 2);
        assert_eq!(
            (x(&ui, Part::Label), x(&ui, Part::Caret)),
            (7.0, 27.0),
            "it shows"
        );
        edit(&mut ui, true, 0, 0);
        assert_eq!((x(&ui, Part::Label), x(&ui, Part::Caret)), (10.0, 10.0));
        edit(&mut ui, true, 10, 10);
        edit(&mut ui, false, 10, 10);
        assert_eq!(x(&ui, Part::Label), 10.0, "its start, without the focus");
    }

    /// A selection is from the caret to its other end, either way round. A field's hint goes once
    /// something's typed.
    #[test]
    fn a_field_s_selection_and_hint() {
        let mut ui = laid(FIELD_FILE);
        for [caret, from] in [[2, 5], [5, 2]] {
            edit(&mut ui, true, caret, from);
            assert_eq!(rect(&ui, Part::Selection), [30.0, 10.0, 30.0, 24.0]);
        }
        edit(&mut ui, true, 5, 5);
        assert_eq!(rect(&ui, Part::Selection)[2], 0.0);
        assert!(hides(&ui.tree, part(&ui, Part::Hint, 0)));
        let mut ui = laid(
            &FIELD_FILE
                .replace("\"abcdefghij\"", "")
                .replace("width: 120;", ""),
        );
        assert!(!hides(&ui.tree, part(&ui, Part::Hint, 0)));
        assert_eq!(rect(&ui, Part::Hint), [10.0, 10.0, 60.0, 24.0]);
        assert_eq!(named(&ui, "it")[2..], [220.0, 44.0], "ten ems by a line");
        edit(&mut ui, true, 9, 9);
        assert_eq!(rect(&ui, Part::Caret)[0], 10.0, "past its text's end");
    }

    /// A scroll's bar is as long a part of the room as the room is of what's in it. It's as far
    /// along as the scroll is. It isn't clipped or scrolled with the children. With nothing to
    /// scroll, it isn't there.
    #[test]
    fn a_scroll_s_bar_says_how_far_it_is() {
        let file = |axis: &str, inner: &str| {
            format!(
                "style s {{ part bar {{ width: 8; margin: 2 }} }}
                scroll it {{ style: s; axis: {axis}; width: 200; height: 200; padding: 10
                            anchor: start start
                    stack {{ {inner} }}
                }}"
            )
        };
        let mut ui = laid(&file("down", "width: 10; height: 360"));
        let to = |ui: &mut UiState, to: f32| {
            if let Widget::Scroll { at, to: end, .. } = &mut ui.tree.nodes[0].widget {
                (*at, *end) = (to, to);
            }
            settle(&mut ui.tree, 1.0);
            rect(ui, Part::Bar)
        };
        // Half of what's in it shows. 176 of the room is between its margins.
        assert_eq!(to(&mut ui, 0.0), [190.0, 12.0, 8.0, 88.0]);
        assert_eq!(to(&mut ui, 90.0), [190.0, 56.0, 8.0, 88.0]);
        assert_eq!(to(&mut ui, 1e6), [190.0, 100.0, 8.0, 88.0]);
        let bar = part(&ui, Part::Bar, 0);
        assert_eq!(
            ui.tree.clips[bar], None,
            "it's at the edge, past the padding"
        );
        let mut ui = laid(&file("down", "width: 10; height: 18000"));
        assert_eq!(to(&mut ui, 1e6), [190.0, 164.0, 8.0, 24.0], "no shorter");
        let mut ui = laid(&file("across", "width: 360; height: 10"));
        assert_eq!(to(&mut ui, 90.0), [56.0, 190.0, 88.0, 8.0]);
        let ui = laid(&file("down", "width: 10; height: 180"));
        assert_eq!(rect(&ui, Part::Bar), [0.0; 4]);
    }

    /// Opens the drop-down `name` as a rebuild does: its options at the end of the tree. The one at
    /// `lit` has the focus.
    fn open(ui: &mut UiState, name: &str, lit: usize) {
        let dropdown = ui.find(name).expect("a drop-down") as usize;
        let Widget::Choice { options, .. } = ui.tree.nodes[dropdown].widget.clone() else {
            panic!("a drop-down");
        };
        let options = ui.tree.options[options.start as usize..options.end as usize].to_vec();
        let top = ui.tree.nodes.len() as u32;
        let count = options.len() as u32;
        let style = ui.tree.nodes[dropdown].style;
        let like = ui.tree.nodes[part(ui, Part::Value, 0)].clone();
        let styled = |part: Part| -> StyleId { ui.compiled.sheet.part(style, part) };
        let [all, one] = [styled(Part::Options), styled(Part::Option)];
        let mut nodes = vec![Node {
            kind: OPTIONS.kind,
            role: Role::Part(Part::Options, 0),
            parent: None,
            end: top + 1 + count,
            style: all,
            text: 0..0,
            widget: Widget::None,
            ..like.clone()
        }];
        nodes.extend((0..count).map(|at| Node {
            role: Role::Part(Part::Option, at as u16),
            parent: Some(top),
            end: top + at + 2,
            style: one,
            states: States::NONE.with(States::FOCUS, at as usize == lit),
            text: options[at as usize].clone(),
            text_version: 10_000 + at,
            ..like.clone()
        }));
        let tree = &mut ui.tree;
        for node in nodes {
            tree.boxes.push(crate::node::Box_::of(node.kind));
            tree.nodes.push(Node {
                control: Some(dropdown as u32),
                dirty: Dirty::STYLE,
                life: Life::Alive,
                ..node
            });
            tree.target.push(Look::default());
            tree.shown.push(Look::default());
            tree.base.push(Rect::default());
            tree.was.push(None);
            tree.glide.push(Vec2::ZERO);
            tree.rects.push(Rect::default());
            tree.clips.push(None);
            tree.scales.push(1.0);
            tree.opacities.push(1.0);
            tree.lines.push(None);
            tree.line_soft.push(0..0);
            tree.measured.push(Measured::default());
        }
        let compiled = ui.compiled.clone();
        ui.style_all(&Defaults(&compiled.template));
        ui.tree.shown.clone_from(&ui.tree.target);
        again(ui);
    }

    /// A drop-down of `count` options, each 40 units tall, `down` the view.
    fn dropdown(count: usize, down: f32, props: &str) -> UiState {
        let options: Vec<String> = (0..count).map(|at| format!("\"{at:03}\"")).collect();
        laid(&format!(
            "style d {{ text.size: 20; padding: 8
                part value {{ text.size: 20 }} part arrow {{ text.size: 20 }}
                part options {{ margin: 4; padding: 10 }}
                part option {{ text.size: 20; padding: 8 }} }}
            stack page {{ width: fill; height: fill; align: start start; {props}
                dropdown pick {{ style: d; width: 200; margin: 100 {down} 0 0
                                options: [{}] }}
            }}",
            options.join(", ")
        ))
    }

    /// Open options are under their drop-down and as wide, or above it where they fit only there,
    /// and wherever offsets and scrolls have moved it.
    #[test]
    fn options_open_under_their_drop_down_or_above_it() {
        let opened = |count: usize, down: f32| {
            let mut ui = dropdown(count, down, "");
            assert_eq!(named(&ui, "pick"), [100.0, down, 200.0, 40.0]);
            open(&mut ui, "pick", 0);
            rect(&ui, Part::Options)
        };
        assert_eq!(opened(5, 100.0), [100.0, 144.0, 200.0, 220.0]);
        // 1,080 less 220 less the margin and the drop-down is the last that fits below.
        assert_eq!(opened(5, 816.0), [100.0, 860.0, 200.0, 220.0]);
        assert_eq!(opened(5, 817.0), [100.0, 593.0, 200.0, 220.0]);
        // They fit on neither side: on the one with more room, moved into the view.
        assert_eq!(opened(20, 300.0), [100.0, 260.0, 200.0, 820.0]);
        assert_eq!(opened(20, 700.0), [100.0, 0.0, 200.0, 820.0]);

        let mut ui = dropdown(5, 100.0, "offset: 30 20");
        open(&mut ui, "pick", 0);
        assert_eq!(rect(&ui, Part::Options)[..2], [130.0, 164.0]);
        let first = ui.tree.rects[part(&ui, Part::Option, 0)];
        assert_eq!(sides(first), [140.0, 174.0, 180.0, 40.0]);
        ui.tree.shown[0].offset.x = 5000.0;
        settle(&mut ui.tree, 1.0);
        assert_eq!(rect(&ui, Part::Options)[0], 1720.0, "inside the view");
    }

    /// Options that close leave from where they were open, though the leaving tree has no drop-down
    /// to put them by.
    #[test]
    fn closed_options_leave_from_where_they_were() {
        let mut ui = dropdown(5, 100.0, "offset: 30 20");
        open(&mut ui, "pick", 0);
        let options = part(&ui, Part::Options, 0);
        let by = crate::layout::moved_above(&ui.tree, options);
        let drew = ui.tree.rects[options..].to_vec();
        // As a rebuild copies them: they're the last nodes, so cut what's before.
        let mut gone = std::mem::take(&mut ui.tree);
        gone.laid = crate::layout::Laid::default();
        gone.nodes.drain(..options);
        for node in &mut gone.nodes {
            node.parent = node.parent.map(|_| 0);
            node.end -= options as u32;
        }
        macro_rules! cut {
            ($($each:ident)*) => {$( gone.$each.drain(..options); )*};
        }
        cut!(target shown boxes base was glide rects clips scales opacities lines measured);
        for base in &mut gone.base {
            base.at += by;
        }
        settle(&mut gone, 1.0);
        assert_eq!(gone.rects, drew);
    }

    /// Options taller than the view are as tall as it, and scrolled as little as shows the one that
    /// confirm would choose.
    #[test]
    fn options_taller_than_the_view_scroll_to_the_lit_one() {
        let mut ui = dropdown(40, 500.0, "");
        open(&mut ui, "pick", 0);
        assert_eq!(rect(&ui, Part::Options), [100.0, 0.0, 200.0, 1080.0]);
        let options = part(&ui, Part::Options, 0);
        let clip = ui.tree.clips[options + 1].expect("their box's");
        assert_eq!(sides(clip), [110.0, 10.0, 180.0, 1060.0]);
        let light = |ui: &mut UiState, lit: usize| {
            for at in 0..40 {
                let node = &mut ui.tree.nodes[options + 1 + at];
                node.states = node.states.with(States::FOCUS, at == lit);
            }
            settle(&mut ui.tree, 1.0);
            [0, lit.min(39)].map(|at| ui.tree.rects[options + 1 + at].at.y)
        };
        assert_eq!(light(&mut ui, 0), [10.0, 10.0]);
        assert_eq!(light(&mut ui, 25), [10.0, 1010.0], "it shows");
        assert_eq!(light(&mut ui, 26), [-10.0, 1030.0]);
        assert_eq!(light(&mut ui, 39), [-530.0, 1030.0]);
        assert_eq!(light(&mut ui, 30), [-530.0, 670.0], "it shows");
        assert_eq!(light(&mut ui, 3), [-110.0, 10.0]);
        assert_eq!(light(&mut ui, 0), [10.0, 10.0]);
        assert_eq!(light(&mut ui, 99)[0], 10.0, "none is lit");
    }

    /// A prompt is as large as its cap. Where its part says nothing else, the cap has the prompt's
    /// `text` properties. One with nothing on its cap has no room.
    #[test]
    fn a_prompt_s_cap_is_written_as_the_prompt_is() {
        let red = Vec4::new(1.0, 0.0, 0.0, 1.0);
        let file = |own: &str| {
            format!(
                "style p {{ text.size: 40; text.tracking: 0.5; text.case: upper
                    keys {{ text.line: 2 }}
                    part cap {{ text.tracking: 0; padding: 5 }} }}
                prompt it {{ style: p; control: confirm; anchor: start start; {own} }}
                prompt other {{ style: p; control: back }}"
            )
        };
        // "key Confirm" is eleven letters.
        let ui = laid(&file("text.size: 20; text.color: #ff0000"));
        assert_eq!(named(&ui, "it"), [0.0, 0.0, 120.0, 34.0]);
        let look = |ui: &UiState, nth: usize| ui.tree.shown[part(ui, Part::Cap, nth)];
        assert_eq!(look(&ui, 0).text_color, red);
        assert_eq!(
            (look(&ui, 0).text.line, look(&ui, 1).text_size),
            (2.0, 40.0)
        );
        assert_eq!(said(&ui.tree, part(&ui, Part::Cap, 0)), "KEY CONFIRM");
        let read = laid(&format!(
            "data {{ hue: #ff0000 }}\n{}",
            file("text.color: {hue}")
        ));
        assert_eq!(look(&read, 0).text_color, red, "what data gives it too");

        let mut ui = laid(&file(""));
        let cap = part(&ui, Part::Cap, 0);
        ui.tree.nodes[cap].text = 0..0;
        again(&mut ui);
        assert_eq!(named(&ui, "it")[2..], [0.0, 0.0]);
        assert!(hides(&ui.tree, cap));
    }

    /// Every part that a style can name is a node of some widget, and no other is.
    #[test]
    fn every_part_belongs_to_a_widget() {
        fn gather(parts: &[PartNode], into: &mut Vec<Part>) {
            for part in parts {
                into.push(part.part);
                gather(part.inside, into);
            }
        }
        // An option isn't in the table: there's one for each.
        let mut found = vec![OPTIONS.part, Part::Option];
        for kind in Kind::ALL {
            gather(parts(kind), &mut found);
            let held = |part: &PartNode| part.part == Part::Own;
            assert_eq!(
                parts(kind).iter().any(held),
                kind.is_control() && kind != Kind::Button
            );
        }
        assert!(
            Part::ALL.iter().all(|part| found.contains(part)),
            "{found:?}"
        );
        for (at, part) in Part::ALL.into_iter().enumerate() {
            assert_eq!(part as usize, at, "`ALL` is in order");
            assert_eq!(Part::named(part.name()).is_some(), !part.name().is_empty());
        }
    }
}
