//! A game with a front end, run without a window or a GPU: what the pages' tests play.
//!
//! A test does what a player does. It presses keys, moves the pointer and lets time pass, and it
//! reads what a player would see: the page, the focus and the texts.

use std::cell::RefCell;
use std::fs;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gg_core::math::Vec2;
use gg_renderer::Viewport;
use gg_ui::{InspectedNode, Kind, Piece};

use super::flow::Stage;
use super::rows::Screens;
use super::screen::{Page, Shell};
use super::{FrontEnd, Gpus, Launch, Level, Opens};
use crate::audio::Speaker;
use crate::dirs::tests::Scratch;
use crate::game_ui::{GameUi, UiRect};
use crate::layer::Stack;
use crate::main_loop::{Stepper, run_frame};
use crate::render_thread::Extracted;
use crate::scene_change::SceneIn;
use crate::{
    Actions, App, Binding, Context, Controls, DisplayLight, Event, Key, Layer, Monitor,
    MouseButton, Pad, PadButton, Source, Stick, Ticks, WindowMode, World,
};

/// A frame at 50 a second.
const FRAME: Duration = Duration::from_millis(20);

/// The scenes of every bench's game. The run starts in the first.
const SCENES: [&str; 4] = ["home", "caves", "forest", "harbor"];

/// What a bench's player does in the game. A pad has nothing for `Dig`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Walk,
    Jump,
    Talk,
    Dig,
}

/// What a test has the game do in a tick.
type Does = fn(&mut World);

/// What the game does in its next tick, which its ticker takes.
type Next = Arc<Mutex<Option<Does>>>;

/// The game, which notes the input that reaches it, and does in its next tick what a test has it
/// do.
struct Plays {
    actions: Actions<Act>,
    does: Next,
    heard: Rc<RefCell<Vec<String>>>,
}

impl Layer for Plays {
    fn ticks(&mut self) -> Option<Ticks> {
        let next = Arc::clone(&self.does);
        Some(Ticks::each(move |world, _| {
            let does = next.lock().expect("unpoisoned").take();
            if let Some(does) = does {
                does(world);
            }
        }))
    }

    fn actions(&self) -> Controls {
        self.actions.controls()
    }

    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        self.actions.event_shared(cx, event, |_| {});
        if !matches!(event, Event::OpenScene(_)) {
            self.heard.borrow_mut().push(format!("{event:?}"));
        }
        ControlFlow::Continue(())
    }
}

/// A run of a game with a front end, in a view of 1,920 by 1,080 unless [`view`](Self::view) says
/// otherwise.
pub(super) struct Bench {
    pub(super) cx: Context,
    stack: Stack,
    stepper: Stepper,
    frame: Extracted,
    view: [u32; 2],
    heard: Rc<RefCell<Vec<String>>>,
    does: Next,
    scratch: Scratch,
}

/// What a bench's player does, bound as its game binds it.
fn played() -> Actions<Act> {
    let mut actions = Actions::default();
    let bound = actions.bind_all([
        (Act::Walk, Binding::WASD),
        (Act::Walk, Binding::stick(Stick::Left)),
        (Act::Jump, Binding::Button(Source::Key(Key::Space))),
        (
            Act::Jump,
            Binding::Button(Source::PadButton(PadButton::South)),
        ),
        (Act::Talk, Binding::Button(Source::Key(Key::KeyE))),
        (
            Act::Talk,
            Binding::Button(Source::PadButton(PadButton::West)),
        ),
        (Act::Dig, Binding::Button(Source::Key(Key::KeyF))),
    ]);
    bound.expect("bindings of one kind each");
    actions
}

/// A front end with the levels `caves`, `forest` and `harbor` in two groups, the first played by
/// both actions, and credits.
pub(super) fn with_levels() -> FrontEnd {
    let level = |scene: &str, name: &str, group: &str| Level {
        scene: format!("scenes/{scene}.ron"),
        name: name.to_owned(),
        group: group.to_owned(),
        about: format!("All about the {scene}."),
        ..Level::default()
    };
    let caves = Level {
        controls: [("Dig", ""), ("Walk", "Wander")]
            .map(|(action, does)| (action.to_owned(), does.to_owned()))
            .to_vec(),
        ..level("caves", "Caves", "BELOW")
    };
    FrontEnd::new("GAME")
        .levels([
            caves,
            level("forest", "Forest", "ABOVE"),
            level("harbor", "Harbor", "ABOVE"),
        ])
        .credit("MADE BY", ["One", "Another"])
}

/// Two HDR displays with the window on the first.
pub(super) fn screens(mode: WindowMode) -> Screens {
    let monitor = |name: &str, size| Monitor {
        name: Some(name.to_owned()),
        size,
        refresh_rate: None,
    };
    Screens {
        mode: Some(mode),
        monitors: vec![monitor("Desk", [2560, 1440]), monitor("Wall", [3840, 2160])],
        monitor: 0,
        size: [1280, 720],
        hdr: true,
        peak: None,
        light: DisplayLight::default(),
        vsync_forced: false,
        dense: false,
        speakers: vec![Speaker {
            id: "wasapi:desk".to_owned(),
            name: "Desk speakers".to_owned(),
        }],
        gpus: Gpus {
            names: vec!["Big GPU".to_owned(), "Small GPU".to_owned()],
            in_use: "Big GPU".to_owned(),
            named: false,
        },
        launcher: true,
    }
}

impl Bench {
    /// A run that opens on its menus, `name` telling its folder from other tests'.
    pub(super) fn new(name: &str, front_end: FrontEnd) -> Self {
        Self::opening(name, front_end, Opens::OnMenus)
    }

    /// Like [`new`](Self::new), past the boot and the title.
    pub(super) fn at_menu(name: &str, front_end: FrontEnd) -> Self {
        Self::new(name, front_end).past_the_title()
    }

    /// The player's next run of the game, with what this one kept, past the boot and the title.
    pub(super) fn next_run(self, front_end: FrontEnd) -> Self {
        let next = Self::opening_in(self.scratch, front_end, Opens::OnMenus, played(), |_| {});
        next.past_the_title()
    }

    /// The player's next start of the game, on its mark, with the settings this run kept.
    pub(super) fn next_start(self, front_end: FrontEnd) -> Self {
        let actions = played();
        let setup = Context::read_settings;
        Self::opening_in(self.scratch, front_end, Opens::OnMenus, actions, setup)
    }

    /// Like [`new`](Self::new), its context set up by `setup` before the menus open.
    pub(super) fn set_up(
        name: &str,
        front_end: FrontEnd,
        setup: impl FnOnce(&mut Context),
    ) -> Self {
        Self::opening_in(
            Scratch::new(name),
            front_end,
            Opens::OnMenus,
            played(),
            setup,
        )
    }

    /// The game's launcher's run, `name` telling its folder from other tests'. It offers the game's
    /// window windowed at 1280 by 720 on the first monitor.
    pub(super) fn launching(name: &str) -> Self {
        Self::set_up(name, with_levels().launcher(), |cx| {
            cx.read_settings();
            cx.ui.front.launch = Some(Launch {
                fullscreen: false,
                monitor: 0,
                windowed: [1280, 720],
                plays: false,
            });
        })
    }

    /// Like [`at_menu`](Self::at_menu), of a game that binds no actions.
    pub(super) fn unbound(name: &str, front_end: FrontEnd) -> Self {
        let scratch = Scratch::new(name);
        let actions = Actions::default();
        Self::opening_in(scratch, front_end, Opens::OnMenus, actions, |_| {}).past_the_title()
    }

    fn past_the_title(mut self) -> Self {
        self.press(Key::Enter);
        self.seconds(1.5);
        self.press(Key::Enter);
        self.seconds(1.0);
        assert_eq!(self.stage(), Stage::Menu);
        self
    }

    /// Where the run keeps its file `name`.
    pub(super) fn kept(&self, name: &str) -> PathBuf {
        self.scratch.0.join(name)
    }

    /// Like [`new`](Self::new), playing.
    pub(super) fn in_play(name: &str, front_end: FrontEnd) -> Self {
        Self::opening(name, front_end, Opens::InPlay)
    }

    /// Like [`new`](Self::new), with the menus asleep.
    pub(super) fn asleep(name: &str, front_end: FrontEnd) -> Self {
        Self::opening(name, front_end, Opens::Asleep)
    }

    fn opening(name: &str, front_end: FrontEnd, opens: Opens) -> Self {
        Self::opening_in(Scratch::new(name), front_end, opens, played(), |_| {})
    }

    /// A run whose game and kept files are in `scratch`, and whose player does `actions`, its
    /// context set up by `setup` before the menus open.
    fn opening_in(
        scratch: Scratch,
        front_end: FrontEnd,
        opens: Opens,
        actions: Actions<Act>,
        setup: impl FnOnce(&mut Context),
    ) -> Self {
        let root = &scratch.0;
        fs::create_dir_all(root.join("scenes")).expect("a folder");
        for scene in SCENES {
            let path = root.join(format!("scenes/{scene}.ron"));
            fs::write(path, "(\n    entities: {},\n)\n").expect("a scene");
        }
        let app = App::new("Game").root(root).front_end(front_end);
        let mut cx = Context::of_run(None, &app, false);
        cx.project.start = Some(root.join("scenes/home.ron"));
        cx.ui.front.opens = opens;
        cx.keep_state_in(root.clone());
        cx.read_progress();
        let (heard, does) = (Rc::default(), Next::default());
        let mut stack = Stack::default();
        stack.push_layer(Plays {
            actions,
            heard: Rc::clone(&heard),
            does: Arc::clone(&does),
        });
        stack.attach(&mut cx).expect("attached");
        setup(&mut cx);
        let mut bench = Self {
            cx,
            stack,
            stepper: Stepper::default(),
            frame: Extracted::default(),
            view: [1920, 1080],
            heard,
            does,
            scratch,
        };
        bench.frames(2);
        bench
    }

    /// Gives the view another size, in pixels.
    pub(super) fn view(&mut self, size: [u32; 2]) {
        self.view = size;
        self.frames(2);
    }

    pub(super) fn frames(&mut self, count: u32) {
        for _ in 0..count {
            let (stack, cx) = (&mut self.stack, &mut self.cx);
            run_frame(stack, cx, FRAME, &mut self.stepper, None);
            let view = Viewport {
                origin: [0, 0],
                size: self.view,
            };
            cx.extract(&mut self.frame, view);
        }
    }

    pub(super) fn seconds(&mut self, seconds: f32) {
        self.frames((seconds / FRAME.as_secs_f32()).ceil() as u32);
    }

    /// Has the game do `does` in its next tick.
    pub(super) fn in_tick(&mut self, does: Does) {
        *self.does.lock().expect("unpoisoned") = Some(does);
    }

    /// Sends `event`, as the window would.
    pub(super) fn send(&mut self, event: &Event<'_>) -> ControlFlow<()> {
        self.stack.event(&mut self.cx, event)
    }

    /// Presses `key` and lets go, with a frame after each.
    pub(super) fn press(&mut self, key: Key) {
        for pressed in [true, false] {
            let _ = self.send(&Event::key(key, pressed, false));
            self.frames(1);
        }
    }

    /// Presses `button` of a pad and lets go, with a frame after each.
    pub(super) fn press_pad(&mut self, button: PadButton) {
        for pressed in [true, false] {
            let pad = Pad(0);
            let _ = self.send(&Event::PadButton {
                pad,
                button,
                pressed,
            });
            self.frames(1);
        }
    }

    /// Holds `key` for `seconds`, with the repeats the engine gives a held way, and lets go.
    pub(super) fn hold(&mut self, key: Key, seconds: f32) {
        let _ = self.send(&Event::key(key, true, false));
        self.seconds(seconds);
        let _ = self.send(&Event::key(key, false, false));
        self.frames(1);
    }

    /// Clicks the middle of the node `name` of the page that shows.
    pub(super) fn click(&mut self, name: &str) {
        let rect = self.rect(name);
        self.point(rect.at + rect.size / 2.0);
        for pressed in [true, false] {
            self.main_button(pressed);
        }
    }

    /// Moves the pointer to `at`, in canvas units from the view's top left.
    pub(super) fn point(&mut self, at: Vec2) {
        let at = at * (self.view[1] as f32 / 1080.0);
        let _ = self.send(&Event::CursorMoved {
            x: at.x.into(),
            y: at.y.into(),
        });
        self.frames(1);
    }

    pub(super) fn main_button(&mut self, pressed: bool) {
        let button = MouseButton::Left;
        let _ = self.send(&Event::MouseButton { button, pressed });
        self.frames(1);
    }

    /// Where the node `name` of the page that shows is.
    pub(super) fn rect(&mut self, name: &str) -> UiRect {
        let rect = self.ui().rect(&mut self.cx, name);
        rect.unwrap_or_else(|| panic!("{name} shows"))
    }

    /// The UI of the page that shows.
    pub(super) fn ui(&self) -> GameUi {
        self.shell().top_ui().expect("a page")
    }

    pub(super) fn shell(&self) -> &Shell {
        (self.cx.ui.front.shell.as_ref()).expect("the front end is open")
    }

    pub(super) fn stage(&self) -> Stage {
        self.shell().shared().stage()
    }

    /// The page that shows, if any does.
    pub(super) fn page(&self) -> Option<Page> {
        self.shell().page()
    }

    /// The kind, the states and the texts of the control `name` of the page that shows, if it
    /// shows.
    pub(super) fn control(&mut self, name: &str) -> Option<(Kind, Vec<String>, Vec<String>)> {
        let page = self.ui().ui(&mut self.cx).inspect();
        let at = (page.nodes.iter()).position(|node| node.name == Some(name) && node.visible)?;
        let texts = page.nodes.iter().filter(|node| {
            let mut above = node.parent;
            while let Some(parent) = above.filter(|&parent| parent != at) {
                above = page.nodes[parent].parent;
            }
            above == Some(at)
        });
        // A stepper's value is its own.
        let node = &page.nodes[at];
        let texts = texts.chain([node]);
        let texts = texts.filter_map(|node| Some(node.text?.to_owned()));
        let states = node.states.iter().map(|&state| state.to_owned());
        Some((node.kind, states.collect(), texts.collect()))
    }

    pub(super) const PAGE_VIEWS: [([u32; 2], f32); 4] = [
        ([1920, 1080], 1.0),
        ([1440, 1080], 1.4),
        ([1728, 1080], 1.4),
        ([2520, 1080], 1.4),
    ];

    /// Walks every settings row or keyboard binding, then wraps to the first.
    pub(super) fn check_page_rows(&mut self, extra: &[&str]) {
        let page = self.ui().ui(&mut self.cx).inspect();
        let rows: Vec<_> = page
            .nodes
            .iter()
            .filter(|node| node.visible)
            .filter_map(|node| node.name)
            .filter(|name| {
                name.starts_with("row:") || name.starts_with("keys:") || *name == "reset"
            })
            .map(str::to_owned)
            .collect();
        assert!(rows.len() > 1, "only {rows:?}");
        let [width, height] = self.view.map(|side| side as f32);
        let view = Vec2::new(1080.0 * width / height, 1080.0);
        let text_size = self.cx.player_settings().text_size;
        for row in &rows {
            self.seconds(0.3);
            assert_eq!(self.focused().as_ref(), Some(row), "{rows:?}");
            for name in [row.as_str(), "about"]
                .into_iter()
                .chain(extra.iter().copied())
            {
                let rect = self.rect(name);
                let inside = rect.at.cmpge(Vec2::ZERO).all() && rect.end().cmple(view).all();
                assert!(inside, "{name} at {rect:?}, {view} {text_size} {row}");
            }
            assert!(
                self.rect(row).end().x <= self.rect("about").at.x,
                "{row} under its panel"
            );
            let faults = self.footer_faults();
            assert!(faults.is_empty(), "{view} {text_size} {row}: {faults:#?}");
            self.press(Key::ArrowDown);
        }
        assert_eq!(self.focused().as_ref(), rows.first(), "wrap after {rows:?}");
    }

    /// What's wrong with the footer of the page that shows: a prompt of it outside the title-safe
    /// area, the middle 90% of the view, or anything else the page shows under the strip its
    /// prompts are on. The strip's left end fades out over what's past it. Rows, columns, stacks
    /// and scrolls only hold what shows, so they aren't counted.
    pub(super) fn footer_faults(&mut self) -> Vec<String> {
        let page = self.ui().ui(&mut self.cx).inspect();
        let nodes = &page.nodes;
        let in_footer = |node: &InspectedNode<'_>| node.component == Some("Footer");
        let Some(footer) = nodes.iter().position(in_footer) else {
            return vec!["no footer".to_owned()];
        };
        let strip = nodes
            .iter()
            .find(|node| in_footer(node) && node.style == "footer");
        let area = strip.expect("the footer's strip").rect;
        let [width, height] = self.view.map(|side| side as f32);
        let view = Vec2::new(1080.0 * width / height, 1080.0);
        let safe = [view * 0.05, view * 0.95];
        let above = |mut at: usize| {
            std::iter::from_fn(move || {
                at = nodes[at].parent?;
                Some(at)
            })
        };
        let mut faults = Vec::new();
        for (at, node) in nodes.iter().enumerate() {
            let holds = matches!(
                node.kind,
                Kind::Row | Kind::Column | Kind::Stack | Kind::Scroll | Kind::Spacer
            );
            if holds || !node.visible || node.opacity <= 0.0 {
                continue;
            }
            // What shows of it, inside every scroll it's in.
            let [mut start, mut end] = [node.rect.at, node.rect.end()];
            for scroll in above(at).filter(|&above| nodes[above].kind == Kind::Scroll) {
                start = start.max(nodes[scroll].rect.at);
                end = end.min(nodes[scroll].rect.end());
            }
            if start.cmpge(end).any() {
                continue;
            }
            let called = node.name.or(node.text).unwrap_or("?");
            if above(at).any(|above| above == footer) {
                if start.cmplt(safe[0]).any() || end.cmpgt(safe[1]).any() {
                    faults.push(format!(
                        "{called} at {start}..{end} is past the title-safe area"
                    ));
                }
            } else if start.cmplt(area.end()).all() && end.cmpgt(area.at).all() {
                faults.push(format!(
                    "{called} at {start}..{end} is under the footer at {area:?}"
                ));
            }
        }
        faults
    }

    /// The name of the focused node of the page that shows.
    pub(super) fn focused(&mut self) -> Option<String> {
        let ui = self.shell().top_ui()?;
        ui.focused(&mut self.cx).map(|name| name.to_string())
    }

    /// Moves the focus down until `name` has it.
    pub(super) fn focus_down_to(&mut self, name: &str) {
        for _ in 0..200 {
            if self.focused().as_deref() == Some(name) {
                return;
            }
            self.press(Key::ArrowDown);
        }
        panic!("no way down to {name}, only to {:?}", self.focused());
    }

    /// How many scenes have changed in.
    pub(super) fn changes(&self) -> u64 {
        let world = self.cx.world();
        world.resource::<SceneIn>().map_or(0, |scene| scene.changes)
    }

    /// The texts of the page that shows, in the order they draw.
    pub(super) fn texts(&mut self) -> Vec<String> {
        let ui = self.shell().top_ui().expect("a page");
        self.texts_of(ui)
    }

    /// Whether the page that shows says `text`.
    pub(super) fn says(&mut self, text: &str) -> bool {
        self.texts().iter().any(|said| said == text)
    }

    /// The texts of what's over play, and of what's over everything.
    pub(super) fn texts_over(&mut self) -> [Vec<String>; 2] {
        let uis = self.shell().over_play().uis();
        uis.map(|ui| self.texts_of(ui))
    }

    fn texts_of(&mut self, ui: GameUi) -> Vec<String> {
        if !ui.showing(&mut self.cx) {
            return Vec::new();
        }
        ui.draw(&mut self.cx);
        let paint = &self.cx.uis().paint;
        let texts = paint.pieces.iter().filter_map(|piece| match piece {
            Piece::Text { text, .. } => Some(&paint.text[text.start as usize..text.end as usize]),
            _ => None,
        });
        // Where a text wraps depends on the view.
        let texts = texts.map(|text| text.replace('\n', " "));
        texts
            .map(|text| crate::font::icons::spelled(&text))
            .collect()
    }

    /// What the game heard since the last time, except the scenes it's asked for.
    pub(super) fn heard(&mut self) -> Vec<String> {
        self.heard.take()
    }
}
