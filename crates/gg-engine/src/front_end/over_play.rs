//! What shows over the game as it plays, and over the pages: a toast as a level opens, the frame
//! rate if the player's settings show it, and word of a scene that keeps the picture dark.

use gg_core::Result;

use super::Level;
use super::flow::{Cover, Happened, Stage};
use super::screen::Shared;
use crate::game_ui::GameUi;
use crate::{Context, InputDevice};

/// How long a level's toast shows, in seconds of play.
const TOAST: f32 = 5.0;

/// How long the picture is dark for a scene on its way before it says so, in seconds.
const MOMENT: f32 = 1.0;

pub(super) struct OverPlay {
    /// Under the pages.
    toast: GameUi,
    /// Over everything, the dark too.
    above: GameUi,
    /// How much longer the toast shows, in seconds, and the device that its controls were shown
    /// for.
    left: f32,
    device: InputDevice,
    /// The level that last had it, since the menus. Played again at once, it has none.
    told: Option<String>,
    /// Seconds in the dark.
    dark: f32,
}

impl OverPlay {
    pub(super) fn open(cx: &mut Context) -> Result<Self> {
        let mut add = |path: &str, text: &'static str| {
            let ui = cx.add_ui_embedded(&format!("gg:{path}"), path, text)?;
            ui.set_input(cx, false);
            Ok(ui)
        };
        let toast = include_str!("../../assets/front_end/toast.ui");
        let above = include_str!("../../assets/front_end/above.ui");
        Ok(Self {
            toast: add("ui/front_end/toast.ui", toast)?,
            above: add("ui/front_end/above.ui", above)?,
            left: 0.0,
            device: InputDevice::default(),
            told: None,
            dark: 0.0,
        })
    }

    #[cfg(test)]
    pub(super) fn uis(&self) -> [GameUi; 2] {
        [self.toast, self.above]
    }

    /// A scene the player chose to play arrived, or the game went on to another itself.
    pub(super) fn happened(&mut self, cx: &mut Context, shared: &Shared, what: &Happened) {
        self.left = 0.0;
        let level = shared.level().filter(|(_, level)| !level.quiet);
        if let (Happened::Arrived(_), Some((_, level))) = (what, level)
            && self.told.as_deref() != Some(&*level.scene)
        {
            self.told = Some(level.scene.clone());
            self.left = TOAST;
            self.toast.set(cx, "name", &level.name);
            self.toast.set(cx, "group", &level.group);
            self.controls(cx, level);
        }
    }

    fn controls(&mut self, cx: &mut Context, level: &Level) {
        self.device = cx.input_device();
        show_controls(cx, self.toast, level);
    }

    /// Each frame, in every stage, under the pages.
    pub(super) fn draw(&mut self, cx: &mut Context, shared: &Shared, dt: f32) {
        // A pause takes none of its time, and it goes with its level.
        let plays = shared.stage() == Stage::Play;
        if shared.stage() == Stage::Menu {
            self.told = None;
        }
        if shared.travels() {
            self.left = 0.0;
        }
        if plays && self.left > 0.0 {
            self.left -= dt;
            if let Some((_, level)) = shared.level().filter(|_| self.device != cx.input_device()) {
                self.controls(cx, level);
            }
        }
        self.toast.set(cx, "shown", plays && self.left > 0.0);
        self.toast.draw(cx);
    }

    /// Each frame, in every stage, over everything else.
    pub(super) fn draw_above(&mut self, cx: &mut Context, shared: &Shared, dt: f32) {
        // The mark plays through what loads behind it.
        let boots = shared.stage() == Stage::Boot;
        let dark = shared.covered() == Some(Cover::All) && !boots;
        self.dark = if dark { self.dark + dt } else { 0.0 };
        self.above.set(cx, "loading", self.dark >= MOMENT);
        let shows = cx.player_settings().show_fps && !boots;
        self.above.set(cx, "shows_rate", shows);
        if shows {
            self.above.set(cx, "rate", shared.rate.now);
        }
        self.above.draw(cx);
    }
}

/// Writes the list `controls` of `ui`: what plays `level`, of what the device last used has
/// something for. Their prompts show what.
pub(super) fn show_controls(cx: &mut Context, ui: GameUi, level: &Level) {
    let pads = cx.input_device() != InputDevice::KeyboardMouse;
    let bound = cx.bound_actions().iter();
    let there: Vec<(usize, String)> = (bound)
        .filter(|action| {
            let mut slots = action.slots.iter();
            slots.any(|slot| slot.pad == pads && slot.source.is_some())
        })
        .filter_map(|action| {
            let mut controls = level.controls.iter();
            let at = controls.position(|(name, _)| *name == action.name)?;
            Some((at, action.label.clone()))
        })
        .collect();
    let mut list = ui.list(cx, "controls");
    // In the level's order.
    for (at, (name, does)) in level.controls.iter().enumerate() {
        if let Some((_, label)) = there.iter().find(|(there, _)| *there == at) {
            let label = if does.is_empty() { label } else { does };
            (list.item(at as u32))
                .set("action", name)
                .set("label", label);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::allocations::counted;
    use crate::front_end::testing::{Bench, with_levels};
    use crate::{Event, Key, PlayerSettings};

    fn toast(bench: &mut Bench) -> Vec<String> {
        bench.texts_over()[0].clone()
    }

    /// A level says what it is and what plays it for 5 seconds of play. A pause takes none of them.
    #[test]
    fn a_level_says_what_it_is_as_it_opens() {
        let mut bench = Bench::at_menu("over-toast", with_levels());
        bench.press(Key::Enter);
        bench.press(Key::Enter);
        bench.seconds(0.3);
        assert!(toast(&mut bench).is_empty(), "not in the dark before");
        bench.seconds(1.2);
        let said = ["BELOW", "Caves", "F", "Dig", "A", "W", "S", "D", "Wander"];
        assert_eq!(toast(&mut bench), said);
        bench.press(Key::Escape);
        bench.seconds(6.0);
        assert!(toast(&mut bench).is_empty(), "the pause menu is there");
        bench.press(Key::Escape);
        bench.seconds(1.0);
        assert_eq!(toast(&mut bench), said);
        bench.seconds(5.0);
        assert!(toast(&mut bench).is_empty());
    }

    /// The game's own change to another of its levels shows that one's toast. One to a quiet level,
    /// or to a scene that's none, shows none.
    #[test]
    fn a_level_the_game_goes_on_to_says_what_it_is_too() {
        let mut menus = with_levels();
        menus.levels[2].quiet = true;
        let mut bench = Bench::in_play("over-next", menus);
        for (scene, name) in [("forest", Some("Forest")), ("harbor", None), ("home", None)] {
            let _ = bench.send(&Event::OpenScene(&format!("scenes/{scene}.ron")));
            bench.seconds(1.0);
            let toast = toast(&mut bench);
            assert_eq!(toast.get(1).map(String::as_str), name, "{scene}");
        }
    }

    /// The frame rate shows as soon as the player has it so, over the pages too.
    #[test]
    fn the_frame_rate_shows_if_the_player_has_it_so() {
        let mut bench = Bench::at_menu("over-rate", with_levels());
        assert!(bench.texts_over()[1].is_empty());
        bench.cx.set_player_settings(PlayerSettings {
            show_fps: true,
            ..PlayerSettings::default()
        });
        bench.frames(1);
        let [_, above] = bench.texts_over();
        assert!(above.len() == 1 && above[0].ends_with("FPS"), "{above:?}");
    }
    /// Frames of the list of levels, a level's toast, its play and its pause allocate nothing once
    /// what arrives has.
    #[test]
    fn what_shows_allocates_nothing() {
        let rests = |bench: &mut Bench, what: &str| {
            let (allocated, ()) = counted(|| bench.frames(50));
            assert_eq!(allocated, 0, "{what}");
        };
        let mut bench = Bench::at_menu("over-allocates", with_levels());
        bench.press(Key::Enter);
        bench.seconds(4.0);
        rests(&mut bench, "the list of levels");
        bench.press(Key::Enter);
        bench.seconds(2.5);
        rests(&mut bench, "a toast");
        bench.seconds(6.0);
        rests(&mut bench, "play");
        bench.press(Key::Escape);
        bench.seconds(2.0);
        rests(&mut bench, "the pause");
    }
}
