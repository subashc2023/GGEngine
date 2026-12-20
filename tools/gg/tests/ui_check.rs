//! `gg ui check`, run as it's called: what it prints, and how it exits.

#![allow(clippy::let_underscore_must_use, reason = "tests discard freely")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

/// A project in a folder of its own, removed as it drops.
struct Game(PathBuf);

impl Game {
    /// A game of `files`, each its path and its text, beside a project's own.
    fn new(test: &str, files: &[(&str, &str)]) -> Self {
        let dir = std::env::temp_dir().join(format!("gg-ui-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let project = "(\n    game: \"lantern\",\n    assets: \".\",\n    scenes: [\n        \
                       \"scenes\",\n    ],\n    start: \"scenes/main.ron\",\n)\n";
        let game = Self(dir);
        game.write("project.ron", project);
        game.write("Cargo.toml", "[package]\nname = \"lantern\"\n");
        for (path, text) in files {
            game.write(path, text);
        }
        game
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().expect("a folder")).expect("the folder");
        fs::write(path, text).expect("the file");
    }

    /// Runs `gg ui check ARGS` in the game's folder.
    fn check(&self, args: &[&str]) -> Checked {
        check(&self.0, args)
    }
}

impl Drop for Game {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// What a check printed: its faults, its last line, and how it exited.
struct Checked {
    faults: Vec<Value>,
    whole: Value,
    exit: Option<i32>,
    error: String,
}

impl Checked {
    /// Each fault's file, line, column and code, as `ui/hud.ui:3:5 ui.no_token`.
    fn places(&self) -> Vec<String> {
        let place = |fault: &Value| {
            let word = |name: &str| fault[name].as_str().unwrap_or_default().to_owned();
            let number = |name: &str| fault[name].as_u64().unwrap_or_default();
            let at = format!("{}:{}:{}", word("file"), number("line"), number("column"));
            format!("{at} {}", word("code"))
        };
        self.faults.iter().map(place).collect()
    }

    /// The one fault's message.
    #[track_caller]
    fn message(&self) -> &str {
        assert_eq!(self.faults.len(), 1, "{:?}", self.faults);
        self.faults[0]["message"].as_str().expect("a message")
    }

    #[track_caller]
    fn passes(&self) {
        assert_eq!(self.places(), [""; 0], "{:?}", self.faults);
        assert_eq!(self.whole["ui_check"], "passed");
        assert_eq!(self.exit, Some(0));
    }
}

fn check(dir: &Path, args: &[&str]) -> Checked {
    let run = Command::new(env!("CARGO_BIN_EXE_gg"))
        .args(["ui", "check"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("gg");
    let out = String::from_utf8(run.stdout).expect("UTF-8");
    let lines = out.lines().map(serde_json::from_str);
    let mut faults: Vec<Value> = lines.collect::<Result<_, _>>().expect("lines of JSON");
    let whole = faults.pop().unwrap_or(Value::Null);
    if whole["faults"].as_u64().is_some() {
        let of = |level: &str| {
            faults
                .iter()
                .filter(|fault| fault["level"] == level)
                .count()
        };
        assert_eq!(whole["faults"], of("error"));
        assert_eq!(whole["warnings"], of("warning"));
        let failed = if of("error") == 0 { 0 } else { 1 };
        assert_eq!(run.status.code(), Some(failed), "{whole}");
    }
    Checked {
        faults,
        whole,
        exit: run.status.code(),
        error: String::from_utf8(run.stderr).expect("UTF-8"),
    }
}

const COMMON: &str = "\
component Purse(gold) {
    row { image { source: \"ui/coin.png\"; height: 1em }; text \"{gold}\" { style: hud.value } }
}
";

const HUD: &str = "\
use \"ui/common.ui\"
data { gold: 0; icon: \"\" }
style sign { text.font: fonts/Caveat.ttf; sound.focus: gg:move }
column { anchor: start start
    Purse { gold: \"{gold}\" }
    text \"LANTERN\" { style: sign }
    image { source: {icon}; width: 24 }
}
";

const NIGHT: &str = "color.glow: #ffb454\nsound.confirm: sounds/whoosh.sound\n";

/// A game whose files are right, its assets empty files.
fn lantern(test: &str) -> Game {
    Game::new(
        test,
        &[
            ("ui/common.ui", COMMON),
            ("ui/hud.ui", HUD),
            ("ui/night.theme", NIGHT),
            ("ui/coin.png", ""),
            ("fonts/Caveat.ttf", ""),
            ("sounds/whoosh.sound", ""),
            ("target/ui/broken.ui", "("),
        ],
    )
}

/// Without a file it checks every one of the project, a build's output left out. A file is named
/// from where gg runs, or else from the asset root.
#[test]
fn good_files_pass() {
    let game = lantern("good");
    let whole = game.check(&[]);
    whole.passes();
    assert_eq!(whole.whole["files"], 3);
    assert_eq!(whole.whole["theme"], "the engine's default");
    let themed = game.check(&["ui/hud.ui", "--theme", "ui/night.theme"]);
    themed.passes();
    assert_eq!(themed.whole["files"], 1);
    for named in ["hud.ui", "ui/hud.ui"] {
        check(&game.0.join("ui"), &[named, "--theme", "night.theme"]).passes();
    }
    let elsewhere = std::env::temp_dir();
    let project = game.0.to_str().expect("a path");
    check(&elsewhere, &["--project", project]).passes();
}

/// The project's own theme is the one its files are checked with, unless another is named. What
/// names it is in the manifest's line after the start scene's.
#[test]
fn the_projects_theme_is_used() {
    let game = lantern("theme-of-project");
    game.write("ui/shop.ui", "row { fill: $color.glow }");
    assert_eq!(game.check(&[]).places(), ["ui/shop.ui:1:13 ui.no_token"]);
    let project = fs::read_to_string(game.0.join("project.ron")).expect("a manifest");
    let theme = |path: &str| project.replace("\n)", &format!("\n    theme: Some(\"{path}\"),\n)"));
    game.write("project.ron", &theme("ui/night.theme"));
    let themed = game.check(&[]);
    themed.passes();
    assert_eq!(themed.whole["theme"], "ui/night.theme");
    game.write("ui/day.theme", "color.accent: #ffffff\n");
    let other = game.check(&["ui/shop.ui", "--theme", "ui/day.theme"]);
    assert_eq!(other.places(), ["ui/shop.ui:1:13 ui.no_token"]);
    assert_eq!(other.whole["theme"], "ui/day.theme");
    // One that isn't there is told once, and not as each token that it would give.
    game.write("project.ron", &theme("ui/nigth.theme"));
    let gone = game.check(&[]);
    assert_eq!(gone.places(), ["ui/nigth.theme:0:0 ui.no_file"]);
    assert!(
        gone.message().contains("`ui/night.theme`"),
        "{}",
        gone.message()
    );
}

/// A theme's token that's likely misspelled warns, which fails no check. Any UI of the project may
/// read a token of the theme's own.
#[test]
fn a_misspelled_token_of_a_theme_warns() {
    let game = lantern("misspelled");
    let night = format!("{NIGHT}color.acent: #ffffff\ncolor.lin: #ffffff\n");
    game.write("ui/night.theme", &night);
    game.write("ui/shop.ui", "row { fill: $color.lin }");
    for args in [
        &["ui/night.theme"][..],
        &["ui/hud.ui", "--theme", "ui/night.theme"],
    ] {
        let warned = game.check(args);
        assert_eq!(warned.places(), ["ui/night.theme:3:1 ui.no_token"]);
        assert!(
            warned.message().contains("`color.accent`"),
            "{}",
            warned.message()
        );
        assert_eq!(warned.faults[0]["level"], "warning");
        assert_eq!(
            (&warned.whole["faults"], &warned.whole["warnings"]),
            (&0.into(), &1.into())
        );
        assert_eq!(
            (&warned.whole["ui_check"], warned.exit),
            (&"passed".into(), Some(0))
        );
    }
}

/// Interactive UIs without navigation or confirmation prompts warn with `ui.no_prompts`, and
/// `prompts: none` or a `Footer`/`Prompt` silences it.
#[test]
fn an_interactive_ui_without_prompts_warns() {
    let game = lantern("no-prompts");
    game.write(
        "ui/menu.ui",
        "column { button play \"Play\"; button quit \"Quit\" }\n",
    );
    let warned = game.check(&["ui/menu.ui"]);
    assert_eq!(warned.places(), ["ui/menu.ui:1:1 ui.no_prompts"]);
    assert_eq!(warned.faults[0]["level"], "warning");
    assert_eq!(
        (&warned.whole["faults"], &warned.whole["warnings"]),
        (&0.into(), &1.into())
    );
    assert_eq!(
        (&warned.whole["ui_check"], warned.exit),
        (&"passed".into(), Some(0))
    );

    game.write(
        "ui/menu.ui",
        "prompts: none\ncolumn { button play \"Play\"; button quit \"Quit\" }\n",
    );
    game.check(&["ui/menu.ui"]).passes();
}

/// A game's `ui/gg.ui` is the library in place of the engine's, and its files may use the engine's
/// screens.
#[test]
fn a_game_s_own_library_and_the_engines_screens_are_read() {
    let game = lantern("library");
    let engine = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates");
    let library = fs::read_to_string(engine.join("gg-ui/assets/gg.ui")).expect("the library");
    let mine = library + "\nstyle mine { gap: 4 }\n";
    game.write("ui/gg.ui", &mine);
    game.write(
        "ui/shop.ui",
        "use \"ui/front_end/menu.ui\"\nrow { style: mine }",
    );
    game.check(&[]).passes();
    game.write("ui/gg.ui", &mine.replace("gap: 4 }", "gpa: 4 }"));
    let broken = game.check(&[]).places();
    let line = mine.lines().count();
    let at = format!("ui/gg.ui:{line}:14 ui.bad_property");
    assert_eq!(broken, [at, "ui/shop.ui:2:14 ui.no_style".to_owned()]);
    game.write("ui/shop.ui", "use \"ui/front_end/none.ui\"\ntext \"A\"");
    let none = game.check(&["ui/shop.ui"]).places();
    assert_eq!(none[1..], ["ui/shop.ui:1:5 ui.no_file"]);
}

/// The engine's own files and test themes, from the workspace's root.
#[test]
fn the_engines_files_pass() {
    let engine = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    check(
        &engine,
        &[
            "crates/gg-ui/tests/files/brutal.theme",
            "crates/gg-ui/tests/files/poster.theme",
        ],
    )
    .passes();
    let own = [
        "crates/gg-ui/assets/gg.ui",
        "crates/gg-ui/assets/default.theme",
    ];
    let screens = "crates/gg-engine/assets/front_end";
    let files = fs::read_dir(engine.join(screens)).expect("the engine's screens");
    let files = files.filter_map(|file| file.ok()?.file_name().into_string().ok());
    let files = files.filter(|name| name.ends_with(".ui"));
    let files: Vec<String> = files.map(|name| format!("{screens}/{name}")).collect();
    assert!(files.len() >= 8, "{files:?}");
    let own: Vec<&str> = own
        .into_iter()
        .chain(files.iter().map(String::as_str))
        .collect();
    let own = check(&engine, &own);
    own.passes();
    assert_eq!(own.whole.get("note"), None);
    // Outside a project, nothing says whether a game has what a file names.
    let hud = check(&engine, &["crates/gg-ui/tests/files/hud.ui"]);
    hud.passes();
    let note = hud.whole["note"].as_str().expect("a note");
    assert!(note.contains("`--project`"), "{note}");
}

/// Every workspace game's UI files and themes pass `gg ui check` with zero faults and zero
/// warnings.
#[test]
fn the_workspace_games_pass_without_warnings() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for game in [
        "games/showcase",
        "games/cards",
        "games/platformer",
        "games/topdown",
        "games/tps",
    ] {
        let project = workspace.join(game);
        check(&project, &[]).passes();
    }
}

/// Each common mistake is told where it is, with what to write instead.
#[test]
fn each_mistake_is_told_with_its_place() {
    let game = lantern("mistakes");
    let cases = [
        ("buton play", "1:1 ui.no_kind", "`button`"),
        ("button \"PLAY\"", "1:1 ui.bad_name", "`button play`"),
        ("row { widht: 8 }", "1:7 ui.bad_property", "`width`"),
        ("row { width: 8px }", "1:14 ui.bad_value", "`8`"),
        (
            "row { fill: $color.acent }",
            "1:13 ui.no_token",
            "did you mean `$color.accent`?",
        ),
        ("text \"A\" { style: haed }", "1:19 ui.no_style", "`head`"),
        ("Footr", "1:1 ui.no_component", "`Footer`"),
        (
            "Footer { confrim: \"A\" }",
            "1:10 ui.bad_param",
            "`confirm`",
        ),
        ("text \"{gold}\"", "1:8 ui.no_data", "`gold: 0`"),
        (
            "row {\n    text \"A\", text \"B\"\n}",
            "2:13 ui.syntax",
            "`;`",
        ),
    ];
    let paths: Vec<String> = (0..cases.len())
        .map(|at| format!("ui/m{at:02}.ui"))
        .collect();
    for (path, (text, ..)) in paths.iter().zip(cases) {
        game.write(path, text);
    }
    let args: Vec<&str> = paths.iter().map(String::as_str).collect();
    let checked = game.check(&args);
    let places: Vec<String> = paths
        .iter()
        .zip(cases)
        .map(|(path, (_, place, _))| format!("{path}:{place}"))
        .collect();
    assert_eq!(checked.places(), places);
    for (fault, (text, _, says)) in checked.faults.iter().zip(cases) {
        let message = fault["message"].as_str().expect("a message");
        assert!(message.contains(says), "{text}: {message}");
    }
    let reference = checked.whole["reference"].as_str().expect("a reference");
    assert!(reference.contains("gg-ui"), "{reference}");
    assert_eq!(checked.faults[9]["source"], "text \"A\", text \"B\"");
}

/// What another file of the project has is told with how to reach it.
#[test]
fn the_projects_other_files_are_looked_in() {
    let game = lantern("others");
    game.write(
        "ui/shop.ui",
        "Purse { gold: 3 }\ntext \"A\" { text.color: $color.glow }",
    );
    let shop = game.check(&["ui/shop.ui"]);
    let want = [
        "ui/shop.ui:1:1 ui.no_component",
        "ui/shop.ui:2:24 ui.no_token",
    ];
    assert_eq!(shop.places(), want);
    let says = |at: usize| shop.faults[at]["message"].as_str().expect("a message");
    assert!(says(0).contains("`use \"ui/common.ui\"`"), "{}", says(0));
    assert!(says(1).contains("`--theme ui/night.theme`"), "{}", says(1));
    // With the theme, the token is there.
    let themed = game.check(&["ui/shop.ui", "--theme", "ui/night.theme"]);
    assert_eq!(themed.places(), want[..1]);
}

#[test]
fn a_use_that_leads_nowhere_is_told() {
    let game = lantern("use");
    game.write("ui/hud.ui", "use \"common.ui\"\ntext \"A\"");
    let moved = game.check(&["ui/hud.ui"]);
    assert_eq!(moved.places(), ["ui/hud.ui:1:5 ui.no_file"]);
    assert!(
        moved.message().contains("`ui/common.ui`"),
        "{}",
        moved.message()
    );
    // A name's case counts, whatever the file system says.
    game.write("ui/hud.ui", "use \"ui/Common.ui\"\ntext \"A\"");
    let cased = game.check(&["ui/hud.ui"]);
    assert_eq!(cased.places(), ["ui/hud.ui:1:5 ui.no_file"]);
    // What's wrong in a file that's used is told once, in that file.
    game.write("ui/hud.ui", HUD);
    game.write("ui/common.ui", &COMMON.replace("hud.value", "hud.vale"));
    let used = ["ui/common.ui:2:80 ui.no_style"];
    assert_eq!(game.check(&["ui/hud.ui"]).places(), used);
    assert_eq!(game.check(&[]).places(), used);
}

/// An asset that isn't there is told at each place that names it, through a theme and a `use` too.
#[test]
fn missing_assets_are_told() {
    let game = lantern("assets");
    fs::remove_file(game.0.join("ui/coin.png")).expect("removed");
    fs::rename(
        game.0.join("sounds/whoosh.sound"),
        game.0.join("sounds/whoosh.wav"),
    )
    .expect("renamed");
    game.write(
        "ui/hud.ui",
        &HUD.replace("Caveat", "caveat").replace("gg:move", "gg:mov"),
    );
    game.write(
        "ui/night.theme",
        &format!("{NIGHT}font.hand: \"fonts/none.otf\"\n"),
    );
    let places = [
        "ui/common.ui:2:27 asset.no_texture",
        "ui/hud.ui:3:25 asset.no_font",
        "ui/hud.ui:3:56 asset.no_sound",
        "ui/night.theme:2:16 asset.no_sound",
        "ui/night.theme:3:12 asset.no_font",
    ];
    let checked = game.check(&[]);
    assert_eq!(checked.places(), places);
    let says = |at: usize| checked.faults[at]["message"].as_str().expect("a message");
    assert!(says(0).contains("Add the file"), "{}", says(0));
    assert!(
        says(1).contains("did you mean `fonts/Caveat.ttf`?"),
        "{}",
        says(1)
    );
    assert!(says(2).contains("`gg:move`"), "{}", says(2));
    assert!(says(3).contains("`sounds/whoosh.wav`"), "{}", says(3));
}

/// An asset's ID names it, as its ID file has it.
#[test]
fn assets_go_by_their_ids() {
    let game = lantern("ids");
    let id = "(\n    id: \"5f3c9a1e07b2d846\",\n)\n";
    game.write("ui/coin.png.meta", id);
    game.write("ui/hud.ui", "image { source: \"5f3c9a1e07b2d846\" }");
    game.check(&["ui/hud.ui"]).passes();
    game.write(
        "ui/hud.ui",
        "text \"A\" { text.font: \"5f3c9a1e07b2d846\" }",
    );
    let font = game.check(&["ui/hud.ui"]);
    assert_eq!(font.places(), ["ui/hud.ui:1:23 asset.no_font"]);
    assert!(
        font.message().contains("`ui/coin.png`"),
        "{}",
        font.message()
    );
    game.write("ui/hud.ui", "image { source: \"5f3c9a1e07b2d847\" }");
    let none = game.check(&["ui/hud.ui"]);
    assert_eq!(none.places(), ["ui/hud.ui:1:17 asset.no_texture"]);
}

/// A theme that's refused is told, and its own tokens aren't told as missing from every file.
#[test]
fn a_broken_theme_is_told_once() {
    let game = lantern("theme");
    game.write("ui/hud.ui", "row { fill: $color.glow; widht: 8 }");
    game.write("ui/night.theme", "color.glow: #ffb454\nmotion.quick: 0.2\n");
    let want = [
        "ui/night.theme:2:15 ui.bad_value",
        "ui/hud.ui:1:26 ui.bad_property",
    ];
    let checked = game.check(&["ui/hud.ui", "--theme", "ui/night.theme"]);
    assert_eq!(checked.places(), want);
}

/// Bad arguments exit 2. A file that isn't there is a fault, so the others are still checked.
#[test]
fn files_that_cant_be_checked_are_told() {
    let game = lantern("arguments");
    let missing = game.check(&["ui/hdu.ui", "ui/hud.ui"]);
    assert_eq!(missing.places(), ["ui/hdu.ui:0:0 ui.no_file"]);
    assert!(
        missing.message().contains("`ui/hud.ui`"),
        "{}",
        missing.message()
    );
    assert_eq!(missing.whole["files"], 2);
    let other = game.check(&["project.ron"]);
    assert_eq!((other.exit, other.whole), (Some(2), Value::Null));
    assert!(other.error.contains("gg.args"), "{}", other.error);
    let outside = check(&std::env::temp_dir(), &[]);
    assert_eq!(outside.exit, Some(2));
    assert!(outside.error.contains("`--project`"), "{}", outside.error);
}
