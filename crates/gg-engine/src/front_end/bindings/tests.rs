use gg_core::math::Vec2;

use super::*;
use crate::front_end::FrontEnd;
use crate::front_end::flow::Stage;
use crate::front_end::screen::Page;
use crate::front_end::testing::Bench;
use crate::{MouseButton, PlayerSettings};

impl Bench {
    /// A run on the bindings, opened from its main menu's settings.
    fn at_bindings(name: &str) -> Self {
        let mut bench = Self::at_menu(name, FrontEnd::new("GAME"));
        bench.focus_down_to("entry:settings");
        bench.press(Key::Enter);
        bench.seconds(0.5);
        bench.open_controls();
        bench.focus_down_to("row:bindings");
        bench.press(Key::Enter);
        assert_eq!(bench.page(), Some(Page::Bindings));
        bench
    }

    /// Turns the settings from their first tab to Controls, after Display, Graphics and Audio.
    fn open_controls(&mut self) {
        for _ in 0..3 {
            self.press(Key::KeyE);
        }
        // Its rows come in turn.
        self.seconds(0.6);
        assert!(self.says("Vibration"), "{:?}", self.texts());
    }

    /// What the cell `name` shows.
    fn cell(&mut self, name: &str) -> String {
        self.control(name).expect("a cell").2.concat()
    }

    /// Whether any text of the page that shows has `part` in it.
    fn tells(&mut self, part: &str) -> bool {
        self.texts().iter().any(|text| text.contains(part))
    }

    fn sensitivity(&mut self, to: f32) {
        let mut settings = self.cx.player_settings().clone();
        settings.look_sensitivity = to;
        self.cx.set_player_settings(settings);
    }

    /// Whether every binding is the game's.
    fn as_made(&self) -> bool {
        let actions = self.cx.bound_actions().iter();
        actions
            .flat_map(|action| &action.slots)
            .all(|slot| !slot.changed())
    }
}

/// The Controls tab's row opens the bindings, by a key, a pad's button or a click, on the first
/// line. Back, by any of them, returns to that row.
#[test]
fn the_bindings_open_from_their_row_and_back_returns_there() {
    let mut bench = Bench::at_bindings("bindings-opens");
    // Its lines come in turn.
    bench.seconds(0.5);
    for text in [
        "KEY BINDINGS",
        "KEYBOARD",
        "CONTROLLER",
        "Walk Left",
        "Reset to defaults",
    ] {
        assert!(bench.says(text), "{text}: {:?}", bench.texts());
    }
    assert_eq!(bench.focused().as_deref(), Some("keys:line0"));
    bench.press(Key::ArrowDown);
    bench.press(Key::Escape);
    assert_eq!(bench.page(), Some(Page::Settings));
    assert_eq!(bench.focused().as_deref(), Some("row:bindings"));
    assert!(bench.says("Changes the keys and buttons for each action."));

    bench.press_pad(PadButton::South);
    assert_eq!(bench.page(), Some(Page::Bindings));
    assert_eq!(
        bench.focused().as_deref(),
        Some("keys:line0"),
        "the first again"
    );
    bench.press_pad(PadButton::DPadDown);
    assert_eq!(bench.focused().as_deref(), Some("keys:line1"));
    bench.press_pad(PadButton::East);
    assert_eq!(bench.page(), Some(Page::Settings));
    assert_eq!(bench.focused().as_deref(), Some("row:bindings"));

    bench.seconds(0.5);
    bench.click("row:bindings");
    assert_eq!(bench.page(), Some(Page::Bindings));
    bench.seconds(0.5);
    bench.click("footer-back");
    assert_eq!(bench.page(), Some(Page::Settings));
    assert_eq!(bench.focused().as_deref(), Some("row:bindings"));
}

/// Confirm on a cell listens, and the next press takes it, whatever the page would do with that
/// key. The panel says what lost it, until the focus moves. The game reads what's bound.
#[test]
fn a_cell_takes_the_next_press() {
    let mut bench = Bench::at_bindings("bindings-binds");
    // Walk's four ways, then Jump and Talk.
    let [jump, talk] = ["keys:line4", "keys:line5"];
    assert_eq!(bench.cell(jump), "Space");
    assert_eq!(bench.cell("pad:line4"), "A");
    bench.focus_down_to(jump);
    assert!(bench.says("Changes the key or mouse button for this action."));
    bench.press(Key::Enter);
    assert_eq!(bench.cell(jump), "Press a key");
    assert!(bench.tells("Press a key or mouse button. Esc or "));
    // E is Talk's, and turns the settings' tabs.
    bench.press(Key::KeyE);
    assert_eq!(bench.page(), Some(Page::Bindings));
    assert_eq!(bench.cell(jump), "E");
    assert_eq!(bench.cell(talk), "None");
    assert!(bench.says("Unbound from Talk."));
    assert_eq!(bench.focused().as_deref(), Some(jump));
    let jumps = |bench: &Bench, slot: usize| {
        let mut actions = bench.cx.bound_actions().iter();
        let jump = actions.find(|action| action.name == "Jump");
        jump.expect("Jump").slots[slot].source
    };
    assert_eq!(jumps(&bench, 0), Some(Source::Key(Key::KeyE)));
    bench.press(Key::ArrowUp);
    assert!(!bench.tells("Unbound from"));
    bench.press(Key::ArrowDown);

    // Escape leaves it, and so does Start. What can't be bound says so, and it goes on listening.
    bench.press(Key::Enter);
    bench.press(Key::Escape);
    assert_eq!(bench.page(), Some(Page::Bindings));
    assert_eq!(bench.cell(jump), "E");
    bench.press(Key::Enter);
    bench.press(Key::Backquote);
    assert!(bench.says("` can't be bound."));
    bench.press_pad(PadButton::West);
    assert!(bench.says("X is a controller button."));
    bench.press_pad(PadButton::Start);
    assert_eq!(bench.cell(jump), "E");
    // Nothing pressed, it stops by itself.
    bench.press(Key::Enter);
    bench.seconds(LISTENS - 0.5);
    assert_eq!(bench.cell(jump), "Press a key");
    assert!(!bench.says("Rebind"), "the footer waits");
    bench.seconds(1.0);
    assert_eq!(bench.cell(jump), "E");
    assert!(bench.says("Rebind"));

    // A mouse button is bound by a click, wherever the pointer is.
    bench.press(Key::Enter);
    let button = MouseButton::Right;
    for pressed in [true, false] {
        let _ = bench.send(&Event::MouseButton { button, pressed });
        bench.frames(1);
    }
    assert_eq!(bench.cell(jump), "Right Mouse");

    // A pad's button, by the pad. East is back otherwise.
    bench.press_pad(PadButton::DPadRight);
    assert_eq!(bench.focused().as_deref(), Some("pad:line4"));
    assert!(bench.says("Changes the controller button for this action."));
    bench.press_pad(PadButton::South);
    assert_eq!(bench.cell("pad:line4"), "Press a button");
    assert!(bench.tells("Press a controller button."));
    bench.press_pad(PadButton::East);
    assert_eq!(bench.page(), Some(Page::Bindings));
    assert_eq!(bench.cell("pad:line4"), "B");
    assert_eq!(jumps(&bench, 1), Some(Source::PadButton(PadButton::East)));

    // North puts the focused one back.
    assert!(bench.says("Reset"));
    bench.press_pad(PadButton::North);
    assert_eq!(bench.cell("pad:line4"), "A");
    assert!(!bench.says("Reset"), "there's nothing more to");
}

/// A button taken from another action says so, and the other's cell shows none.
#[test]
fn a_button_taken_from_another_says_so() {
    let mut bench = Bench::at_bindings("bindings-taken");
    bench.focus_down_to("keys:line4");
    bench.press(Key::ArrowRight);
    assert_eq!(bench.focused().as_deref(), Some("pad:line4"));
    bench.press(Key::Enter);
    bench.press_pad(PadButton::West);
    assert_eq!(bench.cell("pad:line4"), "X");
    assert_eq!(bench.cell("pad:line5"), "None");
    assert!(bench.says("Unbound from Talk."));
    // Taken back, Jump has none.
    bench.press(Key::ArrowDown);
    assert!(!bench.tells("Unbound from"));
    bench.press(Key::Enter);
    bench.press_pad(PadButton::West);
    assert!(bench.says("Unbound from Jump."));
    assert_eq!(bench.cell("pad:line4"), "None");
}

/// A stick's way is listed and takes the focus, and can't be bound.
#[test]
fn a_stick_s_way_stays() {
    let mut bench = Bench::at_bindings("bindings-sticks");
    assert_eq!(bench.focused().as_deref(), Some("keys:line0"));
    bench.press(Key::ArrowRight);
    assert_eq!(bench.focused().as_deref(), Some("pad:line0"));
    assert!(bench.says("This binding can't be changed."));
    bench.press(Key::Enter);
    assert!(!bench.says("Press a button"));
    bench.press(Key::ArrowLeft);
    assert_eq!(
        bench.focused().as_deref(),
        Some("keys:line0"),
        "it heard that"
    );
}

/// A held direction goes down the lines and stops at the end, and a click on a cell listens.
#[test]
fn a_held_direction_and_the_pointer_go_along_the_lines() {
    let mut bench = Bench::at_bindings("bindings-held");
    bench.hold(Key::ArrowDown, 0.45);
    let focused = bench.focused().expect("a focus");
    let at = Cell::named(&focused).map_or(0, |cell| cell.line);
    assert!((2..6).contains(&at), "{focused}");
    bench.hold(Key::ArrowDown, 2.0);
    assert_eq!(bench.focused().as_deref(), Some("reset"), "not round");
    bench.seconds(0.5);
    bench.click("keys:line5");
    assert_eq!(bench.cell("keys:line5"), "Press a key");
    bench.press(Key::KeyG);
    assert_eq!(bench.cell("keys:line5"), "G");
}

/// Reset to defaults puts every binding back once it's asked, and leaves the settings as they are.
#[test]
fn reset_to_defaults_puts_back_only_the_bindings() {
    let mut bench = Bench::at_bindings("bindings-reset");
    bench
        .cx
        .rebind("Jump", 0, Source::Key(Key::KeyG))
        .expect("bound");
    let north = Source::PadButton(PadButton::North);
    bench.cx.rebind("Talk", 1, north).expect("bound");
    bench.sensitivity(1.5);
    bench.frames(2);
    assert_eq!(bench.cell("keys:line4"), "G");
    bench.focus_down_to("reset");
    assert!(bench.says("Restores the default keys and buttons for every action."));
    bench.press(Key::Enter);
    assert_eq!(bench.page(), Some(Page::Ask));
    bench.press(Key::Enter);
    assert_eq!(bench.page(), Some(Page::Bindings));
    assert_eq!(bench.cell("keys:line4"), "G", "Cancel is first");
    bench.press(Key::Enter);
    bench.press(Key::ArrowUp);
    bench.press(Key::Enter);
    bench.frames(2);
    assert_eq!(bench.page(), Some(Page::Bindings));
    assert_eq!(bench.focused().as_deref(), Some("reset"));
    assert_eq!(bench.cell("keys:line4"), "Space");
    assert_eq!(bench.cell("pad:line5"), "X");
    assert!(bench.as_made());
    assert_eq!(bench.cx.player_settings().look_sensitivity, 1.5);
}

/// The Controls tab's reset puts back its settings and every binding, and says so.
#[test]
fn the_controls_tab_resets_the_bindings_too() {
    let mut bench = Bench::at_bindings("bindings-tab-reset");
    bench
        .cx
        .rebind("Jump", 0, Source::Key(Key::KeyG))
        .expect("bound");
    bench.sensitivity(1.5);
    bench.press(Key::Escape);
    bench.focus_down_to("row:reset-controls");
    assert!(bench.says("Resets this page and all key bindings."));
    bench.press(Key::Enter);
    assert_eq!(bench.page(), Some(Page::Ask));
    bench.seconds(0.5);
    assert!(bench.says("Reset to defaults?"), "{:?}", bench.texts());
    assert!(bench.says("Resets this page and all key bindings."));
    bench.press(Key::ArrowUp);
    bench.press(Key::Enter);
    bench.frames(2);
    assert!(bench.as_made());
    let default = PlayerSettings::default().look_sensitivity;
    assert_eq!(bench.cx.player_settings().look_sensitivity, default);
}

/// A game that binds no actions has no row for them, and its reset says nothing of them.
#[test]
fn a_game_without_actions_has_no_bindings_row() {
    let mut bench = Bench::unbound("bindings-none", FrontEnd::new("GAME"));
    bench.focus_down_to("entry:settings");
    bench.press(Key::Enter);
    bench.seconds(0.5);
    bench.open_controls();
    assert!(bench.control("row:bindings").is_none());
    assert!(!bench.says("Key bindings") && !bench.says("ACTIONS"));
    bench.focus_down_to("row:reset-controls");
    assert!(bench.says("Resets all settings on this page."));
}

/// In a pause, Start stops a cell listening, and then goes on with the game. The settings open
/// again on the bindings' row.
#[test]
fn start_stops_listening_before_it_resumes() {
    let mut bench = Bench::in_play("bindings-start", FrontEnd::new("GAME"));
    bench.press_pad(PadButton::Start);
    bench.focus_down_to("entry:settings");
    bench.press_pad(PadButton::South);
    bench.seconds(0.5);
    bench.open_controls();
    bench.focus_down_to("row:bindings");
    bench.press_pad(PadButton::South);
    bench.focus_down_to("keys:line4");
    bench.press_pad(PadButton::South);
    assert_eq!(bench.cell("keys:line4"), "Press a key");
    bench.press_pad(PadButton::Start);
    assert_eq!(bench.page(), Some(Page::Bindings));
    assert_eq!(bench.cell("keys:line4"), "Space");
    bench.press_pad(PadButton::Start);
    assert_eq!(bench.stage(), Stage::Play);
    bench.press_pad(PadButton::Start);
    bench.focus_down_to("entry:settings");
    bench.press_pad(PadButton::South);
    bench.frames(2);
    assert_eq!(bench.page(), Some(Page::Settings));
    assert_eq!(bench.focused().as_deref(), Some("row:bindings"));
}

/// Every line and the panel stay inside the view and clear of the footer, at each shape of view and
/// the largest text.
#[test]
fn the_page_stays_in_the_view() {
    let mut bench = Bench::at_bindings("bindings-views");
    for (size, text_size) in [
        ([1920, 1080], 1.0),
        ([1440, 1080], 1.4),
        ([1728, 1080], 1.4),
        ([2520, 1080], 1.4),
    ] {
        let mut settings = bench.cx.player_settings().clone();
        settings.text_size = text_size;
        bench.cx.set_player_settings(settings);
        bench.view(size);
        bench.seconds(0.5);
        // Down the whole page and round, every line's panel beside it.
        let first = bench.focused();
        loop {
            bench.seconds(0.3);
            let focused = bench.focused().expect("a focus");
            for name in [&*focused, "about"] {
                let rect = bench.rect(name);
                let (at, end) = (rect.at, rect.end());
                let inside = at.cmpge(Vec2::ZERO).all()
                    && end.cmple(Vec2::new(size[0] as f32, 1080.0)).all();
                assert!(inside, "{name} at {rect:?}, {size:?} {text_size}");
            }
            let [line, about] = [&*focused, "about"].map(|name| bench.rect(name));
            assert!(line.end().x <= about.at.x, "{focused} under its panel");
            let faults = bench.footer_faults();
            assert!(
                faults.is_empty(),
                "{size:?} {text_size} {focused}: {faults:#?}"
            );
            bench.press(Key::ArrowDown);
            if bench.focused() == first {
                break;
            }
        }
    }
}

/// At rest the page allocates nothing.
#[test]
fn the_page_at_rest_allocates_nothing() {
    let mut bench = Bench::at_bindings("bindings-rests");
    bench.seconds(1.5);
    let (allocated, ()) = crate::allocations::counted(|| bench.frames(60));
    assert_eq!(allocated, 0);
}
