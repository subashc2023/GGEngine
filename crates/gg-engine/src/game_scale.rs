//! The render scale of the game an app embeds, among the title bar's settings, kept across runs.
//!
//! The app sends it to the game in its viewport ([`gg_api::ViewportSettings::render_scale`]).

use egui::{Align, ComboBox, Layout};

use crate::{Context, MIN_RENDER_SCALE};

/// The file keeping the settings' scale for later runs.
///
/// It holds RON as an `Option<f32>`: `None` for the game's own, else a scale such as `Some(0.5)`.
const KEPT: &str = "game_render_scale.ron";

/// The scales offered, in order, the game's own first.
const OFFERED: [Option<f32>; 5] = [None, Some(1.0), Some(0.75), Some(0.5), Some(0.25)];

/// The settings' label for the line. It tells the line apart from the frame rate's.
pub(crate) const LABEL: &str = "Game render scale";

const TIP: &str = "The share of the game's pixels, across and down, that the game this app shows \
                   renders, upscaled to its view. Game's own leaves it to the game. Kept for \
                   its next runs";

/// What the settings show for `scale`.
fn text(scale: Option<f32>) -> String {
    match scale {
        None => "Game's own".to_owned(),
        Some(scale) => format!("{}%", (scale * 100.0).round()),
    }
}

/// Applies the scale the settings kept to the game `cx` shows, as a windowed run starts.
///
/// It applies the game's own scale if none is kept. Does nothing in an app that embeds no game.
pub(crate) fn start(cx: &mut Context) {
    if cx.dev.embeds_game {
        let scale = kept(cx).flatten();
        cx.set_game_render_scale(scale);
    }
}

/// Adds the scale's line to the title bar's settings `ui`, in an app that embeds a game.
///
/// The line has its label, and right of it a dropdown of the scales offered. A pick applies from
/// the next frame and is kept for the next runs ([`start`]). A scale set elsewhere, such as
/// another client's, shows as it is.
pub(crate) fn settings(ui: &mut egui::Ui, cx: &mut Context) {
    if !cx.dev.embeds_game {
        return;
    }
    let shown = cx.game_render_scale();
    let mut picked = shown;
    ui.horizontal(|ui| {
        ui.label(LABEL).on_hover_text(TIP);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let dropdown = ComboBox::from_id_salt(LABEL)
                .width(crate::chrome::DROPDOWN)
                .selected_text(text(shown));
            dropdown.show_ui(ui, |ui| {
                for scale in OFFERED {
                    ui.selectable_value(&mut picked, scale, text(scale));
                }
            });
        });
    });
    if picked != shown {
        cx.set_game_render_scale(picked);
        cx.keep_text(KEPT, kept_text(picked));
    }
}

/// How `scale` is kept, in RON.
fn kept_text(scale: Option<f32>) -> String {
    match scale {
        None => "None".to_owned(),
        Some(scale) => format!("Some({scale:?})"),
    }
}

/// The scale kept, or `Some(None)` if the game's own is kept.
///
/// `None` if none is kept. Also `None`, with an `engine.state` warning, if it can't be read.
pub(crate) fn kept(cx: &Context) -> Option<Option<f32>> {
    let named = ["the render scale", "the game's own scale applies"];
    cx.kept(KEPT, named, None, read_kept)
}

fn read_kept(text: &str) -> Result<Option<f32>, String> {
    match ron::from_str(text).map_err(|error| error.to_string())? {
        Some(scale) if !(MIN_RENDER_SCALE..=1.0).contains(&scale) => {
            Err(format!("{scale} isn't from {MIN_RENDER_SCALE} to 1"))
        }
        scale => Ok(scale),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(dir: &std::path::Path, embeds: bool) -> Context {
        let mut cx = Context::new(None);
        cx.keep_state_in(dir.to_owned());
        cx.dev.embeds_game = embeds;
        cx
    }

    #[test]
    fn a_kept_scale_reads_back_as_it_was_kept_and_what_isnt_one_is_refused() {
        for scale in OFFERED.into_iter().chain([Some(MIN_RENDER_SCALE)]) {
            assert_eq!(read_kept(&kept_text(scale)), Ok(scale));
        }
        for bad in [
            "Some(0.0)",
            "Some(0.2)",
            "Some(1.5)",
            "Some(-1.0)",
            "Some(NaN)",
            "0.5",
            "Rate(1)",
            "",
            "\u{fffd}",
        ] {
            assert!(read_kept(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_run_starts_at_the_kept_scale_in_an_app_that_embeds_a_game() {
        let scratch = crate::dirs::tests::Scratch::new("game-scale-start");
        let mut cx = context(&scratch.0, true);
        start(&mut cx);
        assert_eq!(cx.game_render_scale(), None, "nothing kept");
        cx.keep_text(KEPT, kept_text(Some(0.5)));
        let mut cx = context(&scratch.0, true);
        start(&mut cx);
        assert_eq!(cx.game_render_scale(), Some(0.5));
        let mut cx = context(&scratch.0, false);
        start(&mut cx);
        assert_eq!(cx.game_render_scale(), None, "no game to scale");
        cx.keep_text(KEPT, "Some(7.0)".to_owned());
        let mut cx = context(&scratch.0, true);
        start(&mut cx);
        assert_eq!(
            cx.game_render_scale(),
            None,
            "unreadable, so the game's own"
        );
    }
}
