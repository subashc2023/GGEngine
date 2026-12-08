//! Writes what a tree draws, as pieces in order.
//!
//! Package C writes this module. What's here compiles and draws nothing.

use crate::host::Paint;
use crate::ui::UiState;

/// Step 7: appends the pieces of `ui`'s shown nodes, in the file's order.
///
/// Each subtree that's leaving draws before the node it was before
/// ([`Leaving::before`](crate::node::Leaving)), from [`UiState::leaving`].
pub(crate) fn paint(_ui: &UiState, _into: &mut Paint) {}
