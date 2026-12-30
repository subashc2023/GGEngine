//! The File menu's items and shortcuts, and what the editor shows for them over its UI.
//!
//! Over the UI, the editor shows the prompt to save unsaved edits first, the prompt to recover the
//! unsaved edits an earlier run kept, and a message saying why a scene couldn't be opened or saved.

use gg_engine::egui::{
    self, Button, Color32, Frame, Id, InnerResponse, KeyboardShortcut, Modal, ModalResponse,
    RichText, vec2,
};

use crate::shortcuts::{Does, SHORTCUTS};

/// The widest the prompt and a message get, in points, so a long error wraps.
const WIDTH: f32 = 400.0;
/// A dialog's margin, and the gap between its parts, in points.
const MARGIN: f32 = 16.0;
const APART: f32 = 12.0;
/// The height of a dialog's buttons, and the padding at their text's sides, in points.
const BUTTON: f32 = 28.0;
const PADDING: f32 = 14.0;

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
    let shown = dialog(egui, "editor prompt", |ui| {
        ui.heading(RichText::new(title).strong());
        ui.label(text);
        let buttons = buttons(ui, |ui| {
            let first = match save_mode {
                SaveMode::Enabled => (main_button(ui, "Save"), Choice::Save),
                SaveMode::Waiting => (ui.add_enabled(false, Button::new("Save")), Choice::Save),
                SaveMode::Disabled(why) => {
                    let save = ui
                        .add_enabled(false, Button::new("Save"))
                        .on_disabled_hover_text(why);
                    (save, Choice::Save)
                }
                SaveMode::KeepForRecovery(why) => {
                    let keep = main_button(ui, "Keep for recovery").on_hover_text(why);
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

/// Shows `add_contents` in a dialog over the UI, blocking clicks to it. `id` tells it from the
/// others.
fn dialog<R>(
    egui: &egui::Context,
    id: &str,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> ModalResponse<R> {
    let frame = Frame::popup(&egui.global_style()).inner_margin(MARGIN);
    Modal::new(Id::unique(id)).frame(frame).show(egui, |ui| {
        ui.set_max_width(WIDTH);
        ui.spacing_mut().item_spacing.y = APART;
        add_contents(ui)
    })
}

/// Lays a dialog's buttons out in a row.
fn buttons<R>(
    ui: &mut egui::Ui,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> InnerResponse<R> {
    ui.horizontal(|ui| {
        let spacing = ui.spacing_mut();
        spacing.interact_size.y = BUTTON;
        spacing.button_padding.x = PADDING;
        add_contents(ui)
    })
}

/// The button of what a dialog is there for, in the accent.
fn main_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let accent = ui.visuals().selection.bg_fill;
    let label = RichText::new(label).color(Color32::WHITE);
    ui.add(Button::new(label).fill(accent).min_size(vec2(0.0, BUTTON)))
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
    let shown = dialog(egui, "editor recovery", |ui| {
        ui.heading(RichText::new("Recover unsaved edits?").strong());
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
        let buttons = buttons(ui, |ui| {
            let recover = main_button(ui, "Recover");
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
        let shown = dialog(egui, "editor message", |ui| {
            ui.heading(RichText::new(self.title.as_str()).strong());
            ui.label(self.text.as_str());
            buttons(ui, |ui| main_button(ui, "OK").clicked()).inner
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

            // A repeat can't win. All shortcuts leave the queue, even after the first press.
            events.insert(1, pressed(egui::Key::N, command, true));
            events.insert(2, pressed(egui::Key::O, command, false));
            events.push(pressed(egui::Key::S, command, false));
            assert_eq!(shortcut(&mut events), Some(Item::Open));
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

    fn click(pos: egui::Pos2) -> [egui::Event; 3] {
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        [egui::Event::PointerMoved(pos), button(true), button(false)]
    }

    fn escape() -> egui::Event {
        pressed(egui::Key::Escape, Modifiers::NONE, false)
    }

    fn outside() -> [egui::Event; 3] {
        click(egui::pos2(4.0, 4.0))
    }

    /// Each input gets its own frame once the dialog has settled.
    fn dialog<T>(
        ctx: &egui::Context,
        mut show: impl FnMut(&egui::Context) -> Option<T>,
    ) -> impl FnMut(egui::Event) -> Option<T> {
        let mut frame = move |event: Option<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 600.0),
                )),
                events: event.into_iter().collect(),
                ..egui::RawInput::default()
            };
            let mut answer = None;
            let mut output = ctx.run_ui(input, |ui| answer = show(ui.ctx()));
            output.textures_delta.clear();
            answer
        };
        assert!(frame(None).is_none());
        assert!(frame(None).is_none());
        move |event| frame(Some(event))
    }

    /// The bottom row of buttons from left to right, excluding the full-screen backdrop.
    fn buttons(ctx: &egui::Context) -> [egui::Pos2; 3] {
        let mut buttons: Vec<_> = ctx.viewport(|viewport| {
            viewport
                .prev_pass
                .widgets
                .layers()
                .flat_map(|(_, widgets)| widgets)
                .filter(|widget| widget.sense.senses_click() && widget.rect.width() < 400.0)
                .map(|widget| widget.rect.center())
                .collect()
        });
        let bottom = buttons.iter().map(|at| at.y).fold(f32::MIN, f32::max);
        buttons.retain(|at| at.y == bottom);
        buttons.sort_by(|a, b| a.x.total_cmp(&b.x));
        buttons.try_into().expect("three buttons")
    }

    #[test]
    fn a_message_and_the_prompt_show_until_theyre_dismissed() {
        let message = Message {
            title: "Can't save arena.ron".into(),
            text: "why".into(),
        };
        for events in [vec![escape()], outside().to_vec()] {
            let ctx = egui::Context::default();
            let close = dialog(&ctx, |ctx| message.show(ctx).then_some(()));
            assert_eq!(events.iter().cloned().filter_map(close).count(), 1);
            let ctx = egui::Context::default();
            let cancel = dialog(&ctx, |ctx| {
                prompt(ctx, "Save arena.ron?", "Or not", SaveMode::Enabled)
            });
            assert_eq!(
                events.into_iter().filter_map(cancel).collect::<Vec<_>>(),
                [Choice::Cancel]
            );
        }
    }

    /// Escape and a click outside leave the kept edits waiting for an explicit answer.
    #[test]
    fn the_recovery_prompt_stays_until_answered() {
        let kept = [Kept {
            snapshot: "sandbox.recovery".into(),
            label: "One".into(),
        }];
        for (index, want) in [Recovery::Recover, Recovery::Discard, Recovery::Later]
            .into_iter()
            .enumerate()
        {
            let ctx = egui::Context::default();
            let mut selected = 0;
            let mut frame = dialog(&ctx, |ctx| recovery(ctx, &kept, &mut selected));
            for event in std::iter::once(escape()).chain(outside()) {
                assert_eq!(frame(event.clone()), None, "{event:?}");
            }
            let answers: Vec<_> = click(buttons(&ctx)[index])
                .into_iter()
                .filter_map(frame)
                .collect();
            assert_eq!(answers, [want]);
        }
    }

    #[test]
    fn the_save_prompt_only_accepts_actions_available_in_its_mode() {
        use Choice::{Cancel, DontSave, Keep, Save};

        for (mode, first, discard) in [
            (SaveMode::Enabled, Some(Save), Some(DontSave)),
            (SaveMode::Disabled("Read only"), None, Some(DontSave)),
            (SaveMode::Waiting, None, None),
            (
                SaveMode::KeepForRecovery("No game serves"),
                Some(Keep),
                Some(DontSave),
            ),
        ] {
            for (index, want) in [first, discard, Some(Cancel)].into_iter().enumerate() {
                let ctx = egui::Context::default();
                let frame = dialog(&ctx, |ctx| prompt(ctx, "Save?", "Unsaved edits", mode));
                let answers: Vec<_> = click(buttons(&ctx)[index])
                    .into_iter()
                    .filter_map(frame)
                    .collect();
                assert_eq!(answers, want.as_slice(), "{mode:?}, button {index}");
            }
        }
    }
}
