//! What a template holds and gives: names, identities, texts and tests.

use std::collections::HashSet;

use gg_core::math::{Vec2, Vec4};

use super::{Does, Step, Values, test, write_data};
use crate::allocations::counted;
use crate::ast::{Format, Op};
use crate::host::{Data, Key};
use crate::node::{Follows, Role, Size, Widget, hash};
use crate::testing::{Defaults, grow, library};
use crate::ui::UiState;
use crate::value::Prop;

fn names(ui: &UiState) -> Vec<&str> {
    ui.tree
        .nodes
        .iter()
        .filter_map(|node| node.name.as_deref())
        .collect()
}

/// The texts of the nodes that files write, in order.
fn texts(ui: &UiState) -> Vec<&str> {
    let written = ui
        .tree
        .nodes
        .iter()
        .filter(|node| node.role == Role::Written);
    let texts = written.map(|node| &ui.tree.text[node.text.start as usize..node.text.end as usize]);
    texts.filter(|text| !text.is_empty()).collect()
}

/// Every example's tree holds together: pre-order, parallel, each identity and name its own.
#[test]
fn examples_grow_whole_trees() {
    for text in [
        include_str!("../../tests/files/menu.ui"),
        include_str!("../../tests/files/settings.ui"),
        include_str!("../../tests/files/hud.ui"),
        include_str!("../../tests/files/shop.ui"),
    ] {
        let ui = grow(text);
        let tree = &ui.tree;
        let count = tree.nodes.len();
        assert!(count > 10);
        assert_eq!(
            (tree.target.len(), tree.boxes.len(), tree.rects.len()),
            (count, count, count)
        );
        assert_eq!(tree.by_ident.len(), count, "an identity each");
        for (at, node) in tree.nodes.iter().enumerate() {
            let end = node
                .parent
                .map_or(count, |parent| tree.nodes[parent as usize].end as usize);
            assert!(
                at < node.end as usize && node.end as usize <= end,
                "{node:?}"
            );
            assert!(
                node.parent.is_none_or(|parent| (parent as usize) < at),
                "{node:?}"
            );
            if let Some(name) = &node.name {
                assert_eq!(tree.by_name.get(&hash(name)), Some(&(at as u32)));
            }
        }
        assert_eq!(tree.by_name.len(), names(&ui).len(), "a name each");
    }
}

#[test]
fn an_instance_s_name_reaches_its_nodes() {
    let ui = grow(
        "component Item(label) { button \"{label}\" }
         component Counter(value) {
             row { button minus \"-\"; text \"{value}\"; Item plus { label: \"+\" } }
         }
         component Either(a) { if a { button x } else { toggle y } }
         data { list: [ { key: 7 }, { key: 8 } ] }
         Item play { label: \"PLAY\" }
         Counter gold { value: 3 }
         Counter { value: 4 }
         Either this { a: false }
         for one in list { Counter count { value: {one.key} } }",
    );
    let wanted = [
        "play",
        "gold",
        "gold.minus",
        "gold.plus",
        "minus",
        "plus",
        "this",
        "count:7",
        "count.minus:7",
        "count.plus:7",
        "count:8",
        "count.minus:8",
        "count.plus:8",
    ];
    assert_eq!(names(&ui), wanted);
    assert_eq!(texts(&ui), ["3", "4", "7", "8"]);
}

/// Arguments, defaults, an item's fields, and children that read names where they're written.
#[test]
fn components_read_what_they_are_given() {
    let ui = grow(
        "data { who: \"Ann\"; rows: [ { key: a, label: \"A\", n: 1 }, { key: b, label: \"B\" } ] }
         component Row(label, n = 9, tail = \".\") { text \"{label}{n}{tail}\"; slot }
         component Outer(label) { Row { label: \"<{label}>\"; slot } }
         Row { label: {who}; tail: \"!\" }
         for row in rows { Row { ..row; tail: \"{row.key:upper}\" } }
         Outer { label: {who}
             text \"in {who}\"
         }",
    );
    assert_eq!(texts(&ui), ["Ann9!", "A1A", "B1B", "<Ann>9.", "in Ann"]);
}

#[test]
fn branches_make_one_side_or_the_other() {
    let grown = |shape: &str| {
        let ui = grow(&format!(
            "data {{ shape: {shape} }}
             if shape == \"a\" {{ text \"1\" }} else if shape != \"b\" {{ text \"2\" }}
             else {{ text \"3\"; text \"4\" }}
             text \"5\""
        ));
        texts(&ui).concat()
    };
    assert_eq!(
        (&*grown("a"), &*grown("b"), &*grown("c")),
        ("15", "345", "25")
    );
}

/// The marks of the nodes of `text`, by what each says.
fn marks(text: &str) -> Vec<(String, u64)> {
    let ui = grow(text);
    let nodes = ui
        .tree
        .nodes
        .iter()
        .filter(|node| node.role == Role::Written);
    let said = |node: &crate::node::Node| {
        ui.tree.text[node.text.start as usize..node.text.end as usize].to_owned()
    };
    nodes
        .map(|node| (said(node), node.ident))
        .filter(|(said, _)| !said.is_empty())
        .collect()
}

/// Lines added above, below and between leave every other node's identity, but an unnamed one's
/// after a new sibling of its kind.
#[test]
fn identity_outlives_edits() {
    let file = |above: &str, between: &str| {
        format!(
            "data {{ on: true; list: [ {{ key: 1 }}, {{ key: 2 }} ] }}
             component Pair(n) {{ text \"p{{n}}\"; text \"q{{n}}\" }}
             column {{
                 {above}
                 text a \"a\"
                 {between}
                 text \"b\"
                 Pair {{ n: 1 }}
                 if on {{ text \"c\" }}
                 for one in list {{ text \"d{{one.key}}\" }}
             }}"
        )
    };
    let was = marks(&file("", ""));
    assert_eq!(was.len(), 7);
    let each: HashSet<u64> = was.iter().map(|(_, mark)| *mark).collect();
    assert_eq!(each.len(), 7);
    let kept = |edited: &str| -> Vec<String> {
        let is = marks(edited);
        let kept = was.iter().filter(|one| is.contains(one));
        kept.map(|(said, _)| said.clone()).collect()
    };
    let all = ["a", "b", "p1", "q1", "c", "d1", "d2"];
    assert_eq!(kept(&file("row { gap: 8 }", "spacer 8")), all);
    assert_eq!(kept(&file("text other \"x\"", "")), all);
    // A new unnamed text takes the first place of its kind.
    assert_eq!(kept(&file("text \"x\"", "")), ["a", "p1", "q1"]);
}

#[test]
fn strings_write_values_in_a_format() {
    let shown = |data: Data<'_>, format| {
        let mut text = String::new();
        write_data(data, format, &mut text);
        text
    };
    let number = |number: f64, format| shown(Data::Number(number), format);
    for (given, wanted) in [
        (3.0, "3"),
        (-0.0, "0"),
        (0.5, "0.5"),
        (1.0 / 3.0, "0.333"),
        (f64::from(1.1_f32), "1.1"),
        (1200.0, "1200"),
        (-0.0001, "0"),
        (-2.5, "-2.5"),
    ] {
        assert_eq!(number(given, Format::Plain), wanted);
    }
    assert_eq!(number(0.5, Format::Percent), "50%");
    assert_eq!(number(0.125, Format::Percent), "13%");
    assert_eq!(number(-0.001, Format::Percent), "0%");
    assert_eq!(number(2.0, Format::Decimals(1)), "2.0");
    assert_eq!(number(125.9, Format::Time), "02:05");
    assert_eq!(number(3725.0, Format::Time), "1:02:05");
    assert_eq!(number(-5.0, Format::Time), "00:00");
    assert_eq!(
        number(f64::INFINITY, Format::Time).len(),
        "277777:46:40".len()
    );
    // A letter may become several.
    assert_eq!(shown(Data::Text("Straße"), Format::Upper), "STRASSE");
    assert_eq!(shown(Data::Text("ÀB"), Format::Lower), "àb");
    assert_eq!(shown(Data::Flag(true), Format::Plain), "true");
}

#[test]
fn tests_compare_numbers_text_and_flags() {
    let number = Data::Number;
    // As code gives it from an `f32`, and as a file writes it.
    let (given, written) = (number(f64::from(0.1_f32)), number(0.1));
    assert!(test(Op::Is, given, written) && !test(Op::Less, written, given));
    assert!(test(Op::MoreOrIs, given, written) && test(Op::LessOrIs, given, written));
    // Whole numbers past an `f32`'s are told apart.
    assert!(test(Op::IsNot, number(16_777_217.0), number(16_777_216.0)));
    assert!(test(Op::Less, number(1.0), number(2.0)) && !test(Op::More, number(1.0), number(2.0)));
    assert!(test(Op::Is, Data::Text("a"), Data::Asset("a")));
    assert!(test(Op::IsNot, Data::Text("1"), number(1.0)));
    assert!(test(Op::Is, Data::Flag(true), Data::Flag(true)));
    assert!(!test(Op::Less, number(f64::NAN), number(1.0)));
}

/// Data that a test sets: `n`, `c` and `s`, in that order.
struct Given(f64, Vec4);

impl Values for Given {
    fn slot(&self, slot: u16) -> Data<'_> {
        match slot {
            0 => Data::Number(self.0),
            1 => Data::Color(self.1),
            _ => Data::Text("text"),
        }
    }

    fn field(&self, _list: u16, _item: u32, _field: u16) -> Data<'_> {
        unreachable!("no list")
    }

    fn key(&self, _list: u16, _item: u32) -> Key<'_> {
        unreachable!("no list")
    }

    fn count(&self, _list: u16) -> u32 {
        unreachable!("no list")
    }
}

/// Properties take numbers and colors from data, held to their range, and allocate nothing.
#[test]
fn data_fills_parts_of_properties() {
    let library = library(
        "data { n: 0; c: #fff; s: \"\" }
         stack {
             offset: {n} 4
             padding: {n} 2
             width: {n}
             opacity: {n}
             fill: across {c}@0.5 #000
             border: 2 {c}
         }
         text \"{s} {n:.1} {s:upper}\"",
    );
    let file = library.file("test.ui").expect("just loaded");
    let template = &library.compiled(file).template;
    let nodes: Vec<_> = (template.steps.iter())
        .filter_map(|step| match step {
            Step::Node(node) => Some(node),
            _ => None,
        })
        .collect();
    let (mut sets, mut text) = (Vec::with_capacity(8), String::with_capacity(64));
    let red = Vec4::new(1.0, 0.0, 0.0, 0.8);
    let mut own = |given: Given| {
        let (allocations, ()) = counted(|| {
            template.own(nodes[0], false, &given, None, &mut sets);
            text.clear();
            template.write(nodes[1].text.expect("a string"), &given, None, &mut text);
        });
        assert_eq!(allocations, 0);
        let styled = grow("stack it");
        let ambient = crate::Ambient::default();
        let styling = crate::style::Styling {
            sheet: &styled.compiled.sheet,
            handles: &styled.handles,
            ambient: &ambient,
        };
        let plain = crate::style::StyleId::PLAIN;
        let states = crate::node::States::NONE;
        (
            styling.resolve(nodes[0].kind, plain, &sets, states),
            text.clone(),
        )
    };
    let ((look, boxed), text) = own(Given(-8.0, red));
    assert_eq!((look.offset, look.opacity), (Vec2::new(-8.0, 4.0), 0.0));
    assert_eq!(
        (boxed.padding, boxed.size[0]),
        ([0.0, 2.0, 0.0, 2.0], Size::Fixed(0.0))
    );
    assert_eq!(
        (look.fill[0], look.fill[2]),
        (red.with_w(0.4), red.with_w(0.4))
    );
    assert_eq!(
        (look.fill[1].w, look.border, look.border_color),
        (1.0, 2.0, red)
    );
    assert_eq!(text, "text -8.0 TEXT");
    // What isn't a number leaves the property as the file has it.
    let ((look, _), _) = own(Given(f64::NAN, red));
    assert_eq!(look.offset, Vec2::new(0.0, 4.0));
    assert_eq!(template.own_reads(nodes[0]).count(), 6);
    assert!(nodes[0].bound.len() == 6 && Prop::ALL.len() == 34);
}

/// What a container's own properties say, for input and motion.
#[test]
fn containers_have_groups_highlights_and_staggers() {
    let ui = grow(
        "data { list: [ { key: a }, { key: b } ]; on: true }
         component Mark() { stack { stack } }
         component Menu(entries) {
             column menu { focus: group wrap first entry:b; highlight: Mark follows selected
                 stagger: $motion.stagger
                 for entry in entries { button entry }
             }
         }
         Menu main { entries: {list} }
         focus: main.entry:a
         toggle free { on: true }
         toggle bound { on: {on} }",
    );
    let template = &ui.compiled.template;
    let menu = template.node(ui.tree.nodes[ui.find("main").expect("a menu") as usize].from);
    let group = menu.group.as_ref().expect("a group");
    assert_eq!((group.wrap, group.trap), (true, false));
    assert_eq!(group.first.as_deref(), Some("main.entry:b"));
    assert_eq!(
        (menu.stagger, menu.component.as_deref()),
        (0.035, Some("Menu"))
    );
    assert_eq!(template.focus.as_deref(), Some("main.entry:a"));
    let highlight = ui.tree.highlights[0];
    assert_eq!(
        (highlight.of, highlight.node, highlight.follows),
        (0, 1, Follows::Selected)
    );
    assert_eq!(ui.tree.nodes[1].role, Role::Highlight(0));
    // A widget shows the data only if its value reads some.
    let reads = |name: &str| {
        let node = &ui.tree.nodes[ui.find(name).expect("a toggle") as usize];
        match template.node(node.from).does {
            Does::Toggle { on: Some(on) } => template.reads(on),
            _ => panic!("a toggle"),
        }
    };
    assert!(!reads("free") && reads("bound"));
}

/// A spacer's room is along its parent: a row's across, a column's and a scroll's down.
#[test]
fn a_spacer_is_room_along_its_parent() {
    let size = |text: &str| {
        let ui = grow(text);
        let at = ui
            .tree
            .nodes
            .iter()
            .position(|node| node.kind == crate::Kind::Spacer);
        ui.tree.boxes[at.expect("a spacer")].size
    };
    assert_eq!(size("row { spacer }"), [Size::Fill(1.0), Size::Fit]);
    assert_eq!(size("column { spacer 24 }"), [Size::Fit, Size::Fixed(24.0)]);
    assert_eq!(
        size("scroll { axis: across; spacer $space.m }"),
        [Size::Fixed(20.0), Size::Fit]
    );
    assert_eq!(
        size("component A() { spacer 2em }\nbutton b { A }")[0],
        Size::Fixed(56.0)
    );
}

/// What widgets hold at first, and their options from strings and from a list.
#[test]
fn widgets_hold_what_their_file_gives() {
    let ui = grow(
        "data { on: true; v: 0.5; at: 1
                levels: [ { key: lo, label: \"Low\" }, { key: hi, label: \"High\" } ] }
         toggle t { on: {on} }
         slider s { value: {v}; min: 0; max: 2; step: 0.5; adjust: code }
         stepper a { options: [\"One\", \"Two {at}\"]; choice: {at} }
         dropdown d { options: {levels}; choice: 1 }
         stepper c { text: \"as code says\" }
         field f \"typed\" { hint: \"A name\"; most: 12 }
         bar b { value: 0.75 }
         image i { source: image \"a.png\"; fit: cover }",
    );
    let widget = |name: &str| &ui.tree.nodes[ui.find(name).expect("a widget") as usize].widget;
    assert_eq!(widget("t"), &Widget::Toggle { on: true });
    let slider = Widget::Slider {
        min: 0.0,
        max: 2.0,
        step: 0.5,
        value: 0.5,
        by_code: true,
    };
    assert_eq!(widget("s"), &slider);
    assert_eq!(widget("b"), &Widget::Bar { value: 0.75 });
    let said: Vec<&str> = (ui.tree.nodes.iter())
        .filter(|node| matches!(node.role, Role::Part(..)) && !node.text.is_empty())
        .map(|node| &ui.tree.text[node.text.start as usize..node.text.end as usize])
        .collect();
    let wanted = [
        "‹",
        "Two 1",
        "›",
        "High",
        "↓",
        "‹",
        "as code says",
        "›",
        "A name",
        "typed",
    ];
    assert_eq!(said, wanted);
    let value = |name| ui.value_of(ui.find(name).expect("a widget"));
    assert_eq!(value("f"), Some(crate::UiValue::Text("typed".to_owned())));
    assert_eq!(value("d"), Some(crate::UiValue::Choice(1)));
    assert_eq!(value("i"), None);
    assert!(Defaults(&ui.compiled.template).slot(0) == Data::Flag(true));
}
