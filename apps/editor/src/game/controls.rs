//! The title bar's run controls and what the title bar says.
//!
//! The controls are Play, Simulate, Stop and Step, then Render.

use gg_api::{InputEvent, ViewMode};
use gg_engine::inspector::Play;
use serde_json::Value;

use crate::overlay::{self, Mode};
use crate::shortcuts::Does;

use super::{Game, Grab, RunState};

impl Game {
    /// How the game runs.
    ///
    /// - Edit: stopped, or as good as stopped once the editor's Stop is asked.
    /// - Play: playing through the game's camera.
    /// - Simulate: playing through the editor's camera.
    pub(super) fn mode(&self) -> Mode {
        if self.stopped || self.stopping {
            Mode::Edit
        } else if self.view.toolbar.world_camera() {
            Mode::Play
        } else {
            Mode::Simulate
        }
    }

    /// Whether the view's input goes to the game: only in Play.
    pub(super) fn through(&self) -> bool {
        self.mode() == Mode::Play
    }

    /// Does what a click of the title bar's controls asks while a game serves.
    ///
    /// The click runs or steps the game, as [`run`](Self::run) and [`step`](Self::step) say, or
    /// pauses or resumes it. Render sets what the view shows, and that goes to the game with the
    /// viewport. Returns whether the view gets the keys. It gets them for Play, and for Resume in
    /// Play. Those also grab again what Shift+F1 let go of. Play-only edits switch how the
    /// Inspector's and the handles' edits go while the game plays ([`Play`]).
    ///
    /// [`Play`]: gg_engine::inspector::Play
    pub(super) fn click(&mut self, clicked: overlay::Clicked) -> bool {
        let resumes_play = clicked == overlay::Clicked::Resume && self.mode() == Mode::Play;
        let plays = clicked == overlay::Clicked::To(Mode::Play) || resumes_play;
        if plays {
            self.grab = Grab::Asks;
        }
        match clicked {
            overlay::Clicked::To(to) => self.run(to),
            overlay::Clicked::Pause => self.ask("pause"),
            overlay::Clicked::Resume => self.ask("resume"),
            overlay::Clicked::Step => self.step(),
            overlay::Clicked::Render(traced) => {
                self.view.toolbar.view_mode = traced.then_some(ViewMode::PathTraced);
            }
            overlay::Clicked::PlayOnly(on) => self.play_only = on,
        }
        plays
    }

    /// The click of the title bar's controls that the run's shortcut `does` stands for.
    ///
    /// Ctrl+P (Cmd+P) is Play: it plays a stopped game, and pauses or resumes a playing one.
    /// Shift+F5 is Stop. `None` while no game serves, for Stop while stopped, and for any other
    /// shortcut.
    pub(super) fn run_clicked(&self, does: Does) -> Option<overlay::Clicked> {
        self.talker.as_ref()?;
        let stopped = self.mode() == Mode::Edit;
        match does {
            Does::PlayPause if stopped => Some(overlay::Clicked::To(Mode::Play)),
            Does::PlayPause if self.paused => Some(overlay::Clicked::Resume),
            Does::PlayPause => Some(overlay::Clicked::Pause),
            Does::Stop => (!stopped).then_some(overlay::Clicked::To(Mode::Edit)),
            _ => None,
        }
    }

    /// How the Inspector's and the handles' edits go, as the link says it
    /// ([`InspectorLink::playing`](gg_engine::inspector::InspectorLink::playing)).
    ///
    /// Stopped, they change the world as edited. While the game plays, they change only the copy
    /// with Play-only edits on, else both.
    pub(super) fn play_edits(&self) -> Play {
        match self.mode() {
            Mode::Edit => Play::Stopped,
            Mode::Play | Mode::Simulate if self.play_only => Play::CopyOnly,
            Mode::Play | Mode::Simulate => Play::Kept,
        }
    }

    /// Asks the game `method`, without params, while one serves.
    fn ask(&self, method: &str) {
        if let Some(talker) = &self.talker {
            talker.ask(method, Value::Null);
        }
    }

    /// Does what a click of `to` asks while a game serves, whatever the editor last knew.
    ///
    /// Play and Simulate ask the game to play ([`play`](Self::play)). They resume a paused stopped
    /// game first. Stop asks the game to stop. The view's input then stops going to the game at
    /// once, until the game answers. The unsent input is dropped, except its letting go.
    pub(super) fn run(&mut self, to: Mode) {
        if self.talker.is_none() {
            return;
        }
        match to {
            Mode::Play | Mode::Simulate => {
                if self.mode() == Mode::Edit && self.paused {
                    self.ask("resume");
                }
                self.play(to);
            }
            Mode::Edit => {
                self.ask("stop");
                self.stopping = true;
                self.drop_unsent();
            }
        }
    }

    /// Asks the game to play.
    ///
    /// The ask changes nothing while the game plays, so a switch between Play and Simulate carries
    /// on. Turns the view to the game's camera for Play, and to the editor's for Simulate.
    fn play(&mut self, to: Mode) {
        self.ask("play");
        self.playing += 1;
        self.view.toolbar.set_world_camera(to == Mode::Play);
    }

    /// Asks the game for a step, a tick. The step pauses the game.
    ///
    /// A stopped game is paused, then played through the view's camera. So no frame plays it in
    /// real time before the step.
    fn step(&mut self) {
        if self.talker.is_none() {
            return;
        }
        if self.mode() == Mode::Edit {
            self.ask("pause");
            let world_camera = self.view.toolbar.world_camera();
            self.play(if world_camera {
                Mode::Play
            } else {
                Mode::Simulate
            });
        }
        self.ask("step");
    }

    /// Drops the unsent input for the game, except its letting go of what's held.
    ///
    /// Otherwise what's held would stay held through a Stop, because the game's input isn't the
    /// world's.
    pub(super) fn drop_unsent(&mut self) {
        self.input
            .retain(|event| *event == InputEvent::Focused(false));
    }

    /// What the title bar says.
    ///
    /// While a game serves, it says how the game runs, as [`mode`](Self::mode) says, and whether
    /// it's paused. Otherwise it says how the run goes, or that the run waits for the run before it
    /// to end, as [`start`](Self::start) says.
    pub(super) fn label(&self) -> String {
        if self.dir.is_none() {
            return "No project open".to_owned();
        }
        if self.waiting {
            return "Waiting for the last run to end…".to_owned();
        }
        let running = match self.mode() {
            Mode::Edit => "Stopped",
            Mode::Play => "Playing",
            Mode::Simulate => "Simulating",
        };
        match &self.run_state {
            // The game's status waits too, so what the status last said may be from before.
            RunState::Running if self.debugger.stopped() => {
                "Waiting at a script's stop: see the Debugger".to_owned()
            }
            RunState::Running if self.paused => format!("{running}, paused"),
            RunState::Running => running.to_owned(),
            RunState::Building(None) => "Building…".to_owned(),
            RunState::Building(Some(at)) => format!("Building… {at}"),
            RunState::Starting => "Starting…".to_owned(),
            RunState::Rebuilding(None) => "Rebuilding…".to_owned(),
            RunState::Rebuilding(Some(at)) => format!("Rebuilding… {at}"),
            RunState::Restarting => "Restarting…".to_owned(),
            RunState::Waiting => "Waiting for a rebuild".to_owned(),
            RunState::Ended(why) => format!("Ended: {why}"),
        }
    }
}
