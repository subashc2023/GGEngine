//! A text field's editing: its caret, its selection, and what's typed, pasted and cut.
//!
//! The caret never stops inside what a reader sees as one character, such as a letter with its
//! accent or a flag. Rust's standard library doesn't know those, so [`joins`] has the common ones.

use std::ops::Range;

use super::{changed, part_of, typing};
use crate::host::{Edit, Frame, UiEvent};
use crate::node::{Case, Dirty, Part, Tree, Widget};
use crate::template::cased;
use crate::tree;
use crate::ui::UiState;

/// What's typed in field `node`. `None` for what's no field.
pub(super) fn text(tree: &Tree, node: u32) -> Option<&str> {
    let Widget::Field { .. } = tree.nodes.get(node as usize)?.widget else {
        return None;
    };
    let label = part_of(tree, node, Part::Label)?;
    let text = &tree.nodes[label as usize].text;
    tree.text.get(text.start as usize..text.end as usize)
}

/// The caret of field `node` and its selection's other end. Data may have cut the text since, so
/// each is held to a place in it.
fn caret(tree: &Tree, node: u32) -> (usize, usize) {
    let text = text(tree, node).unwrap_or_default();
    match tree.nodes[node as usize].widget {
        Widget::Field { caret, from, .. } => (
            boundary(text, caret as usize),
            boundary(text, from as usize),
        ),
        _ => (0, 0),
    }
}

/// Puts the caret of field `node` at `at`, and its selection's other end too unless it `selects`.
///
/// Layout measures where the caret is, so a caret that moved needs one.
fn put_caret(ui: &mut UiState, node: u32, at: usize, selects: bool) {
    let (_, kept) = caret(&ui.tree, node);
    let other = if selects { kept } else { at };
    if let Widget::Field { caret, from, .. } = &mut ui.tree.nodes[node as usize].widget {
        let was = (*caret, *from);
        (*caret, *from) = (at as u32, other as u32);
        if was != (*caret, *from) {
            ui.dirty |= Dirty::LAYOUT;
        }
    }
}

/// Moves the caret of field `node` a character on or back. It goes to the end of a selection that
/// way instead, unless it `selects`.
pub(super) fn step(ui: &mut UiState, node: u32, on: bool, selects: bool) {
    let (at, from) = caret(&ui.tree, node);
    let text = text(&ui.tree, node).unwrap_or_default();
    let to = match (on, selects || at == from) {
        (false, false) => at.min(from),
        (true, false) => at.max(from),
        (false, true) => before(text, at),
        (true, true) => after(text, at),
    };
    put_caret(ui, node, to, selects);
}

/// Whether field `node`'s text runs right to left, as layout last measured it.
fn right_to_left(tree: &Tree, node: u32) -> bool {
    let label = part_of(tree, node, Part::Label);
    label.is_some_and(|label| tree.measured[label as usize].rtl)
}

/// Applies `edit` to field `node`. `shift` selects as far as the caret goes.
pub(super) fn edit(ui: &mut UiState, node: u32, edit: Edit, shift: bool) -> Option<UiEvent> {
    let (at, from) = caret(&ui.tree, node);
    let selected = at.min(from)..at.max(from);
    let text = text(&ui.tree, node)?;
    let cut = match edit {
        Edit::Left | Edit::Right => {
            // Left goes on in a text that runs right to left.
            let on = (edit == Edit::Right) != right_to_left(&ui.tree, node);
            step(ui, node, on, shift);
            return None;
        }
        Edit::Home => {
            put_caret(ui, node, 0, shift);
            return None;
        }
        Edit::End => {
            let end = text.len();
            put_caret(ui, node, end, shift);
            return None;
        }
        Edit::All => {
            let end = text.len();
            put_caret(ui, node, 0, false);
            put_caret(ui, node, end, true);
            return None;
        }
        Edit::Copy | Edit::Cut => {
            if !selected.is_empty() {
                ui.copied = Some(text[selected.clone()].to_owned());
            }
            if edit == Edit::Copy {
                return None;
            }
            selected
        }
        Edit::Backspace | Edit::Delete if !selected.is_empty() => selected,
        Edit::Backspace => before(text, at)..at,
        Edit::Delete => at..after(text, at),
    };
    if cut.is_empty() {
        return None;
    }
    splice(ui, node, cut, "")
}

/// Types `typed` into the field with the focus, over its selection: as much as fits. A control
/// character types nothing.
pub(super) fn typed(ui: &mut UiState, typed: &str) -> Option<UiEvent> {
    let node = typing(ui)?;
    if typed.chars().any(char::is_control) {
        return None;
    }
    put(ui, node, typed)
}

/// Types the first line of `pasted`, without its control characters: a code copied from a chat may
/// have a tab or a line's end.
pub(super) fn paste(ui: &mut UiState, pasted: &str) -> Option<UiEvent> {
    let node = typing(ui)?;
    let line = pasted.lines().next().unwrap_or_default();
    if !line.chars().any(char::is_control) {
        return put(ui, node, line);
    }
    let line: String = line.chars().filter(|c| !c.is_control()).collect();
    put(ui, node, &line)
}

/// Puts as much of `typed` as field `node` has room for over its selection.
fn put(ui: &mut UiState, node: u32, typed: &str) -> Option<UiEvent> {
    let Widget::Field { most, .. } = ui.tree.nodes[node as usize].widget else {
        return None;
    };
    let (at, from) = caret(&ui.tree, node);
    let selected = at.min(from)..at.max(from);
    let text = text(&ui.tree, node)?;
    let kept = text.chars().count() - text[selected.clone()].chars().count();
    let mut room = (most as usize).saturating_sub(kept);
    let label = part_of(&ui.tree, node, Part::Label)?;
    let case = ui.tree.boxes[label as usize].case;
    // A letter can expand in its new case. Accept the whole letter or none of it.
    let mut fits = typed.len();
    for (at, ch) in typed.char_indices() {
        let count = match case {
            Case::AsWritten => 1,
            Case::Upper => ch.to_uppercase().count(),
            Case::Lower => ch.to_lowercase().count(),
        };
        if count > room {
            fits = boundary(typed, at);
            break;
        }
        room -= count;
    }
    if fits == 0 {
        return None;
    }
    splice(ui, node, selected, &typed[..fits])
}

/// Has field `node` say `put`, in its case, where `cut` was, with the caret after it.
fn splice(ui: &mut UiState, node: u32, cut: Range<usize>, put: &str) -> Option<UiEvent> {
    let label = part_of(&ui.tree, node, Part::Label)?;
    let mut typed = std::mem::take(&mut ui.input.typed);
    typed.clear();
    let text = text(&ui.tree, node)?;
    typed.push_str(&text[..cut.start]);
    cased(put, ui.tree.boxes[label as usize].case, &mut typed);
    let caret = typed.len();
    typed.push_str(&text[cut.end..]);
    tree::put_text(ui, label, &typed);
    ui.input.typed = typed;
    put_caret(ui, node, caret, false);
    changed(ui, node, true)
}

/// Puts the caret of field `node` where it was clicked, `x` canvas units across the view.
pub(super) fn click(ui: &mut UiState, frame: &mut Frame<'_>, node: u32, x: f32) {
    if let Some(at) = byte_at(ui, frame, node, x) {
        put_caret(ui, node, at, false);
    }
}

/// Selects as far as the pointer, `x` canvas units across the view.
pub(super) fn drag_to(ui: &mut UiState, frame: &mut Frame<'_>, node: u32, x: f32) {
    if let Some(at) = byte_at(ui, frame, node, x) {
        put_caret(ui, node, at, true);
    }
}

/// The byte of field `node`'s text whose caret is nearest `x` canvas units across the view.
fn byte_at(ui: &UiState, frame: &mut Frame<'_>, node: u32, x: f32) -> Option<usize> {
    let tree = &ui.tree;
    let label = part_of(tree, node, Part::Label)? as usize;
    let (look, scale) = (&tree.shown[label], tree.scales[label].max(1e-3));
    let text = text(tree, node)?;
    let x = (x - tree.rects[label].at.x) / scale;
    let (font, size) = (tree.boxes[label].font, look.text_size);
    let found = (frame.measure).byte_at(text, font, size, look.text.tracking, x);
    Some(boundary(text, found))
}

/// The last place a caret can be in `text` at or before byte `at`.
fn boundary(text: &str, at: usize) -> usize {
    if at >= text.len() {
        return text.len();
    }
    let mut start = 0;
    loop {
        let next = after(text, start);
        if next > at {
            return start;
        }
        start = next;
    }
}

/// Where a step back from `at` goes in `text`: to the start of what's before it.
fn before(text: &str, at: usize) -> usize {
    match at {
        0 => 0,
        at => boundary(text, at.min(text.len()) - 1),
    }
}

/// Where a step on from `at` goes in `text`: past the character there and all that joins it.
fn after(text: &str, at: usize) -> usize {
    let Some(rest) = text.get(at..) else {
        return text.len();
    };
    let mut characters = rest.char_indices();
    let Some((_, mut last)) = characters.next() else {
        return at;
    };
    // Flags are pairs of letters of their own.
    let mut flags = usize::from(is_flag(last));
    for (off, next) in characters {
        let pairs = is_flag(last) && is_flag(next) && flags % 2 == 1;
        if !(joins(next) || pairs || (last == JOINER && next > '\u{ff}')) {
            return at + off;
        }
        flags += usize::from(is_flag(next));
        last = next;
    }
    text.len()
}

/// It makes one emoji of the two beside it.
const JOINER: char = '\u{200d}';

fn is_flag(character: char) -> bool {
    ('\u{1f1e6}'..='\u{1f1ff}').contains(&character)
}

/// Whether `character` is part of what a reader sees as the character before it.
///
/// It has the marks of Latin, Greek, Cyrillic, Hebrew, Arabic, Thai, Lao, kana and Hangul's parts,
/// the vowel signs of India's scripts, and emoji's variants, tones and tags. It doesn't know the
/// consonants that India's scripts write as one.
fn joins(character: char) -> bool {
    matches!(character,
        '\u{300}'..='\u{36f}'
        | '\u{483}'..='\u{489}'
        | '\u{591}'..='\u{5bd}' | '\u{5bf}' | '\u{5c1}' | '\u{5c2}' | '\u{5c4}' | '\u{5c5}'
        | '\u{610}'..='\u{61a}' | '\u{64b}'..='\u{65f}' | '\u{670}'
        | '\u{6d6}'..='\u{6dc}' | '\u{6df}'..='\u{6e4}' | '\u{6e7}' | '\u{6e8}'
        | '\u{6ea}'..='\u{6ed}'
        | '\u{e31}' | '\u{e34}'..='\u{e3a}' | '\u{e47}'..='\u{e4e}'
        | '\u{eb1}' | '\u{eb4}'..='\u{ebc}' | '\u{ec8}'..='\u{ece}'
        | '\u{1160}'..='\u{11ff}'
        | '\u{1ab0}'..='\u{1aff}' | '\u{1dc0}'..='\u{1dff}'
        | '\u{200c}' | JOINER
        | '\u{20d0}'..='\u{20ff}'
        | '\u{3099}' | '\u{309a}'
        | '\u{fe00}'..='\u{fe0f}' | '\u{fe20}'..='\u{fe2f}'
        | '\u{1f3fb}'..='\u{1f3ff}'
        | '\u{e0020}'..='\u{e007f}' | '\u{e0100}'..='\u{e01ef}')
        || joins_in_india(character)
}

/// Whether `character` is a sign that India's scripts write around the letter before it.
///
/// Devanagari to Malayalam have a block of 128 each, with their signs at the same places in it.
fn joins_in_india(character: char) -> bool {
    let at = character as u32;
    (0x900..0xd80).contains(&at)
        && matches!(at % 0x80, 0x00..=0x03 | 0x3c | 0x3e..=0x4d | 0x55..=0x57 | 0x62..=0x63)
}

#[cfg(test)]
mod tests {
    use super::{after, before, boundary};

    /// The caret steps over what a reader sees as one character, however many bytes that is.
    #[test]
    fn a_step_goes_past_a_whole_character() {
        for whole in [
            "a",
            "é",
            "e\u{301}",
            "e\u{301}\u{323}",
            "\u{1f1eb}\u{1f1f7}",
            "\u{1f469}\u{200d}\u{1f680}",
            "\u{1f44d}\u{1f3fd}",
            "\u{2764}\u{fe0f}",
            "1\u{fe0f}\u{20e3}",
            "か\u{3099}",
            "\u{915}\u{93f}",
            "\u{1112}\u{1161}\u{11ab}",
        ] {
            let text = format!("x{whole}y");
            let end = 1 + whole.len();
            assert_eq!(after(&text, 1), end, "{whole:?}");
            assert_eq!(before(&text, end), 1, "{whole:?}");
            for inside in 1..end {
                assert_eq!(boundary(&text, inside), 1, "{whole:?} at {inside}");
            }
        }
        let flags = "\u{1f1eb}\u{1f1f7}\u{1f1ef}\u{1f1f5}";
        assert_eq!((after(flags, 0), after(flags, 8)), (8, 16), "two flags");
        assert_eq!((before("", 0), after("", 0), boundary("", 4)), (0, 0, 0));
        assert_eq!(before("ab", 9), 1);
    }
}
