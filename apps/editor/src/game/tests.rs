use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::SystemTime;

use gg_api::asset::{AssetKind, Meta};
use gg_api::pixel::Pixel;
use gg_api::view::Writer;
use gg_api::{By, Failure, Outline, Scene, SceneAction, Status, ViewportSettings, ViewportState};
use gg_engine::Key;
use gg_engine::grid::Plane;
use gg_engine::inspector::Play;
use gg_engine::math::{DVec2, Quat};
use gg_engine::reflect::{self, Reflect};
use gg_engine::{MouseButton, Name, Projection, Scroll, Transform};

use super::input::forwarded;
use super::logs::LOGGED;
use super::run::gg_run;
use super::zoom::Placing;
use super::*;
use crate::assets::tests::{Scratch, find, texts};
use crate::camera::{Move, Tool};
use crate::file::Choice;
use crate::handles::Reading;
use crate::overlay::Mode;
use crate::sound::tests::Heard;
use crate::tests::{SCALE, VIEW, reading};
use crate::view::{OUTLINE, OUTLINE_WIDTH};
use crate::viewport::Parts;
use gg_engine::api::api_viewpoint;

/// The game runs embedded and starts stopped either way; `--release-game` adds `--release` before
/// the game's own arguments. A recovery's snapshot goes to the game as `--restore`.
#[test]
fn the_game_runs_optimized_where_the_editor_is_given_release_game() {
    let as_built = ["run", "--embedded", "--", "--stopped"];
    assert_eq!(gg_run(false, None), as_built);
    let optimized = ["run", "--release", "--embedded", "--", "--stopped"];
    assert_eq!(gg_run(true, None), optimized);
    let restored = gg_run(false, Some(Path::new("snapshots/gg/sandbox.1.recovery")));
    let from = ["--restore", "snapshots/gg/sandbox.1.recovery"];
    assert_eq!(restored, [&as_built[..], &from[..]].concat());
}

/// Only Don't Save writes `discard` on a project switch. A recovery can switch projects while
/// the current game has edits the editor hasn't seen yet.
#[cfg(unix)]
#[test]
fn a_switch_tells_gg_run_to_discard_only_after_dont_save() {
    use std::io::Read;
    use std::process::{Command, Stdio};

    for (closing, restoring, said) in [
        (Closing::Discard, false, "discard\n"),
        (Closing::Kept, false, ""),
        (Closing::No, false, ""),
        (Closing::No, true, ""),
    ] {
        let (mut game, _ends) = serving();
        // A stand-in for `gg run` that says what it read.
        let mut child = (Command::new("cat").stdin(Stdio::piped()))
            .stdout(Stdio::piped())
            .spawn()
            .expect("cat runs");
        let (stdin, mut stdout) = (child.stdin.take(), child.stdout.take());
        game.run = Some((child, stdin.expect("piped")));
        game.closing = closing;
        let mut cx = Context::seeded(1);
        // A directory that isn't there, so no gg starts in its place.
        let other = std::env::temp_dir().join("gg-editor-no-such-project");
        game.switch(
            &mut cx,
            other.clone(),
            restoring.then(|| PathBuf::from("sandbox.recovery")),
        );
        assert_eq!(game.dir.as_ref(), Some(&other));
        let mut read = String::new();
        (stdout.as_mut().expect("piped"))
            .read_to_string(&mut read)
            .expect("read");
        assert_eq!(read, said, "{closing:?}");
        assert_eq!(game.ending.len(), 1, "the old run goes on ending");
        let (_, mut ending) = game.ending.pop().expect("ending");
        assert!(ending.wait().expect("ended").success());
    }
}

/// Each recovery is offered. Discard and Recover act on the selected file only. A failed
/// recovery leaves the current run in place, and gg consumes the file after the restore.
#[test]
fn recoverable_edits_are_offered_and_recovered_or_discarded() {
    let scratch = std::env::temp_dir().join(format!("gg-editor-recovery-{}", std::process::id()));
    let _ = fs::remove_dir_all(&scratch);
    fs::create_dir_all(&scratch).expect("made");
    let older = scratch.join("sandbox.recovery");
    let newer = scratch.join("sandbox.1.recovery");
    // A project directory that isn't there, so no gg starts.
    let project = scratch.join("project");
    let mut game = Game::new(Some(project.clone()), Inspector::remote(CLIENT).link());
    let send = game.send.take().expect("not started");
    for snapshot in [&newer, &older] {
        let recoverable = json!({"event": "recoverable", "snapshot": snapshot, "kept_s": 300});
        send.send(Line::Out(recoverable.to_string())).expect("sent");
    }
    game.take_lines();
    assert_eq!(game.recoverable.len(), 2);
    assert_eq!(game.recoverable[1].snapshot, older);
    assert_eq!(game.recoverable[1].label, "sandbox.recovery 5 minutes ago");
    assert_eq!(
        game.logs.back().map(|logged| logged.level),
        Some(Level::Warn)
    );
    let mut cx = Context::seeded(1);
    game.selected_recovery = 1;
    game.recover(&mut cx);
    assert!(game.message.is_some() && game.restore.is_none());
    assert_eq!(game.recoverable.len(), 2);
    fs::write(&older, "first").expect("written");
    fs::write(&newer, "second").expect("written");
    game.discard_kept();
    assert!(!older.exists());
    assert_eq!(game.recoverable.len(), 1);
    assert_eq!(game.selected_recovery, 0);
    game.recover(&mut cx);
    assert_eq!(game.restore.as_ref(), Some(&newer));
    assert!(!game.discards(), "closing while the restore starts");
    assert_eq!(game.dir.as_ref(), Some(&project));
    assert!(game.recoverable.is_empty());
    assert_eq!(
        fs::read_to_string(&newer).expect("kept until restored"),
        "second"
    );
    let _ = fs::remove_dir_all(&scratch);
}

/// A rebuild prompts again before a New or Open, even with a save queued or awaiting an answer.
#[test]
fn new_and_open_wait_for_the_game_to_serve_again() {
    for action in [Action::New, Action::Open(PathBuf::from("scenes/town.ron"))] {
        for (saving, sent) in [(false, false), (true, false), (true, true)] {
            let (mut game, ends) = serving();
            let mut cx = Context::seeded(1);
            game.scene = Some("scenes/arena.ron".to_owned());
            game.unsaved = true;
            game.act(action.clone());
            if saving {
                game.answer(Choice::Save);
                assert_eq!(game.request.as_ref().map(|r| &r.scene), Some(&save(None)));
            }
            if sent {
                game.update(&mut cx, Duration::ZERO);
                assert_eq!(scenes(&ends), [save(None)]);
            }
            game.disconnect();
            game.disconnect(); // serve lets go of the previous connection again.
            assert_eq!(game.prompt.as_ref(), Some(&action));
            assert_eq!(game.prompt_save_mode(&action), file::SaveMode::Waiting);
            assert!(game.request.is_none() && game.then.is_none());
            let (next, ends) = serving();
            game.talker = next.talker;
            game.update(&mut cx, Duration::ZERO);
            assert_eq!(scenes(&ends), [], "wait for the user's choice");
            game.answer(Choice::DontSave);
            game.update(&mut cx, Duration::ZERO);
            let (action, path) = match &action {
                Action::Open(path) => (SceneAction::Open, Some(path.clone())),
                Action::New => (SceneAction::New, None),
                Action::Close => unreachable!(),
            };
            let expected = Scene {
                action,
                path,
                discard: true,
                replace: false,
            };
            assert_eq!(scenes(&ends), [expected]);
        }
    }
}

/// The game's ends of the connections of [`serving`]'s layer.
///
/// They carry requests and their answers, and picks and their answers.
struct Ends {
    asked: Receiver<(String, Value)>,
    answer: Sender<(String, Result<Value, Failure>)>,
    picks: Receiver<(u64, [f64; 2], Option<EntityId>)>,
    found: Sender<(u64, Result<gg_api::Picked, Failure>)>,
    pixel_asks: Receiver<(u64, [f64; 2])>,
    read: Sender<(u64, Result<Pixel, Failure>)>,
}

/// A layer with a game serving, and the game's ends.
///
/// The layer is as `serve` leaves it, told to play through the game's camera.
fn serving() -> (Game, Ends) {
    let mut game = Game::new(Some(PathBuf::from(".")), Inspector::remote(CLIENT).link());
    let (asks, asked) = mpsc::channel();
    let (answer, answers) = mpsc::channel();
    let (_, logged) = mpsc::channel();
    let (picks, picking) = mpsc::channel();
    let (found, picked) = mpsc::channel();
    let (pixel_asks, pixel_reading) = mpsc::channel();
    let (read, pixels_read) = mpsc::channel();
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
    (game.stopped, game.told, game.served) = (false, true, true);
    let ends = Ends {
        asked,
        answer,
        picks: picking,
        found,
        pixel_asks: pixel_reading,
        read,
    };
    (game, ends)
}

/// The game's answer to a `status`, `play`, `stop`, `pause`, `resume` or `step`.
fn status(stopped: bool, paused: bool) -> Result<Value, Failure> {
    status_in(1, stopped, paused)
}

/// The game's answer to a `status`, `play`, `stop`, `pause`, `resume` or `step` in its frame
/// `frames`.
fn status_in(frames: u64, stopped: bool, paused: bool) -> Result<Value, Failure> {
    let status = Status {
        observation: None,
        peers: None,
        ticks: 0,
        paused,
        stopped,
        frames,
        entities: 0,
        view: None,
        window: None,
        scene: None,
        unsaved: false,
        also_unsaved: Vec::new(),
        playing_scene: None,
        edited: false,
        cells: None,
        cursor_grabbed: false,
        files_looked: None,
        held: Vec::new(),
        frame_times: None,
    };
    Ok(json!(status))
}

/// The game's answer to a `status` or a `scene`, stopped.
///
/// Its open scene's file is `scene`, and it has unsaved edits if `unsaved`.
fn scene_status(scene: Option<&str>, unsaved: bool) -> Result<Value, Failure> {
    let status = Status {
        observation: None,
        peers: None,
        ticks: 0,
        paused: false,
        stopped: true,
        frames: 1,
        entities: 0,
        view: None,
        window: None,
        scene: scene.map(str::to_owned),
        unsaved,
        also_unsaved: Vec::new(),
        playing_scene: None,
        edited: unsaved,
        cells: None,
        cursor_grabbed: false,
        files_looked: None,
        held: Vec::new(),
        frame_times: None,
    };
    Ok(json!(status))
}

fn scenes(ends: &Ends) -> Vec<Scene> {
    let asked = ends
        .asked
        .try_iter()
        .filter(|(method, _)| method == "scene");
    let scenes = asked.map(|(_, scene)| serde_json::from_value(scene).expect("a scene"));
    scenes.collect()
}

/// The `scene` request saving the open scene, to `path` or to its file.
fn save(path: Option<PathBuf>) -> Scene {
    Scene {
        action: SceneAction::Save,
        path,
        discard: false,
        replace: false,
    }
}

/// The methods asked since the last call, except `assets`, which goes every second.
fn methods(ends: &Ends) -> Vec<String> {
    let asked = ends.asked.try_iter().map(|(method, _)| method);
    asked.filter(|method| method != "assets").collect()
}

fn viewports(ends: &Ends) -> Vec<ViewportSettings> {
    let asked = ends
        .asked
        .try_iter()
        .filter(|(method, _)| method == "viewport");
    let sent = asked.map(|(_, sent)| serde_json::from_value(sent).expect("viewport settings"));
    sent.collect()
}

/// In Play, all the view gets goes to the game, at any tool.
///
/// - In Play, the input goes in the view's pixels, and the view stays on the game's camera. It
///   includes what the editor's camera takes otherwise: its buttons, Alt with the left, the left
///   under Pan or Orbit, the wheel and Home. A press asks for no pick.
/// - Stopped, through the game's camera, nothing goes. A press off the handles asks for a pick.
///   What the editor's camera takes turns the view to the editor's camera.
/// - In Simulate nothing goes either, and Q, W, E and R pick tools.
/// - Turning back to the game's camera while the game plays gives the game the cursor, if the
///   cursor is over the view.
#[test]
fn in_play_the_game_gets_all_the_views_input() {
    let (mut game, ends) = serving();
    // [`VIEW`]'s top left is at (100, 50).
    let (at, in_game) = ([300.0, 200.0], [200.0, 150.0]);
    let moved = Event::CursorMoved { x: at[0], y: at[1] };
    let w = Event::Key {
        key: Key::KeyW,
        pressed: true,
        repeat: false,
    };
    let press = |button, pressed| Event::MouseButton { button, pressed };
    let left = [
        press(MouseButton::Left, true),
        press(MouseButton::Left, false),
    ];
    for event in [moved, w, left[0], left[1]] {
        let routed = game.route(&event, &reading(at), Some(VIEW));
        assert_eq!(routed, ControlFlow::Continue(()), "{event:?}");
    }
    let button = |pressed| InputEvent::Button {
        button: gg_api::Button::Left,
        pressed,
    };
    let w_down = InputEvent::Key {
        key: "KeyW".to_owned(),
        pressed: true,
        repeat: false,
    };
    let expected = [
        InputEvent::Cursor(in_game),
        w_down,
        button(true),
        button(false),
    ];
    assert_eq!(game.input, expected);
    assert_eq!(ends.picks.try_iter().collect::<Vec<_>>(), [], "no pick");
    assert_eq!(game.view.asked, None);
    assert_eq!(game.view.toolbar.tool, Tool::Select, "the game's W");
    let home = Event::Key {
        key: Key::Home,
        pressed: true,
        repeat: false,
    };
    let wheel = Event::Scroll(Scroll::Lines { x: 0.0, y: 1.0 });
    let mut alt = reading(at);
    alt.screen.alt = true;
    for (event, read, tool) in [
        (press(MouseButton::Middle, true), reading(at), Tool::Select),
        (press(MouseButton::Right, true), reading(at), Tool::Select),
        (left[0], alt, Tool::Select),
        (left[0], reading(at), Tool::Pan),
        (left[0], reading(at), Tool::Orbit),
        (wheel, reading(at), Tool::Select),
        (home, reading(at), Tool::Select),
    ] {
        let (mut game, ends) = serving();
        game.view.toolbar.tool = tool;
        let routed = game.route(&event, &read, Some(VIEW));
        assert_eq!(routed, ControlFlow::Continue(()), "{event:?} with {tool:?}");
        assert!(game.view.toolbar.world_camera(), "{event:?} with {tool:?}");
        let sent = forwarded(&event, Placing::unscaled(VIEW.origin)).expect("the game gets it");
        assert_eq!(game.input, [sent], "{event:?}");
        assert_eq!(ends.picks.try_iter().count(), 0, "{event:?} with {tool:?}");
    }
    // Stopped, through the game's camera.
    let (mut game, ends) = serving();
    (game.stopped, game.told) = (true, false);
    for event in [moved, w, left[0], left[1]] {
        let routed = game.route(&event, &reading(at), Some(VIEW));
        assert_eq!(routed, ControlFlow::Continue(()), "{event:?}");
    }
    assert_eq!(
        ends.picks.try_iter().collect::<Vec<_>>(),
        [(0, in_game, None)]
    );
    assert!(game.view.toolbar.world_camera());
    let routed = game.route(&wheel, &reading(at), Some(VIEW));
    assert_eq!(routed, ControlFlow::Break(()));
    assert!(!game.view.toolbar.world_camera(), "the editor's camera");
    assert_eq!(game.input, []);
    // In Simulate, through the editor's camera.
    let (mut game, ends) = serving();
    game.view.toolbar.set_world_camera(false);
    game.tell(Some(at), Some(VIEW));
    assert_eq!(game.input, [InputEvent::Focused(false)], "the game lets go");
    game.input.clear();
    for event in [moved, w, left[0], left[1], wheel] {
        let _ = game.route(&event, &reading(at), Some(VIEW));
    }
    assert_eq!(game.input, []);
    assert_eq!(game.view.toolbar.tool, Tool::Move, "the editor's W");
    assert_eq!(
        ends.picks.try_iter().collect::<Vec<_>>(),
        [(0, in_game, None)]
    );
    // Back to the game's camera with the toolbar's switch, with the cursor over the view and off
    // it. The test sets the switch's field and tells the game, because it can't run `dev_ui`.
    for (cursor, told) in [
        (at, vec![InputEvent::Cursor(in_game)]),
        ([20.0, 20.0], vec![]),
    ] {
        game.view.toolbar.set_world_camera(false);
        game.tell(Some(cursor), Some(VIEW));
        game.input.clear();
        game.view.toolbar.set_world_camera(true);
        game.tell(Some(cursor), Some(VIEW));
        assert_eq!(game.input, told, "at {cursor:?}");
    }
}

/// Play and Simulate each ask the game to play, and Stop asks it to stop.
///
/// Play and Simulate ask at anything the editor last knew. Play turns the view to the game's
/// camera and Simulate to the editor's, so a switch carries on. Until the game answers a Stop, no
/// view input goes to the game, unsent input included, except its letting go. The answer ends
/// that: refused, playing on, or stopped, with the view turning to the editor's camera. The view
/// doesn't turn if a Play clicked since awaits its answer.
#[test]
fn play_and_simulate_ask_the_game_to_play_and_stop_to_stop() {
    let (mut game, ends) = serving();
    let at = [300.0, 200.0];
    let w = Event::Key {
        key: Key::KeyW,
        pressed: true,
        repeat: false,
    };
    assert_eq!(game.mode(), Mode::Play);
    for (to, through) in [
        (Mode::Simulate, false),
        (Mode::Play, true),
        (Mode::Play, true),
    ] {
        game.run(to);
        assert_eq!(methods(&ends), ["play"], "{to:?}");
        assert_eq!(game.view.toolbar.world_camera(), through, "{to:?}");
        assert_eq!(game.mode(), to);
        let played = ("play".to_owned(), status(false, false));
        ends.answer.send(played).expect("sent");
        game.take_answers();
    }
    let _ = game.route(&w, &reading(at), Some(VIEW));
    assert_eq!(game.input.len(), 1, "W goes to the game");
    game.run(Mode::Edit);
    assert_eq!(methods(&ends), ["stop"]);
    assert_eq!(game.mode(), Mode::Edit, "until it answers");
    for _ in 0..2 {
        let _ = game.route(&w, &reading(at), Some(VIEW));
    }
    assert_eq!(
        game.input,
        [InputEvent::Focused(false)],
        "its letting go alone"
    );
    let refused = Failure::new("api.no_stop", "a recorded run plays from start to end");
    ends.answer
        .send(("stop".to_owned(), Err(refused)))
        .expect("sent");
    game.take_answers();
    assert_eq!(game.mode(), Mode::Play, "refused");
    game.run(Mode::Edit);
    let stopped = ("stop".to_owned(), status(true, false));
    ends.answer.send(stopped).expect("sent");
    game.take_answers();
    assert!(!game.stopping);
    assert_eq!(game.mode(), Mode::Edit, "stopped");
    assert!(!game.view.toolbar.world_camera(), "the editor's camera");
    // Stop, then Play before Stop's answer. Stop's answer belongs to the earlier request, so it
    // leaves the view where Play turned it, and the play's answer finds it there.
    game.run(Mode::Play);
    let played = ("play".to_owned(), status(false, false));
    ends.answer.send(played).expect("sent");
    game.take_answers();
    game.run(Mode::Edit);
    game.run(Mode::Play);
    for (method, stopped) in [("stop", true), ("play", false)] {
        let answer = (method.to_owned(), status(stopped, false));
        ends.answer.send(answer).expect("sent");
    }
    game.take_answers();
    assert_eq!(game.mode(), Mode::Play, "the last click's");
    assert!(game.view.toolbar.world_camera(), "the game's camera");
}

/// The run controls ask for what they show.
///
/// - Pause and Resume, while the game plays.
/// - Play from stopped, which first resumes a game paused since before its stop.
/// - Step asks for a step. A stopped game is paused and played first, through the camera the view
///   shows.
#[test]
fn the_controls_pause_resume_and_step_the_game() {
    let (mut game, ends) = serving();
    game.click(overlay::Clicked::Pause);
    game.click(overlay::Clicked::Resume);
    assert_eq!(methods(&ends), ["pause", "resume"]);
    game.paused = true;
    game.click(overlay::Clicked::Step);
    assert_eq!(methods(&ends), ["step"], "paused");
    for (paused, asked) in [(true, &["resume", "play"][..]), (false, &["play"])] {
        (game.stopped, game.paused) = (true, paused);
        game.click(overlay::Clicked::To(Mode::Play));
        assert_eq!(methods(&ends), asked, "paused {paused}");
    }
    for world_camera in [true, false] {
        (game.stopped, game.paused) = (true, false);
        game.view.toolbar.set_world_camera(world_camera);
        game.click(overlay::Clicked::Step);
        assert_eq!(methods(&ends), ["pause", "play", "step"]);
        assert_eq!(
            game.view.toolbar.world_camera(),
            world_camera,
            "the view's camera"
        );
    }
}

/// Render has the view show paths traced in place of what the list showed, and its light again.
///
/// It asks the game for nothing except the viewport.
#[test]
fn render_traces_the_view_and_lights_it_again() {
    let (mut game, ends) = serving();
    game.view.toolbar.view_mode = Some(gg_api::ViewMode::Normal);
    for (traced, shown) in [(true, Some(gg_api::ViewMode::PathTraced)), (false, None)] {
        assert!(!game.click(overlay::Clicked::Render(traced)), "no keys");
        assert_eq!(game.wanted(1.0).view_mode, shown);
    }
    assert_eq!(methods(&ends), [] as [&str; 0]);
}

/// Another client's `play`, `pause` and `stop` reach the editor in its `status` polls.
///
/// - Playing: Play or Simulate lights as the camera switch says. In Play, the view's input goes
///   to the game.
/// - Stopped: the view turns to the editor's camera. Unsent input is dropped, and the game lets go
///   of what's held. The next `viewport` request sets the editor's viewpoint and the grid, though
///   the user didn't turn the view.
/// - A game answering stopped as it starts leaves the view as it was.
#[test]
fn another_clients_play_and_stop_reach_the_view() {
    let (mut game, ends) = serving();
    (game.stopped, game.told) = (true, false);
    let mut cx = Context::seeded(1);
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(methods(&ends), ["status"]);
    ends.answer
        .send(("status".to_owned(), status(true, false)))
        .expect("sent");
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(game.label(), "Stopped");
    assert!(game.view.toolbar.world_camera(), "as it starts");
    ends.answer
        .send(("status".to_owned(), status(false, true)))
        .expect("sent");
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(game.mode(), Mode::Play);
    assert_eq!(game.label(), "Playing, paused");
    game.view.toolbar.set_world_camera(false);
    assert_eq!(game.label(), "Simulating, paused", "by the switch");
    game.view.toolbar.set_world_camera(true);
    let w = Event::Key {
        key: Key::KeyW,
        pressed: true,
        repeat: false,
    };
    let _ = game.route(&w, &reading([300.0, 200.0]), Some(VIEW));
    let w_down = InputEvent::Key {
        key: "KeyW".to_owned(),
        pressed: true,
        repeat: false,
    };
    assert_eq!(game.input, std::slice::from_ref(&w_down));
    ends.answer
        .send(("status".to_owned(), status(true, false)))
        .expect("sent");
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(game.mode(), Mode::Edit);
    assert!(!game.view.toolbar.world_camera(), "the editor's camera");
    let sent: Vec<_> = ends.asked.try_iter().collect();
    let asked = |method: &str| {
        let request = sent.iter().find(|(asked, _)| asked == method);
        request
            .unwrap_or_else(|| panic!("no {method}: {sent:?}"))
            .1
            .clone()
    };
    let events: Vec<InputEvent> =
        serde_json::from_value(asked("input")["events"].clone()).expect("events");
    assert_eq!(events, [InputEvent::Focused(false)], "the W not sent going");
    let settings: ViewportSettings = serde_json::from_value(asked("viewport")).expect("settings");
    let expected = ViewportSettings {
        viewpoint: Some(Some(api_viewpoint(&game.view.camera.viewpoint()))),
        grid: Some(Some(gg_api::Plane::Xy)),
        ..ViewportSettings::default()
    };
    assert_eq!(settings, expected);
}

/// Each frame of the view says how the game runs, so another client's stop or pause shows at
/// the next frame, before any status.
///
/// Of an answer and a frame, the editor takes the later: a frame comes after the answers given in
/// its game's frame. A frame handed off before the answer to the editor's Play doesn't stop the
/// game again. A status answered before a frame doesn't undo the frame's pause.
#[test]
fn each_frame_says_how_the_game_runs() {
    let (mut game, ends) = serving();
    let reader = Reader::create(4, 4).expect("memory");
    let mut writer = Writer::open(reader.name()).expect("opened");
    game.reader = Some(reader);
    let mut frame = |frame, stopped, paused| {
        let run = gg_api::view::Run {
            frame,
            paused,
            stopped,
        };
        writer.set_run(run);
        let seen = gg_api::Viewpoint {
            position: [0.0, 0.0, 5.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            projection: gg_api::Projection::Orthographic {
                height: 4.0,
                near: -40.0,
                far: 40.0,
            },
        };
        let published = writer.publish([4, 4], 0, SystemTime::now(), seen, 0, |_| {});
        published.expect("published");
    };
    let mut cx = Context::seeded(1);
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(game.label(), "Playing");
    // Another client's `stop`, in the game's frame 5.
    frame(5, true, false);
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(game.mode(), Mode::Edit);
    assert_eq!(game.label(), "Stopped");
    assert!(!game.view.toolbar.world_camera(), "the editor's camera");
    // The editor's Play, answered in frame 7. Frame 6 went before it.
    game.run(Mode::Play);
    ends.answer
        .send(("play".to_owned(), status_in(7, false, false)))
        .expect("sent");
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(game.label(), "Playing");
    frame(6, true, false);
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(game.label(), "Playing", "a frame before the answer");
    // Another client's `pause`, in frame 7 after the editor's Play.
    frame(7, false, true);
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(game.label(), "Playing, paused");
    ends.answer
        .send(("status".to_owned(), status_in(7, false, false)))
        .expect("sent");
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(game.label(), "Playing, paused", "a status before the frame");
    ends.answer
        .send(("status".to_owned(), status_in(8, false, false)))
        .expect("sent");
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(game.label(), "Playing", "a status after it");
}

/// A stop the game answers drops the unsent input meant for the game.
///
/// It keeps the letting go that a turn from Play to Simulate queued after the input. It drops
/// nothing while a Play clicked since awaits its answer, because the input then goes to the copy
/// Play starts.
#[test]
fn a_stop_drops_the_input_not_sent_but_the_letting_go() {
    let at = [300.0, 200.0];
    let w = Event::Key {
        key: Key::KeyW,
        pressed: true,
        repeat: false,
    };
    let w_down = InputEvent::Key {
        key: "KeyW".to_owned(),
        pressed: true,
        repeat: false,
    };
    // In Play, W, and the camera switch's turn to Simulate, before either is sent.
    let (mut game, ends) = serving();
    let _ = game.route(&w, &reading(at), Some(VIEW));
    game.view.toolbar.set_world_camera(false);
    game.tell(Some(at), Some(VIEW));
    assert_eq!(game.input, [w_down.clone(), InputEvent::Focused(false)]);
    ends.answer
        .send(("status".to_owned(), status(true, false)))
        .expect("sent");
    game.take_answers();
    assert_eq!(
        game.input,
        [InputEvent::Focused(false)],
        "the W not sent going"
    );
    // In Simulate: Play, then W, before the answer to a status asked before the play. The
    // answer says another client stopped the game.
    let (mut game, ends) = serving();
    game.view.toolbar.set_world_camera(false);
    game.tell(Some(at), Some(VIEW));
    game.input.clear();
    game.run(Mode::Play);
    game.tell(Some(at), Some(VIEW));
    let _ = game.route(&w, &reading(at), Some(VIEW));
    ends.answer
        .send(("status".to_owned(), status(true, false)))
        .expect("sent");
    game.take_answers();
    assert!(
        game.input.contains(&w_down),
        "for the copy: {:?}",
        game.input
    );
    assert!(game.view.toolbar.world_camera(), "the game's camera");
}

/// The editor asks the game's `status` as a game serves and every quarter second after, one at a
/// time.
#[test]
fn the_game_is_asked_how_it_runs_a_status_at_a_time() {
    let (mut game, ends) = serving();
    let mut cx = Context::seeded(1);
    let mut asks = |game: &mut Game| {
        game.update(&mut cx, Duration::ZERO);
        let asked = ends
            .asked
            .try_iter()
            .filter(|(method, _)| method == "status");
        asked.count()
    };
    // As though the last was asked a quarter second earlier.
    let ago = |game: &mut Game| {
        game.polled = game.polled.and_then(|at| at.checked_sub(STATUS_EVERY));
    };
    assert_eq!(asks(&mut game), 1, "at once");
    ago(&mut game);
    assert_eq!(asks(&mut game), 0, "until the last is answered");
    let answered = || ("status".to_owned(), status(false, false));
    ends.answer.send(answered()).expect("sent");
    assert_eq!(asks(&mut game), 1, "a quarter second on");
    ends.answer.send(answered()).expect("sent");
    assert_eq!(asks(&mut game), 0, "until a quarter second on");
    ago(&mut game);
    assert_eq!(asks(&mut game), 1);
}

/// The editor lists the game's assets a page at a time, one page waiting at a time. Without a view's
/// memory to say when they change, it lists them every second.
///
/// Once the listing is whole, the Assets panel takes the ID files with problems. A refusal ends the
/// listings until another game serves.
#[test]
fn the_games_assets_are_listed_a_page_at_a_time_every_second() {
    let (mut game, ends) = serving();
    game.assets = Some(Assets::new(PathBuf::from("root")));
    let mut cx = Context::seeded(1);
    let mut asked = |game: &mut Game| -> Vec<Value> {
        game.update(&mut cx, Duration::ZERO);
        let asked = ends.asked.try_iter();
        let asked = asked.filter(|(method, _)| method == "assets");
        asked.map(|(_, params)| params).collect()
    };
    let asset = |path: &str, id: &str, problem: Option<&str>| gg_api::ListedAsset {
        id: problem.is_none().then(|| id.to_owned()),
        path: path.to_owned(),
        kind: AssetKind::Texture,
        loaded: false,
        loaded_sha256: None,
        problem: problem.map(|code| Failure::new(code, "its ID file is wrong")),
    };
    let page = |assets| {
        let list = gg_api::AssetList {
            total: 2,
            assets,
            orphans: Vec::new(),
        };
        ("assets".to_owned(), Ok(json!(list)))
    };
    assert_eq!(asked(&mut game), [json!({"skip": 0, "take": 10_000})]);
    assert!(asked(&mut game).is_empty(), "until answered");
    let rock = asset("rock.png", "55bcfa88ac30e5a5", None);
    ends.answer.send(page(vec![rock])).expect("sent");
    assert_eq!(asked(&mut game), [json!({"skip": 1, "take": 10_000})]);
    let moss = asset(
        "textures/moss.png",
        "",
        Some(gg_api::codes::ASSET_BAD_META.as_str()),
    );
    ends.answer.send(page(vec![moss])).expect("sent");
    assert!(asked(&mut game).is_empty(), "until a second on");
    let problems = game.assets.as_ref().expect("a panel").problems();
    let file = ["root", "textures", "moss.png.meta"]
        .iter()
        .collect::<PathBuf>();
    let problem = "[asset.bad_meta] its ID file is wrong".to_owned();
    assert_eq!(problems, &HashMap::from([(file, problem)]));
    let at = &mut game.listing.at;
    *at = at.and_then(|at| at.checked_sub(listing::ASSETS_EVERY));
    assert_eq!(asked(&mut game).len(), 1, "a second on");
    let refused = Err(Failure::new(
        gg_api::codes::API_UNKNOWN_METHOD,
        "no `assets`",
    ));
    ends.answer
        .send(("assets".to_owned(), refused))
        .expect("sent");
    assert!(asked(&mut game).is_empty(), "the refusal taken");
    let at = &mut game.listing.at;
    *at = at.and_then(|at| at.checked_sub(listing::ASSETS_EVERY));
    assert!(asked(&mut game).is_empty(), "refused");
}

/// Once the view's memory says how often the game's assets changed, the editor lists them only
/// after a change, however long it waits.
#[test]
fn the_games_assets_are_listed_again_only_once_they_change() {
    let (mut game, ends) = serving();
    let reader = Reader::create(4, 4).expect("memory");
    let writer = Writer::open(reader.name()).expect("opened");
    game.reader = Some(reader);
    let mut cx = Context::seeded(1);
    let mut asks = |game: &mut Game| {
        game.update(&mut cx, Duration::ZERO);
        let asked = ends.asked.try_iter();
        asked.filter(|(method, _)| method == "assets").count()
    };
    let empty = || {
        let list = gg_api::AssetList {
            total: 0,
            assets: Vec::new(),
            orphans: Vec::new(),
        };
        ("assets".to_owned(), Ok(json!(list)))
    };
    let ago = |game: &mut Game| {
        let at = &mut game.listing.at;
        *at = at.and_then(|at| at.checked_sub(listing::ASSETS_EVERY));
    };
    writer.set_asset_changes(4);
    assert_eq!(asks(&mut game), 1, "as the game serves");
    ends.answer.send(empty()).expect("sent");
    assert_eq!(asks(&mut game), 0);
    ago(&mut game);
    assert_eq!(asks(&mut game), 0, "a second on, unchanged");
    writer.set_asset_changes(5);
    assert_eq!(asks(&mut game), 1, "changed");
    ends.answer.send(empty()).expect("sent");
    assert_eq!(asks(&mut game), 0);
}

/// An Open goes at once while the last status said no unsaved edits.
///
/// If the game refuses it for edits made since, it prompts. The refusal is logged but shown in no
/// message. Don't Save asks again with the dialog's path, discarding the edits.
#[test]
fn a_refusal_for_unsaved_edits_prompts_and_dont_save_discards_them() {
    let (mut game, ends) = serving();
    let mut cx = Context::seeded(1);
    let arena = (
        "status".to_owned(),
        scene_status(Some("scenes/arena.ron"), false),
    );
    ends.answer.send(arena).expect("sent");
    game.update(&mut cx, Duration::ZERO);
    let level = PathBuf::from("scenes/level2.ron");
    game.open(level.clone());
    assert_eq!(game.prompt, None, "as the status said");
    game.update(&mut cx, Duration::ZERO);
    let open = |discard| Scene {
        action: SceneAction::Open,
        path: Some(level.clone()),
        discard,
        replace: false,
    };
    assert_eq!(scenes(&ends), [open(false)]);
    let unsaved = Failure::new(
        gg_api::codes::SCENE_UNSAVED,
        "the open scene has unsaved edits",
    );
    ends.answer
        .send(("scene".to_owned(), Err(unsaved)))
        .expect("sent");
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(game.prompt, Some(Action::Open(level.clone())));
    assert!(game.message.is_none());
    assert_eq!(
        game.logs.back().map(|logged| logged.level),
        Some(Level::Info)
    );
    assert!(!game.files(), "while it prompts");
    game.answer(Choice::DontSave);
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(scenes(&ends), [open(true)]);
}

/// The prompt's Save saves the open scene, then redoes what the prompt asked about.
///
/// What it asked about is an Open with the dialog's path. A refused save does nothing more, and
/// says why in a message.
#[test]
fn the_prompts_save_saves_then_does_it_again() {
    let (mut game, ends) = serving();
    let mut cx = Context::seeded(1);
    let (arena, level2) = (Some("scenes/arena.ron"), Some("scenes/level2.ron"));
    let status = |scene, unsaved| ("status".to_owned(), scene_status(scene, unsaved));
    ends.answer.send(status(arena, true)).expect("sent");
    game.update(&mut cx, Duration::ZERO);
    let level = PathBuf::from("scenes/level2.ron");
    game.open(level.clone());
    assert_eq!(
        game.prompt,
        Some(Action::Open(level.clone())),
        "as the status said"
    );
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(scenes(&ends), [], "until it's answered");
    game.answer(Choice::Save);
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(scenes(&ends), [save(None)]);
    let saved = ("scene".to_owned(), scene_status(arena, false));
    ends.answer.send(saved).expect("sent");
    game.update(&mut cx, Duration::ZERO);
    let open = Scene {
        action: SceneAction::Open,
        path: Some(level.clone()),
        discard: false,
        replace: false,
    };
    assert_eq!(scenes(&ends), [open]);
    let opened = ("scene".to_owned(), scene_status(level2, false));
    ends.answer.send(opened).expect("sent");
    game.update(&mut cx, Duration::ZERO);
    // Edited, and opened again, the save refused.
    ends.answer.send(status(level2, true)).expect("sent");
    game.update(&mut cx, Duration::ZERO);
    game.open(level.clone());
    game.answer(Choice::Save);
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(scenes(&ends), [save(None)]);
    let changed = Failure::new("scene.changed", "scenes/level2.ron changed since");
    ends.answer
        .send(("scene".to_owned(), Err(changed)))
        .expect("sent");
    game.update(&mut cx, Duration::ZERO);
    let message = game.message.take().expect("refused");
    assert_eq!(message.title, "Can't save level2.ron");
    assert_eq!(
        message.text,
        "[scene.changed] scenes/level2.ron changed since"
    );
    assert_eq!(scenes(&ends), [], "nothing more");
    assert!(game.files());
}

/// Save As saves to the dialog's file, adding `.ron` unless the name ends in it, in any letter
/// case.
///
/// The dialog asked about replacing a file of the name it gave, so the save says to. The XDG
/// portal's dialog may leave `.ron` off. Save As refuses, and says so, when a file already has the
/// name with `.ron` added, because the dialog didn't ask about replacing that file.
#[test]
fn save_as_ends_the_name_in_ron_and_replaces_no_file_unasked() {
    let dir = std::env::temp_dir().join(format!("gg-editor-save-as-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).expect("made");
    let (mut game, ends) = serving();
    let mut cx = Context::seeded(1);
    for (picked, saved, replace) in [
        ("level", "level.ron", false),
        ("level.1", "level.1.ron", false),
        ("Boss.RON", "Boss.RON", true),
    ] {
        game.save_as(dir.join(picked));
        game.update(&mut cx, Duration::ZERO);
        let save = Scene {
            replace,
            ..save(Some(dir.join(saved)))
        };
        assert_eq!(scenes(&ends), [save], "{picked}");
        let answer = ("scene".to_owned(), scene_status(Some(saved), false));
        ends.answer.send(answer).expect("sent");
        game.update(&mut cx, Duration::ZERO);
    }
    std::fs::write(dir.join("kept.ron"), "kept").expect("written");
    game.save_as(dir.join("kept"));
    let message = game.message.take().expect("refused");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(message.title, "Can't save kept.ron");
    assert!(
        message.text.starts_with("[editor.scene_exists]"),
        "{message:?}"
    );
    assert!(game.request.is_none());
}

/// Save saves the open scene to the file the last status named.
///
/// If the game refuses it as untitled, as after another client's `new`, it goes to Save As. The
/// next UI shows Save As's dialog, with no message.
#[test]
fn a_save_refused_as_untitled_goes_to_save_as() {
    let (mut game, ends) = serving();
    let mut cx = Context::seeded(1);
    let arena = (
        "status".to_owned(),
        scene_status(Some("scenes/arena.ron"), true),
    );
    ends.answer.send(arena).expect("sent");
    game.update(&mut cx, Duration::ZERO);
    game.choose(&mut cx, Item::Save);
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(scenes(&ends), [save(None)]);
    let untitled = Failure::new("scene.untitled", "the open scene has no file");
    ends.answer
        .send(("scene".to_owned(), Err(untitled)))
        .expect("sent");
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(game.due, Some(Item::SaveAs));
    assert!(game.message.is_none());
    assert!(!game.files(), "until the dialog shows");
}

/// A Save refused as untitled while a close is checked goes to no Save As.
///
/// A Save As would open in the close's way. Only the close prompt's own Save, refused the same
/// way, goes to Save As.
#[test]
fn a_save_refused_as_untitled_mid_close_goes_to_save_as_from_the_prompt_alone() {
    let (mut game, ends) = serving();
    let mut cx = Context::seeded(1);
    let status = |unsaved| {
        let scene = scene_status(Some("scenes/arena.ron"), unsaved);
        ("status".to_owned(), scene)
    };
    let untitled = || {
        let untitled = Failure::new("scene.untitled", "the open scene has no file");
        ("scene".to_owned(), Err(untitled))
    };
    ends.answer.send(status(true)).expect("sent");
    game.update(&mut cx, Duration::ZERO);
    game.choose(&mut cx, Item::Save);
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(scenes(&ends), [save(None)]);
    let close = Event::CloseRequested;
    assert_eq!(game.event(&mut cx, &close), ControlFlow::Break(()));
    ends.answer.send(untitled()).expect("sent");
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(game.due, None, "while the close is checked");
    // The poll's answer, then the close's status's.
    for _ in 0..2 {
        ends.answer.send(status(true)).expect("sent");
        game.update(&mut cx, Duration::ZERO);
    }
    assert_eq!(game.prompt, Some(Action::Close));
    game.answer(Choice::Save);
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(scenes(&ends), [save(None)]);
    ends.answer.send(untitled()).expect("sent");
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(game.due, Some(Item::SaveAs), "the prompt's own Save");
}

/// While a status says the world has cells, each poll asks for them.
///
/// The answer is kept for the Scenes panel. A status saying the world has none stops the asking
/// and forgets the cells.
#[test]
fn a_worlds_cells_are_asked_with_each_status() {
    let (mut game, ends) = serving();
    (game.stopped, game.told) = (true, false);
    let mut cx = Context::seeded(1);
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(methods(&ends), ["status"], "a poll");
    let mut world = scene_status(Some("scenes/world.ron"), false).expect("a status");
    world["cells"] = json!({"in": 1, "kept": 0});
    ends.answer
        .send(("status".to_owned(), Ok(world)))
        .expect("sent");
    game.update(&mut cx, Duration::ZERO);
    game.polled = None;
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(methods(&ends), ["status", "cells"]);
    let cells = json!({"world": {"entity": "00000000000000a0", "folder": "scenes/cells",
        "size": 64, "sources": [], "cells": []}});
    ends.answer
        .send(("cells".to_owned(), Ok(cells)))
        .expect("sent");
    let plain = scene_status(Some("scenes/arena.ron"), false);
    ends.answer
        .send(("status".to_owned(), plain))
        .expect("sent");
    game.update(&mut cx, Duration::ZERO);
    let folder = |game: &Game| game.cells.as_ref().map(|cells| cells.folder.clone());
    assert_eq!(folder(&game), None, "forgotten");
    game.polled = None;
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(methods(&ends), ["status"]);
    let mut world = scene_status(Some("scenes/world.ron"), false).expect("a status");
    world["cells"] = json!({"in": 1, "kept": 0});
    ends.answer
        .send(("status".to_owned(), Ok(world)))
        .expect("sent");
    let cells = json!({"world": {"entity": "00000000000000a0", "folder": "scenes/cells",
        "size": 64, "sources": [], "cells": []}});
    ends.answer
        .send(("cells".to_owned(), Ok(cells)))
        .expect("sent");
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(folder(&game).as_deref(), Some("scenes/cells"), "kept");
}

/// A close is vetoed while a game serves, until a status asked after the close says whether there
/// are unsaved edits.
///
/// A status asked before the close doesn't count. Then the close is prompted for. Cancel drops it,
/// and Don't Save grants it, letting the next close through.
#[test]
fn a_close_asks_a_fresh_status_and_prompts_for_unsaved_edits() {
    let (mut game, ends) = serving();
    // Stopped, as it starts, so that it asks only for statuses.
    (game.stopped, game.told) = (true, false);
    let mut cx = Context::seeded(1);
    let close = Event::CloseRequested;
    let status = |unsaved| {
        let scene = scene_status(Some("scenes/arena.ron"), unsaved);
        ("status".to_owned(), scene)
    };
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(methods(&ends), ["status"], "a poll");
    assert_eq!(game.event(&mut cx, &close), ControlFlow::Break(()));
    game.update(&mut cx, Duration::ZERO);
    assert!(methods(&ends).is_empty(), "a status at a time");
    ends.answer.send(status(false)).expect("sent");
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(game.closing, Closing::Checking(true), "the poll's skipped");
    assert_eq!(methods(&ends), ["status"]);
    assert_eq!(game.event(&mut cx, &close), ControlFlow::Break(()));
    ends.answer.send(status(true)).expect("sent");
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(game.prompt, Some(Action::Close));
    game.answer(Choice::Cancel);
    assert_eq!(game.closing, Closing::No);
    assert_eq!(game.event(&mut cx, &close), ControlFlow::Break(()));
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(methods(&ends), ["status"]);
    ends.answer.send(status(true)).expect("sent");
    game.update(&mut cx, Duration::ZERO);
    game.answer(Choice::DontSave);
    assert_eq!(game.closing, Closing::Discard);
    assert_eq!(game.event(&mut cx, &close), ControlFlow::Continue(()));
}

/// While no game serves after one has, a close goes by the last status.
///
/// The close goes at once if that status said no unsaved edits. Otherwise it's prompted for
/// without Save, and Don't Save grants it. A close checked as the game goes is treated the same
/// way. Before any game serves, a close goes at once.
#[test]
fn a_close_while_no_game_serves_goes_by_the_last_status() {
    let mut cx = Context::seeded(1);
    let close = Event::CloseRequested;
    let mut game = Game::new(Some(PathBuf::from(".")), Inspector::remote(CLIENT).link());
    assert_eq!(game.event(&mut cx, &close), ControlFlow::Continue(()));
    for checking in [false, true] {
        let (mut game, ends) = serving();
        let unsaved = scene_status(Some("scenes/arena.ron"), true);
        ends.answer
            .send(("status".to_owned(), unsaved))
            .expect("sent");
        game.update(&mut cx, Duration::ZERO);
        if checking {
            assert_eq!(game.event(&mut cx, &close), ControlFlow::Break(()));
        }
        // As `gg run` restarts the game.
        game.disconnect();
        if !checking {
            assert_eq!(game.event(&mut cx, &close), ControlFlow::Break(()));
        }
        assert_eq!(game.prompt, Some(Action::Close), "checking: {checking}");
        game.answer(Choice::Save);
        assert_eq!(game.prompt, Some(Action::Close), "no game to save");
        game.answer(Choice::DontSave);
        assert_eq!(game.event(&mut cx, &close), ControlFlow::Continue(()));
    }
    let (mut game, _ends) = serving();
    game.disconnect();
    assert_eq!(game.event(&mut cx, &close), ControlFlow::Continue(()));
    assert!(!game.discards(), "a later edit may be in the snapshot");
}

/// Neither the File menu's request nor a close's status goes while the Inspector has an edit
/// waiting.
///
/// The edit goes on its own connection. Once the Inspector has none waiting, both go, the request
/// first.
#[test]
fn nothing_goes_while_the_inspector_has_edits_waiting() {
    let (mut game, ends) = serving();
    // Stopped, as it starts, so that it asks only for statuses.
    (game.stopped, game.told) = (true, false);
    let mut cx = Context::seeded(1);
    game.update(&mut cx, Duration::ZERO);
    let arena = (
        "status".to_owned(),
        scene_status(Some("scenes/arena.ron"), false),
    );
    ends.answer.send(arena).expect("sent");
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(methods(&ends), ["status"], "a poll");
    let id: EntityId = "0123456789abcdef".parse().expect("an ID");
    let x = gg_engine::reflect::Value::F32(1.0);
    game.view.link.set(id, "Transform", "translation.x", x);
    game.choose(&mut cx, Item::Save);
    assert_eq!(
        game.event(&mut cx, &Event::CloseRequested),
        ControlFlow::Break(())
    );
    game.update(&mut cx, Duration::ZERO);
    assert!(methods(&ends).is_empty(), "the edit first");
    assert_eq!(game.closing, Closing::Checking(false));
    // The Inspector's pass sends the set, and the game answers it. The test stands in for that
    // by giving the layer a link with nothing waiting.
    game.view.link = Inspector::remote(CLIENT).link();
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(methods(&ends), ["scene", "status"]);
    assert_eq!(game.closing, Closing::Checking(true));
}

/// A New or an Open turns the view to the game's camera, as at start, to frame the game's new
/// scene.
///
/// - It holds for one that stopped a copy playing, though the stop turns the view to the editor's
///   camera like another client's `stop` does.
/// - It holds for one from the editor's camera, where a Stop leaves the view. The next `viewport`
///   request gives the viewpoint and the grid back to the game.
/// - It doesn't hold for one refused, nor for one answered before a Simulate clicked since.
///
/// The title bar names the open scene's file once a game has served. It says Untitled after a New,
/// and marks the name while the scene is unsaved.
#[test]
fn a_new_or_an_open_turns_the_view_to_the_games_camera() {
    let game = Game::new(Some(PathBuf::from(".")), Inspector::remote(CLIENT).link());
    assert_eq!(game.scene_label(), None, "before a game serves");
    // Playing, through the game's camera.
    let (mut game, ends) = serving();
    let mut cx = Context::seeded(1);
    let arena = scene_status(Some("scenes/arena.ron"), true);
    let playing = arena.map(|mut status| {
        status["stopped"] = json!(false);
        status
    });
    ends.answer
        .send(("status".to_owned(), playing))
        .expect("sent");
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(game.scene_label().as_deref(), Some("arena.ron*"));
    assert_eq!(game.mode(), Mode::Play);
    game.act(Action::New);
    game.answer(Choice::DontSave);
    game.update(&mut cx, Duration::ZERO);
    let new = Scene {
        action: SceneAction::New,
        path: None,
        discard: true,
        replace: false,
    };
    assert_eq!(scenes(&ends), [new]);
    let emptied = ("scene".to_owned(), scene_status(None, false));
    ends.answer.send(emptied).expect("sent");
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(game.mode(), Mode::Edit);
    assert!(game.view.toolbar.world_camera(), "the game's camera");
    assert_eq!(game.scene_label().as_deref(), Some("Untitled"));
    // Through the editor's camera, whose switch the test sets. The game's viewport holds the
    // editor's viewpoint and the grid.
    game.view.toolbar.set_world_camera(false);
    game.update(&mut cx, Duration::ZERO);
    let sent = viewports(&ends);
    let [sent] = &sent[..] else {
        panic!("a viewport request: {sent:?}");
    };
    let (Some(viewpoint), Some(grid)) = (sent.viewpoint.flatten(), sent.grid.flatten()) else {
        panic!("the editor's viewpoint and grid: {sent:?}");
    };
    let held = ViewportState {
        viewpoint: Some(viewpoint),
        outline: None,
        grid: Some(grid),
        colliders: None,
        view_mode: None,
        skip: None,
        max_fps: None,
        render_scale: None,
        by: By {
            viewpoint: Some(CLIENT.to_owned()),
            outline: None,
            grid: Some(CLIENT.to_owned()),
            colliders: None,
            view_mode: None,
            skip: None,
            max_fps: None,
            render_scale: None,
        },
        revision: 1,
        run: 1,
        seen: None,
    };
    ends.answer
        .send(("viewport".to_owned(), Ok(json!(held))))
        .expect("sent");
    let level = PathBuf::from("scenes/level2.ron");
    let opened = || {
        let level2 = scene_status(Some("scenes/level2.ron"), false);
        ("scene".to_owned(), level2)
    };
    game.open(level.clone());
    game.update(&mut cx, Duration::ZERO);
    let missing = Failure::new("scene.no_file", "scenes/level2.ron isn't there");
    ends.answer
        .send(("scene".to_owned(), Err(missing)))
        .expect("sent");
    game.update(&mut cx, Duration::ZERO);
    assert!(game.message.take().is_some(), "refused");
    assert!(!game.view.toolbar.world_camera(), "refused");
    // A Simulate clicked after the Open was asked. The Open's answer comes before the Simulate's.
    game.open(level.clone());
    game.update(&mut cx, Duration::ZERO);
    game.run(Mode::Simulate);
    ends.answer.send(opened()).expect("sent");
    game.update(&mut cx, Duration::ZERO);
    assert!(!game.view.toolbar.world_camera(), "as Simulate turned it");
    ends.answer
        .send(("play".to_owned(), status(false, false)))
        .expect("sent");
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(game.mode(), Mode::Simulate);
    game.run(Mode::Edit);
    ends.answer
        .send(("stop".to_owned(), status(true, false)))
        .expect("sent");
    game.update(&mut cx, Duration::ZERO);
    let _ = viewports(&ends);
    game.open(level);
    game.update(&mut cx, Duration::ZERO);
    ends.answer.send(opened()).expect("sent");
    game.update(&mut cx, Duration::ZERO);
    assert!(game.view.toolbar.world_camera(), "the game's camera");
    let back = ViewportSettings {
        viewpoint: Some(None),
        grid: Some(None),
        ..ViewportSettings::default()
    };
    assert_eq!(viewports(&ends), [back]);
}

/// The game's camera only frames the scene. The view sees through it at start and after a New or
/// an Open.
///
/// Stopped, the first frame drawn through the game's camera turns the view to the editor's camera,
/// from where the game's camera saw. The handles and the grid show, and the editor camera's
/// viewpoint goes to the game with the grid. A frame drawn before the game gave its viewpoint back
/// doesn't turn the view, because the view waits for that answer. Nor does a frame through the
/// toolbar's switch, which the user turned.
#[test]
fn the_first_frame_through_the_games_camera_turns_the_view_to_the_editors() {
    let (mut game, ends) = serving();
    (game.stopped, game.told) = (true, false);
    let reader = Reader::create(4, 4).expect("memory");
    let mut writer = Writer::open(reader.name()).expect("opened");
    game.reader = Some(reader);
    // A viewpoint at `position`, turned as the editor's camera starts, 4 units tall.
    let orthographic = |position| gg_api::Viewpoint {
        position,
        rotation: [0.0, 0.0, 0.0, 1.0],
        projection: gg_api::Projection::Orthographic {
            height: 4.0,
            near: -40.0,
            far: 40.0,
        },
    };
    let mut frame = |viewpoint, revision| {
        let published = writer.publish([4, 4], 0, SystemTime::now(), viewpoint, revision, |_| {});
        published.expect("published");
    };
    // The game answers a look at `revision`, with the viewpoint and grid the editor set, or else
    // the game's own.
    let answer = |parts: Parts, revision| {
        let mine = |set: bool| set.then(|| CLIENT.to_owned());
        let state = ViewportState {
            by: By {
                viewpoint: mine(parts.viewpoint.is_some()),
                grid: mine(parts.grid.is_some()),
                ..By::default()
            },
            viewpoint: parts.viewpoint,
            outline: None,
            grid: parts.grid,
            colliders: None,
            view_mode: None,
            skip: None,
            max_fps: None,
            render_scale: None,
            revision,
            run: 1,
            seen: None,
        };
        let answer = ("viewport".to_owned(), Ok(json!(state)));
        ends.answer.send(answer).expect("sent");
    };
    let mut cx = Context::seeded(1);
    let mut update = |game: &mut Game| game.update(&mut cx, Duration::ZERO);
    assert!(game.view.toolbar.world_camera(), "as it starts");
    frame(orthographic([1.0, 2.0, 5.0]), 0);
    update(&mut game);
    assert!(!game.view.toolbar.world_camera(), "the editor's camera");
    let seen = game.view.camera.viewpoint();
    assert_eq!(seen.position.truncate(), DVec2::new(1.0, 2.0), "as it saw");
    update(&mut game);
    let mine = Parts {
        viewpoint: Some(api_viewpoint(&game.view.camera.viewpoint())),
        grid: Some(gg_api::Plane::Xy),
        ..Parts::default()
    };
    let sent = ViewportSettings {
        viewpoint: Some(mine.viewpoint),
        grid: Some(mine.grid),
        ..ViewportSettings::default()
    };
    assert_eq!(viewports(&ends), [sent]);
    answer(mine.clone(), 1);
    update(&mut game);
    // An Open, done as a frame comes that was drawn from the editor's viewpoint.
    game.open(PathBuf::from("scenes/level2.ron"));
    update(&mut game);
    let opened = scene_status(Some("scenes/level2.ron"), false);
    ends.answer
        .send(("scene".to_owned(), opened))
        .expect("sent");
    frame(mine.viewpoint.expect("a viewpoint"), 1);
    update(&mut game);
    assert!(
        game.view.toolbar.world_camera(),
        "until the game gives it back"
    );
    let _ = viewports(&ends);
    answer(Parts::default(), 2);
    frame(orthographic([-3.0, 1.0, 4.0]), 2);
    update(&mut game);
    assert!(!game.view.toolbar.world_camera(), "the editor's camera");
    let seen = game.view.camera.viewpoint();
    assert_eq!(seen.position.truncate(), DVec2::new(-3.0, 1.0), "as it saw");
    update(&mut game);
    assert_eq!(viewports(&ends).len(), 1, "its viewpoint and the grid");
    answer(mine, 3);
    update(&mut game);
    // The toolbar's switch, for which a test sets the field.
    game.view.toolbar.set_world_camera(true);
    update(&mut game);
    answer(Parts::default(), 4);
    frame(orthographic([0.0, 0.0, 4.0]), 4);
    for _ in 0..2 {
        update(&mut game);
    }
    assert!(game.view.toolbar.world_camera(), "the user's turn");
}

/// A turn away from the game's camera and back within one frame ends the adoption.
///
/// Stopped, as at start, the editor's camera takes a wheel. Then the toolbar's switch, or another
/// client's `null` viewpoint, turns the view back before the next frame. The frame drawn through
/// the game's camera then leaves the view there.
#[test]
fn a_turn_away_and_back_within_a_frame_keeps_the_games_camera() {
    let wheel = Event::Scroll(Scroll::Lines { x: 0.0, y: 1.0 });
    let back: [fn(&mut Game); 2] = [
        |game| game.view.toolbar.set_world_camera(true),
        |game| {
            game.take_viewport(ViewportSettings {
                viewpoint: Some(None),
                ..ViewportSettings::default()
            });
        },
    ];
    for (turn, back) in back.into_iter().enumerate() {
        let (mut game, _ends) = serving();
        (game.stopped, game.told) = (true, false);
        let reader = Reader::create(4, 4).expect("memory");
        let mut writer = Writer::open(reader.name()).expect("opened");
        game.reader = Some(reader);
        assert!(game.view.toolbar.adopting(), "as it starts");
        let _ = game.route(&wheel, &reading([300.0, 200.0]), Some(VIEW));
        assert!(!game.view.toolbar.world_camera(), "the editor's camera");
        back(&mut game);
        assert!(game.view.toolbar.world_camera(), "back, by turn {turn}");
        let viewpoint = gg_api::Viewpoint {
            position: [1.0, 2.0, 5.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            projection: gg_api::Projection::Orthographic {
                height: 4.0,
                near: -40.0,
                far: 40.0,
            },
        };
        let published = writer.publish([4, 4], 0, SystemTime::now(), viewpoint, 0, |_| {});
        published.expect("published");
        game.update(&mut Context::seeded(1), Duration::ZERO);
        assert!(game.view.toolbar.world_camera(), "kept, by turn {turn}");
    }
}

/// In Play, the editor's shortcut keys go neither to the game nor to the view's tools.
///
/// The shortcuts are a press or repeat with the command key of N, O or S (the File menu's), or of
/// D, Z or Y (the Inspector's). Their release does go, and so do other keys with the command key,
/// and these keys without it.
///
/// This holds while a panel has the keys and the cursor is over the view, where keys reach the
/// view too. The editor's shortcuts then act.
#[test]
fn the_editors_shortcuts_keys_dont_reach_the_game() {
    let (mut game, _ends) = serving();
    game.view.keys = false;
    assert!(game.editor_keys(game.view.keys));
    let at = [300.0, 200.0];
    let mut command = reading(at);
    command.command = true;
    let key = |key, pressed, repeat| Event::Key {
        key,
        pressed,
        repeat,
    };
    for event in [
        key(Key::KeyS, true, false),
        key(Key::KeyS, true, true),
        key(Key::KeyN, true, false),
        key(Key::KeyO, true, false),
        key(Key::KeyD, true, false),
        key(Key::KeyZ, true, false),
        key(Key::KeyZ, true, true),
        key(Key::KeyY, true, false),
    ] {
        let routed = game.route(&event, &command, Some(VIEW));
        assert_eq!(routed, ControlFlow::Continue(()), "{event:?}");
    }
    assert_eq!(game.input, []);
    let _ = game.route(&key(Key::KeyS, false, false), &command, Some(VIEW));
    let _ = game.route(&key(Key::KeyW, true, false), &command, Some(VIEW));
    let _ = game.route(&key(Key::KeyS, true, false), &reading(at), Some(VIEW));
    let _ = game.route(&key(Key::KeyD, true, false), &reading(at), Some(VIEW));
    let sent = |key: &str, pressed| InputEvent::Key {
        key: key.to_owned(),
        pressed,
        repeat: false,
    };
    let expected = [
        sent("KeyS", false),
        sent("KeyW", true),
        sent("KeyS", true),
        sent("KeyD", true),
    ];
    assert_eq!(game.input, expected);
}

/// In Play while the view has the keys, the game gets every key but Shift+F1's and Shift+F5's.
///
/// The File menu's and the Inspector's shortcuts' keys go to the game, Ctrl+P's too, so a game's
/// Ctrl stays the game's. The editor's shortcuts don't act then, except Stop's. Stopped, or in
/// Simulate, they act whoever has the keys.
#[test]
fn in_play_the_view_gives_the_game_the_editors_shortcuts_keys() {
    let (mut game, _ends) = serving();
    assert!(game.view.keys, "the view has the keys from the start");
    assert!(!game.editor_keys(true) && game.editor_keys(false));
    let at = [300.0, 200.0];
    let mut command = reading(at);
    command.command = true;
    let press = |key| Event::Key {
        key,
        pressed: true,
        repeat: false,
    };
    let keys = [
        Key::KeyS,
        Key::KeyN,
        Key::KeyO,
        Key::KeyD,
        Key::KeyZ,
        Key::KeyY,
        Key::KeyP,
    ];
    for key in keys {
        let _ = game.route(&press(key), &command, Some(VIEW));
    }
    let sent = |key: Key| InputEvent::Key {
        key: key.name().to_owned(),
        pressed: true,
        repeat: false,
    };
    assert_eq!(game.input, keys.map(sent));
    game.input.clear();
    let shifted = Reading {
        shift: true,
        ..reading(at)
    };
    let _ = game.route(&press(Key::F5), &shifted, Some(VIEW));
    assert_eq!(game.input, [], "Shift+F5 stops, unseen by the game");
    let _ = game.route(&press(Key::F5), &reading(at), Some(VIEW));
    assert_eq!(game.input, [sent(Key::F5)], "F5 alone is the game's");
    game.view.toolbar.set_world_camera(false);
    assert!(game.editor_keys(true), "in Simulate");
    (game.stopped, game.told) = (true, false);
    assert!(game.editor_keys(true), "stopped");
}

/// Ctrl+P (Cmd+P) plays a stopped game, pauses a playing one and resumes a paused one, like the
/// title bar's Play. Shift+F5 stops a playing one, like Stop. Neither does anything while no game
/// serves.
#[test]
fn the_runs_shortcuts_click_play_and_stop() {
    use crate::overlay::Clicked::{Pause, Resume, To};
    use crate::shortcuts::Does;
    let (mut game, _ends) = serving();
    assert_eq!(game.run_clicked(Does::PlayPause), Some(Pause));
    assert_eq!(game.run_clicked(Does::Stop), Some(To(Mode::Edit)));
    game.paused = true;
    assert_eq!(game.run_clicked(Does::PlayPause), Some(Resume));
    (game.stopped, game.paused) = (true, false);
    assert_eq!(game.run_clicked(Does::PlayPause), Some(To(Mode::Play)));
    assert_eq!(game.run_clicked(Does::Stop), None, "stopped");
    assert_eq!(game.run_clicked(Does::Frame), None, "not the run's");
    game.talker = None;
    assert_eq!(game.run_clicked(Does::PlayPause), None, "no game serves");
}

/// Outside Play, while the view has the keys, Delete or Backspace (a Mac's delete key) deletes
/// what's picked through the Inspector's link. A repeat, the command key held, or a panel having
/// the keys deletes nothing. In Play the game gets the key.
#[test]
fn delete_and_backspace_in_the_view_delete_whats_picked() {
    let (mut game, _ends) = serving();
    (game.stopped, game.told) = (true, false);
    let at = [300.0, 200.0];
    let key = |key, repeat| Event::Key {
        key,
        pressed: true,
        repeat,
    };
    for (n, pressed) in [Key::Delete, Key::Backspace].into_iter().enumerate() {
        let routed = game.route(&key(pressed, false), &reading(at), Some(VIEW));
        assert_eq!(routed, ControlFlow::Break(()), "{pressed:?}");
        assert_eq!(game.view.link.deletes(), n + 1, "{pressed:?}");
    }
    let mut command = reading(at);
    command.command = true;
    let _ = game.route(&key(Key::Delete, true), &reading(at), Some(VIEW));
    let _ = game.route(&key(Key::Delete, false), &command, Some(VIEW));
    game.view.keys = false;
    let _ = game.route(&key(Key::Delete, false), &reading(at), Some(VIEW));
    assert_eq!(game.view.link.deletes(), 2, "none of those");
    game.view.keys = true;
    (game.stopped, game.told) = (false, true);
    let _ = game.route(&key(Key::Delete, false), &reading(at), Some(VIEW));
    assert_eq!(game.view.link.deletes(), 2, "in Play");
    let delete = InputEvent::Key {
        key: "Delete".to_owned(),
        pressed: true,
        repeat: false,
    };
    assert_eq!(game.input, [delete]);
}

/// Edits made while the game plays are kept in the world as edited, unless Play-only edits are
/// on. Then they change only the copy, in Play and Simulate. Stopped, edits change the world as
/// edited either way. The switch lasts across plays, and its click doesn't give the view the keys.
#[test]
fn play_only_edits_change_only_the_copy_while_the_game_plays() {
    let (mut game, _ends) = serving();
    assert_eq!(game.play_edits(), Play::Kept);
    assert!(!game.click(overlay::Clicked::PlayOnly(true)));
    assert_eq!(game.play_edits(), Play::CopyOnly);
    game.view.toolbar.set_world_camera(false);
    assert_eq!(game.play_edits(), Play::CopyOnly, "in Simulate");
    game.stopped = true;
    assert_eq!(game.play_edits(), Play::Stopped);
    game.stopped = false;
    assert_eq!(game.play_edits(), Play::CopyOnly, "the next play");
    game.click(overlay::Clicked::PlayOnly(false));
    assert_eq!(game.play_edits(), Play::Kept);
}

/// Started outside a project, with none opened before, the layer opens and runs nothing.
///
/// The hub shows, the File menu's scene items and the Scenes panel do nothing, and the Assets and
/// Scenes panels have no folder.
#[test]
fn outside_a_project_it_runs_nothing_and_shows_the_hub() {
    let mut game = Game::new(None, Inspector::remote(CLIENT).link());
    game.attach(&mut Context::seeded(1));
    assert!(game.run.is_none() && game.talker.is_none() && game.dir.is_none());
    assert!(game.hub_shows() && !game.files());
    assert_eq!(game.label(), "No project open");
    assert!(game.assets.is_none() && game.scenes.is_none());
}

/// The hub's pick of another project goes like a close does.
///
/// - Before any game has served, it goes at once.
/// - Otherwise, with unsaved edits by a fresh status, the prompt asks to save them first. Cancel
///   keeps the project, and Don't Save grants the switch instead of the editor's close.
/// - Closing the editor while the prompt shows is the editor's own close.
/// - Picking the open project opens nothing, and the hub gives way to that project.
#[test]
fn another_project_opens_as_a_close_goes() {
    let other = PathBuf::from("other");
    let mut fresh = Game::new(Some(PathBuf::from(".")), Inspector::remote(CLIENT).link());
    fresh.switch_to(other.clone());
    assert_eq!(fresh.closing, Closing::Kept, "no game has served");
    assert_eq!(fresh.switching.as_ref(), Some(&other));
    let mut cx = Context::seeded(1);
    let status = |unsaved| {
        let scene = scene_status(Some("scenes/arena.ron"), unsaved);
        ("status".to_owned(), scene)
    };
    let prompted = |game: &mut Game, ends: &Ends, cx: &mut Context| {
        game.switch_to(other.clone());
        game.update(cx, Duration::ZERO);
        assert_eq!(methods(ends), ["status"]);
        ends.answer.send(status(true)).expect("sent");
        game.update(cx, Duration::ZERO);
        assert_eq!(game.prompt, Some(Action::Close));
    };
    let (mut game, ends) = serving();
    (game.stopped, game.told) = (true, false);
    game.hub.asked = true;
    game.switch_to(PathBuf::from("."));
    assert!(
        !game.hub.asked && game.closing == Closing::No,
        "the project open"
    );
    prompted(&mut game, &ends, &mut cx);
    let (_, text) = game.asks(&Action::Close);
    assert!(text.contains("the project other opens"), "{text}");
    game.answer(Choice::Cancel);
    assert_eq!((game.closing, game.switching.as_ref()), (Closing::No, None));
    prompted(&mut game, &ends, &mut cx);
    game.answer(Choice::DontSave);
    assert_eq!(game.closing, Closing::Discard);
    assert_eq!(game.switching.as_ref(), Some(&other));

    let (mut game, ends) = serving();
    (game.stopped, game.told) = (true, false);
    prompted(&mut game, &ends, &mut cx);
    let close = Event::CloseRequested;
    assert_eq!(game.event(&mut cx, &close), ControlFlow::Break(()));
    assert_eq!(game.switching, None);
    let (_, text) = game.asks(&Action::Close);
    assert!(text.contains("the editor closes"), "{text}");
    game.answer(Choice::DontSave);
    assert_eq!(game.event(&mut cx, &close), ControlFlow::Continue(()));
}

#[test]
fn status_reports_a_failed_reload_and_a_camera_override_before_the_next_frame() {
    let (mut game, ends) = serving();
    let mut cx = Context::seeded(1);
    game.stopped = true;
    game.view.toolbar.set_world_camera(true);
    game.update(&mut cx, Duration::ZERO);
    assert!(viewports(&ends).is_empty());
    let file = "scenes/main.ron";
    let mut status = scene_status(Some(file), false).expect("scene");
    status["observation"] = json!({
        "run":1,"generation":1,"scene_generation":1,"world":"stopped","ticks":0,
        "scene":file,"revision":"first","guarded":true,"authored":0,"code":0,"viewport":1,
        "reload":{"attempt":1,"path":file,"error":"scene.syntax"}
    });
    let mut report = |game: &mut Game, status: &Value| {
        ends.answer
            .send(("status".to_owned(), Ok(status.clone())))
            .expect("sent");
        game.update(&mut cx, Duration::ZERO);
    };
    report(&mut game, &status);
    assert_eq!(
        game.scene_label().as_deref(),
        Some("main.ron (reload failed)")
    );
    assert_eq!(game.reload_error.as_deref(), Some("scene.syntax"));
    assert_eq!(
        viewports(&ends),
        [ViewportSettings::default()],
        "read the override"
    );
    let camera = gg_api::Viewpoint {
        position: [3.0, 7.0, 5.0],
        rotation: [0.0, 0.0, 0.0, 1.0],
        projection: gg_api::Projection::Orthographic {
            height: 4.0,
            near: -40.0,
            far: 40.0,
        },
    };
    let viewport = json!({
        "viewpoint":camera, "by":{"viewpoint":"agent"}, "revision":1, "run":1
    });
    ends.answer
        .send(("viewport".to_owned(), Ok(viewport)))
        .expect("sent");
    status["observation"]["reload"] = json!({"attempt":2,"path":file});
    report(&mut game, &status);
    assert_eq!(game.scene_label().as_deref(), Some("main.ron"));
    assert_eq!(
        game.view.camera.viewpoint().position.truncate(),
        DVec2::new(3.0, 7.0)
    );
    game.view.asked = Some(7);
    status["observation"]["scene_generation"] = json!(2);
    status["observation"]["generation"] = json!(2);
    report(&mut game, &status);
    assert_eq!(
        game.view.asked, None,
        "old pick discarded on same-file reopen"
    );
    assert_eq!(
        game.view.camera.viewpoint().position.truncate(),
        DVec2::new(3.0, 7.0)
    );
}

/// A viewport's part goes to the game only as the user changes it.
///
/// - It doesn't go as the editor's camera adopts the frames' viewpoints through the game's camera,
///   after the toolbar's switch turned the view there.
/// - Nor as the editor's camera takes another client's viewpoint while that client drives, or
///   settles after.
/// - Nor as the Inspector makes the pick that another client's outline asks for.
///
/// Stopped, a wheel turns the view to the editor's camera from where the frames left it, and the
/// editor camera's viewpoint goes with the grid. The switch back gives both back. A pick of the
/// user's goes as the outline, though the Inspector makes it in the outline's pass.
#[test]
fn the_look_goes_to_the_game_as_the_user_changes_it() {
    let (mut game, ends) = serving();
    // Stopped, so that the wheel is the editor's camera's. The view is through the game's camera
    // by the toolbar's switch, not as at start, because the first frame at start would turn the
    // view.
    (game.stopped, game.told) = (true, false);
    game.view.toolbar.set_world_camera(true);
    let reader = Reader::create(4, 4).expect("memory");
    let mut writer = Writer::open(reader.name()).expect("opened");
    game.reader = Some(reader);
    // A viewpoint at `position`, turned as the editor's camera starts, 4 units tall. Its pivot is
    // off the grid's plane, and the camera settles the pivot onto that plane.
    let orthographic = |position| gg_api::Viewpoint {
        position,
        rotation: [0.0, 0.0, 0.0, 1.0],
        projection: gg_api::Projection::Orthographic {
            height: 4.0,
            near: -40.0,
            far: 40.0,
        },
    };
    let mut frame = |viewpoint, revision| {
        let published = writer.publish([4, 4], 0, SystemTime::now(), viewpoint, revision, |_| {});
        published.expect("published");
    };
    let mut cx = Context::seeded(1);
    let mut update = |game: &mut Game| game.update(&mut cx, Duration::ZERO);
    // The game answers a `viewport` request with `parts`, each set by the client `by` names, at
    // `revision`.
    let answer = |parts: Parts, by: [Option<&str>; 3], revision| {
        let [viewpoint, outline, grid] = by.map(|by| by.map(str::to_owned));
        let state = ViewportState {
            viewpoint: parts.viewpoint,
            outline: parts.outline,
            grid: parts.grid,
            colliders: None,
            view_mode: None,
            skip: None,
            max_fps: None,
            render_scale: None,
            by: By {
                viewpoint,
                outline,
                grid,
                colliders: None,
                view_mode: None,
                skip: None,
                max_fps: None,
                render_scale: None,
            },
            revision,
            run: 1,
            seen: None,
        };
        let answer = ("viewport".to_owned(), Ok(json!(state)));
        ends.answer.send(answer).expect("sent");
    };
    for _ in 0..2 {
        frame(orthographic([1.0, 2.0, 5.0]), 0);
        update(&mut game);
    }
    assert_eq!(viewports(&ends), [], "the frames' viewpoints");
    let wheel = Event::Scroll(Scroll::Lines { x: 0.0, y: 1.0 });
    let _ = game.route(&wheel, &reading([300.0, 200.0]), Some(VIEW));
    update(&mut game);
    let seen = game.view.camera.viewpoint();
    assert_eq!(
        seen.position.truncate(),
        DVec2::new(1.0, 2.0),
        "from the frames'"
    );
    let mine = Parts {
        viewpoint: Some(api_viewpoint(&seen)),
        grid: Some(gg_api::Plane::Xy),
        ..Parts::default()
    };
    let sent = ViewportSettings {
        viewpoint: Some(mine.viewpoint),
        grid: Some(mine.grid),
        ..ViewportSettings::default()
    };
    assert_eq!(viewports(&ends), [sent]);
    // An agent sets the viewpoint and an outline, and a frame draws with them. The editor reads
    // the viewport and takes them.
    answer(mine.clone(), [Some(CLIENT), None, Some(CLIENT)], 1);
    let agents = orthographic([-3.0, 1.0, 4.0]);
    frame(agents, 2);
    // At the update after the one that takes the frame, because an update sends before it takes.
    for _ in 0..2 {
        update(&mut game);
    }
    assert_eq!(viewports(&ends), [ViewportSettings::default()], "a read");
    let x: EntityId = "0123456789abcdef".parse().expect("an ID");
    let outline = Outline {
        ids: vec![x.to_string()],
        color: [0.0, 1.0, 0.0, 1.0],
        width: 3.0,
    };
    let theirs = Parts {
        viewpoint: Some(agents),
        outline: Some(outline.clone()),
        ..mine
    };
    answer(theirs, [Some("agent"), Some("agent"), Some(CLIENT)], 2);
    for _ in 0..3 {
        update(&mut game);
    }
    let seen = game.view.camera.viewpoint();
    assert_eq!(seen.position.truncate(), DVec2::new(-3.0, 1.0), "taken");
    assert_eq!(viewports(&ends), [], "taken, and settled");
    // Back to the game's camera with the toolbar's switch, whose field the test sets.
    game.view.toolbar.set_world_camera(true);
    update(&mut game);
    let back = ViewportSettings {
        viewpoint: Some(None),
        grid: Some(None),
        ..ViewportSettings::default()
    };
    assert_eq!(viewports(&ends), [back]);
    let outlined = Parts {
        outline: Some(outline.clone()),
        ..Parts::default()
    };
    answer(outlined, [None, Some("agent"), None], 3);
    update(&mut game);
    // The Inspector's pass after the agent's outline is taken, with another entity picked
    // before. The pass picks the outline's entity, or unpicks for an ID a read of the game has
    // found gone. Neither is the user's doing. A pick of the user's in the same pass is the
    // user's, and its outline goes.
    let [before, users]: [EntityId; 2] =
        ["fedcba9876543210", "00000000000000ff"].map(|id| id.parse().expect("an ID"));
    let was = Wants {
        picks: vec![before],
        ..game.wants.clone()
    };
    game.wants = was.clone();
    for (picks, sends) in [(vec![x], false), (vec![], false), (vec![users], true)] {
        game.take_viewport(ViewportSettings {
            outline: Some(Some(outline.clone())),
            ..ViewportSettings::default()
        });
        game.changes(Wants {
            picks: picks.clone(),
            ..was.clone()
        });
        let wanted = Parts {
            outline: picks.first().map(|id| Outline {
                ids: vec![id.to_string()],
                color: OUTLINE.to_array(),
                width: OUTLINE_WIDTH,
            }),
            ..Parts::default()
        };
        let sent = sends.then(|| ViewportSettings {
            outline: Some(wanted.outline.clone()),
            ..ViewportSettings::default()
        });
        assert_eq!(game.viewport_sync.ask(&wanted), sent, "{picks:?}");
    }
}

/// The toolbar's switch to the editor's camera sends the camera's viewpoint with the grid.
///
/// The viewpoint is adopted from the frames. It's sent though the camera hasn't moved, because
/// from then on the camera drives the view.
#[test]
fn the_switch_to_the_editors_camera_sends_its_viewpoint() {
    let (mut game, ends) = serving();
    let reader = Reader::create(4, 4).expect("memory");
    let mut writer = Writer::open(reader.name()).expect("opened");
    game.reader = Some(reader);
    let viewpoint = gg_api::Viewpoint {
        position: [1.0, 2.0, 5.0],
        rotation: [0.0, 0.0, 0.0, 1.0],
        projection: gg_api::Projection::Orthographic {
            height: 4.0,
            near: -40.0,
            far: 40.0,
        },
    };
    let published = writer.publish([4, 4], 0, SystemTime::now(), viewpoint, 0, |_| {});
    published.expect("published");
    let mut cx = Context::seeded(1);
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(viewports(&ends), [], "the frame's viewpoint");
    // The switch, whose field the test sets because it can't run `dev_ui`.
    game.view.toolbar.set_world_camera(false);
    game.update(&mut cx, Duration::ZERO);
    let seen = game.view.camera.viewpoint();
    assert_eq!(
        seen.position.truncate(),
        DVec2::new(1.0, 2.0),
        "the frame's"
    );
    let sent = ViewportSettings {
        viewpoint: Some(Some(api_viewpoint(&seen))),
        grid: Some(Some(gg_api::Plane::Xy)),
        ..ViewportSettings::default()
    };
    assert_eq!(viewports(&ends), [sent]);
}

/// Another client's viewpoint turns the view to the editor's camera and sends the toolbar's grid,
/// like the user's turn does.
///
/// Giving the viewpoint back turns the view back and gives the grid back. A grid another client
/// set stays as the view turns.
#[test]
fn the_grid_follows_a_turn_another_clients_viewpoint_makes() {
    let (mut game, ends) = serving();
    let mut cx = Context::seeded(1);
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(viewports(&ends), [], "all the game's own");
    let agents = gg_api::Viewpoint {
        position: [-3.0, 1.0, 4.0],
        rotation: [0.0, 0.0, 0.0, 1.0],
        projection: gg_api::Projection::Orthographic {
            height: 4.0,
            near: -40.0,
            far: 40.0,
        },
    };
    // The game answers a `viewport` request of `viewpoint` and `grid` at `revision`, each set by
    // the client `by` names. Returns the `viewport` requests the editor asks for in the update that
    // takes the answer.
    let mut answer = |viewpoint, grid, by: [Option<&str>; 2], revision| {
        let [viewpoint_by, grid_by] = by.map(|by| by.map(str::to_owned));
        let state = ViewportState {
            viewpoint,
            outline: None,
            grid,
            colliders: None,
            view_mode: None,
            skip: None,
            max_fps: None,
            render_scale: None,
            by: By {
                viewpoint: viewpoint_by,
                outline: None,
                grid: grid_by,
                colliders: None,
                view_mode: None,
                skip: None,
                max_fps: None,
                render_scale: None,
            },
            revision,
            run: 1,
            seen: None,
        };
        let answer = ("viewport".to_owned(), Ok(json!(state)));
        ends.answer.send(answer).expect("sent");
        game.update(&mut cx, Duration::ZERO);
        viewports(&ends)
    };
    let grid = |grid| ViewportSettings {
        grid: Some(grid),
        ..ViewportSettings::default()
    };
    let (xy, xz) = (gg_api::Plane::Xy, gg_api::Plane::Xz);
    let agent = Some("agent");
    let sent = answer(Some(agents), None, [agent, None], 1);
    assert_eq!(sent, [grid(Some(xy))], "the toolbar's");
    let sent = answer(Some(agents), Some(xy), [agent, Some(CLIENT)], 2);
    assert_eq!(sent, []);
    let sent = answer(None, Some(xy), [None, Some(CLIENT)], 3);
    assert_eq!(sent, [grid(None)], "given back");
    assert_eq!(answer(None, None, [None, None], 4), []);
    let sent = answer(Some(agents), Some(xz), [agent, agent], 5);
    assert_eq!(sent, [], "the agent's grid");
    let sent = answer(None, Some(xz), [None, agent], 6);
    assert_eq!(sent, [], "the agent's grid stays");
}

/// The passes the toolbar's list leaves out go to the game as the user ticks them.
///
/// They go as null once all are drawn again. The passes another client leaves out, or gives back,
/// set the list.
#[test]
fn the_passes_left_out_go_to_the_game_and_are_taken_from_other_clients() {
    use gg_api::Pass;

    let (mut game, ends) = serving();
    let mut cx = Context::seeded(1);
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(viewports(&ends), [], "all the game's own");
    // The game answers a look at `revision` whose passes left out are `skip`, set by `by`.
    // Returns the `viewport` requests the editor asks for in the update that takes the answer.
    let answer = |game: &mut Game, cx: &mut Context, skip, by: Option<&str>, revision| {
        let state = ViewportState {
            viewpoint: None,
            outline: None,
            grid: None,
            colliders: None,
            view_mode: None,
            skip,
            max_fps: None,
            render_scale: None,
            by: By {
                skip: by.map(str::to_owned),
                ..By::default()
            },
            revision,
            run: 1,
            seen: None,
        };
        let answer = ("viewport".to_owned(), Ok(json!(state)));
        ends.answer.send(answer).expect("sent");
        game.update(cx, Duration::ZERO);
        viewports(&ends)
    };
    let skips = |skip| ViewportSettings {
        skip: Some(skip),
        ..ViewportSettings::default()
    };
    // The list's ticks, whose field the test sets because it can't run `dev_ui`.
    game.view.toolbar.skip = vec![Pass::Reflections];
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(viewports(&ends), [skips(Some(vec![Pass::Reflections]))]);
    let mine = Some(vec![Pass::Reflections]);
    assert_eq!(answer(&mut game, &mut cx, mine, Some(CLIENT), 1), []);
    let theirs = vec![Pass::Shadows, Pass::Fog];
    let sent = answer(&mut game, &mut cx, Some(theirs.clone()), Some("agent"), 2);
    assert_eq!(
        (sent, &game.view.toolbar.skip),
        (vec![], &theirs),
        "the agent's"
    );
    let sent = answer(&mut game, &mut cx, None, None, 3);
    assert_eq!(sent, [], "given back");
    assert_eq!(game.view.toolbar.skip, [], "all drawn again");
    game.view.toolbar.skip = vec![Pass::Lens];
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(viewports(&ends), [skips(Some(vec![Pass::Lens]))]);
    let mine = Some(vec![Pass::Lens]);
    assert_eq!(answer(&mut game, &mut cx, mine, Some(CLIENT), 4), []);
    game.view.toolbar.skip.clear();
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(viewports(&ends), [skips(None)], "the user's null");
}

/// The settings' frame rate limit caps the game.
///
/// The cap goes to the game as the user sets it, null as they turn it off, and again to a game
/// served anew. A cap another client sets shows in the settings.
#[test]
fn the_settings_frame_rate_limit_caps_the_game() {
    let (mut game, ends) = serving();
    let mut cx = Context::seeded(1);
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(viewports(&ends), [], "all the game's own");
    // The game answers a look at `revision` capped at `max_fps`, set by `by`. Returns the looks
    // the editor asks for in the update that takes the answer.
    let answer = |game: &mut Game, cx: &mut Context, max_fps, by: Option<&str>, revision| {
        let state = ViewportState {
            viewpoint: None,
            outline: None,
            grid: None,
            colliders: None,
            view_mode: None,
            skip: None,
            max_fps,
            render_scale: None,
            by: By {
                max_fps: by.map(str::to_owned),
                ..By::default()
            },
            revision,
            run: 1,
            seen: None,
        };
        let answer = ("viewport".to_owned(), Ok(json!(state)));
        ends.answer.send(answer).expect("sent");
        game.update(cx, Duration::ZERO);
        viewports(&ends)
    };
    let caps = |max_fps| ViewportSettings {
        max_fps: Some(max_fps),
        ..ViewportSettings::default()
    };
    let (thirty, five) = (NonZeroU32::new(30), NonZeroU32::new(5));
    // The settings' choice, which the test sets because it can't run `dev_ui`.
    cx.set_game_max_fps(thirty);
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(viewports(&ends), [caps(thirty)]);
    assert_eq!(answer(&mut game, &mut cx, thirty, Some(CLIENT), 1), []);
    let sent = answer(&mut game, &mut cx, five, Some("agent"), 2);
    assert_eq!((sent, cx.game_max_fps()), (vec![], five), "the agent's");
    cx.set_game_max_fps(None);
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(viewports(&ends), [caps(None)], "the user's null");
    assert_eq!(answer(&mut game, &mut cx, None, None, 3), []);
    cx.set_game_max_fps(thirty);
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(viewports(&ends), [caps(thirty)]);
    assert_eq!(answer(&mut game, &mut cx, thirty, Some(CLIENT), 4), []);
    // As a game serves anew.
    game.viewport_sync.reset();
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(viewports(&ends), [caps(thirty)], "served anew");
}

/// The settings' game render scale scales the game.
///
/// The scale goes to the game as the user sets it, null as they go back to the game's own, and
/// again to a game served anew. A scale another client sets shows in the settings.
#[test]
fn the_settings_game_render_scale_scales_the_game() {
    let (mut game, ends) = serving();
    let mut cx = Context::seeded(1);
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(viewports(&ends), [], "all the game's own");
    // The game answers a look at `revision` scaled to `render_scale`, set by `by`. Returns the
    // `viewport` requests the editor asks for in the update that takes the answer.
    let answer = |game: &mut Game, cx: &mut Context, render_scale, by: Option<&str>, revision| {
        let state = ViewportState {
            viewpoint: None,
            outline: None,
            grid: None,
            colliders: None,
            view_mode: None,
            skip: None,
            max_fps: None,
            render_scale,
            by: By {
                render_scale: by.map(str::to_owned),
                ..By::default()
            },
            revision,
            run: 1,
            seen: None,
        };
        let answer = ("viewport".to_owned(), Ok(json!(state)));
        ends.answer.send(answer).expect("sent");
        game.update(cx, Duration::ZERO);
        viewports(&ends)
    };
    let scales = |render_scale| ViewportSettings {
        render_scale: Some(render_scale),
        ..ViewportSettings::default()
    };
    let (half, quarter) = (Some(0.5), Some(0.25));
    // The settings' choice, which the test sets because it can't run `dev_ui`.
    cx.set_game_render_scale(half);
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(viewports(&ends), [scales(half)]);
    assert_eq!(answer(&mut game, &mut cx, half, Some(CLIENT), 1), []);
    let sent = answer(&mut game, &mut cx, quarter, Some("agent"), 2);
    assert_eq!(
        (sent, cx.game_render_scale()),
        (vec![], quarter),
        "the agent's"
    );
    cx.set_game_render_scale(None);
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(viewports(&ends), [scales(None)], "the user's null");
    assert_eq!(answer(&mut game, &mut cx, None, None, 3), []);
    cx.set_game_render_scale(half);
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(viewports(&ends), [scales(half)]);
    assert_eq!(answer(&mut game, &mut cx, half, Some(CLIENT), 4), []);
    // As a game serves anew.
    game.viewport_sync.reset();
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(viewports(&ends), [scales(half)], "served anew");
}

/// A Pixel press asks the game for a reading of its pixel, in the view's pixels.
///
/// The press is taken from the camera. The answer fills the numbers beside the pixel. An answer
/// to a reading that another replaced is dropped. Escape, or another tool, closes the numbers.
#[test]
fn a_reading_is_asked_and_its_numbers_shown_until_escape_or_another_tool() {
    let (mut game, ends) = serving();
    let mut cx = Context::seeded(1);
    game.update(&mut cx, Duration::ZERO);
    // Through the editor's camera, as in Simulate, the tools take the view's input.
    game.view.toolbar.set_world_camera(false);
    game.view.toolbar.tool = Tool::Pixel;
    // [`VIEW`]'s top left is at (100, 50).
    let (at, in_game) = ([300.0, 200.0], [200.0, 150.0]);
    let press = Event::MouseButton {
        button: MouseButton::Left,
        pressed: true,
    };
    let pixels_read = |game: &mut Game| {
        let routed = game.route(&press, &reading(at), Some(VIEW));
        assert_eq!(routed, ControlFlow::Break(()), "the camera's not");
        let asked: Vec<_> = ends.pixel_asks.try_iter().collect();
        let [(ticket, pixel)] = asked[..] else {
            panic!("one reading asked: {asked:?}");
        };
        assert_eq!(pixel, in_game);
        ticket
    };
    let first = pixels_read(&mut game);
    let waiting = game.pixel_reading.as_ref().expect("pixel_reading");
    assert_eq!((waiting.at, waiting.answer.is_none()), (at, true));
    let second = pixels_read(&mut game);
    let answer = |ticket| (ticket, Ok(crate::tests::pixel(in_game)));
    ends.read.send(answer(first)).expect("sent");
    game.update(&mut cx, Duration::ZERO);
    let pixel_reading = game.pixel_reading.as_ref().expect("pixel_reading");
    assert!(pixel_reading.answer.is_none(), "the first's dropped");
    ends.read.send(answer(second)).expect("sent");
    game.update(&mut cx, Duration::ZERO);
    let pixel_reading = game.pixel_reading.as_ref().expect("pixel_reading");
    let shown = pixel_reading
        .answer
        .as_ref()
        .and_then(|answer| answer.as_ref().ok());
    assert_eq!(shown, Some(&crate::tests::pixel(in_game)));
    let escape = Event::Key {
        key: Key::Escape,
        pressed: true,
        repeat: false,
    };
    let _ = game.route(&escape, &reading(at), Some(VIEW));
    assert!(game.pixel_reading.is_none(), "closed by Escape");
    pixels_read(&mut game);
    game.view.toolbar.tool = Tool::Select;
    game.update(&mut cx, Duration::ZERO);
    assert!(game.pixel_reading.is_none(), "closed by another tool");
}

/// The images the game's frame makes are asked for as the list of what the view shows opens.
///
/// They're listed as the game answers. A refusal, such as an older game's, says why in their
/// place.
#[test]
fn the_images_are_asked_for_as_the_list_opens_and_listed() {
    use gg_api::{FrameImage, ImageKind};

    let (mut game, ends) = serving();
    let mut cx = Context::seeded(1);
    game.update(&mut cx, Duration::ZERO);
    let asked = |ends: &Ends| methods(ends).iter().filter(|m| *m == "images").count();
    assert_eq!(asked(&ends), 0, "not before the list opens");
    // The list's opening, whose field the test sets because it can't run `dev_ui`.
    game.view.toolbar.ask_images = true;
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(asked(&ends), 1, "as it opens");
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(asked(&ends), 0, "once");
    let depth = FrameImage {
        name: "view depth".to_owned(),
        kind: ImageKind::Depth,
        size: [64, 32],
    };
    let listed = json!({ "images": [depth.clone()] });
    ends.answer
        .send(("images".to_owned(), Ok(listed)))
        .expect("sent");
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(game.view.toolbar.images, [depth]);
    let refused = Failure::new(
        gg_api::codes::API_UNKNOWN_METHOD,
        "there's no method `images`",
    );
    ends.answer
        .send(("images".to_owned(), Err(refused)))
        .expect("sent");
    game.update(&mut cx, Duration::ZERO);
    let why = "[api.unknown_method] there's no method `images`";
    assert_eq!(game.view.toolbar.images_refused.as_deref(), Some(why));
}

/// A view framing the play area gives the game the cursor in the frame's pixels.
///
/// Cmd+scroll (Ctrl+scroll off macOS) zooms about the cursor instead of reaching the game. The
/// frame's middle stays put across while the frame is narrower than the view.
#[test]
fn a_framed_view_converts_the_cursor_and_zooms_for_command_scroll() {
    let (mut game, _ends) = serving();
    assert!(game.through(), "in Play");
    assert_eq!(
        game.framed(VIEW.size, SCALE),
        None,
        "until the game says its window's size"
    );
    game.window = Some([1280, 720]);
    // [`VIEW`] is 800 by 600 at (100, 50): the window fits at 0.625 pixels a point.
    let placed = game.framed(VIEW.size, SCALE).expect("framed");
    assert_eq!(
        (placed.at, placed.shown, placed.size),
        ([0, 75], [800, 450], [800, 450])
    );
    (game.placed, game.size) = (Some(placed), Some(placed.size));
    let at = [300.0, 200.0];
    let moved = Event::CursorMoved { x: at[0], y: at[1] };
    let _ = game.route(&moved, &reading(at), Some(VIEW));
    assert_eq!(game.input.last(), Some(&InputEvent::Cursor([200.0, 75.0])));
    let queued = game.input.len();
    let wheel = Event::Scroll(Scroll::Lines { x: 0.0, y: 1.0 });
    let mut command = reading(at);
    command.command = true;
    assert_eq!(
        game.route(&wheel, &command, Some(VIEW)),
        ControlFlow::Break(())
    );
    assert_eq!(
        game.input.len(),
        queued,
        "the game doesn't get the zoom's scroll"
    );
    assert!(!game.zoom.fits());
    let zoomed = game.placed.expect("framed");
    assert_eq!(
        (zoomed.at, zoomed.shown, zoomed.size),
        ([-20, 52], [880, 495], [880, 495])
    );
    // A plain scroll is the game's.
    let _ = game.route(&wheel, &reading(at), Some(VIEW));
    assert_eq!(game.input.len(), queued + 1);
    // Through the editor's camera, the view isn't framed.
    game.view.toolbar.set_world_camera(false);
    assert_eq!(game.framed(VIEW.size, SCALE), None);
}

/// Queued cursor moves replace each other while the game hasn't answered the last `input`.
///
/// That happens when a script stopped the game. The presses between the moves are kept in order,
/// so the queue grows only with presses.
#[test]
fn the_cursors_moves_queued_for_the_game_take_each_others_places() {
    let (mut game, _ends) = serving();
    game.inputting = true;
    let at = |i: u32| [101.0 + f64::from(i % 400), 60.0];
    let w = Event::Key {
        key: Key::KeyW,
        pressed: true,
        repeat: false,
    };
    for i in 0..1_000 {
        if i == 500 {
            let _ = game.route(&w, &reading(at(i)), Some(VIEW));
        }
        let [x, y] = at(i);
        let moved = Event::CursorMoved { x, y };
        let _ = game.route(&moved, &reading(at(i)), Some(VIEW));
    }
    let w_down = InputEvent::Key {
        key: "KeyW".to_owned(),
        pressed: true,
        repeat: false,
    };
    let in_game = |at: [f64; 2]| InputEvent::Cursor(Placing::unscaled(VIEW.origin).at(at));
    assert_eq!(game.input, [in_game(at(499)), w_down, in_game(at(999))]);
}

/// A game asking for the cursor grabbed has the editor grab its own cursor in Play.
///
/// The grab holds through Escape, which the game gets, such as for its menu. Simulate lets go. Raw
/// motion queued for the game adds up.
#[test]
fn a_games_grab_holds_the_editors_cursor_in_play_through_escape() {
    let (mut game, _ends) = serving();
    let reader = Reader::create(4, 4).expect("memory");
    let writer = Writer::open(reader.name()).expect("opened");
    game.reader = Some(reader);
    let mut cx = Context::seeded(1);
    game.update(&mut cx, Duration::ZERO);
    assert!(!cx.cursor_grabbed(), "before the game asks");
    writer.set_cursor_grabbed(true);
    game.update(&mut cx, Duration::ZERO);
    assert!(cx.cursor_grabbed());
    // As while the game hasn't answered the last `input`, so that what's queued stays.
    game.inputting = true;
    let at = reading([300.0, 200.0]);
    for (x, y) in [(2.0, 1.0), (-0.5, 3.0)] {
        let _ = game.route(&Event::MouseMotion { x, y }, &at, Some(VIEW));
    }
    let escape = Event::Key {
        key: Key::Escape,
        pressed: true,
        repeat: false,
    };
    let _ = game.route(&escape, &at, Some(VIEW));
    game.update(&mut cx, Duration::ZERO);
    assert!(cx.cursor_grabbed(), "held through Escape");
    let escaped = InputEvent::Key {
        key: "Escape".to_owned(),
        pressed: true,
        repeat: false,
    };
    assert_eq!(game.input, [InputEvent::Motion([1.5, 4.0]), escaped]);
    game.view.toolbar.set_world_camera(false);
    game.update(&mut cx, Duration::ZERO);
    assert!(!cx.cursor_grabbed(), "Simulate lets go");
}

/// Shift+F1 lets go of the cursor in Play, though the game asks, until a press in the view. The
/// game never gets F1's press.
#[test]
fn shift_f1_lets_go_of_the_cursor_unseen_by_the_game() {
    let (mut game, _ends) = serving();
    let reader = Reader::create(4, 4).expect("memory");
    Writer::open(reader.name())
        .expect("opened")
        .set_cursor_grabbed(true);
    game.reader = Some(reader);
    game.inputting = true;
    let mut cx = Context::seeded(1);
    game.update(&mut cx, Duration::ZERO);
    assert!(cx.cursor_grabbed(), "the game asks");
    let shifted = Reading {
        shift: true,
        ..reading([300.0, 200.0])
    };
    let f1 = Event::Key {
        key: Key::F1,
        pressed: true,
        repeat: false,
    };
    let _ = game.route(&f1, &reading([300.0, 200.0]), Some(VIEW));
    game.update(&mut cx, Duration::ZERO);
    assert!(cx.cursor_grabbed(), "F1 alone is the game's");
    game.input.clear();
    let _ = game.route(&f1, &shifted, Some(VIEW));
    game.update(&mut cx, Duration::ZERO);
    assert!(!cx.cursor_grabbed(), "let go at Shift+F1");
    assert_eq!(game.input, [], "the game never got it");
    let press = Event::MouseButton {
        button: MouseButton::Left,
        pressed: true,
    };
    let _ = game.route(&press, &shifted, Some(VIEW));
    game.update(&mut cx, Duration::ZERO);
    assert!(cx.cursor_grabbed(), "grabbed again at a press in the view");
}

/// Play gives the view the keys its click took, like Resume in Play does. Pause doesn't.
///
/// The editor grabs the cursor only for a game that asks, after Escape or not. Play and Resume in
/// Play grab again what Shift+F1 let go of. Simulate and Stop let go.
#[test]
fn play_gives_the_view_the_keys_and_grabs_only_for_a_game_that_asks() {
    let (mut game, ends) = serving();
    let reader = Reader::create(4, 4).expect("memory");
    let writer = Writer::open(reader.name()).expect("opened");
    game.reader = Some(reader);
    let mut cx = Context::seeded(1);
    let mut grabbed = |game: &mut Game| {
        game.update(&mut cx, Duration::ZERO);
        cx.cursor_grabbed()
    };
    game.stopped = true;
    assert!(game.click(overlay::Clicked::To(Mode::Play)), "Play's keys");
    let played = ("play".to_owned(), status(false, false));
    ends.answer.send(played).expect("sent");
    let at = Reading {
        shift: true,
        ..reading([300.0, 200.0])
    };
    let key = |key| Event::Key {
        key,
        pressed: true,
        repeat: false,
    };
    let _ = game.route(&key(Key::Escape), &at, Some(VIEW));
    assert!(!grabbed(&mut game), "a game that doesn't ask, after Escape");
    writer.set_cursor_grabbed(true);
    assert!(grabbed(&mut game), "one that asks");
    let _ = game.route(&key(Key::F1), &at, Some(VIEW));
    assert!(!grabbed(&mut game), "let go at Shift+F1");
    assert!(!game.click(overlay::Clicked::Pause), "Pause's keys");
    assert!(!grabbed(&mut game), "Pause");
    assert!(game.click(overlay::Clicked::Resume), "Resume's keys");
    assert!(grabbed(&mut game), "Resume in Play");
    let _ = game.route(&key(Key::F1), &at, Some(VIEW));
    game.click(overlay::Clicked::To(Mode::Play));
    assert!(grabbed(&mut game), "Play");
    game.click(overlay::Clicked::To(Mode::Simulate));
    assert!(!grabbed(&mut game), "Simulate");
    game.click(overlay::Clicked::To(Mode::Play));
    assert!(grabbed(&mut game), "Play from Simulate");
    game.click(overlay::Clicked::To(Mode::Edit));
    assert!(!grabbed(&mut game), "Stop");
}

/// Through the editor's camera, the editor grabs the cursor while the camera looks about.
///
/// The grab lasts from the right button's press in the view to its release. The editor doesn't
/// grab while the camera pans.
#[test]
fn the_editors_camera_grabs_the_cursor_while_it_looks_about() {
    let (mut game, _ends) = serving();
    // Simulate, whose view's input is the editor's camera's.
    game.view.toolbar.set_world_camera(false);
    game.view.camera.perspective = true;
    let mut cx = Context::seeded(1);
    let at = reading([300.0, 200.0]);
    let button = |button, pressed| Event::MouseButton { button, pressed };
    for (pressed, grabbed) in [(true, true), (false, false)] {
        let _ = game.route(&button(MouseButton::Right, pressed), &at, Some(VIEW));
        game.update(&mut cx, Duration::ZERO);
        assert_eq!(cx.cursor_grabbed(), grabbed, "right pressed: {pressed}");
    }
    let _ = game.route(&button(MouseButton::Middle, true), &at, Some(VIEW));
    game.update(&mut cx, Duration::ZERO);
    assert_eq!(game.view.camera.moving(), Some(Move::Pan));
    assert!(!cx.cursor_grabbed(), "panning");
}

#[test]
fn the_views_input_reaches_the_game_in_the_views_pixels() {
    let origin = [10, 20];
    let key = Event::Key {
        key: Key::KeyW,
        pressed: true,
        repeat: false,
    };
    let moved = Event::CursorMoved { x: 15.5, y: 20.0 };
    let wheel = Event::Scroll(Scroll::Lines { x: 0.0, y: -1.0 });
    let forwarded: Vec<_> = [
        key,
        moved,
        wheel,
        Event::Resized {
            width: 1,
            height: 1,
        },
    ]
    .iter()
    .filter_map(|event| forwarded(event, Placing::unscaled(origin)))
    .collect();
    let expected = [
        InputEvent::Key {
            key: "KeyW".to_owned(),
            pressed: true,
            repeat: false,
        },
        InputEvent::Cursor([5.5, 0.0]),
        InputEvent::Scroll(gg_api::Scroll::Lines([0.0, -1.0])),
    ];
    assert_eq!(
        forwarded, expected,
        "the window's own events stay the editor's"
    );
}

#[test]
fn gg_runs_events_say_how_the_run_goes_and_reach_the_logs() {
    let mut game = Game::new(Some(PathBuf::from(".")), Inspector::remote(CLIENT).link());
    let send = game.send.take().expect("not started");
    let failed = json!({"code": "gg.build", "message": "error[E0308]: mismatched types"});
    let running = json!({"code": "gg.running", "message": "another `gg run` runs shards"});
    let lines = [
        Line::Out(json!({"event": "started", "pid": 7}).to_string()),
        Line::Out(json!({"event": "rebuild_failed", "error": failed}).to_string()),
        Line::Err("   1.000  WARN  engine  Something".to_owned()),
        Line::Err(json!({ "error": running }).to_string()),
    ];
    for line in lines {
        send.send(line).expect("sent");
    }
    game.take_lines();
    let levels: Vec<_> = game.logs.iter().map(|logged| logged.level).collect();
    assert_eq!(
        levels,
        [Level::Info, Level::Error, Level::Warn, Level::Error]
    );
    assert!(
        game.logs[1].text.contains("mismatched types"),
        "rustc's errors show"
    );
    assert_eq!(
        game.run_state,
        RunState::Ended("[gg.running] another `gg run` runs shards".to_owned())
    );
}

/// The Logs panel lays out only the rows in view, a row per line.
///
/// The panel holds its most, and the oldest go. It fills with the latest lines in order, entries
/// of several lines among them, with the last line at its bottom.
#[test]
fn the_logs_lay_out_only_the_rows_in_view_and_show_the_latest() {
    let mut game = Game::new(Some(PathBuf::from(".")), Inspector::remote(CLIENT).link());
    // An entry of one to three lines, each line its own text. The entry before the last has more
    // lines than the panel holds, so that the panel's top row is inside an entry.
    let logged = LOGGED + 1000;
    let entry = |at: usize| {
        let lines = if at == logged - 2 { 40 } else { at % 3 + 1 };
        (0..lines).map(move |line| format!("{at}.{line}"))
    };
    for at in 0..logged {
        game.log(Level::Info, entry(at).collect::<Vec<_>>().join("\n"));
    }
    let lines: Vec<String> = (0..logged).flat_map(entry).collect();
    let ctx = egui::Context::default();
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 400.0));
    let panel = egui::Rect::from_min_max(egui::pos2(0.0, 100.0), egui::pos2(400.0, 300.0));
    let frame = || {
        let input = egui::RawInput {
            screen_rect: Some(screen),
            ..egui::RawInput::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            let builder = egui::UiBuilder::new().max_rect(panel);
            ui.scope_builder(builder, |ui| show_logs(ui, &game.logs));
        });
        output.textures_delta.clear();
        output.shapes
    };
    // The first frame finds how tall its rows are. The second scrolls to the rows' bottom. The
    // third lays out only what the second did.
    frame();
    frame();
    let mut shown = texts(&frame());
    shown.sort_by(|(_, a), (_, b)| a.top().total_cmp(&b.top()));
    assert!(shown.len() > 10, "{shown:?}");
    let laid_out = ctx.fonts(|fonts| fonts.num_galleys_in_cache());
    assert!(laid_out <= 4 * shown.len(), "{laid_out} laid out");
    let texts: Vec<_> = shown.iter().map(|(text, _)| text.as_str()).collect();
    assert_eq!(texts, lines[lines.len() - shown.len()..]);
    let pitch = shown[1].1.top() - shown[0].1.top();
    let (top, bottom) = (shown[0].1.top(), shown[shown.len() - 1].1.bottom());
    assert!(top < panel.top() + pitch && bottom > panel.bottom() - pitch);
}

#[test]
fn a_build_says_where_it_has_come_to_in_the_title_bar() {
    let mut game = Game::new(Some(PathBuf::from(".")), Inspector::remote(CLIENT).link());
    let send = game.send.take().expect("not started");
    assert_eq!(game.label(), "Building…");
    let building = |mut event: Value| {
        event["event"] = json!("building");
        event
    };
    let events = [
        (
            building(json!({"stage": "starting", "crates": 293})),
            "Building… starting",
        ),
        (
            building(
                json!({"stage": "compiling", "compiled": 212, "crates": 293, "crate": "gg_engine"}),
            ),
            "Building… 212 of 293 crates",
        ),
        (building(json!({"stage": "linking"})), "Building… linking"),
        (
            json!({"event": "built", "build_ms": 14580}),
            "Building… linking",
        ),
        (json!({"event": "started", "pid": 7}), "Starting…"),
        (
            json!({"event": "rebuilding", "file": "src/main.rs"}),
            "Rebuilding…",
        ),
        (
            building(json!({"stage": "extracting_assets"})),
            "Rebuilding… extracting assets",
        ),
    ];
    let count = events.len();
    for (event, label) in events {
        send.send(Line::Out(event.to_string())).expect("sent");
        game.take_lines();
        assert_eq!(game.label(), label, "after {event}");
    }
    assert_eq!(game.logs.len(), count, "each reaches the Logs too");
}

/// The game's events reach the Logs as they're read, at their level, with code, message and fields.
///
/// Where and when they were logged doesn't show. `gg run`'s notes of a failed patch don't reach the
/// Logs, because `gg run`'s own events show the failed patch.
#[test]
fn the_games_events_reach_the_logs_with_their_codes_and_fields() {
    let mut game = Game::new(Some(PathBuf::from(".")), Inspector::remote(CLIENT).link());
    let (asks, _) = mpsc::channel();
    let (_, answers) = mpsc::channel();
    let (log, logged) = mpsc::channel();
    let (picks, _) = mpsc::channel();
    let (_, picked) = mpsc::channel();
    let (pixel_asks, _) = mpsc::channel();
    let (_, pixels_read) = mpsc::channel();
    game.talker = Some(Talker {
        asks,
        answers,
        logged,
        picks,
        picked,
        pixel_asks,
        pixels_read,
    });
    let warned = r#"{"timestamp":"2026-10-30T12:00:00.000000Z","level":"WARN",
            "code":"asset.missing","path":"assets/hero sprite.png","tries":2,"empty":"",
            "message":"Can't load the texture","target":"shards",
            "filename":"games/shards/src/main.rs","line_number":40,"threadName":"main"}"#;
    let traced = r#"{"timestamp":"2026-10-30T12:00:00.000001Z","level":"TRACE",
            "message":"A tick","target":"gg_engine::main_loop","spans":[{"name":"tick"}],
            "threadName":"main"}"#;
    let failed = r#"{"level":"WARN","code":"gg.patch_failed","client":"gg",
            "message":"A patch of src/main.rs failed"}"#;
    let attached = r#"{"level":"WARN","code":"gg.attach_changed","client":"gg",
            "message":"A patch changed a layer's attach"}"#;
    let events = [warned, traced, failed, attached];
    let events = events.map(|line| serde_json::from_str(line).expect("JSON"));
    log.send(events.to_vec()).expect("sent");
    log.send(Vec::new()).expect("sent");
    game.take_logged();
    let logs: Vec<_> = (game.logs.iter())
        .map(|logged| (logged.level, logged.text.as_str()))
        .collect();
    let expected = [
        (
            Level::Warn,
            r#"[asset.missing] Can't load the texture  empty="" path="assets/hero sprite.png" tries=2"#,
        ),
        (Level::Debug, "A tick"),
        (
            Level::Warn,
            "[gg.attach_changed] A patch changed a layer's attach  client=gg",
        ),
    ];
    assert_eq!(logs, expected);
}

/// Dropped game log events (`read.missed > 0`) prepend a warning entry in the Logs panel.
#[test]
fn missed_log_events_surface_a_warning_in_the_logs() {
    use gg_api::LogEvents;
    use serde_json::value::RawValue;

    let mut game = Game::new(Some(PathBuf::from(".")), Inspector::remote(CLIENT).link());
    let (asks, _) = mpsc::channel();
    let (_, answers) = mpsc::channel();
    let (log, logged) = mpsc::channel();
    let (picks, _) = mpsc::channel();
    let (_, picked) = mpsc::channel();
    let (pixel_asks, _) = mpsc::channel();
    let (_, pixels_read) = mpsc::channel();
    game.talker = Some(Talker {
        asks,
        answers,
        logged,
        picks,
        picked,
        pixel_asks,
        pixels_read,
    });
    let raw = RawValue::from_string(r#"{"level":"INFO","message":"Back online"}"#.to_owned())
        .expect("valid JSON");
    let read = LogEvents {
        run: 1,
        next: 10,
        end: 10,
        missed: 4,
        events: vec![raw],
    };
    log.send(super::run::read_events(&read)).expect("sent");
    game.take_logged();
    let logs: Vec<_> = (game.logs.iter())
        .map(|logged| (logged.level, logged.text.as_str()))
        .collect();
    assert_eq!(
        logs,
        [
            (
                Level::Warn,
                "[editor.logs_missed] Missed 4 log events (dropped or too long to keep)  missed=4",
            ),
            (Level::Info, "Back online"),
        ]
    );
}

/// A primary-button drag from `from` to `to`, an event a frame.
///
/// The pointer goes past a click's reach the frame after the press, then to `to`, then lets go.
fn drag(from: egui::Pos2, to: egui::Pos2) -> Vec<egui::Event> {
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    vec![
        egui::Event::PointerMoved(from),
        button(from, true),
        egui::Event::PointerMoved(from + egui::vec2(12.0, 0.0)),
        egui::Event::PointerMoved(to),
        egui::Event::PointerMoved(to + egui::vec2(1.0, 1.0)),
        button(to + egui::vec2(1.0, 1.0), false),
    ]
}

/// A texture dragged from the Assets panel outlines the view while it's held over the view.
///
/// The outline lasts until the texture is let go there. That asks for a pick at that point, in the
/// view's pixels. A texture let go elsewhere asks nothing. Nor does a file that isn't a texture or
/// a model, because it doesn't drag.
#[test]
fn a_texture_dragged_from_the_assets_panel_is_let_go_on_the_view() {
    let scratch = Scratch::new("dragged");
    for file in ["stone.png", "notes.txt"] {
        fs::write(scratch.0.join(file), "").expect("written");
    }
    let (mut game, ends) = serving();
    game.folders = Some(folders(&scratch.0));
    let mut assets = Assets::new(scratch.0.clone());
    assets.wait_for_scan();
    game.assets = Some(assets);
    let ctx = egui::Context::default();
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 400.0));
    let (panel, view) = screen.split_left_right_at_x(400.0);
    let place = Viewport {
        origin: [400, 0],
        size: [400, 400],
    };
    // A frame of the panel beside a view that senses presses as the dock's does.
    let frame = |game: &mut Game, event: Option<egui::Event>| {
        let input = egui::RawInput {
            screen_rect: Some(screen),
            events: event.into_iter().collect(),
            ..egui::RawInput::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            let sense = egui::Sense::CLICK | egui::Sense::DRAG;
            let response = ui.interact(view, egui::Id::unique("test view"), sense);
            if let Some(assets) = &mut game.assets {
                let builder = egui::UiBuilder::new().max_rect(panel);
                ui.scope_builder(builder, |ui| assets.show(ui, &mut Heard::default()));
            }
            game.take_drop(ui.ctx(), &response, Some(place), 1.0);
        });
        output.textures_delta.clear();
        output.shapes
    };
    // The drag from `from` to `to`, and whether each of its frames outlined the view.
    let drop = |game: &mut Game, from: egui::Rect, to| {
        let frames = drag(from.center(), to).into_iter();
        let shapes = frames.map(|event| frame(game, Some(event)));
        let outlined = |shapes: Vec<egui::epaint::ClippedShape>| {
            let outline = |shape: &_| matches!(shape, egui::Shape::Rect(r) if r.rect == view);
            shapes.iter().any(|clipped| outline(&clipped.shape))
        };
        shapes.map(outlined).collect::<Vec<bool>>()
    };
    frame(&mut game, None);
    let shown = texts(&frame(&mut game, None));
    let (stone, notes) = (find(&shown, "stone.png"), find(&shown, "notes.txt"));
    let elsewhere = egui::pos2(200.0, 350.0);
    for (from, to) in [(notes, view.center()), (stone, elsewhere)] {
        assert_eq!(drop(&mut game, from, to), [false; 6]);
        assert!(ends.picks.try_recv().is_err());
    }
    // Outlined once it's over the view, until it's let go.
    let outlined = drop(&mut game, stone, view.center());
    assert_eq!(outlined, [false, false, false, true, true, true]);
    let (ticket, at, _) = ends.picks.try_recv().expect("a pick");
    // Let go a pixel right of and below the view's middle, (600, 200).
    assert_eq!(at, [201.0, 201.0]);
    assert_eq!(game.dropping.map(|dropping| dropping.ticket), Some(ticket));
}

/// A texture let go over the view asks for a pick there.
///
/// The entity found is picked. Its sprite's texture is set through the link, as an edit of its
/// own. The texture is set by its ID from its ID file or, without one, by its path from the asset
/// root. Where no entity draws, nothing is set and the Logs say so. Of two let go before an
/// answer, only the latest is set.
#[test]
fn a_texture_let_go_on_the_view_sets_the_texture_of_the_sprite_there() {
    let scratch = Scratch::new("texture-let-go");
    let textures = scratch.0.join("textures");
    fs::create_dir(&textures).expect("made");
    for file in ["stone.png", "new.png"] {
        fs::write(textures.join(file), "").expect("written");
    }
    let id = "5f3c9a1e07b2d846";
    let meta = Meta::new(id.parse().expect("an ID"));
    fs::write(Meta::path(&textures.join("stone.png")), meta.text()).expect("written");
    let (mut game, ends) = serving();
    game.folders = Some(folders(&scratch.0));
    let texture = |name: &str| Dragged {
        path: textures.join(name),
        kind: AssetKind::Texture,
    };
    let entity: EntityId = "0123456789abcdef".parse().expect("an ID");
    let found = |id: Option<EntityId>| gg_api::Picked {
        id: id.map(|id| id.to_string()),
        name: id.map(|_| "Pillar".to_owned()),
        parent: None,
        parent_name: None,
    };
    let set = |name: &str| {
        let texture = reflect::Value::String(name.to_owned());
        let texture = reflect::Value::Option(Some(Box::new(texture)));
        Some((entity, "Sprite".to_owned(), "texture".to_owned(), texture))
    };
    game.let_go(&texture("stone.png"), [300.0, 200.0], Some(VIEW), SCALE);
    let (ticket, at, _) = ends.picks.try_recv().expect("a pick");
    // [`VIEW`]'s top left is at (100, 50).
    assert_eq!(at, [200.0, 150.0]);
    ends.found
        .send((ticket, Ok(found(Some(entity)))))
        .expect("sent");
    game.take_picks();
    assert_eq!(game.view.link.pending(), [set(id), None]);
    assert_eq!(game.dropping, None);
    // Where no entity draws.
    game.let_go(&texture("new.png"), [300.0, 200.0], Some(VIEW), SCALE);
    let (ticket, _, _) = ends.picks.try_recv().expect("a pick");
    ends.found.send((ticket, Ok(found(None)))).expect("sent");
    game.take_picks();
    assert_eq!(
        game.view.link.pending(),
        [set(id), None],
        "nothing more set"
    );
    let said = game.logs.back().map(|logged| logged.text.as_str());
    assert_eq!(said, Some("new.png was let go where no entity draws"));
    // Two before an answer: only the latest's.
    game.let_go(&texture("stone.png"), [300.0, 200.0], Some(VIEW), SCALE);
    game.let_go(&texture("new.png"), [300.0, 200.0], Some(VIEW), SCALE);
    let (stale, ..) = ends.picks.try_recv().expect("first pick");
    let (latest, ..) = ends.picks.try_recv().expect("second pick");
    let other = "fedcba9876543210".parse().expect("an ID");
    ends.found
        .send((stale, Ok(found(Some(other)))))
        .expect("sent");
    game.take_picks();
    assert_eq!(game.view.link.pending(), [set(id), None], "stale pick");
    ends.found
        .send((latest, Ok(found(Some(entity)))))
        .expect("sent");
    game.take_picks();
    assert_eq!(
        game.view.link.pending(),
        [set(id), None, set("textures/new.png"), None]
    );
}

/// A font let go over the view sets the font of the text there through the link.
///
/// The set is an edit of its own. The font goes by its path from the asset root, without an ID
/// file.
#[test]
fn a_font_let_go_on_the_view_sets_the_font_of_the_text_there() {
    let scratch = Scratch::new("font-let-go");
    let (mut game, ends) = serving();
    game.folders = Some(folders(&scratch.0));
    let title = Dragged {
        path: scratch.0.join("fonts").join("title.ttf"),
        kind: AssetKind::Font,
    };
    let entity: EntityId = "0123456789abcdef".parse().expect("an ID");
    game.let_go(&title, [300.0, 200.0], Some(VIEW), SCALE);
    let (ticket, _, _) = ends.picks.try_recv().expect("a pick");
    let found = gg_api::Picked {
        id: Some(entity.to_string()),
        name: Some("Target".to_owned()),
        parent: None,
        parent_name: None,
    };
    ends.found.send((ticket, Ok(found))).expect("sent");
    game.take_picks();
    let font = reflect::Value::String("fonts/title.ttf".to_owned());
    let font = reflect::Value::Option(Some(Box::new(font)));
    let set = Some((entity, "Text".to_owned(), "font".to_owned(), font));
    assert_eq!(game.view.link.pending(), [set, None]);
}

/// A model let go over the view is a root the link creates, named after its file.
///
/// The model goes by its path, without an ID file. The root lands where the last frame shows the
/// grid's plane at the cursor.
///
/// - Through the editor's starting camera, that's on the 2D games' plane.
/// - In perspective, it's where the ray meets the ground in front of the camera.
/// - Above the horizon, it's on the plane through the pivot, facing the view.
///
/// Before a frame has come, the model lands nowhere, and the Logs say so.
#[test]
fn a_model_let_go_on_the_view_lands_where_the_cursor_shows_the_grids_plane() {
    let scratch = Scratch::new("model-let-go");
    let (mut game, _ends) = serving();
    game.folders = Some(folders(&scratch.0));
    let rock = Dragged {
        path: scratch.0.join("models").join("rock.gltf"),
        kind: AssetKind::Model,
    };
    game.let_go(&rock, [560.0, 290.0], Some(VIEW), SCALE);
    assert!(game.view.link.creates().is_empty());
    let said = game.logs.back().map(|logged| logged.text.as_str());
    let why = "the view has shown no frame to place it in yet";
    assert_eq!(
        said,
        Some(format!("rock.gltf was let go, but {why}").as_str())
    );
    // Where a create put it, its name and its model as they're given.
    let landed = |game: &Game| {
        let creates = game.view.link.creates();
        let last = creates.last().expect("a create");
        let [(name, named), (transform, placed), (root, rooted)] = &last[..] else {
            panic!("a name, a transform and a model's root: {creates:?}");
        };
        let fields = [name, transform, root].map(|ident| ident.as_ref());
        assert_eq!(fields, ["Name", "Transform", "ModelRoot"]);
        assert_eq!(*named, Name("rock".to_owned()).to_value());
        let model = reflect::Value::String("models/rock.gltf".to_owned());
        assert_eq!(*rooted, reflect::Value::Struct(vec![("0".into(), model)]));
        Transform::from_value(placed)
            .expect("a transform")
            .translation
    };
    // As the editor's camera starts: the origin at (500, 350), and a unit 60 pixels across.
    game.seen = Some(game.view.camera.viewpoint());
    game.size = Some(VIEW.size);
    game.let_go(&rock, [560.0, 290.0], Some(VIEW), SCALE);
    let at = landed(&game);
    assert!(at.abs_diff_eq(DVec3::new(1.0, 1.0, 0.0), 1e-4), "{at}");
    // Looking along the ground, 1 unit above it.
    let along = Viewpoint {
        position: DVec3::new(0.0, 1.0, 10.0),
        rotation: Quat::IDENTITY,
        projection: Projection::Perspective {
            fov: 1.0,
            near: 0.1,
        },
    };
    game.seen = Some(along);
    game.view.camera.adopt(&along);
    game.view.toolbar.plane = Plane::XZ;
    // Below the view's middle, (500, 350), and above it.
    game.let_go(&rock, [500.0, 500.0], Some(VIEW), SCALE);
    let ground = landed(&game);
    assert!(ground.y.abs() < 1e-4 && ground.z < 10.0, "{ground}");
    game.let_go(&rock, [500.0, 200.0], Some(VIEW), SCALE);
    let screen = game.screen(Some(VIEW)).expect("a frame");
    assert_eq!(
        landed(&game),
        game.view.camera.under([500.0, 200.0], screen)
    );
    assert_eq!(game.view.link.creates().len(), 3);
}

/// A prefab let go over the view is an instance's root that the link creates where it lands.
///
/// It lands like a model's root does. The root has its transform and its link, by asset ID where
/// the prefab's ID file holds one. It's unnamed, because it takes its prefab root's name. Before a
/// frame has come, it lands nowhere.
#[test]
fn a_prefab_let_go_on_the_view_is_an_instance_where_it_lands() {
    let scratch = Scratch::new("prefab-let-go");
    let (mut game, _ends) = serving();
    game.folders = Some(folders(&scratch.0));
    let prefabs = scratch.0.join("prefabs");
    fs::create_dir(&prefabs).expect("made");
    let file = prefabs.join("lamp.prefab");
    fs::write(&file, "(\n    entities: {},\n)\n").expect("written");
    let id = "5f3c9a1e07b2d846";
    fs::write(
        Meta::path(&file),
        Meta::new(id.parse().expect("an ID")).text(),
    )
    .expect("written");
    let lamp = Dragged {
        path: file,
        kind: AssetKind::Prefab,
    };
    game.let_go(&lamp, [560.0, 290.0], Some(VIEW), SCALE);
    assert!(game.view.link.creates().is_empty(), "no frame yet");
    game.seen = Some(game.view.camera.viewpoint());
    game.size = Some(VIEW.size);
    game.let_go(&lamp, [560.0, 290.0], Some(VIEW), SCALE);
    let creates = game.view.link.creates();
    let [(transform, placed), (root, linked)] = &creates[0][..] else {
        panic!("a transform and a link: {creates:?}");
    };
    assert_eq!(
        [transform, root].map(|i| i.as_ref()),
        ["Transform", "PrefabRoot"]
    );
    let name = reflect::Value::String(id.to_owned());
    assert_eq!(*linked, reflect::Value::Struct(vec![("0".into(), name)]));
    let at = Transform::from_value(placed)
        .expect("a transform")
        .translation;
    assert!(at.abs_diff_eq(DVec3::new(1.0, 1.0, 0.0), 1e-4), "{at}");
}

/// The Paint tool's palette resolves sheet paths from the project's `assets` folder, not the
/// project's root directory.
#[test]
fn the_paint_palettes_sheets_use_the_projects_assets_root() {
    let scratch = Scratch::new("paint-assets-root");
    let custom = scratch.0.join("content");
    fs::create_dir_all(custom.join("scenes")).expect("made");
    let manifest = "(\n    game: \"g\",\n    assets: \"content\",\n    scenes: [\n        \
                    \"content/scenes\",\n    ],\n    start: \"content/scenes/a.ron\",\n)\n";
    fs::write(scratch.0.join(gg_api::Project::FILE), manifest).expect("written");
    let inspector = Inspector::remote(CLIENT);
    let game = Game::new(Some(scratch.0.clone()), inspector.link());
    assert_eq!(game.view.paint.sheets.root, Some(custom));
}
