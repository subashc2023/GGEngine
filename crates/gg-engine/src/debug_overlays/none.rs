//! What a build without `dev` has of the debug overlays: a layer that does nothing.

use crate::{Context, Layer};

/// A layer that does nothing, in place of a development build's debug overlays. It keeps the app's
/// layers the same in both builds, because a recording names the layers.
#[derive(Default)]
#[non_exhaustive]
pub struct DebugOverlays;

impl Layer for DebugOverlays {}

/// Shows nothing. In a development build, `--overlays` names what it shows.
pub(crate) fn start(_: &mut Context, _: Option<&[String]>) {}
