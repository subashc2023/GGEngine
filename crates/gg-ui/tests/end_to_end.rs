//! Whole screens run frame by frame, as a game's player and code drive them, and what they paint at
//! marked frames.
//!
//! A menu, settings and a HUD each run 600 frames, in the engine's theme and in the showcase's
//! brutalist one, whose `motion.slide` is `none`.

use crate::stage::{BRUTAL, DT, Files, Stage, said};
use gg_core::math::libm::expf;
use gg_core::math::{Vec2, Vec4, hex};
use gg_ui::{
    By, Data, Edit, FontId, Input, InspectedData, InspectedNode, Key, Kind, Mods, Piece, Rect,
    UiEvent, UiValue, Way, key_of,
};

const MENU: &str = include_str!("files/menu.ui");
const SETTINGS: &str = include_str!("files/settings.ui");
const HUD: &str = include_str!("files/hud.ui");

impl Stage {
    /// Saves `text` over the UI's file, as an editor does while it runs.
    fn save(&mut self, text: &str) {
        let saved = self.library.load("test.ui", text, &mut Files);
        saved.unwrap_or_else(|found| panic!("{}\n{text}", said(&found)));
    }

    fn theme(&mut self, theme: Option<(&str, &str)>) {
        let set = self.library.set_theme(theme);
        set.unwrap_or_else(|found| panic!("{}", said(&found)));
    }

    /// Presses `way` once and lets go.
    fn press(&mut self, way: Way) -> Option<UiEvent> {
        let event = self.send(Input::Move { way, repeat: false });
        self.send(Input::Stop(way));
        event
    }

    fn confirm(&mut self) -> Option<UiEvent> {
        let by = By::Key;
        let event = self.send(Input::Confirm { down: true, by });
        self.send(Input::Confirm { down: false, by });
        event
    }

    /// Clicks where the pointer goes: the events of the press and the release.
    fn click(&mut self, at: Vec2) -> [Option<UiEvent>; 2] {
        self.point(at);
        [true, false].map(|down| self.send(Input::Click { down }))
    }

    fn focused(&self) -> Option<&str> {
        self.ui.focused().map(|name| &**name)
    }

    /// The names of the sounds asked for since the last call.
    fn sounds(&mut self) -> Vec<String> {
        let names = &self.names.sounds;
        (self.ui.sounds())
            .map(|sound| names[sound.0 as usize].clone())
            .collect()
    }

    /// Every text that the last frame drew, in order.
    fn texts(&self) -> Vec<Drawn<'_>> {
        let pieces = self.paint.pieces.iter().enumerate();
        let texts = pieces.filter_map(|(order, piece)| match piece {
            Piece::Text {
                at,
                text,
                size,
                align,
                color,
                ..
            } => {
                let says = &self.paint.text[text.start as usize..text.end as usize];
                Some(Drawn {
                    order,
                    says,
                    at: *at,
                    size: *size,
                    align: align[0].share(),
                    color: *color,
                })
            }
            _ => None,
        });
        texts.collect()
    }

    /// The text that says `says`, if the last frame drew one.
    fn text(&self, says: &str) -> Option<Drawn<'_>> {
        self.texts().into_iter().find(|text| text.says == says)
    }

    /// Every panel that the last frame drew, with its colors, in order.
    fn panels(&self) -> Vec<(usize, Rect, [Vec4; 4])> {
        let pieces = self.paint.pieces.iter().enumerate();
        let panels = pieces.filter_map(|(order, piece)| match piece {
            Piece::Panel { rect, colors, .. } => Some((order, *rect, *colors)),
            _ => None,
        });
        panels.collect()
    }
}

/// A text as it was drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Drawn<'a> {
    /// Its place among the pieces.
    order: usize,
    says: &'a str,
    at: Vec2,
    size: f32,
    align: f32,
    color: Vec4,
}

/// A theme, and what of it the tests know.
#[derive(Clone, Copy)]
struct Look {
    theme: Option<(&'static str, &'static str)>,
    /// Whether `motion.slide`, `motion.quick` and `motion.page` are `none`.
    still: bool,
    /// `type.title` and `type.head`.
    title: f32,
    head: f32,
    danger: &'static str,
    accent: &'static str,
    move_sound: &'static str,
}

const LOOKS: [Look; 2] = [
    Look {
        theme: None,
        still: false,
        title: 112.0,
        head: 48.0,
        danger: "#ff5a4d",
        accent: "#ffffff",
        move_sound: "gg:move",
    },
    Look {
        theme: Some(BRUTAL),
        still: true,
        title: 150.0,
        head: 60.0,
        danger: "#ffe600",
        accent: "#f4f1e8",
        move_sound: "sounds/tick.wav",
    },
];

impl Look {
    /// How far along `motion.slide` is after `frames`, from 0 to 1: the default's is `spring 24`.
    fn slid(&self, frames: u32) -> f32 {
        self.sprung(24.0, frames)
    }

    /// How far along `motion.glide` is after `frames`, from 0 to 1: the default's is `spring 16`.
    fn glided(&self, frames: u32) -> f32 {
        self.sprung(16.0, frames)
    }

    fn sprung(&self, rate: f32, frames: u32) -> f32 {
        let t = rate * frames as f32 * DT;
        if self.still {
            1.0
        } else {
            1.0 - (1.0 + t) * expf(-t)
        }
    }
}

/// How far along `ease seconds` is after `frames`.
fn eased(seconds: f32, frames: u32) -> f32 {
    let t = (frames as f32 * DT / seconds).min(1.0);
    t * t * (3.0 - 2.0 * t)
}

/// How far along `ease seconds arrive` is after `frames`.
fn arrived(seconds: f32, frames: u32) -> f32 {
    let left = 1.0 - (frames as f32 * DT / seconds).min(1.0);
    1.0 - left * left * left * left
}

#[track_caller]
fn near(is: f32, wanted: f32, by: f32) {
    assert!((is - wanted).abs() <= by, "{is}, not {wanted}");
}

fn color(text: &str) -> Vec4 {
    hex(text).expect("a color")
}

fn focused(name: &str) -> Option<UiEvent> {
    Some(UiEvent::Focused(name.into()))
}

#[track_caller]
fn says<'a>(stage: &'a Stage, says: &str) -> Drawn<'a> {
    let text = stage.text(says);
    text.unwrap_or_else(|| panic!("a text that says {says}"))
}

/// The highlight that's under the row or entry that says `says`, though it's at another: the last
/// wide panel drawn before the first of them, with its color at the left.
#[track_caller]
fn highlight(stage: &Stage, says: &str) -> (Rect, Vec4) {
    let first = stage.text(says).expect("the first row").order;
    let wide = |rect: &Rect| rect.size.x > 100.0 && rect.size.y < 150.0;
    let panels = stage.panels().into_iter();
    let mut before = panels.filter(|(order, rect, _)| *order < first && wide(rect));
    let (_, rect, colors) = before.next_back().expect("a highlight");
    (rect, colors[0])
}

/// A long title breaks at the same words all the way from its large size to its small one, with a
/// width in ems.
#[test]
fn a_title_that_glides_keeps_its_lines() {
    let mut stage = Stage::new(
        None,
        r#"data { small: false }
        style long: title { width: 10em }
        text it "THE LONG WAY TO THE HARBOR" { style: long; wrap: true; flag small: {small} }"#,
    );
    stage.run(60);
    let lines = |stage: &Stage| {
        let texts: Vec<String> = (stage.texts().iter())
            .map(|text| text.says.to_owned())
            .collect();
        (texts, stage.texts()[0].size)
    };
    let (before, large) = lines(&stage);
    assert!(before[0].contains('\n'), "{before:?}");
    stage.ui.set("small", true);
    let mut sizes = vec![large];
    for _ in 0..40 {
        stage.run(1);
        let (now, size) = lines(&stage);
        assert_eq!(now, before, "at {size}");
        sizes.push(size);
    }
    assert!(sizes.is_sorted_by(|a, b| a >= b) && sizes[40] < large / 2.0);
}

// --- the menu ---

/// The title glides to its size over the menu, entries arrive in turn, and the highlight goes from
/// one to the next.
#[test]
fn a_menu_runs() {
    for look in LOOKS {
        let mut stage = Stage::new(look.theme, MENU);
        stage.run(96);
        assert_eq!(
            stage.text("SHOWCASE").map(|text| text.size),
            Some(look.title)
        );
        let prompt = stage.text("PRESS ANY BUTTON").expect("the prompt");
        near(prompt.color.w, 0.45, 1e-3);
        assert!(stage.text("SCENES").is_none() && stage.focused().is_none());

        stage.ui.set("stage", "menu");
        stage.run(3);
        let size = stage.text("SHOWCASE").expect("the title").size;
        near(
            size,
            look.title + (look.head - look.title) * look.glided(3),
            0.1,
        );
        let alpha = |stage: &Stage, says| stage.text(says).map_or(0.0, |text| text.color.w);
        let [scenes, settings, credits] =
            ["SCENES", "SETTINGS", "CREDITS"].map(|says| alpha(&stage, says));
        assert!(
            scenes > settings && settings > 0.0 && credits == 0.0,
            "in turn"
        );
        let left = alpha(&stage, "PRESS ANY BUTTON");
        assert_eq!(left > 0.0, !look.still, "it leaves by `motion.page`");
        stage.run(51);

        assert_eq!(stage.press(Way::Down), focused("entry:scenes"));
        stage.run(30);
        let from = stage.rect("entry:scenes");
        let (rect, rest) = highlight(&stage, "SCENES");
        assert_eq!((rect.at.y, rect.size), (from.at.y, from.size));
        stage.sounds();
        assert_eq!(stage.press(Way::Down), focused("entry:settings"));
        assert_eq!(stage.sounds(), [look.move_sound]);
        for frame in 1..=20 {
            stage.run(1);
            let way = stage.rect("entry:settings").at.y - from.at.y;
            let (rect, _) = highlight(&stage, "SCENES");
            near(rect.at.y, from.at.y + way * look.slid(frame), 0.6);
        }

        // Held, the focus goes on and stops at the end. Pressed there again, it goes round.
        assert_eq!(stage.frames, 200);
        let down = Input::Move {
            way: Way::Down,
            repeat: false,
        };
        assert_eq!(stage.send(down), focused("entry:credits"));
        let held: Vec<_> = (0..40).filter_map(|_| stage.frame()).collect();
        assert_eq!(held, [focused("entry:quit").expect("one")]);
        assert_eq!(stage.sounds().last().map(String::as_str), Some("gg:deny"));
        stage.send(Input::Stop(Way::Down));
        assert_eq!(stage.press(Way::Down), focused("entry:scenes"));
        stage.run(60);
        assert_eq!(highlight(&stage, "SCENES").1, rest);

        assert_eq!(
            stage.confirm(),
            Some(UiEvent::Pressed("entry:scenes".into()))
        );
        stage.run(2);
        let (_, flash) = highlight(&stage, "SCENES");
        assert!((flash - rest).abs().max_element() > 0.05, "a flash");
        stage.run(58);
        assert_eq!(highlight(&stage, "SCENES").1, rest);

        stage.ui.set("stage", "title");
        stage.run(2);
        assert_eq!(stage.text("QUIT").is_some(), !look.still);
        stage.run(98);
        assert!(stage.text("QUIT").is_none());
        assert_eq!(
            stage.text("SHOWCASE").map(|text| text.size),
            Some(look.title)
        );
        assert_eq!(stage.focused(), None);
        stage.ui.set("stage", "menu");
        stage.run(140);
        assert_eq!(stage.focused(), Some("entry:scenes"), "as it was left");
        assert_eq!(stage.frames, 600);
        let before = stage.paint.clone();
        stage.run(1);
        assert_eq!(stage.paint, before, "all at rest");
        stage.assert_no_warnings();
    }
}

// --- settings ---

/// A game's settings, and the code of its screen.
struct Settings {
    tab: &'static str,
    hdr: bool,
    volume: i32,
    /// How many rows follow, so the list scrolls.
    more: usize,
}

impl Settings {
    fn new() -> Self {
        Self {
            tab: "display",
            hdr: true,
            volume: 80,
            more: 20,
        }
    }

    /// Writes every row, each frame, as code that keeps no track of what it wrote does.
    fn fill(&self, stage: &mut Stage) {
        stage.ui.set("tab", self.tab);
        let mut rows = stage.ui.list("rows");
        (rows.item("hdr").set("label", "HDR"))
            .set("shape", "toggle")
            .set("text", if self.hdr { "On" } else { "Off" })
            .set("on", self.hdr);
        if self.hdr {
            (rows.item("peak").set("label", "Peak brightness"))
                .set("shape", "choice")
                .set("text", "1,000 nits");
        }
        (rows.item("volume").set("label", "Main volume"))
            .set("shape", "slider")
            .set_fmt("text", format_args!("{}%", self.volume))
            .set("fraction", self.volume as f32 / 100.0);
        for at in 0..self.more {
            (rows
                .item(format!("more{at}").as_str())
                .set("shape", "button"))
            .set_fmt("label", format_args!("Row {at}"));
        }
    }

    fn on(&mut self, event: Option<UiEvent>) {
        match event {
            Some(UiEvent::Changed(name, value)) => match (key_of(&name), value) {
                (Some("hdr"), UiValue::On(on)) => self.hdr = on,
                (Some("volume"), UiValue::Number(to)) => self.volume = (to * 100.0).round() as i32,
                _ => panic!("{name}"),
            },
            Some(UiEvent::Stepped { name, by, .. }) if key_of(&name) == Some("volume") => {
                self.volume = (self.volume + by * 10).clamp(0, 100);
            }
            Some(UiEvent::Next(by)) => self.tab = if by > 0 { "audio" } else { "display" },
            _ => {}
        }
    }

    /// `count` frames, each after the rows are written.
    fn run(&mut self, stage: &mut Stage, count: u32) {
        for _ in 0..count {
            self.fill(stage);
            let event = stage.frame();
            self.on(event);
        }
    }
}

/// Rows come and go as code writes the list, and those below close up. The highlight stays with the
/// focus as the list scrolls.
#[test]
fn settings_run() {
    for look in LOOKS {
        let (mut stage, mut code) = (Stage::new(look.theme, SETTINGS), Settings::new());
        code.fill(&mut stage);
        stage.ui.focus("row:hdr").expect("a row");
        code.run(&mut stage, 60);
        assert_eq!(stage.focused(), Some("row:hdr"));

        // A row leaves from where it was, as those below glide up.
        let [was, peak] = ["row:volume", "row:peak"].map(|row| stage.rect(row).at.y);
        let label = |stage: &Stage, says| {
            stage
                .text(says)
                .map(|text: Drawn<'_>| (text.at.y, text.color.w))
        };
        let (at, alpha) = label(&stage, "Peak brightness").expect("there");
        let event = stage.confirm();
        assert_eq!(
            event,
            Some(UiEvent::Changed("row:hdr".into(), UiValue::On(false)))
        );
        code.on(event);
        code.run(&mut stage, 2);
        match label(&stage, "Peak brightness") {
            Some((y, fading)) => {
                assert_eq!(y, at, "where it was");
                near(fading, alpha * (1.0 - arrived(0.09, 2)), 1e-3);
                assert!(!look.still);
            }
            None => assert!(look.still, "its `leave` takes no time"),
        }
        near(
            stage.rect("row:volume").at.y,
            was + (peak - was) * look.slid(2),
            0.6,
        );
        assert!(stage.ui.rect("row:peak").is_none());
        code.run(&mut stage, 58);
        assert!(label(&stage, "Peak brightness").is_none());
        assert_eq!(stage.rect("row:volume").at.y, peak);

        // A slider that's code's steps as code answers, and refuses at the end.
        assert_eq!(stage.press(Way::Down), focused("row:volume"));
        code.run(&mut stage, 1);
        stage.sounds();
        for (says, sound) in [
            ("90%", "gg:change"),
            ("100%", "gg:change"),
            ("100%", "gg:deny"),
        ] {
            let event = stage.press(Way::Right);
            assert!(
                matches!(event, Some(UiEvent::Stepped { by: 1, .. })),
                "{event:?}"
            );
            code.on(event);
            code.run(&mut stage, 3);
            assert_eq!(stage.sounds(), [sound]);
            assert!(stage.text(says).is_some(), "{says}");
        }
        // Dragged, it's the pointer's, though code writes the rows each frame.
        let row = stage.rect("row:volume");
        let track = stage.panels().into_iter().rfind(|(_, rect, _)| {
            rect.size.y < 12.0 && rect.size.x > 190.0 && row.contains(rect.middle())
        });
        let (_, track, _) = track.expect("its track");
        let along = |share: f32| Vec2::new(track.at.x + track.size.x * share, row.middle().y);
        stage.point(along(0.5));
        let mut event = stage.send(Input::Click { down: true });
        for (says, next) in [("50%", 0.25), ("25%", 0.3), ("30%", 0.3)] {
            code.on(event);
            code.run(&mut stage, 1);
            assert!(stage.text(says).is_some(), "{says}");
            event = stage.point(along(next));
        }
        assert_eq!(stage.send(Input::Click { down: false }), None);

        // Down the list one row at a time, the highlight is the focused row's, and stays where it
        // is on the view while the list scrolls under it.
        let list = stage.rect("rows");
        let mut scrolls = 0;
        for at in 0..code.more {
            let before = stage.rect("row:more0").at.y;
            assert_eq!(stage.press(Way::Down), focused(&format!("row:more{at}")));
            let from = highlight_in(&stage, list).at.y;
            code.run(&mut stage, 4);
            let on_its_way = highlight_in(&stage, list).at.y;
            code.run(&mut stage, 16);
            let row = stage.rect(&format!("row:more{at}"));
            let landed = highlight_in(&stage, list);
            near(landed.at.y, row.at.y, 0.6);
            assert!(
                row.at.y >= list.at.y && row.end().y <= list.end().y,
                "in view"
            );
            let up = before - stage.rect("row:more0").at.y;
            if (up - row.size.y - 6.0).abs() < 2.0 {
                scrolls += 1;
                near(on_its_way, from, 1.5);
            }
        }
        assert!(scrolls > 5, "{scrolls}");

        // The underline goes to the chosen tab.
        let [display, audio] = ["tab:display", "tab:audio"].map(|tab| stage.rect(tab));
        code.on(stage.send(Input::Next(1)));
        code.run(&mut stage, 3);
        let underline = stage.panels().into_iter().find(|(_, rect, _)| {
            (rect.end().y - display.end().y).abs() < 1.0 && rect.size.x < 200.0
        });
        let (_, underline, _) = underline.expect("an underline");
        let way = audio.at.x - display.at.x;
        near(underline.at.x, display.at.x + way * look.slid(3), 1.0);
        assert!(stage.frames < 600);
        let left = 600 - stage.frames;
        code.run(&mut stage, left);
        stage.assert_no_warnings();
    }
}

/// The highlight of a list in `list`: the widest panel in it that isn't a row's part.
#[track_caller]
fn highlight_in(stage: &Stage, list: Rect) -> Rect {
    let panels = stage.panels().into_iter().map(|(_, rect, _)| rect);
    let mut inside = panels.filter(|rect| {
        rect.at.x >= list.at.x && rect.end().x <= list.end().x && rect.size.x > 300.0
    });
    inside.next_back().expect("a highlight")
}

// --- the HUD ---

/// A bar's fill goes to its value and its trail after it. A number flashes as it changes.
#[test]
fn a_hud_runs() {
    for look in LOOKS {
        let mut stage = Stage::new(look.theme, HUD);
        stage.ui.set("gold", 0);
        stage.run(60);
        assert_eq!(says(&stage, "0").size, look.head);
        stage.ui.set("gold", 25);
        stage.run(1);
        let flash = says(&stage, "25");
        near(flash.size, look.head * (1.12 - 0.12 * eased(0.3, 1)), 0.1);
        near(flash.color.z, color(look.accent).z, 0.05);
        stage.run(19);
        let rest = says(&stage, "25");
        assert_eq!((rest.size, rest.at), (look.head, says(&stage, "25").at));

        // What's lost stays a moment.
        let bar = stage.rect("health");
        let shares = |stage: &Stage| {
            let panels = stage.panels().into_iter().filter(|(_, rect, _)| {
                (rect.at - bar.at).abs().max_element() < 1.0 && rect.size.y < 12.0
            });
            let parts: Vec<_> = panels
                .map(|(_, rect, colors)| (rect.size.x / 320.0, colors[0]))
                .collect();
            let [track, trail, fill] = parts[..] else {
                panic!("a track, a trail and a fill: {parts:?}");
            };
            assert_eq!(track.0, 1.0);
            [trail, fill]
        };
        assert_eq!(shares(&stage).map(|(share, _)| share), [1.0, 1.0]);
        stage.ui.set("health", 0.4_f32);
        for frame in 1..=40 {
            stage.run(1);
            let [trail, fill] = shares(&stage);
            near(trail.0, 1.0 - 0.6 * eased(0.6, frame), 0.003);
            near(fill.0, 1.0 - 0.6 * eased(0.15, frame), 0.003);
        }
        stage.ui.set("health", 0.2_f32);
        stage.run(60);
        let [trail, fill] = shares(&stage);
        near(trail.0, 0.2, 0.003);
        near((fill.1 - color(look.danger)).abs().max_element(), 0.0, 1e-3);

        // An item that comes pops in where the row has room for it.
        let mut slots = stage.ui.list("slots");
        slots
            .item(1_u32)
            .set("icon", "ui/sword.png")
            .set("count", 1);
        slots.item(7_u32).set("icon", "ui/bomb.png").set("count", 3);
        drop(slots);
        stage.run(1);
        let pops = stage.rect("slot:7");
        assert!(pops.size.x < 72.0, "{pops:?}");
        stage.run(59);
        let [sword, bomb] = ["slot:1", "slot:7"].map(|slot| stage.rect(slot));
        assert_eq!(bomb.size, Vec2::splat(72.0));
        assert_eq!(bomb.at.x, sword.end().x + 6.0);
        assert!(stage.text("3").is_some() && stage.text("1").is_some());

        stage.ui.set("over", true);
        stage.run(1);
        assert!(stage.text("GAME OVER").expect("it fades in").color.w < 1.0);
        let left = 600 - stage.frames;
        stage.run(left);
        assert_eq!(stage.text("GAME OVER").expect("there").color.w, 1.0);
        stage.assert_no_warnings();
    }
}

// --- files and themes that change as it runs ---

/// Settings halfway down their list, on their way to the next row: the highlight, the scroll, a
/// slider's fill and a row that leaves.
fn midway(look: Look) -> (Stage, Settings) {
    let (mut stage, mut code) = (Stage::new(look.theme, SETTINGS), Settings::new());
    code.fill(&mut stage);
    stage.ui.focus("row:more12").expect("a row");
    code.run(&mut stage, 60);
    assert_eq!(stage.press(Way::Down), focused("row:more13"));
    (code.hdr, code.volume) = (false, 20);
    code.run(&mut stage, 3);
    (stage, code)
}

/// A file saved as it runs, with nothing of it moved, shows in no frame.
#[test]
fn a_reload_in_the_middle_of_everything_does_not_show() {
    for look in LOOKS {
        let (mut stage, mut code) = midway(look);
        let (mut twin, mut other) = midway(look);
        assert_eq!(stage.paint, twin.paint, "they run alike");
        for saved in 0..12 {
            stage.save(&format!(
                "// Saved {saved}.\nstyle extra{saved} {{ opacity: 0.5 }}\n{SETTINGS}"
            ));
            for _ in 0..saved {
                code.run(&mut stage, 1);
                other.run(&mut twin, 1);
                assert_eq!(
                    stage.paint, twin.paint,
                    "save {saved}, frame {}",
                    stage.frames
                );
            }
        }
    }
}

/// A node added above the list moves it down, and takes neither the focus, the scroll nor what was
/// on its way.
#[test]
fn a_reload_that_adds_a_node_keeps_the_rest_s_state() {
    let look = LOOKS[0];
    let (mut stage, mut code) = midway(look);
    let (mut twin, mut other) = midway(look);
    let added = SETTINGS.replace("    row body {", "    text note \"NEW\"\n    row body {");
    stage.save(&added);
    code.run(&mut stage, 1);
    other.run(&mut twin, 1);
    assert_eq!(stage.focused(), Some("row:more13"));
    // It's as tall as a line and the gap over it.
    let down = 28.0 * 1.2 + 36.0;
    let in_list = |stage: &Stage| {
        let list = stage.rect("rows");
        (
            list,
            highlight_in(stage, list).at.y - stage.rect("row:more13").at.y,
        )
    };
    let ((list, off), (was, wanted)) = (in_list(&stage), in_list(&twin));
    near(list.at.y, was.at.y + down, 1.0);
    assert!(wanted.abs() > 1.0, "still on its way: {wanted}");
    near(off, wanted, 1.0);
    code.run(&mut stage, 60);
    other.run(&mut twin, 60);
    let up = |stage: &Stage| stage.rect("row:more5").at.y - stage.rect("rows").at.y;
    let (less, further) = (was.size.y - list.size.y, up(&twin) - up(&stage));
    assert!(
        further > -1.0 && further < less + 1.0,
        "as far as its room shrank: {further}"
    );
    let row = stage.rect("row:more13");
    assert!(
        row.at.y > list.at.y && row.end().y < list.end().y,
        "in view"
    );
}

/// What a frame draws, with the names of its fonts instead of their numbers.
fn drawn(stage: &Stage) -> Vec<String> {
    let pieces = stage.paint.pieces.iter().map(|piece| match piece {
        Piece::Text { font, text, .. } => {
            let mut plain = piece.clone();
            if let Piece::Text { font, text, .. } = &mut plain {
                (*font, *text) = (FontId::DEFAULT, 0..0);
            }
            let says = &stage.paint.text[text.start as usize..text.end as usize];
            format!(
                "{says} in {}: {plain:?}",
                stage.names.fonts[font.0 as usize - 1]
            )
        }
        piece => format!("{piece:?}"),
    });
    pieces.collect()
}

/// A theme set as it runs restyles all of it, and takes nothing else: it comes to what it'd be had
/// the theme been there from the start.
#[test]
fn a_theme_swapped_as_it_runs_takes_no_state() {
    for [from, to] in [[LOOKS[0], LOOKS[1]], [LOOKS[1], LOOKS[0]]] {
        let run = |first: Look| {
            let (mut stage, mut code) = midway(first);
            stage.theme(to.theme);
            code.run(&mut stage, 1);
            assert_eq!(stage.focused(), Some("row:more13"));
            // To the end, where every theme has the list scrolled as far as it goes.
            while stage.focused() != Some("row:more19") {
                stage.press(Way::Down);
                code.run(&mut stage, 1);
            }
            code.run(&mut stage, 120);
            stage
        };
        let (swapped, always) = (run(from), run(to));
        assert_eq!(swapped.ui.inspect(), always.ui.inspect());
        assert_eq!(drawn(&swapped), drawn(&always));
    }
}

// --- what only whole frames show ---

/// The focused row stays in view as the player makes text larger, and one the player scrolled away
/// from isn't gone back to.
#[test]
fn the_focus_stays_in_view_as_rows_grow() {
    let (mut stage, mut code) = (Stage::new(None, SETTINGS), Settings::new());
    code.fill(&mut stage);
    stage.ui.focus("row:more12").expect("a row");
    code.run(&mut stage, 60);
    let shows = |stage: &Stage| {
        let (list, row) = (stage.rect("rows"), stage.rect("row:more12"));
        row.at.y >= list.at.y && row.end().y <= list.end().y
    };
    for scale in [1.4, 1.0, 1.2] {
        stage.ambient.text_scale = scale;
        code.run(&mut stage, 60);
        assert!(shows(&stage), "at {scale}");
    }
    stage.point(stage.rect("row:more12").middle());
    stage.send(Input::Wheel(Vec2::new(0.0, -5000.0)));
    code.run(&mut stage, 60);
    assert!(!shows(&stage), "at the top");
    stage.ambient.text_scale = 1.4;
    code.run(&mut stage, 60);
    assert!(!shows(&stage));
}

/// A dialog in an `if` has the focus as it opens, at its `first`, and gives it back as it closes.
/// One over another does the same.
#[test]
fn a_group_that_traps_takes_the_focus_and_gives_it_back() {
    let mut stage = Stage::new(
        None,
        r#"data { ask: false; sure: false }
        column { anchor: start center; button play "Play"; button quit "Quit" }
        if ask {
            stack { style: shade.page }
            row { focus: group trap first no; button yes "Quit"; button no "Stay" }
        }
        column { show: {sure}; focus: group trap; button really "Really"; button never "Never" }"#,
    );
    stage.run(2);
    assert_eq!(stage.focused(), None);
    stage.press(Way::Down);
    assert_eq!(stage.press(Way::Down), focused("quit"));
    for _ in 0..2 {
        stage.ui.set("ask", true);
        stage.run(2);
        assert_eq!(stage.focused(), Some("no"));
        assert_eq!(stage.press(Way::Left), focused("yes"));
        assert_eq!(stage.press(Way::Left), None);
        stage.ui.set("sure", true);
        stage.run(2);
        assert_eq!(stage.focused(), Some("really"));
        stage.ui.set("sure", false);
        stage.run(2);
        assert_eq!(stage.focused(), Some("yes"));
        stage.ui.set("ask", false);
        stage.run(2);
        assert_eq!(stage.focused(), Some("quit"));
    }
    let start = |focus: &str, first: &str| {
        let text = format!(
            "{focus}\ncolumn {{ focus: group trap {first}; button a; button b; button c }}"
        );
        let mut stage = Stage::new(None, &text);
        stage.run(1);
        stage.focused().map(str::to_owned)
    };
    assert_eq!(start("", "").as_deref(), Some("a"));
    assert_eq!(start("", "first b").as_deref(), Some("b"));
    assert_eq!(
        start("focus: c", "first b").as_deref(),
        Some("c"),
        "the file's own"
    );
    // Both go at once, and code's own choice comes first.
    for (code, wanted) in [(None, "quit"), (Some("play"), "play")] {
        stage.ui.set("ask", true);
        stage.run(1);
        stage.ui.set("sure", true);
        stage.run(1);
        assert_eq!(stage.focused(), Some("really"));
        stage.ui.set("ask", false);
        stage.ui.set("sure", false);
        if let Some(code) = code {
            stage.ui.focus(code).expect("a button");
        }
        stage.run(1);
        assert_eq!(stage.focused(), Some(wanted));
    }
}

/// A container that a file or code names gives the focus to its first control, or to the one that
/// last had it. Until a list has an item, it waits.
#[test]
fn a_container_gives_the_focus_to_its_first() {
    let mut stage = Stage::new(
        None,
        r#"data { scenes: [ { key: a; off: true } ] }
        focus: list
        button back "Back"
        Menu list { for scene in scenes { button scene "{scene.key}" { disabled: {scene.off} } } }
        row answers { focus: group first some
            button no "No"
            row some { button maybe "Maybe"; button yes "Yes" }
        }"#,
    );
    let scenes = |stage: &mut Stage, all: &[(&str, bool)]| {
        let mut list = stage.ui.list("scenes");
        for (key, off) in all {
            list.item(*key).set("off", *off);
        }
    };
    scenes(&mut stage, &[]);
    stage.run(3);
    assert_eq!(stage.focused(), None);
    scenes(&mut stage, &[("x", true), ("y", false), ("z", false)]);
    stage.run(1);
    assert_eq!(stage.focused(), Some("scene:y"), "past the disabled one");
    assert_eq!(stage.press(Way::Down), focused("scene:z"));
    stage.ui.focus("answers").expect("it holds buttons");
    assert_eq!(stage.focused(), Some("maybe"));
    stage.run(1);
    assert_eq!(stage.focused(), Some("maybe"));
    stage.ui.focus("list").expect("it holds a list's buttons");
    assert_eq!(stage.focused(), Some("scene:z"), "the one that had it");
    // While nothing there can take it, the focus stays, and goes there once something can.
    stage.ui.focus("back").expect("a button");
    scenes(&mut stage, &[("x", true)]);
    stage.run(1);
    stage.ui.focus("list").expect("it holds a list's buttons");
    stage.run(2);
    assert_eq!(stage.focused(), Some("back"));
    scenes(&mut stage, &[("x", false)]);
    stage.run(1);
    assert_eq!(stage.focused(), Some("scene:x"));
}

/// A row that leaves a list scrolled to its end has the list scroll back by the motion that rows
/// close up by. So those after it stay where they are, and none jumps.
#[test]
fn a_list_at_its_end_closes_up_without_a_jump() {
    let (mut stage, mut code) = (Stage::new(None, SETTINGS), Settings::new());
    code.fill(&mut stage);
    stage.ui.focus("row:more19").expect("a row");
    code.run(&mut stage, 60);
    let gone = |stage: &mut Stage| {
        let mut rows = stage.ui.list("rows");
        for at in (0..20).filter(|at| *at != 14) {
            (rows
                .item(format!("more{at}").as_str())
                .set("shape", "button"))
            .set_fmt("label", format_args!("Row {at}"));
        }
    };
    let all = |stage: &mut Stage| {
        let mut rows = stage.ui.list("rows");
        for at in 0..20 {
            (rows
                .item(format!("more{at}").as_str())
                .set("shape", "button"))
            .set_fmt("label", format_args!("Row {at}"));
        }
    };
    all(&mut stage);
    stage.run(120);
    let y = |stage: &Stage, at: u32| stage.rect(&format!("row:more{at}")).at.y;
    let (last, mut above) = (y(&stage, 19), y(&stage, 12));
    let start = above;
    gone(&mut stage);
    for _ in 0..60 {
        stage.run(1);
        near(y(&stage, 19), last, 1.1);
        let now = y(&stage, 12);
        assert!(now >= above - 1.0 && now < above + 30.0, "{above} to {now}");
        above = now;
    }
    near(above, start + 57.6 + 6.0, 1.1);
}

/// A scroll's bar goes on following the pointer that holds it, though its list gets another row.
#[test]
fn a_bar_stays_held_as_its_list_grows() {
    let (mut stage, mut code) = (Stage::new(None, SETTINGS), Settings::new());
    code.run(&mut stage, 60);
    let list = stage.rect("rows");
    let bar = stage
        .panels()
        .into_iter()
        .rfind(|(_, rect, _)| (rect.end().x - list.end().x).abs() < 1.0 && rect.size.x < 8.0);
    let (_, bar, _) = bar.expect("a bar");
    stage.point(bar.middle());
    stage.send(Input::Click { down: true });
    let mut last = stage.rect("row:more0").at.y;
    for step in 1..6 {
        code.more += 1;
        code.run(&mut stage, 1);
        stage.point(bar.middle() + Vec2::new(0.0, step as f32 * 10.0));
        code.run(&mut stage, 1);
        let now = stage.rect("row:more0").at.y;
        assert!(now < last - 5.0, "{last} to {now}");
        last = now;
    }
}

/// A field's text goes where its `text.align` says and is in its `text.case`, what its file writes
/// too. The caret and a click go by where the letters are.
#[test]
fn a_field_s_text_is_typed_as_its_style_says() {
    for (align, share) in [("start", 0.0), ("center", 0.5), ("end", 1.0)] {
        let mut stage = Stage::new(
            None,
            &format!(
                "field code \"ab\" {{ width: 400; text.case: upper; text.align: {align}
                                     hint: \"CODE\"; most: 64 }}"
            ),
        );
        stage.run(1);
        // Letters of 14 units, in what its padding leaves.
        let room = stage.rect("code").inside([20.0, 12.0, 20.0, 12.0]);
        let start = |letters: f32| room.at.x + (room.size.x - 14.0 * letters) * share;
        let left = |text: Drawn<'_>| text.at.x - 14.0 * text.says.len() as f32 * text.align;
        near(left(says(&stage, "AB")), start(2.0), 1.0);
        stage.click(Vec2::new(start(2.0) + 15.0, room.middle().y));
        stage.frame();
        let typed = |text: &str| {
            Some(UiEvent::Changed(
                "code".into(),
                UiValue::Text(text.to_owned()),
            ))
        };
        assert_eq!(stage.send(Input::Typed("xy")), typed("AXYB"));
        stage.frame();
        let caret = |stage: &Stage| {
            let thin = stage
                .panels()
                .into_iter()
                .find(|(_, rect, _)| rect.size.x == 2.0);
            thin.expect("a caret").1.at.x
        };
        let shown = left(says(&stage, "AXYB"));
        near(caret(&stage), shown + 3.0 * 14.0, 1.0);
        // Once it's too long to fit, it starts at the left and scrolls to the caret.
        let long = "Z".repeat(40);
        stage.send(Input::Edit(Edit::End, Mods::default()));
        stage.send(Input::Typed(&long));
        stage.frame();
        near(caret(&stage), room.end().x - 2.0, 1.0);
        stage.send(Input::Edit(Edit::Home, Mods::default()));
        stage.frame();
        near(caret(&stage), room.at.x, 1.0);
        stage.send(Input::Edit(Edit::All, Mods::default()));
        assert_eq!(
            stage.send(Input::Edit(Edit::Delete, Mods::default())),
            typed("")
        );
        stage.frame();
        let hint = says(&stage, "CODE");
        // At the end, it makes room for the caret.
        near(left(hint), start(4.0), 2.0);
    }
}

/// A theme silences a sound with `none`, and the host is asked for no sound of that name.
#[test]
fn a_theme_silences_a_sound() {
    let mut stage = Stage::new(Some(("quiet.theme", "sound.move: none")), MENU);
    stage.ui.set("stage", "menu");
    stage.run(30);
    stage.press(Way::Down);
    stage.press(Way::Down);
    assert_eq!(stage.sounds(), [""; 0]);
    stage.confirm();
    assert_eq!(stage.sounds(), ["gg:confirm"]);
    assert!(!stage.names.sounds.iter().any(|name| name == "none"));
}

/// A settings row of no shape that the library has says so.
#[test]
fn a_row_of_no_shape_says_so() {
    let mut stage = Stage::new(None, SETTINGS);
    stage
        .ui
        .list("rows")
        .item("x")
        .set("label", "Volume")
        .set("shape", "silder");
    stage.run(30);
    let says = stage
        .texts()
        .into_iter()
        .find(|text| text.says.contains("silder"));
    let says = says.expect("a row that says what's wrong");
    assert_eq!(says.says, "Volume: a SettingRow has no shape \"silder\"");
}

// --- widgets and their data ---

/// Every kind of widget, each bound, with what else reads its data beside it.
const BOUND: &str = r#"
data {
    volume: 0.5; muted: false; quality: 1; name: "Ann"; mode: "easy"; far: 1
    rows: [ { key: 1, on: false, label: "One" }, { key: 2, label: "Two" } ]
}
focus: volume
column {
    slider volume { value: {volume}; step: 0.1 }
    toggle sound { on: {!muted} }
    stepper quality { options: ["Low", "Medium", "High"]; choice: {quality} }
    field name "{name}"
    toggle easy { on: {mode == "easy"} }
    slider far { value: {far}; max: 9; adjust: code }
    for row in rows { toggle row { on: {row.on} } }
}
column { anchor: start start
    text "volume {volume:%}"
    if muted { text "muted" }
    text "quality {quality}"
    text "name {name}"
    text "far {far}"
    if mode == "easy" { text "easy" } else { text "hard" }
    for row in rows { text "{row.label} {row.on}" }
}"#;

/// What the player gives a widget goes into the data it's bound to, and all that reads that follows
/// in the same frame, with no code between.
#[test]
fn a_widget_writes_the_data_it_is_bound_to() {
    let mut stage = Stage::new(None, BOUND);
    stage.run(2);
    let shows = |stage: &Stage, says: &str| stage.text(says).is_some();
    let heard = |name: &str, value| Some(UiEvent::Changed(name.into(), value));
    assert_eq!(
        stage.press(Way::Right),
        heard("volume", UiValue::Number(0.6))
    );
    stage.frame();
    assert!(shows(&stage, "volume 60%"));
    // Turned round, and a branch that turns with it.
    stage.ui.focus("sound").expect("a toggle");
    assert_eq!(stage.confirm(), heard("sound", UiValue::On(false)));
    stage.frame();
    assert!(shows(&stage, "muted"));
    stage.ui.focus("quality").expect("a stepper");
    assert_eq!(
        stage.press(Way::Right),
        heard("quality", UiValue::Choice(2))
    );
    stage.frame();
    assert!(shows(&stage, "quality 2"));
    assert_eq!(stage.ui.option("quality", 2), Some("High"));
    assert_eq!(
        (stage.ui.option("quality", 3), stage.ui.option("volume", 0)),
        (None, None)
    );
    stage.ui.focus("name").expect("a field");
    let ann = UiValue::Text("Anna".to_owned());
    assert_eq!(stage.send(Input::Typed("a")), heard("name", ann));
    stage.frame();
    assert!(shows(&stage, "name Anna") && shows(&stage, "Anna"));
    stage.ui.focus("row:2").expect("a toggle");
    assert_eq!(stage.confirm(), heard("row:2", UiValue::On(true)));
    stage.frame();
    assert!(
        shows(&stage, "One false") && shows(&stage, "Two true"),
        "its own item's"
    );

    // Code sets another value, and the widget follows: a field too.
    stage.ui.set("name", "Bo");
    stage.ui.set("volume", 0.1_f32);
    stage.frame();
    assert_eq!(
        stage.ui.value("name").ok(),
        Some(UiValue::Text("Bo".to_owned()))
    );
    assert_eq!(stage.ui.value("volume").ok(), Some(UiValue::Number(0.1)));
    // What's heard can be set as it is.
    stage.ui.set("quality", &UiValue::Choice(0));
    stage.ui.set("name", &UiValue::Text("Cy".to_owned()));
    stage.ui.set("muted", &UiValue::On(false));
    stage.frame();
    assert!(shows(&stage, "quality 0") && shows(&stage, "name Cy") && !shows(&stage, "muted"));

    // A test can't be written, and neither can what's code's to change. Those show the player's
    // value until code sets the name, the same value or another.
    stage.ui.focus("easy").expect("a toggle");
    assert_eq!(stage.confirm(), heard("easy", UiValue::On(false)));
    stage.run(2);
    assert!(shows(&stage, "easy"), "the data is as it was");
    assert_eq!(stage.ui.value("easy").ok(), Some(UiValue::On(false)));
    stage.ui.set("mode", "easy");
    stage.frame();
    assert_eq!(stage.ui.value("easy").ok(), Some(UiValue::On(true)));
    stage.ui.focus("far").expect("a slider");
    assert!(matches!(
        stage.press(Way::Right),
        Some(UiEvent::Stepped { by: 1, .. })
    ));
    stage.frame();
    assert!(shows(&stage, "far 1"));

    // The file saved as it runs keeps what the player gave, in an item of its own too.
    stage.ui.focus("quality").expect("a stepper");
    stage.press(Way::Right);
    let saved = BOUND
        .replace("label: \"One\"", "label: \"Uno\"")
        .replace("volume:", "volume:  ");
    stage.save(&saved);
    stage.frame();
    assert!(shows(&stage, "quality 1") && shows(&stage, "Uno false") && shows(&stage, "Two true"));
    stage.assert_no_warnings();
}

/// Code that doesn't agree puts a widget back by setting the name, or by writing the list, as it
/// was. While the pointer drags it, the widget shows the player's value all the same.
#[test]
fn code_puts_a_widget_back_by_setting_what_was() {
    let mut stage = Stage::new(None, BOUND);
    let write = |stage: &mut Stage| {
        stage.ui.set("volume", 0.5_f32);
        let mut rows = stage.ui.list("rows");
        rows.item(1_u32).set("on", false).set("label", "One");
    };
    write(&mut stage);
    stage.run(2);
    let volume = |stage: &Stage| match stage.ui.value("volume") {
        Ok(UiValue::Number(volume)) => volume,
        other => panic!("{other:?}"),
    };
    stage.press(Way::Right);
    assert_eq!(volume(&stage), 0.6);
    write(&mut stage);
    stage.frame();
    assert_eq!(volume(&stage), 0.5);
    stage.ui.focus("row:1").expect("a toggle");
    stage.confirm();
    write(&mut stage);
    stage.frame();
    assert_eq!(stage.ui.value("row:1").ok(), Some(UiValue::On(false)));

    let row = stage.rect("volume").inside([20.0, 0.0, 20.0, 0.0]);
    stage.point(row.middle());
    stage.send(Input::Click { down: true });
    for step in 1..4 {
        let along = 0.5 + step as f32 / 10.0;
        stage.point(Vec2::new(row.at.x + row.size.x * along, row.middle().y));
        write(&mut stage);
        stage.frame();
        near(volume(&stage), along, 1e-4);
        assert!(stage.text("volume 50%").is_some(), "the data is code's");
    }
    stage.send(Input::Click { down: false });
    write(&mut stage);
    stage.frame();
    assert_eq!(volume(&stage), 0.5);
}

/// A bar is full at its `max`, and empty without one above 0.
#[test]
fn a_bar_is_full_at_its_most() {
    let text = "data { health: 30; most: 40 }
                bar it { width: 400; value: {health}; max: {most} }";
    let mut stage = Stage::new(None, text);
    let wide = |stage: &Stage| {
        let bar = stage.rect("it");
        let parts = stage.panels().into_iter().filter(|(_, rect, _)| {
            (rect.at.x - bar.at.x).abs() < 1.0 && (rect.at.y - bar.at.y).abs() < 2.0
        });
        let mut parts: Vec<f32> = parts.map(|(_, rect, _)| rect.size.x).collect();
        assert_eq!(parts.remove(0), 400.0, "its track");
        parts.last().copied().unwrap_or_default()
    };
    for (health, most, wanted) in [
        (30.0, 40.0, 300.0),
        (30.0, 60.0, 200.0),
        (90.0, 60.0, 400.0),
        (30.0, 0.0, 0.0),
        (30.0, -5.0, 0.0),
        (0.0, 60.0, 0.0),
    ] {
        stage.ui.set("health", health);
        stage.ui.set("most", most);
        stage.run(60);
        assert_eq!(wide(&stage), wanted, "{health} of {most}");
    }
}

/// `watch` runs a node's `pulse change` by data instead of by its own text or value. So a panel
/// jolts as what's in it loses health.
#[test]
fn a_node_pulses_by_what_it_watches() {
    let mut stage = Stage::new(
        None,
        r#"data { health: 10; word: "a"; slots: [ { key: 1 } ] }
        style jolt { pulse change { offset: 20 0; motion: ease 0.1 } }
        style blinks { part track { fill: #0000ff; pulse change { fill: #ff0000 } } }
        column { anchor: start start
            column panel { style: jolt; watch: {health}
                bar { style: blinks; width: 99; height: 9; value: 0 }
                toggle other { style: jolt }
                text inside "{word}" { style: jolt }
            }
            text own "{word}" { style: jolt; watch: {health < 5} }
            button both "{word}" { style: jolt; watch: "{word} {slots.count}" }
        }"#,
    );
    stage.run(30);
    let names = ["panel", "other", "inside", "own", "both"];
    let rest = names.map(|name| stage.rect(name).at.x);
    // Which moved in the frame after `set`. What's in the panel goes along with it.
    let jolts = |stage: &mut Stage, set: &dyn Fn(&mut Stage)| {
        set(stage);
        stage.run(1);
        let moved = names.map(|name| stage.rect(name).at.x);
        let mut tracks = stage
            .panels()
            .into_iter()
            .filter(|(_, rect, _)| rect.size.x == 99.0);
        let (.., colors) = tracks.next().expect("a track");
        assert_eq!(colors[0], color("#0000ff"), "another node's part");
        stage.run(30);
        let off = |at: usize| (moved[at] - rest[at] > 1.0).then_some(names[at]);
        (0..names.len()).filter_map(off).collect::<Vec<_>>()
    };
    let all = ["panel", "other", "inside"];
    assert_eq!(jolts(&mut stage, &|stage| stage.ui.set("health", 9)), all);
    assert_eq!(
        jolts(&mut stage, &|stage| stage.ui.set("health", 9)),
        [""; 0]
    );
    let turned = jolts(&mut stage, &|stage| stage.ui.set("health", 4));
    assert_eq!(
        turned,
        ["panel", "other", "inside", "own"],
        "the test turned"
    );
    // Its own text runs only that of what watches nothing, or watches that.
    assert_eq!(
        jolts(&mut stage, &|stage| stage.ui.set("word", "b")),
        ["inside", "both"]
    );
    let more = |stage: &mut Stage| {
        let mut slots = stage.ui.list("slots");
        slots.item(1_u32);
        slots.item(2_u32);
    };
    assert_eq!(jolts(&mut stage, &more), ["both"], "a list that grew");
}

/// A list that starts empty has the fields of its sample items and none of them. `count` is how
/// many items a list has.
#[test]
fn a_list_may_start_empty_and_is_counted() {
    let mut stage = Stage::new(
        None,
        r#"data { slots: empty [ { key: 1, icon: "ui/sword.png", count: 3 } ] }
        column {
            for slot in slots { text "{slot.icon} {slot.count} of {slots.count}" }
            if slots.count == 0 { text "Nothing here" } else { text "{slots.count} slots" }
        }"#,
    );
    let says = |stage: &Stage| -> Vec<String> {
        stage
            .texts()
            .iter()
            .map(|text| text.says.to_owned())
            .collect()
    };
    stage.run(1);
    assert_eq!(says(&stage), ["Nothing here"]);
    let mut slots = stage.ui.list("slots");
    slots.item(7_u32).set("count", 2);
    slots.item(8_u32).set("icon", "ui/bow.png");
    drop(slots);
    stage.run(1);
    let some = ["ui/sword.png 2 of 2", "ui/bow.png 3 of 2", "2 slots"];
    assert_eq!(says(&stage), some);
    drop(stage.ui.list("slots"));
    stage.run(1);
    assert_eq!(says(&stage), ["Nothing here"]);
    stage.assert_no_warnings();
}

/// Alt and Back press the button that has them as its `shortcut`, as confirm would, wherever the
/// focus is. Code hears `Pressed`, and the control itself only where no button has it.
#[test]
fn a_shortcut_presses_its_button() {
    let mut stage = Stage::new(
        None,
        r#"data { off: false; gone: false; ask: false }
        focus: play
        column {
            button play "Play" { style: menu.item }
            button leave "Leave" { style: menu.item; shortcut: back }
            button reset "Reset" { style: menu.item; shortcut: alt; disabled: {off} }
        }
        button last "Last" { style: menu.item; shortcut: back; show: {!gone}; anchor: end end }
        if ask {
            row { focus: group trap; button stay "Stay" { shortcut: back }; button go "Go" }
        }"#,
    );
    stage.run(30);
    let pressed = |name: &str| Some(UiEvent::Pressed(name.into()));
    stage.sounds();
    assert_eq!(
        stage.send(Input::Back),
        pressed("last"),
        "the last in the file's order"
    );
    assert_eq!(stage.sounds(), ["gg:confirm"], "its own sound, not `back`");
    assert_eq!(stage.focused(), Some("play"), "the focus stays");
    stage.ui.set("gone", true);
    stage.run(30);
    assert_eq!(stage.send(Input::Back), pressed("leave"));
    assert_eq!(stage.send(Input::Alt), pressed("reset"));
    stage.ui.set("off", true);
    stage.run(1);
    assert_eq!(stage.send(Input::Alt), Some(UiEvent::Alt), "it's disabled");
    stage.ui.set("off", false);
    stage.ui.set("ask", true);
    stage.run(1);
    assert_eq!(stage.focused(), Some("stay"));
    assert_eq!(stage.send(Input::Back), pressed("stay"));
    assert_eq!(
        stage.send(Input::Alt),
        Some(UiEvent::Alt),
        "outside the group that traps"
    );
    stage.ui.set_input(false);
    assert_eq!(stage.send(Input::Back), None);
}

/// A footer's prompts are buttons for the pointer. A click on one is its control, as its key is,
/// and the focus never goes there.
#[test]
fn a_footer_s_prompts_can_be_clicked() {
    let mut stage = Stage::new(
        None,
        r#"focus: play
        column { button play "Play" { style: menu.item }; button quit "Quit" { style: menu.item } }
        Footer { confirm: "Select"; back: "Back"; alt: "Reset"; tabs: "Tab" }"#,
    );
    stage.run(30);
    let controls = [
        (
            "footer-previous",
            Input::Next(-1),
            UiEvent::Next(-1),
            "gg:change",
        ),
        ("footer-next", Input::Next(1), UiEvent::Next(1), "gg:change"),
        ("footer-alt", Input::Alt, UiEvent::Alt, "gg:change"),
        ("footer-back", Input::Back, UiEvent::Back, "gg:back"),
    ];
    for (name, key, event, sound) in controls {
        stage.sounds();
        assert_eq!(stage.send(key), Some(event.clone()), "{name}'s key");
        assert_eq!(stage.sounds(), [sound], "{name}'s key");
        let at = stage.ui.rect(name).expect("it shows").middle();
        assert_eq!(
            stage.send(Input::Pointer(Some(at))),
            None,
            "{name} pointed at"
        );
        stage.run(1);
        assert_eq!(stage.send(Input::Click { down: true }), None, "{name}");
        stage.run(1);
        assert_eq!(
            stage.send(Input::Click { down: false }),
            Some(event),
            "{name}"
        );
        assert_eq!(stage.sounds(), [sound], "{name} clicked");
        assert_eq!(stage.focused(), Some("play"), "the focus stays");
    }
    for way in [Way::Right, Way::Up, Way::Left, Way::Down] {
        stage.send(Input::Move { way, repeat: false });
        stage.send(Input::Stop(way));
    }
    stage.send(Input::Tab { back: false });
    let focused = stage.focused().expect("a focus");
    assert!(["play", "quit"].contains(&focused), "{focused}");
    stage.assert_no_warnings();
}

/// A footer's `move` prompt shows only when given a label, and reflects `wasd`.
#[test]
fn a_footer_shows_its_move_prompt_when_given() {
    let mut without = Stage::new(
        None,
        r#"focus: play
        column { button play "Play" { style: menu.item } }
        Footer { confirm: "Select" }"#,
    );
    without.run(10);
    assert!(without.text("Navigate").is_none());
    assert!(without.text("←").is_none());

    let mut with = Stage::new(
        None,
        r#"wasd: true
        focus: play
        column { button play "Play" { style: menu.item } }
        Footer { move: "Navigate"; confirm: "Select" }"#,
    );
    with.run(10);
    assert!(with.text("Navigate").is_some(), "move label shows");
    assert!(with.text("A\n←").is_some(), "wasd's keys show");
    assert!(with.text("Select").is_some(), "confirm label shows");
    with.assert_no_warnings();
}

/// Keys that go together lie as on a keyboard, each on a cap of its own, and two of them side by side.
/// Who inspects the prompt reads them all.
#[test]
fn a_prompt_s_keys_lie_as_on_a_keyboard() {
    let mut stage = Stage::new(
        None,
        r#"wasd: true
        row { anchor: start start
            prompt walk { control: move }
            prompt turn { action: "Turn" }
            prompt jump { action: "Jump" }
        }"#,
    );
    stage.run(2);
    let at = |says: &str| stage.text(says).expect("a key").at;
    let [up, left, down, right] = ["W\n↑", "A\n←", "S\n↓", "D\n→"].map(at);
    assert_eq!((up.x, left.y, right.y), (down.x, down.y, down.y));
    let apart = down.x - left.x;
    assert!(apart > 0.0 && (right.x - down.x - apart).abs() < 0.01);
    assert!((down.y - up.y - apart).abs() < 0.01, "square: {up} {down}");
    assert_eq!(at("Q").y, at("E").y);
    assert!((at("E").x - at("Q").x - apart).abs() < 0.01, "side by side");

    // As large as their keys, and one on one key as large as its cap.
    let [walk, turn, jump] = ["walk", "turn", "jump"].map(|name| stage.rect(name).size);
    assert!(
        walk.y > 1.9 * turn.y && walk.x > 1.4 * turn.x,
        "{walk} {turn}"
    );
    assert!(jump.y < turn.y, "{jump} {turn}");
    let inspected = stage.ui.inspect();
    let says = |name: &str| {
        let mut nodes = inspected.nodes.iter();
        nodes
            .find(|node| node.name == Some(name))
            .and_then(|node| node.text)
    };
    let said = ["walk", "turn", "jump"].map(says);
    assert_eq!(said, [Some("W/↑ A/← S/↓ D/→"), Some("Q E"), Some("Jump")]);
}

/// Next and Previous press the buttons that have them, and a row of tabs that scrolls keeps the
/// chosen one in view though none has the focus, as the player's text grows too.
#[test]
fn tabs_turn_by_shortcuts_and_keep_the_chosen_one_in_view() {
    let names = ["one", "two", "three", "four", "five", "six"];
    let tabs = names.map(|name| format!("{{ key: {name}, label: \"Chapter {name}\" }}"));
    let mut stage = Stage::new(
        None,
        &format!(
            r#"data {{ tab: "one"; tabs: [ {} ] }}
            focus: rest
            column {{
                button previous "<" {{ shortcut: previous }}
                button next ">" {{ shortcut: next }}
                scroll tabs {{ axis: across; width: 600; highlight: TabUnderline follows selected
                    for t in tabs {{
                        button tab "{{t.label}}" {{ style: tab; selected: {{t.key == tab}} }}
                    }}
                }}
                button rest "Rest"
            }}"#,
            tabs.join(", ")
        ),
    );
    stage.run(30);
    let pressed = |name: &str| Some(UiEvent::Pressed(name.into()));
    assert_eq!(stage.send(Input::Next(1)), pressed("next"));
    assert_eq!(stage.send(Input::Next(-1)), pressed("previous"));
    assert_eq!(stage.focused(), Some("rest"), "the focus stays");
    let seen = |stage: &Stage, name: &str| {
        let [tabs, tab] = ["tabs", &format!("tab:{name}")].map(|name| stage.ui.rect(name));
        let (tabs, tab) = (tabs.expect("the row"), tab.expect("the tab"));
        tab.at.x >= tabs.at.x - 0.5 && tab.end().x <= tabs.end().x + 0.5
    };
    assert!(seen(&stage, "one") && !seen(&stage, "six"));
    for name in ["six", "three", "one", "five"] {
        stage.ui.set("tab", name);
        stage.run(60);
        assert!(seen(&stage, name), "{name}");
    }
    stage.ambient.text_scale = 1.4;
    stage.run(60);
    assert!(seen(&stage, "five"), "as text grows");
    stage.assert_no_warnings();
}

/// A row that isn't enabled shows its value, takes the focus and refuses every change aloud,
/// whatever its shape.
#[test]
fn a_locked_row_takes_the_focus_and_refuses() {
    for shape in ["toggle", "choice", "slider", "button"] {
        let mut stage = Stage::new(
            None,
            &format!(
                r#"data {{ locked: true }}
                focus: row
                column {{ width: 800
                    SettingRow {{ label: "Sync"; shape: "{shape}"; text: "Set"; on: true
                                  enabled: {{!locked}} }}
                }}"#
            ),
        );
        stage.run(30);
        assert_eq!(stage.focused(), Some("row"), "{shape}");
        stage.sounds();
        for input in [
            Input::Move {
                way: Way::Right,
                repeat: false,
            },
            Input::Confirm {
                down: true,
                by: By::Key,
            },
        ] {
            stage.send(input);
            stage.run(4);
            assert_eq!(stage.sounds(), ["gg:deny"], "{shape}");
        }
        stage.ui.set("locked", false);
        stage.run(30);
        assert_eq!(stage.focused(), Some("row"), "{shape} unlocked");
        stage.assert_no_warnings();
    }
}

/// A row of choices shows its arrows without the focus, so a player sees what can be changed. A
/// locked row never shows them.
#[test]
fn a_choice_s_arrows_show_at_rest() {
    for look in LOOKS {
        let mut stage = Stage::new(
            look.theme,
            r#"data { locked: false }
            focus: other
            column { width: 800
                button other "Other"
                SettingRow { label: "Quality"; shape: "choice"; text: "High"; enabled: {!locked} }
            }"#,
        );
        stage.run(30);
        let arrows = |stage: &Stage| ["‹", "›"].map(|arrow| stage.text(arrow).is_some());
        assert_eq!(arrows(&stage), [true; 2], "at rest");
        stage.ui.set("locked", true);
        stage.run(30);
        assert_eq!(arrows(&stage), [false; 2], "locked");
        stage.press(Way::Down);
        stage.run(30);
        assert_eq!(stage.focused(), Some("row"));
        assert_eq!(arrows(&stage), [false; 2], "locked and focused");
        stage.assert_no_warnings();
    }
}

/// A drop-down and a field work as rows of settings. The options are on an opaque panel under the
/// value, and a field has its caret, and its text where other rows' values start.
#[test]
fn every_widget_works_as_a_row_of_settings() {
    for look in LOOKS {
        let mut stage = Stage::new(
            look.theme,
            r#"column { width: 900; highlight: MenuHighlight; focus: group
                dropdown size { style: setting.row; options: ["Small", "Large"]
                    text "Size" { style: setting.label }
                }
                field name { style: setting.row; hint: "Type a name"
                    text "Name" { style: setting.label }
                }
            }"#,
        );
        stage.ui.focus("size").expect("a drop-down");
        stage.run(30);
        stage.confirm();
        stage.run(30);
        let large = says(&stage, "Large");
        let behind = stage.panels().into_iter().rfind(|(order, rect, colors)| {
            *order < large.order && rect.contains(large.at) && colors[0].w > 0.9
        });
        let (_, list, colors) = behind.expect("the options' panel");
        assert!(colors.iter().all(|color| color.w == 1.0), "it hides rows");
        // Under the value, from where that starts to the row's end.
        let row = stage.rect("size");
        assert!(
            list.at.x > row.at.x + row.size.x / 2.0,
            "{list:?} in {row:?}"
        );
        near(list.end().x, row.end().x, 0.5);
        near(list.at.y, row.end().y, 1.0);
        stage.send(Input::Back);
        stage.ui.focus("name").expect("a field");
        stage.run(30);
        assert!(stage.text("Type a name").is_some());
        stage.send(Input::Typed("Ann"));
        stage.run(1);
        let typed = says(&stage, "Ann");
        let caret = stage.panels().into_iter().rfind(|(order, rect, _)| {
            *order > typed.order && rect.size.x < 8.0 && rect.size.y > 20.0
        });
        near(caret.expect("a caret").1.at.x, typed.at.x + 3.0 * 14.0, 1.0);
        // It starts where a slider's track does in the row above or below.
        let mut stage = Stage::new(
            look.theme,
            r#"column { width: 900
                field name "Ann" { style: setting.row
                    text "Name" { style: setting.label }
                }
                SettingRow { label: "Volume"; shape: "slider"; fraction: 1 }
            }"#,
        );
        stage.run(30);
        let row = stage.rect("row");
        let track = stage.panels().into_iter().find(|(_, rect, _)| {
            row.contains(rect.middle()) && (190.0..200.0).contains(&rect.size.x)
        });
        let track = track.expect("a track").1;
        near(says(&stage, "Ann").at.x, track.at.x, 1.0);
    }
}

// --- tools ---

/// What tools see: each node with its place, its states, what it says and holds, and the data.
#[test]
fn tools_see_the_tree_and_its_data() {
    let mut stage = Stage::new(None, SETTINGS);
    let before = stage.ui.inspect();
    assert!(before.nodes.is_empty(), "no update has made them");
    assert_eq!(before.data.len(), 6);
    stage.ui.focus("row:vsync").expect("a row");
    stage.run(60);
    let seen = stage.ui.inspect();
    let at = |name: &str| {
        let found = seen.nodes.iter().position(|node| node.name == Some(name));
        found.unwrap_or_else(|| panic!("`{name}`"))
    };
    let (rows, vsync, tab) = (
        at("rows"),
        &seen.nodes[at("row:vsync")],
        &seen.nodes[at("tab:display")],
    );
    assert_eq!((vsync.kind, vsync.parent), (Kind::Toggle, Some(rows)));
    assert_eq!(vsync.key, Some(Key::Name("vsync")));
    assert_eq!(
        (vsync.style, vsync.component),
        ("setting.row", Some("SettingRow"))
    );
    assert_eq!(vsync.states, ["focus", "on"]);
    assert_eq!(
        (vsync.value.clone(), vsync.text),
        (Some(UiValue::On(true)), None)
    );
    assert_eq!((vsync.rect, vsync.opacity), (stage.rect("row:vsync"), 1.0));
    assert_eq!(
        (tab.text, &tab.states[..]),
        (Some("DISPLAY"), &["selected"][..])
    );
    assert_eq!((tab.component, tab.offset), (None, Vec2::ZERO));
    let label = &seen.nodes[at("row:vsync") + 1];
    assert_eq!(
        (label.text, label.parent),
        (Some("Vertical sync"), Some(at("row:vsync")))
    );
    assert_eq!(label.key, Some(Key::Name("vsync")));
    assert!(!seen.nodes[at("preview")].visible);
    let parents_first = |(place, node): (usize, &InspectedNode<'_>)| {
        node.parent.is_none_or(|parent| parent < place)
    };
    assert!(seen.nodes.iter().enumerate().all(parents_first));
    // The settings footer shows previous, next, reset, change and back.
    let prompts: Vec<_> = seen
        .nodes
        .iter()
        .filter(|node| node.kind == Kind::Prompt)
        .map(|node| node.text)
        .collect();
    assert_eq!(prompts, [Some("Enter"); 5]);
    assert_eq!(
        seen.data[1],
        ("tab", InspectedData::One(Data::Text("display")))
    );
    let (name, InspectedData::List(items)) = &seen.data[2] else {
        panic!("a list: {:?}", seen.data[2]);
    };
    assert_eq!((*name, items.len()), ("rows", 2));
    assert_eq!(items[1].0, Key::Name("volume"));
    assert_eq!(
        items[1].1[..2],
        [
            ("label", Data::Text("Main volume")),
            ("shape", Data::Text("slider")),
        ]
    );

    // A focused entry's nudge, a flag, a value of a stepper's, and a list code has written since.
    let mut stage = Stage::new(
        None,
        "data { low: true; list: [ { key: 1 } ] }
         focus: go:1
         for one in list { button go \"GO\" { style: menu.item; flag low: {low} } }
         stepper pick \"Pick\" { options: [\"A\", \"B\"]; choice: 1; anchor: start start }
         stepper bare { options: [\"A\", \"B\"]; choice: 1; anchor: end end }",
    );
    stage.run(60);
    let seen = stage.ui.inspect();
    let go = &seen.nodes[0];
    assert_eq!(
        (go.offset, &go.states[..]),
        (Vec2::new(14.0, 0.0), &["focus", "low"][..])
    );
    assert_eq!(go.key, Some(Key::Number(1)));
    let pick = (seen.nodes[1].text, seen.nodes[1].value.clone());
    assert_eq!(pick, (Some("Pick"), Some(UiValue::Choice(1))));
    assert_eq!(seen.nodes[2].text, Some("B"));
    stage.ui.list("list").item(9_u32);
    let seen = stage.ui.inspect();
    assert_eq!(
        (seen.nodes[0].name, seen.nodes[0].key),
        (Some("go:1"), None)
    );
}
