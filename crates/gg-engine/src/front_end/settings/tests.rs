use gg_core::math::Vec2;
use gg_ui::Kind;

use super::*;
use crate::front_end::FrontEnd;
use crate::front_end::flow::Stage;
use crate::front_end::screen::Page;
use crate::front_end::testing::{Bench, screens};
use crate::render_thread::Extracted;
use crate::{CameraShake, Event, GameSettingKind, Key, PadButton, Viewpoint, WindowMode};

/// A game with a setting of each kind of its own.
fn game() -> FrontEnd {
    let own = |name: &str, kind| GameSetting {
        name: name.to_owned(),
        label: name.to_uppercase(),
        help: format!("All about {name}."),
        kind,
    };
    let options = ["Easy", "Hard"].map(str::to_owned).to_vec();
    FrontEnd::new("GAME")
        .setting(own("gore", GameSettingKind::Toggle { default: true }))
        .setting(own(
            "skill",
            GameSettingKind::Choice {
                options,
                default: 0,
            },
        ))
        .setting(own(
            "fov",
            GameSettingKind::Slider {
                range: [60.0, 110.0],
                step: 5.0,
                default: 90.0,
            },
        ))
}

impl Bench {
    /// A windowed run on the settings page, opened from the main menu.
    fn at_settings(name: &str) -> Self {
        let mut bench = Self::at_menu(name, game());
        bench.cx.ui.front.window = Some(screens(WindowMode::Windowed));
        bench.focus_down_to("entry:settings");
        bench.press(Key::Enter);
        bench.seconds(0.5);
        assert_eq!(bench.page(), Some(Page::Settings));
        bench
    }

    /// Turns to the tab with the key `tab`.
    fn turn_to(&mut self, tab: &str) {
        for _ in 0..Tab::ALL.len() {
            if self.tab() == tab {
                return;
            }
            self.press(Key::KeyE);
        }
        panic!("no way to {tab}");
    }

    /// The key of the tab that's chosen.
    fn tab(&mut self) -> String {
        let page = self.ui().ui(&mut self.cx).inspect();
        let chosen = page.nodes.iter().find(|node| {
            let name = node.name.unwrap_or_default();
            name.starts_with("tab:") && node.states.contains(&"selected")
        });
        let name = chosen.and_then(|node| node.name).expect("a chosen tab");
        key_of(name).expect("its key").to_owned()
    }

    /// Goes to the row of `setting`, on its tab.
    fn go_to(&mut self, setting: Setting) {
        let tabs = Tab::ALL.into_iter();
        let mut tabs = tabs.filter(|tab| tab.settings().any(|other| other == setting));
        self.turn_to(tabs.next().expect("its tab").id());
        self.frames(2);
        self.focus_down_to(&format!("row:{}", setting.id()));
    }

    fn shows(&mut self, text: &str) -> bool {
        self.texts().iter().any(|shown| shown == text)
    }

    fn settings(&self) -> PlayerSettings {
        self.cx.player_settings().clone()
    }

    fn window(&self) -> Screens {
        self.cx.ui.front.window.clone().expect("a window")
    }
}

/// Each setting has its row on its tab, in the shape it says, with its name and its value. The
/// focused one's help is beside it. The game's own are on a tab of theirs, which a game without any
/// doesn't have.
#[test]
fn every_setting_has_its_row() {
    let mut bench = Bench::at_settings("settings-rows");
    let mut on = bench.settings();
    on.hdr = true;
    bench.cx.set_player_settings(on);
    let mut seen = 0;
    for tab in Tab::ALL {
        bench.turn_to(tab.id());
        bench.frames(2);
        let settings = bench.settings();
        let screens = bench.window();
        for setting in tab.settings() {
            let name = format!("row:{}", setting.id());
            let (kind, _, texts) = bench.control(&name).unwrap_or_else(|| panic!("{name}"));
            let expected = match setting.shape() {
                _ if setting.locked(&screens).is_some() => Kind::Stepper,
                Shape::Toggle => Kind::Toggle,
                Shape::Choice => Kind::Stepper,
                Shape::Slider => Kind::Slider,
            };
            assert_eq!(kind, expected, "{setting:?}");
            let mut value = String::new();
            setting.write(&settings, &screens, &mut value);
            assert!(
                texts.iter().any(|text| text == setting.label()),
                "{texts:?}"
            );
            assert!(texts.contains(&value), "{setting:?} at {value}: {texts:?}");
            bench.go_to(setting);
            bench.frames(1);
            assert_eq!(bench.focused(), Some(name));
            let help = bench.texts().join(" ").replace('\n', " ");
            assert!(help.contains(setting.help()), "{setting:?}: {help}");
            seen += 1;
        }
    }
    assert_eq!(seen, 47);
    for (name, kind) in [
        ("row:own0", Kind::Toggle),
        ("row:own1", Kind::Stepper),
        ("row:own2", Kind::Slider),
    ] {
        assert_eq!(bench.control(name).expect("a row").0, kind, "{name}");
    }
    bench.focus_down_to("row:own1");
    bench.press(Key::ArrowRight);
    assert_eq!(bench.cx.game_setting("skill"), Some(1.0));
    assert!(bench.shows("All about skill."));

    let mut plain = Bench::at_menu("settings-no-own", FrontEnd::new("GAME"));
    plain.focus_down_to("entry:settings");
    plain.press(Key::Enter);
    plain.frames(2);
    assert!(plain.control("tab:game").is_none());
    plain.press(Key::KeyQ);
    assert_eq!(plain.tab(), "accessibility", "round, past the missing one");
}

/// A step of each setting's row reaches what acts on it, not only the settings, and reset takes it
/// back.
#[test]
fn every_setting_reaches_what_acts_on_it() {
    let mut bench = Bench::at_settings("settings-act");
    // As a windowed run starts, by the settings it reads.
    bench.cx.set_vsync(true);
    let mut on = bench.settings();
    on.hdr = true;
    bench.cx.set_player_settings(on);
    let all = Tab::ALL.into_iter().flat_map(Tab::settings);
    for setting in all {
        // The window's are asked about, and `a_display_is_kept_only_if_the_player_says` has them.
        let asks = [
            Setting::WindowMode,
            Setting::Display,
            Setting::WindowSize,
            Setting::Hdr,
        ];
        if asks.contains(&setting) || setting.locked(&bench.window()).is_some() {
            continue;
        }
        bench.go_to(setting);
        let before = acted_on(&mut bench, setting);
        bench.press(Key::ArrowLeft);
        if acted_on(&mut bench, setting) == before {
            bench.press(Key::ArrowRight);
        }
        let after = acted_on(&mut bench, setting);
        assert_ne!(after, before, "{setting:?} does nothing");
        bench.press(Key::KeyR);
        let reset = acted_on(&mut bench, setting);
        assert_eq!(reset, before, "{setting:?} stays after its reset");
    }
}

/// What acts on `setting`, as it is now.
fn acted_on(bench: &mut Bench, setting: Setting) -> String {
    let cx = &mut bench.cx;
    let drawn = |cx: &Context| {
        let mut frame = Extracted {
            bloom: 0.04,
            ambient_occlusion: Some(gg_renderer::AmbientOcclusion::default()),
            bounce_light: Some(gg_renderer::BounceLight::default()),
            reflections: Some(gg_renderer::Reflections::default()),
            fog: Some(gg_renderer::Fog::default()),
            depth_of_field: Some(gg_renderer::DepthOfField::default()),
            motion_blur: Some(gg_renderer::MotionBlur::default()),
            lens: gg_renderer::Lens {
                vignette: 1.0,
                ..gg_renderer::Lens::NONE
            },
            antialiasing: gg_renderer::Antialiasing::Smaa,
            ..Extracted::default()
        };
        cx.player_settings().limit(&mut frame);
        (
            cx.render_scale(),
            frame.bloom,
            frame.ambient_occlusion.is_some(),
            frame.bounce_light.is_some(),
            frame.reflections.is_some(),
            frame.fog.map(|fog| fog.volume),
            frame.depth_of_field.is_some(),
            frame.motion_blur.is_some(),
            frame.lens == gg_renderer::Lens::NONE,
            frame.antialiasing,
            frame.shadow_quality,
        )
    };
    match setting {
        Setting::WindowMode | Setting::Display | Setting::WindowSize => unreachable!("asked"),
        Setting::Vsync => cx.vsync().to_string(),
        Setting::MaxFps => format!("{:?}", cx.max_fps()),
        Setting::Hdr
        | Setting::PaperWhite
        | Setting::Peak
        | Setting::Brightness
        | Setting::ColorFilter => format!("{:?}", cx.display_output()),
        // What's over play reads it as it draws.
        Setting::ShowFps => cx.player_settings().show_fps.to_string(),
        Setting::DynamicResolution => format!("{:?}", cx.dynamic_frame_time()),
        Setting::Preset
        | Setting::RenderScale
        | Setting::Antialiasing
        | Setting::Shadows
        | Setting::GlobalIllumination
        | Setting::AmbientOcclusion
        | Setting::Reflections
        | Setting::VolumetricFog
        | Setting::Bloom
        | Setting::DepthOfField
        | Setting::MotionBlur
        | Setting::LensEffects => format!("{:?}", drawn(cx)),
        Setting::Sound | Setting::MainVolume => cx.player_volume(Bus::Main).to_string(),
        Setting::Speakers => format!("{:?}", cx.chosen_speakers()),
        // The next run reads it as it starts. `a_new_gpu_asks_to_restart` has the restart.
        Setting::Gpu => format!("{:?}", cx.player_settings().gpu),
        // So does it. `screen`'s tests have the launcher.
        Setting::Launcher => cx.player_settings().launcher.to_string(),
        Setting::MusicVolume => cx.player_volume(Bus::Music).to_string(),
        Setting::SoundsVolume => cx.player_volume(Bus::Sounds).to_string(),
        Setting::InterfaceVolume => cx.player_volume(Bus::Interface).to_string(),
        Setting::MuteInBackground => {
            let _ = bench.send(&Event::Focused(false));
            let away = bench.cx.player_volume(Bus::Main);
            let _ = bench.send(&Event::Focused(true));
            assert_eq!(bench.cx.player_volume(Bus::Main), 1.0, "back");
            away.to_string()
        }
        Setting::LookSensitivity
        | Setting::InvertLook
        | Setting::StickSensitivity
        | Setting::InvertStick => {
            let mut grab = crate::CursorGrab::default();
            let button = crate::MouseButton::Left;
            let pressed = true;
            grab.event(cx, &Event::MouseButton { button, pressed });
            cx.player.pointers.by_stick =
                matches!(setting, Setting::StickSensitivity | Setting::InvertStick);
            let moved = grab.event(cx, &Event::MouseMotion { x: 1.0, y: 1.0 });
            cx.player.pointers.by_stick = false;
            let crate::Grab::Motion(delta) = moved else {
                panic!("{setting:?} gave {moved:?}");
            };
            if matches!(
                setting,
                Setting::LookSensitivity | Setting::StickSensitivity
            ) {
                delta.x.to_string()
            } else {
                delta.y.is_sign_negative().to_string()
            }
        }
        Setting::Prompts => {
            bench.press_pad(PadButton::Select);
            format!("{:?}", bench.cx.input_device())
        }
        Setting::Vibration => {
            // A button the page doesn't use, so that the pad's the last used.
            bench.press_pad(PadButton::Select);
            bench.cx.sample_rumble();
            let mix = bench.cx.mix_rumbles(true, std::time::Instant::now());
            format!("{:?}", mix.map(|shake| shake.map(|(strength, _)| strength)))
        }
        Setting::SoftwarePointer | Setting::PointerSize | Setting::ConfinePointer => {
            format!("{:?}", cx.pointer())
        }
        Setting::PauseInBackground => {
            let mut plays = Bench::in_play("settings-acts-plays", game());
            plays.cx.set_player_settings(bench.settings());
            let _ = plays.send(&Event::Focused(false));
            format!("{:?}", plays.stage())
        }
        Setting::TextSize => {
            bench.seconds(0.6);
            format!("{:?}", bench.rect("row:text_size").size)
        }
        // What UIs move by. gg-ui's own tests have what each does then.
        Setting::ReduceMotion => cx.ui_lent().1.ambient.reduce_motion.to_string(),
        Setting::Mono => cx.mono().to_string(),
        Setting::CameraShake => {
            let mut world = crate::World::default();
            let shake = CameraShake {
                trauma: 1.0,
                ..CameraShake::default()
            };
            let camera = world.spawn((shake,));
            let camera = world.id(camera).expect("its ID");
            let moved = |strength: f32| {
                let still = Viewpoint::default();
                let seen = crate::camera::shaken(&world, camera, still, 0.31, strength);
                (seen.position - still.position).length()
            };
            let share = moved(cx.player_settings().camera_shake) / moved(1.0);
            format!("{share:.2}")
        }
    }
}

/// HDR's rows come with a display that takes it, and those of its white and its peak with HDR on.
#[test]
fn hdr_s_rows_come_and_go() {
    let mut bench = Bench::at_settings("settings-hdr");
    let there = |bench: &mut Bench| {
        let rows = [Setting::Hdr, Setting::PaperWhite, Setting::Peak];
        rows.map(|row| bench.control(&format!("row:{}", row.id())).is_some())
    };
    assert_eq!(there(&mut bench), [true, false, false]);
    bench.go_to(Setting::Hdr);
    bench.press(Key::Enter);
    assert_eq!(bench.page(), Some(Page::Ask));
    bench.press(Key::ArrowUp);
    bench.press(Key::Enter);
    bench.frames(2);
    assert_eq!(there(&mut bench), [true; 3]);
    assert_eq!(bench.focused().as_deref(), Some("row:hdr"));
    // Turned off, the rows below it go and the focus stays.
    bench.press(Key::Enter);
    bench.frames(2);
    assert_eq!(bench.page(), Some(Page::Settings), "off asks nothing");
    assert_eq!(there(&mut bench), [true, false, false]);
    // A focused row that goes, as the window is dragged to a display without HDR, gives the focus
    // to one near it.
    bench.cx.ui.front.window.as_mut().expect("a window").hdr = false;
    bench.cx.set_hdr_supported(true);
    bench.frames(3);
    assert_eq!(there(&mut bench), [false; 3]);
    let focused = bench.focused().expect("a focus");
    assert!(Row::named(&focused).is_some(), "{focused}");
    assert!(bench.shows("V-Sync"), "the rest are there");
}

/// A held direction steps a slider faster and faster, and stops at its end. Back and forth lands on
/// the same steps. A fresh press goes round a choice, and a held one stops at its end.
#[test]
fn a_held_direction_goes_along_and_stops_at_the_end() {
    let mut bench = Bench::at_settings("settings-holds");
    bench.go_to(Setting::MusicVolume);
    bench.press(Key::ArrowLeft);
    assert_eq!(bench.settings().music_volume, 0.95);
    bench.hold(Key::ArrowLeft, 3.0);
    assert_eq!(bench.settings().music_volume, 0.0);
    assert!(bench.shows("0%"));

    let mut on = bench.settings();
    on.hdr = true;
    on.paper_white = 80.0;
    bench.cx.set_player_settings(on);
    bench.turn_to("display");
    bench.go_to(Setting::PaperWhite);
    bench.press(Key::ArrowRight);
    assert_eq!(bench.settings().paper_white, 81.0, "one step at a time");
    bench.hold(Key::ArrowRight, 4.0);
    assert_eq!(bench.settings().paper_white, 480.0, "400 steps in 4 s");

    bench.go_to(Setting::Antialiasing);
    let chosen = |bench: &Bench| bench.settings().antialiasing;
    bench.hold(Key::ArrowRight, 2.0);
    assert_eq!(chosen(&bench), crate::AntialiasingChoice::Temporal);
    bench.press(Key::ArrowRight);
    assert_eq!(chosen(&bench), crate::AntialiasingChoice::Game, "round");
}

/// The mouse drags a slider: its value follows at once, in steps, and the slider settles on the
/// last of them. A click elsewhere on the row changes nothing.
#[test]
fn the_mouse_drags_a_slider() {
    let mut bench = Bench::at_settings("settings-drags");
    bench.turn_to("audio");
    bench.seconds(0.5);
    let row = bench.rect("row:music_volume");
    // Its track is 7 ems of 28 units at the row's end, less the row's padding.
    let (wide, end) = (7.0 * 28.0, row.end().x - 20.0);
    let along = |share: f32| Vec2::new(end - wide * (1.0 - share), row.middle().y);
    bench.point(row.at + Vec2::new(30.0, 20.0));
    for pressed in [true, false] {
        bench.main_button(pressed);
    }
    assert_eq!(bench.settings().music_volume, 1.0, "on its name");
    bench.point(along(0.5));
    bench.main_button(true);
    assert_eq!(bench.settings().music_volume, 0.5);
    assert!(bench.shows("50%"));
    bench.point(along(0.262));
    assert_eq!(bench.settings().music_volume, 0.25);
    let shown = |bench: &mut Bench| {
        let ui = bench.ui();
        match ui.value(&mut bench.cx, "row:music_volume") {
            Ok(UiValue::Number(at)) => at,
            other => panic!("{other:?}"),
        }
    };
    assert!(
        (shown(&mut bench) - 0.262).abs() < 0.01,
        "under the pointer"
    );
    bench.point(along(-2.0));
    assert_eq!(bench.settings().music_volume, 0.0, "past its end");
    bench.point(along(0.262));
    bench.main_button(false);
    bench.seconds(0.5);
    assert_eq!(shown(&mut bench), 0.25);
    assert_eq!(bench.settings().music_volume, 0.25);
    // Held still a while before it's let go, it settles too.
    bench.point(along(0.512));
    bench.main_button(true);
    bench.seconds(2.0);
    bench.main_button(false);
    bench.seconds(0.5);
    assert_eq!(
        (shown(&mut bench), bench.settings().music_volume),
        (0.5, 0.5)
    );
}

/// Q and E, the shoulders and a click each turn the tab, going round. A key or a button takes the
/// focus to the row the tab was left on, and a click leaves it under the pointer. The page comes
/// back to the row it was left on.
#[test]
fn tabs_turn_by_every_device() {
    let mut bench = Bench::at_settings("settings-tabs");
    assert_eq!(bench.tab(), "display");
    assert_eq!(bench.focused().as_deref(), Some("row:window_mode"));
    bench.press(Key::KeyE);
    assert_eq!(bench.tab(), "graphics");
    assert!(
        bench.shows(Setting::Preset.label()),
        "the panel turns with it"
    );
    bench.seconds(0.6);
    assert!(bench.shows("Bloom"));
    assert!(!bench.shows("V-Sync"), "the other's rows left");
    bench.focus_down_to("row:bloom");
    bench.press(Key::KeyQ);
    bench.press(Key::KeyQ);
    assert_eq!(bench.tab(), "game");
    bench.press_pad(PadButton::RightShoulder);
    bench.press_pad(PadButton::RightShoulder);
    bench.frames(2);
    assert_eq!(bench.tab(), "graphics");
    assert_eq!(bench.focused().as_deref(), Some("row:bloom"));
    bench.press_pad(PadButton::LeftShoulder);
    assert_eq!(bench.tab(), "display");
    bench.click("tab:audio");
    assert_eq!(bench.tab(), "audio");
    bench.frames(3);
    assert_eq!(bench.focused().as_deref(), Some("tab:audio"));
    assert!(
        bench.shows(Setting::Sound.help()),
        "the panel is about the tab's first row"
    );
    bench.click("next");
    assert_eq!(bench.tab(), "controls");
    assert_eq!(bench.focused().as_deref(), Some("next"));
    bench.click("tab:audio");
    bench.focus_down_to("row:music_volume");
    bench.press(Key::Escape);
    assert_eq!(bench.page(), Some(Page::Menu));
    bench.press(Key::Enter);
    bench.frames(2);
    assert_eq!(bench.tab(), "audio");
    assert_eq!(bench.focused().as_deref(), Some("row:music_volume"));
}

/// On a display that takes HDR, Calibrate display opens the steps a first run sets the picture by.
/// Back from their first step comes back, and Continue on their last keeps what they set.
#[test]
fn calibrate_display_sets_the_picture_again() {
    let mut bench = Bench::at_settings("settings-calibrate");
    bench.cx.set_hdr_supported(true);
    bench.focus_down_to("row:calibrate");
    bench.frames(1);
    assert!(bench.shows("Adjusts HDR and brightness one step at a time."));
    let open = |bench: &mut Bench| {
        bench.press(Key::Enter);
        bench.frames(1);
        assert_eq!(bench.page(), Some(Page::Calibrate));
        assert_eq!(bench.focused().as_deref(), Some("row"));
    };
    open(&mut bench);
    assert!(bench.shows("Back"), "its first step has one");
    bench.press(Key::Escape);
    bench.frames(1);
    assert_eq!(bench.page(), Some(Page::Settings));
    assert_eq!(bench.focused().as_deref(), Some("row:calibrate"));
    // With HDR left off, brightness is the next step and the last.
    open(&mut bench);
    for _ in 0..2 {
        bench.focus_down_to("continue");
        bench.press(Key::Enter);
        bench.frames(1);
        if bench.page() == Some(Page::Calibrate) {
            assert!(bench.shows("Brightness"));
            bench.press(Key::ArrowLeft);
        }
    }
    assert_eq!(bench.page(), Some(Page::Settings));
    assert_eq!(bench.settings().brightness, 0.95);
    bench.seconds(0.5);
    let kept = std::fs::read_to_string(bench.kept("settings.ron")).expect("kept");
    assert!(kept.contains("brightness: 0.95"), "{kept}");
}

/// What Calibrate display sets is kept though a pad's Start closes the pause from it, or the run
/// ends: brightness as it's set, and HDR once the player says to keep it.
#[test]
fn calibrate_display_keeps_what_it_sets_however_it_closes() {
    let mut bench = Bench::in_play("settings-calibrate-start", game());
    bench.cx.ui.front.window = Some(screens(WindowMode::Windowed));
    bench.cx.set_hdr_supported(true);
    let open = |bench: &mut Bench| {
        bench.press_pad(PadButton::Start);
        bench.focus_down_to("entry:settings");
        bench.press_pad(PadButton::South);
        bench.frames(2);
        bench.focus_down_to("row:calibrate");
        bench.press_pad(PadButton::South);
        bench.frames(1);
        assert_eq!(bench.page(), Some(Page::Calibrate));
    };
    let kept = |bench: &Bench| {
        let text = std::fs::read_to_string(bench.kept("settings.ron")).unwrap_or_default();
        let has = |setting: &str| text.contains(setting);
        (has("brightness: 0.95"), has("hdr: true"))
    };
    // With HDR left off, brightness is the next step.
    open(&mut bench);
    bench.focus_down_to("continue");
    bench.press_pad(PadButton::South);
    bench.frames(1);
    bench.press_pad(PadButton::DPadLeft);
    bench.press_pad(PadButton::Start);
    assert_eq!(bench.stage(), Stage::Play);
    bench.cx.keep_settled(0.0, true);
    assert_eq!(kept(&bench), (true, false));
    open(&mut bench);
    bench.press_pad(PadButton::South);
    assert_eq!(bench.page(), Some(Page::Ask));
    bench.cx.keep_settled(0.0, true);
    assert_eq!(kept(&bench), (true, false), "not until it's answered");
    bench.press_pad(PadButton::DPadUp);
    bench.press_pad(PadButton::South);
    assert_eq!(bench.page(), Some(Page::Calibrate));
    bench.press_pad(PadButton::Start);
    bench.cx.keep_settled(0.0, true);
    assert_eq!(kept(&bench), (true, true));
}

/// A GPU other than the one in use asks whether to restart, where the game can start again. Later
/// keeps it for the next start, and the one in use asks nothing.
#[test]
fn a_new_gpu_asks_to_restart() {
    let mut bench = Bench::at_settings("settings-gpu");
    bench.cx.ui.front.again = crate::hang::Again::new(Vec::new());
    bench.go_to(Setting::Gpu);
    bench.frames(1);
    assert!(bench.shows("In use: Big GPU"));
    bench.press(Key::ArrowRight);
    assert_eq!(bench.page(), Some(Page::Settings), "the one in use");
    assert_eq!(bench.settings().gpu.as_deref(), Some("Big GPU"));
    bench.press(Key::ArrowRight);
    assert_eq!(bench.page(), Some(Page::Ask));
    assert!(bench.shows("Restart now?"));
    bench.press(Key::Enter);
    assert_eq!(bench.page(), Some(Page::Settings), "later");
    assert_eq!(bench.settings().gpu.as_deref(), Some("Small GPU"));
    assert_eq!(bench.stage(), Stage::Menu);
}

/// Restarting for a GPU from a pause says what it would lose, as every way out of a level does.
#[test]
fn a_new_gpu_s_restart_says_what_it_loses() {
    let says = |name: &str, networked: bool| {
        let mut bench = Bench::in_play(name, game());
        bench.cx.ui.front.window = Some(screens(WindowMode::Windowed));
        bench.cx.ui.front.again = crate::hang::Again::new(Vec::new());
        bench.cx.set_networked(networked);
        bench.cx.set_unsaved(true);
        bench.press(Key::Escape);
        bench.focus_down_to("entry:settings");
        bench.press(Key::Enter);
        bench.go_to(Setting::Gpu);
        bench.press(Key::ArrowRight);
        bench.press(Key::ArrowRight);
        assert_eq!(bench.page(), Some(Page::Ask));
        bench.frames(1);
        bench.texts().join(" ")
    };
    let alone = says("settings-gpu-unsaved", false);
    assert!(alone.contains("Unsaved progress will be lost."), "{alone}");
    let session = says("settings-gpu-session", true);
    assert!(session.contains("You'll leave the session."), "{session}");
}

/// In the launcher, the window's rows choose the game's window at once. They ask nothing of the
/// launcher's own window and no question, and another GPU asks no restart: the game starts on it.
#[test]
fn the_launchers_rows_choose_the_games_window() {
    let mut bench = Bench::launching("settings-launcher");
    bench.cx.ui.front.window = Some(screens(WindowMode::Windowed));
    bench.cx.ui.front.again = crate::hang::Again::new(Vec::new());
    let chosen = |bench: &Bench| bench.cx.ui.front.launch.clone().expect("the launcher's");
    bench.click("row:window_mode");
    assert_eq!(bench.focused().as_deref(), Some("row:window_mode"));
    assert!(!chosen(&bench).fullscreen);
    bench.press(Key::ArrowRight);
    assert!(chosen(&bench).fullscreen, "chosen at once");
    assert!(bench.shows("2560 × 1440"), "the display's size");
    bench.press(Key::ArrowDown);
    bench.press(Key::ArrowRight);
    assert_eq!(chosen(&bench).monitor, 1);
    bench.seconds(WINDOW_RESTS + 0.5);
    assert_eq!(bench.page(), Some(Page::Launcher), "nothing asked");
    assert_eq!(bench.window().mode, Some(WindowMode::Windowed));
    assert_eq!(bench.window().monitor, 0);
    bench.press(Key::ArrowUp);
    bench.press(Key::ArrowLeft);
    assert!(!chosen(&bench).fullscreen);
    bench.focus_down_to("row:window_size");
    bench.press(Key::ArrowRight);
    assert_eq!(chosen(&bench).windowed, [1280, 800]);
    assert_eq!(bench.window().size, [1280, 720], "the launcher's own");
    bench.focus_down_to("row:gpu");
    bench.press(Key::ArrowRight);
    bench.press(Key::ArrowRight);
    assert_eq!(bench.settings().gpu.as_deref(), Some("Small GPU"));
    assert_eq!(bench.page(), Some(Page::Launcher), "no restart asked");
}

/// A changed window asks to be kept, once the player stops stepping it, and goes back by itself
/// after 15 s. So does HDR as it's turned on, which isn't kept for the next run until then.
#[test]
fn a_display_is_kept_only_if_the_player_says() {
    let full = |monitor| WindowMode::Fullscreen { monitor };
    let mut bench = Bench::at_settings("settings-keeps");
    bench.press(Key::ArrowRight);
    assert!(bench.shows("Fullscreen"), "shown at once");
    assert_eq!(bench.window().mode, Some(WindowMode::Windowed), "not yet");
    bench.seconds(WINDOW_RESTS + 0.1);
    assert_eq!(bench.window().mode, Some(full(None)));
    assert_eq!(bench.page(), Some(Page::Ask));
    bench.seconds(KEEPS - 1.0);
    assert_eq!(bench.window().mode, Some(full(None)));
    bench.seconds(1.5);
    assert_eq!(bench.page(), Some(Page::Settings));
    assert_eq!(bench.window().mode, Some(WindowMode::Windowed));
    assert!(bench.shows("Windowed"));
    assert_eq!(bench.focused().as_deref(), Some("row:window_mode"));

    // Kept, the rows follow: the size is the display's, and another display may be chosen.
    bench.press(Key::ArrowRight);
    bench.seconds(WINDOW_RESTS + 0.1);
    bench.press(Key::ArrowUp);
    bench.press(Key::Enter);
    bench.seconds(KEEPS + 1.0);
    assert_eq!(bench.window().mode, Some(full(None)));
    assert!(bench.shows("2560 × 1440"));
    bench.focus_down_to("row:display");
    bench.press(Key::ArrowRight);
    bench.seconds(WINDOW_RESTS + 0.1);
    assert_eq!(bench.window().monitor, 1);
    // Back answers no.
    bench.press(Key::Escape);
    assert_eq!(bench.window().monitor, 0);
    assert_eq!(bench.window().mode, Some(full(Some(0))));
    // A step there and back asks nothing.
    bench.press(Key::ArrowRight);
    bench.press(Key::ArrowLeft);
    bench.seconds(WINDOW_RESTS + 0.5);
    assert_eq!(bench.page(), Some(Page::Settings));

    // Several steps of a size are one change. Leaving before it's made makes it at once.
    bench.cx.ui.front.window = Some(screens(WindowMode::Windowed));
    bench.press(Key::Escape);
    bench.press(Key::Enter);
    bench.frames(2);
    bench.focus_down_to("row:window_size");
    for _ in 0..3 {
        bench.press(Key::ArrowRight);
    }
    assert_eq!(bench.window().size, [1280, 720]);
    assert!(bench.shows("1920 × 1080"));
    bench.press(Key::Escape);
    assert_eq!(bench.window().size, [1920, 1080]);
    assert_eq!(bench.page(), Some(Page::Ask));
    bench.press(Key::Escape);
    assert_eq!(bench.window().size, [1280, 720]);
    assert_eq!(bench.page(), Some(Page::Settings));

    let kept = crate::dirs::tests::Scratch::new("settings-keeps-state");
    bench.cx.keep_state_in(kept.0.clone());
    let reads = || std::fs::read_to_string(kept.0.join("settings.ron")).unwrap_or_default();
    bench.go_to(Setting::Hdr);
    bench.press(Key::Enter);
    assert!(bench.cx.display_output().hdr.is_some(), "it shows at once");
    assert_eq!(bench.page(), Some(Page::Ask));
    bench.seconds(KEEPS - 1.0);
    assert!(!reads().contains("hdr: true"), "{}", reads());
    bench.seconds(1.5);
    assert!(bench.cx.display_output().hdr.is_none());
    assert!(reads().contains("hdr: false"));
    bench.press(Key::Enter);
    bench.press(Key::ArrowUp);
    bench.press(Key::Enter);
    assert!(reads().contains("hdr: true"));
}

/// In a pause, Start goes on with the game from the settings, but not past a question that a
/// display hangs on.
#[test]
fn start_doesnt_leave_a_display_unanswered() {
    let mut bench = Bench::in_play("settings-start", game());
    bench.cx.ui.front.window = Some(screens(WindowMode::Windowed));
    bench.press_pad(PadButton::Start);
    bench.focus_down_to("entry:settings");
    bench.press_pad(PadButton::South);
    bench.frames(2);
    bench.press_pad(PadButton::DPadRight);
    bench.seconds(WINDOW_RESTS + 0.1);
    assert_eq!(bench.page(), Some(Page::Ask));
    bench.press_pad(PadButton::Start);
    assert_eq!(bench.page(), Some(Page::Ask));
    bench.seconds(KEEPS + 0.5);
    assert_eq!(bench.window().mode, Some(WindowMode::Windowed));
    // A step that wasn't made as Start closed the page is forgotten.
    bench.press_pad(PadButton::DPadRight);
    bench.press_pad(PadButton::Start);
    assert_eq!(bench.stage(), Stage::Play);
    bench.press_pad(PadButton::Start);
    bench.focus_down_to("entry:settings");
    bench.press_pad(PadButton::South);
    bench.seconds(1.0);
    assert_eq!(bench.page(), Some(Page::Settings));
    assert_eq!(bench.window().mode, Some(WindowMode::Windowed));
}

/// A tick that takes a session's paused player elsewhere leaves no display untaken back: a question
/// about one that nobody answered is answered as Back answers it.
#[test]
fn a_tick_s_level_doesnt_leave_a_display_unanswered() {
    let mut bench = Bench::in_play("settings-tick-leaves", game());
    bench.cx.ui.front.window = Some(screens(WindowMode::Windowed));
    bench.cx.set_networked(true);
    let open = |bench: &mut Bench| {
        bench.press(Key::Escape);
        bench.focus_down_to("entry:settings");
        bench.press(Key::Enter);
        bench.frames(2);
    };
    let leave = |bench: &mut Bench, asks: bool, does: fn(&mut crate::World), stage| {
        assert_eq!(bench.page() == Some(Page::Ask), asks);
        bench.in_tick(does);
        bench.seconds(3.0);
        assert_eq!(bench.stage(), stage);
        assert_eq!(bench.window().mode, Some(WindowMode::Windowed));
        assert!(!bench.cx.ui.front.tries_window && !bench.settings().hdr);
    };
    let forest = |world: &mut crate::World| world.open_level("scenes/forest.ron");
    let caves = |world: &mut crate::World| world.open_level("scenes/caves.ron");
    open(&mut bench);
    bench.press(Key::ArrowRight);
    bench.seconds(WINDOW_RESTS + 0.1);
    leave(&mut bench, true, forest, Stage::Play);
    // A step that only asks as the picture darkens.
    open(&mut bench);
    bench.press(Key::ArrowRight);
    bench.seconds(WINDOW_RESTS - 0.1);
    leave(&mut bench, false, caves, Stage::Play);
    open(&mut bench);
    bench.go_to(Setting::Hdr);
    bench.press(Key::Enter);
    leave(&mut bench, true, |world| world.leave_level(), Stage::Menu);
}

/// A row resets by R. The row at a tab's end resets the tab and no other, once it's asked.
#[test]
fn a_row_and_a_tab_reset() {
    let mut bench = Bench::at_settings("settings-resets");
    let mut changed = bench.settings();
    changed.bloom = false;
    changed.render_scale = Some(0.5);
    changed.music_volume = 0.3;
    changed.game.insert("gore".to_owned(), 0.0);
    bench.cx.set_player_settings(changed);
    bench.go_to(Setting::Bloom);
    assert!(bench.shows("Reset"));
    bench.press(Key::KeyR);
    assert!(bench.settings().bloom && bench.settings().render_scale == Some(0.5));
    assert!(!bench.shows("Reset"), "there's nothing more to");
    bench.focus_down_to("row:reset-graphics");
    bench.press(Key::Enter);
    assert_eq!(bench.page(), Some(Page::Ask));
    bench.press(Key::Enter);
    assert_eq!(bench.settings().render_scale, Some(0.5), "Cancel is first");
    bench.press(Key::Enter);
    bench.press(Key::ArrowUp);
    bench.press(Key::Enter);
    assert_eq!(bench.settings().render_scale, None);
    assert_eq!(bench.settings().music_volume, 0.3);
    bench.turn_to("game");
    bench.frames(2);
    bench.focus_down_to("row:own0");
    assert_eq!(bench.cx.game_setting("gore"), Some(0.0));
    bench.press(Key::KeyR);
    assert_eq!(bench.cx.game_setting("gore"), Some(1.0));
}

/// In a pause, the audio tab is heard as it is, and the others muffled. A volume plays a sound at
/// its new level once it stops, and not before.
#[test]
fn volumes_are_heard_as_they_are_set() {
    let mut bench = Bench::in_play("settings-heard", game());
    bench.press(Key::Escape);
    bench.focus_down_to("entry:settings");
    bench.press(Key::Enter);
    bench.seconds(0.5);
    assert!(bench.shell().muffles());
    bench.turn_to("audio");
    bench.frames(2);
    assert!(!bench.shell().muffles());
    let sampled = |bench: &Bench| bench.shell().shared().cues.sampled.take();
    for (setting, bus) in [
        (Setting::MainVolume, Bus::Main),
        (Setting::MusicVolume, Bus::Music),
        (Setting::SoundsVolume, Bus::Sounds),
        (Setting::InterfaceVolume, Bus::Interface),
    ] {
        bench.go_to(setting);
        bench.hold(Key::ArrowLeft, 0.8);
        assert!(sampled(&bench).is_empty(), "{bus:?} as it moves");
        bench.seconds(0.4);
        assert_eq!(sampled(&bench), [bus]);
    }
    bench.seconds(1.0);
    assert!(sampled(&bench).is_empty(), "once");
    bench.press(Key::KeyE);
    bench.frames(2);
    assert!(bench.shell().muffles());
}

/// The run is silent while another window has the focus, if the player has it so. Else it's as loud
/// as they set it.
#[test]
fn a_run_in_the_background_is_silent_if_the_player_has_it_so() {
    let mut bench = Bench::at_menu("settings-away", game());
    let mut settings = bench.settings();
    settings.main_volume = 0.5;
    bench.cx.set_player_settings(settings.clone());
    let away = |bench: &mut Bench, away: bool| {
        let _ = bench.send(&Event::Focused(!away));
        bench.cx.player_volume(Bus::Main)
    };
    assert_eq!(
        [away(&mut bench, true), away(&mut bench, false)],
        [0.0, 0.5]
    );
    settings.mute_in_background = false;
    bench.cx.set_player_settings(settings);
    assert_eq!(
        [away(&mut bench, true), away(&mut bench, false)],
        [0.5, 0.5]
    );
}

/// What can't be changed now takes the focus, says why and refuses.
#[test]
fn a_row_that_cant_act_says_why() {
    let mut bench = Bench::at_settings("settings-locked");
    bench.focus_down_to("row:display");
    bench.frames(1);
    let why = Setting::Display.locked(&bench.window()).expect("windowed");
    assert!(bench.texts().join(" ").replace('\n', " ").contains(why));
    bench.press(Key::ArrowRight);
    bench.press(Key::Enter);
    bench.seconds(1.0);
    assert_eq!(bench.page(), Some(Page::Settings));
    assert_eq!(bench.window().monitor, 0);
}

/// Every tab keeps inside the view, its panel too, and clear of the footer, at each shape of view
/// and the largest text.
#[test]
fn the_page_stays_in_the_view() {
    let mut bench = Bench::at_settings("settings-views");
    for (size, text_size) in Bench::PAGE_VIEWS {
        let mut settings = bench.settings();
        (settings.text_size, settings.hdr) = (text_size, true);
        bench.cx.set_player_settings(settings);
        bench.view(size);
        for tab in Tab::ALL {
            bench.seconds(0.5);
            assert_eq!(bench.tab(), tab.id());
            let name = format!("tab:{}", tab.id());
            bench.check_page_rows(&["tabs", &name, "next", "previous"]);
            bench.press(Key::KeyE);
        }
    }
}

/// At rest the page allocates nothing.
#[test]
fn a_page_at_rest_allocates_nothing() {
    let mut bench = Bench::at_settings("settings-rests");
    for tab in Tab::ALL {
        bench.turn_to(tab.id());
        bench.seconds(1.5);
        let (allocated, ()) = crate::allocations::counted(|| bench.frames(60));
        assert_eq!(allocated, 0, "{tab:?}");
    }
}
