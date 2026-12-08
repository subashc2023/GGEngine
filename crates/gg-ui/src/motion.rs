//! Moves what's shown to what styles ask for: transitions, `enter`, `leave`, pulses, loops and
//! highlights.
//!
//! Package D writes this module. What's here shows every node as its style has it, at once.

use crate::node::{Dirty, Life, Node, Role, Widget};
use crate::ui::UiState;
use crate::widgets;

/// What motion keeps of a UI's nodes between frames, by identity where a rebuild may come between.
/// It's this module's to change.
#[derive(Debug, Default)]
pub(crate) struct MotionState {}

/// After a rebuild: moves what's kept by a node's index to the index the node has now
/// ([`UiState::came`]).
pub(crate) fn rebuilt(_ui: &mut UiState) {}

/// Step 5: moves `shown` toward `target` for `dt` seconds, and [`Share`](Widget::Share)s toward
/// their widgets' values.
///
/// - It starts and moves on each node's `life`, from its `shows`.
/// - It takes [`UiState::pulses`].
/// - It moves the leaving tree's nodes from `target` to their `going`, and marks the departures
///   that ended.
///
/// It gives what changed: `LAYOUT` if a text's size or tracking did, or a node came or went.
pub(crate) fn step(ui: &mut UiState, _dt: f32) -> Dirty {
    ui.tree.shown.clone_from(&ui.tree.target);
    for at in 0..ui.tree.nodes.len() {
        let shows = ui.tree.nodes[at].shows;
        ui.tree.nodes[at].life = if shows { Life::Alive } else { Life::Gone };
        if let Widget::Share(_) = ui.tree.nodes[at].widget
            && let Some(share) = owner(ui, at).and_then(|owner| widgets::share(&owner.widget))
        {
            ui.tree.nodes[at].widget = Widget::Share(share);
        }
    }
    for departure in &mut ui.departures {
        departure.done = true;
    }
    ui.pulses.clear();
    Dirty::NONE
}

/// The widget that node `at` is a part of.
fn owner(ui: &UiState, mut at: usize) -> Option<&Node> {
    while let Role::Part(..) = ui.tree.nodes[at].role {
        at = ui.tree.nodes[at].parent? as usize;
    }
    ui.tree.nodes.get(at)
}

/// After layout, before rectangles settle: moves glides toward nothing and highlights toward their
/// children.
///
/// A node that layout moved, by its `was` and `base`, starts a glide from where it was.
pub(crate) fn travel(_ui: &mut UiState, _dt: f32) {}
