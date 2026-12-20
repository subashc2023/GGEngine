//! The shell the front end's pages stand in.
//!
//! [`Shell`] shows the page the player is on, gives it their input, and does what it asks for
//! ([`Go`]). A page is a UI file and its code, a [`Screen`]. The run's stage ([`Flow`]) says which
//! page is at the bottom, and those it opened are stacked on it, each showing alone:
//!
//! | Stage | Bottom page |
//! |---|---|
//! | `Launch` | [`Page::Launcher`] |
//! | `Boot` | [`Page::Boot`] |
//! | `Title`, `Menu` | [`Page::Menu`] |
//! | `Pause` | [`Page::Pause`] |
//! | `Play` | none |
//! | `Leaving` | what showed before, which fades with the picture |
//!
//! Pages change only themselves. The shell sees to what's around them: the world's hold and blur,
//! the music, the muffling, the pointer, the darkness over a change of scene, and a menu left
//! alone, which fades out to leave the live scene.
//!
//! In a stage other than `Play`, and in the dark before a level shows, the shell takes every input,
//! so the game hears none. What lets go of something still passes, as it does under any layer.
//! What's still held as the shell gives the input back, the game then hears ([`HeldInput`]).

#[cfg(test)]
mod tests;

use std::ops::ControlFlow;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gg_core::Result;
use gg_core::math::{Mat4, Vec2, Vec4};
use tracing::info;

use super::flow::{self, Cover, Flow, Happened, Stage};
use super::held_input::HeldInput;
use super::motion::Fade;
use super::over_play::OverPlay;
use super::rows;
use super::tune::{Timed, Tune};
use super::{
    FrontEnd, Level, ask, bindings, boot, calibrate, credits, first, levels, menu, pause, settings,
};
use crate::asks::Goes;
use crate::audio::own;
use crate::canvas::CANVAS_HEIGHT;
use crate::codes;
use crate::game_ui::{GameUi, UiData, UiEvent, UiListWriter};
use crate::layer::toggles_mode;
use crate::{Align, Bus, Context, Event, Key, Music, PadButton, Panel, Sound, SoundOptions};

/// A page of the front end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Page {
    /// What the player picks before the game starts ([`FrontEnd::launcher`]).
    Launcher,
    /// The engine's mark, then the game's cards.
    Boot,
    /// What a first run asks before the title.
    First,
    /// What a first run on an HDR display sets its picture by, over [`First`](Self::First).
    Calibrate,
    /// The title, and the main menu it turns into.
    Menu,
    Levels,
    Settings,
    /// The player's bindings, from the settings.
    Bindings,
    Credits,
    Pause,
    /// The question in [`Shared::question`].
    Ask,
}

impl Page {
    const ALL: [Self; 11] = [
        Self::Launcher,
        Self::Boot,
        Self::First,
        Self::Calibrate,
        Self::Menu,
        Self::Levels,
        Self::Settings,
        Self::Bindings,
        Self::Credits,
        Self::Pause,
        Self::Ask,
    ];

    fn screen(self) -> Box<dyn Screen> {
        match self {
            Self::Launcher => Box::new(settings::Launcher::default()),
            Self::Boot => Box::new(boot::Boot::default()),
            Self::First => Box::new(first::First::default()),
            Self::Calibrate => Box::new(calibrate::Calibrate::default()),
            Self::Menu => Box::new(menu::Menu::default()),
            Self::Levels => Box::new(levels::Levels::default()),
            Self::Settings => Box::new(settings::Settings::default()),
            Self::Bindings => Box::new(bindings::Bindings::default()),
            Self::Credits => Box::new(credits::Credits::default()),
            Self::Pause => Box::new(pause::Pause::default()),
            Self::Ask => Box::new(ask::Ask::default()),
        }
    }

    /// The page at the bottom in `stage`.
    fn under(stage: Stage) -> Option<Self> {
        match stage {
            Stage::Launch => Some(Self::Launcher),
            Stage::Boot => Some(Self::Boot),
            Stage::Title | Stage::Menu => Some(Self::Menu),
            Stage::Pause => Some(Self::Pause),
            Stage::Asleep | Stage::Play | Stage::Leaving => None,
        }
    }
}

/// What a page asks the shell to do next.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Go {
    Stay,
    /// Opens a page on this one.
    To(Page),
    /// Closes this page for the one it was opened from. The bottom page stays.
    Back,
    /// Asks something. The answer comes to this page's [`Screen::answered`].
    Ask(Question),
    /// Answers the question asked, by the answer's place.
    Answer(usize),
    /// Opens on the title once what's behind it has loaded, from the boot. Goes back to it, from
    /// the main menu.
    Title,
    /// Shows the main menu, from the title.
    Menu,
    /// Opens a page of the main menu over the scene there is, from the pause.
    MenuAt(Page),
    /// Plays a scene, by its path from the asset root.
    Play(Arc<str>),
    /// Plays a scene behind the menus.
    Preview(Arc<str>),
    /// Plays the scene there is from its start.
    Restart,
    /// Goes on with the game, from the pause.
    Resume,
    /// Leaves the game for the main menu and the scene behind it.
    Home,
    /// Fades out and ends the run.
    Quit,
}

/// A question that takes the page's place until it's answered.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Question {
    pub(super) title: String,
    pub(super) text: String,
    pub(super) answers: Vec<String>,
    /// The answer the focus starts on.
    pub(super) first: usize,
    /// The answer that Back gives.
    pub(super) back: usize,
    /// How many seconds the player has, and the answer their silence gives.
    pub(super) wait: Option<(f32, usize)>,
    /// Whether it asks about ending the run.
    pub(super) quits: bool,
    /// What its page shows to answer by: `"hdr"` for the picture HDR is judged by, or none.
    pub(super) picture: &'static str,
}

/// What a page's code works with: the context, the page's UI and what pages share.
pub(super) struct Here<'a> {
    pub(super) cx: &'a mut Context,
    pub(super) ui: GameUi,
    pub(super) shared: &'a mut Shared,
}

impl Here<'_> {
    /// Sets `name` of the page's data ([`GameUi::set`]).
    pub(super) fn set<'v>(&mut self, name: &str, value: impl Into<UiData<'v>>) {
        self.ui.set(self.cx, name, value);
    }

    /// Writes a list of the page's data ([`GameUi::list`]).
    pub(super) fn list(&mut self, name: &str) -> UiListWriter<'_> {
        self.ui.list(self.cx, name)
    }

    /// Moves the focus, if the page's file has a node named `name`. A game's own file may not.
    pub(super) fn focus(&mut self, name: &str) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a game's own file may not have the node"
        )]
        let _ = self.ui.focus(self.cx, name);
    }
}

/// A page's code. Its file says how it looks, and it sets the file's data and answers its events.
pub(super) trait Screen {
    /// Its file's path from a game's asset root, where a game's own replaces it, and its text.
    fn file(&self) -> (&'static str, &'static str);

    /// As the page opens, before it shows.
    fn open(&mut self, _here: &mut Here<'_>) {}

    /// As a page opened on this one closes.
    fn returned(&mut self, _here: &mut Here<'_>) {}

    /// An event before the page's UI has it, such as any button for a title, or the next key for a
    /// binding. `None` leaves it to the UI.
    fn raw(&mut self, _here: &mut Here<'_>, _event: &Event<'_>) -> Option<Go> {
        None
    }

    /// What the player did on the page.
    fn on(&mut self, here: &mut Here<'_>, event: &UiEvent) -> Go;

    /// Each frame the page is on top, `dt` seconds after the last, before it draws.
    fn update(&mut self, _here: &mut Here<'_>, _dt: f32) -> Go {
        Go::Stay
    }

    /// The answer to the question this page asked, by its place. The page shows again after it, so
    /// [`returned`](Self::returned) comes next, unless the answer ends the run.
    fn answered(&mut self, _here: &mut Here<'_>, _answer: usize) -> Go {
        Go::Stay
    }

    /// A scene arrived, or didn't.
    fn happened(&mut self, _here: &mut Here<'_>, _what: &Happened) -> Go {
        Go::Stay
    }

    /// How blurred the world is behind it, from 0 to 1.
    fn blur(&self) -> f32 {
        0.0
    }

    /// Whether the music and the sounds are heard as they are behind it, though the game is paused.
    fn clear(&self) -> bool {
        false
    }

    /// Whether it fades out when it's left alone.
    fn rests(&self) -> bool {
        true
    }

    /// Whether it shows the picture the peak is set by, for which the display is told its own peak
    /// ([`Context::set_peak_picture`]).
    fn shows_peak(&self) -> bool {
        false
    }
}

/// What every page reads.
pub(super) struct Shared {
    /// What the game gave its front end.
    pub(super) game: Rc<FrontEnd>,
    /// The game's levels that have what they need.
    pub(super) levels: Vec<Level>,
    /// The scene behind the menus, by its path from the asset root, and the one Play opens. `None`
    /// in a run without a start scene whose game names none.
    pub(super) home: Option<Arc<str>>,
    pub(super) start: Option<Arc<str>>,
    /// What [`Page::Ask`] asks.
    pub(super) question: Question,
    /// The page that opened the last one to open, as it opened. `None` under a stage's first.
    pub(super) opener: Option<Page>,
    pub(super) cues: Cues,
    flow: Flow,
    /// The scene the run started in.
    opened: Option<Arc<str>>,
    /// Whether the pad in use is gone, and nobody has used another device since.
    pub(super) lost_pad: bool,
    pub(super) rate: Rate,
}

/// The frame rate, in whole frames a second.
#[derive(Default)]
pub(super) struct Rate {
    /// As last read: 0 until it has been.
    pub(super) now: f32,
    /// The frames since, and their time.
    frames: u32,
    passed: Duration,
}

impl Rate {
    /// How often it's read. Oftener, and no one could read it.
    const READ: Duration = Duration::from_millis(500);

    /// Counts a frame `dt` after the last. `dt` is as long as it took, however long that is.
    fn count(&mut self, dt: Duration) {
        self.frames += 1;
        self.passed += dt;
        if self.passed >= Self::READ {
            self.now = (self.frames as f32 / self.passed.as_secs_f32()).round();
            (self.frames, self.passed) = (0, Duration::ZERO);
        }
    }
}

impl Shared {
    pub(super) fn stage(&self) -> Stage {
        self.flow.stage()
    }

    /// Seconds in the stage.
    pub(super) fn since(&self) -> f32 {
        self.flow.since()
    }

    /// Whether a scene is on its way in.
    pub(super) fn travels(&self) -> bool {
        self.flow.travels()
    }

    /// Whether nothing is on its way in, so that the scene can be seen.
    pub(super) fn loaded(&self, cx: &Context) -> bool {
        !self.travels() && cx.loading().is_empty()
    }

    /// What's dark for a scene on its way in.
    pub(super) fn covered(&self) -> Option<Cover> {
        self.flow.covered()
    }

    /// The scene there is, by its path from the asset root.
    pub(super) fn scene(&self) -> Option<&str> {
        self.flow.scene().or(self.opened.as_deref())
    }

    /// The level that plays, if the scene there is one, and its place among
    /// [`levels`](Self::levels).
    pub(super) fn level(&self) -> Option<(usize, &Level)> {
        let scene = self.scene()?;
        let mut levels = self.levels.iter().enumerate();
        levels.find(|(_, level)| level.scene == scene)
    }
}

/// The sounds that no style plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cue {
    /// The engine's mark draws. Its accent is 0.9 s in.
    Sting,
    /// PRESS ANY BUTTON was answered, or play begins.
    Start,
    /// The pause menu opens, and closes.
    Open,
    Close,
    /// What a volume is heard by as it's set ([`Cues::sample`]).
    Sample,
}

/// [`Cue`]s, added once as the front end opens.
pub(super) struct Cues {
    sounds: [Sound; 5],
    /// The buses sampled, for tests.
    #[cfg(test)]
    pub(super) sampled: std::cell::RefCell<Vec<Bus>>,
}

impl Cues {
    fn add(cx: &mut Context) -> Self {
        let cues = [
            &own::STING,
            &own::START,
            &own::OPEN,
            &own::CLOSE,
            &own::CONFIRM,
        ];
        Self {
            sounds: cues.map(|cue| cx.add_own_sound(cue)),
            #[cfg(test)]
            sampled: Default::default(),
        }
    }

    pub(super) fn play(&self, cx: &mut Context, cue: Cue) {
        cx.play_interface_sound(self.sounds[cue as usize], SoundOptions::default());
    }

    /// Plays a sound as loud as the player has `bus`.
    pub(super) fn sample(&self, cx: &mut Context, bus: Bus) {
        #[cfg(test)]
        self.sampled.borrow_mut().push(bus);
        cx.sample_sound(self.sounds[Cue::Sample as usize], bus);
    }
}

struct Held {
    screen: Box<dyn Screen>,
    ui: GameUi,
}

/// How long a menu is left alone before it fades out, in seconds.
const ALONE: f32 = 90.0;

/// How long the world takes to blur and to clear, in seconds.
const BLURRING: f32 = 0.25;

/// How long the music and the sounds take to muffle and to clear.
const MUFFLING: Duration = Duration::from_millis(300);

/// How long the menus' music takes to come, and to give way to the game's.
const MUSIC: Duration = Duration::from_millis(1_200);

/// The longest step the front end takes in a frame, in seconds. The frames that load a game are
/// long, and the mark would be gone before it's seen.
pub(super) const LONGEST_STEP: f32 = 0.05;

/// How long the display stays on for a game that nobody plays any more, in seconds.
const UNPLAYED: f32 = 1800.0;

/// How far the pointer goes to wake a menu that was left alone, in pixels.
const WAKES: f64 = 8.0;

/// The front end of a run, while it's awake.
pub(crate) struct Shell {
    shared: Shared,
    /// By [`Page`], in order.
    pages: Vec<Held>,
    /// The pages open, the one that shows last.
    stack: Vec<Page>,
    /// The stage the stack is for.
    stage: Stage,
    /// The stage and the stack left for a scene on its way in, to go back to if it doesn't come.
    left: Option<(Stage, Vec<Page>)>,
    /// The page to open as the menus next show.
    then: Option<Page>,
    /// Whether to open the first run's page before the title.
    first_run: bool,
    /// Picks a first run's graphics, until it has or the picture shows.
    tune: Option<Tune>,
    over_play: OverPlay,
    music: Option<Music>,
    blur: Fade,
    /// What the shell last asked of the run: its blur, its muffling and its hold.
    asked: (f32, bool, bool),
    /// Seconds without input, and whether the page that shows faded out for it.
    alone: f32,
    resting: bool,
    /// Where the pointer was as the player last did something.
    pointer: Option<Vec2>,
    held: HeldInput,
    /// Seconds since the player did anything.
    idle: f32,
    minimized: bool,
    /// Whether the full-resolution boot mark (`gg:mark`) was released after Boot finished.
    mark_released: bool,
}

impl Shell {
    pub(super) fn open(cx: &mut Context, game: Rc<FrontEnd>) -> Result<Self> {
        let mut pages = Vec::new();
        for page in Page::ALL {
            let screen = page.screen();
            let (path, text) = screen.file();
            // No script or layer of the game has a UI of such a name.
            let ui = cx.add_ui_embedded(&format!("gg:{path}"), path, text)?;
            ui.show(cx, false);
            pages.push(Held { screen, ui });
        }
        let music = game.music.as_ref().and_then(|path| {
            let added = cx.add_music("the menus' music", path);
            (added.inspect_err(|error| gg_core::log_warn!(error))).ok()
        });
        let opened: Option<Arc<str>> = super::opened(cx).map(Arc::from);
        let scene = |named: &Option<String>| match named {
            Some(named) => Some(Arc::from(named.as_str())),
            None => opened.clone(),
        };
        let mut shared = Shared {
            levels: game.levels_there(cx).cloned().collect(),
            home: scene(&game.backdrop),
            start: scene(&game.start),
            question: Question::default(),
            opener: None,
            cues: Cues::add(cx),
            flow: Flow::default(),
            lost_pad: false,
            rate: Rate::default(),
            opened,
            game,
        };
        let launches = cx.ui.front.launch.is_some();
        shared
            .flow
            .open(cx.ui.front.opens, cx.world().scene(), launches);
        // The scene behind the menus loads behind the mark. The launcher's run has none to load.
        if shared.stage() == Stage::Boot
            && let Some(home) = shared
                .home
                .clone()
                .filter(|home| shared.scene() != Some(home))
        {
            shared.flow.travel(&home, Cover::All, Stage::Boot);
        }
        Ok(Self {
            over_play: OverPlay::open(cx)?,
            first_run: cx.ui.front.first_run,
            tune: cx.ui.front.first_run.then(Tune::default),
            shared,
            pages,
            stack: Vec::new(),
            stage: Stage::Asleep,
            left: None,
            then: None,
            music,
            blur: Fade::default(),
            asked: (0.0, false, false),
            alone: 0.0,
            resting: false,
            pointer: None,
            held: HeldInput::default(),
            idle: 0.0,
            minimized: false,
            mark_released: false,
        })
    }

    #[cfg(test)]
    pub(super) fn shared(&self) -> &Shared {
        &self.shared
    }

    #[cfg(test)]
    pub(super) fn over_play(&self) -> &OverPlay {
        &self.over_play
    }

    /// The page that shows.
    pub(super) fn page(&self) -> Option<Page> {
        self.stack.last().copied()
    }

    /// Whether the music and the world's sounds are muffled.
    #[cfg(test)]
    pub(super) fn muffles(&self) -> bool {
        self.asked.1
    }

    #[cfg(test)]
    pub(super) fn top_ui(&self) -> Option<GameUi> {
        Some(self.pages[self.page()? as usize].ui)
    }

    /// An event, before the layers have it.
    pub(super) fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        if let Event::Focused(focused) = *event
            && self.shared.stage() != Stage::Leaving
        {
            cx.set_away(!focused);
        }
        match *event {
            Event::Minimized => self.minimized = true,
            Event::Restored => self.minimized = false,
            Event::Focused(false) if cx.player_settings().pause_in_background => self.pause(cx),
            Event::PadDisconnected { pad } if cx.player.devices.pad() == Some(pad) => {
                self.shared.lost_pad = true;
                self.pause(cx);
            }
            Event::PadConnected { .. } => self.shared.lost_pad = false,
            _ if is_press(event) => self.shared.lost_pad = false,
            _ => {}
        }
        if is_input(event) {
            self.idle = 0.0;
        }
        let takes = self.takes_input();
        self.held.note(event, takes);
        // A page lets go of what's held on it as the focus goes, like the pointer leaves it.
        let leaves = matches!(
            event,
            Event::CursorEntered | Event::CursorLeft | Event::Focused(false)
        );
        if takes && leaves {
            self.give(cx, event);
        }
        if !takes || !is_input(event) {
            return ControlFlow::Continue(());
        }
        if self.wakes(cx, event) {
            return ControlFlow::Break(());
        }
        // The window's own key: the menus take every other, so it wouldn't hear of it.
        if let Event::Key {
            key,
            pressed: true,
            repeat,
        } = *event
            && toggles_mode(key, repeat, cx.raw_input(), cfg!(target_os = "macos"))
        {
            // The launcher's window is never fullscreen.
            if let Some(window) = cx.window().filter(|_| cx.ui.front.launch.is_none()) {
                window.toggle_mode();
            }
            return ControlFlow::Break(());
        }
        // In the dark there's nothing to choose by, except the launcher, which has nothing behind.
        let shows = matches!(self.stage, Stage::Launch | Stage::Boot);
        if self.shared.flow.covered() != Some(Cover::All) || shows {
            self.give(cx, event);
        }
        ControlFlow::Break(())
    }

    /// An event that neither the pages nor a layer took.
    pub(super) fn left_over(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        if super::pauses(event) {
            self.pause(cx);
        }
        let closes = matches!(event, Event::CloseRequested);
        if !closes || self.shared.stage() == Stage::Leaving {
            return ControlFlow::Continue(());
        }
        // A window that's kept open to ask comes back from minimized.
        if self.asks_to_quit(cx) {
            return ControlFlow::Break(());
        }
        // Closing it fades out as Quit does. Minimized, nobody would see that.
        if self.minimized {
            return ControlFlow::Continue(());
        }
        self.go(cx, Go::Quit);
        ControlFlow::Break(())
    }

    /// Takes the player where a tick asked to, unless they're on the way elsewhere or in the menus.
    fn take_player(&mut self, cx: &mut Context) {
        let Some((from, _)) = cx.ui.front.goes else {
            return;
        };
        let stale = from != flow::changes(cx).0;
        let leaves = self.shared.flow.leaves();
        match self.shared.stage() {
            _ if stale || leaves => {
                cx.ui.front.goes = None;
                return;
            }
            Stage::Play => {}
            // A session's world plays on behind it. Alone, the world holds, and so does what it
            // asked.
            Stage::Pause if cx.networked() => {}
            Stage::Pause => return,
            _ => {
                cx.ui.front.goes = None;
                return;
            }
        }
        let Some((_, goes)) = cx.ui.front.goes.take() else {
            return;
        };
        let scene = match goes {
            Goes::Level(_) | Goes::Restart if cx.guest() => return,
            Goes::Level(scene) => Some(scene),
            Goes::Restart => super::playing(cx),
            Goes::Menu | Goes::Credits => {
                if goes == Goes::Credits {
                    cx.note_finished();
                    self.then = Some(Page::Credits);
                }
                cx.leave();
                return self.go(cx, Go::Home);
            }
        };
        if let Some(scene) = scene {
            (self.shared.flow).travel(&scene, Cover::All, Stage::Play);
        }
    }

    /// Asks whether to quit, over the pause menu, if that would lose something. Returns whether it
    /// asks: not while it already does, so closing the window twice always closes it.
    fn asks_to_quit(&mut self, cx: &mut Context) -> bool {
        let stage = self.shared.stage();
        let question = (self.page() == Some(Page::Ask)).then_some(&self.shared.question);
        if !matches!(stage, Stage::Play | Stage::Pause)
            || self.shared.travels()
            || question.is_some_and(|question| question.quits)
            || !(cx.unsaved() || cx.networked())
        {
            return false;
        }
        // Another question is answered as Back answers it, such as that of a display being tried.
        if let Some(back) = question.map(|question| question.back) {
            self.go(cx, Go::Answer(back));
        }
        self.pause(cx);
        while self.pop(cx) {}
        if let Some((held, mut here)) = self.top(cx) {
            let quit = UiEvent::Pressed("entry:quit".into());
            let go = held.screen.on(&mut here, &quit);
            self.go(cx, go);
        }
        true
    }

    /// Whether the player's input is the menus', not the game's. In the dark nobody sees a level to
    /// play it.
    fn takes_input(&self) -> bool {
        match self.shared.stage() {
            Stage::Asleep => false,
            Stage::Play => self.shared.covered() == Some(Cover::All),
            _ => true,
        }
    }

    /// See [`keeps_awake`](super::keeps_awake).
    pub(super) fn keeps_awake(&self, cx: &Context) -> bool {
        let plays = self.stage == Stage::Play && !cx.world_held();
        self.idle < UNPLAYED && (plays || self.page() == Some(Page::Credits))
    }

    /// What the menus kept of the input and is still held, once the input is the game's again.
    pub(super) fn given_back(&mut self) -> Vec<Event<'static>> {
        match self.takes_input() {
            true => Vec::new(),
            false => self.held.take(),
        }
    }

    fn pause(&mut self, cx: &mut Context) {
        if self.shared.stage() == Stage::Play && !self.shared.travels() {
            self.shared.cues.play(cx, Cue::Open);
            self.shared.flow.go(Stage::Pause);
            self.follow(cx);
        }
    }

    /// Notes that the player is there. Returns whether `event` did no more than wake a menu that
    /// had faded out.
    fn wakes(&mut self, cx: &mut Context, event: &Event<'_>) -> bool {
        let does = match *event {
            Event::CursorMoved { x, y } => {
                let at = Vec2::new(x as f32, y as f32);
                let from = *self.pointer.get_or_insert(at);
                f64::from(at.distance(from)) > WAKES
            }
            Event::PadStick { value, .. } => value.length() > 0.5,
            Event::PadTrigger { value, .. } => value > 0.5,
            Event::MouseMotion { .. } => false,
            _ => event.let_go().is_none(),
        };
        if does {
            (self.alone, self.pointer) = (0.0, pointer(cx));
        }
        let rested = self.resting;
        if does && rested {
            self.resting = false;
            self.show_top(cx, true);
        }
        rested
    }

    /// Gives `event` to the page that shows, unless the run is ending.
    fn give(&mut self, cx: &mut Context, event: &Event<'_>) {
        if self.stage == Stage::Leaving {
            return;
        }
        // A question is answered first: a display being tried goes back only by its answer.
        let asks = self.stack.last() == Some(&Page::Ask);
        let resumes = self.stage == Stage::Pause && is_start(event) && !asks;
        let Some((held, mut here)) = self.top(cx) else {
            return;
        };
        let (go, moved) = match held.screen.raw(&mut here, event) {
            Some(go) => (go, false),
            None if resumes => (Go::Resume, false),
            None => match here.ui.event_aside(here.cx, event) {
                Some(heard) => {
                    let moved = matches!(heard, UiEvent::Focused(_));
                    (held.screen.on(&mut here, &heard), moved)
                }
                None => (Go::Stay, true),
            },
        };
        // The key that chose Resume isn't the game's. One that only moved the focus may be.
        if !moved {
            self.held.forget(event);
        }
        self.go(cx, go);
    }

    /// The page that shows, and what its code works with.
    fn top<'a>(&'a mut self, cx: &'a mut Context) -> Option<(&'a mut Held, Here<'a>)> {
        let &page = self.stack.last()?;
        Some(self.at(cx, page))
    }

    /// `page`, and what its code works with.
    fn at<'a>(&'a mut self, cx: &'a mut Context, page: Page) -> (&'a mut Held, Here<'a>) {
        let held = &mut self.pages[page as usize];
        let here = Here {
            cx,
            ui: held.ui,
            shared: &mut self.shared,
        };
        (held, here)
    }

    fn show_top(&self, cx: &mut Context, shown: bool) {
        if let Some(&page) = self.stack.last() {
            self.pages[page as usize].ui.show(cx, shown);
        }
    }

    /// Does what a page asked for.
    fn go(&mut self, cx: &mut Context, go: Go) {
        let flow = &mut self.shared.flow;
        match go {
            Go::Stay => return,
            Go::To(page) => self.push(cx, page),
            Go::Back => {
                let levels = self.page() == Some(Page::Levels);
                if self.pop(cx)
                    && let Some((held, mut here)) = self.top(cx)
                {
                    held.screen.returned(&mut here);
                }
                // The main menu is over its own scene, not over the level last looked at.
                if levels && let Some(home) = self.shared.home.clone() {
                    self.go(cx, Go::Preview(home));
                }
            }
            Go::Ask(question) => {
                self.shared.question = question;
                self.push(cx, Page::Ask);
            }
            Go::Answer(answer) => {
                let Some(asker) = self.stack.len().checked_sub(2) else {
                    return;
                };
                let (held, mut here) = self.at(cx, self.stack[asker]);
                let go = held.screen.answered(&mut here, answer);
                // The question that ends the run stays, and fades with the rest.
                if go != Go::Quit {
                    self.go(cx, Go::Back);
                }
                self.go(cx, go);
                return;
            }
            Go::Title if self.stage == Stage::Boot => flow.reveal(Stage::Title),
            Go::Title => flow.go(Stage::Title),
            Go::Menu => flow.go(Stage::Menu),
            Go::MenuAt(page) => {
                self.then = Some(page);
                flow.go(Stage::Menu);
            }
            Go::Play(scene) => {
                self.shared.cues.play(cx, Cue::Start);
                flow.travel(&scene, Cover::All, Stage::Play);
            }
            Go::Preview(scene) => {
                if self.shared.scene() != Some(&*scene) || self.shared.travels() {
                    (self.shared.flow).travel(&scene, Cover::World, Stage::Menu);
                }
            }
            Go::Restart => {
                if let Some(scene) = self.shared.scene().map(Arc::<str>::from) {
                    (self.shared.flow).travel(&scene, Cover::All, Stage::Play);
                }
            }
            Go::Resume => {
                self.shared.cues.play(cx, Cue::Close);
                flow.go(Stage::Play);
            }
            Go::Home => match self.shared.home.clone() {
                Some(home) => flow.travel(&home, Cover::All, Stage::Menu),
                None => flow.go(Stage::Menu),
            },
            Go::Quit => {
                let fade = Duration::from_secs_f32(flow::LEAVING);
                cx.set_player_volume(Bus::Main, 0.0, fade);
                flow.go(Stage::Leaving);
            }
        }
        self.follow(cx);
    }

    fn push(&mut self, cx: &mut Context, page: Page) {
        self.show_top(cx, false);
        self.shared.opener = self.stack.last().copied();
        self.stack.push(page);
        self.show_top(cx, true);
        (self.alone, self.resting) = (0.0, false);
        if let Some((held, mut here)) = self.top(cx) {
            held.screen.open(&mut here);
        }
    }

    /// Closes the page that shows, unless it's the bottom one.
    fn pop(&mut self, cx: &mut Context) -> bool {
        if self.stack.len() < 2 {
            return false;
        }
        self.show_top(cx, false);
        self.stack.pop();
        self.show_top(cx, true);
        true
    }

    /// Opens the pages of the stage the run is in, if it changed. As the run ends, the one that
    /// shows stays and fades with the picture.
    fn follow(&mut self, cx: &mut Context) {
        let stage = self.shared.stage();
        if stage == self.stage {
            return;
        }
        let was = std::mem::replace(&mut self.stage, stage);
        if self.shared.travels() {
            self.left = Some((was, self.stack.clone()));
        }
        if stage == Stage::Leaving {
            return;
        }
        let bottom = Page::under(stage);
        if self.stack.first().copied() != bottom {
            self.show_top(cx, false);
            self.stack.clear();
            if let Some(bottom) = bottom {
                self.push(cx, bottom);
            }
        }
        if stage == Stage::Title && std::mem::take(&mut self.first_run) {
            self.push(cx, Page::First);
        }
        if stage == Stage::Menu
            && let Some(page) = self.then.take()
        {
            self.push(cx, page);
        }
    }

    /// Goes back to where the player was, since the scene they chose didn't come.
    fn undo(&mut self, cx: &mut Context) {
        let Some((stage, stack)) = self.left.take() else {
            return;
        };
        self.shared.flow.go(stage);
        self.stage = stage;
        self.show_top(cx, false);
        self.stack = stack;
        self.show_top(cx, true);
    }

    /// Goes on for a frame `dt` after the last, and draws, over what the layers drew.
    pub(super) fn update(&mut self, cx: &mut Context, dt: Duration) {
        self.shared.rate.count(dt);
        self.take_player(cx);
        let dt = dt.as_secs_f32().min(LONGEST_STEP);
        self.idle += dt;
        let happened = self.shared.flow.update(cx, dt);
        self.follow(cx);
        if !self.mark_released
            && self.stage != Stage::Boot
            && !self.pages[Page::Boot as usize].ui.showing(cx)
        {
            self.mark_released = true;
            cx.release_own_image("mark", self.pages[Page::Boot as usize].ui);
        }
        match &happened {
            Some(Happened::Arrived(_)) => self.left = None,
            Some(Happened::Failed(_)) => self.undo(cx),
            // The boot's scene was there already, so nothing arrived.
            None if !self.shared.travels() => self.left = None,
            None => {}
        }
        if let Some(happened) = happened {
            if self.stage == Stage::Play {
                if matches!(happened, Happened::Arrived(_)) {
                    cx.note_played();
                }
                self.over_play.happened(cx, &self.shared, &happened);
                // Nobody was there to pause as it loaded.
                let away = cx.ui.front.away && cx.player_settings().pause_in_background;
                if away || self.shared.lost_pad {
                    self.pause(cx);
                }
            }
            if let Some((held, mut here)) = self.top(cx) {
                let go = held.screen.happened(&mut here, &happened);
                self.go(cx, go);
            }
        }
        if self.stage != Stage::Leaving
            && let Some((held, mut here)) = self.top(cx)
        {
            let go = held.screen.update(&mut here, dt);
            self.go(cx, go);
        }
        cx.follow_display();
        self.tune(cx);
        self.rest(cx, dt);
        self.surround(cx, dt);
        self.draw(cx, dt);
        if self.stage == Stage::Leaving && self.shared.since() >= flow::LEAVING {
            cx.exit();
        }
    }

    /// Times a first run's graphics, and takes them a preset down if the machine can't run them.
    /// Past the lowest, it takes the render scale down, where the run renders at the settings'.
    fn tune(&mut self, cx: &mut Context) {
        let Some(tune) = &mut self.tune else {
            return;
        };
        // A first run's pages, whatever they ask on top.
        let opening = matches!(self.stage, Stage::Launch | Stage::Boot);
        let unseen = opening || self.stack.contains(&Page::First);
        let settings = cx.player_settings();
        let now = (settings.graphics(), settings.render_scale);
        let players = *tune.timing.get_or_insert(now) != now;
        if !unseen || players {
            self.tune = None;
            return;
        }
        // What loads takes the GPU's time too. An unfocused window, one that's still to fill its
        // monitor, or one that changed its size isn't timing normal play.
        let size = cx.view().map_or([0; 2], |view| view.size);
        let sized = std::mem::replace(&mut tune.size, size) == size;
        if !self.shared.loaded(cx) || cx.ui.front.fills || cx.ui.front.away || !sized {
            tune.again();
            return;
        }
        let Some(gpu) = cx.frame.perf.last_gpu() else {
            return;
        };
        let timed = tune.frame(gpu.as_secs_f32() * 1_000.0);
        if timed == Timed::Goes {
            return;
        }
        let mut settings = cx.player_settings().clone();
        let dense = rows::dense(cx);
        // A scale that a flag set for the run isn't the settings' to lower.
        let scales = cx.render_scale() == settings.render_scale_on(dense);
        let (lower, scale) = match timed {
            Timed::TooMuch(ms) => match rows::lower(&mut settings) {
                Some(preset) => (Some(preset), None),
                None if scales => (None, rows::lower_scale(&mut settings, dense, ms)),
                None => (None, None),
            },
            _ => (None, None),
        };
        tune.timing = Some((settings.graphics(), settings.render_scale));
        if let Some(picked) = lower {
            settings.picked_preset = Some(picked.to_owned());
        }
        info!(
            code = codes::FRONT_END_TUNED.as_str(),
            ?timed,
            lower,
            scale,
            "Timed the graphics of a first run"
        );
        match lower.is_some() || scale.is_some() {
            true => cx.try_settings(settings),
            false => self.tune = None,
        }
    }

    /// Fades a menu out once it's been left alone for [`ALONE`] seconds.
    fn rest(&mut self, cx: &mut Context, dt: f32) {
        let menus = matches!(self.stage, Stage::Title | Stage::Menu);
        let rests = self.top(cx).is_some_and(|(held, _)| held.screen.rests());
        if !menus || !rests {
            self.alone = 0.0;
            return;
        }
        self.alone += dt;
        if self.alone >= ALONE && !self.resting {
            (self.resting, self.pointer) = (true, pointer(cx));
            self.show_top(cx, false);
        }
    }

    /// Sees to what's around the pages.
    fn surround(&mut self, cx: &mut Context, dt: f32) {
        cx.ui.front.takes_input = self.takes_input();
        let points = cx.player.devices.pointing()
            && !self.resting
            && self.shared.flow.curtain() < 1.0
            && !matches!(self.stage, Stage::Boot | Stage::Leaving);
        cx.ui.front.hides_pointer = self.takes_input() && !points;
        // Behind a question, all is as the page that asks has it.
        let mut pages = self.stack.iter().rev();
        let top = pages.find(|&&page| page != Page::Ask);
        let top = top.map(|&page| &*self.pages[page as usize].screen);
        let blurred = top.map_or(0.0, Screen::blur);
        let muffled = self.stage == Stage::Pause && !top.is_some_and(Screen::clear);
        cx.set_peak_picture(top.is_some_and(Screen::shows_peak));
        self.blur.step(blurred, BLURRING, dt);
        let asks = (self.blur.eased(), muffled, self.shared.flow.holds());
        let asked = std::mem::replace(&mut self.asked, asks);
        // Each only as it changes, because a game may blur, muffle and hold its world itself.
        if asks.0 != asked.0 {
            cx.set_view_blur(asks.0);
        }
        if asks.1 != asked.1 {
            cx.set_muffled(f32::from(u8::from(muffled)), MUFFLING);
        }
        if asks.2 != asked.2 {
            cx.hold_world(asks.2);
        }
        if self.music.is_some() {
            let menus = matches!(self.stage, Stage::Title | Stage::Menu);
            cx.set_interlude(self.music.filter(|_| menus), MUSIC);
        }
    }

    fn draw(&mut self, cx: &mut Context, dt: f32) {
        darken(cx, self.shared.flow.veil());
        self.over_play.draw(cx, &self.shared, dt);
        // What arrives is over what leaves, whose shade goes slowly. The mark is on the dark that's
        // over everything else.
        let top = self.stack.last().filter(|&&page| page != Page::Boot);
        let leaves = |page: &&Page| **page != Page::Boot && top != Some(page);
        for &page in Page::ALL.iter().filter(leaves).chain(top) {
            self.pages[page as usize].ui.draw(cx);
        }
        darken(cx, self.shared.flow.curtain());
        self.pages[Page::Boot as usize].ui.draw(cx);
        self.over_play.draw_above(cx, &self.shared, dt);
    }
}

/// Darkens all that's drawn so far, from 0 for not at all to 1 for black, as evenly as it's seen.
///
/// Alphas blend in linear light, where half as much light looks three quarters as bright. So the
/// light left is squared, or the dark would come all at the end.
fn darken(cx: &mut Context, dark: f32) {
    if dark <= 0.0 {
        return;
    }
    let dark = 1.0 - (1.0 - dark) * (1.0 - dark);
    let size = cx.view().map_or([1, 1], |view| view.size);
    let wide = size[0] as f32 / size[1].max(1) as f32 * CANVAS_HEIGHT;
    let panel = Panel {
        // Past the edges, so no rounding leaves a line of light.
        size: Vec2::new(wide, CANVAS_HEIGHT) + 4.0,
        colors: [Vec4::new(0.0, 0.0, 0.0, dark); 4],
        ..Panel::default()
    };
    cx.canvas([Align::Center; 2])
        .draw_panel(Mat4::IDENTITY, &panel);
}

/// Where the pointer is, in the window's pixels.
fn pointer(cx: &Context) -> Option<Vec2> {
    (cx.raw_input().cursor()).map(|[x, y]| Vec2::new(x as f32, y as f32))
}

/// Whether `event` is something the player did with a device.
fn is_input(event: &Event<'_>) -> bool {
    matches!(
        event,
        Event::Key { .. }
            | Event::Text(_)
            | Event::Paste(_)
            | Event::CursorMoved { .. }
            | Event::MouseMotion { .. }
            | Event::MouseButton { .. }
            | Event::Scroll(_)
            | Event::PadButton { .. }
            | Event::PadStick { .. }
            | Event::PadTrigger { .. }
            | Event::UiRepeat { .. }
    )
}

/// Whether `event` is a fresh press of any key or button, as PRESS ANY BUTTON means it.
///
/// Keys held with others are left out, so switching to another window or taking a picture of this
/// one answers nothing.
pub(super) fn is_press(event: &Event<'_>) -> bool {
    use Key::{
        AltLeft, AltRight, ControlLeft, ControlRight, Fn, PrintScreen, ShiftLeft, ShiftRight,
        SuperLeft, SuperRight,
    };
    match event {
        Event::Key {
            key,
            pressed: true,
            repeat: false,
        } => !matches!(
            key,
            AltLeft
                | AltRight
                | ControlLeft
                | ControlRight
                | Fn
                | PrintScreen
                | ShiftLeft
                | ShiftRight
                | SuperLeft
                | SuperRight
        ),
        Event::MouseButton { pressed: true, .. } | Event::PadButton { pressed: true, .. } => true,
        _ => false,
    }
}

/// Whether `event` is a press of a pad's Start, which closes a pause from any of its pages.
fn is_start(event: &Event<'_>) -> bool {
    matches!(
        event,
        Event::PadButton {
            button: PadButton::Start,
            pressed: true,
            ..
        }
    )
}

#[cfg(test)]
mod mark_tests {
    use super::*;
    use crate::front_end::testing::{Bench, with_levels};

    /// Full `gg:mark` is released after Boot finishes leaving while `gg:mark_small` stays loaded
    /// for calibration UIs, unless another UI explicitly references `gg:mark`.
    #[test]
    fn boot_releases_full_mark_and_keeps_small_calibration_mark() {
        let mut bench = Bench::new("front-mark-release", with_levels());
        assert_eq!(bench.stage(), Stage::Boot);
        let full_size = bench
            .cx
            .own_image_size("mark")
            .expect("full mark loaded during boot");
        assert!(full_size.x > 512.0, "full mark stays high-res: {full_size}");
        let small_size = bench
            .cx
            .own_image_size("mark_small")
            .expect("small calibration mark loaded");
        assert!(
            small_size.x <= 512.0 && small_size.y > 0.0,
            "mark_small is downsampled to <= 512px wide: {small_size}"
        );

        // Skip Boot and let its leave transition complete.
        bench.press(Key::Space);
        assert_eq!(bench.stage(), Stage::Title);
        bench.seconds(1.0);
        assert!(
            bench.cx.own_image_size("mark").is_none(),
            "full mark should be released once Boot is no longer showing"
        );
        assert_eq!(
            bench.cx.own_image_size("mark_small"),
            Some(small_size),
            "mark_small must stay loaded for calibration panels"
        );

        // If another UI references `gg:mark`, it must NOT be released after Boot.
        let mut kept = Bench::new("front-mark-kept", with_levels());
        kept.cx
            .add_ui_embedded(
                "custom-mark",
                "ui/custom_mark.ui",
                r#"stack { image { source: "gg:mark"; mask: true } }"#,
            )
            .expect("custom UI referencing gg:mark loads");
        kept.press(Key::Space);
        kept.seconds(1.0);
        assert!(
            kept.cx.own_image_size("mark").is_some(),
            "full mark must stay loaded when another UI references gg:mark"
        );
    }
}
