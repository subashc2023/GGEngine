//! The editor's keyboard shortcuts: one table for the File menu, its labels and the view.

use gg_engine::Key;
use gg_engine::egui::{self, KeyboardShortcut, Modifiers};

use crate::camera::Tool;
use crate::file::Item;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Does {
    /// Chooses a File menu item, in any panel that has the keys ([`file::shortcut`]).
    ///
    /// [`file::shortcut`]: crate::file::shortcut
    File(Item),
    Tool(Tool),
    /// Flips Move's and Rotate's axes between the entity's own and the world's.
    FlipSpace,
    /// Frames what's picked. The Entities panel asks for this too.
    Frame,
    /// Plays the game while it's stopped, and pauses or resumes it while it plays, like the title
    /// bar's Play ([`run_key`]).
    PlayPause,
    /// Stops the game while it plays, like the title bar's Stop ([`run_key`]).
    Stop,
}

/// A shortcut.
///
/// Its key is a position, like the engine's keys, at any name the layout gives it. `command` is
/// Ctrl, or Cmd on macOS.
#[derive(Clone, Copy, Debug)]
pub struct Shortcut {
    pub key: Key,
    pub command: bool,
    pub shift: bool,
    pub does: Does,
}

/// The editor's shortcuts.
///
/// Save As's shortcut comes before Save's, because a File menu shortcut matches with Shift held
/// too. The view's shortcuts take no command key, which leaves those keys to the menu. Stop's
/// Shift+F5 is Unreal's, and few games bind it.
pub const SHORTCUTS: [Shortcut; 13] = [
    file(Key::KeyS, true, Item::SaveAs),
    file(Key::KeyS, false, Item::Save),
    file(Key::KeyN, false, Item::New),
    file(Key::KeyO, false, Item::Open),
    view(Key::KeyQ, Does::Tool(Tool::Select)),
    view(Key::KeyW, Does::Tool(Tool::Move)),
    view(Key::KeyE, Does::Tool(Tool::Rotate)),
    view(Key::KeyR, Does::Tool(Tool::Scale)),
    view(Key::KeyB, Does::Tool(Tool::Paint)),
    view(Key::KeyX, Does::FlipSpace),
    view(Key::KeyF, Does::Frame),
    Shortcut {
        key: Key::KeyP,
        command: true,
        shift: false,
        does: Does::PlayPause,
    },
    Shortcut {
        key: Key::F5,
        command: false,
        shift: true,
        does: Does::Stop,
    },
];

/// The keys of the Inspector's shortcuts with the command key, by position like [`SHORTCUTS`]'.
///
/// They are Duplicate's D, Undo's Z, and Redo's Shift+Z and Y. The Inspector acts on them in every
/// mode. So in Play the game doesn't get them, just like it doesn't get the File menu's.
pub const INSPECTOR_KEYS: [Key; 3] = [Key::KeyD, Key::KeyZ, Key::KeyY];

const fn file(key: Key, shift: bool, item: Item) -> Shortcut {
    Shortcut {
        key,
        command: true,
        shift,
        does: Does::File(item),
    }
}

const fn view(key: Key, does: Does) -> Shortcut {
    Shortcut {
        key,
        command: false,
        shift: false,
        does,
    }
}

impl Shortcut {
    /// The shortcut as egui's. The File menu matches egui's shortcuts and names them in its labels.
    pub fn egui(self) -> KeyboardShortcut {
        let mut modifiers = Modifiers::NONE;
        if self.command {
            modifiers = modifiers.plus(Modifiers::COMMAND);
        }
        if self.shift {
            modifiers = modifiers.plus(Modifiers::SHIFT);
        }
        KeyboardShortcut::new(modifiers, egui_key(self.key))
    }
}

/// The run's shortcut pressed first among `events`, a frame's egui input: Play's or Stop's.
///
/// Like the File menu's ([`file::shortcut`]), a key is matched by its position. This takes the
/// shortcuts' presses and repeats out of `events`, and a repeat chooses nothing. Play's is matched
/// only while `play`, because in Play the view hands that key to the game. Stop's always is.
///
/// [`file::shortcut`]: crate::file::shortcut
pub fn run_key(events: &mut Vec<egui::Event>, play: bool) -> Option<Does> {
    let shortcuts = SHORTCUTS.iter().filter(|shortcut| match shortcut.does {
        Does::PlayPause => play,
        Does::Stop => true,
        _ => false,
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
        // egui's winit layer gives the position, unless egui has no key for it.
        let key = physical_key.unwrap_or(key);
        let matched = shortcuts.clone().find(|shortcut| {
            let shortcut = shortcut.egui();
            key == shortcut.logical_key && modifiers.matches_logically(shortcut.modifiers)
        });
        let Some(matched) = matched else {
            return true;
        };
        if !repeat {
            chosen = chosen.or(Some(matched.does));
        }
        false
    });
    chosen
}

/// egui's key at `key`'s position.
///
/// # Panics
///
/// - If `key` isn't one of [`SHORTCUTS`]' keys.
fn egui_key(key: Key) -> egui::Key {
    match key {
        Key::KeyN => egui::Key::N,
        Key::KeyO => egui::Key::O,
        Key::KeyS => egui::Key::S,
        Key::KeyQ => egui::Key::Q,
        Key::KeyW => egui::Key::W,
        Key::KeyE => egui::Key::E,
        Key::KeyR => egui::Key::R,
        Key::KeyB => egui::Key::B,
        Key::KeyX => egui::Key::X,
        Key::KeyF => egui::Key::F,
        Key::KeyP => egui::Key::P,
        Key::F5 => egui::Key::F5,
        _ => unreachable!("a key of the shortcuts' table, which this names each of"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A press of `key` with `modifiers`, at the position egui's winit layer gives.
    fn press(key: egui::Key, modifiers: Modifiers, repeat: bool) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat,
            modifiers,
        }
    }

    /// Ctrl+P (Cmd+P on macOS) plays or pauses, unless the game has the keys. Shift+F5 stops
    /// either way. Each takes its presses and repeats out of egui's input, and a repeat does
    /// nothing. F5 alone, P alone and other keys stay.
    #[test]
    fn ctrl_p_plays_or_pauses_and_shift_f5_stops() {
        let (p, f5) = (egui::Key::P, egui::Key::F5);
        for play in [true, false] {
            let mut events = vec![
                press(p, Modifiers::NONE, false),
                press(f5, Modifiers::NONE, false),
                press(egui::Key::S, Modifiers::COMMAND, false),
            ];
            let kept = events.clone();
            assert_eq!(run_key(&mut events, play), None);
            assert_eq!(events, kept, "not the run's");
            let mut events = vec![press(p, Modifiers::COMMAND, false)];
            let chosen = run_key(&mut events, play);
            assert_eq!(chosen, play.then_some(Does::PlayPause), "play: {play}");
            assert_eq!(events.is_empty(), play, "taken only while matched");
            let mut events = vec![press(f5, Modifiers::SHIFT, false)];
            assert_eq!(run_key(&mut events, play), Some(Does::Stop));
            assert_eq!(events, []);
            let mut events = vec![press(f5, Modifiers::SHIFT, true)];
            assert_eq!(run_key(&mut events, play), None, "a repeat");
            assert_eq!(events, [], "taken all the same");
        }
    }

    /// Every entry in [`SHORTCUTS`] maps to an egui key and formats cleanly.
    #[test]
    fn every_shortcut_names_an_egui_key_and_formats() {
        let egui = egui::Context::default();
        egui.run_ui(egui::RawInput::default(), |_| {})
            .textures_delta
            .clear();
        for shortcut in SHORTCUTS {
            let mapped = shortcut.egui();
            let text = egui.format_shortcut(&mapped);
            assert!(!text.is_empty(), "{shortcut:?}");
            if shortcut.does == Does::Tool(Tool::Paint) {
                assert_eq!(mapped.logical_key, egui::Key::B);
            }
        }
    }
}
