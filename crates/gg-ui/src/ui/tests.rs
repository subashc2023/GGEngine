//! A frame's steps in order, as far as this package goes: nodes are styled, and nothing else moves.

use crate::allocations::counted;
use crate::diag::Warnings;
use crate::host::Paint;
use crate::node::{Dirty, States};
use crate::testing::{Host, NoFiles, frame, grow, library};
use crate::ui::Ui;

const FILE: &str = "style a { opacity: 0.5; focus { opacity: 1; gap: 8 } }\nrow it { style: a }";

/// A node marked for its style gets its states' look, and the tree a layout if its box changed.
#[test]
fn a_node_marked_is_styled_again() {
    let mut ui = grow(FILE);
    assert_eq!(ui.tree.target[0].opacity, 0.5);
    assert!(!ui.tree.nodes[0].dirty.has(Dirty::STYLE));
    ui.dirty = Dirty::NONE;
    ui.tree.nodes[0].states = States::FOCUS;
    ui.restyle();
    assert_eq!(ui.tree.target[0].opacity, 0.5, "not marked");
    ui.tree.nodes[0].dirty |= Dirty::STYLE;
    ui.restyle();
    assert_eq!(
        (ui.tree.target[0].opacity, ui.tree.boxes[0].gap),
        (1.0, 8.0)
    );
    assert!(ui.dirty.has(Dirty::LAYOUT));
}

/// A frame runs on a UI of a file loaded again meanwhile, and one that changes nothing allocates
/// nothing.
#[test]
fn a_frame_takes_the_library_s_latest_and_then_allocates_nothing() {
    let mut library = library(FILE);
    let file = library.file("test.ui").expect("just loaded");
    let mut ui = Ui::new(&library, file, "test");
    let (mut host, mut paint) = (Host::default(), Paint::default());
    library
        .load("test.ui", "row other", &mut NoFiles)
        .expect("another");
    library.refresh();
    let mut run = |ui: &mut Ui| {
        frame(&library, &mut host, |frame| {
            let (allocations, ()) = counted(|| {
                paint.clear();
                ui.update(frame, 1.0 / 60.0);
                ui.paint(&mut paint);
            });
            allocations
        })
    };
    run(&mut ui);
    assert_eq!(ui.0.revision, library.revision());
    assert_eq!(run(&mut ui), 0);
}

#[test]
fn a_warning_comes_once_and_then_allocates_nothing() {
    let mut warnings = Warnings::new("hud", "ui/hud.ui");
    let mut warn = |name: &str| {
        let message = |ui: &str| format!("UI `{ui}` declares no `{name}`");
        warnings.once("ui.unbound", name, message);
    };
    warn("a");
    warn("b");
    assert_eq!(counted(|| warn("a")).0, 0);
    let said: Vec<String> = warnings.take().map(|one| one.to_string()).collect();
    assert_eq!(said[1], "ui/hud.ui: [ui.unbound] UI `hud` declares no `b`");
    assert_eq!(said.len(), 2);
    warnings.forget();
    warnings.once("ui.unbound", "a", |_| String::new());
    assert_eq!(warnings.take().count(), 1);
}

/// The focus can be given before the tree is built: it waits for the node.
#[test]
fn a_focus_waits_for_its_node() {
    let library = library(
        "data { list: [ { key: a } ] }\nbutton go\nrow still\nfor one in list { button item }",
    );
    let file = library.file("test.ui").expect("just loaded");
    let mut ui = Ui::new(&library, file, "test");
    ui.focus("go").expect("a button of the file's");
    ui.focus("item:b").expect("an item that may come");
    assert_eq!(ui.0.wanted.as_deref(), Some("item:b"));
    assert_eq!(
        ui.focus("still").expect_err("a row").code(),
        "ui.wrong_kind"
    );
    assert_eq!(
        ui.focus("nothing").expect_err("no node").code(),
        "ui.no_node"
    );
    let mut ui = Ui(grow("button go\nrow still"));
    ui.focus("go").expect("a button");
    assert_eq!(ui.focused().map(|name| &**name), Some("go"));
    assert_eq!(
        ui.focus("go:1").expect_err("no such item").code(),
        "ui.no_node"
    );
    assert_eq!(
        ui.focus("still").expect_err("a row").code(),
        "ui.wrong_kind"
    );
    assert_eq!(
        ui.value("go").expect_err("no widget").code(),
        "ui.wrong_kind"
    );
}
