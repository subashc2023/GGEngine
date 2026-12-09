//! A question and its answers, in the menu's own layout ([`Question`](super::screen::Question)).

use super::rows::Lights;
use super::screen::{Go, Here, Screen};
use crate::game_ui::{UiEvent, number_of};

#[derive(Default)]
pub(super) struct Ask {
    /// Seconds since it was asked.
    asked: f32,
}

impl Screen for Ask {
    fn file(&self) -> (&'static str, &'static str) {
        let text = include_str!("../../assets/front_end/ask.ui");
        ("ui/front_end/ask.ui", text)
    }

    fn open(&mut self, here: &mut Here<'_>) {
        self.asked = 0.0;
        let question = here.shared.question.clone();
        here.set("title", &*question.title);
        here.set("text", &*question.text);
        here.set("picture", question.picture);
        Lights::read(here.cx).set(here);
        let back = question.answers.get(question.back);
        here.set("back", back.map_or("Back", String::as_str));
        let silence = question.wait.map(|(_, answer)| answer);
        here.set("waits", silence.is_some());
        here.set("most", question.wait.map_or(1.0, |(seconds, _)| seconds));
        let mut list = here.list("answers");
        for (at, answer) in question.answers.iter().enumerate() {
            (list.item(at as u32))
                .set("label", answer)
                .set("waits", silence == Some(at));
        }
        drop(list);
        here.focus(&format!("answer:{}", question.first));
    }

    fn on(&mut self, here: &mut Here<'_>, event: &UiEvent) -> Go {
        match event {
            UiEvent::Back => Go::Answer(here.shared.question.back),
            UiEvent::Pressed(name) => number_of(name).map_or(Go::Stay, Go::Answer),
            _ => Go::Stay,
        }
    }

    fn update(&mut self, here: &mut Here<'_>, dt: f32) -> Go {
        // The display's peak rises as HDR comes on, where the OS says it.
        if !here.shared.question.picture.is_empty() {
            Lights::read(here.cx).set(here);
        }
        let Some((seconds, answer)) = here.shared.question.wait else {
            return Go::Stay;
        };
        self.asked += dt;
        let left = seconds - self.asked;
        // Whole seconds count down in words, from the first to 1.
        here.set("seconds", left.max(0.0).ceil());
        here.set("left", left.max(0.0));
        if left <= 0.0 {
            return Go::Answer(answer);
        }
        Go::Stay
    }

    fn rests(&self) -> bool {
        false
    }
}
