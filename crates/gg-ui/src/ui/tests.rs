//! A frame's steps in order, on small files. The screens of `tests/end_to_end.rs` run them all.

use gg_core::math::Vec2;

use crate::allocations::counted;
use crate::codes;
use crate::diag::Warnings;
use crate::host::{By, Input, Paint, Piece, UiEvent, Way};
use crate::library::Library;
use crate::node::{Dirty, Part, Role, States};
use crate::testing::{Host, NoFiles, frame, grow, library};
use crate::ui::UiInstance;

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
    let mut ui = UiInstance::new(&library, file, "test");
    let (mut host, mut paint) = (Host::default(), Paint::default());
    library
        .load("test.ui", "row other", &mut NoFiles)
        .expect("another");
    library.refresh();
    let mut run = |ui: &mut UiInstance| {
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
        warnings.once(codes::UI_UNBOUND, name, message);
    };
    warn("a");
    warn("b");
    assert_eq!(counted(|| warn("a")).0, 0);
    let said: Vec<String> = warnings.take().map(|one| one.to_string()).collect();
    assert_eq!(said[1], "ui/hud.ui: [ui.unbound] UI `hud` declares no `b`");
    assert_eq!(said.len(), 2);
    warnings.forget();
    warnings.once(codes::UI_UNBOUND, "a", |_| String::new());
    assert_eq!(warnings.take().count(), 1);
}

/// The focus can be given before the tree is built: it waits for the node.
#[test]
fn a_focus_waits_for_its_node() {
    let library = library(
        "data { list: [ { key: a } ] }\nbutton go\nrow still\nfor one in list { button item }",
    );
    let file = library.file("test.ui").expect("just loaded");
    let mut ui = UiInstance::new(&library, file, "test");
    ui.focus("go").expect("a button of the file's");
    ui.focus("item:b").expect("an item that may come");
    assert_eq!(ui.0.wanted, Some(("item:b".into(), false)));
    assert_eq!(
        ui.focus("still").expect_err("a row").code(),
        codes::UI_WRONG_KIND
    );
    assert_eq!(
        ui.focus("nothing").expect_err("no node").code(),
        codes::UI_NO_NODE
    );
    let mut ui = UiInstance(grow("button go\nrow still"));
    ui.focus("go").expect("a button");
    assert_eq!(ui.focused().map(|name| &**name), Some("go"));
    assert_eq!(
        ui.focus("go:1").expect_err("no such item").code(),
        codes::UI_NO_NODE
    );
    assert_eq!(
        ui.focus("still").expect_err("a row").code(),
        codes::UI_WRONG_KIND
    );
    assert_eq!(
        ui.value("go").expect_err("no widget").code(),
        codes::UI_WRONG_KIND
    );
}

/// A container's first control can be asked for, whatever had the focus there: a new hand's first
/// card that can be played. It waits for the list as it's given.
#[test]
fn the_first_of_a_container_is_asked_for() {
    let library = library(
        "data { hand: [ { key: 1, off: false }, { key: 2 }, { key: 3 } ] }
         button end_turn
         row hand { focus: group; for card in hand { button card { disabled: {card.off} } } }",
    );
    let file = library.file("test.ui").expect("just loaded");
    let mut ui = UiInstance::new(&library, file, "test");
    let focused = |ui: &mut UiInstance| {
        frame(&library, &mut Host::default(), |frame| {
            ui.update(frame, 0.1);
        });
        ui.focused().map(|name| name.to_string())
    };
    assert_eq!(focused(&mut ui), None);
    ui.focus("card:3").expect("a card");
    ui.focus("end_turn").expect("a button");
    ui.focus("hand").expect("a container");
    assert_eq!(focused(&mut ui).as_deref(), Some("card:3"), "it had it");
    ui.focus_first("hand").expect("a container");
    assert_eq!(focused(&mut ui).as_deref(), Some("card:1"));
    ui.focus("card:3").expect("a card");
    ui.focus("end_turn").expect("a button");
    let mut hand = ui.list("hand");
    for key in [4_u32, 2, 3] {
        hand.item(key).set("off", key == 4);
    }
    drop(hand);
    ui.focus_first("hand").expect("a container");
    assert_eq!(focused(&mut ui).as_deref(), Some("card:2"), "4 is off");
    let error = ui.focus_first("nothing").expect_err("no node");
    assert_eq!(error.code(), codes::UI_NO_NODE);
}

fn check_focus_after_update(library: &Library, host: &mut Host, ui: &mut UiInstance, name: &str) {
    frame(library, host, |frame| ui.update(frame, 0.1));
    assert_eq!(ui.focused().map(AsRef::as_ref), Some(name));
}

/// Input comes before the frame's update. Both must agree on the button that got the press.
fn confirm(library: &Library, host: &mut Host, ui: &mut UiInstance, name: &str) {
    let pressed = frame(library, host, |frame| {
        ui.input(
            frame,
            Input::Confirm {
                down: true,
                by: By::Key,
            },
        )
    });
    assert_eq!(pressed, Some(UiEvent::Pressed(name.into())));
    assert_eq!(ui.focused().map(AsRef::as_ref), Some(name));
    check_focus_after_update(library, host, ui, name);
}

fn focused_ui(library: &Library, host: &mut Host, name: &str) -> UiInstance {
    let file = library.file("test.ui").expect("loaded");
    let mut ui = UiInstance::new(library, file, "test");
    frame(library, host, |frame| ui.update(frame, 0.1));
    ui.focus(name).expect("a button");
    check_focus_after_update(library, host, &mut ui, name);
    ui
}

#[test]
fn input_after_list_removal_moves_focus_to_next_and_confirms() {
    let library = library(
        "data { items: [ { key: a }, { key: b }, { key: c }, { key: d } ] }
         column { focus: group; for one in items { button item } }",
    );
    let mut host = Host::default();
    let mut ui = focused_ui(&library, &mut host, "item:c");
    // The next item gets the press. Removing the last item falls back to the previous one.
    for (keys, target) in [
        (&["a", "b", "d"][..], "item:d"),
        (&["a", "b"][..], "item:b"),
    ] {
        let mut list = ui.list("items");
        for &key in keys {
            list.item(key);
        }
        drop(list);
        confirm(&library, &mut host, &mut ui, target);
    }
}

#[test]
fn input_after_trap_reload_moves_focus_into_trap() {
    let menu = "button behind\nbutton other";
    let mut library = library(menu);
    let mut host = Host::default();
    let mut ui = focused_ui(&library, &mut host, "behind");
    let modal = "column dialog { focus: group trap first ok; button cancel; button ok }";
    library
        .load("test.ui", &format!("{menu}\n{modal}"), &mut NoFiles)
        .expect("opened");
    confirm(&library, &mut host, &mut ui, "ok");
    library.load("test.ui", menu, &mut NoFiles).expect("closed");
    confirm(&library, &mut host, &mut ui, "behind");
}

#[test]
fn conditional_branch_and_show_toggles_keep_focus_valid() {
    let library = library(
        "data { open: false; shown: true }
         column menu {
             focus: group
             button extra { show: {open} }
             button keep
             button fragile { show: {shown} }
             if open {
                 button confirm
             }
         }",
    );
    let file = library.file("test.ui").expect("just loaded");
    let mut ui = UiInstance::new(&library, file, "test");
    let mut host = Host::default();
    // The branch opens before the first build.
    ui.set("open", true);
    ui.focus("confirm").expect("opening branch");
    confirm(&library, &mut host, &mut ui, "confirm");
    ui.set("open", false);
    check_focus_after_update(&library, &mut host, &mut ui, "fragile");

    // Open it again in a built tree. The focus waits for the rebuild.
    ui.set("open", true);
    ui.focus("confirm").expect("branch opened by set");
    check_focus_after_update(&library, &mut host, &mut ui, "confirm");

    // Removing the branch and hiding its neighbor each move the press one control back.
    ui.set("open", false);
    confirm(&library, &mut host, &mut ui, "fragile");
    ui.set("shown", false);
    confirm(&library, &mut host, &mut ui, "keep");

    ui.set("open", true);
    ui.focus_first("menu").expect("a container");
    check_focus_after_update(&library, &mut host, &mut ui, "extra");
}

/// A component's parameters place and style its nodes by the words they're given, or by default.
#[test]
fn a_parameter_s_word_places_and_styles() {
    let library = library(
        "style large { text.size: 40 }
         component A(side = start, look = body) {
             column { width: 400; anchor: {side}; align: {side}
                 text it \"12345\" { style: {look} }
             }
         }
         A a { side: end; look: large }
         A b",
    );
    let file = library.file("test.ui").expect("just loaded");
    let mut ui = UiInstance::new(&library, file, "test");
    frame(&library, &mut Host::default(), |frame| {
        ui.update(frame, 0.0)
    });
    // A letter is half an em wide.
    let rect = |name: &str| ui.rect(name).expect("it shows");
    assert_eq!((rect("a.it").end().x, rect("a.it").size.x), (1920.0, 100.0));
    assert_eq!((rect("b.it").at.x, rect("b.it").size.x), (0.0, 70.0));
}

/// A name goes back to the file's default, and a field that a list lacks is passed over.
#[test]
fn a_name_is_reset_and_a_field_offered() {
    let library = library("data { gold: 3; slots: [ { key: 1, count: 5 } ] }");
    let file = library.file("test.ui").expect("just loaded");
    let mut ui = UiInstance::new(&library, file, "test");
    assert!(ui.declares("gold") && ui.declares("slots") && !ui.declares("count"));
    ui.set("gold", 8);
    ui.reset("gold");
    ui.reset("slots");
    ui.reset("silver");
    let mut slots = ui.list("slots");
    slots.item(2_u32).offer("count", 9).offer("icon", "a");
    drop(slots);
    frame(&library, &mut Host::default(), |frame| {
        ui.update(frame, 0.0)
    });
    assert_eq!(ui.warnings().count(), 0);
    let data = format!("{:?}", ui.inspect().data);
    assert!(
        data.contains("Number(3.0)") && data.contains("Number(9.0)"),
        "{data}"
    );
}

/// What the focus scrolls moves in a frame whose styles show nothing of the focus: a field's text
/// and open options.
#[test]
fn what_the_focus_scrolls_needs_no_style() {
    let options: Vec<String> = (0..60).map(|at| format!("\"{at}\"")).collect();
    let library = library(&format!(
        "style field {{ }}\nstyle dropdown {{ }}\nfocus: name
        column {{
            field name \"{}\" {{ width: 100; most: 90 }}
            dropdown pick {{ options: [{}] }}
        }}",
        "x".repeat(80),
        options.join(", ")
    ));
    let file = library.file("test.ui").expect("just loaded");
    let (mut ui, mut host) = (UiInstance::new(&library, file, "test"), Host::default());
    let mut run = |ui: &mut UiInstance, sent: Option<Input<'_>>| {
        frame(&library, &mut host, |frame| {
            if let Some(sent) = sent {
                ui.input(frame, sent);
            }
            ui.update(frame, 1.0 / 60.0);
        });
    };
    let rect = |ui: &UiInstance, part: Part, nth: u16| {
        let is = |node: &crate::node::Node| node.role == Role::Part(part, nth);
        let at = ui.0.tree.nodes.iter().position(is).expect("a part");
        ui.0.tree.rects[at]
    };
    let name = |ui: &UiInstance| ui.rect("name").expect("it shows").at.x;
    run(&mut ui, None);
    run(&mut ui, None);
    assert!(
        rect(&ui, Part::Label, 0).at.x < name(&ui) - 900.0,
        "at its end"
    );
    let down = Input::Move {
        way: Way::Down,
        repeat: false,
    };
    run(&mut ui, Some(down));
    assert_eq!(rect(&ui, Part::Label, 0).at.x, name(&ui), "its start");
    let confirm = Input::Confirm {
        down: true,
        by: By::Key,
    };
    run(&mut ui, Some(confirm));
    for nth in 1..60 {
        run(&mut ui, Some(down));
        let lit = rect(&ui, Part::Option, nth);
        assert!(lit.at.y >= 0.0 && lit.end().y <= 1080.0, "{nth}: {lit:?}");
    }
}

/// A UI's panels and texts in a frame: each panel's edges, then each text's place and size and
/// where those are going, the first baseline's place in both.
struct Seen {
    panels: Vec<[f32; 4]>,
    texts: Vec<[Vec2; 2]>,
}

/// What `ui` paints in a view of `pixel` pixels a unit, `dt` seconds later, in pixels.
fn seen(library: &Library, ui: &mut UiInstance, pixel: f32, dt: f32) -> Seen {
    let mut paint = Paint::default();
    frame(library, &mut Host::default(), |frame| {
        frame.pixel = pixel;
        ui.update(frame, dt);
        ui.paint(&mut paint);
    });
    let mut seen = Seen {
        panels: Vec::new(),
        texts: Vec::new(),
    };
    for piece in &paint.pieces {
        match piece {
            Piece::Panel { rect, .. } => {
                let (start, end) = (rect.at * pixel, rect.end() * pixel);
                seen.panels.push([start.x, start.y, end.x, end.y]);
            }
            // As a host draws it: a baseline an em down, on a whole pixel once it rests.
            Piece::Text { at, size, rest, .. } => {
                let baseline = |at: Vec2, size: f32| (at + Vec2::new(0.0, size)) * pixel;
                let rest = baseline(rest.0, rest.1);
                let drawn = baseline(*at, *size) + (rest.round() - rest);
                seen.texts.push([drawn, rest.round()]);
            }
            _ => {}
        }
    }
    seen
}

/// Text stays where it is in its panel as the two move, between pixels, and both land on whole ones
/// without a jump. A panel that grows does too, and what a shrinking title makes room for.
#[test]
fn what_moves_glides_between_pixels_and_lands_on_them() {
    let slides = "style a { padding: 10.3 7.7; fill: #ffffff; transition.place: spring 24
                           enter { offset: -24 5; motion: ease 0.32 arrive } }
         column { anchor: start start; margin: 33.3 20.2
             if first { stack { height: 40.7 } }
             stack { style: a; text \"one\" }
         }";
    let grows =
        "style a { padding: 10.3 7.7; fill: #ffffff; enter { scale: 0.8; motion: ease 0.3 } }
         stack { style: a; text \"one\" }
         if first { }";
    let shrinks = "style t { text.size: 48; transition.text.size: spring 24
                            large { text.size: 111 } }
         column { anchor: center end; margin: 33.3
             text \"TITLE\" { style: t; flag large: {first} }
             stack { fill: #ffffff; padding: 10.3; text \"one\" }
         }";
    for (file, text) in [("slides", slides), ("grows", grows), ("shrinks", shrinks)] {
        let library = library(&format!("data {{ first: true }}\n{text}"));
        let id = library.file("test.ui").expect("just loaded");
        // As 1,080 rows, 1,440 and 2,000 have them.
        for pixel in [1.0, 4.0 / 3.0, 1.85] {
            let mut ui = UiInstance::new(&library, id, "test");
            let mut last = seen(&library, &mut ui, pixel, 0.0);
            let offset = |seen: &Seen| {
                let [drawn, _] = *seen.texts.last().expect("a text");
                let [left, top, ..] = *seen.panels.last().expect("a panel");
                drawn - Vec2::new(left, top)
            };
            let (mut fraction, mut before) = (false, [0.0; 4]);
            for turn in 0..240 {
                if turn == 120 {
                    ui.set("first", false);
                }
                let now = seen(&library, &mut ui, pixel, 1.0 / 120.0);
                let what = format!("{file} at {pixel}, frame {turn}");
                let edges = now.panels.last().expect("a panel");
                fraction |= edges.iter().any(|edge| (edge - edge.round()).abs() > 0.1);
                // It slows to a stop: a jump as it lands would be faster than the frame before.
                let was = last.panels.last().expect("a panel");
                let steps: [f32; 4] = std::array::from_fn(|edge| (edges[edge] - was[edge]).abs());
                if turn % 120 > 20 {
                    let slows = (0..4).all(|edge| steps[edge] < before[edge] + 0.06);
                    assert!(slows, "{what}: {steps:?} after {before:?}");
                }
                before = steps;
                if turn % 120 == 119 {
                    let whole = |pixel: f32| (pixel - pixel.round()).abs() < 1e-3;
                    assert!(edges.iter().all(|&edge| whole(edge)), "{what}: {edges:?}");
                    for [drawn, rest] in &now.texts {
                        assert!((*drawn - *rest).abs().max_element() < 1e-3, "{what}");
                    }
                }
                // A panel that only goes from place to place holds its text still.
                if file != "grows" {
                    let off = (offset(&now) - offset(&last)).abs().max_element();
                    let turned = turn == 120;
                    assert!(off < 2e-3 || turned, "{what}: its text moves {off} in it");
                }
                last = now;
            }
            assert!(fraction, "{file} at {pixel} goes from pixel to pixel");
        }
    }
}

/// A text that changes its size lays everything out twice a frame, as it is and as it will be. Once
/// warm, that allocates nothing.
#[test]
fn a_text_on_its_way_to_a_size_allocates_nothing() {
    let library = library(
        "data { large: true }
         style t { text.size: 48; transition.text.size: spring 24; large { text.size: 111 } }
         column { width: 300
             text \"TITLE\" { style: t; flag large: {large} }
             text \"a note that wraps to its column\" { wrap: true; width: fill }
         }",
    );
    let file = library.file("test.ui").expect("just loaded");
    let mut ui = UiInstance::new(&library, file, "test");
    let (mut host, mut paint) = (Host::default(), Paint::default());
    let mut turn = |large: bool| {
        ui.set("large", large);
        frame(&library, &mut host, |frame| {
            let run = || {
                for _ in 0..60 {
                    paint.clear();
                    ui.update(frame, 1.0 / 60.0);
                    ui.paint(&mut paint);
                }
            };
            counted(run).0
        })
    };
    for _ in 0..3 {
        turn(false);
        turn(true);
    }
    assert_eq!([turn(false), turn(true)], [0, 0]);
}

/// Removing a child from a scaled parent keeps the parent's scale on the leaving departure all the
/// way through `UiInstance::update` and `UiInstance::paint`.
#[test]
fn leaving_child_under_scaled_parent_keeps_size_and_scale() {
    let library = library(
        "data { show_child: true }
         style gone {
             width: 100; height: 50; fill: #ff0000
             leave { opacity: 0; motion: ease 0.5 }
         }
         stack parent { anchor: start start; width: 200; height: 100; align: start start; scale: 2
             if show_child {
                 stack child { style: gone }
             }
         }",
    );
    let file = library.file("test.ui").expect("loaded");
    let mut ui = UiInstance::new(&library, file, "test");
    let mut host = Host::default();
    let mut paint = Paint::default();
    frame(&library, &mut host, |frame| ui.update(frame, 0.1));
    ui.paint(&mut paint);
    let initial = paint
        .pieces
        .iter()
        .find_map(|p| match p {
            Piece::Panel { rect, .. } => Some(*rect),
            _ => None,
        })
        .expect("child panel");
    assert_eq!(initial.size, Vec2::new(200.0, 100.0));

    // Remove the child so it departs into `ui.leaving` and paints while leaving.
    ui.set("show_child", false);
    frame(&library, &mut host, |frame| ui.update(frame, 0.05));
    paint.clear();
    ui.paint(&mut paint);
    let leaving = paint
        .pieces
        .iter()
        .find_map(|p| match p {
            Piece::Panel { rect, .. } => Some(*rect),
            _ => None,
        })
        .expect("leaving child panel");
    assert_eq!(leaving.size, initial.size);
    assert_eq!(leaving.middle(), initial.middle());
    assert_eq!(ui.0.leaving.scales[0], 2.0);
}

/// `Library::theme_sounds` collects sorted, deduplicated sounds from both loaded UI files and
/// `sound.*` theme tokens while excluding `none`.
#[test]
fn library_theme_sounds_collects_files_and_tokens() {
    let mut lib = crate::Library::new();
    lib.set_theme(Some((
        "custom.theme",
        "sound.move: ui/custom_move.sound\nsound.confirm: none\nsound.custom: \"ui/ding.sound\"\n",
    )))
    .expect("theme");
    lib.load(
        "menu.ui",
        "style b { sound.press: ui/file_press.sound }\nbutton ok { style: b }",
        &mut crate::testing::NoFiles,
    )
    .expect("file");
    let sounds = lib.theme_sounds();
    assert!(sounds.windows(2).all(|w| w[0] < w[1]), "sorted and deduped");
    assert!(sounds.contains(&"ui/custom_move.sound"));
    assert!(sounds.contains(&"ui/ding.sound"));
    assert!(sounds.contains(&"ui/file_press.sound"));
    assert!(!sounds.contains(&"none"));
}

/// Same-tick page open + focus handles same-named nodes across `if`/`else` branches and warns
/// `ui.no_node` once if a deferred focus target is still absent after rebuild.
#[test]
fn same_tick_open_and_focus_handles_branches_and_warns_when_absent() {
    let library = library(
        "data { editing: false; page: 0 }
         if editing {
             text target \"read only\"
         } else {
             button target \"edit\"
         }
         if page == 1 {
             button sub \"sub\"
         }",
    );
    let file = library.file("test.ui").expect("loaded");
    let mut ui = UiInstance::new(&library, file, "test");
    let mut host = Host::default();
    ui.set("editing", true);
    frame(&library, &mut host, |frame| ui.update(frame, 0.1));
    assert_eq!(ui.focused(), None);

    // Same tick: switch `editing` to false (where `target` is a button, even though `text target`
    // appears earlier in the template) and immediately call `focus("target")`.
    ui.set("editing", false);
    ui.focus("target")
        .expect("focusable target branch deferred");
    frame(&library, &mut host, |frame| ui.update(frame, 0.1));
    assert_eq!(ui.focused().map(|n| &**n), Some("target"));
    assert_eq!(ui.warnings().count(), 0);

    // Same tick: mutate unrelated data, then request focus on `sub` whose branch stays closed ->
    // deferred and warned once with `ui.no_node` on update.
    ui.set("page", 2);
    ui.focus("sub").expect("deferred because data moved");
    frame(&library, &mut host, |frame| ui.update(frame, 0.1));
    let warnings: Vec<_> = ui.warnings().collect();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0].code, codes::UI_NO_NODE);
}
