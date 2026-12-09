//! Where the focus goes: by a move, by Tab, by code, and when its node can't have it any more.

use super::places::{above, place, reachable, reveal, scrolled_out, within};
use super::{Had, focused, takes_focus, tell, widgets, works};
use crate::host::{Control, UiEvent, Way};
use crate::node::{Dirty, Role, Tree, Widget, hash};
use crate::style::{Cue, Event};
use crate::template::Group;
use crate::ui::UiState;

/// Moves the focus to control `node`, or into container `node`, for code: no sound, no event.
///
/// A node that's hidden or disabled gets it once it can take it, unless input moves it before.
/// Until a container has a control that can, the focus stays where it is. `afresh` has the groups
/// in the container forget what had it.
pub(crate) fn focus(ui: &mut UiState, node: u32, afresh: bool) {
    if afresh {
        let UiState { tree, input, .. } = ui;
        input.remembered.retain(|(group, _)| {
            let at = tree.by_ident.get(group);
            !at.is_some_and(|&at| within(tree, at, node))
        });
    }
    let to = into(ui, node, |at| takes_focus(&ui.tree, at));
    if ui.open.is_some_and(|open| Some(open.node) != to) {
        widgets::close(ui);
    }
    match to {
        Some(to) => give(ui, to),
        None if !ui.shown && ui.tree.nodes[node as usize].kind.is_control() => {
            ui.focus = Some(node);
        }
        None => {}
    }
    ui.input.wished = ui.tree.nodes.get(node as usize).map(|node| node.ident);
    ui.input.reveals = true;
}

/// Gives control `node` the focus, which each group it's in remembers. A text field's caret goes to
/// its end.
fn give(ui: &mut UiState, node: u32) {
    ui.focus = Some(node);
    ui.input.loose = false;
    let ident = ui.tree.nodes[node as usize].ident;
    ui.input.had = Some(Had { ident, gone: None });
    let typed = super::field::text(&ui.tree, node).map(|text| text.len() as u32);
    if let Widget::Field { caret, from, .. } = &mut ui.tree.nodes[node as usize].widget {
        let end = typed.unwrap_or_default();
        (*caret, *from) = (end, end);
        ui.dirty |= Dirty::LAYOUT;
    }
    let remembered = &mut ui.input.remembered;
    // Groups made for a list's items may come and go for as long as the UI runs.
    if remembered.len() >= 64 {
        remembered.retain(|(group, _)| ui.tree.by_ident.contains_key(group));
    }
    for at in above(&ui.tree, node) {
        if group(ui, at).is_none() {
            continue;
        }
        let of = ui.tree.nodes[at as usize].ident;
        let remembered = &mut ui.input.remembered;
        match remembered.iter_mut().find(|(group, _)| *group == of) {
            Some((_, child)) => *child = ident,
            None => remembered.push((of, ident)),
        }
    }
}

/// Moves the focus to `node` for the pointer, which is over it already.
pub(super) fn point_to(ui: &mut UiState, node: u32) -> Option<UiEvent> {
    give(ui, node);
    ui.input.wished = None;
    tell(ui, node, Event::Focus, Cue::Focus);
    Some(UiEvent::Focused(ui.name_of(node)?.clone()))
}

/// Moves the focus to `node` for a key or a pad, scrolled into view: after the next layout, for one
/// that none has placed.
pub(super) fn move_to(ui: &mut UiState, node: u32) -> Option<UiEvent> {
    match ui.tree.base[node as usize].size.max_element() > 0.0 {
        true => reveal(&mut ui.tree, node),
        false => ui.input.reveals = true,
    }
    point_to(ui, node)
}

/// The group that container `node` is.
fn group(ui: &UiState, node: u32) -> Option<&Group> {
    let node = &ui.tree.nodes[node as usize];
    match node.role {
        Role::Part(..) => None,
        _ => ui.compiled.template.node(node.from).group.as_ref(),
    }
}

/// The innermost group that node `node` is in.
fn group_over(ui: &UiState, node: u32) -> Option<u32> {
    above(&ui.tree, node).find(|&at| group(ui, at).is_some())
}

fn named(tree: &Tree, name: &str) -> Option<u32> {
    let found = tree.by_name.get(&hash(name)).copied();
    found.filter(|&at| tree.nodes[at as usize].name.as_deref() == Some(name))
}

/// Where the focus goes for the node named `name` in a file, of the controls that `takes`.
fn wanted(ui: &UiState, name: &str, takes: impl Fn(u32) -> bool) -> Option<u32> {
    into(ui, named(&ui.tree, name)?, takes)
}

/// Control `node` itself, or where the focus goes as it comes into container `node`: to the control
/// its groups say, else to its first. Only to one that `takes`.
fn into(ui: &UiState, node: u32, takes: impl Fn(u32) -> bool) -> Option<u32> {
    let found = first_in(&ui.tree, node, &takes)?;
    if found == node {
        return Some(node);
    }
    let goes = enter(ui, found, |group| !within(&ui.tree, group, node));
    Some(if takes(goes) { goes } else { found })
}

/// Control `node` itself, or the first one in container `node`, of those that `takes`.
fn first_in(tree: &Tree, node: u32, takes: impl Fn(u32) -> bool) -> Option<u32> {
    let written = &tree.nodes[node as usize];
    let end = match written.kind.is_control() {
        true => node + 1,
        false => written.end,
    };
    (node..end).find(|&at| takes(at))
}

/// What a move finds.
pub(super) enum Found {
    To(u32),
    /// Nothing, at the end of a row or a column of controls.
    End,
    /// Nothing, where no control is that way or the other.
    Nothing,
}

/// Where a move `way` goes from `from`.
///
/// It looks in the innermost group first, then in each group around that, then everywhere. A group
/// that wraps goes round at its end for a fresh press and stops there for a repeat. A group that
/// traps is never left.
///
/// A move into a group goes to the control that last had the focus there, or else to its `first`.
pub(super) fn find(ui: &UiState, from: u32, way: Way, repeat: bool) -> Found {
    let innermost = group_over(ui, from);
    let mut scope = innermost;
    loop {
        if let Some(to) = nearest(ui, from, way, scope) {
            return Found::To(enter(ui, to, |group| within(&ui.tree, from, group)));
        }
        let rules = scope.and_then(|scope| group(ui, scope));
        if rules.is_some_and(|group| group.wrap)
            && let Some(round) = farthest(ui, from, way, scope)
        {
            return if repeat { Found::End } else { Found::To(round) };
        }
        let trapped = rules.is_some_and(|group| group.trap);
        scope = match scope {
            Some(scope) if !trapped => group_over(ui, scope),
            _ => {
                let end = farthest(ui, from, way, innermost).is_some();
                return if end { Found::End } else { Found::Nothing };
            }
        };
    }
}

/// How one control lies from another, along a way.
struct Lies {
    /// How far, from middle to middle.
    along: f32,
    /// How far to the side.
    aside: f32,
    /// Whether they overlap to the side: a row's controls, going left or right.
    level: bool,
}

/// How control `to` lies from `from`, if it's `way` of it.
///
/// One that isn't level is that way only if all of it is past all of the other. So left and right
/// in a column don't go to a wider or a narrower entry above or below.
fn lies(tree: &Tree, from: u32, to: u32, way: Way) -> Option<Lies> {
    let (here, there) = (place(tree, from), place(tree, to));
    let (axis, back) = match way {
        Way::Left => (0, true),
        Way::Right => (0, false),
        Way::Up => (1, true),
        Way::Down => (1, false),
    };
    let off = there.middle() - here.middle();
    let side = 1 - axis;
    let (along, gap) = match back {
        true => (-off[axis], here.at[axis] - there.end()[axis]),
        false => (off[axis], there.at[axis] - here.end()[axis]),
    };
    let level = there.at[side] < here.end()[side] && here.at[side] < there.end()[side];
    let lies = along > 1e-3 && (level || gap > -1e-3);
    lies.then_some(Lies {
        along,
        aside: off[side].abs(),
        level,
    })
}

/// Whether control `to` is `way` of `from` and level with it, as in a row.
pub(super) fn beside(tree: &Tree, from: u32, to: u32, way: Way) -> bool {
    lies(tree, from, to, way).is_some_and(|lies| lies.level)
}

/// The controls in `scope`, or everywhere, that layout has placed.
fn controls(ui: &UiState, scope: Option<u32>) -> impl Iterator<Item = u32> + '_ {
    let tree = &ui.tree;
    let range = match scope {
        Some(scope) => scope + 1..tree.nodes[scope as usize].end,
        None => 0..tree.nodes.len() as u32,
    };
    range.filter(|&at| {
        let placed = tree.base[at as usize].size.max_element() > 0.0;
        tree.nodes[at as usize].kind.is_control() && placed && takes_focus(tree, at)
    })
}

/// The control in `scope` other than `from` that a move may go to and that `rank` gives the least,
/// of those it gives one. The first of equals.
///
/// Whether a move may go somewhere takes a look at every node, so only the best is asked, then the
/// next best.
fn best(
    ui: &UiState,
    from: u32,
    scope: Option<u32>,
    rank: impl Fn(u32) -> Option<(bool, bool, f32)>,
) -> Option<u32> {
    let mut refused = None;
    loop {
        let ranked = controls(ui, scope)
            .filter(|&at| at != from)
            .filter_map(|at| Some((rank(at)?, at)))
            .filter(|ranked| refused.is_none_or(|refused| *ranked > refused));
        let best = ranked.reduce(|best, ranked| if ranked < best { ranked } else { best })?;
        if reachable(&ui.tree, best.1) {
            return Some(best.1);
        }
        refused = Some(best);
    }
}

/// The nearest control `way` of `from` in `scope`.
///
/// Those level with it come first, by how far along the way they are. Others count how far aside
/// they are twice. One that a scroll elsewhere hides now comes after every one in view.
fn nearest(ui: &UiState, from: u32, way: Way, scope: Option<u32>) -> Option<u32> {
    best(ui, from, scope, |at| {
        let lies = lies(&ui.tree, from, at, way)?;
        let far = match lies.level {
            true => lies.along,
            false => lies.along + lies.aside * 2.0,
        };
        Some((scrolled_out(&ui.tree, at, from), !lies.level, far))
    })
}

/// The farthest control in `scope` the other way from `way`, where a group that wraps goes round
/// to.
fn farthest(ui: &UiState, from: u32, way: Way, scope: Option<u32>) -> Option<u32> {
    let back = match way {
        Way::Left => Way::Right,
        Way::Right => Way::Left,
        Way::Up => Way::Down,
        Way::Down => Way::Up,
    };
    best(ui, from, scope, |at| {
        let lies = lies(&ui.tree, from, at, back)?;
        let near = match lies.level {
            true => -lies.along,
            false => lies.aside * 2.0 - lies.along,
        };
        Some((false, !lies.level, near))
    })
}

/// Where the focus goes as it comes to control `to`: for the outermost group it enters that says,
/// the control it remembers or its `first`. `inside` says which groups it's in already.
fn enter(ui: &UiState, to: u32, inside: impl Fn(u32) -> bool) -> u32 {
    let tree = &ui.tree;
    let mut goes = to;
    for at in above(tree, to).take_while(|&at| !inside(at)) {
        let Some(group) = group(ui, at) else {
            continue;
        };
        let ident = tree.nodes[at as usize].ident;
        let remembered = ui.input.remembered.iter();
        let remembered = remembered
            .filter(|(of, _)| *of == ident)
            .find_map(|(_, child)| tree.by_ident.get(child).copied());
        let takes = |child| within(tree, child, at) && reachable(tree, child);
        let first = || first_in(tree, named(tree, group.first.as_ref()?)?, takes);
        if let Some(child) = remembered.filter(|&child| takes(child)).or_else(first) {
            goes = child;
        }
    }
    goes
}

/// The control that gets the focus when nothing has it: the one the file names, or the first.
fn first(ui: &UiState) -> Option<u32> {
    let tree = &ui.tree;
    let written = ui.compiled.template.focus.as_ref();
    let written = written.and_then(|name| wanted(ui, name, |at| reachable(tree, at)));
    if written.is_some() {
        return written;
    }
    let first = (0..tree.nodes.len() as u32).find(|&at| reachable(tree, at))?;
    Some(enter(ui, first, |_| false))
}

/// Leaves the UI without a focus until something gives it one
/// ([`InputState::loose`](super::InputState::loose)).
/// The player's letting go wins over a focus code asked for before the next update.
pub(super) fn let_go(ui: &mut UiState) {
    ui.focus = None;
    ui.input.loose = true;
    ui.input.wished = None;
}

/// Gives the focus to the [`first`] control, for a move or a press with no focus.
pub(super) fn begin(ui: &mut UiState) -> Option<UiEvent> {
    let first = first(ui)?;
    move_to(ui, first)
}

/// Moves the focus to the next control in the file's order, or the one before if `back`, and round.
/// It stays in a group that traps.
pub(super) fn tab(ui: &mut UiState, back: bool) -> Option<UiEvent> {
    let tree = &ui.tree;
    let focus = focused(ui);
    let trap = focus.and_then(|focus| {
        above(tree, focus).find(|&at| group(ui, at).is_some_and(|group| group.trap))
    });
    let (start, end) = match trap {
        Some(trap) => (trap, tree.nodes[trap as usize].end),
        None => (0, tree.nodes.len() as u32),
    };
    let takes = |&at: &u32| reachable(tree, at);
    let next = match (focus, back) {
        (None, false) => (start..end).find(takes),
        (None, true) => (start..end).rev().find(takes),
        (Some(at), false) => (at + 1..end).chain(start..at).find(takes),
        (Some(at), true) => (start..at).rev().chain((at + 1..end).rev()).find(takes),
    };
    move_to(ui, next?)
}

/// The group that traps the focus now: the last that shows, which draws over the others.
fn top_trap(ui: &UiState) -> Option<u32> {
    let traps = |&at: &u32| {
        ui.tree.nodes[at as usize].shows && group(ui, at).is_some_and(|group| group.trap)
    };
    let mut nodes = match ui.compiled.template.traps {
        true => 0..ui.tree.nodes.len() as u32,
        false => 0..0,
    };
    nodes.rfind(traps)
}

/// The button that `shortcut` presses: the last in the file's order that shows and isn't disabled,
/// of those in the group that traps the focus, if one does.
pub(super) fn shortcut(ui: &UiState, shortcut: Control) -> Option<u32> {
    let template = &ui.compiled.template;
    if !template.shortcuts {
        return None;
    }
    let tree = &ui.tree;
    let mut nodes = match top_trap(ui) {
        Some(trap) => trap..tree.nodes[trap as usize].end,
        None => 0..tree.nodes.len() as u32,
    };
    nodes.rfind(|&at| {
        let from = tree.nodes[at as usize].from;
        works(tree, at) && template.node(from).shortcut == Some(shortcut)
    })
}

/// Gives the focus to a group that traps as it shows, such as a dialog's, and back to what had it
/// as the group goes.
///
/// It goes to the group's `first`, though it remembers another: a question asked again starts at
/// the same answer. In a UI that had no focus yet, the file's own comes before that.
fn trap(ui: &mut UiState) {
    let mut back = None;
    while let Some(&(trap, before)) = ui.input.traps.last() {
        let at = ui.tree.by_ident.get(&trap);
        if at.is_some_and(|&at| ui.tree.nodes[at as usize].shows) {
            break;
        }
        ui.input.traps.pop();
        back = before;
    }
    let back = back.and_then(|ident| ui.tree.by_ident.get(&ident).copied());
    if let Some(back) = back.filter(|&at| focused(ui).is_none() && takes_focus(&ui.tree, at)) {
        give(ui, back);
        ui.input.reveals = true;
    }
    let tree = &ui.tree;
    let Some(top) = top_trap(ui) else {
        return;
    };
    let (ident, end) = (tree.nodes[top as usize].ident, tree.nodes[top as usize].end);
    if ui.input.traps.iter().any(|(known, _)| *known == ident) {
        return;
    }
    let Some(any) = (top + 1..end).find(|&at| takes_focus(tree, at)) else {
        return;
    };
    let focus = focused(ui);
    let before = focus.map(|focus| tree.nodes[focus as usize].ident);
    let inside = focus.is_some_and(|focus| within(tree, focus, top));
    let written = (ui.compiled.template.focus.as_ref()).filter(|_| ui.input.had.is_none());
    let first = group(ui, top).and_then(|group| group.first.as_ref());
    let given = written.into_iter().chain(first);
    let takes = |at| within(tree, at, top) && takes_focus(tree, at);
    let to = given.filter_map(|name| wanted(ui, name, takes)).next();
    let to = to.unwrap_or_else(|| enter(ui, any, |group| !within(tree, group, top)));
    ui.input.traps.push((ident, before.filter(|_| !inside)));
    if !inside {
        give(ui, to);
        ui.input.reveals = true;
    }
}

/// Sees to the focus as a frame's values are in: to what code asked for, to a group that traps it,
/// and to a focus whose node can't have it any more.
///
/// A hidden UI keeps its focus. A UI that had a focus gets one whenever a control can take it.
pub(crate) fn keep(ui: &mut UiState) {
    if !ui.shown {
        return;
    }
    let wished = (ui.input.wished).and_then(|ident| ui.tree.by_ident.get(&ident).copied());
    let wished = wished.and_then(|at| into(ui, at, |at| takes_focus(&ui.tree, at)));
    if let Some(wished) = wished {
        if ui.focus != Some(wished) {
            give(ui, wished);
            ui.input.reveals = true;
        }
        ui.input.wished = None;
    }
    trap(ui);
    if let Some(focus) = focused(ui) {
        let ident = ui.tree.nodes[focus as usize].ident;
        if ui.input.had.is_none_or(|had| had.ident != ident) {
            ui.input.had = Some(Had { ident, gone: None });
        }
        return;
    }
    if ui.input.loose {
        ui.focus = None;
        return;
    }
    // Better one that's covered, or clipped as layout last had it, than none.
    let any = || (0..ui.tree.nodes.len() as u32).find(|&at| takes_focus(&ui.tree, at));
    let next = match ui.input.had {
        Some(had) => again(ui, had).or_else(any),
        None => (ui.compiled.template.focus.as_ref())
            .and_then(|name| wanted(ui, name, |at| takes_focus(&ui.tree, at))),
    };
    match next {
        Some(next) => {
            give(ui, next);
            ui.input.reveals = true;
        }
        None => ui.focus = None,
    }
}

/// Where the focus goes from what `had` it: back there if it can take it again, else to a control
/// near it.
fn again(ui: &UiState, had: Had) -> Option<u32> {
    let tree = &ui.tree;
    let here = tree.by_ident.get(&had.ident).copied();
    if let Some(here) = here.filter(|&at| takes_focus(tree, at)) {
        return Some(here);
    }
    let gone = match here {
        Some(here) => {
            let node = &tree.nodes[here as usize];
            Some((node.parent, node.end))
        }
        None => had.gone,
    };
    let Some((mut scope, mut at)) = gone else {
        return first(ui);
    };
    // In the container it was in, the next control, else the one before. Then the same in what
    // that's in, and so on out.
    loop {
        let (start, end) = match scope {
            Some(scope) => (scope + 1, tree.nodes[scope as usize].end),
            None => (0, tree.nodes.len() as u32),
        };
        let takes = |&at: &u32| reachable(tree, at);
        let before = || {
            let (mut child, mut found) = (start, None);
            while child < at {
                let next = tree.nodes[child as usize].end;
                // Its first control: a page before this one opens at its top.
                found = (child..next).find(takes).or(found);
                child = next;
            }
            found
        };
        let found = (at..end).find(takes).or_else(before);
        if let Some(found) = found {
            let inside = |group| scope.is_some_and(|scope| within(tree, scope, group));
            return Some(enter(ui, found, inside));
        }
        let outer = scope?;
        (scope, at) = (
            tree.nodes[outer as usize].parent,
            tree.nodes[outer as usize].end,
        );
    }
}

/// After a rebuild: finds where what had the focus was, if it's gone.
pub(crate) fn rebuilt(ui: &mut UiState) {
    let (tree, old) = (&ui.tree, &ui.spare);
    let Some(had) = &mut ui.input.had else {
        return;
    };
    if tree.by_ident.contains_key(&had.ident) {
        had.gone = None;
        return;
    }
    let now = |was: u32| {
        let node = old.nodes.get(was as usize)?;
        tree.by_ident.get(&node.ident).copied()
    };
    let Some(&(mut was)) = old.by_ident.get(&had.ident) else {
        // Gone in a rebuild before this one.
        let scope = had.gone.and_then(|(scope, _)| now(scope?));
        had.gone = Some((scope, scope.map_or(0, |scope| scope + 1)));
        return;
    };
    // The innermost node it was in that's still here, or none for the view.
    let scope = loop {
        match old.nodes[was as usize].parent {
            None => break None,
            Some(parent) => match now(parent) {
                Some(scope) => break Some((parent, scope)),
                None => was = parent,
            },
        }
    };
    // It was after the last of its siblings before it that's still there.
    let (mut sibling, mut at) = match scope {
        Some((parent, scope)) => (parent + 1, scope + 1),
        None => (0, 0),
    };
    let scope = scope.map(|(_, scope)| scope);
    while sibling < was {
        if let Some(kept) = now(sibling)
            && tree.nodes[kept as usize].parent == scope
        {
            at = tree.nodes[kept as usize].end;
        }
        sibling = old.nodes[sibling as usize].end;
    }
    had.gone = Some((scope, at));
}
