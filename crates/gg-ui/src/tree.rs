//! Builds a UI's tree from its template and data, and keeps it in step with the data.
//!
//! Package B writes this module. What's here compiles and does nothing: the tree stays empty.

use crate::host::Frame;
use crate::node::Dirty;
use crate::ui::UiState;

/// What binding keeps of a tree: which nodes read what. It's this module's to change.
#[derive(Debug, Default)]
pub(crate) struct Binds {}

/// Step 1: builds the tree again into the spare one, carries state by identity, and swaps them.
///
/// - If the library's revision moved, it takes the file's compiled template from it, with the
///   data's values by name, and finds the host's handles
///   ([`Handles::find`](crate::style::Handles::find)).
/// - A kept node keeps its `life`, its looks, its text's measure and what it holds. A new one is
///   [`Gone`](crate::node::Life::Gone), which motion has enter.
/// - An open drop-down's options are the tree's last nodes
///   ([`widgets::OPTIONS`](crate::widgets::OPTIONS)).
/// - An old node with no match is copied to [`UiState::leaving`] with everything under it.
/// - Indices that [`UiState`] holds are found again, and [`UiState::came`] says where each node
///   was.
/// - Every node is marked for its style.
pub(crate) fn rebuild(_ui: &mut UiState, _frame: &mut Frame<'_>) {}

/// Step 2: works out again what reads a slot that moved, and marks the nodes it changes.
///
/// - An `if` that turned sets [`UiState::stale`], and the tree is built again before step 3.
/// - A text or a bar's value that changed outside every control adds a change to
///   [`UiState::pulses`].
/// - Prompts' texts follow the frame's device and bindings, which `UiState::ambient` doesn't have
///   yet.
/// - Each node's `shows` follows its `show`, those above it, and [`UiState::shown`].
pub(crate) fn rebind(_ui: &mut UiState, _frame: &mut Frame<'_>) {}

/// Called by input as it changes what widget `node` holds.
///
/// The parts that show the value in text take it: a stepper's, a drop-down's. If the value is
/// bound, the next set of its slot puts the data's value back, though it's the one the slot had.
pub(crate) fn touched(_ui: &mut UiState, _node: u32) {}

/// Gives `node` the text `text`, as it's to draw, and marks the tree for layout.
///
/// Input calls it for what's typed, on the field's [`Label`](crate::node::Part::Label).
pub(crate) fn put_text(ui: &mut UiState, node: u32, text: &str) {
    let start = ui.tree.text.len() as u32;
    ui.tree.text.push_str(text);
    ui.texts += 1;
    ui.dirty |= Dirty::LAYOUT;
    let end = ui.tree.text.len() as u32;
    let node = &mut ui.tree.nodes[node as usize];
    (node.text, node.text_version) = (start..end, ui.texts);
}

/// Drops the subtrees whose `leave`s have ended ([`Leaving::done`](crate::node::Leaving)).
pub(crate) fn sweep(_ui: &mut UiState) {}
