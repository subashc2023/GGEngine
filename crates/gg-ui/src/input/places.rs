//! Where nodes are: what's under the pointer, what a move can reach, and scrolls.
//!
//! The pointer works on what's drawn, so it reads `rects`. A move reads `base` and where scrolls
//! are going, so that it's the same while things are on their way.

use gg_core::math::Vec2;

use super::{focused, options_open, takes_focus};
use crate::host::Rect;
use crate::node::{Kind, Part, Role, Tree, Widget};
use crate::ui::UiState;

/// How far past the sides of a scroll's bar a click still takes it, in canvas units.
const BAR_REACH: f32 = 6.0;

/// See [`UiInstance::pointer_over`](crate::UiInstance::pointer_over).
///
/// A panel over a button doesn't lift the pointer off it: what keeps a click from the button keeps
/// it from what's below the UI too.
pub(crate) fn pointer_over(ui: &UiState, at: Vec2) -> bool {
    let tree = &ui.tree;
    let works = |kind: Kind| kind.is_control() || kind == Kind::Scroll;
    options_open(ui)
        || (tree.nodes.iter().enumerate())
            .any(|(i, node)| works(node.kind) && node.shows && draws_at(tree, i, tree.rects[i], at))
}

/// An open drop-down takes every click. Otherwise a scroll bar gets first chance.
pub(crate) fn click_target(ui: &UiState, at: Vec2) -> Option<u32> {
    if let Some(open) = ui.open {
        return Some(open.node);
    }
    if bar_at(&ui.tree, at).is_some() {
        return None;
    }
    control_at(&ui.tree, at)
}

/// The button or widget under `at` that the pointer reaches, disabled or not.
pub(super) fn control_at(tree: &Tree, at: Vec2) -> Option<u32> {
    reached(tree, at, |i| {
        tree.nodes[i].kind.is_control().then(|| tree.rects[i])
    })
}

/// The scroll whose bar is under `at`, if it goes anywhere.
pub(super) fn bar_at(tree: &Tree, at: Vec2) -> Option<u32> {
    let bar = reached(tree, at, |i| {
        let Role::Part(Part::Bar, _) = tree.nodes[i].role else {
            return None;
        };
        let rect = tree.rects[i];
        let seen = rect.size.cmpgt(Vec2::ZERO).all();
        seen.then(|| rect.inside([-BAR_REACH; 4]))
    })?;
    let goes = |&scroll: &u32| match tree.nodes[scroll as usize].widget {
        Widget::Scroll { most, .. } => most > 0.0,
        _ => false,
    };
    tree.nodes[bar as usize].parent.filter(goes)
}

/// The option under `at` of the drop-down that's open. Its options are the tree's last nodes.
pub(super) fn option_at(tree: &Tree, at: Vec2) -> Option<u32> {
    let options = (0..tree.nodes.len())
        .rev()
        .map_while(|i| match tree.nodes[i].role {
            Role::Part(Part::Option, nth) => Some((i, Some(u32::from(nth)))),
            Role::Part(Part::Options, _) => Some((i, None)),
            _ => None,
        });
    options
        .filter(|&(i, _)| draws_at(tree, i, tree.rects[i], at))
        .find_map(|(_, nth)| nth)
}

/// Whether node `i`, drawn over `rect`, draws at `at`.
fn draws_at(tree: &Tree, i: usize, rect: Rect, at: Vec2) -> bool {
    rect.contains(at) && tree.clips[i].is_none_or(|clip| clip.contains(at))
}

/// The last drawn node that shows and whose `area` holds `at`. `None` if a panel drawn after it
/// covers it there.
fn reached(tree: &Tree, at: Vec2, area: impl Fn(usize) -> Option<Rect>) -> Option<u32> {
    // The last panel at `at`. It covers every node before it but those it's in.
    let mut panel: Option<usize> = None;
    for i in (0..tree.nodes.len()).rev() {
        let node = &tree.nodes[i];
        if !node.shows {
            continue;
        }
        let covered = panel.is_some_and(|panel| panel >= node.end as usize);
        if !covered && area(i).is_some_and(|area| draws_at(tree, i, area, at)) {
            return Some(i as u32);
        }
        if panel.is_none() && is_panel(tree, i) && draws_at(tree, i, tree.rects[i], at) {
            panel = Some(i);
        }
    }
    None
}

/// Whether what's drawn before node `i` can't be seen through it or clicked: a container with a
/// fill, outside every control.
fn is_panel(tree: &Tree, i: usize) -> bool {
    let (node, look) = (&tree.nodes[i], &tree.target[i]);
    node.shows
        && node.kind.is_container()
        && node.control.is_none()
        && !matches!(node.role, Role::Highlight(_))
        && look.opacity > 0.0
        && (tree.boxes[i].picture.is_some() || look.fill.iter().any(|corner| corner.w > 0.0))
}

/// Node `i` less its padding, before scrolls.
fn room(tree: &Tree, i: u32) -> Rect {
    tree.base[i as usize].inside(tree.boxes[i as usize].padding)
}

/// The nodes that node `i` is in, the nearest first.
pub(super) fn above(tree: &Tree, i: u32) -> impl Iterator<Item = u32> + '_ {
    std::iter::successors(tree.nodes[i as usize].parent, |&at| {
        tree.nodes[at as usize].parent
    })
}

/// Whether node `i` is `of` or in it.
pub(super) fn within(tree: &Tree, i: u32, of: u32) -> bool {
    (of..tree.nodes[of as usize].end).contains(&i)
}

/// Which way scroll `i` goes, 0 across or 1 down, and how far it's going. `None` for what's none.
fn scroll(tree: &Tree, i: u32) -> Option<(usize, f32)> {
    match tree.nodes[i as usize].widget {
        Widget::Scroll { axis, to, .. } => Some((axis, to)),
        _ => None,
    }
}

/// Where node `i` is once every scroll is where it's going.
pub(super) fn place(tree: &Tree, i: u32) -> Rect {
    let mut rect = tree.base[i as usize];
    for at in above(tree, i) {
        if let Some((axis, to)) = scroll(tree, at) {
            rect.at[axis] -= to;
        }
    }
    rect
}

/// How far scroll `i` is to go so `rect`, a place in it before it scrolls, shows whole, clear of
/// its fading edges. The start shows of what's too long.
fn showing(tree: &Tree, i: u32, rect: Rect) -> f32 {
    let Widget::Scroll {
        axis,
        to,
        most,
        fade,
        ..
    } = tree.nodes[i as usize].widget
    else {
        return 0.0;
    };
    let room = room(tree, i);
    let spare = (room.size[axis] - rect.size[axis]).max(0.0);
    let clear = fade.clamp(0.0, spare / 2.0);
    let first = rect.at[axis] - clear - room.at[axis];
    let last = rect.end()[axis] + clear - room.end()[axis];
    to.max(last).min(first).max(0.0).min(most)
}

/// How far scroll `at`, which node `i` is in, goes to show the node, the scrolls between them
/// first.
fn shift(tree: &Tree, i: u32, at: u32) -> f32 {
    let mut rect = tree.base[i as usize];
    for inner in above(tree, i).take_while(|&inner| inner != at) {
        if let Some((axis, _)) = scroll(tree, inner) {
            rect.at[axis] -= showing(tree, inner, rect);
        }
    }
    showing(tree, at, rect)
}

/// What can be seen of node `i` once the scrolls that node `of` is in are scrolled to that. Nothing
/// of one that a clip hides.
fn brought(tree: &Tree, i: u32, of: u32) -> Rect {
    let mut rect = tree.base[i as usize];
    for at in above(tree, i) {
        if let Some((axis, to)) = scroll(tree, at) {
            rect.at[axis] -= match within(tree, of, at) {
                true => shift(tree, of, at),
                false => to,
            };
        }
        if tree.boxes[at as usize].clips {
            rect = rect.within(room(tree, at));
        }
    }
    rect
}

/// Whether a move may go to node `i`: it can have the focus, it can be seen, and no panel drawn
/// after it covers it whole.
///
/// What layout hasn't placed yet may be anywhere, so it counts.
pub(super) fn reachable(tree: &Tree, i: u32) -> bool {
    if !takes_focus(tree, i) {
        return false;
    }
    if tree.base[i as usize].size.cmpeq(Vec2::ZERO).all() {
        return true;
    }
    let rect = brought(tree, i, i);
    let covered = |j: u32| {
        let panel = brought(tree, j, i);
        panel.at.cmple(rect.at).all() && rect.end().cmple(panel.end()).all()
    };
    let after = tree.nodes[i as usize].end..tree.nodes.len() as u32;
    rect.size.cmpgt(Vec2::ZERO).all()
        && !after
            .into_iter()
            .any(|j| is_panel(tree, j as usize) && covered(j))
}

/// Whether a scroll that node `from` isn't in hides node `i` now.
pub(super) fn scrolled_out(tree: &Tree, i: u32, from: u32) -> bool {
    let mut rect = tree.base[i as usize];
    for at in above(tree, i).take_while(|&at| !within(tree, from, at)) {
        if let Some((axis, to)) = scroll(tree, at) {
            rect.at[axis] -= to;
        }
        if tree.boxes[at as usize].clips {
            rect = rect.within(room(tree, at));
        }
    }
    rect.size.cmple(Vec2::ZERO).any()
}

/// Whether node `i` shows whole once every scroll it's in is where it's going. False for one that
/// layout hasn't placed.
pub(super) fn in_view(tree: &Tree, i: u32) -> bool {
    let mut rect = tree.base[i as usize];
    rect.size.max_element() > 0.0
        && above(tree, i).all(|at| {
            let Some((axis, to)) = scroll(tree, at) else {
                return true;
            };
            let shows = (showing(tree, at, rect) - to).abs() < 1e-2;
            rect.at[axis] -= to;
            shows
        })
}

/// Sends each scroll that node `i` is in to where the node shows whole.
pub(super) fn reveal(tree: &mut Tree, i: u32) {
    let mut rect = tree.base[i as usize];
    let mut next = tree.nodes[i as usize].parent;
    while let Some(at) = next {
        next = tree.nodes[at as usize].parent;
        let to = showing(tree, at, rect);
        if let Widget::Scroll { axis, to: was, .. } = &mut tree.nodes[at as usize].widget {
            *was = to;
            rect.at[*axis] -= to;
        }
    }
}

/// Sends scroll `i` on by `by` units. False if it's at its end.
fn scroll_by(tree: &mut Tree, i: u32, by: f32) -> bool {
    let Widget::Scroll { to, most, .. } = &mut tree.nodes[i as usize].widget else {
        return false;
    };
    let was = std::mem::replace(to, (*to + by).max(0.0).min(*most));
    *to != was
}

/// Scrolls what's under the pointer: the innermost scroll there that goes that way.
///
/// A wheel that only goes down also takes a scroll across, if it's all there is.
pub(super) fn wheel(ui: &mut UiState, by: Vec2) {
    let Some(inner) = ui.pointer.and_then(|at| scroll_at(&ui.tree, at)) else {
        return;
    };
    for strict in [true, false] {
        let mut next = Some(inner);
        while let Some(at) = next {
            next = ui.tree.nodes[at as usize].parent;
            let Some((axis, _)) = scroll(&ui.tree, at) else {
                continue;
            };
            let by = match strict {
                true => by[axis],
                false if axis == 0 && by.x == 0.0 => by.y,
                false => 0.0,
            };
            if by.is_finite() && scroll_by(&mut ui.tree, at, by) {
                return;
            }
        }
    }
}

fn scroll_at(tree: &Tree, at: Vec2) -> Option<u32> {
    reached(tree, at, |i| {
        (tree.nodes[i].kind == Kind::Scroll).then(|| tree.rects[i])
    })
}

/// Scrolls the scroll that the focus is in, or the one under the pointer if that was used last. If
/// neither goes that way, the first that does.
pub(super) fn page(ui: &mut UiState, by: f32) {
    if !by.is_finite() {
        return;
    }
    let focus = focused(ui);
    let pointed = ui.pointer.and_then(|at| scroll_at(&ui.tree, at));
    let order = match ui.input.pointing {
        true => [pointed, focus],
        false => [focus, pointed],
    };
    for start in order.into_iter().flatten() {
        let mut next = Some(start);
        while let Some(at) = next {
            if scroll_by(&mut ui.tree, at, by) {
                return;
            }
            next = ui.tree.nodes[at as usize].parent;
        }
    }
    for at in 0..ui.tree.nodes.len() as u32 {
        if ui.tree.nodes[at as usize].shows && scroll_by(&mut ui.tree, at, by) {
            return;
        }
    }
}

/// Takes scroll `i` along with its bar: the pointer is `by` canvas units from where it took the
/// bar, as the scroll was at `from`.
pub(super) fn drag_bar(tree: &mut Tree, i: u32, from: f32, by: f32) {
    let Some((axis, _)) = scroll(tree, i) else {
        return;
    };
    let inside = i + 1..tree.nodes[i as usize].end;
    let is_bar = |&at: &u32| {
        let node = &tree.nodes[at as usize];
        node.parent == Some(i) && matches!(node.role, Role::Part(Part::Bar, _))
    };
    let Some(bar) = inside.into_iter().find(is_bar) else {
        return;
    };
    let scale = tree.scales[i as usize];
    let track = room(tree, i).size[axis] * scale - tree.rects[bar as usize].size[axis];
    if let Widget::Scroll { at, to, most, .. } = &mut tree.nodes[i as usize].widget {
        *to = (from + by / track.max(1.0) * *most).max(0.0).min(*most);
        *at = *to;
    }
}
