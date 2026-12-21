//! The File menu's items and shortcuts, and what the editor shows for them over its UI.
//!
//! Over the UI, the editor shows the prompt to save unsaved edits first, the prompt to recover the
//! unsaved edits an earlier run kept, and a message saying why a scene couldn't be opened or saved.

use gg_engine::egui::{self, Button, Id, KeyboardShortcut, Modal};

use crate::shortcuts::{Does, SHORTCUTS};

/// The widest the prompt and a message get, in points, so a long error wraps.
const WIDTH: f32 = 400.0;

/// A File menu item. Its shortcut chooses it too. Quit, below the items, has no shortcut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    /// Empties the open scene, untitled until saved.
    New,
    /// Opens a picked scene in place of the open one.
    Open,
    /// Saves the open scene to its file. Without a file, it works like Save As.
    Save,
    /// Saves the open scene to a picked file, which becomes its file.
    SaveAs,
}

impl Item {
    /// In the menu's order.
    pub const MENU: [Self; 4] = [Self::New, Self::Open, Self::Save, Self::SaveAs];

    pub fn label(self) -> &'static str {
        match self {
            Self::New => "New",
            Self::Open => "Open...",
            Self::Save => "Save",
            Self::SaveAs => "Save As...",
        }
    }

    /// The item's keys from [`SHORTCUTS`], as the menu names them.
    pub fn shortcut(self) -> KeyboardShortcut {
        let shortcut = SHORTCUTS
            .iter()
            .find(|shortcut| shortcut.does == Does::File(self));
        shortcut.expect("each item has a shortcut").egui()
    }
}

/// The File menu item chosen by the first shortcut pressed among `events`, a frame's egui input.
///
/// A shortcut's key is a position, whatever the layout calls it. So the view takes the same keys
/// out of what the game gets. This takes out the shortcuts' presses and their repeats. Repeats
/// choose nothing, so a shortcut held down acts once.
pub fn shortcut(events: &mut Vec<egui::Event>) -> Option<Item> {
    // The table's order matters: Save As's shortcut comes first.
    let shortcuts = SHORTCUTS.iter().filter_map(|shortcut| match shortcut.does {
        Does::File(item) => Some(item),
        _ => None,
    });
    let mut chosen = None;
    events.retain(|event| {
        let &egui::Event::Key {
            key,
            physical_key,
            pressed: true,
            repeat,
            modifiers,
        } = event
        else {
            return true;
        };
        // egui-winit gives the position, unless egui has no key for it.
        let key = physical_key.unwrap_or(key);
        let matched = shortcuts.clone().find(|item| {
            let shortcut = item.shortcut();
            key == shortcut.logical_key && modifiers.matches_logically(shortcut.modifiers)
        });
        let Some(item) = matched else {
            return true;
        };
        if !repeat {
            chosen = chosen.or(Some(item));
        }
        false
    });
    chosen
}

/// How the prompt was answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// Save the open scene first, then go on.
    Save,
    /// Close or switch without discarding the recovery snapshot, so the next launch can recover.
    Keep,
    /// Go on, discarding the open scene's unsaved edits.
    DontSave,
    /// Go back, doing nothing.
    Cancel,
}

/// How the save-first prompt offers its first action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveMode<'a> {
    /// Save is enabled.
    Enabled,
    /// Save is disabled, with hover text saying why.
    Disabled(&'a str),
    /// Only Cancel is available while New or Open waits for a game to serve.
    Waiting,
    /// No game serves on close; offer "Keep for recovery" with hover text saying what it keeps.
    KeepForRecovery(&'a str),
}

/// Shows the save-first prompt, `title` and `text`, blocking clicks to the UI.
///
/// Its buttons are Save (or Keep for recovery when `save_mode` is
/// [`SaveMode::KeepForRecovery`], or disabled Save when [`SaveMode::Disabled`]), Don't Save and
/// Cancel. Escape or a click outside also chooses Cancel. Returns this frame's choice.
pub fn prompt(
    egui: &egui::Context,
    title: &str,
    text: &str,
    save_mode: SaveMode<'_>,
) -> Option<Choice> {
    let shown = Modal::new(Id::unique("editor prompt")).show(egui, |ui| {
        ui.set_max_width(WIDTH);
        ui.heading(title);
        ui.label(text);
        let buttons = ui.horizontal(|ui| {
            let first = match save_mode {
                SaveMode::Enabled => (ui.button("Save"), Choice::Save),
                SaveMode::Waiting => (ui.add_enabled(false, Button::new("Save")), Choice::Save),
                SaveMode::Disabled(why) => {
                    let save = ui
                        .add_enabled(false, Button::new("Save"))
                        .on_disabled_hover_text(why);
                    (save, Choice::Save)
                }
                SaveMode::KeepForRecovery(why) => {
                    let keep = ui.button("Keep for recovery").on_hover_text(why);
                    (keep, Choice::Keep)
                }
            };
            let discard = ui.add_enabled(save_mode != SaveMode::Waiting, Button::new("Don't Save"));
            let buttons = [
                first,
                (discard, Choice::DontSave),
                (ui.button("Cancel"), Choice::Cancel),
            ];
            let clicked = buttons.into_iter().find(|(button, _)| button.clicked());
            clicked.map(|(_, choice)| choice)
        });
        buttons.inner
    });
    let cancelled = shown.should_close().then_some(Choice::Cancel);
    shown.inner.or(cancelled)
}

/// A snapshot an earlier run kept and the label the prompt offers it by.
#[derive(Debug)]
pub struct Kept {
    pub snapshot: std::path::PathBuf,
    pub label: String,
}

/// How the recovery prompt was answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovery {
    /// Restart the game from the selected edits.
    Recover,
    /// Drop the selected edits.
    Discard,
    /// Leave all the edits for the next launch.
    Later,
}

/// Shows the recoveries, newest first. Escape and a click outside leave the prompt open.
pub fn recovery(egui: &egui::Context, kept: &[Kept], selected: &mut usize) -> Option<Recovery> {
    let current = kept.get(*selected)?;
    let shown = Modal::new(Id::unique("editor recovery")).show(egui, |ui| {
        ui.set_max_width(WIDTH);
        ui.heading("Recover unsaved edits?");
        if kept.len() == 1 {
            ui.label(&current.label);
        } else {
            egui::ComboBox::from_id_salt("kept edits")
                .selected_text(&current.label)
                .show_ui(ui, |ui| {
                    for (index, snapshot) in kept.iter().enumerate() {
                        ui.selectable_value(selected, index, &snapshot.label);
                    }
                });
        }
        ui.label("Recover restarts the game and keeps current unsaved edits for next time.");
        let buttons = ui.horizontal(|ui| {
            let recover = ui.button("Recover");
            let discard = ui.button("Discard").on_hover_text("Delete this snapshot");
            let later = ui.button("Later").on_hover_text("Ask again next time");
            let buttons = [
                (recover, Recovery::Recover),
                (discard, Recovery::Discard),
                (later, Recovery::Later),
            ];
            let clicked = buttons.into_iter().find(|(button, _)| button.clicked());
            clicked.map(|(_, choice)| choice)
        });
        buttons.inner
    });
    shown.inner
}

/// Why a scene couldn't be opened, saved or made, shown until dismissed.
#[derive(Debug)]
pub struct Message {
    /// What failed, on which file, such as "Can't save arena.ron".
    pub title: String,
    /// Why: the refusal's code and message.
    pub text: String,
}

impl Message {
    /// Shows the message, blocking clicks to the UI.
    ///
    /// Returns whether its OK, Escape or a click outside dismissed it this frame.
    pub fn show(&self, egui: &egui::Context) -> bool {
        let shown = Modal::new(Id::unique("editor message")).show(egui, |ui| {
            ui.set_max_width(WIDTH);
            ui.heading(self.title.as_str());
            ui.label(self.text.as_str());
            ui.button("OK").clicked()
        });
        shown.inner || shown.should_close()
    }
}

#[cfg(test)]
mod tests {
    use gg_engine::egui::Modifiers;

    use super::*;

    /// `key` pressed with `modifiers`, or held and repeating if `repeat`.
    fn pressed(key: egui::Key, modifiers: Modifiers, repeat: bool) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat,
            modifiers,
        }
    }

    /// Each File menu shortcut chooses its item and is taken from egui's input.
    ///
    /// Ctrl+Shift+S chooses Save As rather than Save. A repeat chooses nothing and is taken too.
    /// Keys without the command key, and other shortcuts, are left.
    #[test]
    fn the_shortcuts_choose_the_file_menus_items() {
        // The command key as egui-winit sends it: with Ctrl on Windows and Linux, Cmd on macOS.
        for key in [Modifiers::CTRL, Modifiers::MAC_CMD] {
            let command = key.plus(Modifiers::COMMAND);
            let command_shift = command.plus(Modifiers::SHIFT);
            for (key, modifiers, item) in [
                (egui::Key::N, command, Item::New),
                (egui::Key::O, command, Item::Open),
                (egui::Key::S, command, Item::Save),
                (egui::Key::S, command_shift, Item::SaveAs),
            ] {
                let mut events = vec![pressed(key, modifiers, false)];
                assert_eq!(shortcut(&mut events), Some(item));
                assert_eq!(events, []);
                let mut events = vec![pressed(key, modifiers, true)];
                assert_eq!(shortcut(&mut events), None, "{item:?} repeating");
                assert_eq!(events, []);
            }
            // S without modifiers and with Shift, and the Inspector's Undo.
            let others = vec![
                pressed(egui::Key::S, Modifiers::NONE, false),
                pressed(egui::Key::S, Modifiers::SHIFT, false),
                pressed(egui::Key::Z, command, false),
            ];
            let mut events = others.clone();
            assert_eq!(shortcut(&mut events), None);
            assert_eq!(events, others);
        }
    }

    /// A shortcut goes by its key's position.
    ///
    /// The key at S's position chooses Save, whatever the layout calls it. A key the layout calls S
    /// at another position, like Colemak's at D's, chooses nothing and is left.
    #[test]
    fn the_shortcuts_go_by_where_their_keys_are() {
        let command = Modifiers::CTRL.plus(Modifiers::COMMAND);
        let at = |key, physical| egui::Event::Key {
            key,
            physical_key: Some(physical),
            pressed: true,
            repeat: false,
            modifiers: command,
        };
        let mut events = vec![at(egui::Key::R, egui::Key::S)];
        assert_eq!(shortcut(&mut events), Some(Item::Save));
        assert_eq!(events, []);
        let elsewhere = vec![at(egui::Key::S, egui::Key::D)];
        let mut events = elsewhere.clone();
        assert_eq!(shortcut(&mut events), None);
        assert_eq!(events, elsewhere);
    }

    /// A message shows until Escape or a click outside dismisses it.
    ///
    /// The prompt shows until it's answered. Escape and a click outside answer it with Cancel.
    #[test]
    fn a_message_and_the_prompt_show_until_theyre_dismissed() {
        let message = Message {
            title: "Can't save arena.ron".into(),
            text: "why".into(),
        };
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        let frame = |events: Vec<egui::Event>, prompting: bool| {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..egui::RawInput::default()
            };
            let mut shown = None;
            let mut output = ctx.run_ui(input, |ui| {
                shown = Some(if prompting {
                    prompt(ui.ctx(), "Save arena.ron?", "Or not", SaveMode::Enabled)
                        == Some(Choice::Cancel)
                } else {
                    message.show(ui.ctx())
                });
            });
            // Like the renderer would.
            output.textures_delta.clear();
            shown.expect("shown")
        };
        // A corner is outside the message and the prompt, because they show in the middle.
        let corner = egui::pos2(4.0, 4.0);
        let click = |pressed| egui::Event::PointerButton {
            pos: corner,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let escape = vec![pressed(egui::Key::Escape, Modifiers::NONE, false)];
        let outside = vec![egui::Event::PointerMoved(corner), click(true), click(false)];
        for prompting in [false, true] {
            for dismissal in [escape.clone(), outside.clone()] {
                assert!(!frame(Vec::new(), prompting), "{dismissal:?}");
                // One frame per event, like egui gets them.
                let mut frames = dismissal.into_iter();
                let dismissed = frames.any(|event| frame(vec![event], prompting));
                assert!(dismissed, "prompting: {prompting}");
            }
        }
    }

    /// The recovery prompt stays until the user chooses an action.
    ///
    /// Escape and a click outside answer nothing, so the kept edits never go unasked.
    #[test]
    fn the_recovery_prompt_stays_until_answered() {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        let click = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let kept = [Kept {
            snapshot: "sandbox.recovery".into(),
            label: "One".into(),
        }];
        for (button, want) in [
            (0, Recovery::Recover),
            (1, Recovery::Discard),
            (2, Recovery::Later),
        ] {
            let ctx = egui::Context::default();
            let frame = |event: Option<egui::Event>| {
                let input = egui::RawInput {
                    screen_rect: Some(screen),
                    events: event.into_iter().collect(),
                    ..egui::RawInput::default()
                };
                let mut answer = None;
                let mut selected = 0;
                let mut output = ctx.run_ui(input, |ui| {
                    answer = recovery(ui.ctx(), &kept, &mut selected)
                });
                // Like the renderer would.
                output.textures_delta.clear();
                answer
            };
            assert_eq!(frame(None), None);
            let corner = egui::pos2(4.0, 4.0);
            let dismissals = [
                pressed(egui::Key::Escape, Modifiers::NONE, false),
                egui::Event::PointerMoved(corner),
                click(corner, true),
                click(corner, false),
            ];
            for event in dismissals {
                assert_eq!(frame(Some(event.clone())), None, "{event:?}");
            }
            // The prompt's buttons, left to right, where they settled: its bottom row of what
            // takes clicks. The backdrop takes clicks too, across the screen.
            let mut buttons: Vec<egui::Pos2> = ctx.viewport(|viewport| {
                let widgets = viewport.prev_pass.widgets.layers();
                let widgets = widgets.flat_map(|(_, widgets)| widgets);
                let clicked = widgets.filter(|widget| {
                    widget.sense.senses_click() && widget.rect.width() < screen.width() / 2.0
                });
                clicked.map(|widget| widget.rect.center()).collect()
            });
            let bottom = buttons.iter().map(|at| at.y).fold(f32::MIN, f32::max);
            buttons.retain(|at| at.y == bottom);
            buttons.sort_by(|a, b| a.x.total_cmp(&b.x));
            assert_eq!(buttons.len(), 3, "{buttons:?}");
            let at = buttons[button];
            let clicks = [
                egui::Event::PointerMoved(at),
                click(at, true),
                click(at, false),
            ];
            let answers: Vec<_> = (clicks.into_iter())
                .filter_map(|event| frame(Some(event)))
                .collect();
            assert_eq!(answers, [want]);
        }
    }

    /// With `SaveMode::KeepForRecovery`, clicking the first button chooses `Choice::Keep`.
    #[test]
    fn keep_for_recovery_mode_chooses_keep() {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        let click = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let ctx = egui::Context::default();
        let frame = |event: Option<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                events: event.into_iter().collect(),
                ..egui::RawInput::default()
            };
            let mut answer = None;
            let mut output = ctx.run_ui(input, |ui| {
                answer = prompt(
                    ui.ctx(),
                    "Save?",
                    "No game serves.",
                    SaveMode::KeepForRecovery("Keep snapshot for next launch"),
                );
            });
            output.textures_delta.clear();
            answer
        };
        assert_eq!(frame(None), None);
        assert_eq!(frame(None), None);
        let mut buttons: Vec<egui::Pos2> = ctx.viewport(|viewport| {
            let widgets = viewport.prev_pass.widgets.layers();
            let widgets = widgets.flat_map(|(_, widgets)| widgets);
            let clicked = widgets.filter(|widget| {
                widget.sense.senses_click() && widget.rect.width() < screen.width() / 2.0
            });
            clicked.map(|widget| widget.rect.center()).collect()
        });
        let bottom = buttons.iter().map(|at| at.y).fold(f32::MIN, f32::max);
        buttons.retain(|at| at.y == bottom);
        buttons.sort_by(|a, b| a.x.total_cmp(&b.x));
        assert_eq!(buttons.len(), 3, "{buttons:?}");
        let at = buttons[0];
        let answers: Vec<_> = [
            egui::Event::PointerMoved(at),
            click(at, true),
            click(at, false),
        ]
        .into_iter()
        .filter_map(|event| frame(Some(event)))
        .collect();
        assert_eq!(answers, [Choice::Keep]);
    }
}
