//! The open scene: the File menu's requests of the game, the prompt to save first, and a close.

use std::ffi::OsStr;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use gg_api::{Failure, Scene, SceneAction};
use gg_engine::Context;
use gg_engine::dialog::{FileDialog, Picks};
use tracing::warn;

use crate::codes;
use crate::file::{Choice, Item, Message};
use crate::viewport::Part;

use super::{Game, Level};
#[cfg(doc)]
use gg_engine::inspector::InspectorLink;
#[cfg(doc)]
use gg_engine::{Event, Layer};

/// A File menu `scene` request, and whether it's sent.
///
/// It's sent once the Inspector has nothing waiting for the game, as [`InspectorLink::idle`] says,
/// so the game has its edits first.
pub(super) struct Request {
    pub(super) scene: Scene,
    pub(super) sent: bool,
}

/// What asks whether to save unsaved edits first.
///
/// It's New, Open or a close of the editor. The game refuses New and Open while it has unsaved
/// edits, unless they're to be discarded.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Action {
    New,
    /// Opens the scene at this path, as the dialog picked it.
    ///
    /// A prompt keeps the path so the dialog doesn't show again.
    Open(PathBuf),
    Close,
}

impl Action {
    /// The `scene` request that does the action, discarding the unsaved edits if `discard`. A close
    /// has none.
    fn scene(&self, discard: bool) -> Option<Scene> {
        let (action, path) = match self {
            Self::New => (SceneAction::New, None),
            Self::Open(path) => (SceneAction::Open, Some(path.clone())),
            Self::Close => return None,
        };
        Some(Scene {
            action,
            path,
            discard,
            replace: false,
        })
    }
}

/// How far a close of the editor, by Quit or the window's close button, has got, as
/// [`Game::close`] says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Closing {
    /// None asked for, or the last cancelled.
    No,
    /// Vetoed until the answer to a status asked after the close says whether the scene has
    /// unsaved edits. `true` once that status is asked.
    Checking(bool),
    /// Vetoed until the prompt is answered or the save its Save chose is done.
    Prompting,
    /// The user chose Don't Save.
    Discard,
    /// Granted, keeping unsaved edits for recovery on the next launch.
    Kept,
}

impl Closing {
    /// Whether the close or project switch goes ahead.
    pub(super) fn closes(self) -> bool {
        matches!(self, Self::Discard | Self::Kept)
    }

    /// Whether ending `gg run` discards unsaved edits.
    pub(super) fn discards(self) -> bool {
        self == Self::Discard
    }
}

impl Game {
    /// What the title bar says of the open scene once a game has served.
    ///
    /// A `*` marks unsaved edits, another scene's too. A failed reload leaves the previous scene
    /// active.
    pub(super) fn scene_label(&self) -> Option<String> {
        let name = self.scene_name().unwrap_or("Untitled");
        let clean = !self.unsaved && self.also_unsaved.is_empty();
        let mark = if clean { "" } else { "*" };
        let reload = if self.reload_error.is_some() {
            " (reload failed)"
        } else {
            ""
        };
        self.served.then(|| format!("{name}{mark}{reload}"))
    }

    /// The name of the open scene's file, such as `arena.ron`; `None` while it's untitled.
    fn scene_name(&self) -> Option<&str> {
        let scene = self.scene.as_deref()?;
        scene.rsplit('/').next()
    }

    /// Whether the File menu's scene items, their shortcuts and the Scenes panel do anything.
    ///
    /// They do while a game serves (which needs a project), the hub doesn't show, and no prompt,
    /// request of theirs or close waits.
    pub(super) fn files(&self) -> bool {
        let waits = self.prompt.is_some() || self.request.is_some() || self.due.is_some();
        self.talker.is_some() && !waits && self.closing == Closing::No && !self.hub_shows()
    }

    /// Does what the File menu's `item` does, from [`Layer::dev_ui`].
    ///
    /// The menu, a shortcut or a refusal chooses `item`.
    ///
    /// - Open and Save As show the OS's dialog, which blocks the frame until it closes. They then
    ///   do what [`open`](Self::open) and [`save_as`](Self::save_as) do with the picked file.
    /// - New prompts or asks the game, as [`act`](Self::act) says.
    /// - Save has the game save the open scene to its file. Without a file, Save does what Save As
    ///   does.
    ///
    /// A cancelled Save As cancels what was to follow it.
    pub(super) fn choose(&mut self, cx: &mut Context, item: Item) {
        match item {
            Item::New => self.act(Action::New),
            Item::Open => {
                if let Some(path) = self.pick(cx, false) {
                    self.open(path);
                }
            }
            Item::Save if self.scene.is_some() => self.save(),
            Item::Save | Item::SaveAs => match self.pick(cx, true) {
                Some(path) => self.save_as(path),
                None => self.cancel_then(),
            },
        }
    }

    /// Shows the dialog that picks a scene to open, or, if `save`, a file to save the open scene
    /// as.
    ///
    /// Returns the picked file's absolute path, the form the game takes. The dialog shows scenes,
    /// in the open scene's folder or, if the scene has no file, the project's first scene folder.
    /// It suggests the file's name to save as.
    fn pick(&self, cx: &mut Context, save: bool) -> Option<PathBuf> {
        let folders = self.folders.as_ref()?;
        let file = (self.scene.as_deref()).map(|scene| under(&folders.root, scene));
        let directory = file.as_deref().and_then(Path::parent);
        let file_name = file.as_deref().filter(|_| save).and_then(Path::file_name);
        cx.pick_file(&FileDialog {
            title: if save {
                "Save the scene as"
            } else {
                "Open a scene"
            },
            picks: if save { Picks::Save } else { Picks::Open },
            filter: Some(("Scenes", &["ron"])),
            directory: directory.or(folders.scenes.first().map(PathBuf::as_path)),
            file_name: file_name.and_then(OsStr::to_str),
        })
    }

    /// Has the game open the scene at `path` in place of the open one, as [`act`](Self::act) says.
    pub(super) fn open(&mut self, path: PathBuf) {
        self.act(Action::Open(path));
    }

    /// Has the game save the open scene to `picked`, the file Save As's dialog picked.
    ///
    /// The dialog asked before it gave a file already there, so the save replaces it. `.ron` is
    /// added unless `picked` ends in it, in any letter case, because the XDG portal's dialog may
    /// leave it off. The dialog didn't ask about replacing a file at the name with
    /// `.ron` added, so such a file isn't replaced. The editor then says so
    /// (`editor.scene_exists`), and what was to follow the save is cancelled.
    pub(super) fn save_as(&mut self, mut picked: PathBuf) {
        let extension = picked.extension();
        let asked = extension.is_some_and(|extension| extension.eq_ignore_ascii_case("ron"));
        if !asked {
            picked.as_mut_os_string().push(".ron");
            if picked.exists() {
                let code = codes::EDITOR_SCENE_EXISTS.as_str();
                let shown = picked.display();
                let message =
                    format!("{shown} is there already: pick it in the dialog to replace it");
                warn!(code, path = %shown, "{message}");
                self.log(Level::Warn, format!("[{code}] {message}"));
                let name = picked.file_name().map(OsStr::to_string_lossy);
                self.message = Some(Message {
                    title: format!("Can't save {}", name.unwrap_or_default()),
                    text: format!("[{code}] {message}"),
                });
                self.cancel_then();
                return;
            }
        }
        self.request(Scene {
            action: SceneAction::Save,
            path: Some(picked),
            discard: false,
            replace: asked,
        });
    }

    /// Has the game save every scene with unsaved edits, the open scene to its file.
    ///
    /// If the last status said the scene has no file, the next UI chooses Save As instead, unless
    /// only other scenes have edits.
    fn save(&mut self) {
        if self.scene.is_none() && (self.unsaved || self.also_unsaved.is_empty()) {
            self.due = Some(Item::SaveAs);
            return;
        }
        self.request(Scene {
            action: SceneAction::Save,
            path: None,
            discard: false,
            replace: false,
        });
    }

    /// Does `action`, a New or Open.
    ///
    /// It prompts first if the last status said the scene has unsaved edits. Otherwise it asks the
    /// game, which refuses if the scene has unsaved edits by then.
    pub(super) fn act(&mut self, action: Action) {
        if self.unsaved {
            self.prompt = Some(action);
        } else if let Some(scene) = action.scene(false) {
            self.request(scene);
        }
    }

    /// Has the File menu's request, `scene`, sent to the game, as [`Request`] says.
    fn request(&mut self, scene: Scene) {
        self.request = Some(Request { scene, sent: false });
    }

    /// Acts on `choice`, the answer to the prompt, for the action the prompt asks about.
    ///
    /// - Save saves the open scene, or saves it as. Once the game has saved, Save does the action:
    ///   a New or Open again, or a close going ahead. Save does nothing while no game serves or a
    ///   script is stopped at a breakpoint.
    /// - Don't Save does the action and discards the unsaved edits.
    /// - Cancel does nothing. A close, or a switch to another project, goes back to none.
    pub(super) fn answer(&mut self, choice: Choice) {
        let Some(action) = self.prompt.take() else {
            return;
        };
        match choice {
            Choice::Save if !self.prompt_saves() => self.prompt = Some(action),
            Choice::Save => {
                self.then = Some(action);
                self.save();
            }
            Choice::Keep if action == Action::Close && self.talker.is_none() => {
                self.closing = Closing::Kept;
            }
            Choice::Keep => self.prompt = Some(action),
            Choice::DontSave => match action.scene(true) {
                Some(scene) => self.request(scene),
                None => self.closing = Closing::Discard,
            },
            Choice::Cancel if action == Action::Close => self.cancel_close(),
            Choice::Cancel => {}
        }
    }

    /// Cancels what was to follow a save that won't be made. A close goes back to none.
    fn cancel_then(&mut self) {
        if self.then.take() == Some(Action::Close) {
            self.cancel_close();
        }
    }

    /// Has a close under way, or a switch to another project, go back to none.
    fn cancel_close(&mut self) {
        self.closing = Closing::No;
        self.switching = None;
    }

    /// Goes on from the File menu's request `scene`, which the game did.
    ///
    /// - After a New or Open, the view goes through the game's camera, like when the editor
    ///   starts. It stays there until the editor's camera adopts where the game's camera sees
    ///   from. That way the view frames the scene the game has now, not the last. The grid goes
    ///   too, like the user's turn would. None of this happens while a Play or Simulate clicked
    ///   since waits for its answer, because that answer turned the view itself.
    /// - After a save, it goes on to what was to follow the save.
    pub(super) fn scene_done(&mut self, scene: &Scene) {
        if scene.action != SceneAction::Save {
            let toolbar = &mut self.view.toolbar;
            if !toolbar.world_camera() && self.playing == 0 {
                toolbar.adopt_world_camera();
                // `changes`, which runs before the answers are taken, doesn't see this turn.
                self.viewport_sync.change(Part::Viewpoint);
                self.viewport_sync.follow(Part::Grid);
            }
            return;
        }
        match self.then.take() {
            Some(Action::Close) => self.closing = Closing::Kept,
            Some(action) => self.act(action),
            None => {}
        }
    }

    /// Goes on from the File menu's request `scene`, which the game refused with `failure`.
    ///
    /// - A New or Open refused for unsaved edits that the last status didn't know of prompts. It
    ///   doesn't prompt while a close goes on.
    /// - A Save refused for an untitled scene has the next UI choose Save As. While a close goes
    ///   on, only the logged refusal remains, unless the Save is the close prompt's own.
    /// - Any other refusal cancels what was to follow and shows in a message.
    pub(super) fn scene_refused(&mut self, scene: Scene, failure: Failure) {
        let action = match (scene.action, scene.path) {
            (SceneAction::New, _) => Action::New,
            (SceneAction::Open, Some(path)) => Action::Open(path),
            (SceneAction::Save, path) => {
                if failure.code == gg_engine::codes::SCENE_UNTITLED && path.is_none() {
                    // A close clears what was to follow, so a Save followed by a close is the
                    // close prompt's Save.
                    if self.closing == Closing::No || self.then == Some(Action::Close) {
                        self.due = Some(Item::SaveAs);
                    }
                    return;
                }
                let name = path.as_deref().and_then(Path::file_name);
                let name = name.and_then(OsStr::to_str).or(self.scene_name());
                self.refused(
                    format!("Can't save {}", name.unwrap_or("the scene")),
                    failure,
                );
                return;
            }
            (SceneAction::Open, None) => unreachable!("the File menu opens a file"),
        };
        if failure.code == gg_api::codes::SCENE_UNSAVED {
            if self.closing == Closing::No {
                self.prompt = Some(action);
            }
            return;
        }
        let title = match &action {
            Action::Open(path) => {
                let name = path.file_name().map(OsStr::to_string_lossy);
                format!("Can't open {}", name.unwrap_or_default())
            }
            _ => "Can't make a new scene".to_owned(),
        };
        self.refused(title, failure);
    }

    /// Shows `failure`, a refusal of the File menu's request, in a message titled `title`,
    /// cancelling what was to follow it.
    fn refused(&mut self, title: String, failure: Failure) {
        let Failure { code, message, .. } = failure;
        self.message = Some(Message {
            title,
            text: format!("[{code}] {message}"),
        });
        self.cancel_then();
    }

    /// The prompt's title and text for `action`: whether to save the unsaved edits it loses first.
    ///
    /// New and Open lose the open scene's, and a close every scene's.
    pub(super) fn asks(&self, action: &Action) -> (String, String) {
        let also = self
            .also_unsaved
            .iter()
            .filter(|_| *action == Action::Close);
        let also: Vec<&str> = also.filter_map(|scene| scene.rsplit('/').next()).collect();
        let open = self.unsaved || also.is_empty();
        let title = match self.scene_name() {
            None if open => "Save the untitled scene?".to_owned(),
            name => {
                let names = name.filter(|_| open).into_iter().chain(also);
                let names = names.collect::<Vec<_>>().join(", ");
                format!("Save the edits to {names}?")
            }
        };
        let then = match action {
            Action::New => "a new scene".to_owned(),
            Action::Open(path) => {
                let name = path.file_name().map(OsStr::to_string_lossy);
                format!("{} opens", name.unwrap_or_default())
            }
            Action::Close => match &self.switching {
                Some(dir) => {
                    let name = dir.file_name().map(OsStr::to_string_lossy);
                    format!("the project {} opens", name.unwrap_or_default())
                }
                None => "the editor closes".to_owned(),
            },
        };
        let text = format!("Unsaved edits are lost unless they're saved before {then}.");
        (title, text)
    }

    /// Whether a close of the editor, by Quit or the window's close button, goes ahead.
    ///
    /// [`Event::CloseRequested`] asks this.
    ///
    /// - The close goes ahead at once outside a project, before any game has served, and once
    ///   it's granted.
    /// - Otherwise it's vetoed (`Break`) while the editor checks whether the open scene has unsaved
    ///   edits. The editor asks the game for a status once the Inspector has nothing waiting for
    ///   the game. The close is granted if there are none, and prompted for if there are some. A
    ///   prompt for a New or Open gives way to the close's prompt.
    /// - While no game serves after one has (`gg run` restarts it, waits for a rebuild, or the game
    ///   crashed), or while a script is stopped at a breakpoint (`debugger.stopped()`), only the
    ///   last status answers. The close is granted if that status said there are none. Otherwise
    ///   it's prompted for without Save, because the game can't save. A close being checked or
    ///   prompted for as the game goes is settled the same way.
    /// - A close while the window is minimized waits until the window is restored, because no
    ///   frames run meanwhile.
    /// - A switch to another project goes the same way, as [`switch_to`](Self::switch_to) says.
    pub(super) fn close(&mut self) -> ControlFlow<()> {
        match self.closing {
            Closing::Discard | Closing::Kept => return ControlFlow::Continue(()),
            Closing::Checking(_) | Closing::Prompting => return ControlFlow::Break(()),
            Closing::No if !self.served => return ControlFlow::Continue(()),
            Closing::No => {}
        }
        self.prompt = None;
        self.then = None;
        self.due = None;
        self.closing = Closing::Checking(false);
        if self.talker.is_none() || self.debugger.stopped() {
            self.settle_close();
        }
        if self.closing.closes() {
            ControlFlow::Continue(())
        } else {
            ControlFlow::Break(())
        }
    }

    /// Settles a close by whether any scene has unsaved edits, as the last status said:
    /// prompted for if so, granted otherwise.
    pub(super) fn settle_close(&mut self) {
        if self.unsaved || !self.also_unsaved.is_empty() {
            self.prompt = Some(Action::Close);
            self.closing = Closing::Prompting;
        } else {
            self.prompt = None;
            self.closing = Closing::Kept;
        }
    }
}

/// Joins `path` to `dir` a part at a time, so its separators are the OS's.
///
/// `path` is relative, with `/` between its parts, the way manifests and the API name files.
fn under(dir: &Path, path: &str) -> PathBuf {
    path.split('/')
        .fold(dir.to_owned(), |under, part| under.join(part))
}

#[cfg(test)]
mod close_tests {
    use std::io::{BufReader, Write as _};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use gg_api::{Challenge, Debugging, PROTOCOL, Request, Session, Stop, StopReason};
    use gg_engine::{Inspector, Layer as _};

    use super::*;
    use crate::game::{CLIENT, RunState, Talker};

    /// Serves a single debug connection that reports a script stopped at a breakpoint.
    fn stopped_debug_session() -> Session {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let address = listener.local_addr().expect("an address");
        crate::spawn_named("gg-ed-test-dbg", move || {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().expect("a writer");
            let mut reader = BufReader::new(stream);
            while let Ok(Some(line)) = gg_api::read_line(&mut reader) {
                let request: Request = serde_json::from_str(&line).expect("a request");
                let body = match request.method.as_str() {
                    "hello" => {
                        let nonce = request.params["nonce"].as_str().expect("a nonce");
                        let challenge = Challenge::new("secret", nonce).expect("a challenge");
                        serde_json::to_string(&challenge).expect("JSON")
                    }
                    "prove" => r#"{"app":"Test","pid":1,"engine":"0.1.0","log":null}"#.to_owned(),
                    "debug" => {
                        let stopped = Debugging {
                            stopped: Some(Stop {
                                number: 1,
                                why: StopReason::Breakpoint,
                                frames: Vec::new(),
                            }),
                            asked: None,
                            stops: 1,
                            breakpoints: Vec::new(),
                            scripts: Vec::new(),
                        };
                        serde_json::to_string(&stopped).expect("JSON")
                    }
                    _ => "{}".to_owned(),
                };
                let reply = gg_api::answer_line(request.id, Ok(&body));
                if writer.write_all(reply.as_bytes()).is_err() {
                    return;
                }
            }
        });
        Session {
            app: "Test".to_owned(),
            pid: 1,
            address,
            token: "secret".to_owned(),
            log: None,
            engine: "0.1.0 debug".to_owned(),
            aslr_reference: 0,
            player: None,
            project: None,
            protocol: Some(PROTOCOL),
            hot: false,
            cold: None,
        }
    }

    fn serving_game() -> Game {
        let mut game = Game::new(Some(PathBuf::from(".")), Inspector::remote(CLIENT).link());
        let (asks, _asked) = mpsc::channel();
        let (_answer, answers) = mpsc::channel();
        let (_, logged) = mpsc::channel();
        let (picks, _picking) = mpsc::channel();
        let (_found, picked) = mpsc::channel();
        let (pixel_asks, _pixel_reading) = mpsc::channel();
        let (_read, pixels_read) = mpsc::channel();
        game.talker = Some(Talker {
            asks,
            answers,
            logged,
            picks,
            picked,
            pixel_asks,
            pixels_read,
        });
        game.run_state = RunState::Running;
        game.served = true;
        game
    }

    /// Closing or switching projects while a Luau script is stopped at a breakpoint settles
    /// immediately from the last status and hides Save, instead of waiting forever for `status`.
    #[test]
    fn closing_while_stopped_at_a_breakpoint_settles_without_waiting_for_status() {
        let mut game = serving_game();
        assert!(game.prompt_saves(), "serving and not stopped");
        game.debugger.serve(stopped_debug_session());
        let deadline = Instant::now() + Duration::from_secs(10);
        while !game.debugger.stopped() {
            assert!(Instant::now() < deadline, "debugger never reported stopped");
            game.debugger.update();
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!game.prompt_saves(), "cannot save while stopped in script");

        // Without unsaved edits, close is granted immediately without polling `status`.
        game.unsaved = false;
        assert_eq!(game.close(), ControlFlow::Continue(()));
        assert_eq!(game.closing, Closing::Kept);

        // With unsaved edits, close prompts immediately (and `prompt_saves` is false).
        game.closing = Closing::No;
        game.unsaved = true;
        assert_eq!(game.close(), ControlFlow::Break(()));
        assert_eq!(game.closing, Closing::Prompting);
        assert_eq!(game.prompt, Some(Action::Close));
        assert!(!game.prompt_saves());

        // So does a close that loses another scene's edits alone, naming it.
        (game.closing, game.prompt, game.unsaved) = (Closing::No, None, false);
        game.also_unsaved = vec!["scenes/level2.ron".to_owned()];
        assert_eq!(game.close(), ControlFlow::Break(()));
        let (title, _) = game.asks(&Action::Close);
        assert_eq!(title, "Save the edits to level2.ron?");
        game.also_unsaved.clear();

        // Switching project while stopped at a breakpoint also settles immediately.
        game.closing = Closing::No;
        game.prompt = None;
        game.unsaved = false;
        game.switch_to(PathBuf::from("other"));
        assert_eq!(game.closing, Closing::Kept);
    }

    /// Hitting a breakpoint while a Save chosen from the close prompt is in flight settles the
    /// close cleanly instead of wedging in `Closing::Prompting` with no prompt.
    #[test]
    fn breakpoint_mid_save_on_close_settles_close_cleanly() {
        let mut game = serving_game();
        game.scene = Some("scenes/arena.ron".to_owned());
        game.unsaved = true;
        game.closing = Closing::Prompting;
        game.prompt = Some(Action::Close);

        // User chooses Save on the close prompt before the breakpoint hits.
        game.answer(Choice::Save);
        assert_eq!(game.closing, Closing::Prompting);
        assert_eq!(game.prompt, None);
        assert_eq!(game.then, Some(Action::Close));
        assert!(game.request.is_some());

        // A script hits a breakpoint while Save-on-close is in flight.
        let mut cx = Context::seeded(1);
        game.debugger.serve(stopped_debug_session());
        let deadline = Instant::now() + Duration::from_secs(10);
        while !game.debugger.stopped() {
            assert!(Instant::now() < deadline, "debugger never reported stopped");
            game.update(&mut cx, Duration::ZERO);
            thread::sleep(Duration::from_millis(10));
        }

        // Closing re-prompts with Save disabled and clears pending save state.
        assert_eq!(game.closing, Closing::Prompting);
        assert_eq!(game.prompt, Some(Action::Close));
        assert!(game.request.is_none());
        assert_eq!(game.then, None);
        assert_eq!(game.due, None);
        assert!(!game.prompt_saves());
        assert!(
            game.save_disabled()
                .is_some_and(|why| why.contains("breakpoint")),
            "{:?}",
            game.save_disabled()
        );

        // Choosing Save while stopped at a breakpoint keeps the prompt open without saving.
        game.answer(Choice::Save);
        assert_eq!(game.prompt, Some(Action::Close));
        assert_eq!(game.then, None);
        assert!(game.request.is_none());

        // A pending Save As mid-close also settles cleanly when stopped at a breakpoint.
        game.prompt = None;
        game.then = Some(Action::Close);
        game.due = Some(Item::SaveAs);
        game.update(&mut cx, Duration::ZERO);
        assert_eq!(game.closing, Closing::Prompting);
        assert_eq!(game.prompt, Some(Action::Close));
        assert_eq!(game.then, None);
        assert_eq!(game.due, None);

        // Don't Save grants the close.
        game.answer(Choice::DontSave);
        assert_eq!(game.closing, Closing::Discard);
        assert_eq!(game.close(), ControlFlow::Continue(()));
    }

    /// Closing with unsaved edits while no game serves offers `KeepForRecovery`, and choosing
    /// `Choice::Keep` closes without discarding the recovery snapshot.
    #[test]
    fn closing_while_no_game_serves_offers_keep_for_recovery() {
        let mut game = serving_game();
        game.unsaved = true;
        game.disconnect();
        assert!(game.talker.is_none());

        assert_eq!(game.close(), ControlFlow::Break(()));
        assert_eq!(game.closing, Closing::Prompting);
        assert_eq!(game.prompt, Some(Action::Close));
        assert!(matches!(
            game.prompt_save_mode(&Action::Close),
            crate::file::SaveMode::KeepForRecovery(_)
        ));

        game.answer(Choice::Keep);
        assert_eq!(game.closing, Closing::Kept);
        assert!(game.closing.closes());
        assert!(!game.closing.discards());
        assert!(!game.discards());
        assert_eq!(game.close(), ControlFlow::Continue(()));
    }
}
