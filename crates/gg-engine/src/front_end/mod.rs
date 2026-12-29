//! The front end: what a game shows from launch to exit around its play.
//!
//! The engine's mark, the game's title over a live scene, its menus, its settings and its pause,
//! the same in every game and configured by each ([`FrontEnd`]). A game adds one with
//! [`App::front_end`](crate::App::front_end), and needs no other code. The scenes the player chooses
//! open by [`Event::OpenScene`].
//!
//! - It's the run's own, like any UI. No world, hash, recording, snapshot or session knows of it.
//! - It holds the world while the game is paused ([`Context::hold_world`]). In a session, whose
//!   other players play on, the menus show over the running world instead.
//! - It sleeps in a run no player opened: a tool's, a test's or a headless one ([`Opens`]). Asleep,
//!   it changes nothing, and the run goes as it would without it.
//!
//! # Its modules
//!
//! - [`flow`]: its stages, and the changes of scene between them.
//! - [`screen`]: the shell that its pages stand in, and what a page is.
//! - A page each: the launcher ([`settings::launcher`]), [`boot`], [`first`], [`calibrate`],
//!   [`menu`], [`levels`], [`settings`] and the [`bindings`] it opens, [`credits`], [`pause`] and
//!   [`ask`]. Their UI files are in `assets/front_end`.
//! - [`held_input`]: what the player still holds as the menus give the input back.
//! - [`progress`]: how far the player has come, kept for the runs after.
//! - [`tune`]: the graphics a first run picks by timing them.
//! - [`over_play`]: what shows over the game as it plays, and over the pages.
//! - [`rows`]: the settings.
//!
//! A game's file at a page's path, such as `ui/front_end/menu.ui` under its asset root, replaces
//! the engine's. Its theme restyles them all ([`Context::set_ui_theme`]).

mod ask;
mod bindings;
mod boot;
mod calibrate;
mod credits;
mod first;
mod flow;
mod held_input;
mod levels;
mod menu;
mod motion;
mod over_play;
mod pause;
mod progress;
mod rows;
mod screen;
mod settings;
#[cfg(test)]
mod testing;
mod tune;

use std::cell::RefCell;
use std::ops::ControlFlow;
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::args::{Args, Net};
use crate::asks::Goes;
use crate::assets;
use crate::{Context, Event, Key, PadButton, PlayerSettings};

use progress::Progress;
pub(crate) use rows::dense;
use screen::Shell;

/// What the front end asks of a run, and the player's settings, in its [`Context`].
///
/// [`Context`]: crate::Context
#[derive(Default)]
pub(crate) struct Front {
    /// What the game gave its front end, asleep or not. `None` in a game without one.
    pub(crate) game: Option<Rc<FrontEnd>>,
    /// How the run opens.
    pub(crate) opens: Opens,
    /// Whether the world holds still ([`Context::hold_world`](crate::Context::hold_world)).
    pub(crate) held: bool,
    /// The pages, from the first frame of a run that opens them.
    shell: Option<Box<Shell>>,
    /// Whether the player's input is the menus', so the game polls none
    /// ([`Context::input`](crate::Context::input)) and has no grab on the cursor.
    pub(crate) takes_input: bool,
    /// Whether the menus hide the pointer, because the player uses keys or a pad.
    pub(crate) hides_pointer: bool,
    /// Whether leaving the level loses something ([`Context::set_unsaved`]).
    pub(crate) unsaved: bool,
    /// Whether the run picks its graphics by timing them: a first run whose player chose none.
    pub(crate) tunes: bool,
    /// The scene to ask the layers for as the next frame starts ([`Event::OpenScene`]).
    pub(crate) open: Option<String>,
    /// Where a tick asked to take the player ([`Asks::goes`](crate::asks::Asks::goes)).
    pub(crate) goes: Option<(u64, Goes)>,
    /// The scenes changed and refused as [`go_at_once`] last asked for one, and when that was.
    asked: Option<((u64, u64), Instant)>,
    /// Whether the window's mode or display is being tried, so the run doesn't keep it if it ends.
    pub(crate) tries_window: bool,
    /// Whether the window is still to fill its monitor as it opened to, so its size will change.
    pub(crate) fills: bool,
    pub(crate) settings: PlayerSettings,
    /// The render scale that the settings last set the run to, on the display the window was on
    /// then ([`Context::follow_display`](crate::Context::follow_display)). `None` until they're
    /// applied.
    pub(crate) scale: Option<f32>,
    /// Whether the run renders at that scale because the settings set it last, not a flag or the game.
    pub(crate) scales: bool,
    /// Whether a first run's graphics are being timed, at the render scale as it's set.
    pub(crate) tuning: bool,
    /// How many seconds until the settings are kept, if they changed since.
    pub(crate) unkept: Option<f32>,
    progress: Progress,
    /// What couldn't be read of what earlier runs kept, as the player knows it, and whether its
    /// backup could. The main menu tells them.
    pub(crate) unread: RefCell<Vec<(String, bool)>>,
    /// Whether another window has the focus.
    pub(crate) away: bool,
    /// Whether the menus show the picture that the peak is set by
    /// ([`Context::set_peak_picture`](crate::Context::set_peak_picture)).
    pub(crate) peak_picture: bool,
    pub(crate) gpus: Gpus,
    /// How the game starts again, to render on the GPU the player chose. `None` where the run's
    /// arguments aren't its executable's.
    pub(crate) again: Option<crate::hang::Again>,
    /// In the game's launcher's run, the game's window as the player chooses it. `None` in any
    /// other run.
    pub(crate) launch: Option<Launch>,
    /// The window of a test's run, which has none.
    #[cfg(test)]
    window: Option<rows::Screens>,
    /// How often the launcher asked a test's window to move with the pointer.
    #[cfg(test)]
    drags: u32,
}

/// The GPUs the run could render on, as its renderer found them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Gpus {
    /// The names of those a player may choose (`Renderer::gpus`), the engine's pick first. None
    /// headless.
    pub(crate) names: Vec<String>,
    /// The name of the one in use.
    pub(crate) in_use: String,
    /// Whether `--gpu` named it, which the player's choice waits for.
    pub(crate) named: bool,
}

impl Gpus {
    /// Whether the GPU of `settings` isn't the one in use, so it takes the game's start.
    pub(crate) fn restarts(&self, settings: &PlayerSettings) -> bool {
        let there = |name: &&str| self.names.iter().any(|offered| offered == name);
        let chosen = settings.gpu.as_deref().filter(there);
        let wanted = chosen.or(self.names.first().map(String::as_str));
        !self.named && wanted.is_some_and(|wanted| wanted != self.in_use)
    }
}

/// The game's window as its launcher's player chooses it ([`Front::launch`]), and whether they
/// chose Play. The game's run opens it as the launcher keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Launch {
    /// Whether it fills `monitor`, else it's windowed.
    pub(crate) fullscreen: bool,
    /// The monitor it fills, among the launcher's window's ([`crate::Window::monitors`]).
    pub(crate) monitor: usize,
    /// Its size windowed, in physical pixels.
    pub(crate) windowed: [u32; 2],
    pub(crate) plays: bool,
}

/// Starts the game again in a process of its own, to render on the GPU the player chose. Returns
/// whether it started, warning `engine.restart` if it couldn't.
fn start_again(cx: &Context) -> bool {
    let Some(again) = &cx.ui.front.again else {
        return false;
    };
    match again.start() {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(
                code = crate::codes::ENGINE_RESTART.as_str(),
                "Can't start the game again on the GPU the player chose: {error}; it takes it at \
                 its next start"
            );
            false
        }
    }
}

/// How a run opens its front end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Opens {
    /// It does nothing in this run, and the player's settings aren't read.
    #[default]
    Asleep,
    /// In the game, where the pause menu opens.
    InPlay,
    /// On the engine's mark, then the title.
    OnMenus,
}

impl Opens {
    /// How the run `args` asks for opens, of a game with a front end
    /// ([`App::opens`](crate::App::opens)). `restored` is whether it starts from a snapshot.
    ///
    /// - A windowed run opens on its menus, as a player's does.
    /// - One that starts in a session or from a snapshot opens in play.
    /// - A tool's run (`--supervised`, `--embedded`, `--stopped` or `--paused`), a headless run and
    ///   a server sleep. So what an agent captures and what CI runs is the game as its start scene
    ///   has it, under no player's settings.
    /// - `--menu` opens it in any run, and `--no-menu` in none.
    pub(crate) fn of(args: &Args, restored: bool) -> Self {
        let tools = args.supervised || args.embedded || args.stopped || args.paused;
        let sleeps = match args.menu {
            Some(menu) => !menu,
            None => tools || args.headless || matches!(args.net, Some(Net::Serve(_))),
        };
        if sleeps {
            Self::Asleep
        } else if restored || args.net.is_some() {
            Self::InPlay
        } else {
            Self::OnMenus
        }
    }
}

/// Gives the front end `event` before the layers have it. `Break` keeps it from them.
pub(crate) fn event(cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
    with_shell(cx, |shell, cx| shell.event(cx, event))
}

/// Gives the front end an `event` that no layer handled, such as the Escape that pauses.
pub(crate) fn left_over(cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
    with_shell(cx, |shell, cx| shell.left_over(cx, event))
}

/// Whether the display is to stay on, because someone plays the game or watches its credits. A
/// pad's input doesn't keep it on.
pub(crate) fn keeps_awake(cx: &Context) -> bool {
    (cx.ui.front.shell.as_ref()).is_some_and(|shell| shell.keeps_awake(cx))
}

/// What the menus kept of the player's input and is still held, once the input is the game's again.
pub(crate) fn given_back(cx: &mut Context) -> Vec<Event<'static>> {
    match &mut cx.ui.front.shell {
        Some(shell) => shell.given_back(),
        None => Vec::new(),
    }
}

fn with_shell(
    cx: &mut Context,
    does: impl FnOnce(&mut Shell, &mut Context) -> ControlFlow<()>,
) -> ControlFlow<()> {
    let Some(mut shell) = cx.ui.front.shell.take() else {
        return ControlFlow::Continue(());
    };
    let handled = does(&mut shell, cx);
    cx.ui.front.shell = Some(shell);
    handled
}

/// Asks the layers for the scene that a tick asked to take the player to, where there are no menus
/// to fade.
pub(crate) fn go_at_once(cx: &mut Context) {
    let Some((from, goes)) = cx.ui.front.goes.take().filter(|_| !cx.guest()) else {
        return;
    };
    let now = flow::changes(cx);
    // A level may ask at each tick until it goes, and a session's inputs take a few ticks.
    let asked = cx.ui.front.asked;
    let waits = asked.is_some_and(|(then, at)| then == now && at.elapsed() < flow::LONGEST_ASK);
    if from != now.0 || waits {
        return;
    }
    cx.ui.front.asked = Some((now, Instant::now()));
    let behind = cx
        .ui
        .front
        .game
        .as_ref()
        .and_then(|game| game.backdrop.clone());
    cx.ui.front.open = match goes {
        Goes::Level(scene) => Some(scene),
        Goes::Restart => playing(cx),
        Goes::Menu | Goes::Credits => behind.or_else(|| opened(cx)),
    };
}

/// The scene there is, by its path from the asset root.
fn playing(cx: &Context) -> Option<String> {
    (cx.world().scene().map(str::to_owned)).or_else(|| opened(cx))
}

/// The scene the run started in, by its path from the asset root.
fn opened(cx: &Context) -> Option<String> {
    let start = cx.project.start.as_deref()?;
    Some((*assets::name_of(cx.project.root.as_deref(), start)).to_owned())
}

/// Whether the run has a file or a folder, by its path from the asset root.
fn there(cx: &Context) -> impl Fn(&str) -> bool + use<> {
    let packed = cx.package_files();
    let root = cx.project.root.clone().unwrap_or_default();
    move |path| {
        let path = root.join(path);
        match packed.is_empty() {
            true => path.exists(),
            false => packed.iter().any(|file| file.starts_with(&path)),
        }
    }
}

/// Moves the front end on by a frame and draws it, after the layers.
///
/// It opens in the first. If it can't, because a game's file in place of one of its own is refused,
/// the run goes on without it.
pub(crate) fn update(cx: &mut Context, dt: Duration) {
    let game = cx.ui.front.game.clone();
    let Some(game) = game.filter(|_| cx.has_menus()) else {
        go_at_once(cx);
        return;
    };
    let _zone = gg_core::zone!("front end");
    let shell = match cx.ui.front.shell.take() {
        Some(shell) => Ok(shell),
        None => Shell::open(cx, game).map(Box::new),
    };
    match shell {
        Ok(mut shell) => {
            shell.update(cx, dt);
            cx.keep_settled(dt.as_secs_f32(), cx.exiting());
            cx.ui.front.shell = Some(shell);
        }
        Err(error) => {
            gg_core::log_error!(error, "The menus can't open: {error:#}");
            cx.ui.front.opens = Opens::Asleep;
        }
    }
}

/// Whether `event` asks to pause: a fresh press of Escape, or of a pad's Start.
pub(crate) fn pauses(event: &Event<'_>) -> bool {
    matches!(
        event,
        Event::Key {
            key: Key::Escape,
            pressed: true,
            repeat: false,
        } | Event::PadButton {
            button: PadButton::Start,
            pressed: true,
            ..
        }
    )
}

/// What a game gives the front end it adds with [`App::front_end`](crate::App::front_end).
///
/// Paths are from the asset root, and the title alone is enough:
///
/// ```no_run
/// use gg_engine::{App, FrontEnd};
///
/// let menus = FrontEnd::new("CAVES")
///     .card("A game by two friends")
///     .backdrop("scenes/entrance.ron")
///     .start("scenes/first_cave.ron")
///     .music("music/title.ogg");
/// let app = App::new("Caves").front_end(menus);
/// ```
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct FrontEnd {
    pub(crate) title: String,
    pub(crate) cards: Vec<String>,
    pub(crate) backdrop: Option<String>,
    pub(crate) start: Option<String>,
    pub(crate) continues: bool,
    pub(crate) levels: Vec<Level>,
    /// What the menus call one level, and several.
    pub(crate) called: [String; 2],
    pub(crate) music: Option<String>,
    pub(crate) settings: Vec<GameSetting>,
    pub(crate) credits: Vec<Credit>,
    pub(crate) launcher: bool,
}

impl FrontEnd {
    /// A front end whose title screen and main menu show `title`, as written.
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            cards: Vec::new(),
            backdrop: None,
            start: None,
            continues: false,
            levels: Vec::new(),
            called: ["Level", "Levels"].map(str::to_owned),
            music: None,
            settings: Vec::new(),
            credits: Vec::new(),
            launcher: false,
        }
    }

    /// Opens the game on a launcher, in a small window of its own: the game's window, V-Sync, the
    /// quality preset, the GPU, the sound and its device, and the button prompts, then Play.
    ///
    /// The launcher is a run of the game's executable that loads nothing of the game. Play starts
    /// the executable again with the same arguments and `--launched`, and the launcher waits for
    /// the game to end, with its exit code.
    ///
    /// It shows at each start until the player turns it off, which Settings turns back on. A tool's
    /// run, and one started with `--launched` or again after a hang, goes on past it.
    pub fn launcher(mut self) -> Self {
        self.launcher = true;
        self
    }

    /// Adds a card of text after the engine's mark as the run opens, such as the studio's name.
    /// Cards show one at a time, in order.
    pub fn card(mut self, text: impl Into<String>) -> Self {
        self.cards.push(text.into());
        self
    }

    /// Plays `scene` behind the title and the menus, in place of the run's start scene.
    pub fn backdrop(mut self, scene: impl Into<String>) -> Self {
        self.backdrop = Some(scene.into());
        self
    }

    /// Has Play open `scene`, in place of the run's start scene.
    ///
    /// A game that lists [`levels`](Self::levels) has Play only with this, because its menu
    /// otherwise opens on the list.
    pub fn start(mut self, scene: impl Into<String>) -> Self {
        self.start = Some(scene.into());
        self
    }

    /// Has the main menu open on Continue, which plays the scene the player last played, from its
    /// start.
    ///
    /// The engine remembers the scene for the runs after. Continue is there from the first scene
    /// played until the game [rolls its credits](crate::World::roll_credits). Play is then called
    /// New game, and asks first. What the player did in the scene is the game's to save.
    pub fn continues(mut self) -> Self {
        self.continues = true;
        self
    }

    /// Lists `levels` in the menus, in order, each playing behind the list as the player rests on
    /// it.
    pub fn levels(mut self, levels: impl IntoIterator<Item = Level>) -> Self {
        self.levels.extend(levels);
        self
    }

    /// Has the menus call a level `one` and several `many`, as `"Chapter"` and `"Chapters"`, in
    /// place of "Level" and "Levels".
    pub fn levels_called(mut self, one: impl Into<String>, many: impl Into<String>) -> Self {
        self.called = [one.into(), many.into()];
        self
    }

    /// Plays the music at `path` behind the title and the menus
    /// ([`Context::set_interlude`](crate::Context::set_interlude)).
    pub fn music(mut self, path: impl Into<String>) -> Self {
        self.music = Some(path.into());
        self
    }

    /// Adds a setting of the game's own to the settings screen.
    ///
    /// # Panics
    ///
    /// - If the front end has a setting of its name.
    /// - If it's a choice without options, or its default isn't one of them.
    /// - If it's a slider whose range is empty or not finite, or whose step isn't above 0.
    pub fn setting(mut self, setting: GameSetting) -> Self {
        let name = &setting.name;
        assert!(
            self.settings.iter().all(|other| other.name != *name),
            "a front end has one setting named {name:?}"
        );
        match &setting.kind {
            GameSettingKind::Toggle { .. } => {}
            GameSettingKind::Choice { options, default } => assert!(
                *default < options.len(),
                "the default of the setting {name:?} is one of its options"
            ),
            GameSettingKind::Slider { range, step, .. } => assert!(
                range[0] < range[1] && range.iter().all(|end| end.is_finite()) && *step > 0.0,
                "the setting {name:?} slides up a range of finite numbers by steps above 0"
            ),
        }
        self.settings.push(setting);
        self
    }

    /// The levels that have what they need.
    pub(crate) fn levels_there<'a>(&'a self, cx: &Context) -> impl Iterator<Item = &'a Level> {
        let there = there(cx);
        (self.levels.iter()).filter(move |level| level.needs.iter().all(|path| there(path)))
    }

    /// Adds names under a heading to the credits.
    pub fn credit<N: Into<String>>(
        mut self,
        heading: impl Into<String>,
        names: impl IntoIterator<Item = N>,
    ) -> Self {
        self.credits.push(Credit {
            heading: heading.into(),
            names: names.into_iter().map(Into::into).collect(),
        });
        self
    }
}

/// A scene the front end's menus offer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Level {
    /// Its path from the asset root, as `scenes/caves.ron`.
    pub scene: String,
    pub name: String,
    /// The heading it's listed under. Levels of one group follow each other.
    pub group: String,
    /// A sentence about it.
    pub about: String,
    /// What plays it: each an action by its name, and what that does here, as `("Jump", "Fire")`.
    /// An empty one is the action's own name. The menus and the level's toast show them with the
    /// player's bindings.
    pub controls: Vec<(String, String)>,
    /// Whether the menus list it by name alone, and don't open it, until it's unlocked.
    ///
    /// Reaching it unlocks it, such as by [`World::open_level`](crate::World::open_level) at the
    /// end of the level before. So does [`World::unlock_level`](crate::World::unlock_level). The
    /// engine remembers what's unlocked for the runs after.
    pub locked: bool,
    /// Whether no toast shows as it opens, for a level whose own screen says what it is.
    pub quiet: bool,
    /// Files and folders it can't do without, such as models a development build fetches. The
    /// menus leave the level out of a run without one of them.
    pub needs: Vec<String>,
}

/// A setting of the game's own, which the settings screen shows on its Game page.
///
/// A game reads it with [`Context::game_setting`](crate::Context::game_setting).
#[derive(Clone, Debug, PartialEq)]
pub struct GameSetting {
    /// What the game reads it by, and what keeps it across runs.
    pub name: String,
    pub label: String,
    /// What it does, for the panel beside the rows.
    pub help: String,
    pub kind: GameSettingKind,
}

/// What a [`GameSetting`] may be.
#[derive(Clone, Debug, PartialEq)]
pub enum GameSettingKind {
    /// Read as 0 or 1.
    Toggle { default: bool },
    /// Read as the option's index.
    Choice {
        options: Vec<String>,
        default: usize,
    },
    Slider {
        /// The least, then the most.
        range: [f32; 2],
        step: f32,
        default: f32,
    },
}

/// Names in a game's credits, under a heading.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Credit {
    pub(crate) heading: String,
    pub(crate) names: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::App;
    use crate::args::parse_strs;

    fn opens(args: &[&str]) -> Opens {
        let args = parse_strs(args).expect("arguments").expect("a run");
        Opens::of(&args, false)
    }

    /// A player's run opens on its menus. A tool's, a headless one and a server's sleep, unless
    /// `--menu` wakes them.
    #[test]
    fn a_players_run_opens_on_its_menus_and_a_tools_sleeps() {
        assert_eq!(opens(&[]), Opens::OnMenus);
        assert_eq!(opens(&["--frames", "60"]), Opens::OnMenus);
        assert_eq!(opens(&["--no-menu"]), Opens::Asleep);
        for tools in [&["--supervised"][..], &["--headless"]] {
            assert_eq!(opens(tools), Opens::Asleep, "{tools:?}");
            let woken: Vec<&str> = tools.iter().copied().chain(["--menu"]).collect();
            assert_eq!(opens(&woken), Opens::OnMenus, "{woken:?}");
        }
        let serves = ["--serve", "127.0.0.1:7700"];
        assert_eq!(opens(&serves), Opens::Asleep);
        let joins = [
            "--join",
            "127.0.0.1:7700",
            "--code",
            "0000-0000-0000-7700-0000",
        ];
        assert_eq!(opens(&joins), Opens::InPlay);
        let args = parse_strs(&[]).expect("arguments").expect("a run");
        assert_eq!(Opens::of(&args, true), Opens::InPlay, "from a snapshot");
    }

    /// A game without a front end sleeps however it's run, and so never reads a player's settings.
    /// One that restarts in place goes on in play, not from its menus.
    #[test]
    fn only_a_game_with_a_front_end_opens_one() {
        let args = parse_strs(&["--menu"]).expect("arguments").expect("a run");
        let plain = App::new("Plain");
        assert_eq!(plain.opens(&args, false), Opens::Asleep);
        let game = App::new("Game").front_end(FrontEnd::new("GAME"));
        assert_eq!(game.opens(&args, false), Opens::OnMenus);
        assert_eq!(game.opens(&args, true), Opens::InPlay);
    }

    /// A game's setting reads as its default until the player sets it, in a run that sleeps too.
    /// A name the front end doesn't have reads as none, even one an older version kept.
    #[test]
    fn a_games_setting_reads_as_its_default_until_it_is_set() {
        let gore = GameSetting {
            name: "gore".to_owned(),
            label: "Gore".to_owned(),
            help: String::new(),
            kind: GameSettingKind::Toggle { default: true },
        };
        let app = App::new("Game").front_end(FrontEnd::new("GAME").setting(gore));
        let mut cx = Context::of_run(None, &app, false);
        assert_eq!(cx.game_setting("gore"), Some(1.0));
        let mut settings = cx.player_settings().clone();
        settings.game.insert("gore".to_owned(), 0.0);
        settings.game.insert("gone".to_owned(), 1.0);
        cx.set_player_settings(settings);
        assert_eq!(cx.game_setting("gore"), Some(0.0));
        assert_eq!(cx.game_setting("gone"), None);
    }

    /// The menus list only the levels whose files the run has.
    #[test]
    fn a_level_without_what_it_needs_is_left_out() {
        let level = |name: &str, needs: &[&str]| Level {
            name: name.to_owned(),
            needs: needs.iter().map(|&path| path.to_owned()).collect(),
            ..Level::default()
        };
        let levels = [
            level("plain", &[]),
            level("there", &["src", "src/lib.rs"]),
            level("gone", &["src", "src/none.rs"]),
        ];
        let menus = FrontEnd::new("GAME").levels(levels);
        let app = App::new("Game").root(env!("CARGO_MANIFEST_DIR"));
        let cx = Context::of_run(None, &app, false);
        let listed: Vec<&str> = (menus.levels_there(&cx))
            .map(|level| &*level.name)
            .collect();
        assert_eq!(listed, ["plain", "there"]);
    }

    /// Only a fresh press of Escape or Start pauses.
    #[test]
    fn a_fresh_press_of_escape_or_start_pauses() {
        assert!(pauses(&Event::key(Key::Escape, true, false)));
        assert!(!pauses(&Event::key(Key::Escape, true, true)));
        assert!(!pauses(&Event::key(Key::Escape, false, false)));
        assert!(!pauses(&Event::key(Key::Enter, true, false)));
        assert!(pauses(&Event::PadButton {
            pad: crate::Pad(0),
            button: PadButton::Start,
            pressed: true,
        }));
    }
}
