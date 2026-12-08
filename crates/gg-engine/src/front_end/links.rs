//! What the front end asks of the display, the mixer and the input.

use crate::Context;

/// Whether the window's display takes HDR.
pub(super) fn hdr_supported(_cx: &Context) -> bool {
    false
}
