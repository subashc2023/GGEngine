//! The nodes that widgets are made of besides what a file writes: switches, tracks, arrows.
//!
//! Package C writes the rest of this module: how each part is sized from its widget's value. The
//! table here is what a rebuild makes, and what `part` blocks name.

use crate::node::{Kind, Part, Widget};

/// A node of a widget's own, and those in it.
#[derive(Debug, PartialEq)]
pub(crate) struct PartNode {
    pub(crate) part: Part,
    /// Tells apart parts of one name: a stepper's arrows are 0 and 1.
    pub(crate) nth: u16,
    pub(crate) kind: Kind,
    /// What it says, unless its widget gives it text: a value, what's typed, a hint, a prompt's
    /// key.
    pub(crate) says: &'static str,
    pub(crate) inside: &'static [Self],
}

/// A part by its name: its kind and the parts in it, or its `nth` and what it says.
macro_rules! part {
    ($part:ident $kind:ident $($inside:expr),*) => {
        PartNode {
            part: Part::$part,
            nth: 0,
            kind: Kind::$kind,
            says: "",
            inside: &[$($inside),*],
        }
    };
    ($part:ident($nth:literal) $says:literal) => {
        PartNode {
            part: Part::$part,
            nth: $nth,
            kind: Kind::Text,
            says: $says,
            inside: &[],
        }
    };
}

/// The nodes that a `kind` has of its own, after its children, or before with `parts: first`.
///
/// Besides them, a control with a string has a [`Part::Label`] as its first child. An open
/// drop-down's options are at the end of the tree, so they draw over everything:
/// [`OPTIONS`], with a [`Part::Option`] in it for each, `nth` its place.
pub(crate) fn parts(kind: Kind) -> &'static [PartNode] {
    match kind {
        Kind::Toggle => &[part!(Own Stack part!(Switch Stack part!(Knob Stack)))],
        Kind::Slider => &[part!(Own Stack
            part!(Track Stack),
            part!(Filled Stack),
            part!(Knob Stack)
        )],
        Kind::Stepper => &[part!(Own Row
            part!(Arrow(0) "\u{2039}"),
            part!(Value Text),
            part!(Arrow(1) "\u{203a}")
        )],
        Kind::Dropdown => &[part!(Own Row part!(Value Text), part!(Arrow(0) "\u{2193}"))],
        Kind::Field => &[part!(Own Stack
            part!(Selection Stack),
            part!(Hint Text),
            part!(Label Text),
            part!(Caret Stack)
        )],
        Kind::Bar => &[part!(Track Stack), part!(Trail Stack), part!(Fill Stack)],
        Kind::Scroll => &[part!(Bar Stack)],
        Kind::Prompt => &[part!(Cap Text)],
        Kind::Row
        | Kind::Column
        | Kind::Stack
        | Kind::Text
        | Kind::Image
        | Kind::Spacer
        | Kind::Area
        | Kind::Button => &[],
    }
}

/// How far `widget`'s value is from its least to its most, from 0 to 1: what its
/// [`Share`](Widget::Share) parts go to. `None` for a widget without such parts.
pub(crate) fn share(widget: &Widget) -> Option<f32> {
    match *widget {
        Widget::Bar { value } => Some(value.clamp(0.0, 1.0)),
        Widget::Toggle { on } => Some(if on { 1.0 } else { 0.0 }),
        Widget::Slider {
            min, max, value, ..
        } => Some(((value - min) / (max - min).max(1e-6)).clamp(0.0, 1.0)),
        _ => None,
    }
}

/// Whether `part` of a `kind` shows the [`share`] of its widget's value.
pub(crate) fn shares(kind: Kind, part: Part) -> bool {
    match kind {
        Kind::Bar => matches!(part, Part::Fill | Part::Trail),
        Kind::Slider => matches!(part, Part::Filled | Part::Knob),
        Kind::Toggle => part == Part::Knob,
        _ => false,
    }
}

/// What holds an open drop-down's options. Its `control` is the drop-down, which layout puts it by.
pub(crate) const OPTIONS: PartNode = part!(Options Column);

#[cfg(test)]
mod tests {
    use super::*;

    /// Every part that a style can name is a node of some widget, and no other is.
    #[test]
    fn every_part_belongs_to_a_widget() {
        fn gather(parts: &[PartNode], into: &mut Vec<Part>) {
            for part in parts {
                into.push(part.part);
                gather(part.inside, into);
            }
        }
        // An option isn't in the table: there's one for each.
        let mut found = vec![OPTIONS.part, Part::Option];
        for kind in Kind::ALL {
            gather(parts(kind), &mut found);
            let held = |part: &PartNode| part.part == Part::Own;
            assert_eq!(
                parts(kind).iter().any(held),
                kind.is_control() && kind != Kind::Button
            );
        }
        assert!(
            Part::ALL.iter().all(|part| found.contains(part)),
            "{found:?}"
        );
        for (at, part) in Part::ALL.into_iter().enumerate() {
            assert_eq!(part as usize, at, "`ALL` is in order");
            assert_eq!(Part::named(part.name()).is_some(), !part.name().is_empty());
        }
    }
}
