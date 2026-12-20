//! Layout and settling, on trees grown from files.
//!
//! Letters are half an em wide and lines 1.2 ems tall, as `testing::Host` has them. Files with
//! widgets give them styles of their own, so the library's doesn't reach these numbers.

use gg_core::math::Vec2;

use super::*;
use crate::allocations::counted;
use crate::host::Ambient;
use crate::node::Dirty;
use crate::testing::{Defaults, Host, grow};
use crate::ui::UiState;

const VIEW: Vec2 = Vec2::new(1920.0, 1080.0);

/// A menu whose sizes are all lengths, so each place is known.
///
/// - Four buttons in a column in the view's middle.
/// - A row along the top with a button at each end and room between.
/// - A stack in the lower right corner, padded round another.
const MENU: &str = "
    style button { }
    column menu { gap: 20
        button play \"PLAY\" { width: 400; height: 80 }
        button options { width: 400; height: 80 }
        button credits { width: 400; height: 80 }
        button quit { width: 400; height: 80 }
    }
    row hud { anchor: center start; width: fill; margin: 40 20
        button left { width: 100; height: 60 }
        stack room { width: fill }
        button right { width: 100; height: 60 }
    }
    stack corner { anchor: end end; margin: 30; padding: 10 20
        stack inside { width: 100; height: 50 }
    }";

/// The UI of `text`, laid out and settled in a view `wide` units across, at a pixel a unit.
fn laid(text: &str, wide: f32) -> UiState {
    let mut ui = grow(text);
    again(&mut ui, wide);
    ui
}

/// Lays `ui` out and settles it. It gives how often the host was asked to measure.
fn again(ui: &mut UiState, wide: f32) -> usize {
    let mut host = Host::default();
    lay_out(&mut ui.tree, &mut host, Vec2::new(wide, 1080.0));
    settle(&mut ui.tree, 1.0);
    host.measured
}

fn named(ui: &UiState, name: &str) -> usize {
    ui.find(name).unwrap_or_else(|error| panic!("{error:#}")) as usize
}

/// Where `name` is: x, y, width and height.
fn rect(ui: &UiState, name: &str) -> [f32; 4] {
    sides_of(ui.tree.rects[named(ui, name)])
}

fn sides_of(Rect { at, size }: Rect) -> [f32; 4] {
    [at.x, at.y, size.x, size.y]
}

/// Hides or shows `name` and what's under it, as a rebind and motion's end leave them.
fn show(ui: &mut UiState, name: &str, shows: bool) {
    let top = named(ui, name);
    ui.tree.nodes[top].visible = shows;
    let end = ui.tree.nodes[top].end as usize;
    for node in &mut ui.tree.nodes[top..end] {
        node.shows = shows;
        node.life = if shows { Life::Alive } else { Life::Gone };
    }
}

/// Every number of `rects` is one.
fn assert_finite(ui: &UiState) {
    let tree = &ui.tree;
    for (at, rect) in tree.base.iter().chain(&tree.rects).enumerate() {
        let fine = rect.at.is_finite() && rect.size.is_finite() && rect.size.min_element() >= 0.0;
        assert!(fine, "rectangle {at}: {rect:?}");
    }
    let clips = tree.clips.iter().flatten();
    assert!(
        clips
            .clone()
            .all(|clip| clip.at.is_finite() && clip.size.is_finite())
    );
    assert!(tree.scales.iter().all(|scale| scale.is_finite()));
    assert!(tree.opacities.iter().all(|one| (0.0..=1.0).contains(one)));
}

/// Nodes lie where their sizes, padding, gaps, margins, alignment and anchors put them, in a view
/// of any width.
#[test]
fn nodes_lie_where_their_sizes_and_alignment_put_them() {
    let ui = laid(MENU, 1920.0);
    // Four buttons and three gaps, 380 high, in the middle.
    assert_eq!(rect(&ui, "menu"), [760.0, 350.0, 400.0, 380.0]);
    assert_eq!(rect(&ui, "play"), [760.0, 350.0, 400.0, 80.0]);
    assert_eq!(rect(&ui, "quit"), [760.0, 650.0, 400.0, 80.0]);
    // Along the top inside its margin, the room between its buttons filled.
    assert_eq!(rect(&ui, "hud"), [40.0, 20.0, 1840.0, 60.0]);
    assert_eq!(rect(&ui, "left"), [40.0, 20.0, 100.0, 60.0]);
    assert_eq!(rect(&ui, "room"), [140.0, 20.0, 1640.0, 0.0]);
    assert_eq!(rect(&ui, "right"), [1780.0, 20.0, 100.0, 60.0]);
    assert_eq!(rect(&ui, "corner"), [1770.0, 960.0, 120.0, 90.0]);
    assert_eq!(rect(&ui, "inside"), [1780.0, 980.0, 100.0, 50.0]);

    let narrower = laid(MENU, 1440.0);
    assert_eq!(rect(&narrower, "menu"), [520.0, 350.0, 400.0, 380.0]);
    assert_eq!(rect(&narrower, "right"), [1300.0, 20.0, 100.0, 60.0]);
    assert_eq!(rect(&narrower, "corner"), [1290.0, 960.0, 120.0, 90.0]);
}

/// Fills share what's left by their shares, none below what it holds. What no fill takes goes where
/// the parent's alignment puts it. A node goes across by its anchor, or its parent's alignment.
#[test]
fn fills_share_what_the_others_leave() {
    let ui = laid(
        "row shared { width: 600; gap: 10; anchor: start start
            stack one { width: fill }
            stack two { width: fill 2 }
            stack fixed { width: 100 }
        }
        row held { width: 300; anchor: start end
            stack wide { width: fill; stack { width: 250 } }
            stack narrow { width: fill }
        }
        stack aligned { width: 300; height: 200; padding: 10 20; align: end end; anchor: end start
            stack end { width: 100; height: 50 }
            stack start { anchor: start start; width: 20; height: 20 }
            stack filled { width: fill; height: fill }
        }
        row short { height: 50; anchor: start center
            stack tall { height: fill; stack { width: 10; height: 100 } }
        }
        stack small { width: 40; height: 40; anchor: center end
            stack big { width: fill; height: fill; stack { width: 60; height: 20 } }
        }
        row spare { width: 500; anchor: end center; align: end end
            stack last { width: 100; height: 40 }
            stack tallest { width: 50; height: 60 }
        }",
        1920.0,
    );
    assert_eq!(rect(&ui, "one"), [0.0, 0.0, 160.0, 0.0]);
    assert_eq!(rect(&ui, "two"), [170.0, 0.0, 320.0, 0.0]);
    assert_eq!(rect(&ui, "fixed"), [500.0, 0.0, 100.0, 0.0]);
    assert_eq!(rect(&ui, "wide"), [0.0, 1080.0, 250.0, 0.0]);
    assert_eq!(rect(&ui, "narrow"), [250.0, 1080.0, 50.0, 0.0]);
    assert_eq!(rect(&ui, "aligned"), [1620.0, 0.0, 300.0, 200.0]);
    assert_eq!(rect(&ui, "end"), [1810.0, 130.0, 100.0, 50.0]);
    assert_eq!(rect(&ui, "start"), [1630.0, 20.0, 20.0, 20.0]);
    assert_eq!(rect(&ui, "filled"), [1630.0, 20.0, 280.0, 160.0]);
    // A fill is at least what it holds, across a row and in a stack, and goes past the room.
    assert_eq!(rect(&ui, "short"), [0.0, 515.0, 10.0, 50.0]);
    assert_eq!(rect(&ui, "tall"), [0.0, 515.0, 10.0, 100.0]);
    assert_eq!(rect(&ui, "small"), [940.0, 1040.0, 40.0, 40.0]);
    assert_eq!(rect(&ui, "big"), [930.0, 1040.0, 60.0, 40.0]);
    assert_eq!(rect(&ui, "last"), [1770.0, 530.0, 100.0, 40.0]);
    assert_eq!(rect(&ui, "tallest"), [1870.0, 510.0, 50.0, 60.0]);
}

/// `min` and `max` hold a fit, a fill, a percentage and a length, and `min` wins. A percentage is
/// of the parent's whole room. Ems are of the node's own text size.
#[test]
fn least_and_most_sizes_shares_and_ems() {
    let ui = laid(
        "row a { anchor: start start; width: 1000; padding: 50 0; gap: 10
            stack capped { width: fill; max_width: 100; height: 10 }
            stack raised { width: fill 0.5; min_width: 300; height: 10 }
            stack rest { width: fill; height: 10 }
            stack half { width: 25%; height: 10 }
        }
        stack b { anchor: end start; width: 400; height: 200
            stack fits { min_width: 120; max_height: 30; stack { width: 50; height: 60 } }
            stack tops { anchor: start start; width: fill; max_width: 100; height: 50%
                         max_height: 70 }
            stack both { width: 500; max_width: 100; min_width: 150 }
        }
        text ems \"ab\" { anchor: start end; text.size: 20; width: 3em; height: 2.5em
                        padding: 0.5em }
        ",
        1920.0,
    );
    // 900 of room, 30 of gaps and 225 for the quarter leave 645 to the fills.
    assert_eq!(rect(&ui, "capped"), [50.0, 0.0, 100.0, 10.0]);
    assert_eq!(rect(&ui, "raised"), [160.0, 0.0, 300.0, 10.0]);
    assert_eq!(rect(&ui, "rest"), [470.0, 0.0, 245.0, 10.0]);
    assert_eq!(rect(&ui, "half"), [725.0, 0.0, 225.0, 10.0]);
    assert_eq!(rect(&ui, "fits")[2..], [120.0, 30.0]);
    assert_eq!(rect(&ui, "tops"), [1520.0, 0.0, 100.0, 70.0]);
    assert_eq!(rect(&ui, "both")[2], 150.0);
    assert_eq!(rect(&ui, "ems"), [0.0, 1030.0, 60.0, 50.0]);
}

/// Padding and margins take four sides.
#[test]
fn padding_and_margin_have_four_sides() {
    let ui = laid(
        "column a { anchor: start start; padding: 1 2 3 4; gap: 5
            stack b { margin: 10 20 30 40; width: 100; height: 50 }
            stack c { width: fill; height: 10; margin: 7 0 8 0 }
        }",
        1920.0,
    );
    assert_eq!(rect(&ui, "a"), [0.0, 0.0, 144.0, 131.0]);
    assert_eq!(rect(&ui, "b"), [11.0, 22.0, 100.0, 50.0]);
    assert_eq!(rect(&ui, "c"), [8.0, 117.0, 125.0, 10.0]);
}

/// Sharing gives each fill its share, held to its least and its most, and all of them what's left,
/// as far as they can take it.
#[test]
fn what_is_left_is_shared_out_whole() {
    // A small generator of its own: the same numbers in every run.
    let mut seed = 7_u64;
    let mut next = |most: f32| {
        seed = crate::node::mix(seed, 1);
        (seed % 10_000) as f32 / 10_000.0 * most
    };
    for round in 0..300 {
        let fills: Vec<[f32; 3]> = (0..round % 12 + 1)
            .map(|_| {
                let least = next(120.0);
                let most = match next(2.0) < 1.0 {
                    true => f32::INFINITY,
                    false => least + next(200.0),
                };
                [0.5 + next(4.0), least, most]
            })
            .collect();
        let left = next(1500.0);
        let all = || {
            fills
                .iter()
                .map(|&[share, least, most]| Filling { share, least, most })
        };
        let each = share_out(left, all);
        let taken: f32 = all().map(|fill| fill.takes(each)).sum();
        let least: f32 = all().map(|fill| fill.least).sum();
        let most: f32 = all().map(|fill| fill.most).sum();
        let wanted = left.min(most).max(least);
        assert!(
            (taken - wanted).abs() < 0.05,
            "{taken} of {wanted}: {fills:?}"
        );
    }
}

/// A text that wraps breaks to the width it's given, and the row it's in grows to its lines.
#[test]
fn wrapping_text_sets_its_row_s_height() {
    // Ten units a letter. 300 less the 100 beside it is twenty letters.
    let ui = laid(
        "column list { width: 300; anchor: start start
            row first { width: fill
                stack icon { width: 100; height: 10 }
                text says \"one two three four five six\" { wrap: true; width: fill; text.size: 20 }
            }
            stack below { width: 10; height: 10 }
        }",
        1920.0,
    );
    let says = named(&ui, "says");
    assert_eq!(broken_text(&ui.tree, says), "one two three four\nfive six");
    assert_eq!(said(&ui.tree, says), "one two three four five six");
    assert_eq!(rect(&ui, "says"), [100.0, 0.0, 200.0, 48.0]);
    assert_eq!(rect(&ui, "first"), [0.0, 0.0, 300.0, 48.0]);
    assert_eq!(rect(&ui, "below")[1], 48.0);
}

/// A fit takes what it asks for while there's room. What can do with less gives way: a text that
/// wraps down to its longest word, one that's cut down to nothing, and a scroll along itself.
#[test]
fn fits_give_way_where_they_can() {
    let text = |wide: f32| {
        format!(
            "row it {{ width: {wide}; anchor: start start
                text wraps \"aaaa bb cc\" {{ wrap: true; text.size: 20 }}
                text stays \"ddd\" {{ text.size: 20 }}
            }}"
        )
    };
    for (room, wraps, lines) in [
        (500.0, 100.0, "aaaa bb cc"),
        (130.0, 100.0, "aaaa bb cc"),
        (110.0, 80.0, "aaaa bb\ncc"),
        (80.0, 50.0, "aaaa\nbb cc"),
        // No narrower than its longest word, so the row is too small.
        (20.0, 40.0, "aaaa\nbb\ncc"),
    ] {
        let ui = laid(&text(room), 1920.0);
        assert_eq!(rect(&ui, "wraps")[2], wraps, "in {room}");
        assert_eq!(rect(&ui, "stays")[..3], [wraps, 0.0, 30.0], "in {room}");
        assert_eq!(
            broken_text(&ui.tree, named(&ui, "wraps")),
            lines,
            "in {room}"
        );
    }
    let ui = laid(
        "style scroll { }
        column page { anchor: start start
            stack head { width: 50; height: 100 }
            scroll list { stack row { width: 50; height: 3000 } }
            stack foot { width: 50; height: 80 }
        }
        column few { anchor: end start
            scroll short { height: fill; stack { width: 50; height: 300 } }
        }",
        1920.0,
    );
    // The column can do with less than the view, so it has the view, and its list what's left.
    assert_eq!(rect(&ui, "page"), [0.0, 0.0, 50.0, 1080.0]);
    assert_eq!(rect(&ui, "list"), [0.0, 100.0, 50.0, 900.0]);
    assert_eq!(rect(&ui, "foot")[1], 1000.0);
    assert_eq!(most(&ui, "list"), 2100.0);
    assert_eq!(rect(&ui, "short"), [1870.0, 0.0, 50.0, 300.0]);
}

/// `lines` cuts what's past them, and what's too wide, with an ellipsis that fits.
#[test]
fn lines_past_the_most_are_cut_with_an_ellipsis() {
    let shows = |props: &str, text: &str| {
        let file = format!("text it \"{text}\" {{ text.size: 20; anchor: start start; {props} }}");
        let ui = laid(&file, 1920.0);
        let it = named(&ui, "it");
        let shown = broken_text(&ui.tree, it).to_owned();
        (shown, rect(&ui, "it")[3])
    };
    let one = |text: &str| (text.to_owned(), 24.0);
    assert_eq!(shows("width: 100; lines: 1", "a lantern"), one("a lantern"));
    assert_eq!(
        shows("width: 80; lines: 1", "a lantern"),
        one("a lante\u{2026}")
    );
    // The space before it goes.
    assert_eq!(shows("width: 30; lines: 1", "a lantern"), one("a\u{2026}"));
    assert_eq!(shows("width: 5; lines: 1", "a lantern"), one(""));
    assert_eq!(shows("lines: 1", "a\\nb"), one("a\u{2026}"));
    let two = |text: &str| (text.to_owned(), 48.0);
    let words = "one two three four five";
    assert_eq!(
        shows("width: 90; wrap: true; lines: 2", words),
        two("one two\nthree\u{2026}")
    );
    assert_eq!(
        shows("width: 130; wrap: true; lines: 2", words),
        two("one two three\nfour five")
    );
    assert_eq!(
        shows("width: 70; lines: 2", "lanterns\\nrope\\nmap"),
        two("lanter\u{2026}\nrope\u{2026}")
    );
    // Characters of several bytes are cut between them.
    assert_eq!(shows("width: 35; lines: 1", "éééééé"), one("éé\u{2026}"));
}

/// An image is its texture's size, at a unit a pixel, and keeps its shape with one side given. One
/// that fills shrinks to its room.
#[test]
fn an_image_keeps_its_shape() {
    // Textures are 64 by 32 here.
    let ui = laid(
        "row { anchor: start start
            image plain { source: \"a.png\" }
            image wide { source: \"a.png\"; width: 100 }
            image tall { source: \"a.png\"; height: 100 }
            image both { source: \"a.png\"; width: 10; height: 10 }
            image none { source: \"nothing.png\" }
            image framed { source: \"a.png\"; width: 74; padding: 5 }
            image held { source: \"a.png\"; max_width: 32 }
        }
        column { anchor: end start; width: 200
            image filled { source: \"a.png\"; width: fill }
        }
        row { anchor: start end; width: 110; gap: 10
            image first { source: \"a.png\"; width: fill; max_width: 60 }
            image second { source: \"a.png\"; width: fill; max_width: 60 }
        }",
        1920.0,
    );
    let size = |name| [rect(&ui, name)[2], rect(&ui, name)[3]];
    assert_eq!(size("plain"), [64.0, 32.0]);
    assert_eq!(size("wide"), [100.0, 50.0]);
    assert_eq!(size("tall"), [200.0, 100.0]);
    assert_eq!(size("both"), [10.0, 10.0]);
    assert_eq!(size("none"), [0.0, 0.0]);
    assert_eq!(size("framed"), [74.0, 42.0]);
    assert_eq!(size("held"), [32.0, 16.0]);
    assert_eq!(size("filled"), [200.0, 100.0]);
    assert_eq!([size("first"), size("second")], [[50.0, 25.0]; 2]);
}

/// A hidden node and what's under it take no room, unless it keeps its room. Shown again, they
/// glide from nowhere.
#[test]
fn a_hidden_node_takes_no_room_unless_it_keeps_it() {
    let mut ui = laid(MENU, 1920.0);
    show(&mut ui, "options", false);
    show(&mut ui, "corner", false);
    again(&mut ui, 1920.0);
    // Three buttons and two gaps, 280 high.
    assert_eq!(rect(&ui, "menu"), [760.0, 400.0, 400.0, 280.0]);
    assert_eq!(rect(&ui, "credits"), [760.0, 500.0, 400.0, 80.0]);
    assert_eq!(rect(&ui, "options")[2..], [0.0, 0.0]);
    assert_eq!(rect(&ui, "inside")[2..], [0.0, 0.0]);
    show(&mut ui, "options", true);
    again(&mut ui, 1920.0);
    assert_eq!(rect(&ui, "options"), [760.0, 450.0, 400.0, 80.0]);
    assert_eq!(ui.tree.was[named(&ui, "options")], None, "it's as new");

    let kept = MENU
        .replace("button options {", "button options { keep_room: true;")
        .replace("stack corner {", "stack corner { keep_room: true;");
    let mut ui = laid(&kept, 1920.0);
    let names = ["menu", "options", "credits", "corner", "inside"];
    let shown = names.map(|name| rect(&ui, name));
    show(&mut ui, "options", false);
    show(&mut ui, "corner", false);
    again(&mut ui, 1920.0);
    assert_eq!(names.map(|name| rect(&ui, name)), shown);
    // What's hidden by its own `show` in a node that keeps its room still takes none.
    show(&mut ui, "inside", false);
    again(&mut ui, 1920.0);
    assert_eq!(rect(&ui, "corner")[2..], [20.0, 40.0]);
}

/// A node that leaves takes no room, and stays where it was with everything under it.
#[test]
fn a_leaving_node_stays_where_it_was() {
    let mut ui = laid(
        "column list { anchor: start start
            stack one { width: 10; height: 10 }
            stack two { padding: 5; stack inner { width: 10; height: 10 } }
            stack three { width: 10; height: 10 }
        }",
        1920.0,
    );
    let before = ["two", "inner"].map(|name| rect(&ui, name));
    show(&mut ui, "two", false);
    let (two, inner) = (named(&ui, "two"), named(&ui, "inner"));
    for node in [two, inner] {
        ui.tree.nodes[node].life = Life::Leaving { t: 0.0 };
    }
    again(&mut ui, 1920.0);
    assert_eq!(["two", "inner"].map(|name| rect(&ui, name)), before);
    assert_eq!(rect(&ui, "three")[1], 10.0, "the gap closed");
    assert_eq!(rect(&ui, "list")[3], 20.0);
}

/// `was` is where layout had a node the last time: nothing for a new one, what a rebuild carried
/// for one it kept, and nothing again in a view of another size.
#[test]
fn layout_keeps_where_it_had_each_node() {
    let mut ui = laid(MENU, 1920.0);
    let (play, menu) = (named(&ui, "play"), named(&ui, "menu"));
    assert_eq!(ui.tree.was[play], None);
    let first = ui.tree.base[play];
    show(&mut ui, "options", false);
    again(&mut ui, 1920.0);
    assert_eq!(ui.tree.was[play], Some(first));
    assert_ne!(ui.tree.base[play], first);
    again(&mut ui, 1440.0);
    assert_eq!(
        ui.tree.was[play], None,
        "a new view moves everything at once"
    );

    let mut rebuilt = grow(MENU);
    rebuilt.tree.was[play] = Some(first);
    again(&mut rebuilt, 1920.0);
    assert_eq!(rebuilt.tree.was[play], Some(first), "carried");
    assert_eq!(rebuilt.tree.was[menu], None);
}

const LIST: &str = "
    style scroll { }
    scroll list { anchor: start start; width: 300; height: 250; padding: 0 10; gap: 10
        stack a { width: fill; height: 80; stack inner { width: 10; height: 10 } }
        stack b { width: fill; height: 80 }
        stack c { width: fill; height: 80 }
        stack d { width: fill; height: 80 }
    }";

/// A hidden child that keeps its room is scrolled past as if it showed, and one that doesn't isn't.
#[test]
fn a_scroll_goes_as_far_as_the_room_that_is_taken() {
    let mut ui = laid(
        "style scroll { }
        scroll list { width: 100; height: 100
            stack a { width: 10; height: 150 }
            stack b { width: 10; height: 50; keep_room: true }
            stack c { width: 10; height: 25 }
        }",
        1920.0,
    );
    assert_eq!(most(&ui, "list"), 125.0);
    show(&mut ui, "b", false);
    again(&mut ui, 1920.0);
    assert_eq!(most(&ui, "list"), 125.0);
    show(&mut ui, "c", false);
    again(&mut ui, 1920.0);
    assert_eq!(most(&ui, "list"), 100.0);
}

/// How far scroll `name` goes.
fn most(ui: &UiState, name: &str) -> f32 {
    let [_, most] = scrolled(&ui.tree.nodes[named(ui, name)]).expect("a scroll");
    most
}

fn scroll_to(ui: &mut UiState, name: &str, to: f32) {
    let list = named(ui, name);
    let Widget::Scroll { at, to: end, .. } = &mut ui.tree.nodes[list].widget else {
        panic!("a scroll");
    };
    (*at, *end) = (to, to);
}

/// A scroll moves its children and lays nothing out. It clips them to its padding, and goes as far
/// as they reach past it.
#[test]
fn a_scroll_s_children_keep_their_layout_as_it_scrolls() {
    let mut ui = laid(LIST, 1920.0);
    let room = Rect {
        at: Vec2::new(0.0, 10.0),
        size: Vec2::new(300.0, 230.0),
    };
    let (list, a, inner) = (named(&ui, "list"), named(&ui, "a"), named(&ui, "inner"));
    assert_eq!(rect(&ui, "a"), [0.0, 10.0, 300.0, 80.0]);
    assert_eq!(ui.tree.clips[a], Some(room));
    assert_eq!(ui.tree.clips[inner], Some(room));
    assert_eq!(ui.tree.clips[list], None);
    assert_eq!(most(&ui, "list"), 120.0, "350 units in 230");
    let base = ui.tree.base.clone();
    // Past its end, as on its way back there.
    for (to, up) in [(50.0, 50.0), (150.0, 150.0), (-40.0, 0.0), (f32::NAN, 0.0)] {
        scroll_to(&mut ui, "list", to);
        settle(&mut ui.tree, 1.0);
        assert_eq!(rect(&ui, "a")[1], 10.0 - up, "scrolled to {to}");
        assert_eq!(rect(&ui, "inner")[1], 45.0 - up);
        assert_eq!(ui.tree.clips[inner], Some(room), "it stays");
        assert_eq!(rect(&ui, "list"), [0.0, 0.0, 300.0, 250.0]);
        let bar = ui.tree.nodes[list].end as usize - 1;
        assert_eq!(ui.tree.base[..bar], base[..bar], "nothing laid out");
    }
}

/// One scroll in another: a node's clip is what both show of it.
#[test]
fn clips_in_clips_are_one_rectangle() {
    let mut ui = laid(
        "style scroll { }
        scroll outer { anchor: start start; width: 100; height: 100
            stack { width: 10; height: 60 }
            scroll inner { axis: across; width: 80; height: 80
                stack it { width: 200; height: 80 }
            }
        }",
        1920.0,
    );
    let clip = |ui: &UiState| sides_of(ui.tree.clips[named(ui, "it")].expect("a clip"));
    assert_eq!(clip(&ui), [0.0, 60.0, 80.0, 40.0]);
    scroll_to(&mut ui, "outer", 30.0);
    scroll_to(&mut ui, "inner", 50.0);
    settle(&mut ui.tree, 1.0);
    assert_eq!(clip(&ui), [0.0, 30.0, 80.0, 70.0]);
    assert_eq!(rect(&ui, "it"), [-50.0, 30.0, 200.0, 80.0]);
}

/// An offset moves a node and what's under it, its clip too, and no other node. Offsets and glides
/// add down the tree.
#[test]
fn an_offset_moves_where_a_node_draws_and_nothing_else() {
    let mut ui = laid(
        "style scroll { }
        row hand { gap: 20
            stack c0 { width: 200; height: 100 }
            stack c1 { width: 200; height: 100 }
            stack c2 { width: 200; height: 100 }
        }
        scroll shelf { anchor: start start; width: 300; height: 150
            stack s0 { width: 300; height: 100 }
            stack s1 { width: 300; height: 100 }
        }",
        1920.0,
    );
    let names = ["hand", "c0", "c1", "c2", "shelf", "s0", "s1"];
    let before = names.map(|name| rect(&ui, name));
    let base = ui.tree.base.clone();
    let offset = |ui: &mut UiState, name: &str, by: [f32; 2]| {
        let node = named(ui, name);
        ui.tree.shown[node].offset = by.into();
        ui.tree.target[node].offset = by.into();
        settle(&mut ui.tree, 1.0);
    };
    offset(&mut ui, "c1", [0.0, -40.0]);
    for (name, before) in names.into_iter().zip(before) {
        let up = if name == "c1" { 40.0 } else { 0.0 };
        assert_eq!(
            rect(&ui, name),
            [before[0], before[1] - up, before[2], before[3]]
        );
    }
    offset(&mut ui, "hand", [10.0, 100.0]);
    let hand = named(&ui, "hand");
    ui.tree.glide[hand] = Vec2::new(5.0, 0.0);
    settle(&mut ui.tree, 1.0);
    assert_eq!(
        rect(&ui, "c0")[..2],
        [before[1][0] + 15.0, before[1][1] + 100.0]
    );
    assert_eq!(
        rect(&ui, "c1")[..2],
        [before[2][0] + 15.0, before[2][1] + 60.0]
    );
    offset(&mut ui, "shelf", [500.0, 20.0]);
    let clip = ui.tree.clips[named(&ui, "s1")].expect("a clip");
    assert_eq!(sides_of(clip), [500.0, 20.0, 300.0, 150.0]);
    assert_eq!(ui.tree.base, base, "no layout");
}

/// A scale is about a node's own middle, and takes everything in it along. Scales multiply, and
/// offsets in a scaled node scale too.
#[test]
fn a_scale_is_about_the_middle_and_multiplies() {
    let mut ui = laid(
        "stack a { anchor: start start; width: 200; height: 100; align: start start
            stack b { width: 100; height: 50; stack c { width: 20; height: 10 } }
        }",
        1920.0,
    );
    let [a, b, c] = ["a", "b", "c"].map(|name| named(&ui, name));
    for (node, scale) in [(a, 2.0), (b, 0.5)] {
        ui.tree.shown[node].scale = scale;
        ui.tree.target[node].scale = scale;
    }
    ui.tree.shown[c].offset = Vec2::new(4.0, 0.0);
    ui.tree.target[c].offset = Vec2::new(4.0, 0.0);
    settle(&mut ui.tree, 1.0);
    assert_eq!(rect(&ui, "a"), [-100.0, -50.0, 400.0, 200.0]);
    // It was at the top left, 100 by 50, so twice as large it's 200 by 100, and half of that.
    assert_eq!(rect(&ui, "b"), [-50.0, -25.0, 100.0, 50.0]);
    assert_eq!(rect(&ui, "c"), [-6.0, -5.0, 20.0, 10.0]);
    assert_eq!([a, b, c].map(|node| ui.tree.scales[node]), [2.0, 1.0, 1.0]);
}

/// Opacities multiply down the tree.
#[test]
fn opacities_multiply_down_the_tree() {
    let ui = laid(
        "stack a { opacity: 0.5; stack b { opacity: 0.4; stack c } }",
        1920.0,
    );
    let opacity = ["a", "b", "c"].map(|name| ui.tree.opacities[named(&ui, name)]);
    assert_eq!(opacity, [0.5, 0.2, 0.2]);
}

/// The heights in pixels that views are tested at.
const HEIGHTS: [f32; 4] = [720.0, 1080.0, 1440.0, 2160.0];

/// At any height, the gaps between like rows are equal to within a pixel, panels that meet leave no
/// seam and don't overlap, and what has a size shows.
#[test]
fn edges_are_on_pixels() {
    let rows: String = (0..40)
        .map(|row| {
            format!(
                "row r{row} {{ width: 333.3; height: 23.7
                    stack a{row} {{ width: fill; height: fill }}
                    stack b{row} {{ width: fill 2; height: fill }}
                }}
                stack line{row} {{ width: fill; height: 0.4 }}
                "
            )
        })
        .collect();
    let text = format!("column list {{ anchor: start start; margin: 3.3; gap: 0.75; {rows} }}");
    for height in HEIGHTS {
        let pixel = height / 1080.0;
        let mut ui = laid(&text, 1920.0);
        settle(&mut ui.tree, pixel);
        let edges = |name: String| {
            let Rect { at, size } = ui.tree.rects[named(&ui, &name)];
            let edges = [at.x, at.y, at.x + size.x, at.y + size.y].map(|units| units * pixel);
            for edge in edges {
                let off = (edge - edge.round()).abs();
                assert!(off < 2e-3, "{name} at {height}: {edge}");
            }
            edges.map(f32::round)
        };
        let mut gaps = Vec::new();
        let mut talls = Vec::new();
        for row in 0..40 {
            let [a, b] = ["a", "b"].map(|name| edges(format!("{name}{row}")));
            assert_eq!(a[2], b[0], "row {row}'s halves meet at {height}");
            assert_eq!([a[1], a[3]], [b[1], b[3]]);
            let line = edges(format!("line{row}"));
            assert!(
                line[3] - line[1] >= 1.0,
                "row {row}'s line shows at {height}"
            );
            talls.push(a[3] - a[1]);
            if row < 39 {
                gaps.push(edges(format!("r{}", row + 1))[1] - a[3]);
            }
        }
        for likes in [gaps, talls] {
            let least = likes.iter().copied().fold(f32::INFINITY, f32::min);
            let most = likes.iter().copied().fold(0.0, f32::max);
            assert!(most - least <= 1.0, "{likes:?} at {height}");
        }
    }
}

/// Edges that meet at half a pixel round the same way, whatever sums they came of.
#[test]
fn edges_that_meet_round_together() {
    for height in HEIGHTS {
        let pixel = height / 1080.0;
        for half in 0..4000 {
            let edge = (half as f32 + 0.5) / pixel;
            let (low, high) = (edge * (1.0 - 1e-6), edge * (1.0 + 1e-6));
            let [low, high] = [low, high].map(|edge| snapped(Vec2::splat(edge), pixel).x);
            assert_eq!(low, high, "half {half} at {height}");
        }
    }
}

/// What's on its way isn't on pixels, nor is what's in it, so it moves smoothly. Once there, it is.
#[test]
fn what_moves_is_not_on_pixels() {
    let text = "style scroll { }
        stack a { anchor: start start; margin: 10.4
            stack inner { width: 30; height: 30 }
        }
        scroll list { anchor: end start; width: 50; height: 50
            stack row { width: 9; height: 90 }
        }";
    let mut ui = laid(text, 1920.0);
    let (a, list) = (named(&ui, "a"), named(&ui, "list"));
    assert_eq!(rect(&ui, "inner")[..2], [10.0, 10.0]);
    let moves: [fn(&mut UiState, usize); 3] = [
        |ui, a| ui.tree.glide[a] = Vec2::new(0.25, 0.0),
        |ui, a| ui.tree.shown[a].offset.x = 0.25,
        |ui, a| ui.tree.shown[a].scale = 1.001,
    ];
    for moving in moves {
        let mut ui = laid(text, 1920.0);
        moving(&mut ui, a);
        settle(&mut ui.tree, 1.0);
        for name in ["a", "inner"] {
            assert_ne!(rect(&ui, name)[0].fract(), 0.0, "{name}");
            assert!(!ui.tree.laid.still(named(&ui, name)));
        }
        assert!(ui.tree.laid.still(list), "nothing else moves");
    }
    let Widget::Scroll { at, to, .. } = &mut ui.tree.nodes[list].widget else {
        panic!("a scroll");
    };
    (*at, *to) = (10.3, 20.0);
    settle(&mut ui.tree, 1.0);
    assert!((rect(&ui, "row")[1] + 10.3).abs() < 1e-4);
    scroll_to(&mut ui, "list", 10.3);
    settle(&mut ui.tree, 1.0);
    assert_eq!(rect(&ui, "row")[1], -10.0);
}

/// A highlight's nodes are laid out in its rectangle, which takes no room, and again as motion
/// moves it, with no layout and nothing measured. It scrolls with what it's at.
#[test]
fn a_highlight_is_laid_out_where_motion_has_it() {
    let mut ui = grow(
        "style scroll { }
        component Mark() {
            stack { align: start center
                stack { width: 4; height: fill }
                text \"ab\" { anchor: end end; text.size: 20 }
            }
        }
        scroll list { anchor: start start; width: 300; height: 100; highlight: Mark
            stack a { width: fill; height: 60 }
            stack b { width: 200; height: 80 }
        }",
    );
    let (a, b) = (named(&ui, "a"), named(&ui, "b"));
    let top = ui.tree.highlights[0].node as usize;
    again(&mut ui, 1920.0);
    assert_eq!(
        sides_of(ui.tree.rects[a]),
        [0.0, 0.0, 300.0, 60.0],
        "no room"
    );
    ui.tree.highlights[0].rect = ui.tree.base[a];
    ui.tree.highlights[0].child = Some(a as u32);
    settle(&mut ui.tree, 1.0);
    let nodes = |ui: &UiState| [top, top + 1, top + 2].map(|node| sides_of(ui.tree.rects[node]));
    let at_a = [
        [0.0, 0.0, 300.0, 60.0],
        [0.0, 0.0, 4.0, 60.0],
        [280.0, 36.0, 20.0, 24.0],
    ];
    assert_eq!(nodes(&ui), at_a);
    again(&mut ui, 1920.0);
    assert_eq!(nodes(&ui), at_a, "layout has it there too");
    scroll_to(&mut ui, "list", 40.0);
    ui.tree.highlights[0].rect = ui.tree.base[b];
    ui.tree.highlights[0].child = Some(b as u32);
    settle(&mut ui.tree, 1.0);
    assert_eq!(
        nodes(&ui),
        [
            [0.0, 20.0, 200.0, 80.0],
            [0.0, 20.0, 4.0, 80.0],
            [180.0, 76.0, 20.0, 24.0],
        ]
    );
    // Between the two, it's on no pixel.
    ui.tree.highlights[0].rect.at.y -= 10.25;
    settle(&mut ui.tree, 1.0);
    assert_eq!(nodes(&ui)[0][1], 9.75);
}

/// A scrolled list that's hidden leaves as it was, its bar too, though layout passes it by.
#[test]
fn a_list_that_leaves_stays_scrolled() {
    let mut ui = laid(LIST, 1920.0);
    scroll_to(&mut ui, "list", 50.0);
    settle(&mut ui.tree, 1.0);
    let before = ui.tree.rects.clone();
    show(&mut ui, "list", false);
    for node in &mut ui.tree.nodes {
        node.life = Life::Leaving { t: 0.0 };
    }
    for _ in 0..2 {
        again(&mut ui, 1920.0);
        assert_eq!(ui.tree.rects, before);
    }
}

/// What a scaled node holds leaves from where it drew, keeping its parent's scale, size and
/// middle.
#[test]
fn a_subtree_leaves_a_scaled_node_by_its_middle() {
    let mut ui = laid(
        "stack a { anchor: start start; width: 200; height: 100; align: start start; scale: 2
            stack b { width: 100; height: 50 }
        }",
        1920.0,
    );
    let b = named(&ui, "b");
    let middle = ui.tree.rects[b].middle();
    let size = ui.tree.rects[b].size;
    assert_eq!(size, Vec2::new(200.0, 100.0));
    std::mem::swap(&mut ui.tree, &mut ui.spare);
    let departure = leave(&mut ui, b);
    settle_leaving(&mut ui.leaving, &[departure], 1.0);
    assert_eq!(ui.leaving.rects[0].size, Vec2::new(200.0, 100.0));
    assert_eq!(ui.leaving.rects[0].middle(), middle);
    assert_eq!(ui.leaving.scales[0], 2.0);
}

/// Copies the subtree of the old tree's `node` to the leaving tree, as a rebuild does. The old tree
/// is the spare one by then.
fn leave(ui: &mut UiState, node: usize) -> Leaving {
    let by = moved_above(&ui.spare, node);
    let scale = scale_above(&ui.spare, node);
    let (from, to) = (&ui.spare, &mut ui.leaving);
    let start = to.nodes.len();
    for at in node..from.nodes[node].end as usize {
        let mut copy = from.nodes[at].clone();
        let moved = |index: u32| index - node as u32 + start as u32;
        copy.parent = copy.parent.filter(|_| at > node).map(moved);
        copy.end = moved(copy.end);
        copy.life = Life::Leaving { t: 0.0 };
        to.nodes.push(copy);
        to.target.push(from.target[at]);
        to.shown.push(from.shown[at]);
        to.boxes.push(from.boxes[at]);
        let mut base = from.base[at];
        base.at += by;
        to.base.push(base);
        to.was.push(None);
        to.glide.push(from.glide[at]);
        to.rects.push(from.rects[at]);
        to.clips.push(from.clips[at]);
        to.scales.push(1.0);
        to.opacities.push(1.0);
        to.lines.push(None);
        to.line_soft.push(0..0);
        to.measured.push(from.measured[at]);
    }
    Leaving {
        first: start as u32,
        end: to.nodes.len() as u32,
        before: 0,
        opacity: 1.0,
        scale,
        done: false,
    }
}

/// A subtree that left a scrolled list, with offsets above it, settles where it drew, with the clip
/// it had. A list in it stays as far as it was scrolled, and its bar where it was.
///
/// The tree it left is the old one by then: the new one isn't laid out yet.
#[test]
fn a_subtree_that_left_goes_on_from_where_it_drew() {
    let mut ui = laid(
        "style scroll { }
        stack page { anchor: start start; offset: 7 5
            scroll list { width: 300; height: 250; gap: 10
                stack a { width: fill; height: 200 }
                stack b { width: fill; height: 200; offset: 3 0
                    scroll inner { width: 100; height: 100
                        stack { width: 50; height: 90 }
                        stack last { width: 50; height: 90 }
                    }
                }
            }
        }",
        1920.0,
    );
    scroll_to(&mut ui, "list", 60.0);
    scroll_to(&mut ui, "inner", 30.0);
    settle(&mut ui.tree, 1.0);
    let b = named(&ui, "b");
    assert_eq!(moved_above(&ui.tree, b), Vec2::new(7.0, 5.0 - 60.0));
    assert_eq!(moved_above(&ui.tree, named(&ui, "page")), Vec2::ZERO);
    let end = ui.tree.nodes[b].end as usize;
    let (drew, clips) = (
        ui.tree.rects[b..end].to_vec(),
        ui.tree.clips[b..end].to_vec(),
    );

    // The rebuild swapped the trees, and nothing has laid the new one out.
    std::mem::swap(&mut ui.tree, &mut ui.spare);
    leave(&mut ui, b);
    for _ in 0..3 {
        settle(&mut ui.leaving, 1.0);
        assert_eq!(ui.leaving.rects, drew);
        assert_eq!(ui.leaving.clips, clips);
    }
    assert_eq!(
        sides_of(ui.leaving.clips[0].expect("the list's")),
        [7.0, 5.0, 300.0, 250.0]
    );
    ui.leaving.shown[0].offset.y = 20.0;
    settle(&mut ui.leaving, 1.0);
    assert_eq!(ui.leaving.rects[1].at, drew[1].at + Vec2::new(0.0, 20.0));
    ui.leaving.laid = Laid::default();
    assert_eq!(moved_above(&ui.leaving, 1), Vec2::ZERO, "it hasn't settled");
}

/// `ui` as the player's text size `scale` has it.
fn at_text_size(ui: &mut UiState, scale: f32) {
    ui.ambient = Ambient {
        text_scale: scale,
        ..Ambient::default()
    };
    for node in &mut ui.tree.nodes {
        node.dirty |= Dirty::STYLE;
    }
    let compiled = ui.compiled.clone();
    ui.style_all(&Defaults(&compiled.template));
    ui.tree.shown.clone_from(&ui.tree.target);
}

/// Puts the longest real names on prompts' caps, a PlayStation pad's, in place of the test host's.
fn name_prompts(ui: &mut UiState) {
    for at in 0..ui.tree.nodes.len() {
        if let Role::Part(Part::Cap, _) = ui.tree.nodes[at].role {
            let name = match said(&ui.tree, at) {
                "key Confirm" => "Cross",
                "key Back" => "Circle",
                "key Next" => "R1",
                "key Previous" => "L1",
                "key Alt" => "Triangle",
                other => panic!("a control: {other}"),
            };
            crate::tree::put_text(ui, at as u32, name);
        }
    }
}

/// The title, the menu and the settings stay inside the view at every shape of display, at the
/// player's usual text size and the largest.
#[test]
fn the_examples_stay_inside_the_view() {
    let menu = include_str!("../../tests/files/menu.ui");
    let opened = menu.replace("stage: \"title\" ", "stage: \"menu\" ");
    assert_ne!(menu, opened);
    let settings = include_str!("../../tests/files/settings.ui");
    let long = settings.replace(
        "Presents at the display's refresh rate.",
        "Presents each frame as the display takes it, so no frame tears. It can add a frame of \
         delay, and holds the frame rate to the display's own. Turn it off to see every frame.",
    );
    assert_ne!(settings, long);
    for (file, text) in [
        ("title", menu),
        ("menu", &opened),
        ("settings", settings),
        ("long", &long),
    ] {
        for [x, y] in [[16.0, 9.0], [16.0, 10.0], [21.0, 9.0], [4.0, 3.0]] {
            for scale in [1.0, 1.4] {
                let wide = 1080.0 * x / y;
                let mut ui = grow(text);
                name_prompts(&mut ui);
                at_text_size(&mut ui, scale);
                again(&mut ui, wide);
                // As motion puts them, at the first row or tab.
                for at in 0..ui.tree.highlights.len() {
                    let of = ui.tree.highlights[at].of as usize;
                    let inside = of..ui.tree.nodes[of].end as usize;
                    let child = inside
                        .clone()
                        .find(|&node| ui.tree.nodes[node].kind.is_control());
                    let child = child.expect("a control to be at");
                    ui.tree.highlights[at].rect = ui.tree.base[child];
                }
                settle(&mut ui.tree, 1.0);
                for (at, node) in ui.tree.nodes.iter().enumerate() {
                    let Rect { at: start, .. } = ui.tree.rects[at];
                    let end = ui.tree.rects[at].end();
                    let inside =
                        start.min_element() >= -0.51 && end.x <= wide + 0.51 && end.y <= 1080.51;
                    assert!(
                        inside || !node.shows,
                        "{file} at {x}:{y}, text {scale}: {:?} {:?} is at {start} to {end}",
                        node.name,
                        node.kind
                    );
                }
            }
        }
    }
}

/// Nothing is measured again while its text, its face and its width stay, wherever it moves and
/// though a rebuild drops its broken lines. A change of one measures only that text.
#[test]
fn each_text_is_measured_once() {
    let text = "
        style stepper { }
        column list { width: 400; anchor: start start
            text plain \"plain\" { text.size: 20 }
            text wraps \"one two three four five six seven eight\" { wrap: true; text.size: 20 }
            text cut \"one two three four five six seven eight\" { lines: 1; text.size: 20 }
            stepper picks { options: [\"Low\", \"Medium\", \"High\"] }
        }";
    let mut ui = grow(text);
    assert!(again(&mut ui, 1920.0) > 0);
    assert_eq!(again(&mut ui, 1920.0), 0);
    assert_eq!(again(&mut ui, 1440.0), 0, "another view, the same widths");
    show(&mut ui, "plain", false);
    assert_eq!(again(&mut ui, 1440.0), 0, "they moved");
    show(&mut ui, "plain", true);
    assert_eq!(again(&mut ui, 1440.0), 0, "it kept its measure");

    let shown = |ui: &UiState| {
        ["wraps", "cut"].map(|name| broken_text(&ui.tree, named(ui, name)).to_owned())
    };
    let was = shown(&ui);
    ui.tree.lines.fill(None);
    ui.tree.wrapped.clear();
    let rects = ui.tree.rects.clone();
    again(&mut ui, 1440.0);
    assert_eq!((shown(&ui), &ui.tree.rects), (was, &rects));

    let plain = named(&ui, "plain");
    ui.tree.nodes[plain].text_version = 1_000;
    assert_eq!(again(&mut ui, 1440.0), 1);
    let resize: [fn(&mut Look, &mut crate::node::Box_); 4] = [
        |look, _| look.text_size = 22.0,
        |look, _| look.text.tracking = 0.1,
        |look, _| look.text.line = 1.5,
        |_, boxed| boxed.font = FontId(9),
    ];
    for change in resize {
        let Tree { shown, boxes, .. } = &mut ui.tree;
        change(&mut shown[plain], &mut boxes[plain]);
        ui.tree.target[plain] = ui.tree.shown[plain];
        assert_eq!(again(&mut ui, 1440.0), 1);
        assert_eq!(again(&mut ui, 1440.0), 0);
    }
    let list = named(&ui, "list");
    ui.tree.boxes[list].size[0] = Size::Fixed(300.0);
    let asked = again(&mut ui, 1440.0);
    // The cut text measures a start of its line a halving, 6 for its 39 bytes, and the rest would
    // add 4 more.
    assert!(asked > 0 && asked <= 12, "only the two that break: {asked}");
}

/// Laying a warmed tree out, settling it and scrolling it allocates nothing, though its broken
/// texts are written again each time.
#[test]
fn a_warmed_tree_allocates_nothing() {
    for text in [
        include_str!("../../tests/files/settings.ui"),
        include_str!("../../tests/files/shop.ui"),
        include_str!("../../tests/files/menu.ui"),
    ] {
        let mut ui = grow(text);
        let mut host = Host::default();
        let mut run = |ui: &mut UiState, wide: f32| {
            lay_out(&mut ui.tree, &mut host, Vec2::new(wide, 1080.0));
            settle(&mut ui.tree, 1.5);
        };
        for wide in [1920.0, 1440.0, 1920.0, 1440.0] {
            run(&mut ui, wide);
        }
        let (allocations, ()) = counted(|| {
            for wide in [1920.0, 1440.0, 1920.0] {
                run(&mut ui, wide);
            }
        });
        assert_eq!(allocations, 0);
    }
}

/// A host that measures nonsense.
struct Wild(f32);

impl Measure for Wild {
    fn measure(&mut self, _: &str, _: FontId, _: f32, _: f32, _: f32) -> Vec2 {
        Vec2::new(self.0, -self.0)
    }

    fn wrap(&mut self, text: &str, _: FontId, _: f32, _: f32, _: f32, into: &mut String) {
        into.push_str(&text.replace(' ', "\n\n"));
    }

    fn caret(&mut self, _: &str, _: FontId, _: f32, _: f32, _: usize) -> f32 {
        self.0
    }

    fn byte_at(&mut self, _: &str, _: FontId, _: f32, _: f32, _: f32) -> usize {
        usize::MAX
    }
}

/// No number, from a file, data, the host or the view, panics or gives a rectangle that isn't one.
#[test]
fn hostile_numbers_give_finite_rectangles() {
    let wild = [
        0.0,
        -1.0,
        1e-30,
        1e38,
        -1e38,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NAN,
    ];
    let files = [
        include_str!("../../tests/files/settings.ui"),
        include_str!("../../tests/files/shop.ui"),
        include_str!("../../tests/files/hud.ui"),
        "style field { }
        field name \"é and more\" { hint: \"a name\"; text cut \"é é é\" { lines: 2; wrap: true } }
        dropdown pick { options: [\"a\", \"b\"] }
        scroll s { axis: across; fade: 8
            row { width: fill 2; stack { width: 50% } }
            bar b { value: 1 }
        }",
    ];
    for text in files {
        for number in wild {
            let mut ui = grow(text);
            for (at, node) in ui.tree.nodes.iter_mut().enumerate() {
                let (look, boxed) = (&mut ui.tree.shown[at], &mut ui.tree.boxes[at]);
                match at % 9 {
                    0 => boxed.padding = [number; 4],
                    1 => boxed.margin = [number, 1.0, number, 2.0],
                    2 => boxed.size = [Size::Fixed(number), Size::Fill(number)],
                    3 => (boxed.min, boxed.max) = ([number; 2], [-number; 2]),
                    4 => boxed.size = [Size::Of(number), Size::Fit],
                    5 => (look.offset, look.scale) = (Vec2::new(number, 1.0), number),
                    6 => (look.text_size, look.text.tracking) = (number, number),
                    7 => (boxed.gap, look.opacity) = (number, number),
                    _ => ui.tree.glide[at] = Vec2::splat(number),
                }
                match &mut node.widget {
                    Widget::Share(share) => *share = number,
                    Widget::Scroll { at, to, fade, .. } => {
                        (*at, *to, *fade) = (number, 0.0, number)
                    }
                    Widget::Field {
                        caret,
                        from,
                        scroll,
                        ..
                    } => {
                        // Inside the first letter, and past the end.
                        (*caret, *from, *scroll) = (1, u32::MAX, number);
                    }
                    Widget::Image { natural, .. } => *natural = Vec2::new(number, 10.0),
                    _ => {}
                }
            }
            for highlight in &mut ui.tree.highlights {
                highlight.rect.size = Vec2::splat(number);
            }
            for view in [VIEW, Vec2::splat(number)] {
                lay_out(&mut ui.tree, &mut Host::default(), view);
                settle(&mut ui.tree, number);
                assert_finite(&ui);
                ui.tree.measured.fill(Measured::default());
                lay_out(&mut ui.tree, &mut Wild(number), view);
                settle(&mut ui.tree, 1.0);
                assert_finite(&ui);
            }
        }
    }
}

/// A row of the largest sizes, margins, gaps and padding comes out finite.
#[test]
fn the_largest_lengths_come_out_finite() {
    let large = "stack { width: 1000000; height: 1000000; margin: 1000000 }\n";
    let text = format!(
        "row {{ gap: 1000000; padding: 1000000; {} }}",
        large.repeat(1_000)
    );
    assert_finite(&laid(&text, 1920.0));
}

/// A tree of `count` stacks, each in the one before if `deep`, else all in the first.
fn many(count: usize, deep: bool) -> UiState {
    let mut ui = grow("stack a { padding: 1; stack b { width: fill; scale: 1.5; text \"a b\" } }");
    let (top, inner) = (ui.tree.nodes[0].clone(), ui.tree.nodes[1].clone());
    let tree = &mut ui.tree;
    tree.nodes.clear();
    for at in 0..count {
        let mut node = if at == 0 { top.clone() } else { inner.clone() };
        node.parent = at
            .checked_sub(1)
            .map(|last| if deep { last as u32 } else { 0 });
        node.end = match deep || at == 0 {
            true => count as u32,
            false => at as u32 + 1,
        };
        tree.nodes.push(node);
    }
    tree.by_name.clear();
    // Every one after the first as the second was.
    macro_rules! resize {
        ($($part:ident)*) => {$(
            let second = tree.$part[1].clone();
            tree.$part.truncate(1);
            tree.$part.resize(count, second);
        )*};
    }
    resize!(target shown boxes base was glide rects clips scales opacities lines line_soft measured);
    ui
}

/// Ten thousand nodes, one in another or side by side, lay out and settle: no stack overflows, and
/// no number does.
#[test]
fn deep_and_wide_trees_lay_out() {
    for deep in [true, false] {
        for lays in [Kind::Stack, Kind::Row, Kind::Column] {
            let mut ui = many(10_000, deep);
            for node in &mut ui.tree.nodes {
                node.kind = lays;
            }
            again(&mut ui, 1920.0);
            assert_finite(&ui);
        }
    }
    // Fills that are each held in turn: the case where sharing room again and again takes longest.
    let mut ui = many(10_000, false);
    ui.tree.nodes[0].kind = Kind::Row;
    ui.tree.boxes[0].size[0] = Size::Fixed(1e6);
    for at in 1..10_000 {
        ui.tree.boxes[at].min[0] = 1e6 / at as f32 / 10.0;
    }
    again(&mut ui, 1920.0);
    assert_finite(&ui);
    let taken: f32 = ui.tree.base[1..].iter().map(|rect| rect.size.x).sum();
    assert!((taken - (1e6 - 2.0)).abs() < 100.0, "{taken}");
    // Scrolls in scrolls, each with the one after it to show.
    let mut ui = many(10_000, true);
    for node in &mut ui.tree.nodes {
        node.kind = Kind::Scroll;
        node.widget = Widget::Scroll {
            axis: 1,
            at: 5.0,
            to: 5.0,
            most: 0.0,
            fade: 10.0,
        };
    }
    again(&mut ui, 1920.0);
    assert_finite(&ui);
}

/// Wrapped texts record soft-break byte offsets distinct from explicit `\n`, both with unbounded
/// lines and with `lines` truncation.
#[test]
fn soft_breaks_record_wrapped_spaces_apart_from_hard_newlines() {
    let mut ui = laid(
        "column { width: 65
             text open \"aa bb\\ncc dd\" { wrap: true; width: fill; text.size: 20 }
             text cut \"aa bb cc dd\" { wrap: true; lines: 2; width: fill; text.size: 20 }
         }",
        1920.0,
    );
    let open = named(&ui, "open");
    assert_eq!(broken_text(&ui.tree, open), "aa bb\ncc dd");
    assert_eq!(soft_breaks(&ui.tree, open), &[] as &[u32]);
    // Narrow to 40 units so `aa bb` soft-wraps between `aa` and `bb`, while `\n` stays a hard break.
    ui.tree.boxes[0].size[0] = Size::Fixed(40.0);
    again(&mut ui, 1920.0);
    assert_eq!(broken_text(&ui.tree, open), "aa\nbb\ncc\ndd");
    assert_eq!(soft_breaks(&ui.tree, open), &[2, 8]);
    let cut = named(&ui, "cut");
    assert_eq!(broken_text(&ui.tree, cut), "aa\nbb\u{2026}");
    assert_eq!(soft_breaks(&ui.tree, cut), &[2]);
}

/// Literal U+2028 line separators count toward `lines: N` truncation in `too_long` and `cut`,
/// record as soft breaks, and keep multi-byte source offsets aligned with subsequent hard `\n`.
#[test]
fn line_separator_counts_toward_lines_limit_and_soft_breaks() {
    let ui = laid(
        "column { width: 200
             text one \"a\u{2028}b\" { lines: 1; text.size: 20 }
             text two \"a\u{2028}b\u{2028}c\" { lines: 2; text.size: 20 }
             text mixed \"aa bb\u{2028}cc\\ndd ee\" { wrap: true; lines: 4; width: 40; text.size: 20 }
         }",
        1920.0,
    );
    let one = named(&ui, "one");
    assert_eq!(broken_text(&ui.tree, one), "a\u{2026}");
    assert_eq!(rect(&ui, "one")[3], 24.0);
    assert_eq!(soft_breaks(&ui.tree, one), &[] as &[u32]);

    let two = named(&ui, "two");
    assert_eq!(broken_text(&ui.tree, two), "a\nb\u{2026}");
    assert_eq!(rect(&ui, "two")[3], 48.0);
    assert_eq!(soft_breaks(&ui.tree, two), &[1]);

    // Soft space wrap at byte 2 and literal `\u{2028}` at byte 5 are soft breaks; the hard `\n`
    // after `cc` (at byte 8 in the output) stays a hard break.
    let mixed = named(&ui, "mixed");
    assert_eq!(broken_text(&ui.tree, mixed), "aa\nbb\ncc\ndd\u{2026}");
    assert_eq!(soft_breaks(&ui.tree, mixed), &[2, 5]);
}
