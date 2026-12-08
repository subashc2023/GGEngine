//! The language from outside: what loads, what's refused and where, and what a change keeps.
//!
//! A refusal's test marks the offending word in its file's text with `«` and `»`. The diagnostic
//! must be at that line and column.

use std::collections::HashMap;

use gg_ui::{AssetKind, DEFAULT_THEME, Diagnostic, LIBRARY, Library, Source, Ui, key_of};

/// The plan's examples, and a shop written from the reference alone.
const FILES: [(&str, &str); 4] = [
    ("menu.ui", include_str!("files/menu.ui")),
    ("settings.ui", include_str!("files/settings.ui")),
    ("hud.ui", include_str!("files/hud.ui")),
    ("shop.ui", include_str!("files/shop.ui")),
];

const BRUTAL: &str = include_str!("files/brutal.theme");

/// Files by path, for `use`.
#[derive(Default)]
struct Files(HashMap<&'static str, &'static str>);

impl Source for Files {
    fn read(&mut self, path: &str) -> Result<String, String> {
        let found = self.0.get(path).map(|text| (*text).to_owned());
        found.ok_or_else(|| "no such file".to_owned())
    }
}

fn none() -> Files {
    Files::default()
}

/// `marked` without its marks, and the line and column of each mark's start.
fn unmark(marked: &str) -> (String, Vec<(u32, u32)>) {
    let mut text = String::new();
    let mut places = Vec::new();
    let (mut line, mut column) = (1, 1);
    for c in marked.chars() {
        match c {
            '«' => places.push((line, column)),
            '»' => {}
            _ => {
                text.push(c);
                (line, column) = match c {
                    '\n' => (line + 1, 1),
                    _ => (line, column + 1),
                };
            }
        }
    }
    (text, places)
}

fn said(found: &[Diagnostic]) -> String {
    let found: Vec<String> = found.iter().map(ToString::to_string).collect();
    found.join("\n")
}

/// Checks that `marked` is refused with `code` at each mark, and nothing else, and that the first
/// message has `says` in it.
#[track_caller]
fn refused(marked: &str, code: &str, says: &str) {
    let (text, places) = unmark(marked);
    let found = Library::new().load("test.ui", &text, &mut none());
    let found = found.expect_err("a fault");
    let at: Vec<_> = found
        .iter()
        .map(|one| (one.code, one.line, one.column))
        .collect();
    let wanted: Vec<_> = places
        .iter()
        .map(|&(line, column)| (code, line, column))
        .collect();
    assert_eq!(at, wanted, "\n{text}\n{}", said(&found));
    assert!(
        found[0].message.contains(says),
        "{says:?} isn't in: {}",
        said(&found)
    );
}

#[track_caller]
fn loads(text: &str) -> Library {
    let mut library = Library::new();
    if let Err(found) = library.load("test.ui", text, &mut none()) {
        panic!("{}\n{text}", said(&found));
    }
    library
}

// --- what loads ---

#[test]
fn each_example_loads_in_both_themes() {
    for theme in [None, Some(("ui/brutal.theme", BRUTAL))] {
        let mut library = Library::new();
        library.set_theme(theme).expect("the theme");
        assert_eq!(library.theme(), theme.map(|(path, _)| path));
        for (path, text) in FILES {
            let file = library.load(path, text, &mut none());
            let file = file.unwrap_or_else(|found| panic!("{}", said(&found)));
            assert_eq!(library.file(path), Some(file));
            assert_eq!(library.path(file), path);
        }
    }
}

/// Every example of the reference, the crate's root doc, is a file or a theme that loads.
#[test]
fn the_reference_s_examples_load() {
    let docs = include_str!("../src/lib.rs");
    let (mut block, mut kind, mut tried) = (String::new(), "", 0);
    for line in docs.lines().filter_map(|line| line.strip_prefix("//!")) {
        let line = line.strip_prefix(' ').unwrap_or(line);
        match line.strip_prefix("```") {
            Some(opens) if kind.is_empty() => kind = if opens.is_empty() { "rust" } else { opens },
            Some(_) => {
                match kind {
                    // The default theme's, which rustdoc puts in.
                    _ if block.is_empty() => {}
                    "ui" => drop(loads(&block)),
                    "theme" => {
                        let set = Library::new().set_theme(Some(("doc.theme", &block)));
                        set.unwrap_or_else(|found| panic!("{}", said(&found)));
                    }
                    _ => tried -= 1,
                }
                (kind, tried) = ("", tried + 1);
                block.clear();
            }
            None if !kind.is_empty() => {
                block.push_str(line);
                block.push('\n');
            }
            None => {}
        }
    }
    assert!(tried >= 7, "{tried} examples");
}

/// The host loads what `assets` lists: what styles in use name, and what data shows by default.
#[test]
fn a_file_lists_the_assets_it_names() {
    let library = loads(
        "data { icon: image \"ui/a.png\"; slots: [ { key: 1, icon: \"ui/b.png\" }, { key: 2 } ] }
         style mark { text.font: \"fonts/x.ttf\"; sound.press: gg:go; fill: image \"ui/c.png\" }
         component Icon(name) { image { source: {name} } }
         button go { style: mark }
         Icon { name: \"ui/d.png\" }
         for slot in slots { image { source: {slot.icon} } }",
    );
    let file = library.file("test.ui").expect("the file");
    let mut assets: Vec<_> = library.assets(file).collect();
    assets.sort_unstable();
    let wanted = [
        (AssetKind::Font, "fonts/x.ttf"),
        (AssetKind::Font, "inter"),
        (AssetKind::Image, "ui/a.png"),
        (AssetKind::Image, "ui/b.png"),
        (AssetKind::Image, "ui/c.png"),
        (AssetKind::Image, "ui/d.png"),
        (AssetKind::Sound, "gg:go"),
    ];
    assert_eq!(assets, wanted);
}

/// Separators, comments, line ends, a byte order mark and braces in strings.
#[test]
fn statements_end_at_lines_semicolons_and_braces() {
    loads(
        "\u{feff}// first\r\nrow { gap: 8; padding: 4 // the rest\r\n  text \"{{not data}}\" } \
         stack { }\n\n;;\ncolumn a {}\nwasd:true",
    );
}

#[test]
fn a_key_follows_the_colon_of_a_name() {
    assert_eq!(key_of("row:vsync"), Some("vsync"));
    assert_eq!(key_of("row:a:b"), Some("a:b"));
    assert_eq!(key_of("row"), None);
}

// --- what's refused ---

#[test]
fn text_that_is_not_the_language_is_refused() {
    let syntax = [
        (
            "row { gap: 8 «height»: 30 }",
            "a new line or `;` goes before `height`",
        ),
        ("row { gap: 8«,» padding: 4 }", "not `,`"),
        ("row { «gap» 8 }", "`gap: …`"),
        ("row «gap»: 8", "`row { gap: … }`"),
        ("row { gap: «}»", "a value goes here"),
        ("row { gap: 8 «+» 4 }", "no arithmetic"),
        ("row { width: $space.m «@» 0.5 }", "no space"),
        ("row\n«{» gap: 8 }", "on the line of what it opens"),
        ("«}»\nrow", "closes nothing"),
        ("text «'»hi'", "double quotes"),
        ("«/»* a comment */ row", "starts with `//`"),
        ("text t «\"»open\nrow", "isn't closed"),
        ("text \"a«\\»t\"", "escapes only"),
        ("text \"a «{»b\"", "Write `{{`"),
        ("text \"{«»}\"", "`{gold}`"),
        ("data { a: 1 }\ntext \"{«a > 1»}\"", "Use `if`"),
        ("data { a: true }\nrow { show: {a «&»& a} }", "one test"),
        ("data { a: 1 }\nrow { show: {a «+» 1} }", "no arithmetic"),
        ("data { a: 1 }\nrow { show: {a «=» 1} }", "`==`"),
        ("data { a: 1 }\nrow { opacity: {a«:»%} }", "in a string"),
        (
            "data { a: 1 }\nrow { show: {«1» < a} }",
            "starts with a name",
        ),
        ("data { a: true }\n«if» {a} { row }", "without braces"),
        (
            "data { a: [ { key: 1 } ] }\nfor b «in» {a} { row }",
            "without braces",
        ),
        ("«else» { row }", "follows no `if`"),
        ("«slot»", "goes in a component"),
        ("row { «style» a { gap: 1 } }", "outside every node"),
        ("component A «{» row }", "parentheses go here"),
        ("component A(b«:» 1) { row }", "follows `=`"),
        ("component A() { «gap»: 8 }", "only nodes"),
        ("row { «..a» }", "in one's braces"),
        ("data { «{» }", "names with their defaults"),
        ("data { a: [ «1» ] }", "`{ key: 1, count: 3 }`"),
        (
            "style a { focus { «hover» { gap: 1 } } }",
            "only properties",
        ),
        ("style a { «pulse» { opacity: 1 } }", "names its event"),
    ];
    for (marked, says) in syntax {
        refused(marked, "ui.syntax", says);
    }
}

/// The brace told of is the one whose block ends at the wrong indentation, not the file's last.
#[test]
fn a_brace_left_open_is_told_where_it_opens() {
    refused("column a «{»\n    row b", "ui.syntax", "isn't closed");
    refused(
        "column a {\n    row b «{»\n        text \"x\"\n    text \"y\"\n}\nrow c\n",
        "ui.syntax",
        "isn't closed",
    );
}

#[test]
fn the_old_format_is_named() {
    refused("// a HUD\n«(»\n    nodes: [],\n)", "ui.old_format", "gg-ui");
}

#[test]
fn names_that_cannot_be_are_refused() {
    let long = format!("row «{}»", "a".repeat(65));
    for (marked, says) in [
        ("row «a.b»", "ASCII letters"),
        ("row «é»", "ASCII letters"),
        ("row «2»", "starts with a letter"),
        ("component «card»() { row }", "capital"),
        ("«button» { gap: 8 }", "`button play`"),
        ("row { flag «focus»: true }", "already"),
        ("data { «true»: 1 }", "is a value"),
        ("component A() { button \"A\" }\n«A»", "`A play { … }`"),
        ("component A() { row { «button» \"A\" } }", "`button play`"),
        (&long, "64 bytes"),
    ] {
        refused(marked, "ui.bad_name", says);
    }
}

#[test]
fn names_given_twice_are_refused() {
    for (marked, says) in [
        ("row a\nrow «a»", "on line 1"),
        ("row a\ncolumn { row { row «a» } }", "on line 1"),
        ("style a { gap: 1 }\nstyle «a» { gap: 2 }", "on line 1"),
        (
            "component A() { row }\ncomponent «A»() { row }",
            "on line 1",
        ),
        ("component A(b, «b») { row }", "two parameters `b`"),
        ("data { a: 1; «a»: 2 }", "twice"),
        ("data { a: [ { key: 1, b: 2, «b»: 3 } ] }", "twice"),
        ("row { gap: 8\n«gap»: 9 }", "line 1"),
        ("style a { focus { gap: 1 }\n«focus» { gap: 2 } }", "line 1"),
        (
            "data { b: true }\nrow { flag a: {b}; flag «a»: {b} }",
            "twice",
        ),
        ("data { b: true }\nrow a\nif b { row «a» }", "on line 2"),
        (
            "component A() { row { row b } }\nA\n«A»",
            "name the instances",
        ),
        // What's in an instance's braces is its user's to name.
        (
            "component A() { stack { slot } }\nA { row a }\nA { row «a» }",
            "on line 2",
        ),
        (
            "data { l: [ { key: 1 } ] }\nfor i in l { row a }\nfor i in l { row «a» }",
            "on line 2",
        ),
    ] {
        refused(marked, "ui.duplicate_name", says);
    }
    // Nodes that aren't there at once, or that an instance or an item names.
    loads(
        "data { b: true; l: [ { key: 1 } ]; m: [ { key: 2 } ] }
         if b { row a } else { row a }
         if b { row c }
         if !b { row c }
         component A() { row { row b } }
         A one
         A two
         row d
         for i in l { row d }
         for i in m { row d }",
    );
}

#[test]
fn what_is_not_there_is_named_with_what_is_like_it() {
    let cases = [
        ("«buton» play", "ui.no_kind", "did you mean `button`?"),
        (
            "«panel» { gap: 8 }",
            "ui.no_kind",
            "a `stack` with a `fill`",
        ),
        ("«list» a", "ui.no_kind", "a `scroll`"),
        ("«wibble»", "ui.no_kind", "the kinds are row, column"),
        (
            "row { «widht»: 24 }",
            "ui.bad_property",
            "did you mean `width`?",
        ),
        (
            "row { «background»: #fff }",
            "ui.bad_property",
            "its `fill`",
        ),
        (
            "style a { «text.colour»: #fff }",
            "ui.bad_property",
            "did you mean `text.color`?",
        ),
        (
            "style a { «foucs» { gap: 8 } }",
            "ui.bad_property",
            "did you mean `focus`?",
        ),
        (
            "style a { «pressed» { gap: 8 } }",
            "ui.bad_property",
            "did you mean `press`?",
        ),
        (
            "data { h: 1 }\nstyle a { «lwo» { gap: 8 } }\nrow { style: a; flag low: {h < 1} }",
            "ui.bad_property",
            "did you mean `low`?",
        ),
        (
            "style a { part «knbo» { gap: 8 } }",
            "ui.bad_property",
            "did you mean `knob`?",
        ),
        (
            "style a { pulse «pres» { opacity: 1 } }",
            "ui.bad_property",
            "did you mean `press`?",
        ),
        (
            "style a { «sound.pres»: gg:a }",
            "ui.bad_property",
            "did you mean `sound.press`?",
        ),
        (
            "style a { «transition.ofset»: none }",
            "ui.bad_property",
            "did you mean `offset`?",
        ),
        (
            "row { fill: «$color.acent» }",
            "ui.no_token",
            "did you mean `color.accent`?",
        ),
        (
            "style a { fill: «$color.acent»@0.5 }",
            "ui.no_token",
            "did you mean `color.accent`?",
        ),
        (
            "text t \"x\" { style: «tilte» }",
            "ui.no_style",
            "did you mean `title`?",
        ),
        (
            "style a: «tilte» { gap: 1 }",
            "ui.no_style",
            "did you mean `title`?",
        ),
        ("«Footr»", "ui.no_component", "did you mean `Footer`?"),
        ("«Row»", "ui.no_component", "`row`"),
        (
            "column { highlight: «MenuHighlit» }",
            "ui.no_component",
            "did you mean `MenuHighlight`?",
        ),
        ("use «\"ui/common.ui\"»", "ui.no_file", "no such file"),
        (
            "use «\"../common.ui\"»",
            "ui.no_file",
            "from the asset root",
        ),
        (
            "focus: «paly»\nbutton play",
            "ui.no_node",
            "did you mean `play`?",
        ),
        ("focus: «a»\nrow a", "ui.no_node", "no button or widget"),
        (
            "row { focus: group first «b»; button a }",
            "ui.no_node",
            "no button or widget",
        ),
        (
            "data { l: [ { key: 1 } ] }\nfocus: «a»\nfor i in l { button a }",
            "ui.no_node",
            "`a:1`",
        ),
        (
            "data { gold: 1 }\ntext \"{«glod»}\"",
            "ui.no_data",
            "did you mean `gold`?",
        ),
        ("text \"{«gold»}\"", "ui.no_data", "`gold: 0`"),
        (
            "data { tab: \"a\" }\nrow { show: {tab == «audio»} }",
            "ui.no_data",
            "`\"audio\"`",
        ),
        (
            "row { for a in «slots» { row } }",
            "ui.no_data",
            "declare it",
        ),
        (
            "data { l: [ { key: 1, count: 2 } ] }\nfor i in l { text \"{«i.cuont»}\" }",
            "ui.no_data",
            "did you mean `count`?",
        ),
        (
            "data { l: [] }\nfor i in l { text \"{«i.count»}\" }",
            "ui.no_data",
            "shows no item",
        ),
        ("text \"{«i.count»}\"", "ui.no_data", "no item here"),
        (
            "data { l: [ { key: 1, a: 2 }, { key: 2, «b»: 3 } ] }",
            "ui.no_data",
            "names every field",
        ),
        (
            "data { gold: 1 }\ncomponent A(b) { text \"{b} {«gold»}\" }",
            "ui.no_data",
            "reads only its parameters",
        ),
    ];
    for (marked, code, says) in cases {
        refused(marked, code, says);
    }
}

#[test]
fn properties_on_the_wrong_thing_are_refused() {
    for (marked, says) in [
        (
            "column { «fade»: 8 }",
            "goes on a `scroll`, not on a `column`",
        ),
        ("stack { «gap»: 8 }", "over one another"),
        ("text t \"x\" { «align»: center }", "`text.align`"),
        ("column { «text.color»: #fff }", "set it on them"),
        ("spacer { «width»: 8 }", "`spacer 24`"),
        ("row { «transition»: none }", "goes in a style"),
        ("row { «focus» { gap: 8 } }", "goes in a style"),
        ("style a { «wrap»: true }", "goes on a node"),
        ("style a { «motion»: none }", "`transition`"),
        ("style a { enter { «width»: 8 } }", "doesn't move"),
        ("style a { enter { «sweep»: 1 } }", "in a `pulse`"),
        ("style a { «transition.width»: none }", "doesn't move"),
        ("«gap»: 8", "`focus` and `wasd`"),
        ("text t \"x\" { «row» }", "holds no nodes"),
        ("row «\"x\"»", "put a `text` by it"),
        ("image «\"a.png\"» { source: \"a.png\" }", "its `source`"),
        ("«image»", "needs its `source`"),
        ("«bar»", "needs its `value`"),
        ("«text»", "needs its string"),
        ("«dropdown» d", "needs its `options`"),
        ("«prompt»", "`control`"),
        ("text t \"x\" { «text»: \"y\" }", "follows its name"),
    ] {
        refused(marked, "ui.bad_property", says);
    }
}

#[test]
fn values_of_the_wrong_form_or_out_of_range_are_refused() {
    for (marked, says) in [
        ("row { width: «wide» }", "`fit`, `fill`"),
        ("row { width: «24px» }", "canvas units"),
        ("row { width: «101%» }", "from 0 to 100"),
        ("row { gap: «50%» }", "takes a length"),
        ("row { gap: «-8» }", "from 0 to 1000000"),
        ("row { gap: 8 «9» }", "a part too many"),
        ("row { padding: «1 2 3» }", "four for left"),
        ("row { padding: 1 2 3 4 «5» }", "a part too many"),
        ("row { align: «left» }", "`left`, which is `start` here"),
        ("row { border: «2» }", "a width and a color"),
        ("row { fill: «#12345» }", "isn't a color"),
        ("row { fill: #fff@«2» }", "from 0 to 1"),
        ("row { fill: «$space.m» }", "`$space.m`, the number 20"),
        ("row { gap: «$space.m@0.5» }", "a color's alpha"),
        ("row { opacity: «1.5» }", "from 0 to 1"),
        (
            "text t \"x\" { text.outline: «0.2» #000 }",
            "from 0 to 0.08",
        ),
        ("text t \"x\" { text.size: «2em» }", "in canvas units"),
        ("text t \"x\" { lines: «0» }", "from 1 to 1000"),
        ("style a { transition: «fast» }", "`spring 22`"),
        ("style a { transition: ease «200ms» }", "`0.2`"),
        ("style a { transition: ease 1 «bounce» }", "arrive"),
        (
            "data { a: 1 }\nstyle a { gap: «{a}» }",
            "a style reads no data",
        ),
        ("data { a: 1 }\ntext \"{a:«2f»}\"", "isn't a format"),
        ("data { a: «1 2» }", "a default is"),
        ("data { a: «\"{b}\"» }", "reads nothing"),
        ("data { a: [ «{» b: 1 } ] }", "needs a `key`"),
        ("data { a: [ { key: «1.5» } ] }", "a whole number"),
        ("button a { style: «\"b\"» }", "a style's name"),
        ("slider a { min: 2; max: «1» }", "above its `min`"),
        ("slider a { value: «2» }", "from 0 to 1"),
        ("stepper a { options: «[]» }", "from 1 to 256"),
        ("stepper a { options: [\"x\"]; choice: «1» }", "from 0 to 0"),
        ("prompt { control: «jump» }", "an `action`"),
        ("column { focus: «first» a }", "`group`"),
        (
            "component A() { row\nrow }\ncolumn { highlight: «A» }",
            "one node",
        ),
        (
            "component A() { «button» b }\ncolumn { highlight: A }",
            "no input",
        ),
    ] {
        refused(marked, "ui.bad_value", says);
    }
}

#[test]
fn parameters_are_checked_where_they_are_given() {
    for (marked, says) in [
        ("component A(b, c) { row }\n«A» { b: 1 }", "needs `c`"),
        (
            "component A(label) { row }\nA { label: 1; «lable»: 2 }",
            "did you mean `label`?",
        ),
        (
            "component A(b) { row }\nA { b: 1; «width»: 2 }",
            "in a `stack`",
        ),
        ("component A() { row }\nA { «row» }", "no `slot`"),
        ("component A(b) { row }\nA «\"x\"» { b: 1 }", "no string"),
        (
            "data { l: [ { key: 1, b: 2 } ] }\ncomponent A(b, c) { row }\n\
             for i in l { «A» { ..i } }",
            "needs `c`",
        ),
    ] {
        refused(marked, "ui.bad_param", says);
    }
}

/// What's wrong with a parameter's type is told where it's given, not in the component.
#[test]
fn data_of_the_wrong_type_is_refused() {
    for (marked, says) in [
        ("data { a: 1 }\nrow { show: «{a}» }", "`{gold > 0}`"),
        ("data { a: true }\nrow { gap: «{a}» }", "a flag"),
        ("data { a: 1 }\nrow { fill: «{a}» }", "a number"),
        ("data { a: 1 }\nrow { show: {!«a»} }", "turns a flag round"),
        (
            "data { a: 1 }\nrow { show: {a == «\"x\"»} }",
            "compared with text",
        ),
        (
            "data { a: \"x\" }\nrow { show: {a < «2»} }",
            "compare numbers",
        ),
        ("data { a: \"x\" }\ntext \"{«a»:%}\"", "for numbers"),
        ("data { a: 1 }\ntext \"{«a»:upper}\"", "for text"),
        ("data { a: #fff }\ntext \"{«a»}\"", "numbers and text"),
        ("data { a: 1 }\nif «a» { row }", "`if a > 0 {`"),
        ("data { a: 1 }\nfor b in «a» { row }", "goes through a list"),
        (
            "data { l: [ { key: 1 } ] }\nfor i in l { text \"{«i»}\" }",
            "`{i.key}`",
        ),
        (
            "data { l: [ { key: 1 }, { key: «b» } ] }",
            "all numbers or all names",
        ),
        (
            "data { l: [ { key: 1, a: 2 }, { key: 2, a: «b» } ] }",
            "a number in the list's first",
        ),
        (
            "component A(b = 0) { row }\nA { b: «\"x\"» }",
            "as its default says",
        ),
        (
            "component A(b) { row { show: {b == \"x\"} } }\nA { b: «3» }",
            "compared with text",
        ),
        (
            "component A(b) { row { gap: {b} } }\nA { b: «#fff» }",
            "`A` gives its `b`",
        ),
        (
            "component A(b) { for i in b { row } }\nA { b: «3» }",
            "goes through a list",
        ),
        (
            "data { c: \"x\" }\ncomponent A(b) { row { show: {b == \"x\"} } }\n\
             A { b: «\"{c}!\"» }",
            "in pieces",
        ),
    ] {
        refused(marked, "ui.wrong_type", says);
    }
}

#[test]
fn what_comes_back_to_itself_is_refused() {
    for (marked, says) in [
        ("style a: «a» { gap: 1 }", "extends itself"),
        (
            "style a: b { gap: 1 }\nstyle b: «a» { gap: 1 }",
            "leads back",
        ),
        ("component A() { row { «A» } }", "holds itself"),
        (
            "component A() { B }\ncomponent B() { «A» }\nA",
            "holds itself",
        ),
        (
            "component A() { column { highlight: «A» } }",
            "holds itself",
        ),
    ] {
        refused(marked, "ui.cycle", says);
    }
    // A component in its own slot's children is no circle.
    loads("component Card() { stack { slot } }\nCard { Card { Card { row } } }");
}

#[test]
fn a_for_in_a_for_is_refused() {
    let data = "data { l: [ { key: 1 } ]; m: [ { key: 1 } ] }\n";
    let marked = format!("{data}for a in l {{ «for» b in m {{ row }} }}");
    refused(&marked, "ui.syntax", "flatten");
    let marked = format!(
        "{data}component A(c) {{ «for» b in c {{ row }} }}\nfor a in l {{ A {{ c: {{m}} }} }}"
    );
    refused(&marked, "ui.syntax", "flatten");
    refused(
        "data { l: [ { key: 1 }, { key: «1» } ] }",
        "ui.duplicate_key",
        "its own",
    );
}

/// One load tells of every fault, in order, and none that only follows from another.
#[test]
fn several_faults_are_told_at_once() {
    let (text, places) = unmark(
        "data { gold: 0; health: «#nope» }
         style card { «paddin»: 8; fill: «$color.surfac» }
         column {
             «gapp»: 8
             text \"{«glod»}\" { style: «crad» }
             bar { value: {health} }
         }",
    );
    let found = Library::new()
        .load("test.ui", &text, &mut none())
        .expect_err("faults");
    let told: Vec<_> = found.iter().map(|one| (one.line, one.column)).collect();
    // The default can't be read, so what depends on names waits until it can.
    let wanted: Vec<_> = places[..4].to_vec();
    assert_eq!(told, wanted, "{}", said(&found));
    let text = text.replace("#nope", "1");
    let found = Library::new()
        .load("test.ui", &text, &mut none())
        .expect_err("faults");
    assert_eq!(found.len(), 5, "{}", said(&found));
    let shown = found[0].to_string();
    assert!(
        shown.starts_with("test.ui:2:23: [ui.bad_property] "),
        "{shown}"
    );
}

// --- themes ---

/// A theme's token reaches the default's tokens that name it, and every file.
#[test]
fn a_theme_lies_over_the_default() {
    let mut library = Library::new();
    let theme = "own.a: $own.b\nown.b: $own.c\nown.c: 24\ncolor.accent: $color.danger\n";
    library
        .set_theme(Some(("a.theme", theme)))
        .expect("the theme");
    library
        .load(
            "a.ui",
            "row { gap: $own.a; fill: $color.accent }",
            &mut none(),
        )
        .expect("a file");
    // Without the theme, its own token is gone, so the theme stays.
    let found = library.set_theme(None).expect_err("a token missed");
    assert_eq!((found[0].code, &*found[0].file), ("ui.no_token", "a.ui"));
    assert_eq!(library.theme(), Some("a.theme"));
}

#[test]
fn a_theme_s_faults_are_told_where_they_are() {
    for (marked, code, says) in [
        // Told once, where it closes.
        ("a.b: $c\nc: «$a.b»", "ui.cycle", "leads back"),
        ("a: «$b»", "ui.no_token", "no theme gives"),
        (
            "a: «$color.acent»",
            "ui.no_token",
            "did you mean `color.accent`?",
        ),
        (
            "color.accent: «24»",
            "ui.bad_value",
            "a color in the default theme",
        ),
        ("motion.quick: «0.2»", "ui.bad_value", "a motion"),
        (
            "text.shadow.scene: «0 0 #000»",
            "ui.bad_value",
            "a number, then a number",
        ),
        // Told once, though several styles of the library read them.
        ("case.item: «up»", "ui.bad_value", "the word `up` (gg.ui:"),
        ("space.s: «-4»", "ui.bad_value", "from 0 to 1000000"),
        ("a: 1\n«a»: 2", "ui.duplicate_name", "on line 1"),
        ("«style» a { gap: 1 }", "ui.syntax", "only tokens"),
        ("a: «{»b}", "ui.bad_value", "reads no data"),
        ("«a/b»: 1", "ui.bad_name", "a token"),
    ] {
        let (text, places) = unmark(marked);
        let found = Library::new().set_theme(Some(("test.theme", &text)));
        let found = found.expect_err("a fault");
        let at: Vec<_> = found
            .iter()
            .map(|one| (one.code, one.line, one.column))
            .collect();
        let wanted: Vec<_> = places
            .iter()
            .map(|place| (code, place.0, place.1))
            .collect();
        assert_eq!(at, wanted, "{}", said(&found));
        assert!(found[0].message.contains(says), "{}", said(&found));
    }
}

// --- files together ---

fn shared() -> Files {
    Files(HashMap::from([
        (
            "ui/common.ui",
            "use \"ui/base.ui\"\nstyle card: base { gap: 4 }",
        ),
        (
            "ui/base.ui",
            "style base { gap: 2 }\ncomponent Box() { stack { slot } }",
        ),
        ("ui/round.ui", "use \"ui/other.ui\""),
        ("ui/other.ui", "use \"ui/round.ui\""),
        ("ui/bad.ui", "row { widht: 1 }"),
    ]))
}

#[test]
fn a_use_brings_in_what_its_file_holds() {
    let mut library = Library::new();
    let text = "use \"ui/common.ui\"\nrow { style: card }";
    let file = library.load("a.ui", text, &mut shared()).expect("the file");
    let reached: Vec<_> = library.reaches(file).collect();
    assert_eq!(reached, ["a.ui", "ui/common.ui", "ui/base.ui", LIBRARY]);
    // Not what that file uses.
    let text = "use \"ui/common.ui\"\nBox";
    let found = library
        .load("b.ui", text, &mut shared())
        .expect_err("not in scope");
    assert_eq!(found[0].code, "ui.no_component");
    let found = library.load("ui/round.ui", "use \"ui/other.ui\"", &mut shared());
    let found = found.expect_err("a circle");
    assert!(
        found.iter().all(|one| one.code == "ui.cycle"),
        "{}",
        said(&found)
    );
    let found = library
        .load("c.ui", "use \"ui/bad.ui\"", &mut shared())
        .expect_err("a fault");
    assert_eq!(
        (&*found[0].file, found[0].line, found[0].column),
        ("ui/bad.ui", 1, 7)
    );
}

/// A file that fails changes nothing. One that would break a file that uses it fails too.
#[test]
fn a_load_is_all_or_nothing() {
    let mut library = Library::new();
    let file = library
        .load("ui/common.ui", "style card { gap: 4 }", &mut none())
        .expect("one");
    let user = "use \"ui/common.ui\"\nrow { style: card }";
    library.load("a.ui", user, &mut none()).expect("its user");
    let before = library.revision();
    assert!(
        library
            .load("ui/common.ui", "style card {", &mut none())
            .is_err()
    );
    let found = library.load("ui/common.ui", "style crad { gap: 4 }", &mut none());
    let found = found.expect_err("its user breaks");
    assert_eq!(
        (&*found[0].file, found[0].code, found[0].line),
        ("a.ui", "ui.no_style", 2)
    );
    assert_eq!(library.revision(), before);
    let again = library.load("ui/common.ui", "style card { gap: 8 }", &mut none());
    assert_eq!(again, Ok(file));
    assert!(library.revision() > before);
}

#[test]
fn the_engine_s_own_files_can_be_replaced() {
    let mut library = Library::new();
    library
        .load("a.ui", "text t \"x\" { style: title }", &mut none())
        .expect("a file");
    let found = library
        .set_embedded(LIBRARY, "style other { gap: 1 }")
        .expect_err("its user");
    assert_eq!((&*found[0].file, found[0].code), ("a.ui", "ui.no_style"));
    library
        .set_embedded(LIBRARY, "style title { text.size: 8 }")
        .expect("a library");
    let found = library
        .set_embedded(DEFAULT_THEME, "a: 1")
        .expect_err("tokens missed");
    assert!(
        found.iter().all(|one| one.code == "ui.no_token"),
        "{}",
        said(&found)
    );
    let found = library
        .set_embedded("other.ui", "")
        .expect_err("not embedded");
    assert_eq!(found[0].to_string().split(' ').nth(1), Some("[ui.no_file]"));
}

/// A UI of each example runs: it's made, set and updated before any later package does more.
#[test]
fn a_ui_takes_what_code_sets() {
    let mut library = Library::new();
    let file = library
        .load("hud.ui", FILES[2].1, &mut none())
        .expect("the HUD");
    let mut ui = Ui::new(&library, file, "hud");
    ui.set("gold", 12);
    ui.set("over", true);
    ui.set_fmt("wave", format_args!("{}", 3));
    {
        let mut slots = ui.list("slots");
        slots.item(1_u32).set("icon", "ui/axe.png").set("count", 2);
        slots.item("named").set_fmt("count", format_args!("{}", 1));
    }
    assert!(ui.showing() && !ui.wasd() && !ui.typing());
    assert_eq!(ui.rect("nothing"), None);
    assert_eq!(
        ui.focus("nothing").expect_err("no node").code(),
        "ui.no_node"
    );
}

// --- files that ask too much, or are broken ---

#[test]
fn a_file_has_limits_and_each_is_told() {
    let nested = |depth: usize| format!("{}{}", "row { ".repeat(depth), "}".repeat(depth));
    loads(&nested(64));
    let chain = |length: usize| {
        let styles = (1..=length).map(|at| format!("style a{at}: a{} {{ gap: 1 }}\n", at - 1));
        format!("style a0 {{ gap: 1 }}\n{}", styles.collect::<String>())
    };
    loads(&chain(15));
    let flags = |count: usize| {
        let flags: String = (0..count)
            .map(|at| format!("row {{ flag f{at}: true }}\n"))
            .collect();
        flags
    };
    loads(&flags(8));
    // Each component holds the next twice, so a few hundred bytes ask for a million nodes.
    let doubling: String = (0..20)
        .map(|at| format!("component A{at}() {{ A{0}; A{0} }}\n", at + 1))
        .collect();
    let empty = format!("{doubling}component A20() {{ }}\nA0");
    let full = format!("{doubling}component A20() {{ row }}\nA0");
    // Nested by components, past what braces can.
    let deep: String = (0..3)
        .map(|at| {
            let (open, close) = ("row { ".repeat(40), "}".repeat(40));
            format!("component A{at}() {{ {open} A{} {close} }}\n", at + 1)
        })
        .collect();
    let deep = format!("{deep}component A3() {{ row }}\nA0");
    let many = "row\n".repeat(10_001);
    // One long string, read by many nodes.
    let wide = format!(
        "component A(a) {{ text \"{}\" }}\n{}",
        "{a}".repeat(1000),
        "A { a: 1 }\n".repeat(1000)
    );
    let big = format!("row\n{}", " ".repeat(1 << 20));
    for (text, code) in [
        (nested(65), "ui.too_big"),
        (nested(5000), "ui.too_big"),
        (chain(20), "ui.too_big"),
        (flags(9), "ui.too_big"),
        (empty, "ui.too_many_nodes"),
        (full, "ui.too_many_nodes"),
        (deep, "ui.too_big"),
        (many, "ui.too_many_nodes"),
        (wide, "ui.too_many_nodes"),
        (big, "ui.too_big"),
    ] {
        let found = Library::new()
            .load("test.ui", &text, &mut none())
            .expect_err("too much");
        let start: String = text.chars().take(60).collect();
        assert_eq!(found[0].code, code, "{start}: {}", said(&found));
        assert!(found.len() <= 5, "{start}: {}", said(&found));
    }
}

/// A theme can't grow by tokens that each double the last, nor loop.
#[test]
fn tokens_stay_small() {
    let doubling: String = (0..40)
        .map(|at| format!("a{at}: $a{0} $a{0}\n", at + 1))
        .collect();
    let found = Library::new().set_theme(Some(("a.theme", &format!("{doubling}a40: 1"))));
    assert!(!found.expect_err("too many parts").is_empty());
}

/// However many faults a file has, a load tells of 64.
#[test]
fn faults_are_told_up_to_a_number() {
    let text = "row { widht: 1 }\n".repeat(5000);
    let found = Library::new()
        .load("test.ui", &text, &mut none())
        .expect_err("faults");
    assert_eq!(found.len(), 64);
}

/// Every fixture cut short at every third character, and changed at random places, loads or is
/// refused. It never panics or hangs, and a fault's place is in the text.
#[test]
fn broken_files_never_break_the_parser() {
    let mut library = Library::new();
    let mut random = 0x5eed_u32;
    let mut next = |below: usize| {
        // Knuth's multiplier and an odd step: any scatter that repeats will do.
        random = random.wrapping_mul(0x19_660d).wrapping_add(0x3c6e_f35f);
        (random >> 8) as usize % below
    };
    let words = [
        "{",
        "}",
        "[",
        "]",
        "(",
        ")",
        "\"",
        "'",
        ";",
        ":",
        ",",
        "$",
        "@",
        "#",
        "..",
        "!",
        "==",
        "<",
        "%",
        "\\",
        "\n",
        " ",
        "//",
        "/*",
        "-",
        "1e9",
        "99999999999999999999",
        "-5",
        "é",
        "🂡",
        "for",
        "if",
        "else",
        "in",
        "slot",
        "style",
        "component",
        "data",
        "use",
        "flag",
        "part",
        "pulse",
        "loop",
        "\u{0}",
        "\u{feff}",
        "a:b:c",
        "{{",
        "}}",
        "2em",
        "50%",
        "true",
    ];
    let mut check = |path: &str, text: &str| {
        let found = match path.ends_with(".theme") {
            true => library.set_theme(Some((path, text))),
            false => library.load("test.ui", text, &mut none()).map(|_| ()),
        };
        for one in found.err().unwrap_or_default() {
            // A theme may break the file loaded last, whose text isn't at hand.
            if &*one.file == "test.ui" && path.ends_with(".theme") {
                continue;
            }
            let line = text.split('\n').nth(one.line.saturating_sub(1) as usize);
            let line = line.unwrap_or_else(|| panic!("{one} is past the text"));
            assert!(one.column as usize <= line.chars().count() + 1, "{one}");
            assert!(!one.message.is_empty() && one.message.len() < 1000, "{one}");
        }
    };
    let library_text = include_str!("../assets/gg.ui");
    let default = include_str!("../assets/default.theme");
    let themes = [("brutal.theme", BRUTAL), ("default.theme", default)];
    for (path, text) in FILES
        .into_iter()
        .chain([("gg.ui", library_text)])
        .chain(themes)
    {
        let starts: Vec<usize> = text.char_indices().map(|(at, _)| at).collect();
        for &at in starts.iter().step_by(3) {
            check(path, &text[..at]);
        }
        for _ in 0..250 {
            let mut broken = text.to_owned();
            for _ in 0..1 + next(4) {
                let starts: Vec<usize> = broken.char_indices().map(|(at, _)| at).collect();
                let at = starts[next(starts.len())];
                match next(4) {
                    0 => broken.insert_str(at, words[next(words.len())]),
                    1 => drop(broken.remove(at)),
                    2 => {
                        let end = starts[next(starts.len())].clamp(at, broken.len());
                        broken.replace_range(at..end.min(at + 200).max(at), "");
                    }
                    _ => {
                        let from = starts[next(starts.len())];
                        let to = (from + next(80)).min(broken.len());
                        let to = (from..=to).rev().find(|&to| broken.is_char_boundary(to));
                        let piece = broken[from..to.unwrap_or(from)].to_owned();
                        broken.insert_str(at, &piece);
                    }
                }
                if broken.is_empty() {
                    break;
                }
            }
            check(path, &broken);
        }
    }
}
