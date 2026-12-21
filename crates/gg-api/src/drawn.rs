//! The frame last handed to the renderer and the world it drew.

use serde::{Deserialize, Serialize};

use crate::Viewpoint;

/// What the last frame drew, even if the game has since moved on.
///
/// Compare `revision` with the observation's before attributing the picture to an edit.
/// Compare `ticks` separately. A window can draw one world while the next ticks run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Drawn {
    pub run: u64,
    pub generation: u64,
    pub revision: String,
    /// The frame number carried by the shared view ([`crate::view::Run::frame`]).
    pub frame: u64,
    /// Ticks run in the world drawn, with `alpha` the fraction through its last tick shown.
    pub ticks: u64,
    pub alpha: f32,
    /// The viewport revision at handoff. A bare frame bypasses the viewport.
    pub viewport: u64,
    pub source: FrameCamera,
    /// The effective viewpoint after fitting it to the view, absent for non-finite numbers.
    pub viewpoint: Option<Viewpoint>,
    /// The view's size in pixels, absent when it had no area.
    pub size: Option<[u32; 2]>,
    pub output: FrameOutput,
}

/// Where a frame got its viewpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FrameCamera {
    /// The game drew through its own camera, with no camera override.
    Game,
    /// A client's viewport overrode the game's camera.
    Viewport,
    /// A bare capture used the game's camera and bypassed the viewport.
    Own,
    /// A `frames` request supplied the viewpoint.
    Film,
}

/// How far the render thread has taken this frame at the time of the observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FrameOutput {
    /// The main thread handed it off and has no result yet.
    Submitted,
    /// Rendering succeeded. This says nothing about GPU completion, streaming or image quality.
    Rendered,
    /// The renderer skipped this frame, for example during a resize.
    Skipped,
    /// The renderer returned an error.
    Failed,
}
