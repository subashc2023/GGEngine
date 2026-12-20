//! Keeps what's gone from a tree, in a tree of its own, until its `leave`s end.
//!
//! A subtree is copied with all it draws, so nothing in the copy points at a node, a style or a
//! text that goes with the next rebuild. Its nodes' `from`, `style` and `item` are the old tree's,
//! and nothing may read them. Its top has no parent, so what moved and clipped it from above is put
//! in its nodes: each `base` takes how far it was moved, and each clip stays.

use std::mem;
use std::ops::Range;

use gg_core::math::Vec2;

use super::edit::fits;
use super::{MOST_NODES, append, clear, now, pack, popup};
use crate::host::Rect;
use crate::node::{Dirty, Going, Highlight, Leaving, Life, Node, Part, Role, Tree, Widget};
use crate::style::{Sheet, Styling};
use crate::ui::UiState;
use crate::{layout, paint};

/// A departure as a rebuild finds its place.
#[derive(Clone, Copy, Debug)]
pub(super) struct Placed {
    departure: Leaving,
    /// The nearest node above it that's still in the tree, by identity. `None` for the view.
    home: Option<u64>,
    /// Where it draws in the old tree: before this node, after the departures of lower numbers
    /// there. One that was the node itself has the highest.
    from: (u32, u32),
}

/// Copies each subtree of `ui`'s tree that its next one, in `spare`, doesn't have, and finds again
/// where each that leaves already draws.
///
/// `ui.compiled` and `ui.handles` are still the tree's own.
pub(super) fn depart(ui: &mut UiState) {
    let UiState {
        compiled,
        handles,
        ambient,
        tree: old,
        spare: new,
        leaving,
        going,
        departures,
        ..
    } = ui;
    let styling = Styling {
        sheet: &compiled.sheet,
        handles,
        ambient,
    };
    let mut placed = mem::take(&mut leaving.binds.placed);
    let homes = leaving.binds.homes.drain(..);
    let known = departures.drain(..).zip(homes);
    placed.extend(known.enumerate().map(|(nth, (departure, home))| Placed {
        departure,
        home,
        from: (departure.before, nth as u32),
    }));
    let mut at = 0;
    while let Some(node) = old.nodes.get(at as usize) {
        if new.by_ident.contains_key(&node.ident) {
            at += 1;
            continue;
        }
        let gone = at..node.end;
        let room = gone.len() <= MOST_NODES.saturating_sub(leaving.nodes.len())
            && fits(&leaving.text, &old.text)
            && fits(&leaving.wrapped, &old.wrapped);
        if room && leaves(old, &gone, styling.sheet) {
            let first = leaving.nodes.len() as u32;
            copy(old, &gone, &styling, leaving, going);
            placed.push(Placed {
                departure: Leaving {
                    first,
                    end: leaving.nodes.len() as u32,
                    before: gone.end,
                    opacity: opacity(old, at),
                    scale: layout::scale_above(old, at as usize),
                    done: false,
                },
                home: (node.parent).map(|parent| old.nodes[parent as usize].ident),
                from: (at, u32::MAX),
            });
        }
        at = gone.end;
    }
    for placed in &mut placed {
        place(placed, old, new);
    }
    placed.sort_unstable_by_key(|placed| (placed.departure.before, placed.from));
    for placed in placed.drain(..) {
        departures.push(placed.departure);
        leaving.binds.homes.push(placed.home);
    }
    leaving.binds.placed = placed;
}

/// Whether a node of `gone` that draws has a `leave`. Without one, all of it goes at once.
fn leaves(old: &Tree, gone: &Range<u32>, sheet: &Sheet) -> bool {
    let nodes = &old.nodes[gone.start as usize..gone.end as usize];
    let leaves = |node: &Node| node.life != Life::Gone && sheet.leave(node.style).is_some();
    nodes.iter().any(leaves)
}

/// Finds the node of `new` that a departure draws before: its next sibling that's kept, else what
/// comes after its parent's last. If the parent went too, it goes by the node above that.
///
/// So it stays over its parent's own panel and under what's after that, as lists change around it.
fn place(placed: &mut Placed, old: &Tree, new: &Tree) {
    let mut next = placed.departure.before;
    let mut home = (placed.home).and_then(|home| old.by_ident.get(&home).copied());
    while let Some(at) = home.filter(|at| now(old, new, *at).is_none()) {
        home = old.nodes[at as usize].parent;
    }
    let (end, last) = match home {
        Some(at) => {
            let kept = now(old, new, at).unwrap_or_default();
            let end = new.nodes.get(kept as usize).map_or(0, |node| node.end);
            (old.nodes[at as usize].end, end)
        }
        // An open drop-down's options are over everything.
        None => {
            let last = popup(new).unwrap_or(new.nodes.len() as u32);
            (old.nodes.len() as u32, last)
        }
    };
    placed.home = home.map(|at| old.nodes[at as usize].ident);
    placed.departure.before = loop {
        if next >= end {
            break last;
        }
        match now(old, new, next) {
            Some(kept) => break kept,
            None => next = old.nodes[next as usize].end,
        }
    };
}

/// How what's above `top` multiplies into its opacity.
fn opacity(old: &Tree, top: u32) -> f32 {
    match (old.binds.drawn, old.nodes[top as usize].parent) {
        (true, _) => paint::opacity_above(old, top as usize),
        // Paint knows by a node's place, which a tree that was never drawn has from the one before.
        (false, above) => above.map_or(1.0, |above| old.opacities[above as usize]),
    }
}

/// How far what's above `top` has moved it from its `base`.
fn moved(old: &Tree, top: u32) -> Vec2 {
    let at = top as usize;
    // Layout too knows by a node's place. Options are under no node, and drawn by their drop-down.
    let popup = matches!(old.nodes[at].role, Role::Part(Part::Options, _));
    if old.binds.drawn && !popup {
        return layout::moved_above(old, at);
    }
    let own = old.glide[at] + old.shown[at].offset;
    let scale = layout::scale_above(old, at);
    if scale > 1e-6 {
        old.rects[at].middle() / scale - old.base[at].middle() - own
    } else {
        Vec2::ZERO
    }
}

/// Appends the nodes `gone` of `old` to `leaving`, with how each goes to `going`.
fn copy(
    old: &Tree,
    gone: &Range<u32>,
    styling: &Styling<'_>,
    leaving: &mut Tree,
    going: &mut Vec<Going>,
) {
    let first = leaving.nodes.len() as u32;
    let moved = moved(old, gone.start);
    let inside = |at: u32| gone.contains(&at).then(|| at - gone.start + first);
    let shifted = |rect: Rect| Rect {
        at: rect.at + moved,
        ..rect
    };
    for at in gone.clone() {
        let (place, at) = (at - gone.start + first, at as usize);
        let node = &old.nodes[at];
        let role = match node.role {
            Role::Highlight(which) => match old.highlights.get(usize::from(which)) {
                Some(was) if inside(was.of).is_some() => {
                    leaving.highlights.push(Highlight {
                        node: place,
                        of: inside(was.of).unwrap_or_default(),
                        child: was.child.and_then(inside),
                        rect: shifted(was.rect),
                        ..*was
                    });
                    Role::Highlight(leaving.highlights.len() as u16 - 1)
                }
                _ => Role::Written,
            },
            // Nothing that it's a part of is here, so it stays where it is.
            Role::Part(..) if at == gone.start as usize => Role::Written,
            role => role,
        };
        let text = &old.text[node.text.start as usize..node.text.end as usize];
        leaving.nodes.push(Node {
            role,
            name: None,
            parent: node.parent.and_then(inside),
            end: node.end - gone.start + first,
            control: node.control.and_then(inside),
            shows: false,
            text: append(&mut leaving.text, text),
            dirty: Dirty::NONE,
            life: match node.life {
                Life::Gone => Life::Gone,
                _ => Life::Leaving { t: 0.0 },
            },
            widget: match &node.widget {
                // What's chosen is a text of its own.
                Widget::Choice { choice, .. } => Widget::Choice {
                    options: 0..0,
                    choice: *choice,
                },
                widget => widget.clone(),
            },
            ..node.clone()
        });
        let look = old.shown[at];
        going.push(styling.going(node.style, &look));
        leaving.target.push(look);
        leaving.shown.push(look);
        leaving.boxes.push(old.boxes[at]);
        leaving.base.push(shifted(old.base[at]));
        leaving.was.push(None);
        leaving.glide.push(old.glide[at]);
        leaving.rects.push(old.rects[at]);
        leaving.clips.push(old.clips[at]);
        leaving.scales.push(old.scales[at]);
        leaving.opacities.push(old.opacities[at]);
        leaving.measured.push(old.measured[at]);
        let lines = old.lines[at].as_ref().map(|lines| {
            let lines = &old.wrapped[lines.start as usize..lines.end as usize];
            append(&mut leaving.wrapped, lines)
        });
        leaving.lines.push(lines);
        let old_soft = &old.line_soft[at];
        let soft_start = leaving.soft_breaks.len() as u32;
        leaving
            .soft_breaks
            .extend_from_slice(&old.soft_breaks[old_soft.start as usize..old_soft.end as usize]);
        leaving
            .line_soft
            .push(soft_start..leaving.soft_breaks.len() as u32);
    }
}

/// Drops the subtrees whose `leave`s have ended, and closes the gaps they leave.
pub(super) fn sweep(ui: &mut UiState) {
    const DROPPED: u32 = u32::MAX;
    let UiState {
        leaving,
        going,
        departures,
        ..
    } = ui;
    if !departures.iter().any(|departure| departure.done) {
        return;
    }
    if departures.iter().all(|departure| departure.done) {
        clear(leaving);
        going.clear();
        departures.clear();
        return;
    }
    let mut swept = mem::take(&mut leaving.binds.swept);
    swept.clear();
    swept.resize(leaving.nodes.len(), 0);
    for gone in departures.iter().filter(|departure| departure.done) {
        swept[gone.first as usize..gone.end as usize].fill(DROPPED);
    }
    let kept = swept.iter_mut().filter(|place| **place != DROPPED);
    for (count, place) in kept.enumerate() {
        *place = count as u32;
    }
    let Tree {
        nodes,
        text,
        wrapped,
        lines,
        soft_breaks,
        line_soft,
        highlights,
        binds,
        ..
    } = leaving;
    let place = |at: &mut u32| *at = swept[*at as usize];
    for (at, node) in nodes.iter_mut().enumerate() {
        if swept[at] != DROPPED {
            node.end = swept[at] + (node.end - at as u32);
            node.parent.iter_mut().for_each(place);
            node.control.iter_mut().for_each(place);
        }
    }
    keep(nodes, &swept);
    keep(lines, &swept);
    keep(line_soft, &swept);
    let texts = nodes.iter_mut().map(|node| &mut node.text);
    pack(text, &mut binds.spare, texts);
    pack(wrapped, &mut binds.spare, lines.iter_mut().flatten());
    let mut write = 0usize;
    for range in line_soft.iter_mut() {
        let src = range.start as usize..range.end as usize;
        let len = src.len();
        debug_assert!(src.start >= write);
        if len > 0 {
            soft_breaks.copy_within(src, write);
        }
        *range = write as u32..(write + len) as u32;
        write += len;
    }
    soft_breaks.truncate(write);
    highlights.retain(|highlight| swept[highlight.node as usize] != DROPPED);
    for (which, highlight) in highlights.iter_mut().enumerate() {
        place(&mut highlight.node);
        place(&mut highlight.of);
        highlight.child.iter_mut().for_each(place);
        nodes[highlight.node as usize].role = Role::Highlight(which as u16);
    }
    keep(&mut leaving.target, &swept);
    keep(&mut leaving.shown, &swept);
    keep(&mut leaving.boxes, &swept);
    keep(&mut leaving.base, &swept);
    keep(&mut leaving.was, &swept);
    keep(&mut leaving.glide, &swept);
    keep(&mut leaving.rects, &swept);
    keep(&mut leaving.clips, &swept);
    keep(&mut leaving.scales, &swept);
    keep(&mut leaving.opacities, &swept);
    keep(&mut leaving.measured, &swept);
    keep(going, &swept);
    let mut done = departures.iter().map(|departure| departure.done);
    leaving.binds.homes.retain(|_| done.next() == Some(false));
    departures.retain_mut(|departure| {
        let length = departure.end - departure.first;
        place(&mut departure.first);
        departure.end = departure.first.saturating_add(length);
        !departure.done
    });
    leaving.binds.swept = swept;

    /// Drops what `list` has for the nodes dropped.
    fn keep<T>(list: &mut Vec<T>, swept: &[u32]) {
        let mut places = swept.iter();
        list.retain(|_| places.next() != Some(&DROPPED));
    }
}
