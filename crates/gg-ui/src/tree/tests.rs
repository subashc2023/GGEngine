//! The tree as the data, the file and the player change it, without motion, input or layout.

mod chance;

use gg_core::math::{Vec2, Vec4};

use super::*;
use crate::allocations::counted;
use crate::codes;
use crate::diag::Diagnostic;
use crate::host::{Ambient, Data, PadLook, Rect};
use crate::library::{FileId, Library};
use crate::node::{Leaving, Life};
use crate::style::Event;
use crate::testing::{Host, NoFiles, frame, grow, library};
use crate::ui::{Held, Open, UiInstance};

/// A UI, and the steps of a frame that this module is.
struct Bench {
    library: Library,
    file: FileId,
    host: Host,
    ambient: Ambient,
    ui: UiInstance,
}

impl Bench {
    /// The UI of `text` after its first frame.
    fn new(text: &str) -> Self {
        let library = library(text);
        let file = library.file("test.ui").expect("just loaded");
        let mut bench = Self {
            ui: UiInstance::new(&library, file, "test"),
            library,
            file,
            host: Host::default(),
            ambient: Ambient::default(),
        };
        bench.step();
        bench
    }

    /// Loads `text` in place of the file, as a save does.
    fn load(&mut self, text: &str) {
        if let Err(found) = self.library.load("test.ui", text, &mut NoFiles) {
            let found: Vec<String> = found.iter().map(ToString::to_string).collect();
            panic!("{}\n{text}", found.join("\n"));
        }
    }

    fn reload(&mut self, text: &str) {
        self.load(text);
        self.step();
    }

    /// A frame: the tree follows, and what moves is where it's going at once.
    fn step(&mut self) {
        self.follow();
        self.land();
    }

    fn follow(&mut self) {
        follow(&mut self.ui.0, &self.library, &mut self.host, self.ambient);
    }

    /// Ends every motion in the tree. What leaves it goes on leaving.
    fn land(&mut self) {
        let tree = &mut self.ui.0.tree;
        tree.shown.clone_from(&tree.target);
        for node in &mut tree.nodes {
            node.life = if node.shows { Life::Alive } else { Life::Gone };
        }
        self.ui.0.dirty = Dirty::NONE;
        self.ui.0.pulses.clear();
    }

    fn at(&self, name: &str) -> u32 {
        self.ui.0.find(name).expect("a node of the name")
    }

    fn node(&self, name: &str) -> &Node {
        &self.ui.0.tree.nodes[self.at(name) as usize]
    }

    /// Whether node `name` is in the tree.
    fn has(&self, name: &str) -> bool {
        self.ui.0.find(name).is_ok()
    }

    /// What's said in the tree, in order, without what says nothing.
    fn says(&self) -> Vec<&str> {
        let tree = &self.ui.0.tree;
        let texts = tree.nodes.iter().map(|node| text_of(tree, node));
        texts.filter(|text| !text.is_empty()).collect()
    }

    /// What's said in node `name`, itself included.
    fn says_in(&self, name: &str) -> Vec<&str> {
        let (tree, at) = (&self.ui.0.tree, self.at(name) as usize);
        let nodes = &tree.nodes[at..tree.nodes[at].end as usize];
        let texts = nodes.iter().map(|node| text_of(tree, node));
        texts.filter(|text| !text.is_empty()).collect()
    }

    /// The player gives widget `name` the value `to`.
    fn play(&mut self, name: &str, to: f32) {
        let at = self.at(name);
        match &mut self.ui.0.tree.nodes[at as usize].widget {
            Widget::Slider { value, .. } => *value = to,
            Widget::Toggle { on } => *on = to > 0.0,
            Widget::Choice { choice, .. } => *choice = to as u32,
            other => panic!("`{name}` holds {other:?}"),
        }
        touched(&mut self.ui.0, at);
    }

    /// What widget `name` shows.
    fn value(&self, name: &str) -> f32 {
        match self.node(name).widget {
            Widget::Slider { value, .. } | Widget::Bar { value } => value,
            Widget::Toggle { on } => f32::from(u8::from(on)),
            Widget::Choice { choice, .. } => choice as f32,
            ref other => panic!("`{name}` holds {other:?}"),
        }
    }

    fn hold(&mut self, name: Option<&str>) {
        self.ui.0.held = name.map(|name| Held {
            node: self.at(name),
            by: HeldBy::Pointer,
        });
    }

    /// Gives node `name` a glide of `by`, as a mark that goes where its state goes.
    fn mark(&mut self, name: &str, by: f32) {
        let at = self.at(name) as usize;
        self.ui.0.tree.glide[at] = Vec2::splat(by);
    }

    fn marked(&self, name: &str) -> f32 {
        self.ui.0.tree.glide[self.at(name) as usize].x
    }

    fn warnings(&mut self) -> Vec<Diagnostic> {
        self.ui.warnings().collect()
    }

    /// What each departure's nodes say, and the name of the node it draws before.
    fn departures(&self) -> Vec<(String, Option<&str>)> {
        let ui = &self.ui.0;
        let departures = ui.departures.iter().map(|departure| {
            let nodes = &ui.leaving.nodes[departure.first as usize..departure.end as usize];
            let texts = nodes.iter().map(|node| text_of(&ui.leaving, node));
            let before = ui.tree.nodes.get(departure.before as usize);
            (
                texts.collect(),
                before.and_then(|node| node.name.as_deref()),
            )
        });
        departures.collect()
    }
}

/// Steps 1, 2 and 4, as `UiInstance::update` takes them.
fn follow(ui: &mut UiState, library: &Library, host: &mut Host, ambient: Ambient) {
    frame(library, host, |frame| {
        frame.ambient = ambient;
        if ui.stale || ui.revision != frame.library.revision() || ui.model.stale() {
            build(ui, frame);
        }
        rebind(ui, frame);
        if ui.stale {
            build(ui, frame);
        }
        ui.ambient = ambient;
        let model = mem::take(&mut ui.model);
        ui.style_all(&model);
        ui.model = model;
        recase(ui);
    });
}

/// What `UiState::rebuild` does of this module's.
fn build(ui: &mut UiState, frame: &mut Frame<'_>) {
    rebuild(ui, frame);
    check(ui);
    ui.revision = frame.library.revision();
    ui.stale = false;
    ui.dirty = Dirty::ALL;
}

fn text_of<'a>(tree: &'a Tree, node: &Node) -> &'a str {
    &tree.text[node.text.start as usize..node.text.end as usize]
}

/// Holds `ui` to all that's always so of a tree, right after a rebuild too.
fn check(ui: &UiState) {
    let UiState {
        tree,
        leaving,
        departures,
        ..
    } = ui;
    let count = tree.nodes.len();
    check_nodes(tree);
    assert_eq!(tree.by_ident.len(), count, "no two nodes are one");
    for (at, node) in tree.nodes.iter().enumerate() {
        assert_eq!(tree.by_ident.get(&node.ident), Some(&(at as u32)));
        if let Some(name) = &node.name {
            assert_eq!(ui.find(name).ok(), Some(at as u32), "{name}");
        }
        let above = match node.role {
            Role::Part(Part::Options, _) => node.control,
            _ => node.parent,
        };
        let above = above.map_or(ui.tree.binds.shown, |at| tree.nodes[at as usize].shows);
        assert_eq!(node.shows, node.visible && above);
        if let Role::Highlight(which) = node.role {
            assert_eq!(tree.highlights[which as usize].node as usize, at);
        }
        if node.kind == Kind::Text {
            assert_ne!(node.text_version, 0);
        }
    }
    let live: usize = (tree.nodes.iter().map(|node| &node.text))
        .chain(&tree.options)
        .map(|range| range.len())
        .sum();
    assert_eq!(live + tree.binds.dead, tree.text.len());
    let indices = [ui.focus, ui.hover, ui.open.map(|open| open.node)];
    for at in indices.into_iter().flatten() {
        assert!(tree.nodes[at as usize].kind.is_control());
    }
    if let Some(held) = ui.held {
        let kind = tree.nodes[held.node as usize].kind;
        assert!(kind.is_control() || kind == Kind::Scroll, "by its bar");
    }
    let touched = &tree.binds.touched;
    assert!(touched.is_sorted_by(|a, b| a.node < b.node));
    assert!(touched.iter().all(|one| (one.node as usize) < count));
    assert!(ui.pulses.iter().all(|(at, _)| (*at as usize) < count));
    if !ui.came.is_empty() && ui.came.len() == count && ui.spare.nodes.len() >= ui.came.len() {
        for (at, was) in ui.came.iter().enumerate() {
            if let Some(was) = was {
                assert!((*was as usize) < ui.spare.nodes.len(), "{at}");
            }
        }
    }

    check_nodes(leaving);
    assert_eq!(ui.going.len(), leaving.nodes.len());
    assert_eq!(leaving.binds.homes.len(), departures.len());
    assert!(departures.is_sorted_by_key(|departure| departure.before));
    let mut nodes = vec![false; leaving.nodes.len()];
    for departure in departures {
        assert!(departure.before as usize <= count);
        let top = &leaving.nodes[departure.first as usize];
        assert_eq!((top.parent, top.end), (None, departure.end));
        for at in departure.first..departure.end {
            assert!(!mem::replace(&mut nodes[at as usize], true));
        }
    }
    assert!(nodes.iter().all(|known| *known), "each node is leaving");
    let live: usize = leaving.nodes.iter().map(|node| node.text.len()).sum();
    assert_eq!(live, leaving.text.len());
}

/// Holds `tree`'s nodes to pre-order, and every index and range of theirs to what's there.
fn check_nodes(tree: &Tree) {
    let count = tree.nodes.len();
    let lengths = [
        tree.target.len(),
        tree.shown.len(),
        tree.boxes.len(),
        tree.base.len(),
        tree.was.len(),
        tree.glide.len(),
        tree.rects.len(),
        tree.clips.len(),
        tree.scales.len(),
        tree.opacities.len(),
        tree.lines.len(),
        tree.line_soft.len(),
        tree.measured.len(),
    ];
    assert!(lengths.iter().all(|length| *length == count), "{lengths:?}");
    let mut open: Vec<usize> = Vec::new();
    for (at, node) in tree.nodes.iter().enumerate() {
        while open
            .last()
            .is_some_and(|last| tree.nodes[*last].end as usize == at)
        {
            open.pop();
        }
        assert_eq!(
            node.parent.map(|parent| parent as usize),
            open.last().copied()
        );
        let end = open
            .last()
            .map_or(count, |last| tree.nodes[*last].end as usize);
        assert!(at < node.end as usize && node.end as usize <= end);
        open.push(at);
        // A character's start, or this panics.
        let _ = text_of(tree, node);
        if let Some(control) = node.control {
            assert!(tree.nodes[control as usize].kind.is_control());
        }
        if let Widget::Choice { options, .. } = &node.widget {
            for option in &tree.options[options.start as usize..options.end as usize] {
                let _ = &tree.text[option.start as usize..option.end as usize];
            }
        }
        if let Some(lines) = &tree.lines[at] {
            let _ = &tree.wrapped[lines.start as usize..lines.end as usize];
        }
    }
    for highlight in &tree.highlights {
        assert!((highlight.node as usize) < count && (highlight.of as usize) < count);
        assert!(highlight.child.is_none_or(|child| (child as usize) < count));
    }
}

/// What a node is besides its place: for telling whether two trees are the same.
fn facts(tree: &Tree, at: usize) -> String {
    let node = &tree.nodes[at];
    let widget = match &node.widget {
        // Widgets share their options in one tree and not in the other.
        Widget::Choice { options, choice } => {
            let options = &tree.options[options.start as usize..options.end as usize];
            let options = options.iter();
            let options: Vec<&str> = options
                .map(|range| &tree.text[range.start as usize..range.end as usize])
                .collect();
            format!("{choice} of {options:?}")
        }
        widget => format!("{widget:?}"),
    };
    let Node {
        ident,
        kind,
        role,
        name,
        parent,
        end,
        control,
        from,
        item,
        style,
        states,
        visible,
        keeps_room,
        shows,
        ..
    } = node;
    // It's the control's own to say.
    let disabled = node.disabled && kind.is_control();
    format!(
        "{at}: {ident:x} {kind:?} {role:?} {name:?} in {parent:?} to {end} of {control:?}, {from:?} \
         {item:?} {style:?}, {states:?} {visible} {keeps_room} {shows} {disabled}, {widget}, {:?}",
        text_of(tree, node)
    )
}

/// The first build makes the tree that [`grow`] does, which was written apart from it.
#[test]
fn a_first_build_is_what_the_file_says() {
    let files = [
        include_str!("../../tests/files/menu.ui"),
        include_str!("../../tests/files/settings.ui"),
        include_str!("../../tests/files/hud.ui"),
        include_str!("../../tests/files/shop.ui"),
        r#"data { low: true; names: [ { key: 1, label: "a" }, { key: 2, label: "b" } ] }
        style loud { text.case: upper; on { text.case: lower } }
        column { focus: group; highlight: MenuHighlight
            stepper quality "Quality" { options: ["Low", "High"]; choice: 1; parts: first
                flag low: {low}; style: loud }
            dropdown one { options: {names} }
            dropdown two { options: {names}; choice: 1; style: loud }
            field name "you" { hint: "Your name" }
            toggle big "Big" { on: {low}; style: loud; text "inside" { style: loud } }
            slider much { min: 2; max: 8; step: 1; value: 3; show: {!low} }
            bar much2 { value: 0.5; show: {!low}; keep_room: true }
            scroll list { at: 20; fade: 4; axis: across }
        }"#,
    ];
    for file in files {
        let bench = Bench::new(file);
        let (built, grown) = (&bench.ui.0.tree, &grow(file).tree);
        assert!(!built.nodes.is_empty());
        assert_eq!(built.nodes.len(), grown.nodes.len());
        for at in 0..built.nodes.len() {
            assert_eq!(facts(built, at), facts(grown, at));
            assert_eq!(built.target[at], grown.target[at], "{}", facts(built, at));
            assert_eq!(built.boxes[at], grown.boxes[at], "{}", facts(built, at));
        }
        assert_eq!(built.highlights, grown.highlights);
    }
}

/// A kept node glides from where it was laid out. One that never was glides from nowhere, though
/// two rebuilds may come before its first layout.
#[test]
fn what_was_laid_out_is_where_it_was() {
    let mut bench = Bench::new("row a");
    assert_eq!(bench.ui.0.tree.was, [None]);
    let rect = Rect {
        at: Vec2::splat(3.0),
        size: Vec2::splat(4.0),
    };
    bench.ui.0.tree.base[0] = rect;
    bench.reload("row b\nrow a");
    assert_eq!(bench.ui.0.tree.was, [None, Some(rect)]);
    bench.reload("row a\nrow b");
    let tree = &bench.ui.0.tree;
    assert_eq!(
        (&tree.was[..], tree.base[0]),
        (&[Some(rect), None][..], rect)
    );
}

/// A node that nothing showed yet is `Gone`, which motion has enter.
#[test]
fn a_new_node_hasn_t_entered() {
    let library = library("row a { text \"b\" }");
    let file = library.file("test.ui").expect("just loaded");
    let mut ui = UiInstance::new(&library, file, "test").0;
    frame(&library, &mut Host::default(), |frame| {
        build(&mut ui, frame)
    });
    assert_eq!(ui.came, [None, None]);
    for node in &ui.tree.nodes {
        assert_eq!((node.life, node.dirty), (Life::Gone, Dirty::STYLE));
    }
}

const VALUES: &str = r#"
data { gold: 5; title: "SHOP"; tint: #ffffff; low: false; health: 0.5; wide: 10; open: true }
text gold "GOLD {gold}"
text both "{title} {gold}"
text title "{title}"
text tint "still" { text.color: {tint} }
row low { flag low: {low}; text in_low "x" }
bar health { value: {health} }
row wide { width: {wide}; text in_wide "x" }
row open { show: {open}; text in_open "x" }
button buy "BUY {gold}" { disabled: {low}; text price "{gold}" }
"#;

/// Each value touches what reads it, and no other node.
#[test]
fn a_value_touches_its_nodes_and_no_other() {
    let cases: [(&str, Data<'_>, &[&str]); 9] = [
        ("gold", Data::Number(5.0), &[]),
        ("gold", Data::Number(6.0), &["gold", "both", "buy", "price"]),
        ("title", Data::Text("HALL"), &["both", "title"]),
        ("tint", Data::Color(Vec4::ONE * 0.5), &["tint"]),
        ("low", Data::Flag(true), &["low", "buy", "price"]),
        ("health", Data::Number(0.25), &["health"]),
        ("wide", Data::Number(11.0), &["wide"]),
        ("open", Data::Flag(false), &["open", "in_open"]),
        // It shows the same, to three decimals.
        ("gold", Data::Number(6.0001), &[]),
    ];
    let file = format!(
        "{VALUES}\nstyle row {{ low {{ gap: 4 }} }}\nstyle button {{ disabled {{ gap: 4 }} }}"
    );
    let mut bench = Bench::new(&file);
    let facts_of = |bench: &Bench| {
        let tree = &bench.ui.0.tree;
        let node = |at: usize| {
            let node = &tree.nodes[at];
            let (version, dirty) = (node.text_version, node.dirty);
            let name = named(tree, at);
            (name, format!("{} {version} {dirty:?}", facts(tree, at)))
        };
        (0..tree.nodes.len()).map(node).collect::<Vec<_>>()
    };
    for (name, value, touches) in cases {
        let before = facts_of(&bench);
        bench.ui.set(name, value);
        let host = &mut bench.host;
        frame(&bench.library, host, |frame| rebind(&mut bench.ui.0, frame));
        assert!(!bench.ui.0.stale);
        let after = facts_of(&bench);
        assert_eq!(before.len(), after.len(), "{name} changed the node count");
        let moved = before.iter().zip(&after).filter(|(was, is)| was != is);
        let mut moved: Vec<&str> = moved.map(|(_, (name, _))| name.as_str()).collect();
        moved.dedup();
        assert_eq!(moved, touches, "{name}");
        check(&bench.ui.0);
        bench.step();
    }
}

/// A text that's written as its control's or its prompt's own properties say is marked with it.
#[test]
fn a_color_that_moves_marks_the_text_written_in_it() {
    let file = r#"data { tint: #ffffff }
        button a "A" { text.color: {tint} }
        field b { text.color: {tint} }
        prompt c { control: back; text.color: {tint} }"#;
    let mut bench = Bench::new(file);
    bench.ui.set("tint", Vec4::ZERO);
    let host = &mut bench.host;
    frame(&bench.library, host, |frame| rebind(&mut bench.ui.0, frame));
    let marked = |node: &&Node| node.dirty.has(Dirty::STYLE);
    let nodes = bench.ui.0.tree.nodes.iter().filter(marked);
    let nodes: Vec<_> = nodes.map(|node| (node.kind, node.role)).collect();
    let part = |part, nth| (Kind::Text, Role::Part(part, nth));
    let expected = [
        (Kind::Button, Role::Written),
        part(Part::Label, 0),
        (Kind::Field, Role::Written),
        part(Part::Label, 0),
        (Kind::Prompt, Role::Written),
        part(Part::Cap, 0),
        part(Part::Icon, 0),
        part(Part::Key, 1),
        part(Part::Key, 0),
        part(Part::Key, 2),
        part(Part::Key, 3),
    ];
    assert_eq!(nodes, expected);
}

/// The name of node `at`, or of the nearest above it that has one.
fn named(tree: &Tree, at: usize) -> String {
    let mut at = Some(at as u32);
    while let Some(node) = at.map(|at| &tree.nodes[at as usize]) {
        if let Some(name) = &node.name {
            return name.to_string();
        }
        at = node.parent;
    }
    String::new()
}

/// A text or a bar's value that changes tells of it outside every control, and in one the control's
/// own value does.
#[test]
fn a_change_is_told_for_pulses() {
    let mut bench = Bench::new(
        r#"data { gold: 5; on: false; part: 0.5; word: "High"; shown: false; list: [ { key: 1 } ] }
        text gold "{gold}"
        bar part { value: {part} }
        button buy "{gold}" { text "{gold}"; bar inside { value: {part} } }
        toggle on { on: {on} }
        stepper word { text: "{word}" }
        text hidden "{gold}" { show: {shown} }
        if shown { text "more" }
        for one in list { text item "{gold}" }"#,
    );
    let pulses = |bench: &Bench| -> Vec<String> {
        let ui = &bench.ui.0;
        let all = ui.pulses.iter().map(|(at, event)| {
            assert_eq!(*event, Event::Change);
            named(&ui.tree, *at as usize)
        });
        all.collect()
    };
    bench.ui.set("gold", 6);
    bench.ui.set("part", 0.75);
    bench.ui.set("on", true);
    bench.ui.set("word", "Low");
    bench.follow();
    let mut told = pulses(&bench);
    assert_eq!(told, ["gold", "item:1", "on", "part", "word"]);
    bench.land();
    bench.follow();
    assert!(bench.ui.0.pulses.is_empty(), "once");
    // The same changes as the tree is built again.
    bench.ui.set("gold", 7);
    bench.ui.set("part", 1);
    bench.ui.set("on", false);
    bench.ui.set("word", "High");
    let mut list = bench.ui.list("list");
    list.item(1_u32);
    list.item(2_u32);
    drop(list);
    bench.follow();
    told = pulses(&bench);
    told.sort();
    assert_eq!(
        told,
        ["gold", "item:1", "on", "part", "word"],
        "a new one enters"
    );
    bench.land();
    bench.ui.set("gold", 8);
    bench.ui.set("shown", true);
    bench.follow();
    told = pulses(&bench);
    told.sort();
    told.dedup();
    assert_eq!(
        told,
        ["gold", "item:1", "item:2"],
        "one that's shown now enters"
    );
    bench.land();
    // What the file says otherwise isn't the data's doing.
    bench.load("text gold \"other\"");
    bench.follow();
    assert_eq!(bench.says(), ["other"]);
    assert!(bench.ui.0.pulses.is_empty());
}

const LIST: &str = r#"
data { list: [ { key: a, label: "A", on: false }, { key: b, label: "B" }, { key: c, label: "C" } ] }
style row { leave { opacity: 0 } }
column all {
    for one in list {
        row one { toggle free; toggle bound { on: {one.on} }; text "{one.label}" }
    }
    text last "LAST"
}
"#;

fn write(bench: &mut Bench, keys: &[&str]) {
    let mut list = bench.ui.list("list");
    for key in keys {
        list.item(*key)
            .set_fmt("label", format_args!("{}", key.to_uppercase()));
    }
}

#[test]
fn a_list_reordered_keeps_each_item_s_state() {
    let mut bench = Bench::new(LIST);
    for (by, name) in ["a", "b", "c"].into_iter().enumerate() {
        bench.mark(&format!("one:{name}"), by as f32 + 1.0);
    }
    bench.play("free:b", 1.0);
    bench.ui.focus("free:c").expect("a toggle");
    bench.hold(Some("free:a"));
    write(&mut bench, &["c", "a", "b"]);
    bench.step();
    assert_eq!(bench.says(), ["C", "A", "B", "LAST"]);
    let marks = ["one:a", "one:b", "one:c"].map(|name| bench.marked(name));
    assert_eq!(marks, [1.0, 2.0, 3.0]);
    assert_eq!(
        ["free:a", "free:b", "free:c"].map(|name| bench.value(name)),
        [0.0, 1.0, 0.0]
    );
    assert_eq!(bench.ui.focused().map(|name| &**name), Some("free:c"));
    assert_eq!(
        bench.ui.0.held.map(|held| held.node),
        Some(bench.at("free:a"))
    );
    assert!(bench.ui.0.departures.is_empty());
    assert!(bench.ui.0.came.iter().all(Option::is_some));
    assert_eq!(bench.node("one:a").item, Some(1));
}

/// An item gone leaves, one that's new enters, and those that stay do neither.
#[test]
fn an_item_removed_leaves_and_one_added_enters() {
    let mut bench = Bench::new(LIST);
    bench.ui.focus("free:b").expect("a toggle");
    bench.mark("one:c", 3.0);
    write(&mut bench, &["a", "d", "c"]);
    bench.follow();
    assert_eq!(bench.says(), ["A", "D", "C", "LAST"]);
    let life = |name: &str| bench.node(name).life;
    assert_eq!((life("one:a"), life("one:d")), (Life::Alive, Life::Gone));
    assert_eq!(bench.departures(), [("B".to_owned(), Some("one:c"))]);
    assert_eq!((bench.ui.focused(), bench.marked("one:c")), (None, 3.0));
    bench.land();
    write(&mut bench, &[]);
    bench.follow();
    assert_eq!(bench.says(), ["LAST"]);
    let last = Some("last");
    let gone = [
        ("A".to_owned(), last),
        ("D".to_owned(), last),
        ("B".to_owned(), last),
    ];
    let gone = gone.into_iter().chain([("C".to_owned(), last)]);
    let mut departures = bench.departures();
    // `B` draws where it was: after `A`, and before what took its place or not.
    departures.sort();
    let mut gone: Vec<_> = gone.collect();
    gone.sort();
    assert_eq!(departures, gone);
}

/// Saves that add lines anywhere lose nothing of a named node's, and one that renames a node loses
/// only that node's.
#[test]
fn a_reload_keeps_every_named_node_s_state() {
    let file = |lines: [&str; 4], name: &str| {
        let [above, between, inside, below] = lines;
        format!(
            "{above}\ncolumn page {{\n{inside}\ntoggle {name}\n{between}\nscroll list {{\n{inside}\nslider much\n\
             field typed }}\n}}\n{below}"
        )
    };
    let mut bench = Bench::new(&file([""; 4], "vsync"));
    let names = ["page", "vsync", "list", "much", "typed"];
    for (by, name) in names.iter().enumerate() {
        bench.mark(name, by as f32 + 1.0);
    }
    bench.play("vsync", 1.0);
    bench.play("much", 0.7);
    let typed = bench.at("typed");
    bench.ui.focus("typed").expect("a field");
    let label =
        (typed..).find(|at| bench.ui.0.tree.nodes[*at as usize].role == Role::Part(Part::Label, 0));
    put_text(&mut bench.ui.0, label.expect("a field's text"), "Ann");
    if let Widget::Field { caret, .. } = &mut bench.ui.0.tree.nodes[typed as usize].widget {
        *caret = 2;
    }
    let list = bench.at("list") as usize;
    if let Widget::Scroll { at, to, .. } = &mut bench.ui.0.tree.nodes[list].widget {
        (*at, *to) = (30.0, 40.0);
    }
    let more = "row { text \"more\" }\ntext other \"MORE\"";
    let edits = [
        [more, "", "", ""],
        ["", more, "", ""],
        ["", "", "text \"in\"", ""],
        ["", "", "", more],
        ["", "", "", ""],
        [
            "data { x: 1 }\ntext \"{x}\"",
            "spacer 4",
            "image { source: \"no\" }",
            more,
        ],
    ];
    for lines in edits {
        bench.reload(&file(lines, "vsync"));
        assert_eq!(bench.ui.focused().map(|name| &**name), Some("typed"));
        for (by, name) in names.iter().enumerate() {
            assert_eq!(bench.marked(name), by as f32 + 1.0, "{name}");
        }
        assert_eq!((bench.value("vsync"), bench.value("much")), (1.0, 0.7));
        assert_eq!(
            bench.ui.value("typed").ok(),
            Some(crate::UiValue::Text("Ann".to_owned()))
        );
        assert!(matches!(
            bench.node("typed").widget,
            Widget::Field { caret: 2, .. }
        ));
        assert!(matches!(
            bench.node("list").widget,
            Widget::Scroll {
                at: 30.0,
                to: 40.0,
                ..
            }
        ));
    }
    bench.reload(&file([""; 4], "sync"));
    assert_eq!((bench.value("sync"), bench.marked("sync")), (0.0, 0.0));
    assert_eq!((bench.marked("page"), bench.marked("much")), (1.0, 4.0));
    assert_eq!(bench.ui.focused().map(|name| &**name), Some("typed"));
}

#[test]
fn if_and_else_swap() {
    let mut bench = Bench::new(
        r#"data { tab: "a"; deep: true }
        style toggle { leave { opacity: 0 } }
        text first "FIRST"
        if tab == "a" { toggle a; if deep { text "DEEP" } else { text "SHALLOW" } }
        else if tab == "b" { toggle b }
        else { text "NONE" }
        text last "LAST""#,
    );
    assert_eq!(bench.says(), ["FIRST", "DEEP", "LAST"]);
    bench.play("a", 1.0);
    bench.mark("last", 5.0);
    bench.ui.set("deep", false);
    bench.step();
    assert_eq!(bench.says(), ["FIRST", "SHALLOW", "LAST"]);
    assert_eq!(bench.value("a"), 1.0);
    bench.ui.set("tab", "b");
    bench.step();
    assert!(bench.has("b") && !bench.has("a"));
    assert_eq!(bench.ui.0.departures.len(), 1);
    bench.ui.set("tab", "c");
    bench.step();
    assert_eq!(bench.says(), ["FIRST", "NONE", "LAST"]);
    assert_eq!(bench.marked("last"), 5.0);
    bench.ui.set("tab", "a");
    bench.step();
    assert_eq!(bench.value("a"), 0.0, "made anew");
    // A test that moves and stays the same builds nothing.
    bench.ui.set("tab", "a");
    let built = bench.ui.0.tree.binds.drawn;
    bench.ui.0.tree.binds.drawn = true;
    bench.step();
    assert!(!built && bench.ui.0.tree.binds.drawn);
}

/// Parameters, defaults, `..item` and named instances: what each gives, and whose state is whose.
#[test]
fn components_are_put_in_place() {
    let file = |order: &str| {
        format!(
            r#"data {{ gold: 5
                rows: [ {{ key: x, label: "X", count: 1 }}, {{ key: y, label: "Y", count: 2 }} ] }}
            component Stat(label, count = 7) {{
                row {{ text "{{label}} {{count}}"; toggle pick }}
            }}
            {order}
            for row in rows {{ Stat {{ ..row }} }}"#
        )
    };
    let both = "Stat gold { label: \"GOLD\"; count: {gold} }\nStat gems { label: \"GEMS\" }";
    let mut bench = Bench::new(&file(both));
    assert_eq!(bench.says(), ["GOLD 5", "GEMS 7", "X 1", "Y 2"]);
    for name in ["gold", "gold.pick", "gems", "gems.pick", "pick:x", "pick:y"] {
        assert!(bench.has(name), "{name}");
    }
    bench.play("gems.pick", 1.0);
    bench.play("pick:y", 1.0);
    bench.mark("gems", 2.0);
    bench.ui.set("gold", 6);
    let mut rows = bench.ui.list("rows");
    rows.item("y").set("label", "Why").set("count", 3);
    rows.item("x").set("label", "X");
    drop(rows);
    bench.step();
    assert_eq!(bench.says(), ["GOLD 6", "GEMS 7", "Why 3", "X 1"]);
    let swapped = "Stat gems { label: \"GEMS\" }\nStat gold { label: \"GOLD\"; count: {gold} }";
    bench.reload(&file(swapped));
    assert_eq!(bench.says()[..2], ["GEMS 7", "GOLD 6"]);
    let values = ["gold.pick", "gems.pick", "pick:x", "pick:y"];
    assert_eq!(values.map(|name| bench.value(name)), [0.0, 1.0, 0.0, 1.0]);
    assert_eq!(bench.marked("gems"), 2.0);
}

#[test]
fn two_nodes_of_one_name_are_never_there() {
    let mut bench = Bench::new(
        r#"data { a: true; b: false; x: [ { key: 1 }, { key: 2 } ]; y: [ { key: 3 } ] }
        if a { row { button go "ONE"; text "one" } }
        if b { column { button go "TWO" { toggle in_two }; text "two" } }
        for one in x { button item "X" }
        for one in y { button item "Y" }"#,
    );
    assert_eq!(bench.warnings(), []);
    bench.ui.set("b", true);
    bench.step();
    assert_eq!(bench.says(), ["ONE", "one", "two", "X", "X", "Y"]);
    assert!(!bench.has("in_two"));
    let told = bench.warnings();
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].code, codes::UI_DUPLICATE_NAME);
    assert!(told[0].message.contains("`go`"), "{}", told[0].message);
    bench.ui.set("a", false);
    bench.step();
    assert_eq!(bench.says(), ["TWO", "two", "X", "X", "Y"]);
    assert!(bench.has("in_two"));
    let mut list = bench.ui.list("y");
    for key in 2..5_u32 {
        list.item(key);
    }
    drop(list);
    bench.step();
    assert_eq!(bench.says(), ["TWO", "two", "X", "X", "Y", "Y"]);
    assert_eq!(bench.warnings().len(), 1);
    let mut list = bench.ui.list("y");
    for _ in 0..2 {
        list.item(9_u32);
    }
    drop(list);
    bench.step();
    assert_eq!(bench.says(), ["TWO", "two", "X", "X", "Y"]);
    assert_eq!(bench.warnings()[0].code, codes::UI_DUPLICATE_KEY);
}

/// Items past what a tree holds are dropped, and everything else of the file has its room.
#[test]
fn a_tree_holds_so_many_nodes() {
    let mut bench = Bench::new(
        r#"data { list: [ { key: 1, label: "" } ]; more: [ { key: 1 } ] }
        for one in list { row { text one "{one.label}"; toggle on } }
        for one in more { text more "more" }
        row footer { slider much; text "FOOTER" }"#,
    );
    for (name, count) in [("list", 40_000_u32), ("more", 50)] {
        let mut list = bench.ui.list(name);
        for key in 0..count {
            list.item(key);
        }
    }
    bench.step();
    let count = bench.ui.0.tree.nodes.len();
    assert!((MOST_NODES - 64..=MOST_NODES).contains(&count), "{count}");
    assert!(bench.has("on:10000") && !bench.has("on:39999"));
    assert!(bench.has("footer") && bench.has("much") && !bench.has("more:40"));
    let told = bench.warnings();
    let seen: Vec<_> = told.iter().map(|told| told.code).collect();
    assert_eq!(seen, [codes::UI_TOO_MANY_NODES; 2], "one for each list");
    assert!(told[0].message.contains("`list`"), "{}", told[0].message);
    let mut list = bench.ui.list("list");
    list.item(39_999_u32);
    drop(list);
    bench.step();
    assert_eq!(bench.ui.0.tree.nodes.len(), 6 + 50 + 7);
}

const WIDGETS: &str = r#"
data { on: false; much: 0.5; pick: 0; least: 0
       names: [ { key: 1, label: "One" }, { key: 2, label: "Two" } ]
       rows: [ { key: a, part: 0.5 } ] }
toggle on { on: {on} }
slider much { value: {much}; min: {least} }
stepper pick { options: {names}; choice: {pick} }
for row in rows { slider row { value: {row.part} } }
toggle free { on: true }
slider loose
dropdown any { options: ["Red", "Blue"] }
stepper told { text: "{much:%}" }
"#;

#[test]
fn a_bound_widget_follows_its_slot_and_a_free_one_keeps_its_value() {
    let mut bench = Bench::new(WIDGETS);
    assert_eq!((bench.value("free"), bench.value("loose")), (1.0, 0.0));
    bench.ui.set("on", true);
    bench.ui.set("much", 0.25);
    bench.ui.set("pick", 1);
    bench.step();
    let values = |bench: &Bench| ["on", "much", "pick"].map(|name| bench.value(name));
    assert_eq!(values(&bench), [1.0, 0.25, 1.0]);
    assert!(bench.node("on").states.has(States::ON));
    assert_eq!(bench.says_in("pick"), ["\u{2039}", "Two", "\u{203a}"]);
    assert_eq!(bench.says_in("told")[1], "25%");
    // The player's value is the slot's from then on, through any rebuild.
    bench.play("on", 0.0);
    bench.play("much", 0.75);
    bench.play("pick", 0.0);
    bench.play("free", 0.0);
    bench.play("loose", 0.4);
    bench.play("any", 1.0);
    assert!(!bench.node("on").states.has(States::ON));
    assert_eq!(bench.says_in("any"), ["Blue", "\u{2193}"]);
    for _ in 0..2 {
        bench.step();
        bench.ui.0.stale = true;
        bench.step();
        assert_eq!(values(&bench), [0.0, 0.75, 0.0]);
        assert_eq!(bench.says_in("pick")[1], "One");
        assert_eq!(bench.says_in("told")[1], "75%", "what reads it too");
    }
    bench.ui.set("much", 0.8);
    bench.step();
    assert_eq!(values(&bench), [0.0, 0.8, 0.0]);
    bench.ui.set("on", true);
    bench.ui.set("pick", 1);
    bench.step();
    assert_eq!(
        values(&bench),
        [1.0, 0.8, 1.0],
        "the old values put them back"
    );
    assert_eq!(bench.says_in("pick")[1], "Two");
    let free = ["free", "loose", "any"].map(|name| bench.value(name));
    assert_eq!(free, [0.0, 0.4, 1.0]);
    bench.reload(&format!("{WIDGETS}\ntext \"more\""));
    assert_eq!(free, ["free", "loose", "any"].map(|name| bench.value(name)));
    assert_eq!(values(&bench), [1.0, 0.8, 1.0]);
}

/// A field of an item is set with its list, whole: the same values written again put it back.
#[test]
fn a_widget_of_an_item_goes_back_as_its_list_is_written() {
    let mut bench = Bench::new(WIDGETS);
    let rows = |bench: &mut Bench, keys: &[&str]| {
        let mut rows = bench.ui.list("rows");
        for key in keys {
            rows.item(*key).set("part", 0.5);
        }
    };
    rows(&mut bench, &["a"]);
    bench.play("row:a", 0.9);
    bench.step();
    assert_eq!(bench.value("row:a"), 0.9, "set before the player did");
    rows(&mut bench, &["a"]);
    bench.step();
    assert_eq!(bench.value("row:a"), 0.5);
    bench.play("row:a", 0.9);
    rows(&mut bench, &["b", "a"]);
    bench.step();
    assert_eq!(bench.value("row:a"), 0.5, "as the tree is built again");
    assert!(bench.ui.0.tree.binds.touched.is_empty());
}

/// A dragged slider stays at the pointer, whatever code sets each frame and whether it sets it
/// before the input or after. Let go, it takes what code set since.
#[test]
fn a_dragged_slider_doesn_t_jitter() {
    let sets: [fn(usize) -> f32; 4] = [
        // Code that doesn't listen, one that answers a frame late, one that snaps, and a song's
        // place, which moves by itself.
        |_| 0.5,
        |frame| drag(frame.saturating_sub(1)),
        |frame| (drag(frame) * 10.0).round() / 10.0,
        |frame| frame as f32 / 100.0,
    ];
    for (which, set) in sets.into_iter().enumerate() {
        for before in [true, false] {
            let mut bench = Bench::new(WIDGETS);
            bench.hold(Some("much"));
            for frame in 0..20 {
                if before {
                    bench.ui.set("much", set(frame));
                }
                // The pointer rests every third frame.
                if frame % 3 != 2 {
                    bench.play("much", drag(frame));
                }
                if !before {
                    bench.ui.set("much", set(frame));
                }
                if frame % 5 == 4 {
                    bench.ui.0.stale = true;
                }
                bench.step();
                let at = if frame % 3 == 2 { frame - 1 } else { frame };
                assert_eq!(bench.value("much"), drag(at), "{which} {before} {frame}");
            }
            bench.hold(None);
            bench.step();
            let expected = match before {
                // The last set came before the last input.
                true => drag(19),
                false => set(19),
            };
            assert_eq!(bench.value("much"), expected, "{which} {before}");
            bench.ui.set("much", 0.5);
            bench.step();
            assert_eq!(bench.value("much"), 0.5);
        }
    }
    fn drag(frame: usize) -> f32 {
        0.2 + frame as f32 / 37.0
    }
}

/// A confirm holds a toggle too, but isn't a drag: the data's value comes back at once.
#[test]
fn only_the_pointer_holds_a_value() {
    let mut bench = Bench::new(WIDGETS);
    bench.ui.0.held = Some(Held {
        node: bench.at("on"),
        by: HeldBy::Confirm(crate::By::Pad),
    });
    bench.play("on", 1.0);
    bench.ui.set("on", false);
    bench.step();
    assert_eq!(bench.value("on"), 0.0);
}

/// No number of code's makes a slider, a choice or a bar what it can't be.
#[test]
fn values_are_held_to_what_they_can_be() {
    let mut bench = Bench::new(
        r#"data { n: 0; names: [ { key: 1, label: "One" } ] }
        slider much { value: {n}; min: {n}; max: {n}; step: {n} }
        slider loose { min: {n}; max: 5 }
        stepper pick { options: {names}; choice: {n} }
        stepper bare { choice: {n} }
        bar part { value: {n} }
        scroll list { at: {n} }
        text all "{n}" { reveal: {n} }"#,
    );
    for number in [f64::NAN, f64::INFINITY, -1.0, 1e300, -1e300, 7.5, 0.0] {
        bench.ui.set("n", number);
        bench.step();
        bench.ui.0.stale = true;
        bench.step();
        for name in ["much", "loose", "part"] {
            assert!(bench.value(name).is_finite(), "{name} at {number}");
        }
        assert_eq!(bench.value("pick"), 0.0);
        assert!((0.0..=1.0).contains(&bench.value("part")));
        assert!(
            matches!(bench.node("much").widget, Widget::Slider { min, max, step, .. }
            if min <= max && step >= 0.0)
        );
    }
}

/// Code's place moves a scroll as it changes. The same place again leaves the player's, and so does
/// a reload.
#[test]
fn a_scroll_goes_where_code_sends_it() {
    let file = "data { to: 0; deep: false }\nscroll list { at: {to} }\nif deep { row }";
    let mut bench = Bench::new(file);
    let places = |bench: &Bench| match bench.node("list").widget {
        Widget::Scroll { at, to, .. } => (at, to),
        ref other => panic!("{other:?}"),
    };
    bench.ui.set("to", 50);
    bench.step();
    assert_eq!(places(&bench), (0.0, 50.0), "motion takes it there");
    let at = bench.at("list") as usize;
    if let Widget::Scroll { at, to, .. } = &mut bench.ui.0.tree.nodes[at].widget {
        (*at, *to) = (80.0, 90.0);
    }
    bench.ui.set("to", 50);
    bench.step();
    assert_eq!(places(&bench), (80.0, 90.0));
    bench.reload(&format!("{file}\nrow"));
    assert_eq!(places(&bench), (80.0, 90.0));
    bench.ui.set("to", 10);
    bench.ui.set("deep", true);
    bench.step();
    assert_eq!(places(&bench), (80.0, 10.0), "as the tree is built again");
}

/// Widgets with the same options have one copy of them, which follows the data in every text.
#[test]
fn options_follow_the_data() {
    let mut bench = Bench::new(
        r#"data { best: "High"; names: [ { key: 1, label: "One" }, { key: 2, label: "Two" } ]
               rows: [ { key: 1, word: "a" }, { key: 2, word: "b" } ] }
        style stepper { part value { text.case: upper } }
        stepper first { options: {names} }
        stepper second { options: {names}; choice: 1 }
        stepper third { options: ["Low", "{best}"]; choice: 1 }
        for row in rows { stepper row { options: ["{row.word}", "{best}"] } }
        dropdown list { options: {names} }"#,
    );
    let shown = |bench: &Bench| {
        let names = ["first", "second", "third", "row:1", "row:2"];
        names.map(|name| bench.says_in(name)[1].to_owned())
    };
    assert_eq!(shown(&bench), ["ONE", "TWO", "HIGH", "A", "B"]);
    assert_eq!(bench.ui.0.tree.options.len(), 2 + 2 + 4);
    bench.ui.0.open = Some(Open {
        node: bench.at("list"),
        lit: 1,
        held: false,
    });
    bench.ui.0.stale = true;
    bench.step();
    let mut names = bench.ui.list("names");
    names.item(1_u32).set("label", "Uno");
    names.item(2_u32).set("label", "Quite another one");
    drop(names);
    bench.ui.set("best", "Best");
    bench.step();
    assert!(!bench.ui.0.tree.binds.drawn);
    assert_eq!(
        shown(&bench),
        ["UNO", "QUITE ANOTHER ONE", "BEST", "A", "B"]
    );
    assert_eq!(
        bench.says()[bench.says().len() - 2..],
        ["Uno", "Quite another one"]
    );
    let mut names = bench.ui.list("names");
    names.item(2_u32).set("label", "Dos");
    drop(names);
    bench.step();
    assert_eq!(
        shown(&bench)[..2],
        ["DOS", "DOS"],
        "a choice past the last is the last"
    );
    assert_eq!(bench.ui.0.open.map(|open| open.lit), Some(0));
}

/// An open drop-down's options are the tree's last nodes, under no other, and go with it.
#[test]
fn open_options_are_last() {
    let mut bench = Bench::new(
        r#"data { shown: true }
        style dropdown { part options { leave { opacity: 0 } } }
        row { show: {shown}; dropdown list { options: ["Low", "High"]; flag odd: {shown} } }
        text last "LAST""#,
    );
    let before = bench.ui.0.tree.nodes.len();
    let list = bench.at("list");
    bench.ui.0.open = Some(Open {
        node: list,
        lit: 1,
        held: true,
    });
    bench.ui.0.stale = true;
    bench.step();
    let tree = &bench.ui.0.tree;
    let top = &tree.nodes[before];
    assert_eq!(top.role, Role::Part(Part::Options, 0));
    assert_eq!((top.parent, top.control), (None, Some(list)));
    assert_eq!(top.end as usize, before + 3);
    let option = &tree.nodes[before + 2];
    assert_eq!(option.role, Role::Part(Part::Option, 1));
    assert_eq!(text_of(tree, option), "High");
    let lit = Open {
        node: list,
        lit: 1,
        held: true,
    };
    assert_eq!(bench.ui.0.open, Some(lit));
    assert!(bench.ui.0.tree.nodes[before].states.has(States::flag(0)));
    bench.ui.set("shown", false);
    bench.step();
    assert!(!bench.ui.0.tree.nodes[before].shows);
    assert!(!bench.ui.0.tree.nodes[before].states.has(States::flag(0)));
    bench.ui.set("shown", true);
    bench.step();
    // Where it was drawn, which isn't where it was laid out.
    let tree = &mut bench.ui.0.tree;
    tree.base[before] = Rect {
        at: Vec2::ZERO,
        size: Vec2::splat(10.0),
    };
    tree.rects[before] = Rect {
        at: Vec2::splat(50.0),
        size: Vec2::splat(10.0),
    };
    tree.binds.drawn = true;
    bench.ui.0.open = None;
    bench.ui.0.stale = true;
    bench.step();
    assert_eq!(bench.ui.0.tree.nodes.len(), before);
    assert_eq!(bench.departures(), [("LowHigh".to_owned(), None)]);
    assert_eq!(bench.ui.0.leaving.base[0].at, Vec2::splat(50.0));
    assert_eq!(bench.ui.0.leaving.nodes[0].role, Role::Written);
    // Without options, or as no drop-down, it's not open.
    bench.ui.0.open = Some(lit);
    bench.reload("text \"a\"\nbutton list \"b\"");
    assert_eq!(bench.ui.0.open, None);
}

#[test]
fn prompts_follow_the_device() {
    let mut bench = Bench::new(
        r#"data { what: "confirm"; act: "jump" }
        style prompt { part cap { text.case: upper } }
        prompt one { control: {what} }
        prompt two { action: {act} }"#,
    );
    assert_eq!(bench.says(), ["KEY CONFIRM", "KEY JUMP"]);
    bench.ambient.device = Device::Pad(PadLook::Xbox);
    bench.step();
    assert_eq!(bench.says(), ["PAD CONFIRM", "PAD JUMP"]);
    bench.ui.set("what", "back");
    bench.ui.set("act", "");
    bench.step();
    assert_eq!(bench.says(), ["PAD BACK"]);
    bench.ui.set("what", "nothing");
    bench.ui.set("act", "run");
    bench.step();
    assert_eq!(bench.says(), ["PAD RUN"]);
    let asked = bench.ui.0.texts;
    bench.ambient.bindings += 1;
    bench.step();
    assert_eq!(bench.ui.0.texts, asked, "the same texts");
}

/// What the host draws is on the prompt's icon, and what it writes on its cap. The other has
/// nothing on it.
#[test]
fn a_prompt_s_picture_is_on_its_icon() {
    let mut bench = Bench::new(
        r#"data { act: "drawn jump" }
        style prompt { part cap { text.case: upper } }
        prompt { action: {act} }"#,
    );
    let on = |bench: &Bench, part: Part| {
        let tree = &bench.ui.0.tree;
        let mut nodes = tree.nodes.iter();
        let at = nodes.position(|node| node.role == Role::Part(part, 0));
        said(tree, at.expect("the part")).to_owned()
    };
    let both = |bench: &Bench| [Part::Cap, Part::Icon].map(|part| on(bench, part));
    assert_eq!(both(&bench), ["", "key drawn jump"]);
    bench.ui.set("act", "run");
    bench.step();
    assert_eq!(both(&bench), ["KEY RUN", ""]);
    bench.ui.set("act", "drawn run");
    bench.ambient.device = Device::Pad(PadLook::Xbox);
    bench.step();
    assert_eq!(both(&bench), ["", "pad drawn run"]);
}

/// A style's case goes on as the node is styled, and one that a state gives comes and goes with it.
#[test]
fn a_text_has_its_style_s_case() {
    let mut bench = Bench::new(
        r#"data { loud: false; word: "Hi" }
        style t { loud { text.case: upper } }
        text t "{word} 1" { style: t; flag loud: {loud} }
        button b "{word}" { style: t; flag loud: {loud} }"#,
    );
    assert_eq!(bench.says(), ["Hi 1", "Hi"]);
    let version = bench.node("t").text_version;
    bench.ui.set("loud", true);
    bench.step();
    assert_eq!(bench.says(), ["HI 1", "HI"]);
    assert_ne!(bench.node("t").text_version, version);
    bench.ui.set("word", "Straße");
    bench.step();
    assert_eq!(bench.says(), ["STRASSE 1", "STRASSE"]);
    bench.ui.0.stale = true;
    bench.step();
    bench.ui.set("loud", false);
    bench.step();
    assert_eq!(bench.says(), ["Straße 1", "Straße"]);
}

/// Nothing measures a text again that a rebuild made the same.
#[test]
fn a_text_that_stays_keeps_its_measure() {
    let mut bench = Bench::new(LIST);
    let at = bench.at("last") as usize;
    bench.ui.0.tree.measured[at].version = 77;
    bench.ui.0.tree.wrapped.push_str("other LA\nST");
    bench.ui.0.tree.lines[at] = Some(6..11);
    let version = bench.node("last").text_version;
    write(&mut bench, &["c"]);
    bench.step();
    let (tree, at) = (&bench.ui.0.tree, bench.at("last") as usize);
    assert_eq!(
        (tree.nodes[at].text_version, tree.measured[at].version),
        (version, 77)
    );
    let lines = tree.lines[at].clone().expect("as it was broken");
    assert_eq!(
        &tree.wrapped[lines.start as usize..lines.end as usize],
        "LA\nST"
    );
    bench.reload("column all { text last \"ELSE\" }");
    let (tree, at) = (&bench.ui.0.tree, bench.at("last") as usize);
    assert_ne!(tree.nodes[at].text_version, version);
    assert_eq!(tree.lines[at], None);
}

#[test]
fn what_s_hidden_hides_what_s_in_it() {
    let mut bench = Bench::new(
        r#"data { a: true; b: true }
        row a { show: {a}; row b { show: {b}; toggle c; text d "D" } }"#,
    );
    let shows = |bench: &Bench| {
        let nodes = bench.ui.0.tree.nodes.iter();
        nodes.map(|node| node.shows).collect::<Vec<_>>()
    };
    assert_eq!(shows(&bench), [true; 7]);
    bench.ui.set("b", false);
    bench.step();
    assert_eq!(
        shows(&bench),
        [true, false, false, false, false, false, false]
    );
    bench.ui.show(false);
    bench.step();
    assert_eq!(shows(&bench), [false; 7]);
    bench.ui.set("b", true);
    bench.ui.show(true);
    bench.step();
    assert_eq!(shows(&bench), [true; 7]);
    bench.ui.show(false);
    bench.ui.0.stale = true;
    bench.step();
    assert_eq!(shows(&bench), [false; 7]);
}

/// A control's states are those of everything in it, and a node's flags its own and its parts'.
#[test]
fn states_reach_the_nodes_that_share_them() {
    let mut bench = Bench::new(
        r#"data { off: false; on: false; low: false }
        style t { low { gap: 1 } disabled { opacity: 0.5 } }
        toggle it "Text" { disabled: {off}; selected: {on}; on: {on}; flag low: {low}; style: t
            text in "in" { style: t }; text plain "plain" { style: body } }
        text out "out" { style: t }"#,
    );
    let states = |bench: &Bench, state: States| {
        let nodes = bench.ui.0.tree.nodes.iter();
        nodes.map(|node| node.states.has(state)).collect::<Vec<_>>()
    };
    // The toggle, its label, the two texts, its three parts, and the text after it.
    let inside = [true, true, true, true, true, true, true, false];
    bench.ui.set("off", true);
    let host = &mut bench.host;
    frame(&bench.library, host, |frame| rebind(&mut bench.ui.0, frame));
    assert_eq!(states(&bench, States::DISABLED), inside);
    assert!(bench.node("it").disabled && !bench.node("in").disabled);
    let marked = |name: &str| bench.node(name).dirty.has(Dirty::STYLE);
    assert!(marked("it") && marked("in") && !marked("plain") && !marked("out"));
    bench.ui.set("on", true);
    bench.ui.set("low", true);
    bench.step();
    assert_eq!(states(&bench, States::SELECTED | States::ON), inside);
    let own = [true, true, false, false, true, true, true, false];
    assert_eq!(states(&bench, States::flag(0)), own);
    let before = states(&bench, States::flag(0));
    bench.ui.0.stale = true;
    bench.step();
    assert_eq!(states(&bench, States::flag(0)), before);
    assert_eq!(states(&bench, States::DISABLED), inside);
}

/// What input holds by a node's place goes with the node, or ends with it.
#[test]
fn what_s_pointed_at_is_found_again() {
    let file = |rest: &str| {
        format!("column {{ {rest} focus: group; highlight: MenuHighlight; button a; button b }}")
    };
    let mut bench = Bench::new(&file(""));
    let (a, b) = (bench.at("a"), bench.at("b"));
    let ui = &mut bench.ui.0;
    (ui.focus, ui.hover) = (Some(b), Some(a));
    ui.tree.highlights[0].child = Some(b);
    ui.tree.highlights[0].rect.size = Vec2::splat(9.0);
    ui.held = Some(Held {
        node: b,
        by: HeldBy::Pointer,
    });
    ui.pulses = vec![(a, Event::Press), (b, Event::Deny)];
    let states = ui.tree.nodes[b as usize].states | States::FOCUS | States::PRESS;
    ui.tree.nodes[b as usize].states = states;
    bench.load(&file("button new; "));
    bench.follow();
    let (a, b) = (bench.at("a"), bench.at("b"));
    let ui = &bench.ui.0;
    assert_eq!((ui.focus, ui.hover), (Some(b), Some(a)));
    assert_eq!(ui.held.map(|held| held.node), Some(b));
    assert_eq!(ui.pulses, [(a, Event::Press), (b, Event::Deny)]);
    assert_eq!(ui.tree.nodes[b as usize].states, states);
    let highlight = ui.tree.highlights[0];
    assert_eq!(
        (highlight.child, highlight.rect.size),
        (Some(b), Vec2::splat(9.0))
    );
    let inside = highlight.node..ui.tree.nodes[highlight.node as usize].end;
    assert!(inside.clone().count() > 1);
    for at in inside {
        assert_eq!(ui.tree.nodes[at as usize].control, Some(b));
    }
    for (at, was) in ui.came.iter().enumerate() {
        let was = was.map(|was| ui.spare.nodes[was as usize].ident);
        let now = ui.tree.nodes[at].ident;
        assert_eq!(was.is_some(), ui.spare.by_ident.contains_key(&now));
        assert!(was.is_none_or(|was| was == now));
    }
    // A text of the name takes no focus.
    bench.reload("column { text b \"B\"; toggle a }");
    let ui = &bench.ui.0;
    assert_eq!(
        (ui.focus, ui.hover, ui.held),
        (None, Some(bench.at("a")), None)
    );
    assert!(ui.pulses.is_empty());
}

/// What's drawn as it leaves is all in the copy: nothing of it is the tree's.
#[test]
fn what_leaves_is_copied_whole() {
    let mut bench = Bench::new(
        r#"data { list: [ { key: a }, { key: b } ] }
        style card { leave { opacity: 0.25; motion: ease 0.5 } }
        scroll all {
            for one in list {
                column one { style: card; focus: group; highlight: MenuHighlight
                    text word "a word" { wrap: true }; button go "GO"
                    text off "OFF" { show: false } }
            }
        }"#,
    );
    let (one, word, go) = (bench.at("one:b"), bench.at("word:b"), bench.at("go:b"));
    let all = bench.at("all") as usize;
    let tree = &mut bench.ui.0.tree;
    let rect = |at: f32| Rect {
        at: Vec2::splat(at),
        size: Vec2::splat(10.0),
    };
    tree.wrapped.push_str("no a\nword");
    tree.lines[word as usize] = Some(3..9);
    tree.opacities[all] = 0.5;
    tree.clips[one as usize] = Some(rect(1.0));
    tree.shown[one as usize].opacity = 0.75;
    tree.highlights[1].child = Some(go);
    // Scrolled up by 30, and gliding on its own.
    tree.base[one as usize] = rect(100.0);
    tree.base[word as usize] = rect(105.0);
    tree.highlights[1].rect = rect(110.0);
    tree.glide[one as usize] = Vec2::splat(4.0);
    tree.rects[one as usize] = rect(74.0);
    let mut list = bench.ui.list("list");
    list.item("a");
    drop(list);
    bench.follow();
    let UiState {
        leaving,
        going,
        departures,
        ..
    } = &bench.ui.0;
    let whole = Leaving {
        first: 0,
        end: leaving.nodes.len() as u32,
        before: bench.ui.0.tree.nodes.len() as u32 - 1,
        opacity: 0.5,
        scale: 1.0,
        done: false,
    };
    // Before the scroll's own bar, its last child.
    assert_eq!(departures, &[whole]);
    let top = &leaving.nodes[0];
    assert_eq!(
        (top.parent, top.name.is_none(), top.shows),
        (None, true, false)
    );
    assert_eq!(
        (leaving.target[0].opacity, going[0].to.opacity),
        (0.75, 0.25)
    );
    assert_eq!(leaving.shown[0], leaving.target[0]);
    assert_ne!(going[0].motion, crate::value::Motion::None);
    assert_eq!(leaving.clips[0], Some(rect(1.0)));
    assert_eq!(
        (leaving.base[0], leaving.glide[0]),
        (rect(70.0), Vec2::splat(4.0))
    );
    let word = leaving
        .nodes
        .iter()
        .position(|node| text_of(leaving, node) == "a word");
    let word = word.expect("its text");
    assert_eq!(leaving.base[word], rect(75.0));
    assert_eq!(going[word].motion, crate::value::Motion::None);
    let lines = leaving.lines[word].clone().expect("as it was broken");
    assert_eq!(
        &leaving.wrapped[lines.start as usize..lines.end as usize],
        "a\nword"
    );
    let highlight = leaving.highlights[0];
    assert_eq!(leaving.highlights.len(), 1);
    assert_eq!((highlight.of, highlight.rect), (0, rect(80.0)));
    assert_eq!(
        leaving.nodes[highlight.node as usize].role,
        Role::Highlight(0)
    );
    let child = highlight.child.expect("the button it was at") as usize;
    assert_eq!(leaving.nodes[child].kind, Kind::Button);
    let lives = leaving
        .nodes
        .iter()
        .map(|node| match text_of(leaving, node) {
            "OFF" => node.life == Life::Gone,
            _ => node.life == Life::Leaving { t: 0.0 },
        });
    assert!(lives.into_iter().all(|right| right));
}

/// The style it had is the one it leaves by, though the file that had it is gone.
#[test]
fn what_a_reload_removes_leaves_by_its_old_style() {
    let mut bench = Bench::new(
        "style a { leave { opacity: 0.125 } }\nrow keep\nrow gone { style: a; text \"GONE\" }\nrow last",
    );
    bench.load("row last\nstyle other { gap: 1 }\nrow keep");
    bench.follow();
    assert_eq!(bench.departures(), [("GONE".to_owned(), Some("last"))]);
    assert_eq!(bench.ui.0.going[0].to.opacity, 0.125);
}

/// What has no `leave` in it, or draws nothing, goes at once.
#[test]
fn what_has_no_leave_goes_at_once() {
    let mut bench = Bench::new(
        r#"data { some: true; show: true }
        style a { leave { opacity: 0 } }
        if some { row plain { text "PLAIN" }; row a { style: a; show: {show} }
                  row b { text "IN" { style: a } } }"#,
    );
    bench.ui.set("show", false);
    bench.step();
    bench.ui.set("some", false);
    bench.step();
    assert_eq!(bench.departures(), [("IN".to_owned(), None)]);
}

fn gone(bench: &Bench) -> String {
    let departures = bench.departures();
    let one = |(text, before): &(String, Option<&str>)| {
        format!(
            "{text}<{}",
            before.unwrap_or("end").trim_start_matches("one:")
        )
    };
    departures.iter().map(one).collect::<Vec<_>>().join(" ")
}

/// A departure finds its place again at each rebuild, whatever else goes, comes or moves.
#[test]
fn departures_keep_their_places_as_others_go() {
    let mut bench = Bench::new(LIST);
    write(&mut bench, &["a", "b", "c", "d", "e"]);
    bench.step();
    bench.ui.0.departures.clear();
    let mut go = |keys: &[&str], expected: &str| {
        write(&mut bench, keys);
        bench.step();
        check(&bench.ui.0);
        assert_eq!(gone(&bench), expected, "{keys:?}");
    };
    go(&["a", "b", "c", "e"], "D<e");
    // What it's before goes too. Then something before it, which draws first.
    go(&["a", "b", "c"], "D<last E<last");
    go(&["a", "c"], "B<c D<last E<last");
    go(&["a"], "B<last C<last D<last E<last");
    // `b` comes back as its old copy leaves, and goes again.
    go(&["b", "a"], "B<last C<last D<last E<last");
    go(&["a"], "B<a B<last C<last D<last E<last");
    go(&["x", "a", "y"], "B<a B<last C<last D<last E<last");
    let labels = bench.says();
    assert_eq!(labels, ["X", "A", "Y", "LAST"]);
    // An item that comes back is a new one: it enters, as the copy goes on leaving.
    assert!(bench.has("one:x") && !bench.has("one:b"));
}

/// What's leaving in a node that goes or moves stays over that node, and under what's after it.
#[test]
fn a_departure_goes_with_what_it_was_in() {
    let mut bench = Bench::new(
        r#"data { list: [ { key: a, some: true }, { key: b }, { key: c } ]; all: true }
        style s { leave { opacity: 0 } }
        if all { column all { style: s
            for one in list {
                row one { style: s; if one.some { text "IN" { style: s } } }
            }
        } }
        row last"#,
    );
    let write = |bench: &mut Bench, items: &[(&str, bool)]| {
        let mut list = bench.ui.list("list");
        for (key, some) in items {
            list.item(*key).set("some", *some);
        }
        drop(list);
        bench.step();
        check(&bench.ui.0);
    };
    write(&mut bench, &[("a", true), ("b", false), ("c", true)]);
    assert_eq!(gone(&bench), "IN<c");
    // `b` is last now, and its copy is in it still, not before `c`.
    write(&mut bench, &[("c", true), ("a", true), ("b", false)]);
    assert_eq!(gone(&bench), "IN<last");
    write(&mut bench, &[("b", false), ("c", true), ("a", true)]);
    assert_eq!(gone(&bench), "IN<c");
    // `b` goes, and its copy is under the one that left first.
    write(&mut bench, &[("c", true), ("a", true)]);
    assert_eq!(gone(&bench), "<c IN<c");
    bench.ui.set("all", false);
    bench.step();
    check(&bench.ui.0);
    let tops: Vec<_> = (bench.ui.0.departures.iter())
        .map(|one| bench.ui.0.leaving.nodes[one.first as usize].kind)
        .collect();
    assert_eq!(tops, [Kind::Column, Kind::Row, Kind::Text]);
    assert_eq!(gone(&bench), "ININ<last <last IN<last");
}

/// What ended is dropped, wherever it is among the rest, and the rest is as it was.
#[test]
fn sweeping_closes_the_gaps() {
    let file = r#"
        data { list: [ { key: a, label: "" } ] }
        style s { leave { opacity: 0 } }
        for one in list { column one { style: s; highlight: MenuHighlight
            button go "{one.label}" { text "in" } } }"#;
    for done in 0..32_u32 {
        let mut bench = Bench::new(file);
        write(&mut bench, &["a", "b", "c", "d", "e"]);
        bench.step();
        bench.ui.0.departures.clear();
        for at in 0..bench.ui.0.tree.nodes.len() {
            let tree = &mut bench.ui.0.tree;
            let text = text_of(tree, &tree.nodes[at]).to_owned();
            tree.wrapped.push_str(&text);
            let end = tree.wrapped.len() as u32;
            tree.lines[at] = Some(end - text.len() as u32..end);
            tree.glide[at].x = at as f32;
        }
        write(&mut bench, &["c"]);
        bench.follow();
        write(&mut bench, &[]);
        bench.follow();
        let known = |bench: &Bench| {
            let ui = &bench.ui.0;
            let departures = ui.departures.iter().map(|departure| {
                let nodes = departure.first..departure.end;
                let node = |at: u32| {
                    let (tree, at) = (&ui.leaving, at as usize);
                    let node = &tree.nodes[at];
                    // A rebuild keeps those of texts.
                    let lines = tree.lines[at].clone().unwrap_or_default();
                    let control = node.control.map(|at| at - departure.first);
                    let role = match node.role {
                        Role::Highlight(which) => {
                            let highlight = tree.highlights[which as usize];
                            assert_eq!(highlight.node as usize, at);
                            format!("highlight of {}", highlight.of - departure.first)
                        }
                        role => format!("{role:?}"),
                    };
                    format!(
                        "{} {} {} {control:?} {role}",
                        text_of(tree, node),
                        &tree.wrapped[lines.start as usize..lines.end as usize],
                        tree.glide[at].x,
                    )
                };
                nodes.map(node).collect::<Vec<_>>().join("\n")
            });
            departures.collect::<Vec<_>>()
        };
        let before = known(&bench);
        assert_eq!(before.len(), 5);
        let departures = bench.ui.0.departures.iter_mut().enumerate();
        departures.for_each(|(at, departure)| departure.done = done & 1 << at != 0);
        let kept = before
            .iter()
            .enumerate()
            .filter(|(at, _)| done & 1 << at == 0);
        let kept: Vec<_> = kept.map(|(_, known)| known.clone()).collect();
        sweep(&mut bench.ui.0);
        check(&bench.ui.0);
        assert_eq!(known(&bench), kept, "{done:b}");
    }
}

/// A file typed in, and texts of every length put over each other: each stays what was last put,
/// and the buffer within a few times what's shown.
#[test]
fn a_text_put_over_and_over_takes_no_more_room() {
    let mut bench = Bench::new(
        "data { word: \"\" }\ntext \"{word}\"\nfield a\nfield b\nstepper c { options: [\"{word}\"] }",
    );
    let labels = [bench.at("a"), bench.at("b")].map(|at| {
        let nodes = &bench.ui.0.tree.nodes;
        let label = |at: &u32| nodes[*at as usize].role == Role::Part(Part::Label, 0);
        (at..).find(label).expect("a field's text")
    });
    let letters = ["a", "é", "木", "🜁"];
    for step in 0..5000_usize {
        let text = letters[step % 4].repeat(step * 7 % 31);
        put_text(&mut bench.ui.0, labels[step % 2], &text);
        if step % 5 == 0 {
            bench.ui.set("word", &text);
            bench.follow();
        }
        let ui = &bench.ui.0;
        assert_eq!(
            text_of(&ui.tree, &ui.tree.nodes[labels[step % 2] as usize]),
            text
        );
        assert!(ui.tree.text.len() < 5000, "{}", ui.tree.text.len());
        check(ui);
    }
    let (texts, at) = (bench.ui.0.texts, labels[0]);
    let text = text_of(&bench.ui.0.tree, &bench.ui.0.tree.nodes[at as usize]).to_owned();
    bench.ui.0.dirty = Dirty::NONE;
    put_text(&mut bench.ui.0, at, &text);
    assert_eq!((bench.ui.0.texts, bench.ui.0.dirty), (texts, Dirty::NONE));
}

/// Versions of texts go round instead of ending the game, and never to 0.
#[test]
fn texts_outlast_their_numbers() {
    let mut bench = Bench::new("data { n: 0 }\ntext t \"{n}\"");
    bench.ui.0.texts = u32::MAX;
    bench.ui.set("n", 1);
    bench.step();
    assert_eq!(bench.node("t").text_version, 1);
}

/// A thousand frames of 60 values that change, their texts' lengths too, allocate nothing. Neither
/// does a list written again with its keys, or code that sets what nothing reads.
#[test]
fn values_that_change_allocate_nothing() {
    let mut file =
        String::from("data { unread: 0; list: [ { key: 0, label: \"\", part: 0, on: false } ]\n");
    for at in 0..60 {
        file += &match at % 4 {
            0 => format!("v{at}: 0\n"),
            1 => format!("v{at}: \"\"\n"),
            2 => format!("v{at}: false\n"),
            _ => format!("v{at}: #ffffff\n"),
        };
    }
    file += "}\nstyle up { text.case: upper; on { text.case: lower } }\n";
    for at in 0..60 {
        file += &match at % 4 {
            0 => format!(
                "text t{at} \"GOLD {{v{at}}}\" {{ style: up }}\nbar b{at} {{ value: {{v{at}}} }}\n"
            ),
            1 => format!(
                "button t{at} \"{{v{at}}}\" {{ style: up }}\nstepper s{at} {{ text: \"{{v{at}}}\" }}\n"
            ),
            2 => format!("toggle t{at} \"on\" {{ on: {{v{at}}}; style: up; show: {{v{at}}} }}\n"),
            _ => format!("row t{at} {{ fill: {{v{at}}} }}\n"),
        };
    }
    file += "for one in list { slider one { value: {one.part}; text \"{one.label}\"
             toggle on { on: {one.on} } } }";
    let mut bench = Bench::new(&file);
    let names: Vec<String> = (0..60).map(|at| format!("v{at}")).collect();
    let words: Vec<String> = (0..7).map(|at| "wörd ".repeat(at)).collect();
    let mut run = |step: usize| {
        for (at, name) in names.iter().enumerate() {
            match at % 8 {
                0 => bench.ui.set(name, step * at % 1001),
                1 => bench.ui.set(name, &words[(step + at) % 7]),
                2 | 6 => bench.ui.set(name, (step + at).is_multiple_of(3)),
                4 => bench.ui.set(name, step as f64 / 100.0),
                5 => bench
                    .ui
                    .set_fmt(name, format_args!("{:>1$}", step, (step + at) % 30)),
                _ => bench.ui.set(name, Vec4::splat((step % 9) as f32)),
            }
        }
        bench.ui.set("unread", step);
        let mut list = bench.ui.list("list");
        for key in 0..30_usize {
            let item = list.item(key).set("label", &words[(step * key) % 7]);
            item.set("part", (step % 100) as f32 / 100.0)
                .set("on", step.is_multiple_of(2));
        }
        drop(list);
        let (ui, library, host) = (&mut bench.ui.0, &bench.library, &mut bench.host);
        frame(library, host, |frame| {
            if ui.model.stale() {
                build(ui, frame);
            }
            rebind(ui, frame);
            assert!(!ui.stale);
            let model = mem::take(&mut ui.model);
            ui.style_all(&model);
            ui.model = model;
            recase(ui);
            sweep(ui);
            ui.pulses.clear();
        });
    };
    (0..60).for_each(&mut run);
    let (allocations, ()) = counted(|| (60..1060).for_each(&mut run));
    assert_eq!(allocations, 0);
}

/// A rebuild into buffers that have grown allocates only new names, and a kept node's isn't.
#[test]
fn a_rebuild_keeps_its_room() {
    let mut bench = Bench::new(LIST);
    let keys = ["a", "b", "c", "d", "e", "f", "g"];
    write(&mut bench, &keys);
    (0..3).for_each(|_| bench.step());
    let mut rebuild = || {
        bench.ui.0.stale = true;
        let (ui, library, host) = (&mut bench.ui.0, &bench.library, &mut bench.host);
        frame(library, host, |frame| super::rebuild(ui, frame));
    };
    (0..4).for_each(|_| rebuild());
    assert_eq!(counted(|| (0..10).for_each(|_| rebuild())).0, 0);
}

#[test]
fn a_row_leaving_a_scrolled_list_stays_where_it_was() {
    let mut bench = Bench::new(
        r#"data { list: [ { key: 0 } ] }
        style s { leave { opacity: 0 } }
        scroll all { width: 200; height: 100; fade: 20; anchor: start start
            for one in list { row one { style: s; width: 50; height: 30; fill: #ffffff } } }"#,
    );
    let write = |bench: &mut Bench, skip: u32| {
        let mut list = bench.ui.list("list");
        for key in 0..20_u32 {
            if key != skip {
                list.item(key);
            }
        }
        drop(list);
        bench.step();
    };
    write(&mut bench, 99);
    let at = bench.at("all") as usize;
    if let Widget::Scroll { at, to, .. } = &mut bench.ui.0.tree.nodes[at].widget {
        (*at, *to) = (100.0, 100.0);
    }
    let draw = |bench: &mut Bench| {
        let ui = &mut bench.ui.0;
        sweep(ui);
        crate::layout::lay_out(&mut ui.tree, &mut bench.host, Vec2::new(1920.0, 1080.0));
        crate::layout::settle(&mut ui.tree, 1.0);
        crate::layout::settle(&mut ui.leaving, 1.0);
    };
    draw(&mut bench);
    let one = bench.at("one:4") as usize;
    let (rect, clip) = (bench.ui.0.tree.rects[one], bench.ui.0.tree.clips[one]);
    write(&mut bench, 4);
    draw(&mut bench);
    let ui = &bench.ui.0;
    assert_eq!(ui.departures.len(), 1);
    assert_eq!((ui.leaving.rects[0], ui.leaving.clips[0]), (rect, clip));
    // Twice built before it's drawn.
    write(&mut bench, 5);
    let one = bench.at("one:6") as usize;
    let rect = bench.ui.0.tree.rects[one];
    write(&mut bench, 6);
    draw(&mut bench);
    let ui = &bench.ui.0;
    assert_eq!(ui.leaving.rects.last(), Some(&rect));
}
