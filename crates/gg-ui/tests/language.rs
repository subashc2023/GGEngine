//! The language from outside: what loads, what's refused and where, and what a change keeps.
//!
//! A refusal's test marks the offending word in its file's text with `«` and `»`. The diagnostic
//! must be at that line and column.

use std::collections::HashMap;

use crate::stage::{Stage, said};
use gg_diag::Code;
use gg_ui::codes;
use gg_ui::{
    AssetKind, DEFAULT_THEME, Diagnostic, LIBRARY, Library, Piece, Source, key_of, number_of,
};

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

#[track_caller]
fn reported(found: &[Diagnostic], file: &str, places: &[(u32, u32)], code: Code, says: &str) {
    assert_eq!(found.len(), places.len(), "{file}: {}", said(found));
    for (one, &(line, column)) in found.iter().zip(places) {
        assert_eq!(
            (&*one.file, one.line, one.column, one.code),
            (file, line, column, code),
            "{one}"
        );
    }
    if let Some(first) = found.first() {
        assert!(first.message.contains(says), "{says:?} isn't in: {first}");
    }
}

/// Checks that `marked` is refused with `code` at each mark, and nothing else, and that the first
/// message has `says` in it.
#[track_caller]
fn refused(marked: &str, code: Code, says: &str) {
    let (text, places) = unmark(marked);
    let found = Library::new().load("test.ui", &text, &mut none());
    let found = found.expect_err("a fault");
    reported(&found, "test.ui", &places, code, says);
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
    assert_eq!(number_of("slot:7"), Some(7_u32));
    assert_eq!(number_of("slot:18446744073709551615"), Some(u64::MAX));
    assert_eq!(number_of::<u8>("slot:256"), None);
    for name in ["slot", "slot:", "slot:a", "slot:+7", "slot:7.5"] {
        assert_eq!(number_of::<u64>(name), None, "{name}");
    }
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
        refused(marked, codes::UI_SYNTAX, says);
    }
}

/// What people bring from CSS, HTML and other UI languages is refused once, with what to write.
#[test]
fn what_other_languages_write_is_told_what_it_is_here() {
    let syntax = [
        // Blocks, states and statements.
        (
            "style a { hover«:» { gap: 1 } }",
            "a block has no `:`: `hover { … }`",
        ),
        (
            "style a { low«:» { gap: 1 } }",
            "a block has no `:`: `low { … }`",
        ),
        (
            "style a {\n  enter«:» {\n    opacity: 0\n  }\n}",
            "`enter { … }`",
        ),
        (
            "style a { part fill«:»low { fill: #f00 }\npart fill { radius: 2 } }",
            "a state of it goes in its braces: `part fill { low { … } }`",
        ),
        (
            "style x «extends» button { gap: 1 }",
            "`style x: button { … }`",
        ),
        (
            "data { a: true }\nif a { row } «elif» a { row }",
            "`else if`",
        ),
        ("«import» \"a.ui\"", "`use \"ui/common.ui\"`"),
        ("«@»import \"a.ui\"", "`use \"ui/common.ui\"`"),
        ("button a { «disabled» }", "`disabled: true`"),
        // Values.
        (
            "row { fill: «rgb»(255, 0, 0) }",
            "a color is in hex: `#ff0000`",
        ),
        (
            "row { fill: «linear-gradient»(#000, #fff) }",
            "`across #000000 #ffffff`",
        ),
        (
            "image { source: «url»(a.png) }",
            "`source: \"ui/coin.png\"`",
        ),
        ("row { fill: «var»(--accent) }", "`$color.accent`"),
        (
            "row { width: «calc»(50% - 4) }",
            "no functions and no arithmetic",
        ),
        (
            "data { full: true }\nrow { opacity: {full «?» 1 : 0.3} }",
            "`flag full: {…}`",
        ),
        // Strings and instances.
        ("data { gold: 1 }\ntext «{»gold}", "`text \"{gold}\"`"),
        ("data { gold: 1 }\ntext «$gold»", "`text \"{gold}\"`"),
        (
            "data { gold: 1 }\nbutton a «{»gold}",
            "`button a \"{gold}\"`",
        ),
        (
            "component Card(title) { text \"{title}\" }\nCard«(»\"a\")",
            "`Card { title: \"a\" }`",
        ),
        ("button«(»\"A\")", "`button play \"PLAY\"`"),
    ];
    let property = [
        ("style a { «color»: #fff }", "its text's color `text.color`"),
        ("style a { «size»: 12 }", "`text.size`"),
        ("style a { «background»: #fff }", "`fill`"),
        ("style a { «visible»: true }", "`show: {name}`"),
        ("style a { «font-size»: 12 }", "`text.size`"),
        ("row { «fontSize»: 12 }", "`text.size`"),
        (
            "row { «margin-left»: 12 }",
            "left, top, right, bottom: `margin: 8 0 0 0`",
        ),
        ("row { «z_index»: 12 }", "the file's order"),
        ("field a { «placeholder»: \"A\" }", "`hint`"),
        ("toggle a { «checked»: true }", "`on`"),
        ("bar { value: 1; «maximum»: 10 }", "is its `max`"),
        ("bar { value: 1; «min»: 0 }", "a bar is empty at 0"),
        ("button a { «hotkey»: \"R\" }", "`shortcut: back`"),
        ("toggle a { «shortcut»: back }", "goes on a `button`"),
        ("row { «trigger»: 1 }", "`watch: {health}`"),
        ("slider a { «bind»: 1 }", "`value: {volume}`"),
        ("button a { «text»: \"A\" }", "`button a \"A\"`"),
        ("data { gold: 1 }\n«text» gold", "`text \"{gold}\"`"),
        ("style a { loop { opacity: 0; «duration»: 2 } }", "`period`"),
        (
            "style a { enter { opacity: 0; «duration»: 2 } }",
            "`motion: ease 0.2`",
        ),
        (
            "row { «enter» { opacity: 0 } }",
            "`style card { enter { … } }`",
        ),
        (
            "button a \"A\" { style: menu.item; «sound.press»: gg:move }",
            "`style mine: menu.item { sound.press: gg:move }`, then `style: mine`",
        ),
        (
            "row { «transition»: ease 0.2 }",
            "`style mine { transition: ease 0.2 }`",
        ),
        (
            "data { hp: 1 }\nbar { value: {hp}; «low»: {hp < 0.2} }",
            "`flag low: {hp < 0.2}`",
        ),
        (
            "bar { value: 1; «fill»: #f00 }",
            "`style health: bar { part fill { fill: #ff0000 } }`",
        ),
        (
            "style hp: bar { fill: #f00 }\nbar { style: «hp»; value: 1 }",
            "{ part fill {",
        ),
        (
            "style bar { fill: #f00 }\n«bar» { value: 1 }",
            "With a `padding`",
        ),
    ];
    let value = [
        (
            "slider a { min: 10; max: «0» }",
            "`max` is 0, and it must be above `min`, which is 10",
        ),
        ("slider a { min: «10» }", "`max` is 1 where it's left out"),
        (
            "text \"a\" { text.color: «red» }",
            "such as `#ff0000` or `$color.accent`, not `red`",
        ),
        (
            "row { border: 1 «transparent» }",
            "which is `#00000000` here",
        ),
        (
            "data { open: true }\nrow { show: «open» }",
            "did you mean `{open}`?",
        ),
        (
            "data { oil: 1 }\nbar { value: «oil» }",
            "did you mean `{oil}`?",
        ),
        (
            "data { l: [ { key: 1, n: 1 } ] }\nfor a in l { row { opacity: «a.n» } }",
            "did you mean `{a.n}`?",
        ),
        (
            "column { highlight: «menu.highlight»; button a }",
            "did you mean `MenuHighlight`?",
        ),
        ("row { align: «stretch» }", "its own `width: fill`"),
        ("row { align: «space-between» }", "a `spacer`"),
        ("row { margin: «-10» }", "`offset`"),
        (
            "data { gold: «int» }",
            "write `0`. If `int` is text, it goes in quotes",
        ),
        ("data { title: «null» }", "write `\"\"`, `0` or `false`"),
        ("data { l: [ { key: text, n: «string» } ] }", "write `\"\"`"),
        (
            "data { hp: 10 }\nbar { value: «{hp}» }",
            "`hp` is 10 in `data`: write the most it can be, such as `max: 100`",
        ),
        (
            "data { l: [ { key: 1, hp: 1 }, { key: 2, hp: 4 } ] }\n\
             for a in l { bar { value: «{a.hp}» } }",
            "`hp` is 4 in `data`",
        ),
        ("bar { value: «10» }", "such as `max: 100`"),
        ("button a { control: «confirm» }", "`next` or `previous`"),
        (
            "data { by: \"back\" }\nbutton a { control: «{by}» }",
            "written out",
        ),
        (
            "button a { shortcut: «confirm» }",
            "`alt`, `back`, `next` or `previous`",
        ),
        (
            "data { hp: 1 }\nrow { watch: «hp» }",
            "did you mean `{hp}`?",
        ),
        ("row { watch: «3» }", "such as `{health}`"),
        ("data { slots: «empty» }", "write `empty [ { key: 1 } ]`"),
        (
            "data { slots: [ { key: 1 } ] }\nrow { opacity: «slots.count» }",
            "did you mean `{slots.count}`?",
        ),
    ];
    let param = [
        (
            "component Card(title) { text \"{title}\" }\nCard { title: \"a\"; «show»: true }",
            "in an `if … { }`, or in a `stack` that has the `show`",
        ),
        (
            "component Card(title = \"\") { text \"{title}\" }\nCard «\"a\"»",
            "`Card { title: \"a\" }`",
        ),
    ];
    // What's written of a list where how many items it has is meant.
    let slots = "data { slots: [ { key: 1 } ] }\n";
    let lists = [
        (
            "if «slots» { row }",
            codes::UI_WRONG_TYPE,
            "`if slots.count > 0 {`",
        ),
        ("text \"{«slots»}\"", codes::UI_WRONG_TYPE, "by its `count`"),
        (
            "row { show: {slots > «0»} }",
            codes::UI_WRONG_TYPE,
            "`slots.count > 0`",
        ),
        (
            "row { show: «{slots}» }",
            codes::UI_WRONG_TYPE,
            "its `count` is how many items",
        ),
        (
            "row { watch: «{slots}» }",
            codes::UI_WRONG_TYPE,
            "its `count` is how many items",
        ),
        (
            "text \"{«slots.length»}\"",
            codes::UI_NO_DATA,
            "`{slots.count}` is how many items it has",
        ),
        (
            "text \"{«slots.icon»}\"",
            codes::UI_NO_DATA,
            "`for one in slots { … }`",
        ),
    ];
    for (marked, code, says) in lists {
        refused(&format!("{slots}{marked}"), code, says);
    }
    refused(
        "data { slots: «empty» { key: 1 } }",
        codes::UI_SYNTAX,
        "in brackets: `slots: empty [ { key: 1 } ]`",
    );
    for (cases, code) in [
        (&syntax[..], codes::UI_SYNTAX),
        (&property, codes::UI_BAD_PROPERTY),
        (&value, codes::UI_BAD_VALUE),
        (&param, codes::UI_BAD_PARAM),
    ] {
        for (marked, says) in cases {
            refused(marked, code, says);
        }
    }
    refused(
        "text \"a\" { text.color: «$accent» }",
        codes::UI_NO_TOKEN,
        "did you mean `$color.accent`?",
    );
    refused(
        "text \"a\" { text.size: «$body» }",
        codes::UI_NO_TOKEN,
        "did you mean `$font.body` or `$type.body`?",
    );
}

/// What's near such a mistake and right loads.
#[test]
fn what_is_meant_is_not_taken_for_a_mistake() {
    for text in [
        "style a { fill: $color.text; focus { gap: 1 } }",
        "data { l: [ { key: color, label: \"a\" }, { key: none } ] }",
        "style framed: bar { padding: 4; fill: #000 }\nbar { style: framed; value: 1 }",
        "component Card() { column { slot } }\nCard { text \"a\" }",
        "component Hole() { stack {slot} }\nHole",
        "button a {spacer}",
        "data { mode: \"none\" }\ntext \"{mode}\"",
        "style quiet: button { sound.press: none }\nbutton a { style: quiet }",
        "data { hp: 10; most: 0 }\nbar { value: {hp}; max: {most} }",
        "data { l: empty [ { key: 1, n: 2 } ] }\nfor a in l { text \"{a.n} of {l.count}\" }",
        "data { l: empty [] }\nif l.count == 0 { text \"Nothing here\" }",
        // An item named like its list hides it.
        "data { l: [ { key: 1, count: 4 } ] }\nfor l in l { text \"{l.count}\" }",
        "data { l: [ { key: 1 } ] }\ncomponent A(l) { text \"{l.count}\" }\nA { l: {l} }",
        "data { hp: 1; block: 0 }\nrow { watch: \"{hp} {block}\" }\nrow { watch: {hp < 1} }",
    ] {
        loads(text);
    }
}

/// A theme's token that's nearly one of the default's and that nothing reads is warned of, once the
/// files that may read it are there.
#[test]
fn a_theme_s_misspelled_token_is_warned_of() {
    for (theme, file, says) in [
        ("«color.acent»: #f00", "row", "did you mean `color.accent`?"),
        ("«accent»: #f00", "row", "did you mean `color.accent`?"),
        // A token of the theme's own.
        ("color.accent2: #f00", "row { fill: $color.accent2 }", ""),
        (
            "color.accent2: #f00\ncolor.danger: $color.accent2",
            "row",
            "",
        ),
        ("color.brand: #f00", "row", ""),
        ("color.accent: #f00", "row", ""),
    ] {
        let (text, places) = unmark(theme);
        let mut library = Library::new();
        library
            .set_theme(Some(("test.theme", &text)))
            .expect("theme");
        library.load("test.ui", file, &mut none()).expect("file");
        reported(
            &library.warnings(),
            "test.theme",
            &places,
            codes::UI_NO_TOKEN,
            says,
        );
    }
    assert!(Library::new().warnings().is_empty());
}

/// Interactive UIs without prompts warn unless opted out with `prompts: none`, while HUDs,
/// style/component libraries, and files with prompts stay quiet.
#[test]
fn an_interactive_ui_without_prompts_is_warned_of() {
    for (file, missing) in [
        ("button ok \"OK\"", "no `confirm` prompt"),
        (
            "column { button a \"A\"; button b \"B\" }",
            "`move` or `confirm`",
        ),
        // A single button in a list may repeat.
        (
            "data { items: [{ key: 1, label: \"A\" }] }
         column { for item in items { button row \"{item.label}\" } }",
            "`move` or `confirm`",
        ),
        (
            "column { button ok \"OK\" }\nFooter { back: \"Back\" }",
            "no `confirm` prompt",
        ),
        (
            "column { focus: group trap; button a \"A\"; button b \"B\" }
         Footer { confirm: \"Select\" }",
            "`wasd: true`",
        ),
    ] {
        reported(
            &loads(file).warnings(),
            "test.ui",
            &[(1, 1)],
            codes::UI_NO_PROMPTS,
            missing,
        );
    }

    // Satisfied files stay quiet.
    for quiet in [
        "button ok \"OK\"\nPrompt { control: confirm; label: \"OK\" }",
        "column { button a \"A\"; button b \"B\" }\nFooter { confirm: \"Select\" }",
        "data { confirm: \"Select\" }\nbutton ok \"OK\"\nFooter { confirm: {confirm} }",
        "wasd: true\ncolumn { focus: group trap; button a \"A\"; button b \"B\" }\nFooter { confirm: \"Select\" }",
        "prompts: none\ncolumn { button a \"A\"; button b \"B\" }",
        "text \"Score 10\"\nbutton back \"Back\" { control: back }",
        "style card { padding: 8 }\ncomponent Item(label) { button item \"{label}\" }",
    ] {
        let found = loads(quiet).warnings();
        assert!(found.is_empty(), "{quiet}\n{}", said(&found));
    }

    // Invalid `prompts` value is refused.
    refused(
        "prompts: «yes»\nbutton ok \"OK\"",
        codes::UI_BAD_VALUE,
        "`none`",
    );
}

/// The brace told of is the one whose block ends at the wrong indentation, not the file's last.
#[test]
fn a_brace_left_open_is_told_where_it_opens() {
    refused("column a «{»\n    row b", codes::UI_SYNTAX, "isn't closed");
    refused(
        "column a {\n    row b «{»\n        text \"x\"\n    text \"y\"\n}\nrow c\n",
        codes::UI_SYNTAX,
        "isn't closed",
    );
}

#[test]
fn the_old_format_is_named() {
    refused(
        "// a HUD\n«(»\n    nodes: [],\n)",
        codes::UI_OLD_FORMAT,
        "gg-ui",
    );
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
        refused(marked, codes::UI_BAD_NAME, says);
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
        refused(marked, codes::UI_DUPLICATE_NAME, says);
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
        ("«buton» play", codes::UI_NO_KIND, "did you mean `button`?"),
        (
            "«panel» { gap: 8 }",
            codes::UI_NO_KIND,
            "a `stack` with a `fill`",
        ),
        ("«list» a", codes::UI_NO_KIND, "a `scroll`"),
        ("«wibble»", codes::UI_NO_KIND, "the kinds are row, column"),
        (
            "row { «widht»: 24 }",
            codes::UI_BAD_PROPERTY,
            "did you mean `width`?",
        ),
        (
            "row { «background»: #fff }",
            codes::UI_BAD_PROPERTY,
            "its `fill`",
        ),
        (
            "style a { «text.colour»: #fff }",
            codes::UI_BAD_PROPERTY,
            "did you mean `text.color`?",
        ),
        (
            "style a { «foucs» { gap: 8 } }",
            codes::UI_BAD_PROPERTY,
            "did you mean `focus`?",
        ),
        (
            "style a { «pressed» { gap: 8 } }",
            codes::UI_BAD_PROPERTY,
            "did you mean `press`?",
        ),
        (
            "data { h: 1 }\nstyle a { «lwo» { gap: 8 } }\nrow { style: a; flag low: {h < 1} }",
            codes::UI_BAD_PROPERTY,
            "did you mean `low`?",
        ),
        (
            "style a { part «knbo» { gap: 8 } }",
            codes::UI_BAD_PROPERTY,
            "did you mean `knob`?",
        ),
        (
            "style a { pulse «pres» { opacity: 1 } }",
            codes::UI_BAD_PROPERTY,
            "did you mean `press`?",
        ),
        (
            "style a { «sound.pres»: gg:a }",
            codes::UI_BAD_PROPERTY,
            "did you mean `sound.press`?",
        ),
        (
            "style a { «transition.ofset»: none }",
            codes::UI_BAD_PROPERTY,
            "did you mean `offset`?",
        ),
        (
            "row { fill: «$color.acent» }",
            codes::UI_NO_TOKEN,
            "did you mean `$color.accent`?",
        ),
        (
            "style a { fill: «$color.acent»@0.5 }",
            codes::UI_NO_TOKEN,
            "did you mean `$color.accent`?",
        ),
        (
            "text t \"x\" { style: «tilte» }",
            codes::UI_NO_STYLE,
            "did you mean `title`?",
        ),
        (
            "style a: «tilte» { gap: 1 }",
            codes::UI_NO_STYLE,
            "did you mean `title`?",
        ),
        ("«Footr»", codes::UI_NO_COMPONENT, "did you mean `Footer`?"),
        ("«Row»", codes::UI_NO_COMPONENT, "`row`"),
        (
            "column { highlight: «MenuHighlit» }",
            codes::UI_NO_COMPONENT,
            "did you mean `MenuHighlight`?",
        ),
        ("use «\"ui/common.ui\"»", codes::UI_NO_FILE, "no such file"),
        (
            "use «\"../common.ui\"»",
            codes::UI_NO_FILE,
            "from the asset root",
        ),
        (
            "focus: «paly»\nbutton play",
            codes::UI_NO_NODE,
            "did you mean `play`?",
        ),
        ("focus: «a»\nrow a", codes::UI_NO_NODE, "holds none"),
        ("focus: «a»\ntext a \"A\"", codes::UI_NO_NODE, "holds none"),
        (
            "focus: «lits»\ncolumn list { button a }",
            codes::UI_NO_NODE,
            "did you mean `list`?",
        ),
        (
            "row { focus: group first «b»; button a }",
            codes::UI_NO_NODE,
            "no button or widget",
        ),
        (
            "data { l: [ { key: 1 } ] }\nfocus: «a»\nfor i in l { button a }",
            codes::UI_NO_NODE,
            "`a:1`",
        ),
        (
            "data { gold: 1 }\ntext \"{«glod»}\"",
            codes::UI_NO_DATA,
            "did you mean `gold`?",
        ),
        ("text \"{«gold»}\"", codes::UI_NO_DATA, "`gold: 0`"),
        (
            "data { tab: \"a\" }\nrow { show: {tab == «audio»} }",
            codes::UI_NO_DATA,
            "`\"audio\"`",
        ),
        (
            "row { for a in «slots» { row } }",
            codes::UI_NO_DATA,
            "declare it",
        ),
        (
            "data { l: [ { key: 1, count: 2 } ] }\nfor i in l { text \"{«i.cuont»}\" }",
            codes::UI_NO_DATA,
            "did you mean `count`?",
        ),
        (
            "data { l: [] }\nfor i in l { text \"{«i.count»}\" }",
            codes::UI_NO_DATA,
            "write `l: empty [ { key: 1, count: 0 } ]`",
        ),
        ("text \"{«i.count»}\"", codes::UI_NO_DATA, "no item here"),
        (
            "data { l: [ { key: 1, a: 2 }, { key: 2, «b»: 3 } ] }",
            codes::UI_NO_DATA,
            "names every field",
        ),
        (
            "data { gold: 1 }\ncomponent A(b) { text \"{b} {«gold»}\" }",
            codes::UI_NO_DATA,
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
        ("«gap»: 8", "`focus`, `wasd` and `prompts`"),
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
        refused(marked, codes::UI_BAD_PROPERTY, says);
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
        ("slider a { min: 2; max: «1» }", "it must be above `min`"),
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
        refused(marked, codes::UI_BAD_VALUE, says);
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
        refused(marked, codes::UI_BAD_PARAM, says);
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
        refused(marked, codes::UI_WRONG_TYPE, says);
    }
}

/// A parameter gives a word where data can't, through any number of components: one given, or its
/// default. What isn't one there is told where it's given.
#[test]
fn a_parameter_gives_a_word() {
    let library = loads(
        "style own { text.size: 50; text.font: \"fonts/own.ttf\" }
         style small { text.size: 10 }
         component Inner(side, look) {
             column { width: 300; align: {side}
                 text one \"12345\" { style: {look} }
             }
         }
         component Outer(side = end, look = small, wraps = true, most = 2) {
             Inner { side: {side}; look: {look} }
             text two \"a b c\" { wrap: {wraps}; lines: {most}; anchor: {side} }
         }
         Outer { look: own }",
    );
    let file = library.file("test.ui").expect("the file");
    let fonts = library
        .assets(file)
        .filter(|(_, name)| *name == "fonts/own.ttf");
    assert_eq!(fonts.count(), 1);
    // The library's component takes a style of the file that uses it.
    loads("style own: gauge { width: 90 }\nGauge { label: \"a\"; value: 1; style: own }");
    loads("component A(b) { row { align: {b} } }");
    for (marked, code, says) in [
        (
            "component A(b) { row { align: {b} } }\nA { b: «middle» }",
            codes::UI_BAD_VALUE,
            "not `middle`, which is `center` here",
        ),
        (
            "component A(b = middle) { row { align: «{b}» } }",
            codes::UI_BAD_VALUE,
            "not `middle`, which is `center` here",
        ),
        (
            "data { c: \"end\" }\ncomponent A(b) { row { align: {b} } }\nA { b: «{c}» }",
            codes::UI_WRONG_TYPE,
            "`A` gives its `b`",
        ),
        (
            "component A(b) { row { style: {b} } }\nA { b: «hud.valu» }",
            codes::UI_NO_STYLE,
            "did you mean `hud.value`?",
        ),
    ] {
        refused(marked, code, says);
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
        refused(marked, codes::UI_CYCLE, says);
    }
    // A component in its own slot's children is no circle.
    loads("component Card() { stack { slot } }\nCard { Card { Card { row } } }");
}

#[test]
fn a_for_in_a_for_is_refused() {
    let data = "data { l: [ { key: 1 } ]; m: [ { key: 1 } ] }\n";
    let marked = format!("{data}for a in l {{ «for» b in m {{ row }} }}");
    refused(&marked, codes::UI_SYNTAX, "flatten");
    let marked = format!(
        "{data}component A(c) {{ «for» b in c {{ row }} }}\nfor a in l {{ A {{ c: {{m}} }} }}"
    );
    refused(&marked, codes::UI_SYNTAX, "flatten");
    refused(
        "data { l: [ { key: 1 }, { key: «1» } ] }",
        codes::UI_DUPLICATE_KEY,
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
    let codes = [
        codes::UI_BAD_VALUE,
        codes::UI_BAD_PROPERTY,
        codes::UI_NO_TOKEN,
        codes::UI_BAD_PROPERTY,
        codes::UI_NO_DATA,
        codes::UI_NO_STYLE,
    ];
    let check = |text: &str, marks: std::ops::Range<usize>| {
        let found = Library::new()
            .load("test.ui", text, &mut none())
            .expect_err("faults");
        assert_eq!(found.len(), marks.len(), "{}", said(&found));
        for (one, i) in found.iter().zip(marks) {
            assert_eq!(
                (one.code, (one.line, one.column)),
                (codes[i], places[i]),
                "{one}"
            );
        }
        found
    };
    // The default can't be read, so what depends on names waits until it can.
    check(&text, 0..4);
    let found = check(&text.replace("#nope", "1"), 1..6);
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
    let theme =
        "own.a: $own.b\nown.b: $own.c\nown.c: 24\ncolor.accent: $color.danger\ncolor.danger: #0f0";
    let mut stage = Stage::new(
        Some(("a.theme", theme)),
        "row { gap: $own.a; text a \"A\" { text.color: $color.focus.mark }; text b \"B\" }",
    );
    let before = stage.library.revision();
    // Without the theme, its own token is gone, so the theme stays.
    let found = stage.library.set_theme(None).expect_err("a token missed");
    reported(&found, "test.ui", &[(1, 12)], codes::UI_NO_TOKEN, "$own.a");
    assert_eq!(stage.library.theme(), Some("a.theme"));
    assert_eq!(stage.library.revision(), before);
    stage.run(1);
    assert_eq!(stage.rect("b").at.x - stage.rect("a").end().x, 24.0);
    let color = stage.paint.pieces.iter().find_map(|piece| match piece {
        Piece::Text { color, .. } => Some(color.to_array()),
        _ => None,
    });
    assert_eq!(color, Some([0.0, 1.0, 0.0, 1.0]));
}

#[test]
fn a_theme_s_faults_are_told_where_they_are() {
    for (marked, code, says) in [
        // Told once, where it closes.
        ("a.b: $c\nc: «$a.b»", codes::UI_CYCLE, "leads back"),
        ("a: «$b»", codes::UI_NO_TOKEN, "no theme gives"),
        (
            "a: «$color.acent»",
            codes::UI_NO_TOKEN,
            "did you mean `$color.accent`?",
        ),
        (
            "color.accent: «24»",
            codes::UI_BAD_VALUE,
            "a color in the default theme",
        ),
        ("motion.quick: «0.2»", codes::UI_BAD_VALUE, "a motion"),
        // Told once, though what's left of it has no form at all.
        ("type.body: «28px»", codes::UI_BAD_VALUE, "written as `28`"),
        (
            "text.shadow.scene: «none»",
            codes::UI_BAD_VALUE,
            "the word `none`. For none, write `0 0 0 #00000000`",
        ),
        (
            "border.w: «none»",
            codes::UI_BAD_VALUE,
            "For none, write `0`",
        ),
        (
            "color.accent: «red»",
            codes::UI_BAD_VALUE,
            "which is `#ff0000` here",
        ),
        (
            "color.accent: «rgb»(1, 2, 3)",
            codes::UI_SYNTAX,
            "a color is in hex: `#ff0000`",
        ),
        (
            "text.shadow.scene: «0 0 #000»",
            codes::UI_BAD_VALUE,
            "a number, then a number",
        ),
        // Told once, though several styles of the library read them.
        (
            "case.item: «up»",
            codes::UI_BAD_VALUE,
            "the word `up` (gg.ui:",
        ),
        ("space.s: «-4»", codes::UI_BAD_VALUE, "from 0 to 1000000"),
        ("a: 1\n«a»: 2", codes::UI_DUPLICATE_NAME, "on line 1"),
        ("«style» a { gap: 1 }", codes::UI_SYNTAX, "only tokens"),
        ("a: «{»b}", codes::UI_BAD_VALUE, "reads no data"),
        ("«a/b»: 1", codes::UI_BAD_NAME, "a token"),
    ] {
        let (text, places) = unmark(marked);
        let found = Library::new().set_theme(Some(("test.theme", &text)));
        let found = found.expect_err("a fault");
        reported(&found, "test.theme", &places, code, says);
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
    assert_eq!(found[0].code, codes::UI_NO_COMPONENT);
    let found = library.load("ui/round.ui", "use \"ui/other.ui\"", &mut shared());
    let found = found.expect_err("a circle");
    let cycles: Vec<_> = found
        .iter()
        .map(|one| (&*one.file, one.code, one.line, one.column))
        .collect();
    assert_eq!(
        cycles,
        [
            ("ui/round.ui", codes::UI_CYCLE, 1, 5),
            ("ui/other.ui", codes::UI_CYCLE, 1, 5)
        ]
    );
    let found = library
        .load("c.ui", "use \"ui/bad.ui\"", &mut shared())
        .expect_err("a fault");
    reported(
        &found,
        "ui/bad.ui",
        &[(1, 7)],
        codes::UI_BAD_PROPERTY,
        "width",
    );
}

/// A file that fails changes nothing. One that would break a file that uses it fails too.
#[test]
fn a_load_is_all_or_nothing() {
    let mut library = Library::new();
    let card = |name| format!("style card {{ fill: image \"ui/{name}.png\" }}");
    let file = library
        .load("ui/common.ui", &card("old"), &mut none())
        .expect("one");
    let user = "use \"ui/common.ui\"\nrow { style: card }";
    let row = library.load("a.ui", user, &mut none()).expect("its user");
    let check = |library: &Library, image: &str| {
        for id in [file, row] {
            let images = library
                .assets(id)
                .filter(|(kind, _)| *kind == AssetKind::Image);
            assert_eq!(images.collect::<Vec<_>>(), [(AssetKind::Image, image)]);
        }
    };
    let before = library.revision();
    for (text, path, line, code) in [
        ("style card {", "ui/common.ui", 1, codes::UI_SYNTAX),
        ("style crad { gap: 4 }", "a.ui", 2, codes::UI_NO_STYLE),
    ] {
        let found = library
            .load("ui/common.ui", text, &mut none())
            .expect_err("a fault");
        assert_eq!(
            (&*found[0].file, found[0].line, found[0].code),
            (path, line, code)
        );
        assert_eq!(library.revision(), before);
        check(&library, "ui/old.png");
    }
    let again = library.load("ui/common.ui", &card("new"), &mut none());
    assert_eq!(again, Ok(file));
    assert!(library.revision() > before);
    check(&library, "ui/new.png");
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
    assert_eq!(
        (&*found[0].file, found[0].code),
        ("a.ui", codes::UI_NO_STYLE)
    );
    library
        .set_embedded(LIBRARY, "style title { text.size: 8 }")
        .expect("a library");
    let found = library
        .set_embedded(DEFAULT_THEME, "a: 1")
        .expect_err("tokens missed");
    assert!(
        found.iter().all(|one| one.code == codes::UI_NO_TOKEN),
        "{}",
        said(&found)
    );
    let found = library
        .set_embedded("other.ui", "")
        .expect_err("not embedded");
    assert_eq!(found[0].to_string().split(' ').nth(1), Some("[ui.no_file]"));
}

/// Code's well-typed writes show up on the HUD. Text written to numbers warns at the update.
#[test]
fn a_ui_takes_what_code_sets() {
    let mut stage = Stage::new(None, FILES[2].1);
    let ui = &mut stage.ui;
    ui.set("gold", 12);
    ui.set("over", true);
    ui.set_fmt("wave", format_args!("{}", 3));
    {
        let mut slots = ui.list("slots");
        slots.item(1_u32).set("icon", "ui/axe.png").set("count", 2);
        slots.item("named").set_fmt("count", format_args!("{}", 9));
    }
    assert!(ui.showing() && !ui.wasd() && !ui.typing());
    assert_eq!(ui.rect("nothing"), None);
    assert_eq!(
        ui.focus("nothing").expect_err("no node").code(),
        codes::UI_NO_NODE
    );
    stage.run(1);
    let found: Vec<_> = stage.ui.warnings().collect();
    assert_eq!(found.len(), 3, "{}", said(&found));
    for (one, name) in found.iter().zip(["`wave`", "`key`", "`count`"]) {
        assert_eq!(one.code, codes::UI_WRONG_TYPE);
        assert!(one.message.contains(name), "{one}");
    }
    let seen = stage.ui.inspect();
    let shown: Vec<_> = seen
        .nodes
        .iter()
        .filter(|node| node.visible)
        .filter_map(|node| node.text)
        .collect();
    assert_eq!(shown, ["WAVE", "1", "GOLD", "12", "2", "GAME OVER"]);
    assert!(stage.ui.rect("slot:named").is_some());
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
        (nested(65), codes::UI_TOO_BIG),
        (nested(5000), codes::UI_TOO_BIG),
        (chain(20), codes::UI_TOO_BIG),
        (flags(9), codes::UI_TOO_BIG),
        (empty, codes::UI_TOO_MANY_NODES),
        (full, codes::UI_TOO_MANY_NODES),
        (deep, codes::UI_TOO_BIG),
        (many, codes::UI_TOO_MANY_NODES),
        (wide, codes::UI_TOO_MANY_NODES),
        (big, codes::UI_TOO_BIG),
    ] {
        let found = Library::new()
            .load("test.ui", &text, &mut none())
            .expect_err("too much");
        let start: String = text.chars().take(60).collect();
        assert_eq!(found[0].code, code, "{start}: {}", said(&found));
        assert!(found.len() <= 5, "{start}: {}", said(&found));
    }
}

/// Four doublings fit. A fifth exceeds the parts limit before reaching the alias limit.
#[test]
fn tokens_stay_small() {
    let fits = "a: 1\nb: $a $a\nc: $b $b\nd: $c $c\ne: $d $d";
    let mut library = Library::new();
    library
        .set_theme(Some(("a.theme", fits)))
        .expect("16 parts");
    let (text, places) = unmark(&format!("{fits}\nf: $e «$e»"));
    let found = library
        .set_theme(Some(("a.theme", &text)))
        .expect_err("too many parts");
    reported(
        &found,
        "a.theme",
        &places,
        codes::UI_BAD_VALUE,
        "at most 16 parts",
    );
}

/// However many faults a file has, a load tells of 64.
#[test]
fn faults_are_told_up_to_a_number() {
    let text = "row { widht: 1 }\n".repeat(5000);
    let found = Library::new()
        .load("test.ui", &text, &mut none())
        .expect_err("faults");
    let places: Vec<_> = (1..=64).map(|line| (line, 7)).collect();
    reported(&found, "test.ui", &places, codes::UI_BAD_PROPERTY, "width");
}

/// Every fixture cut short at every twelfth character, and changed at random places, loads or is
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
        for &at in starts.iter().step_by(12) {
            check(path, &text[..at]);
        }
        for _ in 0..60 {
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
