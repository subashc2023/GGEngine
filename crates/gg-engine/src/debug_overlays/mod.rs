//! Debug overlays: what a development build shows over a game's view.
//!
//! Each overlay is turned on by the bar the key below Esc opens, by `--overlays` or by the tool
//! API's `overlays`.
//!
//! [`DebugOverlays`] is the layer an app adds ([`App::debug_overlays`]). It shows:
//!
//! - the bar;
//! - the Stats menu's numbers in corners of the view;
//! - the Inspect menu's panels. The Inspector panel shows through an [`Inspector`] the layer holds.
//!
//! The World menu's lines draw with the world, like colliders' outlines, so a capture shows them.
//! The Render menu's choices go with the viewport's. The context's [`State`] says which overlays
//! are on, and it is kept between runs beside the dock's layout. A build without `dev` has
//! `none.rs` instead.
//!
//! [`App::debug_overlays`]: crate::App::debug_overlays

mod bar;
pub(crate) mod state;
mod stats;
#[cfg(test)]
mod tests;
pub(crate) mod world;

use std::ops::ControlFlow;
use std::time::Duration;

use egui::Align2;
use gg_core::math::Vec4;

pub(crate) use state::{Overlay, State, keep, start};

use crate::inspector::Showing;
use crate::{Context, DevUi, Event, Inspector, Key, Layer, MouseButton, PerfPanel, Pick};

/// The outline round what the Inspector has picked: linear RGBA and view pixels.
const PICKED: Vec4 = Vec4::new(1.0, 0.55, 0.1, 1.0);
const PICKED_WIDTH: f32 = 2.0;

/// Where the Inspect menu's panels first float in the window, and their offset from there, in
/// points.
///
/// Entities and the Inspector go down the right below the bar, and Performance at the bottom.
const PANELS: [(&str, Align2, [f32; 2]); 3] = [
    ("Entities", Align2::RIGHT_TOP, [-12.0, 48.0]),
    ("Inspector", Align2::RIGHT_TOP, [-12.0, 300.0]),
    ("Performance", Align2::CENTER_BOTTOM, [0.0, -12.0]),
];

/// A development build's debug overlays over a game's view.
///
/// An app adds it as its top overlay ([`App::debug_overlays`](crate::App::debug_overlays)).
///
/// - The key below Esc opens and closes a bar of menus: Stats, Inspect, World, Render and Game,
///   then All off. Each menu is a list of overlays to turn on and off. The key doesn't reach the
///   layers below, and does nothing while a text field has the keys.
/// - While the bar is open, it has the mouse. The window lets a grabbed cursor go, and the mouse's
///   motion doesn't reach the layers below.
/// - Stats: numbers at the view's top left, below the bar while it shows, and the log at its
///   bottom left. Clicks pass through them.
/// - Inspect: the Performance, Entities and Inspector panels, floating over the view. Until moved,
///   Entities and the Inspector go down its right, and Performance at its bottom. With the bar open
///   and Entities or Inspector on, a left click in the view picks what's drawn there for the
///   Inspector, and the Inspector outlines it. Ctrl (Cmd on macOS) adds or removes it instead. The
///   click doesn't reach the layers below.
/// - World: lines and labels drawn with the world. `gg capture` shows them.
/// - Render: a part of shading in place of the view's light, and passes to leave out.
/// - Game: the game's own overlays. [`Context::debug_overlay`] names each as it asks whether it is
///   on.
///
/// Which overlays are on is kept for the app's next runs, unless `--overlays` names them. The tool
/// API's `overlays` reads and sets them. A build without `dev` has a layer that does nothing.
#[derive(Default)]
pub struct DebugOverlays {
    inspector: Inspector,
    /// A click's pick until its answer comes, and whether it adds or removes instead of picking.
    picking: Option<(Pick, bool)>,
    stats: stats::Stats,
}

impl DebugOverlays {
    /// Whether a click in the view picks for the Inspector. It does while the bar is open and
    /// Entities or Inspector is on.
    fn picks(cx: &Context) -> bool {
        let state = &cx.dev.overlays;
        state.bar && (state.on(Overlay::Entities) || state.on(Overlay::Inspector))
    }

    /// Hands the Inspector the answer to a click's pick, once it comes.
    fn take_pick(&mut self, cx: &Context) {
        let Some((ticket, toggles)) = self.picking else {
            return;
        };
        let Some(&(_, id)) = cx.picked().iter().find(|(pick, _)| *pick == ticket) else {
            return;
        };
        self.picking = None;
        let link = self.inspector.link();
        match id {
            Some(id) if toggles => link.toggle(id),
            id => link.pick(id),
        }
    }
}

impl Layer for DebugOverlays {
    fn attach(&mut self, cx: &mut Context) {
        cx.dev.overlays.engine = true;
        self.inspector.attach(cx);
    }

    fn restored(&mut self, cx: &mut Context) {
        cx.dev.overlays.engine = true;
        self.inspector.restored(cx);
    }

    fn update(&mut self, cx: &mut Context, dt: Duration) {
        self.inspector.update(cx, dt);
        self.take_pick(cx);
        let state = &cx.dev.overlays;
        if (state.on(Overlay::Entities) || state.on(Overlay::Inspector))
            && let Some(id) = self.inspector.link().picked()
        {
            cx.outline(id, PICKED, PICKED_WIDTH);
        }
        self.stats.update(cx, dt);
    }

    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        self.stats.event(event);
        match *event {
            Event::Key {
                key: Key::Backquote,
                pressed: true,
                repeat,
            } => {
                if !repeat {
                    cx.dev.overlays.bar = !cx.dev.overlays.bar;
                }
                ControlFlow::Break(())
            }
            Event::MouseButton {
                button: MouseButton::Left,
                pressed: true,
            } if Self::picks(cx) => {
                let toggles = cx.raw_input().command_down();
                if let Some(at) = cx.raw_input().cursor()
                    && let Some(ticket) = cx.pick(at)
                {
                    self.picking = Some((ticket, toggles));
                }
                ControlFlow::Break(())
            }
            // The bar has the mouse: a grabbed look doesn't turn under it.
            Event::MouseMotion { .. } if cx.dev.overlays.bar => ControlFlow::Break(()),
            _ => ControlFlow::Continue(()),
        }
    }

    fn dev_ui(&mut self, cx: &mut Context, ui: &mut DevUi<'_>) {
        let top = match cx.dev.overlays.bar {
            true => bar::show(&mut cx.dev.overlays, ui.egui()),
            false => 0.0,
        };
        self.stats.show(cx, ui.egui(), top);
        // The panels start apart from each other and from the stats at the top left.
        for (panel, align, offset) in PANELS {
            ui.float_new(panel, align, offset.into());
        }
        let state = &cx.dev.overlays;
        if state.on(Overlay::Performance) {
            PerfPanel.dev_ui(cx, ui);
        }
        let state = &cx.dev.overlays;
        let (entities, inspector) = (state.on(Overlay::Entities), state.on(Overlay::Inspector));
        if entities || inspector {
            self.inspector.showing = Showing {
                entities,
                inspector,
                menus: false,
            };
            self.inspector.dev_ui(cx, ui);
        }
        keep(cx);
    }
}
