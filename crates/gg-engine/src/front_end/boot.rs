//! The boot: the engine's mark on black, then the game's cards. Any button goes on to the title.
//!
//! The mark goes by its sound's own time, so its light lands on the sound's accent whatever the
//! device and the frames took. A run that plays no sound goes by its frames.

use std::time::Duration;

use super::screen::{Cue, Go, Here, LONGEST_STEP, Screen, is_press};
use crate::Event;
use crate::game_ui::UiEvent;

/// Where the sting's accent is, in seconds.
const ACCENT: f32 = 0.9;

/// How long the mark shows before it goes, and each card, in seconds.
const MARK: f32 = 2.7;
const CARD: f32 = 1.8;

/// The longest wait for the mark to load and frames to come quickly, and then for the sound's
/// device, in seconds.
const LONGEST_WAIT: f32 = 1.0;

/// The frames it takes to hear whether the mark has streamed to the GPU ([`Context::loading`]).
///
/// [`Context::loading`]: crate::Context::loading
const HEARS: u32 = 4;

/// How long the sting takes to fade as the mark is skipped.
const SKIP: Duration = Duration::from_millis(300);

#[derive(Default)]
pub(super) struct Boot {
    step: Step,
    /// Seconds in the step. Those of the mark are its sound's.
    since: f32,
    /// Frames since the run opened.
    frames: u32,
    /// What shows, or is to: the mark, then each card from 1.
    at: usize,
    /// Whether the player pressed something.
    skips: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Step {
    /// Waits for the mark's image, and for a frame that isn't long, as those that load a game are.
    #[default]
    Settles,
    /// The sting was played, and its device may still open.
    Listens,
    Shows,
    Leaves,
}

impl Boot {
    fn go(&mut self, step: Step) {
        (self.step, self.since) = (step, 0.0);
    }

    /// Shows what's at [`at`](Self::at). False after the last card.
    fn show(&mut self, here: &mut Here<'_>) -> bool {
        let game = here.shared.game.clone();
        if let Some(at) = self.at.checked_sub(1) {
            let Some(card) = game.cards.get(at) else {
                return false;
            };
            here.set("card", card);
        }
        here.set("shows", if self.at == 0 { "mark" } else { "card" });
        here.ui.show(here.cx, true);
        self.go(Step::Shows);
        true
    }
}

impl Screen for Boot {
    fn file(&self) -> (&'static str, &'static str) {
        let text = include_str!("../../assets/front_end/boot.ui");
        ("ui/front_end/boot.ui", text)
    }

    fn open(&mut self, here: &mut Here<'_>) {
        here.ui.show(here.cx, false);
    }

    fn raw(&mut self, _here: &mut Here<'_>, event: &Event<'_>) -> Option<Go> {
        self.skips |= is_press(event);
        Some(Go::Stay)
    }

    fn on(&mut self, _here: &mut Here<'_>, _event: &UiEvent) -> Go {
        Go::Stay
    }

    fn update(&mut self, here: &mut Here<'_>, dt: f32) -> Go {
        // Until what's behind has loaded, there's nothing better to show.
        if self.skips && here.shared.loaded(here.cx) {
            here.cx.stop_interface_sounds(SKIP);
            return Go::Title;
        }
        self.since += dt;
        self.frames = self.frames.saturating_add(1);
        let heard = here.cx.interface_sound_at();
        let waited = self.since > LONGEST_WAIT;
        let streamed = self.frames > HEARS && here.cx.loading().streaming.is_empty();
        match self.step {
            Step::Settles if streamed && dt < LONGEST_STEP || waited => {
                here.shared.cues.play(here.cx, Cue::Sting);
                self.go(Step::Listens);
            }
            Step::Listens if heard != Some(0.0) => {
                self.show(here);
            }
            // Better no sound than one that comes after its light.
            Step::Listens if waited => {
                here.cx.stop_interface_sounds(Duration::ZERO);
                self.show(here);
            }
            Step::Shows => {
                if self.at == 0 {
                    self.since = self.since.max(heard.unwrap_or(0.0));
                    here.set("lit", self.since >= ACCENT);
                }
                if self.since >= if self.at == 0 { MARK } else { CARD } {
                    here.ui.show(here.cx, false);
                    self.go(Step::Leaves);
                }
            }
            Step::Leaves if !here.ui.showing(here.cx) => {
                self.at += 1;
                if !self.show(here) {
                    return Go::Title;
                }
            }
            _ => {}
        }
        Go::Stay
    }

    fn rests(&self) -> bool {
        false
    }
}
