//! The engine's library and themes: what they hold, and that it can be read, at any text size, with
//! reduced motion and without color.
//!
//! Colors are checked as the canvas blends them, in linear light, over a white scene and a black
//! one. Those are the hardest there are for light text and for dark.
//!
//! The library's text is read here by a small reader of its own ([`Block`]), because the crate's
//! compiled styles are private. The crate itself loads the files in the first tests.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use gg_core::math::{Vec2, Vec3, Vec4, hex};
use gg_ui::{AssetKind, Diagnostic, Library, Source};

const LIBRARY: &str = include_str!("../assets/gg.ui");
const DEFAULT: &str = include_str!("../assets/default.theme");
/// The showcase's brutalist theme. A test of the showcase's holds this copy to it.
const BRUTAL: &str = include_str!("files/poster.theme");

/// The plan's screens and its sketch of a brutalist theme, as they were written before the library.
const MENU: &str = include_str!("files/menu.ui");
const SETTINGS: &str = include_str!("files/settings.ui");
const HUD: &str = include_str!("files/hud.ui");
const SKETCH: &str = include_str!("files/brutal.theme");

/// WCAG's least contrast of text, and of a shape that says something.
const TEXT: f32 = 4.5;
const SHAPE: f32 = 3.0;
/// Two grounds read as different surfaces: black against about sRGB 30.
const APART: f32 = 1.25;

struct NoFiles;

impl Source for NoFiles {
    fn read(&mut self, _path: &str) -> Result<String, String> {
        Err("no such file".to_owned())
    }
}

fn said(found: &[Diagnostic]) -> String {
    let found: Vec<String> = found.iter().map(ToString::to_string).collect();
    found.join("\n")
}

#[track_caller]
fn load(library: &mut Library, text: &str) -> gg_ui::FileId {
    let loaded = library.load("test.ui", text, &mut NoFiles);
    loaded.unwrap_or_else(|found| panic!("{}\n{text}", said(&found)))
}

// --- what loads ---

/// `Library::new` panics with any fault of the two embedded files.
#[test]
fn the_library_and_the_screens_load_in_every_theme() {
    let themes = [("brutal.theme", BRUTAL), ("sketch.theme", SKETCH)];
    for theme in [None, Some(themes[0]), Some(themes[1])] {
        let mut library = Library::new();
        let set = library.set_theme(theme);
        set.unwrap_or_else(|found| panic!("{}", said(&found)));
        for text in [MENU, SETTINGS, HUD] {
            load(&mut library, text);
        }
    }
}

#[test]
fn every_style_is_there_by_name() {
    let styles = [
        "title",
        "title.page",
        "title.prompt",
        "head",
        "body",
        "small",
        "group.heading",
        "fade",
        "shade",
        "shade.page",
        "menu.item",
        "list.item",
        "menu.highlight",
        "menu.highlight.bar",
        "tab",
        "tab.underline",
        "tab.underline.bar",
        "widget",
        "control",
        "button",
        "toggle",
        "slider",
        "stepper",
        "dropdown",
        "field",
        "footer",
        "footer.end",
        "setting.row",
        "setting.button",
        "setting.locked",
        "setting.label",
        "setting.number",
        "bar",
        "gauge",
        "scroll",
        "prompt",
        "prompt.label",
        "prompt.button",
        "hud.label",
        "hud.value",
        "hud.panel",
        "toast",
    ];
    let mut library = Library::new();
    for style in styles {
        load(
            &mut library,
            &format!("button it \"x\" {{ style: {style} }}"),
        );
    }
    let there: BTreeSet<String> = styles.map(str::to_owned).into();
    assert_eq!(
        library_styles().keys().cloned().collect::<BTreeSet<_>>(),
        there
    );
}

#[test]
fn every_component_is_there_by_name() {
    let uses = [
        "column { highlight: MenuHighlight; button a \"A\" { style: menu.item } }",
        "row { highlight: TabUnderline follows selected
              button a \"A\" { style: tab; selected: true } }",
        "data { entries: [ { key: play, label: \"Play\" } ] }
         Shade
         Menu { for entry in entries { button entry \"{entry.label}\" { style: menu.item } } }",
        "SettingRow a { label: \"V-sync\"; shape: \"toggle\"; text: \"On\"; on: true }
         SettingRow b { label: \"Volume\"; shape: \"slider\"; text: \"80%\"; fraction: 0.8 }
         SettingRow c { label: \"Quality\"; shape: \"choice\"; text: \"High\"; enabled: false }
         SettingRow d { label: \"Jump\"; shape: \"button\"; text: \"Space\" }",
        "stack { BrightnessMark }
         stack { HdrPicture { a: 400; b: 700; c: 1000 } }
         stack { PeakTest { peak: 1000 } }
         stack { WhitePicture { peak: 1000 } }
         stack { width: 12em; height: 9em; ColorSwatches }",
        "Prompt { control: confirm; label: \"Select\" }
         Prompt { action: \"jump\"; label: \"Jump\" }",
        "ActionRow { action: \"jump\"; label: \"Jump\" }",
        "PromptButton leave { control: back; label: \"Leave\" }",
        "Footer { confirm: \"Change\"; back: \"Back\"; alt: \"Reset\"; tabs: \"Tab\"; move: \"Navigate\" }",
        "data { gold: 3 }
         Stat { label: \"Gold\"; value: {gold} }
         Stat { label: \"Time\"; value: \"{gold:time}\"; align: end }",
        "data { hp: 12; most: 40; block: 5 }
         style hp: gauge { width: 13em }
         Gauge { label: \"You\"; value: {hp}; max: {most}; low: {hp < 10}; style: hp
                 if block > 0 { text \"Block {block}\" { style: hud.label } } }
         Gauge { label: \"Breath\"; value: 0.5 }",
        "Toast { title: \"Sponza\"; group: \"Light\"
                 Prompt { action: \"jump\"; label: \"Jump\" } }",
    ];
    let mut library = Library::new();
    for text in uses {
        load(&mut library, text);
    }
    let named = read(LIBRARY);
    let named = named.blocks.iter().filter_map(|block| {
        let name = block.head.strip_prefix("component ")?;
        Some(name.split('(').next().expect("a name").to_owned())
    });
    for name in named {
        assert!(uses.iter().any(|text| text.contains(&name)), "{name}");
    }
}

/// The reference's table of the library, in the crate's root doc, names all of it.
#[test]
fn the_reference_names_the_whole_library() {
    let docs = include_str!("../src/lib.rs");
    let start = docs.find("//! # The library").expect("the section");
    let end = docs.find("//! # Events").expect("the one after");
    let table = &docs[start..end];
    for style in library_styles().keys() {
        assert!(table.contains(&format!("`{style}`")), "style `{style}`");
    }
    for block in read(LIBRARY).blocks {
        if let Some(component) = block.head.strip_prefix("component ") {
            let name = component.split('(').next().expect("a name");
            assert!(table.contains(&format!("`{name}")), "component `{name}`");
        }
    }
}

/// What a theme has wrong is told at its own line, not at the default theme's tokens that follow
/// it: `color.shade` is `$color.black@0.92` there.
#[test]
fn a_theme_s_fault_is_told_in_the_theme() {
    for (text, line) in [("color.black: 12", 1), ("\ncolor.black:\n", 2)] {
        let found = Library::new().set_theme(Some(("ui/own.theme", text)));
        let found = found.expect_err("a fault");
        let own = |one: &Diagnostic| &*one.file == "ui/own.theme" && one.line == line;
        assert!(
            !found.is_empty() && found.iter().all(own),
            "{}",
            said(&found)
        );
    }
    let own = "color.black: #101018";
    let set = Library::new().set_theme(Some(("ui/own.theme", own)));
    set.unwrap_or_else(|found| panic!("{}", said(&found)));
}

// --- tokens ---

/// Every `$name` in `text`.
fn reads(text: &str) -> BTreeSet<String> {
    let text = uncommented(text);
    let named = text.split('$').skip(1).map(|rest| {
        let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.');
        rest[..rest.find(|c| !plain(c)).unwrap_or(rest.len())].to_owned()
    });
    named.collect()
}

#[test]
fn the_library_reads_the_default_theme_s_tokens_and_all_of_them() {
    let given: BTreeSet<String> = Theme::new(None).0.into_keys().collect();
    let mut read = reads(LIBRARY);
    read.extend(reads(DEFAULT));
    let missing: Vec<_> = read.difference(&given).collect();
    assert!(missing.is_empty(), "read and not given: {missing:?}");
    let idle: Vec<_> = given.difference(&read).collect();
    assert!(idle.is_empty(), "given and not read: {idle:?}");
}

#[test]
fn the_brutalist_theme_gives_only_the_default_s_tokens() {
    let (default, brutal) = (tokens(DEFAULT), tokens(BRUTAL));
    for (name, value) in &brutal {
        let was = default.get(name);
        assert!(was.is_some(), "the default has no `{name}`");
        assert_ne!(was, Some(value), "`{name}` changes nothing");
    }
}

/// The range of the tokens: another shape, weight and pace, not only other colors.
#[test]
fn the_brutalist_theme_is_flat_square_heavy_and_quick() {
    let brutal = Theme::new(Some(BRUTAL));
    let number = |name: &str| brutal.number(&format!("${name}"));
    for radius in ["radius.s", "radius.m", "radius.round"] {
        assert_eq!(number(radius), 0.0, "{radius}");
    }
    assert!(number("border.w") >= 4.0 && number("line.w") >= 4.0);
    for [from, to] in [["focus.from", "focus.to"], ["shade", "shade.end"]] {
        let ends = [from, to].map(|end| brutal.color(&format!("$color.{end}")));
        assert_eq!(ends[0], ends[1], "{from} is flat");
        assert_eq!(ends[0].w, 1.0, "{from} is solid");
    }
    let shadow = brutal.parts("$shadow.panel");
    let [Part::Number(x), Part::Number(y), Part::Number(blur), _] = shadow[..] else {
        panic!("{shadow:?}");
    };
    assert!(x >= 6.0 && y >= 6.0 && blur == 0.0, "hard and set off");
    for motion in ["quick", "page", "enter", "slide", "flash"] {
        let parts = brutal.parts(&format!("$motion.{motion}"));
        let quick = match &parts[..] {
            [Part::Word(none)] => none == "none",
            [Part::Word(ease), Part::Number(seconds), ..] => ease == "ease" && *seconds <= 0.1,
            _ => false,
        };
        assert!(quick, "motion.{motion}: {parts:?}");
    }
}

/// The library lists every font and sound the themes name. The showcase checks its own files.
#[test]
fn every_asset_a_theme_names_is_there() {
    let sounds = Path::new(env!("CARGO_MANIFEST_DIR")).join("../gg-engine/assets/front_end");
    for theme in [None, Some(("brutal.theme", BRUTAL))] {
        let mut library = Library::new();
        library.set_theme(theme).expect("the theme");
        let file = load(&mut library, SETTINGS);
        let menu = library.load("menu.ui", MENU, &mut NoFiles).expect("menu");
        let assets: BTreeSet<_> = library.assets(file).chain(library.assets(menu)).collect();
        for (token, name) in Theme::new(theme.map(|(_, text)| text)).0 {
            let kind = match token.split_once('.') {
                Some(("font", _)) => AssetKind::Font,
                Some(("sound", _)) => AssetKind::Sound,
                _ => continue,
            };
            assert!(
                assets.contains(&(kind, name.as_str())),
                "{token} is missing {name}"
            );
        }
        for (kind, name) in assets {
            let there = match (kind, name.strip_prefix("gg:")) {
                (AssetKind::Font, _) => ["inter", "inter-bold"].contains(&name),
                (AssetKind::Sound, Some(own)) => sounds.join(format!("{own}.sound")).is_file(),
                (AssetKind::Sound, None) => {
                    theme.is_some() && ["sounds/tick.wav", "sounds/click.wav"].contains(&name)
                }
                _ => false,
            };
            assert!(there, "{kind:?} {name}");
        }
    }
}

// --- every text size, and reduced motion ---

/// What's sized follows its text or the room, except for strokes and a bar's length. So nothing is
/// cut at the player's largest text size.
#[test]
fn what_holds_text_is_sized_by_it() {
    let strokes = ["$bar.w", "$line.w", "$gauge.w", "$gauge.l"];
    read(LIBRARY).each(&mut |path, block| {
        for (name, value) in &block.props {
            let sizes = ["width", "height"].iter().any(|size| name.ends_with(size));
            let follows = ["fit", "fill"].contains(&&**value)
                || value.ends_with("em")
                || value.ends_with('%')
                || strokes.contains(&&**value);
            let bar = path == "style bar" && name == "width";
            assert!(!sizes || follows || bar, "{path}: {name}: {value}");
        }
    });
}

/// Reduced motion keeps only opacity of what comes, goes and loops, so each has one.
#[test]
fn what_comes_and_goes_fades() {
    let mut checked = 0;
    read(LIBRARY).each(&mut |path, block| {
        if ["enter", "leave", "loop"].contains(&&*block.head) {
            assert!(block.get("opacity").is_some(), "{path}");
            checked += 1;
        }
    });
    assert!(checked > 10, "{checked}");
}

/// Each control answers the pointer, the focus and being turned off.
#[test]
fn each_control_has_its_states() {
    let styles = library_styles();
    for control in CONTROLS {
        for state in ["hover", "focus", "disabled"] {
            let has = chain(&styles, control).any(|style| style.block(state).is_some());
            assert!(has, "{control} has no `{state}`");
        }
    }
}

// --- contrast ---

/// What takes the focus, by the library's style for it.
const CONTROLS: [&str; 10] = [
    "menu.item",
    "list.item",
    "tab",
    "setting.row",
    "button",
    "toggle",
    "slider",
    "stepper",
    "dropdown",
    "field",
];

/// Those that a highlight marks. The others mark themselves.
const IN_LISTS: [&str; 4] = ["menu.item", "list.item", "setting.row", "setting.label"];

/// What's behind a text or a control, under the fills that styles give.
#[derive(Clone, Copy, Debug, PartialEq)]
enum On {
    /// The live scene itself.
    Scene,
    /// The scene under a menu's shade, half way to where that ends: past the longest entry.
    Menu,
    /// The scene under a page's shade.
    Page,
}

/// Every style that draws text, and the part that does, with where it stands.
const TEXTS: [(&str, Option<&str>, On); 26] = [
    ("title", None, On::Scene),
    ("title.page", None, On::Scene),
    ("title.prompt", None, On::Scene),
    ("prompt.label", None, On::Scene),
    ("hud.label", None, On::Scene),
    ("hud.value", None, On::Scene),
    ("prompt", Some("cap"), On::Scene),
    ("group.heading", None, On::Menu),
    ("menu.item", None, On::Menu),
    ("list.item", None, On::Menu),
    ("tab", None, On::Page),
    ("head", None, On::Page),
    ("body", None, On::Page),
    ("small", None, On::Page),
    ("widget", None, On::Page),
    ("widget", Some("value"), On::Page),
    ("widget", Some("arrow"), On::Page),
    ("widget", Some("option"), On::Scene),
    ("widget", Some("hint"), On::Page),
    ("setting.label", None, On::Page),
    ("setting.number", None, On::Page),
    ("button", None, On::Scene),
    ("dropdown", Some("value"), On::Page),
    ("dropdown", Some("arrow"), On::Page),
    ("dropdown", Some("option"), On::Scene),
    ("field", Some("hint"), On::Scene),
];

/// Every text in every state but `disabled` has 4.5:1 on what's behind it.
#[test]
fn text_can_be_read() {
    let styles = library_styles();
    for_each_view(&mut |view| {
        for (style, part, on) in TEXTS {
            for state in ["", "selected", "on", "hover", "focus"] {
                let color = view.given(style, part, state, "text.color");
                let color = view.theme.color(color.unwrap_or("$color.text"));
                for grounds in view.behind(style, part, state, on) {
                    // Letters stand out from their rim. Where that's as dark as they are, it only
                    // makes them heavier, and they stand out from what's past it.
                    let ratios = grounds.map(|ground| contrast(over(color, ground), ground));
                    let ratio = ratios[0].max(ratios[1]);
                    assert!(
                        ratio >= TEXT,
                        "{}: {style} {part:?} {state:?}: {ratio:.2}",
                        view.called
                    );
                }
            }
        }
    });
    // A style that sets text is in the table, or extends one that is.
    for (name, style) in &styles {
        let listed = |name: &str| TEXTS.iter().any(|(text, ..)| *text == name);
        let sets = style.props.iter().any(|(prop, _)| prop == "text.color");
        let of_widget = chain(&styles, name).any(|style| style.head.contains("style widget"));
        assert!(!sets || listed(name) || of_widget, "{name} isn't checked");
    }
}

/// Faint text is under 4.5:1, so only what's turned off is.
#[test]
fn only_what_is_off_is_faint() {
    read(LIBRARY).each(&mut |path, block| {
        let faint = block.get("text.color") == Some("$color.text.faint");
        assert!(!faint || block.head == "disabled", "{path}");
    });
}

/// The focus adds a shape that has 3:1 by brightness alone: its highlight, its bar, or the
/// control's own fill or edge. So it's plain to a player who can't tell its hue.
#[test]
fn the_focus_shows_without_color() {
    for_each_view(&mut |view| {
        for control in CONTROLS {
            // A menu's highlight starts where its shade is as dark as a page's.
            let ground = view.under(On::Page);
            let mut most = 0.0_f32;
            if IN_LISTS.contains(&control) {
                let slab = view.filled("menu.highlight", None, "", ground);
                for end in &slab {
                    most = most.max(contrast(*end, ground));
                }
                let bar = view.given("menu.highlight.bar", None, "", "width");
                if view.theme.number(bar.expect("a width")) > 0.0 {
                    for end in view.filled("menu.highlight.bar", None, "", slab[0]) {
                        most = most.max(contrast(end, slab[0]));
                    }
                }
            } else {
                let rest = view.filled(control, None, "", ground);
                for end in view.filled(control, None, "focus", ground) {
                    most = most.max(contrast(end, rest[0]));
                }
                let edge = view.edge(control, None, "focus", rest[0]).expect("an edge");
                let was = view.edge(control, None, "", rest[0]).unwrap_or(rest[0]);
                most = most.max(contrast(edge, was));
            }
            assert!(most >= SHAPE, "{}: {control}: {most:.2}", view.called);
        }
    });
}

/// A button at rest stands apart from a field, which is typed in, by a lighter fill or a shadow.
/// So a player sees which one presses.
#[test]
fn a_button_stands_apart_from_a_field() {
    for_each_view(&mut |view| {
        let page = view.under(On::Page);
        let [button, field] = ["button", "field"].map(|style| view.filled(style, None, "", page));
        let ratio = contrast(button[0], field[0]);
        let shadow = view.given("button", None, "", "shadow").expect("a shadow");
        let casts =
            matches!(view.theme.parts(shadow)[..], [.., Part::Color(color)] if color.w > 0.0);
        assert!(ratio >= APART || casts, "{}: {ratio:.2}", view.called);
    });
}

/// How far a slider is, whether a switch is on, and how much health is left, each by brightness
/// alone, focused or not.
#[test]
fn values_show_without_color() {
    for_each_view(&mut |view| {
        let check = |what: &str, state: &str, a: Vec3, b: Vec3| {
            let ratio = contrast(a, b);
            let called = view.called;
            assert!(ratio >= SHAPE, "{called}: {what} {state:?}: {ratio:.2}");
        };
        for state in ["", "hover", "focus"] {
            let page = view.under(On::Page);
            let grounds = match state {
                "focus" => view.filled("menu.highlight", None, "", page),
                _ => vec![page],
            };
            for ground in grounds {
                let part = |name, state: &str, on| view.filled("widget", Some(name), state, on)[0];
                let track = part("track", state, ground);
                check("filled", state, part("filled", state, track), track);
                check("handle", state, part("knob", state, ground), ground);
                if state == "focus" {
                    check("caret", state, part("caret", state, ground), ground);
                    let typed = view.given("widget", None, state, "text.color");
                    let selection = part("selection", state, ground);
                    let typed = over(view.theme.color(typed.expect("a color")), selection);
                    let ratio = contrast(typed, selection);
                    assert!(ratio >= TEXT, "{}: selected: {ratio:.2}", view.called);
                }
                let edge = view.edge("widget", Some("switch"), state, ground);
                check("switch", state, edge.expect("an edge"), ground);
                check("off", state, part("knob", state, ground), ground);
                // Both states hold of a focused switch that's on.
                let fill = part("switch", "on", ground);
                let knob = part("knob", if state.is_empty() { "on" } else { state }, fill);
                check("on", state, knob, fill);
            }
        }
        let scene = view.under(On::Scene);
        let track = view.filled("bar", Some("track"), "", scene)[0];
        for state in ["", "low"] {
            let fill = view.filled("bar", Some("fill"), state, track)[0];
            check("bar", state, fill, track);
            // Its shadow reaches past it as a rim.
            let shadow = view.given("bar", None, "", "shadow").expect("a rim");
            let Some(Part::Color(rim)) = view.theme.parts(shadow).pop() else {
                panic!("{shadow}");
            };
            check("a full bar", state, fill, over(rim, scene));
        }
    });
}

/// What a bar lacks shows over any scene, by its track or that one's edge. So the player sees how
/// much there was. It only says where the bar ends, so 2:1 is enough.
#[test]
fn the_empty_part_of_a_bar_shows() {
    for_each_view(&mut |view| {
        let scene = view.under(On::Scene);
        let track = view.filled("bar", Some("track"), "", scene)[0];
        let edge = view.edge("bar", Some("track"), "", track).unwrap_or(track);
        let ratio = contrast(track, scene).max(contrast(edge, scene));
        assert!(ratio >= 2.0, "{}: {ratio:.2}", view.called);
    });
}

/// A theme over a scene of one brightness.
struct View<'a> {
    called: &'static str,
    theme: Theme,
    styles: &'a BTreeMap<String, Block>,
    scene: Vec3,
}

fn for_each_view(visit: &mut dyn FnMut(&View<'_>)) {
    let styles = library_styles();
    for (called, theme, scene) in [
        ("default over white", None, Vec3::ONE),
        ("default over black", None, Vec3::ZERO),
        ("brutal over white", Some(BRUTAL), Vec3::ONE),
        ("brutal over black", Some(BRUTAL), Vec3::ZERO),
    ] {
        visit(&View {
            called,
            theme: Theme::new(theme),
            styles: &styles,
            scene,
        });
    }
}

impl View<'_> {
    /// What `prop` of `style`, or of its `part`, is in `state`: the state's of the style or of
    /// those it extends, then the style's own or theirs.
    fn given(&self, style: &str, part: Option<&str>, state: &str, prop: &str) -> Option<&str> {
        let bodies = || {
            chain(self.styles, style).filter_map(|style| match part {
                Some(part) => style.block(&format!("part {part}")),
                None => Some(style),
            })
        };
        let in_state = bodies().find_map(|body| body.block(state)?.get(prop));
        in_state.or_else(|| bodies().find_map(|body| body.get(prop)))
    }

    /// `ground` under the fill of `style`, or of its `part`, at each end of a shade.
    fn filled(&self, style: &str, part: Option<&str>, state: &str, ground: Vec3) -> Vec<Vec3> {
        let fill = self.given(style, part, state, "fill");
        let fill = fill.map(|fill| self.theme.parts(fill)).unwrap_or_default();
        let colors = fill.into_iter().filter_map(|part| match part {
            Part::Color(color) => Some(over(color, ground)),
            _ => None,
        });
        let colors: Vec<Vec3> = colors.collect();
        if colors.is_empty() {
            vec![ground]
        } else {
            colors
        }
    }

    /// The border of `style`, or of its `part`, over `ground`, if it has one.
    fn edge(&self, style: &str, part: Option<&str>, state: &str, ground: Vec3) -> Option<Vec3> {
        match self.theme.parts(self.given(style, part, state, "border")?)[..] {
            [Part::Number(width), Part::Color(color)] if width > 0.0 => Some(over(color, ground)),
            _ => None,
        }
    }

    fn under(&self, on: On) -> Vec3 {
        let [shade, end] = ["$color.shade", "$color.shade.end"].map(|name| self.theme.color(name));
        match on {
            On::Scene => self.scene,
            On::Page => over(shade, self.scene),
            On::Menu => {
                // Shades mix with their alpha multiplied in, as panels do.
                let alpha = (shade.w + end.w) / 2.0;
                let mixed = (shade.truncate() * shade.w + end.truncate() * end.w) / 2.0;
                mixed + self.scene * (1.0 - alpha)
            }
        }
    }

    /// What's behind the letters of `style`, or of its `part`, in `state`: at their edge, and past
    /// their outline and shadow.
    fn behind(&self, style: &str, part: Option<&str>, state: &str, on: On) -> Vec<[Vec3; 2]> {
        let mut grounds = vec![self.under(on)];
        let mut fill = |style: &str, part: Option<&str>, state: &str| {
            let filled = |&ground: &Vec3| self.filled(style, part, state, ground);
            grounds = grounds.iter().flat_map(filled).collect();
        };
        let in_list = IN_LISTS.contains(&style) || ["setting.number", "widget"].contains(&style);
        if state == "focus" && in_list {
            fill("menu.highlight", None, "");
        }
        match (style, part) {
            (_, None) => {}
            // The list is its own panel, whatever state the drop-down is in.
            (_, Some("option")) => fill(style, Some("options"), ""),
            _ => fill(style, None, state),
        }
        if style == "tab" && state == "selected" {
            fill("tab.underline", None, "");
        }
        fill(style, part, state);
        let [outline, shadow] = ["text.outline", "text.shadow"].map(|effect| {
            let given = self.given(style, part, state, effect);
            given.map(|given| self.theme.parts(given))
        });
        let edge = |ground| match (&outline, &shadow) {
            (Some(outline), Some(shadow)) => rimmed(outline, shadow, ground),
            _ => ground,
        };
        (grounds.into_iter())
            .map(|ground| [edge(ground), ground])
            .collect()
    }
}

/// `ground` at the letters' very edge, under their shadow and outline, as text.slang draws them.
fn rimmed(outline: &[Part], shadow: &[Part], ground: Vec3) -> Vec3 {
    let [Part::Number(wide), Part::Color(rim)] = *outline else {
        panic!("{outline:?}");
    };
    let [
        Part::Number(x),
        Part::Number(y),
        Part::Number(blur),
        Part::Color(shade),
    ] = *shadow
    else {
        panic!("{shadow:?}");
    };
    // The shadow falls from the outline, and its edge fades over `blur` each way. One set off
    // further than that leaves the letters' other side bare.
    let reach = wide - Vec2::new(x, y).length();
    let covers = match blur > 0.0 {
        true => eased(0.5 + 0.5 * reach / blur),
        false => f32::from(u8::from(reach >= 0.0)),
    };
    let shaded = over(shade.with_w(shade.w * covers), ground);
    if wide > 0.0 {
        over(rim, shaded)
    } else {
        shaded
    }
}

fn eased(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// `color` over opaque `ground`, in linear light.
fn over(color: Vec4, ground: Vec3) -> Vec3 {
    color.truncate() * color.w + ground * (1.0 - color.w)
}

/// WCAG's contrast of two linear colors, from 1 to 21.
fn contrast(a: Vec3, b: Vec3) -> f32 {
    let [a, b] = [a, b].map(|color| color.dot(Vec3::new(0.2126, 0.7152, 0.0722)) + 0.05);
    a.max(b) / a.min(b)
}

#[test]
fn contrast_is_wcag_s() {
    let color = |text: &str| hex(text).expect("a color").truncate();
    let ratio = |a: &str, b: &str| contrast(color(a), color(b));
    assert!((ratio("#ffffff", "#000000") - 21.0).abs() < 0.01);
    assert!((ratio("#767676", "#ffffff") - 4.54).abs() < 0.01);
}

// --- reading the files ---

/// Tokens by name, each as it's written.
fn tokens(text: &str) -> BTreeMap<String, String> {
    let text = uncommented(text);
    let lines = text.lines().filter(|line| !line.trim().is_empty());
    let pairs = lines.map(|line| {
        let (name, value) = line.split_once(':').expect("a token");
        (name.trim().to_owned(), value.trim().to_owned())
    });
    pairs.collect()
}

/// The default theme's tokens, with another's over them.
struct Theme(BTreeMap<String, String>);

#[derive(Clone, Debug, PartialEq)]
enum Part {
    Number(f32),
    Color(Vec4),
    Word(String),
}

impl Theme {
    fn new(over: Option<&str>) -> Self {
        let mut all = tokens(DEFAULT);
        all.extend(over.map(tokens).into_iter().flatten());
        Self(all)
    }

    /// The parts of `value`, tokens resolved.
    fn parts(&self, value: &str) -> Vec<Part> {
        let mut parts = Vec::new();
        for word in value.split_whitespace() {
            let (name, alpha) = word.split_once('@').unwrap_or((word, "1"));
            if let Some(token) = name.strip_prefix('$') {
                let given = self.0.get(token);
                parts.extend(self.parts(given.unwrap_or_else(|| panic!("no `{token}`"))));
            } else if name.starts_with('#') {
                parts.push(Part::Color(hex(name).expect("a color")));
            } else if let Ok(number) = name.parse() {
                parts.push(Part::Number(number));
            } else {
                parts.push(Part::Word(name.to_owned()));
            }
            if let (Some(Part::Color(color)), Ok(alpha)) = (parts.last_mut(), alpha.parse::<f32>())
            {
                color.w *= alpha;
            }
        }
        parts
    }

    fn color(&self, value: &str) -> Vec4 {
        match self.parts(value)[..] {
            [Part::Color(color)] => color,
            ref parts => panic!("{value}: {parts:?}"),
        }
    }

    fn number(&self, value: &str) -> f32 {
        match self.parts(value)[..] {
            [Part::Number(number)] => number,
            ref parts => panic!("{value}: {parts:?}"),
        }
    }
}

/// What braces hold, and what's before them: `style menu.item`, `focus`, `part knob`.
#[derive(Clone, Debug, Default)]
struct Block {
    head: String,
    props: Vec<(String, String)>,
    blocks: Vec<Self>,
}

impl Block {
    fn get(&self, prop: &str) -> Option<&str> {
        let found = self.props.iter().find(|(name, _)| name == prop);
        found.map(|(_, value)| &**value)
    }

    fn block(&self, head: &str) -> Option<&Self> {
        self.blocks.iter().find(|block| block.head == head)
    }

    /// Visits every block in it with its path.
    fn each(&self, visit: &mut dyn FnMut(&str, &Self)) {
        fn walk(path: &str, block: &Block, visit: &mut dyn FnMut(&str, &Block)) {
            visit(path, block);
            for inner in &block.blocks {
                walk(&format!("{path} / {}", inner.head), inner, visit);
            }
        }
        for block in &self.blocks {
            walk(&block.head, block, visit);
        }
    }
}

fn uncommented(text: &str) -> String {
    let lines = text.lines();
    let bare = lines.map(|line| line.split_once("//").map_or(line, |(line, _)| line));
    bare.collect::<Vec<_>>().join("\n")
}

/// Reads a `.ui` file that's known to be well formed.
fn read(text: &str) -> Block {
    let text = uncommented(text);
    let mut chars = text.chars().peekable();
    let root = read_block(String::new(), &mut chars);
    assert_eq!(chars.next(), None, "braces match");
    root
}

fn read_block(head: String, chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Block {
    let mut block = Block {
        head,
        ..Block::default()
    };
    let mut word = String::new();
    while let Some(c) = chars.next() {
        match c {
            '}' => return block,
            '{' => {
                let head = std::mem::take(&mut word).trim().to_owned();
                block.blocks.push(read_block(head, chars));
            }
            '"' => {
                word.push(c);
                word.extend(chars.by_ref().take_while(|&c| c != '"'));
                word.push(c);
            }
            '\n' | ';' => word.clear(),
            // `style danger: menu.item` is a head. Any other colon is a property's.
            ':' if !word.trim().starts_with("style ") => {
                let mut value = String::new();
                let mut open = 0;
                while let Some(&c) = chars.peek() {
                    match c {
                        '\n' | ';' => break,
                        '}' if open == 0 => break,
                        '{' => open += 1,
                        '}' => open -= 1,
                        _ => {}
                    }
                    value.push(c);
                    chars.next();
                }
                let name = std::mem::take(&mut word).trim().to_owned();
                block.props.push((name, value.trim().to_owned()));
            }
            _ => word.push(c),
        }
    }
    block
}

/// The library's styles by name. A style's `head` keeps the one it extends: `style tab: menu.item`.
fn library_styles() -> BTreeMap<String, Block> {
    let styles = read(LIBRARY).blocks.into_iter().filter_map(|block| {
        let name = block.head.strip_prefix("style ")?;
        let name = name.split(':').next().expect("a name").trim().to_owned();
        Some((name, block))
    });
    styles.collect()
}

/// `style`, then each that it extends.
fn chain<'a>(
    styles: &'a BTreeMap<String, Block>,
    style: &str,
) -> impl Iterator<Item = &'a Block> + use<'a> {
    let find = move |name: &str| {
        let found = styles.get(name);
        found.unwrap_or_else(|| panic!("no style `{name}`"))
    };
    std::iter::successors(Some(find(style)), move |style| {
        let (_, parent) = style.head.split_once(':')?;
        Some(find(parent.trim()))
    })
}
