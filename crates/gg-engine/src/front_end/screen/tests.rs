use super::*;
use crate::front_end::Gpus;
use crate::front_end::testing::{Bench, with_levels};
use crate::pointer::Shown;
use crate::{CursorGrab, DisplayLight, Key, Pad, PlayerSettings, Pointer, Stick, Tells};

/// A run goes from the mark to the title to the menu, and any button moves it on.
#[test]
fn a_run_opens_on_its_mark_then_its_title_then_its_menu() {
    let mut bench = Bench::new("front-opens", with_levels());
    assert_eq!(
        (bench.stage(), bench.page()),
        (Stage::Boot, Some(Page::Boot))
    );
    bench.press(Key::Space);
    assert_eq!(
        (bench.stage(), bench.page()),
        (Stage::Title, Some(Page::Menu))
    );
    bench.seconds(2.5);
    assert!(bench.texts().iter().any(|text| text == "PRESS ANY BUTTON"));
    bench.press_pad(PadButton::South);
    assert_eq!(
        (bench.stage(), bench.page()),
        (Stage::Menu, Some(Page::Menu))
    );
    bench.seconds(1.0);
    assert!(!bench.texts().iter().any(|text| text == "PRESS ANY BUTTON"));
    assert_eq!(bench.focused().as_deref(), Some("entry:levels"));
}

/// Left alone, the mark gives way to the game's cards, one at a time, and the last to the title.
#[test]
fn the_mark_gives_way_to_the_cards_and_they_to_the_title() {
    let mut bench = Bench::new("front-boots", with_levels().card("ONE").card("TWO"));
    let mut seen: Vec<String> = Vec::new();
    while bench.page() == Some(Page::Boot) {
        let texts = bench.texts();
        assert!(texts.len() < 2, "one at a time: {texts:?}");
        seen.extend(texts);
        seen.dedup();
        bench.frames(1);
    }
    assert_eq!(seen, ["GGENGINE", "ONE", "TWO"]);
    assert_eq!(bench.stage(), Stage::Title);
}

/// A button pressed on the mark goes on to the title only once what's behind it is in.
#[test]
fn a_skipped_mark_waits_for_the_scene_behind_it() {
    let front_end = with_levels().backdrop("scenes/caves.ron");
    let mut bench = Bench::new("front-skips", front_end);
    bench.press(Key::Space);
    assert_eq!(bench.stage(), Stage::Boot, "the backdrop isn't in");
    bench.seconds(0.6);
    assert_eq!(bench.stage(), Stage::Title);
    assert_eq!(bench.cx.world().scene(), Some("scenes/caves.ron"));
}

/// The launcher's run opens on it, over black. A row applies as it changes, and the tabs' keys turn
/// to no other tab. Play keeps the settings and ends the run, which then starts the game.
#[test]
fn a_launchers_run_opens_on_it_and_play_ends_it_to_start_the_game() {
    let mut bench = Bench::launching("front-launches");
    assert_eq!(
        (bench.stage(), bench.page()),
        (Stage::Launch, Some(Page::Launcher))
    );
    bench.seconds(1.0);
    let flow = &bench.shell().shared().flow;
    assert_eq!((flow.veil(), flow.curtain()), (1.0, 0.0));
    assert!(bench.says("GAME"));
    assert_eq!(bench.focused().as_deref(), Some("play"));
    bench.press(Key::KeyE);
    assert!(bench.says("V-Sync"), "the same tab");
    let vsync = bench.cx.player_settings().vsync;
    bench.click("row:vsync");
    assert_eq!(bench.cx.player_settings().vsync, !vsync);
    assert!(bench.cx.ui.front.unkept.is_some());
    bench.click("play");
    assert_eq!(bench.stage(), Stage::Leaving);
    let launch = bench.cx.ui.front.launch.as_ref();
    assert!(launch.is_some_and(|launch| launch.plays), "{launch:?}");
    assert_eq!(bench.cx.ui.front.unkept, None, "kept for the game's run");
}

/// Only the launcher's run opens on the launcher. It has no Quit: a pad goes up from Play to the
/// window's buttons, and over to Close, which ends the run without the game.
#[test]
fn only_the_launchers_run_shows_it_and_a_pad_closes_it() {
    let game = Bench::new("front-launcher-game", with_levels().launcher());
    assert_eq!(game.stage(), Stage::Boot);
    let mut closes = Bench::launching("front-launcher-closes");
    closes.seconds(1.0);
    let ui = closes.ui();
    assert_eq!(ui.rect(&mut closes.cx, "quit"), None, "no Quit");
    assert_eq!(closes.focused().as_deref(), Some("play"));
    closes.press_pad(PadButton::DPadUp);
    assert_eq!(closes.focused().as_deref(), Some("minimize"));
    closes.press_pad(PadButton::DPadRight);
    assert_eq!(closes.focused().as_deref(), Some("close"));
    closes.press_pad(PadButton::South);
    assert_eq!(closes.stage(), Stage::Leaving);
    let launch = closes.cx.ui.front.launch.as_ref();
    assert!(launch.is_some_and(|launch| !launch.plays), "{launch:?}");
}
/// A press on the launcher's title bar, off its buttons, moves the window, and one on a button
/// doesn't. Close ends the run without the game.
#[test]
fn the_launchers_title_bar_moves_it_and_close_ends_it() {
    let mut bench = Bench::launching("front-launcher-bar");
    bench.seconds(1.0);
    let bar = bench.rect("bar");
    let minimize = bench.rect("minimize");
    // Left of the buttons, level with them.
    let at = gg_core::math::Vec2::new(minimize.at.x - 20.0, minimize.middle().y);
    assert!(bar.contains(at));
    bench.point(at);
    bench.main_button(true);
    bench.main_button(false);
    assert_eq!(bench.cx.ui.front.drags, 1);
    assert_eq!(bench.stage(), Stage::Launch);
    bench.click("minimize");
    assert_eq!(bench.cx.ui.front.drags, 1, "a button");
    assert_eq!(bench.stage(), Stage::Launch);
    bench.click("close");
    assert_eq!(bench.cx.ui.front.drags, 1);
    assert_eq!(bench.stage(), Stage::Leaving);
    let launch = bench.cx.ui.front.launch.as_ref();
    assert!(launch.is_some_and(|launch| !launch.plays), "{launch:?}");
}

/// A GPU the player chose takes the game's start only if it isn't the one in use, and only one
/// that can run the engine counts. One that `--gpu` named holds.
#[test]
fn only_another_gpu_takes_a_restart() {
    let gpus = Gpus {
        names: vec!["Big GPU".to_owned(), "Small GPU".to_owned()],
        in_use: "Big GPU".to_owned(),
        named: false,
    };
    let choosing = |gpu: Option<&str>| PlayerSettings {
        gpu: gpu.map(str::to_owned),
        ..PlayerSettings::default()
    };
    assert!(!gpus.restarts(&choosing(None)), "the engine's pick");
    assert!(!gpus.restarts(&choosing(Some("Big GPU"))));
    assert!(gpus.restarts(&choosing(Some("Small GPU"))));
    assert!(
        !gpus.restarts(&choosing(Some("Gone GPU"))),
        "gives way to the pick"
    );
    let on_small = Gpus {
        in_use: "Small GPU".to_owned(),
        ..gpus.clone()
    };
    assert!(on_small.restarts(&choosing(None)));
    let named = Gpus {
        named: true,
        ..on_small
    };
    assert!(!named.restarts(&choosing(None)));
}

/// A page opens on another, and closes back to it with its focus where it was.
#[test]
fn back_returns_to_the_entry_that_was_left() {
    let mut bench = Bench::at_menu("front-back", with_levels());
    bench.focus_down_to("entry:credits");
    bench.press(Key::Enter);
    assert_eq!(bench.page(), Some(Page::Credits));
    bench.press(Key::Escape);
    assert_eq!(bench.page(), Some(Page::Menu));
    assert_eq!(bench.focused().as_deref(), Some("entry:credits"));
}

/// Back from the menu is the title, and any button comes back to the entry that was left.
#[test]
fn the_menu_goes_back_to_its_title() {
    let mut bench = Bench::at_menu("front-title", with_levels());
    bench.focus_down_to("entry:settings");
    bench.press_pad(PadButton::East);
    assert_eq!(
        (bench.stage(), bench.page()),
        (Stage::Title, Some(Page::Menu))
    );
    bench.seconds(2.5);
    assert!(bench.texts().iter().any(|text| text == "PRESS ANY BUTTON"));
    assert!(!bench.texts().iter().any(|text| text == "SETTINGS"));
    bench.press(Key::Space);
    bench.seconds(1.0);
    assert_eq!(bench.stage(), Stage::Menu);
    assert_eq!(bench.focused().as_deref(), Some("entry:settings"));
}

/// Keys that are held with others answer no PRESS ANY BUTTON, so switching windows doesn't.
#[test]
fn a_modifier_isnt_any_button() {
    let mut bench = Bench::new("front-modifier", with_levels());
    for key in [Key::AltLeft, Key::SuperLeft, Key::ShiftRight] {
        bench.press(key);
        assert_eq!(bench.stage(), Stage::Boot, "{key:?}");
    }
    bench.press(Key::Space);
    bench.seconds(1.0);
    bench.press(Key::AltLeft);
    assert_eq!(bench.stage(), Stage::Title);
}

/// The prompts follow the device, and the pointer shows only while the mouse is used: a key or a
/// pad hides it, and the first move of the mouse brings both back.
#[test]
fn the_prompts_and_the_pointer_follow_the_mouse() {
    let mut bench = Bench::at_menu("front-pointer", with_levels());
    bench.cx.set_pointer(Pointer::default());
    let seen = |bench: &mut Bench, event: Event<'_>| {
        let _ = bench.send(&event);
        bench.frames(1);
        let keys = bench.texts().iter().any(|text| text == "Esc");
        let shown = bench.cx.show_pointer(true, false, true);
        (keys, shown == Shown::Image)
    };
    let moved = |x: f64| Event::CursorMoved { x, y: 40.0 };
    let pad = Event::PadButton {
        pad: Pad(0),
        button: PadButton::DPadDown,
        pressed: true,
    };
    assert_eq!(seen(&mut bench, moved(900.0)), (true, false), "at rest");
    assert_eq!(seen(&mut bench, moved(930.0)), (true, true));
    assert_eq!(seen(&mut bench, pad), (false, false), "a pad");
    assert_eq!(seen(&mut bench, moved(933.0)), (false, false), "nudged");
    assert_eq!(seen(&mut bench, moved(950.0)), (true, true));
    let key = Event::key(Key::ArrowDown, true, false);
    assert_eq!(seen(&mut bench, key), (true, false), "a key");
    assert_eq!(seen(&mut bench, moved(980.0)), (true, true));
    // In play, the pointer is the game's again.
    let mut plays = Bench::in_play("front-pointer-plays", with_levels());
    plays.cx.set_pointer(Pointer::default());
    plays.press(Key::KeyW);
    assert_eq!(plays.cx.show_pointer(true, false, true), Shown::Image);
}

/// A footer's prompts can be clicked, as a player with a mouse would.
#[test]
fn a_click_on_back_goes_back() {
    let mut bench = Bench::at_menu("front-footer", with_levels());
    bench.focus_down_to("entry:credits");
    bench.press(Key::Enter);
    assert_eq!(bench.page(), Some(Page::Credits));
    bench.seconds(0.5);
    bench.click("footer-back");
    assert_eq!(bench.page(), Some(Page::Menu));
    assert_eq!(bench.focused().as_deref(), Some("entry:credits"));
}

/// Every page's footer is inside the title-safe area and clear of all else the page shows, at each
/// shape of view and the largest text. The settings' and the bindings' tests check theirs, row by
/// row.
#[test]
fn every_page_s_footer_is_safe_and_clear() {
    let check = |bench: &mut Bench, page: &str| {
        for (size, text_size) in [
            ([1440, 1080], 1.4),
            ([2520, 1080], 1.4),
            ([1920, 1080], 1.0),
        ] {
            bench.cx.set_player_settings(PlayerSettings {
                text_size,
                ..bench.cx.player_settings().clone()
            });
            bench.view(size);
            bench.seconds(0.5);
            let faults = bench.footer_faults();
            assert!(
                faults.is_empty(),
                "{page}, {size:?} {text_size}: {faults:#?}"
            );
        }
    };
    let mut bench = Bench::at_menu("front-footers", with_levels());
    check(&mut bench, "the menu");
    for (entry, page) in [
        ("entry:levels", Page::Levels),
        ("entry:quit", Page::Ask),
        ("entry:credits", Page::Credits),
    ] {
        bench.focus_down_to(entry);
        bench.press(Key::Enter);
        assert_eq!(bench.page(), Some(page));
        check(&mut bench, entry);
        bench.press(Key::Escape);
    }
    // The credits pass by it.
    bench.press(Key::Enter);
    while bench.page() == Some(Page::Credits) {
        let faults = bench.footer_faults();
        assert!(faults.is_empty(), "the credits: {faults:#?}");
        bench.seconds(0.25);
    }

    let mut bench = Bench::in_play("front-footers-pause", with_levels());
    bench.press(Key::Escape);
    assert_eq!(bench.page(), Some(Page::Pause));
    check(&mut bench, "the pause");

    let mut bench = calibrating("front-footers-first");
    check(&mut bench, "HDR");
    bench.press(Key::Enter);
    assert_eq!(bench.page(), Some(Page::Ask));
    check(&mut bench, "whether HDR stays");
    bench.press(Key::ArrowUp);
    bench.press(Key::Enter);
    assert!(bench.cx.player_settings().hdr);
    for step in ["the peak", "the paper white", "brightness"] {
        go_on(&mut bench);
        check(&mut bench, step);
    }
    go_on(&mut bench);
    assert_eq!(bench.page(), Some(Page::First));
    check(&mut bench, "the first run");

    let mut bench = Bench::launching("front-footers-launcher");
    check(&mut bench, "the launcher");
}

/// While the menus show, the game hears no input and polls none. It hears what's let go.
#[test]
fn the_game_hears_nothing_behind_the_menus() {
    let mut bench = Bench::at_menu("front-input", with_levels());
    bench.heard();
    let w = |pressed| Event::key(Key::KeyW, pressed, false);
    let _ = bench.send(&w(true));
    assert!(bench.heard().is_empty());
    assert!(!bench.cx.input().key_down(Key::KeyW));
    let _ = bench.send(&w(false));
    assert_eq!(bench.heard().len(), 1);
    let mut plays = Bench::in_play("front-input-plays", with_levels());
    let _ = plays.send(&w(true));
    assert_eq!(plays.heard().len(), 1);
    assert!(plays.cx.input().key_down(Key::KeyW));
}

/// Escape pauses the game and holds its world. Escape again, or Start from any page of the pause,
/// goes on with it.
#[test]
fn a_pause_holds_the_world_until_its_over() {
    let mut bench = Bench::in_play("front-pause", with_levels());
    bench.cx.set_cursor_grabbed(true);
    assert!(bench.cx.cursor_grabbed() && bench.page().is_none());
    bench.press(Key::Escape);
    assert_eq!(
        (bench.stage(), bench.page()),
        (Stage::Pause, Some(Page::Pause))
    );
    assert!(bench.cx.world_held());
    assert!(!bench.cx.cursor_grabbed(), "the menu needs the pointer");
    bench.seconds(0.5);
    assert_eq!(bench.cx.view_blur(), 1.0);
    bench.press(Key::Escape);
    bench.seconds(0.5);
    assert_eq!((bench.stage(), bench.page()), (Stage::Play, None));
    assert!(!bench.cx.world_held() && bench.cx.cursor_grabbed());
    assert_eq!(bench.cx.view_blur(), 0.0);

    bench.press_pad(PadButton::Start);
    assert_eq!(bench.stage(), Stage::Pause);
    bench.focus_down_to("entry:settings");
    bench.press_pad(PadButton::South);
    assert_eq!(bench.page(), Some(Page::Settings));
    bench.press_pad(PadButton::Start);
    assert_eq!(bench.stage(), Stage::Play);
}

/// The game pauses as its window loses the focus, if the player has it so, and as the pad in use is
/// unplugged.
#[test]
fn a_game_nobody_can_play_pauses() {
    let mut bench = Bench::in_play("front-away", with_levels());
    let away = |bench: &mut Bench| {
        let _ = bench.send(&Event::Focused(false));
        bench.frames(1);
        bench.stage()
    };
    let pauses = |pauses| PlayerSettings {
        pause_in_background: pauses,
        ..PlayerSettings::default()
    };
    bench.cx.set_player_settings(pauses(false));
    assert_eq!(away(&mut bench), Stage::Play);
    bench.cx.set_player_settings(pauses(true));
    assert_eq!(away(&mut bench), Stage::Pause);
    bench.press(Key::Escape);
    let unplugged = Event::PadDisconnected { pad: Pad(0) };
    let _ = bench.send(&unplugged);
    assert_eq!(bench.stage(), Stage::Play, "a pad nobody used");
    let tilted = Event::PadStick {
        pad: Pad(0),
        stick: Stick::Left,
        value: Vec2::X,
    };
    let _ = bench.send(&tilted);
    let _ = bench.send(&unplugged);
    bench.frames(2);
    assert_eq!(bench.stage(), Stage::Pause, "a stick is use too");
    let lost = "Controller disconnected. Reconnect it or use another device.";
    assert!(bench.says(lost));
    let _ = bench.send(&Event::PadConnected { pad: Pad(0) });
    bench.frames(2);
    assert!(!bench.says(lost));
}

/// A bench on its way into `caves`, in the dark.
fn loading(name: &str) -> Bench {
    let game = FrontEnd::new("GAME").start("scenes/caves.ron");
    let mut bench = Bench::at_menu(name, game);
    bench.press(Key::Enter);
    let dark = (0..100).any(|_| {
        bench.frames(1);
        bench.stage() == Stage::Play
    });
    assert!(dark && bench.shell().shared().travels() && bench.page().is_none());
    bench
}

/// A level that loads in the dark takes no input until it's seen. What's held then is the game's.
#[test]
fn a_level_is_played_once_its_seen() {
    let mut bench = loading("front-dark");
    bench.heard();
    let _ = bench.send(&Event::key(Key::KeyW, true, false));
    for pressed in [true, false] {
        let _ = bench.send(&Event::key(Key::Space, pressed, false));
    }
    assert!(bench.cx.in_menus() && !bench.heard().iter().any(|heard| heard.contains("true")));
    bench.seconds(1.0);
    assert!(!bench.shell().shared().travels());
    let heard = bench.heard();
    let pressed: Vec<_> = heard
        .iter()
        .filter(|heard| heard.contains("pressed: true"))
        .collect();
    assert!(
        pressed.len() == 1 && pressed[0].contains("KeyW"),
        "{pressed:?}"
    );
    assert!(!bench.cx.in_menus());
}

/// A window left, or a pad lost, as a level loads pauses the level as it arrives.
#[test]
fn a_level_nobody_can_play_arrives_paused() {
    let arrives = |bench: &mut Bench| {
        bench.seconds(2.0);
        assert!(!bench.shell().shared().travels());
        bench.stage()
    };
    let mut left = loading("front-dark-left");
    let _ = left.send(&Event::Focused(false));
    assert_eq!(arrives(&mut left), Stage::Pause);
    let mut back = loading("front-dark-back");
    for focused in [false, true] {
        let _ = back.send(&Event::Focused(focused));
    }
    assert_eq!(arrives(&mut back), Stage::Play);
    let mut lost = loading("front-dark-lost");
    lost.press_pad(PadButton::South);
    let _ = lost.send(&Event::PadDisconnected { pad: Pad(0) });
    assert_eq!(arrives(&mut lost), Stage::Pause);
}

/// A tick takes the player to another level, to this one again, to the menu and to the credits,
/// each behind the fade. Only what's new says what it is. In the menus, a tick has no say.
#[test]
fn a_tick_takes_the_player_elsewhere() {
    let mut bench = Bench::in_play("front-ticks", with_levels());
    let scene = |bench: &Bench| bench.cx.world().scene().map(str::to_owned);
    let goes = |bench: &mut Bench, ask: fn(&mut crate::World)| {
        let changes = bench.changes();
        bench.in_tick(ask);
        bench.frames(4);
        let dims = bench.shell().shared().flow.curtain();
        assert!(dims > 0.0 && bench.changes() == changes, "it fades first");
        bench.seconds(1.5);
        assert_eq!(bench.changes(), changes + 1);
    };
    goes(&mut bench, |world| world.open_level("scenes/caves.ron"));
    assert_eq!(scene(&bench).as_deref(), Some("scenes/caves.ron"));
    assert_eq!((bench.stage(), bench.page()), (Stage::Play, None));
    let toast = |bench: &mut Bench| bench.texts_over()[0].iter().any(|text| text == "Caves");
    assert!(toast(&mut bench));
    bench.seconds(6.0);
    goes(&mut bench, crate::World::restart_level);
    assert_eq!(scene(&bench).as_deref(), Some("scenes/caves.ron"));
    assert!(!toast(&mut bench), "they know it");
    goes(&mut bench, crate::World::roll_credits);
    assert_eq!(scene(&bench).as_deref(), Some("scenes/home.ron"));
    assert_eq!(
        (bench.stage(), bench.page()),
        (Stage::Menu, Some(Page::Credits))
    );
    bench.press(Key::Escape);
    assert_eq!(bench.page(), Some(Page::Menu));
    let changes = bench.changes();
    bench.in_tick(|world| world.open_level("scenes/forest.ron"));
    bench.seconds(1.5);
    assert_eq!((bench.stage(), bench.changes()), (Stage::Menu, changes));
}

/// Where the menus sleep, a tick's level opens at once, and the menu is the scene behind it.
#[test]
fn without_menus_a_tick_s_level_opens_at_once() {
    let mut bench = Bench::asleep("front-asleep", with_levels());
    for (ask, scene) in [
        (
            (|world| world.open_level("scenes/caves.ron")) as fn(&mut crate::World),
            "scenes/caves.ron",
        ),
        (crate::World::restart_level, "scenes/caves.ron"),
        (crate::World::leave_level, "scenes/home.ron"),
    ] {
        let changes = bench.changes();
        bench.in_tick(ask);
        bench.frames(5);
        assert_eq!(bench.changes(), changes + 1);
        assert_eq!(bench.cx.world().scene(), Some(scene));
    }
}

/// What the player holds as they resume moves them at once, except what chose to resume.
#[test]
fn what_is_held_through_a_pause_counts_after_it() {
    let mut bench = Bench::in_play("front-held", with_levels());
    let key = |key, pressed| Event::key(key, pressed, false);
    let stick = |value| Event::PadStick {
        pad: Pad(0),
        stick: Stick::Left,
        value,
    };
    // Held before the pause, it's the game's all along.
    let _ = bench.send(&key(Key::KeyA, true));
    bench.press(Key::Escape);
    bench.heard();
    for event in [
        key(Key::KeyW, true),
        key(Key::KeyD, true),
        key(Key::KeyD, false),
        stick(Vec2::X),
        stick(Vec2::Y),
    ] {
        let _ = bench.send(&event);
        bench.frames(1);
    }
    bench.focus_down_to("entry:resume");
    bench.heard();
    let _ = bench.send(&key(Key::Enter, true));
    assert_eq!(bench.stage(), Stage::Play);
    bench.frames(2);
    let given = [key(Key::KeyW, true), stick(Vec2::Y)].map(|event| format!("{event:?}"));
    assert_eq!(bench.heard(), given);
    // Out of focus, everything is let go.
    bench.press(Key::Escape);
    let _ = bench.send(&key(Key::KeyD, true));
    let _ = bench.send(&Event::Focused(false));
    bench.heard();
    bench.press(Key::Escape);
    bench.frames(2);
    assert!(!bench.heard().iter().any(|heard| heard.contains("KeyD")));
}

/// A direction held in a menu stops as the window loses the focus, whose OS may never say that the
/// key was let go.
#[test]
fn a_menu_lets_go_out_of_focus() {
    let mut bench = Bench::at_menu("front-lets-go", with_levels());
    let _ = bench.send(&Event::key(Key::ArrowDown, true, false));
    let _ = bench.send(&Event::Focused(false));
    let focused = bench.focused();
    bench.seconds(2.0);
    assert_eq!(bench.focused(), focused);
}

/// Mouse look has the cursor whenever the game is played, with no click, and Escape is the pause's.
#[test]
fn mouse_look_goes_on_after_a_pause() {
    let mut bench = Bench::in_play("front-look", with_levels());
    let mut grab = CursorGrab::default();
    let escape = Event::key(Key::Escape, true, false);
    grab.update(&mut bench.cx);
    assert!(bench.cx.cursor_grabbed(), "at once");
    assert_eq!(grab.event(&mut bench.cx, &escape), crate::Grab::Ignored);
    bench.press(Key::Escape);
    grab.update(&mut bench.cx);
    assert!(grab.grabbed() && !bench.cx.cursor_grabbed());
    bench.press(Key::Escape);
    bench.frames(1);
    grab.update(&mut bench.cx);
    assert!(bench.cx.cursor_grabbed(), "as it resumes");
    grab.release();
    grab.update(&mut bench.cx);
    assert!(!bench.cx.cursor_grabbed(), "the layer has its way");
}

/// The display stays on while someone plays, and not behind a pause, nor for a game left alone.
#[test]
fn the_display_stays_on_for_a_game_thats_played() {
    let mut bench = Bench::in_play("front-awake", with_levels());
    let awake = |bench: &Bench| crate::front_end::keeps_awake(&bench.cx);
    assert!(awake(&bench));
    bench.press(Key::Escape);
    assert!(!awake(&bench));
    bench.press(Key::Escape);
    bench.frames(1);
    assert!(awake(&bench));
    bench.cx.ui.front.shell.as_mut().expect("it's open").idle = UNPLAYED;
    assert!(!awake(&bench));
    bench.press(Key::KeyW);
    assert!(awake(&bench));
}

/// A menu left alone fades out. What brings it back does nothing else.
#[test]
fn a_menu_left_alone_fades_out() {
    let mut bench = Bench::at_menu("front-alone", with_levels());
    bench.seconds(ALONE - 2.0);
    assert!(!bench.texts().is_empty());
    bench.seconds(4.0);
    assert!(bench.texts().is_empty());
    bench.press(Key::ArrowDown);
    bench.seconds(1.0);
    assert!(!bench.texts().is_empty());
    assert_eq!(bench.focused().as_deref(), Some("entry:levels"));
    bench.press(Key::ArrowDown);
    assert_eq!(bench.focused().as_deref(), Some("entry:settings"));
}

/// Quit asks, and Stay comes back. Then the picture fades, the question with it, before the run
/// ends, as it does when the window is closed.
#[test]
fn quitting_asks_then_fades() {
    let mut bench = Bench::at_menu("front-quits", with_levels());
    bench.focus_down_to("entry:quit");
    bench.press(Key::Enter);
    assert_eq!(
        (bench.page(), bench.focused()),
        (Some(Page::Ask), Some("answer:1".to_owned()))
    );
    bench.press(Key::Enter);
    assert_eq!(bench.page(), Some(Page::Menu));
    assert_eq!(bench.focused().as_deref(), Some("entry:quit"));
    bench.press(Key::Enter);
    bench.press(Key::ArrowUp);
    bench.press(Key::Enter);
    assert_eq!(
        (bench.stage(), bench.page()),
        (Stage::Leaving, Some(Page::Ask))
    );
    bench.press(Key::Escape);
    assert_eq!(bench.page(), Some(Page::Ask), "nothing is heard any more");
    assert!(!bench.cx.exiting());
    bench.seconds(flow::LEAVING + 0.1);
    assert!(bench.cx.exiting());

    let mut closed = Bench::in_play("front-closed", with_levels());
    assert!(closed.send(&Event::CloseRequested).is_break());
    assert_eq!(closed.stage(), Stage::Leaving);
    assert!(closed.send(&Event::CloseRequested).is_continue(), "at once");
}

/// A window closed on progress that isn't saved asks over the pause. Closed again, it closes.
#[test]
fn a_window_closed_on_unsaved_progress_asks() {
    let mut bench = Bench::in_play("front-closed-unsaved", with_levels());
    bench.cx.set_unsaved(true);
    assert!(bench.send(&Event::CloseRequested).is_break());
    bench.frames(2);
    assert_eq!(
        (bench.stage(), bench.page()),
        (Stage::Pause, Some(Page::Ask))
    );
    assert!(bench.says("Unsaved progress will be lost."));
    bench.press(Key::Escape);
    assert_eq!(bench.page(), Some(Page::Pause));
    // From a page over the pause too.
    bench.focus_down_to("entry:settings");
    bench.press(Key::Enter);
    for (page, stage) in [(Page::Ask, Stage::Pause), (Page::Ask, Stage::Leaving)] {
        assert!(bench.send(&Event::CloseRequested).is_break());
        assert_eq!((bench.page(), bench.stage()), (Some(page), stage));
    }
}

/// A run that's closed as a scene is on its way in ends all the same.
#[test]
fn a_run_ends_though_a_scene_is_on_its_way() {
    let game = FrontEnd::new("GAME").start("scenes/caves.ron");
    let mut bench = Bench::at_menu("front-closes", game);
    bench.press(Key::Enter);
    assert!(bench.shell().shared().travels());
    let _ = bench.send(&Event::CloseRequested);
    bench.seconds(flow::LEAVING + 0.1);
    assert!(bench.cx.exiting());
}

/// A bench on the page of a run with no settings kept.
fn first_run(name: &str) -> Bench {
    let mut bench = Bench::new(name, with_levels());
    bench.cx.ui.front.settings.first_run = true;
    bench.cx.ui.front.tunes = true;
    bench.cx.ui.front.shell = None;
    bench.frames(2);
    bench.press(Key::Enter);
    assert_eq!(
        (bench.stage(), bench.page()),
        (Stage::Title, Some(Page::First))
    );
    bench.seconds(1.0);
    bench
}

/// A run with no settings kept asks for them before its title, and one press takes them as they
/// are.
#[test]
fn a_first_run_asks_before_its_title() {
    let mut bench = first_run("front-first");
    assert_eq!(bench.focused().as_deref(), Some("continue"));
    bench.press(Key::Escape);
    assert_eq!(
        bench.page(),
        Some(Page::First),
        "there's nothing to go back to"
    );
    bench.press(Key::Enter);
    assert_eq!(
        (bench.stage(), bench.page()),
        (Stage::Title, Some(Page::Menu))
    );
    bench.seconds(2.5);
    assert!(bench.texts().iter().any(|text| text == "PRESS ANY BUTTON"));
}

/// The game's first run comes after its launcher's, which keeps settings before it. It still asks,
/// until the player continues, and times its graphics unless they chose some in the launcher.
#[test]
fn a_first_run_comes_after_its_launchers() {
    let game = || with_levels().launcher();
    let opens = |bench: &mut Bench| {
        bench.press(Key::Enter);
        bench.seconds(1.0);
        assert_eq!(bench.stage(), Stage::Title);
        (bench.page(), bench.cx.ui.front.tuning)
    };
    for chooses in [false, true] {
        let mut launcher = Bench::launching(&format!("front-first-launched-{chooses}"));
        launcher.seconds(1.0);
        if chooses {
            launcher.click("row:preset");
            launcher.press(Key::ArrowLeft);
        }
        let chosen = preset(&launcher);
        assert_eq!(chosen != "Cinematic", chooses);
        launcher.click("play");
        assert_eq!(launcher.stage(), Stage::Leaving);
        assert!(launcher.kept("settings.ron").exists());
        let mut left = launcher.next_start(game());
        assert_eq!(opens(&mut left), (Some(Page::First), !chooses));
        assert_eq!(preset(&left), chosen);
        // Only what the timing picked is recommended.
        left.focus_down_to("row:2");
        left.frames(1);
        assert_eq!(recommends(&mut left), !chooses);
        // It ends unanswered, once the game or the player kept a setting.
        let mut settings = left.cx.player_settings().clone();
        settings.music_volume = 0.5;
        left.cx.set_player_settings(settings);
        left.cx.keep_settled(0.0, true);
        let mut answers = left.next_start(game());
        assert_eq!(opens(&mut answers).0, Some(Page::First));
        assert_eq!(answers.focused().as_deref(), Some("continue"));
        answers.press(Key::Enter);
        assert_eq!(answers.page(), Some(Page::Menu));
        let mut later = answers.next_start(game());
        assert_eq!(opens(&mut later), (Some(Page::Menu), false));
        assert_eq!(later.cx.player_settings().music_volume, 0.5);
    }
}

/// Whether the first run's page, with the focus on its preset, recommends it for the machine.
fn recommends(bench: &mut Bench) -> bool {
    let sets = "Sets every graphics option except resolution.";
    let recommended = bench.says(&format!("{sets} Recommended for your hardware."));
    assert!(recommended || bench.says(sets), "{:?}", bench.texts());
    recommended
}

/// Each answer of a first run takes effect as it's given, and the panel is about the row in focus.
#[test]
fn a_first_run_s_answers_take_effect_at_once() {
    let mut bench = first_run("front-first-sets");
    let says = |bench: &mut Bench, text: &str| bench.texts().iter().any(|says| says == text);
    assert!(says(&mut bench, "Brightness") && !says(&mut bench, "HDR"));
    bench.press(Key::ArrowDown);
    assert_eq!(
        bench.focused().as_deref(),
        Some("row:0"),
        "round to the first"
    );
    bench.press(Key::ArrowRight);
    assert_eq!(bench.cx.player_settings().brightness, 1.05);
    assert!(says(&mut bench, "105%"));
    bench.focus_down_to("row:5");
    bench.frames(1);
    assert!(says(&mut bench, "Sets the size of menu and game text."));
    bench.press(Key::ArrowRight);
    assert_eq!(bench.cx.player_settings().text_size, 1.1);
    bench.focus_down_to("row:6");
    bench.press(Key::Enter);
    assert!(says(&mut bench, "Protanopia"));
    bench.focus_down_to("row:7");
    bench.press(Key::Enter);
    assert!(bench.cx.player_settings().reduce_motion);
    assert!(says(&mut bench, "On"));
}

/// A bench on the first step of a first run whose display takes HDR.
fn calibrating(name: &str) -> Bench {
    let mut bench = first_run(name);
    bench.cx.set_hdr_supported(true);
    bench.frames(2);
    assert_eq!(bench.page(), Some(Page::Calibrate));
    assert_eq!(bench.focused().as_deref(), Some("row"));
    bench
}

/// The red of each panel that the page's picture draws, in order: 1 is the paper white, and light
/// past it is past 1. The picture's panels are the ones with a mask, and the peak's field.
fn lights(bench: &mut Bench) -> Vec<f32> {
    let ui = bench.shell().top_ui().expect("a page");
    ui.draw(&mut bench.cx);
    let paint = &bench.cx.uis().paint;
    let light = |piece: &gg_ui::Piece| match piece {
        gg_ui::Piece::Panel { colors, mask, .. } if mask.is_some() || colors[0].x > 1.0 => {
            Some(colors[0].x)
        }
        _ => None,
    };
    paint.pieces.iter().filter_map(light).collect()
}

/// Goes on from the step that shows.
fn go_on(bench: &mut Bench) {
    bench.focus_down_to("continue");
    bench.press(Key::Enter);
    bench.frames(1);
}

/// On a display that takes HDR, turning it on asks whether it stays, beside the picture it's judged
/// by. The answer counts down, and no answer turns it off.
#[test]
fn hdr_stays_only_if_the_player_says_so() {
    let mut bench = calibrating("front-first-hdr");
    for keeps in [false, true] {
        bench.press(Key::Enter);
        assert_eq!(bench.page(), Some(Page::Ask));
        assert!(bench.cx.player_settings().hdr);
        assert_eq!(bench.shell().shared.question.picture, "hdr");
        bench.seconds(5.5);
        assert!(bench.says("Keep these settings?") && bench.says("Reverting in 10"));
        if keeps {
            bench.press(Key::ArrowUp);
            bench.press(Key::Enter);
        } else {
            bench.seconds(10.0);
        }
        assert_eq!(bench.page(), Some(Page::Calibrate));
        assert_eq!(bench.cx.player_settings().hdr, keeps);
        assert_eq!(bench.focused().as_deref(), Some("row"));
    }
}

/// A first run on a display that takes HDR sets its picture a step at a time: HDR, the peak, the
/// paper white and brightness. Continue takes a step as it is, and Back goes to the one before.
/// The page after has no row for what the steps set.
#[test]
fn an_hdr_display_s_first_run_sets_its_picture_in_steps() {
    let mut bench = calibrating("front-first-steps");
    assert!(bench.says("HDR") && bench.says("Shows brighter highlights on an HDR display."));
    assert_eq!(
        lights(&mut bench),
        [1.0; 4],
        "in SDR, the picture's marks are one white"
    );
    // With HDR left off, only brightness is left to set.
    go_on(&mut bench);
    assert!(bench.says("Brightness") && !bench.says("HDR"));
    assert_eq!(bench.focused().as_deref(), Some("row"));
    bench.press(Key::Escape);
    bench.frames(1);
    assert!(bench.says("HDR"));
    bench.press(Key::Escape);
    assert_eq!(bench.page(), Some(Page::Calibrate), "nothing is before it");
    // With HDR on, every step shows.
    bench.press(Key::Enter);
    bench.press(Key::ArrowUp);
    bench.press(Key::Enter);
    assert!(bench.cx.player_settings().hdr);
    bench.frames(2);
    // Each mark is as many times brighter than the last, from the paper white to the peak.
    let marks = lights(&mut bench);
    let third = crate::math::libm::cbrtf(1000.0 / 203.0);
    let expected = [1.0, third, third * third, 1000.0 / 203.0];
    assert_eq!(marks.len(), expected.len(), "{marks:?}");
    for (&mark, want) in marks.iter().zip(expected) {
        assert!((mark - want).abs() < 1e-3, "{marks:?}");
    }
    go_on(&mut bench);
    assert!(bench.says("Peak brightness") && bench.says("1000 nits"));
    assert!(bench.says("Raise until the logo just disappears."));
    bench.press(Key::ArrowRight);
    assert_eq!(bench.cx.player_settings().peak, 1050.0);
    bench.frames(1);
    // The mark at the peak, on a field of 10,000 nits, whatever the paper white.
    let [field, mark] = lights(&mut bench)[..] else {
        panic!("a field and a mark");
    };
    assert!((field - 10_000.0 / 203.0).abs() < 1e-3 && (mark - 1050.0 / 203.0).abs() < 1e-3);
    go_on(&mut bench);
    bench.press(Key::ArrowRight);
    bench.frames(1);
    assert_eq!(bench.cx.player_settings().paper_white, 204.0);
    assert!(bench.says("Paper white") && bench.says("204 nits"));
    // The interface's white is 1 at any paper white, and the mark beside it keeps its nits.
    let [on_white, mark] = lights(&mut bench)[..] else {
        panic!("the mark on white and the mark at the peak");
    };
    assert!(on_white == 0.0 && (mark - 1050.0 / 204.0).abs() < 1e-3);
    go_on(&mut bench);
    assert!(bench.says("Brightness"));
    bench.press(Key::ArrowLeft);
    assert_eq!(bench.cx.player_settings().brightness, 0.95);
    go_on(&mut bench);
    assert_eq!(bench.page(), Some(Page::First));
    bench.seconds(1.0);
    assert!(!bench.says("Brightness") && !bench.says("HDR"));
    assert!(bench.says("Master volume"));
    // Nothing was kept until this page's Continue.
    assert!(!bench.kept("settings.ron").exists());
    go_on(&mut bench);
    assert_eq!(bench.page(), Some(Page::Menu));
    assert!(bench.kept("settings.ron").exists());
}

/// A first run starts the peak and the paper white from what the OS says of the display, to the
/// sliders' steps. The display is told its own peak while the peak's picture shows, and the frames'
/// peak before and after.
#[test]
fn a_first_run_starts_hdr_from_what_the_os_says_of_the_display() {
    let mut bench = first_run("front-first-light");
    bench.cx.set_display_light(DisplayLight {
        peak: Some(456.0),
        sdr_white: Some(240.0),
    });
    bench.cx.set_hdr_supported(true);
    bench.frames(2);
    assert_eq!(bench.page(), Some(Page::Calibrate));
    let settings = bench.cx.player_settings();
    assert_eq!((settings.peak, settings.paper_white), (450.0, 240.0));
    let tells = |bench: &Bench| bench.cx.display_output().hdr.map(|hdr| hdr.tells);
    bench.press(Key::Enter);
    bench.press(Key::ArrowUp);
    bench.press(Key::Enter);
    bench.frames(1);
    assert_eq!(tells(&bench), Some(Tells::Peak));
    go_on(&mut bench);
    assert!(bench.says("Peak brightness") && bench.says("450 nits"));
    assert_eq!(tells(&bench), Some(Tells::Display));
    bench.press(Key::ArrowRight);
    assert_eq!(bench.cx.player_settings().peak, 500.0);
    assert_eq!(tells(&bench), Some(Tells::Display), "as the peak changes");
    go_on(&mut bench);
    assert!(bench.says("Paper white") && bench.says("240 nits"));
    assert_eq!(tells(&bench), Some(Tells::Peak));
}

/// A first start may open in play, as `--join` does, where the player sets HDR up in Settings. The
/// next start asks its first run's questions, and starts only what they left from the display.
#[test]
fn a_first_run_keeps_what_the_player_set_before_it() {
    let mut played = Bench::in_play("front-first-joined", with_levels());
    played.cx.read_settings();
    let mut settings = played.cx.player_settings().clone();
    (settings.hdr, settings.peak) = (true, 800.0);
    played.cx.set_player_settings(settings);
    played.cx.keep_settled(0.0, true);
    let mut bench = played.next_start(with_levels());
    bench.cx.set_display_light(DisplayLight {
        peak: Some(456.0),
        sdr_white: Some(240.0),
    });
    bench.cx.set_hdr_supported(true);
    bench.press(Key::Enter);
    bench.frames(2);
    assert_eq!(bench.page(), Some(Page::Calibrate));
    let settings = bench.cx.player_settings();
    assert!(settings.hdr);
    assert_eq!((settings.peak, settings.paper_white), (800.0, 240.0));
}

/// Where the OS says the display's peak, the steps have none for it, and the pictures' lights
/// follow what it says.
#[test]
fn a_display_whose_peak_the_os_says_has_no_step_for_it() {
    let mut bench = first_run("front-first-told");
    bench.cx.set_hdr_supported(true);
    bench.cx.set_display_peak(Some(812.0));
    bench.frames(2);
    bench.press(Key::Enter);
    bench.press(Key::ArrowUp);
    bench.press(Key::Enter);
    go_on(&mut bench);
    assert!(
        bench.says("Paper white") && bench.says("100%"),
        "of the desktop's white"
    );
    assert!((lights(&mut bench)[1] - 4.0).abs() < 1e-3);
    bench.cx.set_display_peak(Some(406.0));
    bench.frames(2);
    assert!((lights(&mut bench)[1] - 2.0).abs() < 1e-3);
    // The window goes to a display without HDR, where the first run's page sets brightness.
    bench.cx.set_hdr_supported(false);
    bench.seconds(1.0);
    assert_eq!(bench.page(), Some(Page::First));
    assert!(bench.says("Brightness"));
}

/// Behind a question, the world stays as the page that asks has it, and so does its sound.
#[test]
fn a_question_leaves_the_world_as_it_is() {
    let mut bench = Bench::in_play("front-asks", with_levels());
    bench.press(Key::Escape);
    bench.seconds(0.5);
    let mut shell = bench.cx.ui.front.shell.take().expect("it's open");
    shell.go(&mut bench.cx, Go::Ask(menu::quits()));
    bench.cx.ui.front.shell = Some(shell);
    for _ in 0..30 {
        bench.frames(1);
        assert_eq!((bench.page(), bench.cx.view_blur()), (Some(Page::Ask), 1.0));
    }
}

/// For a player who wants less motion, all of a page is where it rests from its first frame.
#[test]
fn less_motion_leaves_everything_in_its_place() {
    let mut bench = Bench::new("front-calm", with_levels());
    bench.cx.set_player_settings(PlayerSettings {
        reduce_motion: true,
        ..PlayerSettings::default()
    });
    bench.press(Key::Space);
    bench.seconds(2.5);
    let places = |bench: &mut Bench| {
        let ui = bench.shell().top_ui().expect("a page");
        let names = ["title", "entry:levels", "entry:quit", "footer-back"];
        names.map(|name| ui.rect(&mut bench.cx, name).expect("it shows"))
    };
    let _ = bench.send(&Event::key(Key::Enter, true, false));
    bench.frames(2);
    let first = places(&mut bench);
    bench.seconds(1.5);
    assert_eq!(places(&mut bench), first);
}

/// A page that rests allocates nothing from frame to frame, the title with its breathing prompt and
/// a question with its countdown among them.
#[test]
fn a_page_at_rest_allocates_nothing() {
    let mut bench = first_run("front-rests");
    let rests = |bench: &mut Bench, what: &str| {
        bench.seconds(3.5);
        let (allocated, ()) = crate::allocations::counted(|| bench.frames(40));
        assert_eq!(allocated, 0, "{what}");
    };
    rests(&mut bench, "the first run's page");
    bench.cx.set_hdr_supported(true);
    bench.frames(2);
    rests(&mut bench, "the picture's first step");
    bench.press(Key::Enter);
    rests(&mut bench, "a question that waits");
    bench.press(Key::ArrowUp);
    bench.press(Key::Enter);
    for step in ["the peak", "the paper white", "brightness"] {
        go_on(&mut bench);
        rests(&mut bench, step);
    }
    go_on(&mut bench);
    assert_eq!(bench.page(), Some(Page::First));
    go_on(&mut bench);
    rests(&mut bench, "the title");
    bench.press(Key::Enter);
    rests(&mut bench, "the menu");
}

/// From a pause, the main menu comes back over its own scene, or over the one that was played with
/// a page open.
#[test]
fn a_pause_leads_back_to_the_menus() {
    let mut bench = Bench::in_play("front-home", with_levels());
    bench.press(Key::Escape);
    bench.focus_down_to("entry:levels");
    bench.press(Key::Enter);
    assert_eq!(
        (bench.stage(), bench.page()),
        (Stage::Menu, Some(Page::Levels))
    );
    assert!(!bench.cx.world_held(), "it plays on behind the list");
    let mut bench = Bench::in_play("front-home-scene", with_levels());
    bench.press(Key::Escape);
    bench.focus_down_to("entry:home");
    bench.press(Key::Enter);
    bench.seconds(2.0);
    assert_eq!(
        (bench.stage(), bench.page()),
        (Stage::Menu, Some(Page::Menu))
    );
    assert_eq!(bench.cx.world().scene(), Some("scenes/home.ron"));
}

/// A scene that can't be opened leaves the player where they were.
#[test]
fn a_scene_that_doesnt_come_leaves_the_player_where_they_were() {
    let mut bench = Bench::at_menu(
        "front-fails",
        FrontEnd::new("GAME").start("scenes/none.ron"),
    );
    assert_eq!(bench.focused().as_deref(), Some("entry:play"));
    bench.press(Key::Enter);
    bench.seconds(5.0);
    assert_eq!(
        (bench.stage(), bench.page()),
        (Stage::Menu, Some(Page::Menu))
    );
    assert_eq!(bench.cx.world().scene(), None);
}

/// The name of the graphics preset that `bench`'s settings are at.
fn preset(bench: &Bench) -> String {
    let mut name = String::new();
    let settings = bench.cx.player_settings();
    let screens = crate::front_end::rows::Screens::default();
    crate::front_end::rows::Setting::Preset.write(settings, &screens, &mut name);
    name
}

/// A first run on a machine that the scene behind the title is too much for goes down a preset at a
/// time, while nothing is seen of it, until the machine runs it. The page says which. One the
/// player chooses stays.
#[test]
fn a_first_run_picks_graphics_the_machine_runs() {
    // Each preset's GPU time, from the lowest.
    let runs = |bench: &mut Bench, times: [f32; 4], frames: u32| {
        for _ in 0..frames {
            let names = ["Performance", "Balanced", "Quality", "Cinematic"];
            let now = preset(bench);
            let at = names.iter().position(|name| *name == now);
            (bench.cx.frame.perf).took(Duration::from_secs_f32(times[at.unwrap_or(0)] / 1_000.0));
            bench.frames(1);
        }
    };
    let mut slow = first_run("front-tunes");
    assert_eq!(preset(&slow), "Cinematic");
    runs(&mut slow, [6.0, 11.0, 18.0, 25.0], 200);
    assert_eq!(preset(&slow), "Balanced");
    assert!(slow.says("Balanced"), "{:?}", slow.texts());
    let picked = |bench: &Bench| bench.cx.player_settings().picked_preset.clone();
    assert_eq!(picked(&slow).as_deref(), Some("Balanced"));
    slow.focus_down_to("row:2");
    slow.frames(1);
    assert!(recommends(&mut slow));
    let mut weak = first_run("front-tunes-weak");
    runs(&mut weak, [40.0; 4], 400);
    assert_eq!(preset(&weak), "Performance");
    let mut chosen = first_run("front-tunes-chosen");
    runs(&mut chosen, [40.0; 4], 10);
    chosen.focus_down_to("row:2");
    chosen.press(Key::ArrowLeft);
    let chose = preset(&chosen);
    chosen.frames(1);
    assert!(!recommends(&mut chosen));
    runs(&mut chosen, [40.0; 4], 400);
    assert_eq!(preset(&chosen), chose);
    let mut fast = first_run("front-tunes-fast");
    runs(&mut fast, [8.0; 4], 200);
    assert_eq!(preset(&fast), "Cinematic");
    assert_eq!(picked(&fast), None);
    // A window that's still to fill its monitor isn't timed, quick as it is at its first size.
    let mut fills = first_run("front-tunes-fills");
    fills.cx.ui.front.fills = true;
    runs(&mut fills, [8.0; 4], 200);
    fills.cx.ui.front.fills = false;
    runs(&mut fills, [6.0, 11.0, 18.0, 25.0], 200);
    assert_eq!(preset(&fills), "Balanced");
    // An unfocused window isn't timed either, so background throttling doesn't lower the preset.
    let mut away = first_run("front-tunes-away");
    away.cx.ui.front.away = true;
    runs(&mut away, [40.0; 4], 200);
    assert_eq!(preset(&away), "Cinematic");
    away.cx.ui.front.away = false;
    runs(&mut away, [6.0, 11.0, 18.0, 25.0], 200);
    assert_eq!(preset(&away), "Balanced");
}

/// A first run on a machine that the lowest preset is too much for takes the render scale down
/// until the machine runs it, and the page shows it. A scale that a flag set holds.
#[test]
fn a_first_run_takes_the_scale_down_past_the_lowest_preset() {
    // The GPU's time goes with the pixels, or with `flat` milliseconds whatever the scale.
    let runs = |bench: &mut Bench, flat: Option<f32>, frames: u32| {
        for _ in 0..frames {
            let scale = bench.cx.render_scale();
            let ms = flat.unwrap_or(30.0 * scale * scale);
            (bench.cx.frame.perf).took(Duration::from_secs_f32(ms / 1_000.0));
            bench.frames(1);
        }
    };
    let mut slow = first_run("front-tunes-scale");
    runs(&mut slow, None, 400);
    assert_eq!(preset(&slow), "Performance");
    // 13 ms of 30 keeps about 0.66 of each side, where the GPU takes 12.7 ms.
    let settings = slow.cx.player_settings();
    let scales = (settings.render_scale, settings.picked_render_scale);
    assert_eq!(scales, (None, Some(0.65)));
    assert_eq!(slow.cx.render_scale(), 0.65);
    assert!(
        slow.says("Render resolution") && slow.says("65%"),
        "{:?}",
        slow.texts()
    );
    let mut flagged = first_run("front-tunes-flag");
    flagged.cx.set_render_scale(0.5);
    runs(&mut flagged, Some(40.0), 400);
    assert_eq!(preset(&flagged), "Performance");
    assert_eq!(flagged.cx.player_settings().picked_render_scale, None);
    assert_eq!(flagged.cx.render_scale(), 0.5);
    assert!(!flagged.says("Render resolution"));
}

/// What a tick asks is carried out when it can be: in a new level's first ticks, after a session as
/// another's guest, from a host's pause, whose world runs on, and once a pause is over that came in
/// the same frame.
#[test]
fn what_a_tick_asks_isnt_lost() {
    let forest = |world: &mut crate::World| world.open_level("scenes/forest.ron");
    let there = |bench: &Bench| bench.cx.world().scene() == Some("scenes/forest.ron");

    let mut new = loading("front-asks-new");
    let before = new.changes();
    while new.changes() == before {
        new.frames(1);
    }
    new.in_tick(forest);
    new.seconds(3.0);
    assert!(there(&new) && new.stage() == Stage::Play, "a new level");

    let mut guest = Bench::in_play("front-asks-guest", with_levels());
    guest.cx.session.took_world = true;
    guest.in_tick(forest);
    guest.seconds(2.0);
    assert!(there(&guest), "once a guest");

    let mut host = Bench::in_play("front-asks-host", with_levels());
    host.cx.set_networked(true);
    let _ = host.send(&Event::Focused(false));
    host.seconds(0.5);
    assert!(host.stage() == Stage::Pause && !host.cx.world_held());
    host.in_tick(forest);
    host.seconds(0.2);
    let _ = host.send(&Event::Focused(true));
    host.seconds(2.0);
    assert!(there(&host) && host.stage() == Stage::Play, "a host");

    let mut pauses = Bench::in_play("front-asks-pauses", with_levels());
    pauses.in_tick(forest);
    pauses.press(Key::Escape);
    pauses.seconds(1.0);
    assert!(!there(&pauses) && pauses.stage() == Stage::Pause);
    pauses.press(Key::Escape);
    pauses.seconds(2.0);
    assert!(there(&pauses) && pauses.stage() == Stage::Play, "a pause");
}

/// A level that asks for the next at every tick until it goes opens it once, with menus and
/// without.
#[test]
fn a_level_that_asks_at_each_tick_goes_once() {
    for (name, opens) in [
        ("front-each-asleep", crate::front_end::Opens::Asleep),
        ("front-each-awake", crate::front_end::Opens::InPlay),
    ] {
        let mut bench = match opens {
            crate::front_end::Opens::Asleep => Bench::asleep(name, with_levels()),
            _ => Bench::in_play(name, with_levels()),
        };
        let changes = bench.changes();
        for _ in 0..150 {
            bench.in_tick(|world| {
                if world.scene() != Some("scenes/forest.ron") {
                    world.open_level("scenes/forest.ron");
                }
            });
            bench.frames(1);
        }
        assert_eq!(bench.changes(), changes + 1, "{name}");
    }
}

/// A window that's closed on progress that isn't saved asks though it's minimized, and though
/// another question shows. That one is answered as Back answers it.
#[test]
fn closing_never_loses_progress_unasked() {
    let mut minimized = Bench::in_play("front-closes-minimized", with_levels());
    let _ = minimized.send(&Event::Minimized);
    assert!(
        minimized.send(&Event::CloseRequested).is_continue(),
        "saved"
    );
    minimized.cx.set_unsaved(true);
    assert!(minimized.send(&Event::CloseRequested).is_break());
    assert_eq!(minimized.page(), Some(Page::Ask));

    let mut asked = Bench::in_play("front-closes-asked", with_levels());
    asked.cx.set_unsaved(true);
    asked.press(Key::Escape);
    asked.seconds(0.5);
    asked.focus_down_to("entry:restart");
    asked.press(Key::Enter);
    assert_eq!(asked.page(), Some(Page::Ask));
    let changes = asked.changes();
    assert!(asked.send(&Event::CloseRequested).is_break());
    asked.seconds(1.0);
    assert!(
        asked.says("QUIT") || asked.says("Quit"),
        "{:?}",
        asked.texts()
    );
    assert_eq!((asked.stage(), asked.changes()), (Stage::Pause, changes));
    assert!(asked.send(&Event::CloseRequested).is_break());
    assert_eq!(asked.stage(), Stage::Leaving, "twice closes it");
}
