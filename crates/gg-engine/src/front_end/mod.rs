//! The front end: what a game shows from launch to exit around its play.
//!
//! The engine's mark, the game's title over a live scene, its menus, its settings and its pause,
//! the same in every game and configured by each ([`FrontEnd`]). A game adds one with
//! [`App::front_end`](crate::App::front_end) and handles [`Event::OpenScene`], the one thing the
//! front end asks of it.
//!
//! - It's the run's own, like any UI. No world, hash, recording, snapshot or session knows of it.
//! - It holds the world while the game is paused ([`Context::hold_world`]). In a session, whose
//!   other players play on, the menus show over the running world instead.
//! - It sleeps in a run no player opened: a tool's, a test's or a headless one ([`Opens`]). Asleep,
//!   it changes nothing, and the run goes as it would without it.
//!
//! [`flow`] holds its stages and the changes of scene between them, [`rows`] the settings, and
//! [`motion`] what moves.

mod flow;
mod links;
#[allow(dead_code, reason = "the screens use it")]
mod motion;
#[allow(dead_code, reason = "the screens use it")]
mod rows;

use crate::args::{Args, Net};
use crate::{Event, Key, PadButton, PlayerSettings};

/// What the front end asks of a run, and the player's settings, in its [`Context`].
///
/// [`Context`]: crate::Context
#[derive(Default)]
pub(crate) struct Front {
    /// How the run opens.
    pub(crate) opens: Opens,
    /// Whether the world holds still ([`Context::hold_world`](crate::Context::hold_world)).
    pub(crate) held: bool,
    /// Whether Escape or Start was pressed and no layer took it, until the front end reads it.
    pub(crate) pause_asked: bool,
    /// The scene to ask the layers for as the next frame starts ([`Event::OpenScene`]).
    pub(crate) open: Option<String>,
    pub(crate) settings: PlayerSettings,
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
    /// How the run `args` asks for opens. `restored` is whether it starts from a snapshot.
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
    /// The actions that play it, by name, whose buttons its toast shows.
    pub controls: Vec<String>,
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
pub struct Credit {
    pub heading: String,
    pub names: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let code = "0000-0000-0000-7700";
        let serves = ["--serve", "127.0.0.1:7700", "--code", code];
        assert_eq!(opens(&serves), Opens::Asleep);
        let joins = ["--join", "127.0.0.1:7700", "--code", code];
        assert_eq!(opens(&joins), Opens::InPlay);
        let args = parse_strs(&[]).expect("arguments").expect("a run");
        assert_eq!(Opens::of(&args, true), Opens::InPlay, "from a snapshot");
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
