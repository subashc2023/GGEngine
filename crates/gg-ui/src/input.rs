//! What input does to a UI: the focus, presses, widgets' values and text editing, and the states
//! that follow.
//!
//! Package D writes this module. What's here compiles and takes no input.

use gg_core::math::Vec2;

use crate::host::{Frame, Input, UiEvent, Way};
use crate::ui::UiState;

/// What input keeps between events: the way that's held and for how long, what each group last
/// had focused. It's this module's to change.
#[derive(Debug, Default)]
pub(crate) struct InputState {}

/// Applies `input`, and asks for its sounds in [`UiState::sounds`]. At most one event comes of it.
pub(crate) fn apply(
    _ui: &mut UiState,
    _frame: &mut Frame<'_>,
    _input: Input<'_>,
) -> Option<UiEvent> {
    None
}

/// Step 3: gives each node the states that hold of it now ([`States`](crate::node::States)), and
/// marks for its style each node whose style heeds one that changed
/// ([`Sheet::heeds`](crate::style::Sheet::heeds)).
///
/// On the first run it gives the focus to the node the file names
/// ([`Template::focus`](crate::template::Template)), unless something has it.
/// `UiState::ambient` is the frame's by now.
pub(crate) fn states(_ui: &mut UiState) {}

/// The way that's held, if it's due again after `dt` more seconds.
pub(crate) fn repeat(_ui: &mut UiState, _dt: f32) -> Option<Way> {
    None
}

/// Lets go of everything held, as a UI is hidden or takes no more input.
pub(crate) fn let_go(ui: &mut UiState) {
    ui.held = None;
}

/// Moves the focus to control `node` for code: no sound, no event.
pub(crate) fn focus(ui: &mut UiState, node: u32) {
    ui.focus = Some(node);
}

/// See [`Ui::pointer_over`](crate::Ui::pointer_over).
pub(crate) fn pointer_over(_ui: &UiState, _at: Vec2) -> bool {
    false
}

/// See [`Ui::takes`](crate::Ui::takes). Asked only of a UI that input reaches.
pub(crate) fn takes(_ui: &UiState, _input: &Input<'_>) -> bool {
    false
}
