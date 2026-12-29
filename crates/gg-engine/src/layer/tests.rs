use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
#[cfg(feature = "dev")]
use std::sync::Mutex;

use gg_core::Error;
use gg_core::math::{Mat4, Vec2, Vec3};
#[cfg(feature = "dev")]
use gg_renderer::ColorGrading;
use gg_renderer::{Blend, Mipmaps, Sprite, Texture};

use super::frame::followed;
#[cfg(feature = "dev")]
use super::stack::Hot;
use super::stack::short_name;
use super::*;
#[cfg(feature = "dev")]
use crate::Name;
#[cfg(feature = "dev")]
use crate::assets;
use crate::assets::Asset;
use crate::audio::{self, Place, Sound, WorldAudioInternal};
use crate::camera::{Camera, PixelArt};
#[cfg(feature = "dev")]
use crate::cells::{Cell, CellState};
#[cfg(feature = "dev")]
use crate::edits::Edit;
#[cfg(feature = "dev")]
use crate::font::{self, TextStyle};
#[cfg(feature = "dev")]
use crate::grid::Plane;
#[cfg(feature = "dev")]
use crate::hot_reload::{ReadTexture, Reloaded};
use crate::image;
use crate::model::Nodes;
#[cfg(feature = "dev")]
use crate::package;
#[cfg(feature = "dev")]
use crate::recording::Recorder;
use crate::render_thread::Extracted;
use crate::skins::Skins;
use crate::testing::Shared;
#[cfg(feature = "dev")]
use crate::testing::applying;
use crate::{Fog, Key, Projection, Transform, WorldAudio, render_thread};
use crate::{MeshDraw, Model, ModelNode, gltf};

// A game's own codes, as the tests' layers stand in for a game's.
gg_diag::codes! {
    /// A layer that can't go on.
    TEST_FAILED = "test.failed";
    /// A game that has no start scene.
    GAME_NO_START = "game.no_start";
}

fn handed_off(cx: &mut Context) -> Extracted {
    cx.draw_world(1.0, 0.0, 0);
    let mut frame = Extracted::default();
    let view = Viewport {
        origin: [0, 0],
        size: [64, 32],
    };
    cx.extract(&mut frame, view);
    frame
}

fn cut(cx: &mut Context) -> bool {
    handed_off(cx).cut
}

/// Where the viewport's grid draws.
///
/// Each cell that came in draws its cube's twelve edges, and so does each cell refused. Without
/// the grid, no cell draws.
#[cfg(feature = "dev")]
#[test]
fn the_cells_draw_where_the_viewport_s_grid_does() {
    use gg_core::math::IVec3;

    let mut cx = Context::seeded(1);
    let world = cx.world_mut();
    world.spawn(crate::Cells {
        folder: "cells".to_owned(),
        size: 10.0,
    });
    world.insert_resource(CellState {
        cells_in: [Cell(IVec3::ZERO), Cell(IVec3::X)].into(),
        refused: [Cell(IVec3::Y)].into(),
        ..CellState::default()
    });
    let lines = |cx: &mut Context| {
        let before = cx.frame.over.len();
        cx.draw_world(1.0, 0.0, 0);
        cx.frame.over.len() - before
    };
    assert_eq!(lines(&mut cx), 0, "no grid");
    cx.dev.viewport.grid = Some(Plane::XZ);
    assert_eq!(lines(&mut cx), 3 * 12);
}

/// The frame's origin stays at the world's while the view is within 1,024 of it per axis.
///
/// Once the view is past, the next frame's origin is the view rounded to a multiple of 1,024 per
/// axis. The frame that went past keeps the old origin. A non-finite view leaves the origin as it
/// is. A development build's viewport viewpoint moves the origin as a frame starts.
#[test]
fn the_origin_follows_the_view_a_step_of_1024_at_a_time() {
    let x = |x| DVec3::new(x, 0.0, 0.0);
    let near = DVec3::new(1024.0, -1024.0, 3.0);
    assert_eq!(followed(DVec3::ZERO, near), DVec3::ZERO);
    let past = DVec3::new(1024.5, 0.0, -1500.0);
    assert_eq!(
        followed(DVec3::ZERO, past),
        DVec3::new(1024.0, 0.0, -1024.0)
    );
    assert_eq!(followed(x(1024.0), x(2048.0)), x(1024.0));
    assert_eq!(followed(x(1024.0), x(2049.0)), x(2048.0));
    for broken in [DVec3::new(f64::NAN, 1.0e9, 0.0), x(f64::INFINITY)] {
        assert_eq!(followed(x(1024.0), broken), x(1024.0), "{broken}");
    }

    let mut cx = Context::seeded(1);
    let far = Viewpoint {
        position: DVec3::new(1.0e6 + 0.3, 0.0, 2.0),
        ..Viewpoint::default()
    };
    cx.set_viewpoint(far);
    assert_eq!(
        handed_off(&mut cx).origin,
        DVec3::ZERO,
        "the frame that went past"
    );
    let origin = x(1_000_448.0);
    assert_eq!(cx.origin(), origin);
    cx.set_viewpoint(far);
    let at = Mat4::from_translation(Vec3::new(1_000_448.25, 0.0, 0.0));
    cx.draw_sprite(at, Sprite::default());
    let frame = handed_off(&mut cx);
    assert_eq!(frame.origin, origin);
    let mut expected = Draws::default();
    let relative = Mat4::from_translation(Vec3::new(0.25, 0.0, 0.0));
    expected.push_sprite(relative, Sprite::default());
    expected.draw_scene();
    assert_eq!(frame.draws, expected);
    #[cfg(feature = "dev")]
    {
        let looked = DVec3::new(-5000.0, 0.0, 0.0);
        cx.dev.viewport.viewpoint = Some(Viewpoint {
            position: looked,
            ..far
        });
        cx.follow_viewport();
        assert_eq!(cx.origin(), x(-5120.0));
        assert_eq!(handed_off(&mut cx).origin, x(-5120.0));
    }
}

/// The view is antialiased as a layer sets, over its world's environment's setting.
///
/// Once the layer's setting is unset, the view is antialiased as the environment says. World and
/// hash stay as they were.
#[test]
fn a_layers_antialiasing_takes_the_environments_place() {
    let antialiased = |cx: &mut Context| handed_off(cx).antialiasing;
    let mut cx = Context::seeded(1);
    assert_eq!(antialiased(&mut cx), Antialiasing::None, "no environment");
    cx.set_antialiasing(Some(Antialiasing::Smaa));
    assert_eq!(antialiased(&mut cx), Antialiasing::Smaa, "in place of none");
    let environment = cx.world_mut().spawn(Environment::default());
    let hash = cx.world().hash();
    assert_eq!(antialiased(&mut cx), Antialiasing::Smaa, "in place of TAA");
    cx.set_antialiasing(Some(Antialiasing::None));
    assert_eq!(antialiased(&mut cx), Antialiasing::None);
    assert_eq!(cx.antialiasing(), Some(Antialiasing::None));
    let held = cx.world().get::<Environment>(environment).copied();
    assert_eq!(held, Some(Environment::default()));
    assert_eq!(cx.world().hash(), hash);
    cx.set_antialiasing(None);
    assert_eq!(antialiased(&mut cx), Antialiasing::Taa, "the environment's");
}

/// A primary camera's pixel art fits the frame's viewpoint to the view, and draws it without the
/// environment's TAA. A layer's antialiasing still takes the environment's place.
#[test]
fn a_cameras_pixel_art_fits_the_view_without_antialiasing() {
    let mut cx = Context::seeded(1);
    cx.world_mut().spawn(Environment::default());
    let camera = Camera {
        projection: Projection::Orthographic {
            height: 1.0,
            near: -1.0,
            far: 1.0,
        },
        primary: true,
    };
    let at = Transform {
        translation: DVec3::new(0.01, 0.0, 0.0),
        ..Transform::IDENTITY
    };
    let art = PixelArt {
        texels_per_unit: 8.0,
    };
    cx.world_mut().spawn((at, camera, art));
    let frame = handed_off(&mut cx);
    // 32 pixels down hold 1 unit at 4 pixels a texel; the camera on a pixel, 32 a unit.
    let expected = Projection::Orthographic {
        height: 1.0,
        near: -1.0,
        far: 1.0,
    };
    assert_eq!(frame.viewpoint.projection, expected);
    assert_eq!(frame.viewpoint.position, DVec3::ZERO);
    assert_eq!(frame.antialiasing, Antialiasing::None);
    cx.set_antialiasing(Some(Antialiasing::Smaa));
    assert_eq!(handed_off(&mut cx).antialiasing, Antialiasing::Smaa);
}

fn camera_at(x: f32, primary: bool) -> (Transform, Camera) {
    let at = Transform {
        translation: DVec3::new(f64::from(x), 0.0, 0.0),
        ..Transform::IDENTITY
    };
    let projection = Projection::Perspective {
        fov: 1.0,
        near: 0.1,
    };
    (
        at,
        Camera {
            projection,
            primary,
        },
    )
}

/// A projection that can't project draws through the last good projection, or the default.
///
/// Such a projection (near plane 0, non-number field of view) would panic the render thread. The
/// frame warns once (`camera.bad_projection`) until a projection can project again.
#[test]
fn a_projection_that_cant_project_is_replaced_by_the_last_that_could_with_a_warning() {
    let logged = crate::testing::logged();
    let mut cx = Context::seeded(1);
    let good = Projection::Perspective {
        fov: 1.0,
        near: 0.1,
    };
    let camera = cx.world_mut().spawn((
        Transform {
            translation: DVec3::X,
            ..Transform::IDENTITY
        },
        Camera {
            projection: Projection::Perspective {
                fov: f32::NAN,
                near: 0.1,
            },
            primary: true,
        },
    ));
    let seen = |cx: &mut Context| handed_off(cx).viewpoint;
    let warnings = || logged.codes.try_iter().collect::<Vec<_>>();
    let first = seen(&mut cx);
    assert_eq!(first.projection, Viewpoint::default().projection, "no last");
    assert_eq!(first.position, DVec3::X, "from where the camera is");
    assert_eq!(warnings(), ["camera.bad_projection"]);
    let set = |cx: &mut Context, projection| {
        let camera = cx.world_mut().get_mut::<Camera>(camera).expect("alive");
        camera.projection = projection;
    };
    set(&mut cx, good);
    assert_eq!(seen(&mut cx).projection, good);
    assert!(warnings().is_empty());
    let near_nothing = Projection::Perspective {
        fov: 1.0,
        near: 0.0,
    };
    set(&mut cx, near_nothing);
    assert_eq!(seen(&mut cx).projection, good, "the last that could");
    assert_eq!(seen(&mut cx).projection, good);
    assert_eq!(warnings(), ["camera.bad_projection"], "once");
    // A layer's viewpoint, set whole. Its source has no good projection to fall back to, so it
    // warns anew, like the camera does when the view returns to it.
    let flat = Viewpoint::default().projection;
    cx.set_viewpoint(Viewpoint {
        projection: Projection::Orthographic {
            height: 0.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    });
    assert_eq!(seen(&mut cx).projection, flat, "not the camera's");
    assert_eq!(warnings(), ["camera.bad_projection"], "a layer's own");
    assert_eq!(seen(&mut cx).projection, flat, "the camera, with none good");
    assert_eq!(warnings(), ["camera.bad_projection"], "the camera's own");
    set(&mut cx, good);
    assert_eq!(seen(&mut cx).projection, good);
    assert!(warnings().is_empty());
}

/// The frame draws without non-finite fog set from code, because that fog would turn the view
/// black. It warns once (`fog.not_finite`) for as long as the fog lasts.
#[test]
fn fog_that_isnt_finite_is_left_out_of_the_frame_with_a_warning() {
    let logged = crate::testing::logged();
    let mut cx = Context::seeded(1);
    let environment = |fog| Environment {
        fog: Some(fog),
        ..Environment::default()
    };
    let broken = Fog {
        falloff: f32::NAN,
        ..Fog::default()
    };
    let id = cx.world_mut().spawn(environment(broken));
    let fog = |cx: &mut Context| handed_off(cx).fog;
    let warnings = || logged.codes.try_iter().collect::<Vec<_>>();
    assert_eq!(fog(&mut cx), None);
    assert_eq!(fog(&mut cx), None);
    assert_eq!(warnings(), ["fog.not_finite"], "once");
    *cx.world_mut().get_mut::<Environment>(id).expect("alive") = environment(Fog::default());
    assert_eq!(fog(&mut cx), Some(Fog::default()));
    assert!(warnings().is_empty());
    let infinite = Fog {
        density: f32::INFINITY,
        ..Fog::default()
    };
    *cx.world_mut().get_mut::<Environment>(id).expect("alive") = environment(infinite);
    assert_eq!(fog(&mut cx), None);
    assert_eq!(warnings(), ["fog.not_finite"], "anew after good fog");
}

/// Bounce light or ray-traced reflections in an app that doesn't ship them warn once.
#[cfg(feature = "dev")]
#[test]
fn light_that_wont_ship_warns() {
    use gg_renderer::{BounceLight, Reflections};

    let logged = crate::testing::logged();
    let warnings = |app: crate::App, environment: Environment| {
        let mut cx = Context::of_run(None, &app, false);
        cx.world_mut().spawn(environment);
        handed_off(&mut cx);
        handed_off(&mut cx);
        logged.codes.try_iter().collect::<Vec<_>>()
    };
    let bounces = Environment {
        bounce_light: Some(BounceLight::default()),
        ..Environment::default()
    };
    let reflects = |ray_traced| Environment {
        reflections: Some(Reflections {
            ray_traced,
            ..Reflections::default()
        }),
        ..Environment::default()
    };
    let app = || crate::App::new("untraced");
    assert_eq!(warnings(app(), bounces), ["engine.untraced"]);
    assert_eq!(warnings(app(), reflects(true)), ["engine.untraced"]);
    assert!(warnings(app(), reflects(false)).is_empty());
    assert!(warnings(app().bounce_light(), bounces).is_empty());
}

/// The frame draws without an image sky whose luminance or rotation set from code isn't finite,
/// because that sky would show and light black. It warns once (`sky.not_finite`) for as long as
/// the sky lasts.
#[test]
fn a_sky_that_isnt_finite_is_left_out_of_the_frame_with_a_warning() {
    let logged = crate::testing::logged();
    let mut cx = Context::seeded(1);
    let environment = |rotation| Environment {
        sky: crate::Sky::Image(Texture::WHITE),
        sky_rotation: rotation,
        ..Environment::default()
    };
    let id = cx.world_mut().spawn(environment(f32::NAN));
    let rotation = |cx: &mut Context| handed_off(cx).sky.map(|sky| sky.rotation);
    let warnings = || logged.codes.try_iter().collect::<Vec<_>>();
    assert_eq!(rotation(&mut cx), None);
    assert_eq!(rotation(&mut cx), None);
    assert_eq!(warnings(), ["sky.not_finite"], "once");
    *cx.world_mut().get_mut::<Environment>(id).expect("alive") = environment(0.5);
    assert_eq!(rotation(&mut cx), Some(0.5));
    assert!(warnings().is_empty());
    let dark = Environment {
        sky_luminance: f32::INFINITY,
        ..environment(0.5)
    };
    *cx.world_mut().get_mut::<Environment>(id).expect("alive") = dark;
    assert_eq!(rotation(&mut cx), None);
    assert_eq!(warnings(), ["sky.not_finite"], "anew after a good sky");
}

struct Sends(crate::GameUi);

impl Layer for Sends {
    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        self.0.event(cx, event);
        ControlFlow::Continue(())
    }
}

/// A folder's UI files and sounds are added in the order of their names within it, each named
/// without its extension, the folders inside it too. Sound files are sounds. Other files are left
/// out, and a folder not there holds none.
#[test]
fn a_folder_s_uis_and_sounds_are_added_by_their_names_within_it() {
    let scratch = crate::dirs::tests::Scratch::new("ui-and-sound-folders");
    let (ui, sounds) = (scratch.0.join("ui"), scratch.0.join("sounds"));
    std::fs::create_dir_all(ui.join("menus")).expect("a directory");
    std::fs::create_dir_all(sounds.join("hits")).expect("a directory");
    let file = r#"text score "0""#;
    for name in ["hud.ui", "menus/pause.UI", "a.ui"] {
        std::fs::write(ui.join(name), file).expect("written");
    }
    std::fs::write(ui.join("notes.txt"), "not a UI").expect("written");
    let wav = audio::tests::wav(&[0; 480]);
    for name in ["coin.wav", "hits/wall.WAV"] {
        std::fs::write(sounds.join(name), &wav).expect("written");
    }
    std::fs::write(sounds.join("coin.txt"), "not a sound").expect("written");
    let zap = "Sound(seconds: 0.01, layers: [Tone(hz: 440)])";
    std::fs::write(sounds.join("zap.sound"), zap).expect("written");
    let mut cx = Context::seeded(1).root(&scratch.0);
    let uis = cx.add_uis(&ui).expect("added");
    assert_eq!(uis.len(), 3);
    assert_eq!(cx.ui.uis.names(), ["a", "hud", "menus/pause"]);
    let added = cx.add_sounds(&sounds).expect("added");
    // Scripts play them by those names.
    let world = cx.world_mut();
    for name in ["hits/wall", "coin", "zap"] {
        world.play_named(name.into(), Place::Nowhere, crate::SoundOptions::default());
    }
    let mut played = Vec::new();
    cx.play_queued_again(&mut played);
    assert_eq!(played, [added[1], added[0], added[2]]);
    assert_eq!(cx.output.audio.frames(added[2]), 480);
    let none = scratch.0.join("none");
    assert!(cx.add_uis(&none).expect("none").is_empty());
    assert!(cx.add_sounds(&none).expect("none").is_empty());
}

/// A folder's sounds decode on several threads and are added in the order of their names, as one
/// after another would be. One added before keeps its handle. Those before one that fails are
/// added.
#[test]
fn a_folder_s_sounds_decode_at_once_and_are_added_in_order() {
    let scratch = crate::dirs::tests::Scratch::new("sounds-at-once");
    let sounds = scratch.0.join("sounds");
    std::fs::create_dir_all(&sounds).expect("a directory");
    // The first takes longest, so the others are ready before it.
    for at in 0..24_usize {
        let wav = audio::tests::wav(&vec![0; 48_000 >> at.min(8)]);
        std::fs::write(sounds.join(format!("{at:02}.wav")), wav).expect("written");
    }
    let frames = crate::jobs::on_threads(4, || {
        let mut cx = Context::seeded(1).root(&scratch.0);
        let known = cx.add_sound("known", "sounds/05.wav").expect("added");
        let added = cx.add_sounds("sounds").expect("added");
        assert_eq!(added[5], known);
        assert_eq!(cx.add_sounds("sounds").expect("added"), added, "again");
        std::fs::write(sounds.join("24.wav"), "not a sound").expect("written");
        std::fs::write(sounds.join("23a.wav"), audio::tests::wav(&[0; 7])).expect("written");
        let error = cx.add_sounds("sounds").expect_err("one fails");
        assert_eq!(error.code(), "asset.bad_sound");
        assert!(error.to_string().contains("24"), "{error}");
        let before = cx.add_sound("23a", "sounds/23a.wav").expect("added");
        assert_eq!(cx.output.audio.frames(before), 7);
        let frames = added.iter().map(|&sound| cx.output.audio.frames(sound));
        frames.collect::<Vec<_>>()
    });
    let expected: Vec<_> = (0..24).map(|at: usize| 48_000 >> at.min(8)).collect();
    assert_eq!(frames, expected);
}

/// A game UI takes mouse presses and wheel over its buttons and lists from the layers below.
///
/// The layers below are those under the layer that sent the UI. Releases go on. UI and context
/// both say whether the cursor is over the UI.
#[test]
fn a_game_ui_takes_the_mouse_over_what_it_draws_from_the_layers_below() {
    use crate::MouseButton;

    let scratch = crate::dirs::tests::Scratch::new("ui-takes-the-mouse");
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let path = scratch.0.join("menu.ui");
    // A button in the view's middle, a scroll at its top left, a text at its top right, in canvas
    // units of a 1,920 by 1,080 view.
    let file = r#"
        button play { width: 400; height: 80 }
        scroll scores { anchor: start start; width: 300; height: 200; text score "120" }
        text title "TITLE" { anchor: end start }
    "#;
    std::fs::write(&path, file).expect("written");
    let mut cx = Context::seeded(1);
    let ui = cx.add_ui("menu", &path).expect("added");
    let calls = Calls::default();
    let mut stack = Stack::default();
    stack.push_layer(Probe {
        name: "world",
        handles: false,
        calls: calls.clone(),
    });
    stack.push_layer(Sends(ui));
    // Drawn and handed off, so the view is known and the UI drew last frame.
    ui.draw(&mut cx);
    let mut frame = Extracted::default();
    let view = Viewport {
        origin: [0, 0],
        size: [1920, 1080],
    };
    cx.extract(&mut frame, view);
    let button = |pressed| Event::MouseButton {
        button: MouseButton::Left,
        pressed,
    };
    let wheel = Event::Scroll(crate::Scroll::Lines { x: 0.0, y: -1.0 });
    let reached = || !calls.borrow().is_empty();
    let at = |cx: &mut Context, stack: &mut Stack, x: f64, y: f64| {
        let _ = stack.event(cx, &Event::CursorMoved { x, y });
        calls.borrow_mut().clear();
    };

    at(&mut cx, &mut stack, 960.0, 540.0);
    assert!(ui.pointer_over(&mut cx), "over the button");
    assert!(cx.pointer_over_ui());
    let handled = stack.event(&mut cx, &button(true));
    assert_eq!(handled, ControlFlow::Break(()), "a press over a button");
    assert!(!reached(), "a press over a button reaches the world");
    // A release goes on, so the layers below let go of what they saw pressed.
    let _ = stack.event(&mut cx, &button(false));
    assert!(reached(), "a release goes on down");
    calls.borrow_mut().clear();

    at(&mut cx, &mut stack, 100.0, 100.0);
    assert!(
        ui.pointer_over(&mut cx) && cx.pointer_over_ui(),
        "the scroll"
    );
    let _ = stack.event(&mut cx, &wheel);
    assert!(!reached(), "the wheel over a scroll reaches the world");

    for (x, y, what) in [(960.0, 100.0, "nothing"), (1850.0, 20.0, "a text")] {
        at(&mut cx, &mut stack, x, y);
        assert!(!ui.pointer_over(&mut cx) && !cx.pointer_over_ui(), "{what}");
        let handled = stack.event(&mut cx, &button(true));
        assert_eq!(handled, ControlFlow::Continue(()), "{what}");
        assert!(reached(), "a press over {what} doesn't reach the world");
        calls.borrow_mut().clear();
        let _ = stack.event(&mut cx, &wheel);
        assert!(reached(), "the wheel over {what} doesn't reach the world");
        calls.borrow_mut().clear();
    }

    // Not drawn for two frames: it takes nothing and is over nothing.
    at(&mut cx, &mut stack, 960.0, 540.0);
    cx.extract(&mut frame, view);
    cx.extract(&mut frame, view);
    assert!(!ui.pointer_over(&mut cx) && !cx.pointer_over_ui());
    let _ = stack.event(&mut cx, &button(true));
    assert!(reached(), "a UI that no longer draws takes no press");
    calls.borrow_mut().clear();
    ui.draw(&mut cx);
    assert!(ui.pointer_over(&mut cx), "drawn again");

    // Input off: it takes nothing and is over nothing.
    ui.set_input(&mut cx, false);
    assert!(!ui.pointer_over(&mut cx) && !cx.pointer_over_ui());
    let _ = stack.event(&mut cx, &button(true));
    assert!(reached(), "a UI without input takes no press");
}

/// The view is cut to its viewpoint when the viewpoint comes from elsewhere than the last frame's.
///
/// Motion blur treats a cut as standing still, and TAA forgets its history. The view cuts:
///
/// - on the first frame;
/// - on a primary camera switch or projection kind change, not a move;
/// - when a layer starts or stops a viewpoint, not when it moves one;
/// - in the frame after the game cuts its camera, and only that frame.
#[test]
fn the_view_cuts_as_its_viewpoint_comes_from_elsewhere() {
    let mut cx = Context::seeded(1);
    let first = cx.world_mut().spawn(camera_at(0.0, true));
    let second = cx.world_mut().spawn(camera_at(9.0, false));
    assert!(cut(&mut cx), "the first frame isn't cut to");
    assert!(!cut(&mut cx), "the same camera cuts");
    cx.world_mut()
        .get_mut::<Transform>(first)
        .expect("alive")
        .translation
        .x = 5.0;
    assert!(!cut(&mut cx), "the camera moving cuts");
    cx.world_mut()
        .get_mut::<Camera>(first)
        .expect("alive")
        .primary = false;
    cx.world_mut()
        .get_mut::<Camera>(second)
        .expect("alive")
        .primary = true;
    assert!(cut(&mut cx), "the primary camera switching doesn't cut");
    assert!(!cut(&mut cx), "the camera switched to cuts again");
    let flat = Projection::Orthographic {
        height: 2.0,
        near: -1.0,
        far: 1.0,
    };
    cx.world_mut()
        .get_mut::<Camera>(second)
        .expect("alive")
        .projection = flat;
    assert!(
        cut(&mut cx),
        "the projection turning orthographic doesn't cut"
    );
    assert!(!cut(&mut cx), "the orthographic camera cuts again");
    cx.set_viewpoint(Viewpoint::default());
    assert!(cut(&mut cx), "a layer setting a viewpoint doesn't cut");
    cx.set_viewpoint(Viewpoint {
        position: DVec3::X,
        ..Viewpoint::default()
    });
    assert!(!cut(&mut cx), "the layer's viewpoint moving cuts");
    assert!(
        cut(&mut cx),
        "the layer leaving it to the camera doesn't cut"
    );
    cx.cut_camera();
    assert!(cut(&mut cx), "the game cutting its camera doesn't cut");
    assert!(!cut(&mut cx), "the frame after the game's cut cuts");
}

/// The view jumps, and isn't cut, once a tick teleports the camera it sees through or what carries
/// it: at the first frame to draw it there, and no other.
#[test]
fn the_view_jumps_with_its_camera() {
    let mut cx = Context::seeded(1);
    let camera = cx.world_mut().spawn(camera_at(0.0, true));
    let other = cx.world_mut().spawn(camera_at(5.0, false));
    let body = cx.world_mut().spawn(Transform::IDENTITY);
    (cx.world_mut().set_parent(camera, Some(body))).expect("alive");
    let seen = |cx: &mut Context| {
        let frame = handed_off(cx);
        (frame.cut, frame.jumped)
    };
    seen(&mut cx);
    assert_eq!(seen(&mut cx), (false, false), "the camera still");
    for (moved, jumps) in [(camera, true), (body, true), (other, false)] {
        let to = Transform::from_xyz(9.0, 0.0, 0.0);
        cx.world_mut().teleport(moved, to).expect("alive");
        assert_eq!(seen(&mut cx), (false, jumps), "{moved} teleported");
        assert_eq!(seen(&mut cx), (false, false), "the frame after");
    }
}

/// The view is cut to the tool API's viewport when the viewport is set, its viewpoints change, or
/// it's cleared.
///
/// The view also cuts to and from a bare frame among the viewport's. A bare frame sees through the
/// game's camera, like a viewport without a viewpoint. The game cutting its camera doesn't cut the
/// viewport. Each frame says whether the viewport shows, for the exposure.
#[cfg(feature = "dev")]
#[test]
fn the_view_cuts_to_and_from_the_tools_viewport() {
    let seen = |cx: &mut Context| {
        cx.draw_world(1.0, 0.0, 0);
        let mut frame = Extracted::default();
        let view = Viewport {
            origin: [0, 0],
            size: [64, 32],
        };
        cx.extract(&mut frame, view);
        (frame.cut, frame.from_viewport)
    };
    let mut cx = Context::seeded(1);
    cx.world_mut().spawn(camera_at(0.0, true));
    seen(&mut cx);
    assert_eq!(seen(&mut cx), (false, false), "the camera");
    let set = Viewpoint {
        position: DVec3::new(1.0, 2.0, 10.0),
        ..Viewpoint::default()
    };
    cx.dev.viewport.viewpoint = Some(set);
    assert_eq!(seen(&mut cx), (true, true), "the viewport set");
    assert_eq!(seen(&mut cx), (false, true), "the viewport held");
    cx.cut_camera();
    assert_eq!(
        seen(&mut cx),
        (false, true),
        "the game's camera cut under the viewport"
    );
    cx.dev.viewport.viewpoint = Some(Viewpoint {
        position: DVec3::ZERO,
        ..set
    });
    assert_eq!(seen(&mut cx), (true, true), "the viewport changed");
    cx.dev.viewport.bare = true;
    assert_eq!(
        seen(&mut cx),
        (true, false),
        "a bare frame among the viewport's"
    );
    cx.dev.viewport.bare = false;
    assert_eq!(seen(&mut cx), (true, true), "the viewport's frame after it");
    cx.dev.viewport.viewpoint = None;
    assert_eq!(seen(&mut cx), (true, false), "the viewport cleared");
    cx.dev.viewport.bare = true;
    assert_eq!(
        seen(&mut cx),
        (false, false),
        "a bare frame without a viewport"
    );
    cx.dev.viewport.bare = false;
    assert_eq!(seen(&mut cx), (false, false), "the frame after it");
}

/// The viewport's render scale replaces the game's own in the frame while set, except in a bare
/// frame.
///
/// The game's own render scale, which a layer reads back, is never changed.
#[cfg(feature = "dev")]
#[test]
fn the_viewports_render_scale_replaces_the_games_own_in_the_frame() {
    let mut cx = Context::seeded(1);
    cx.set_render_scale(0.75);
    assert_eq!(handed_off(&mut cx).render_scale, 0.75, "the game's own");
    cx.dev.viewport.render_scale = Some(0.5);
    assert_eq!(handed_off(&mut cx).render_scale, 0.5, "the viewport's");
    cx.dev.viewport.bare = true;
    assert_eq!(handed_off(&mut cx).render_scale, 0.75, "a bare frame");
    cx.dev.viewport.bare = false;
    assert_eq!(cx.render_scale(), 0.75, "the game's own still");
    cx.dev.viewport.render_scale = None;
    assert_eq!(handed_off(&mut cx).render_scale, 0.75, "given back");
}

/// The viewport leaves out passes.
///
/// It draws the environment as if the game had none, and the lights without shadows. A bare frame
/// leaves no pass out. The world stays as it was.
#[cfg(feature = "dev")]
#[test]
fn the_passes_the_viewport_leaves_out_are_left_out_of_the_frame_but_a_bare_one() {
    use gg_renderer::{
        AmbientOcclusion, AutoExposure, BounceLight, DepthOfField, Lens, MotionBlur, Reflections,
    };

    /// Each pass of a frame, in [`gg_api::Pass::ALL`]'s order. Shadows are given by the light's
    /// shadow distance, and the lights and the sky by whether they light.
    type Passes = (
        Option<AmbientOcclusion>,
        Option<BounceLight>,
        Option<Reflections>,
        Option<f32>,
        Option<Fog>,
        f32,
        Option<DepthOfField>,
        Option<MotionBlur>,
        Antialiasing,
        ColorGrading,
        Lens,
        (Option<AutoExposure>, bool, bool),
    );

    fn passes(frame: &Extracted) -> Passes {
        (
            frame.ambient_occlusion,
            frame.bounce_light,
            frame.reflections,
            frame.lights[0].shadow_distance,
            frame.fog,
            frame.bloom,
            frame.depth_of_field,
            frame.motion_blur,
            frame.antialiasing,
            frame.color_grading,
            frame.lens,
            (
                frame.auto_exposure,
                frame.lights[0].color.max_element() > 1.0,
                frame.atmosphere.is_some(),
            ),
        )
    }
    let mut cx = Context::seeded(1);
    // Every pass on, and none at the value that leaving it out would give.
    let everything = Environment {
        auto_exposure: Some(crate::AutoExposure::default()),
        sky: crate::Sky::Atmosphere(crate::Atmosphere::default()),
        bloom: 0.5,
        color_grading: ColorGrading {
            contrast: 1.5,
            ..ColorGrading::IDENTITY
        },
        bounce_light: Some(BounceLight::default()),
        fog: Some(Fog::default()),
        reflections: Some(Reflections::default()),
        depth_of_field: Some(crate::DepthOfField::default()),
        motion_blur: Some(crate::MotionBlur::default()),
        lens: crate::Lens {
            vignette: 0.4,
            ..crate::Lens::NONE
        },
        ..Environment::default()
    };
    let environment = cx.world_mut().spawn(everything);
    let light = (cx.world_mut()).spawn((Transform::IDENTITY, crate::Light::default()));
    let hash = cx.world().hash();
    let drawn = passes(&handed_off(&mut cx));
    let shadows = crate::Light::default().shadow_distance;
    let game = (
        everything.ambient_occlusion,
        everything.bounce_light,
        everything.reflections,
        Some(shadows),
        everything.fog,
        everything.bloom,
        everything.depth_of_field,
        everything.motion_blur,
        Antialiasing::Taa,
        everything.color_grading,
        everything.lens,
        (everything.auto_exposure, true, true),
    );
    assert_eq!(drawn, game, "the game's own");
    cx.dev.viewport.skip = gg_api::Pass::ALL.to_vec();
    let none = (
        None,
        None,
        None,
        None,
        None,
        0.0,
        None,
        None,
        Antialiasing::None,
        ColorGrading::IDENTITY,
        Lens::NONE,
        (None, false, false),
    );
    assert_eq!(passes(&handed_off(&mut cx)), none, "every pass left out");
    cx.dev.viewport.skip = vec![gg_api::Pass::Reflections];
    let mut reflectionless = game;
    reflectionless.2 = None;
    assert_eq!(passes(&handed_off(&mut cx)), reflectionless, "one left out");
    cx.dev.viewport.skip = vec![gg_api::Pass::BounceLight];
    let mut unbounced = game;
    unbounced.1 = None;
    assert_eq!(
        passes(&handed_off(&mut cx)),
        unbounced,
        "bounce light left out"
    );
    cx.dev.viewport.skip = gg_api::Pass::ALL.to_vec();
    cx.dev.viewport.bare = true;
    assert_eq!(passes(&handed_off(&mut cx)), game, "a bare frame");
    let world = cx.world();
    assert_eq!(world.get::<Environment>(environment), Some(&everything));
    let lit = world.get::<crate::Light>(light).copied();
    assert_eq!(lit, Some(crate::Light::default()));
    assert_eq!(world.hash(), hash);
}

/// Each skinned part of a model's root draws its own copy of the model's mesh.
///
/// The copy is skinned by the part's joints from the bound space. At rest, as the Fox spawns, the
/// skin is the identity for each of its 24 joints. The copy persists across frames and goes with
/// its root.
#[test]
fn a_skinned_part_draws_a_mesh_of_its_own_moved_by_its_joints() {
    let mut cx = Context::seeded(1);
    let fox = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/models/fox");
    let model = cx
        .add_model("fox", fox.join("Fox.gltf"))
        .expect("the Fox reads");
    let root = model.spawn(cx.world_mut(), Transform::IDENTITY);
    cx.draw_world(1.0, 0.0, 0);
    let model_mesh = cx.project.loaded.made[model.index()].meshes[0].index();
    let skins: Vec<(u32, Vec<Mat4>)> = (cx.frame.draws.skins())
        .map(|(mesh, joints)| (mesh, joints.to_vec()))
        .collect();
    let [(own, joints)] = &skins[..] else {
        panic!("a skin: {skins:?}");
    };
    assert_ne!(*own, model_mesh, "a copy of its own");
    assert_eq!(joints.len(), 24);
    for (i, joint) in joints.iter().enumerate() {
        assert!(
            joint.abs_diff_eq(Mat4::IDENTITY, 1e-4),
            "joint {i} at rest: {joint}"
        );
    }
    let drawn: Vec<u32> = (cx.drawing.scene.changes().flatten())
        .filter_map(|(_, set)| set)
        .map(|(_, _, draw)| draw.parts().0)
        .collect();
    assert!(
        drawn.contains(own) && !drawn.contains(&model_mesh),
        "{drawn:?}"
    );
    cx.frame.draws.clear();
    cx.draw_world(1.0, 0.0, 0);
    assert_eq!(
        (cx.frame.draws)
            .skins()
            .map(|(mesh, _)| mesh)
            .collect::<Vec<_>>(),
        [*own]
    );
    assert_eq!(cx.drawing.scratch.skins.held(), (1, 0));
    cx.world_mut().despawn(root).expect("alive");
    cx.frame.draws.clear();
    cx.draw_world(1.0, 0.0, 0);
    assert_eq!(cx.frame.draws.skins().count(), 0);
    assert_eq!(cx.drawing.scratch.skins.held(), (0, 1), "its copy spare");
    // Another Fox takes the spare copy, adding no mesh.
    let meshes = cx.gpu.meshes.count();
    model.spawn(cx.world_mut(), Transform::IDENTITY);
    cx.frame.draws.clear();
    cx.draw_world(1.0, 0.0, 0);
    assert_eq!(
        (cx.frame.draws)
            .skins()
            .map(|(mesh, _)| mesh)
            .collect::<Vec<_>>(),
        [*own]
    );
    assert_eq!(
        (cx.gpu.meshes.count(), cx.drawing.scratch.skins.held()),
        (meshes, (1, 0))
    );
}

/// A blending part of a skinned model draws its posed copy, ordered by where its joints carry it.
///
/// The Fox gains a blending primitive beside its opaque one. A node shrinks its joints and not its
/// mesh's node, as glTF allows, so its mesh as bound isn't where it draws. The joints pass a blending
/// pane while its root and its mesh's node stay put. Seen flat, the depths are layers, so it stays
/// behind. Drawing it again allocates nothing.
#[test]
fn a_skinned_part_that_blends_draws_posed_and_ordered_by_its_pose() {
    use gg_renderer::AlphaMode;

    let fox = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/models/fox");
    let scratch = crate::dirs::tests::Scratch::new("blending-skin");
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    for file in ["Fox.bin", "Texture.png"] {
        std::fs::copy(fox.join(file), scratch.0.join(file)).expect("copied");
    }
    let gltf = std::fs::read(fox.join("Fox.gltf")).expect("the Fox");
    let mut gltf: serde_json::Value = serde_json::from_slice(&gltf).expect("JSON");
    for (list, key, value) in [
        ("/materials", "alphaMode", "BLEND".into()),
        ("/meshes/0/primitives", "material", 1.into()),
    ] {
        let list = gltf.pointer_mut(list).and_then(|list| list.as_array_mut());
        let list = list.expect("a list");
        let mut blending = list[0].clone();
        blending[key] = value;
        list.push(blending);
    }
    let shrunk = 0.01;
    gltf["nodes"][0]["scale"] = vec![shrunk; 3].into();
    std::fs::write(scratch.0.join("Fox.gltf"), gltf.to_string()).expect("written");

    let mut cx = Context::seeded(1);
    let model = cx.add_model("fox", scratch.0.join("Fox.gltf"));
    let model = model.expect("the Fox reads");
    let root = model.spawn(cx.world_mut(), Transform::IDENTITY);
    let pane = crate::testing::model_draw(&mut cx.gpu.shaders, AlphaMode::Blend);
    let before = Transform::from_xyz(0.0, 0.0, 1.0);
    let paned = cx.world_mut().spawn((before, pane));
    let nodes = cx.world().assets().nodes(model).expect("its nodes");
    // The joint over the rest, and the one over its front half.
    let joints = [0, 3].map(|joint| nodes.skins[0].joints[joint] as usize);
    let world = cx.world();
    let id = world.id(root).expect("alive");
    let [hip, spine] = joints.map(|joint| {
        let joint = crate::ecs::node_id(id, joint).and_then(|joint| world.entity(joint));
        joint.expect("spawned")
    });

    let perspective = Projection::Perspective {
        fov: 1.0,
        near: 0.1,
    };
    let flat = Projection::Orthographic {
        height: 400.0,
        near: 0.1,
        far: 1000.0,
    };
    cx.view.area = Some(Viewport {
        origin: [0, 0],
        size: [64, 64],
    });
    let pane = pane.parts().0;
    for (projection, z, last) in [
        (perspective, 0.0, true),
        (perspective, 300.0, false),
        (flat, 300.0, true),
    ] {
        cx.set_viewpoint(Viewpoint {
            position: DVec3::new(0.0, 0.0, 500.0),
            projection,
            ..Viewpoint::default()
        });
        let hip = cx.world_mut().get_mut::<Transform>(hip).expect("alive");
        hip.translation.z = z;
        cx.frame.draws.clear();
        cx.draw_world(1.0, 0.0, 0);
        let draws = &cx.frame.draws;
        let [(opaque, _), (blending, joints)] = draws.skins().collect::<Vec<_>>()[..] else {
            panic!("each part posed once: {:?}", draws.skins().count());
        };
        assert_ne!(opaque, blending);
        let carried = joints[0].w_axis.z;
        assert!(
            (carried - (z * shrunk) as f32).abs() < 1e-4,
            "{carried} of {z}"
        );
        let want = match last {
            true => [blending, pane],
            false => [pane, blending],
        };
        let drawn: Vec<u32> = draws.meshes().collect();
        assert_eq!(drawn, want, "with the joints {z} on, by {projection:?}");
        let (allocated, ()) = crate::allocations::counted(|| {
            cx.frame.draws.clear();
            cx.draw_world(1.0, 0.0, 0);
        });
        assert_eq!(allocated, 0, "drawn again, by {projection:?}");
    }

    // Joints that went leave their vertices as bound, so they carry the Fox nowhere from its rest.
    let world = cx.world_mut();
    world.despawn(spine).expect("alive");
    for (entity, z) in [(hip, 0.0), (paned, -0.1)] {
        let at = world.get_mut::<Transform>(entity).expect("alive");
        at.translation.z = z;
    }
    cx.set_viewpoint(Viewpoint {
        position: DVec3::new(0.0, 0.0, 500.0),
        projection: perspective,
        ..Viewpoint::default()
    });
    cx.frame.draws.clear();
    cx.draw_world(1.0, 0.0, 0);
    let drawn: Vec<u32> = cx.frame.draws.meshes().collect();
    let own = cx.frame.draws.skins().last().expect("posed").0;
    assert_eq!(drawn, [pane, own], "without its front half's joints");
}

/// A joint made a root carrying nothing skins its mesh by where `World::global_transform` puts it,
/// bit for bit.
///
/// Placing leaves such a joint to its transform.
#[test]
fn a_joint_made_a_root_carrying_nothing_skins_by_its_transform() {
    let mut cx = Context::seeded(1);
    let fox = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/models/fox");
    let model = cx
        .add_model("fox", fox.join("Fox.gltf"))
        .expect("the Fox reads");
    let root = model.spawn(cx.world_mut(), Transform::IDENTITY);
    cx.draw_world(1.0, 0.0, 0);
    let world = cx.world();
    let nodes = world.assets().nodes(model).expect("its nodes").clone();
    let id = world.id(root).expect("alive");
    let node = |part: usize| {
        let node = crate::ecs::node_id(id, part).and_then(|node| world.entity(node));
        node.expect("spawned")
    };
    let skinned = |part: &gltf::Part| part.skin.filter(|_| part.primitive.is_some());
    let (skin, part) = (nodes.parts.iter().enumerate())
        .find_map(|(index, part)| skinned(part).map(|skin| (skin, node(index))))
        .expect("a skinned part");
    let skin = &nodes.skins[skin];
    let (joint, leaf) = (skin.joints.iter().enumerate())
        .map(|(joint, &at)| (joint, node(at as usize)))
        .find(|&(_, entity)| world.children(entity).expect("alive").next().is_none())
        .expect("a joint carrying nothing");
    assert!(world.get::<MeshDraw>(leaf).is_none(), "in no held table");
    let world = cx.world_mut();
    world.set_parent(leaf, None).expect("no cycle");
    (world.get_mut::<Transform>(leaf))
        .expect("it has one")
        .translation
        .x += 3.0;
    cx.frame.draws.clear();
    cx.draw_world(1.0, 0.0, 0);
    let global = |entity| cx.world().global_transform(entity).expect("alive").matrix;
    let into_mesh = global(part).inverse();
    let want = Mat4::from((into_mesh * global(leaf)).as_affine3a()) * skin.inverse_binds[joint];
    let skins: Vec<Vec<Mat4>> = (cx.frame.draws.skins())
        .map(|(_, joints)| joints.to_vec())
        .collect();
    let [joints] = &skins[..] else {
        panic!("a skin: {skins:?}");
    };
    assert_eq!(joints[joint], want);
}

/// A Fox's context, with its model added, after a Fox spawned and despawned in a frame.
///
/// The despawn leaves the Fox's skinned copy spare.
fn spare_fox() -> (Context, Model) {
    let mut cx = Context::seeded(1);
    let fox = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/models/fox");
    let model = cx
        .add_model("fox", fox.join("Fox.gltf"))
        .expect("the Fox reads");
    let root = model.spawn(cx.world_mut(), Transform::IDENTITY);
    cx.draw_world(1.0, 0.0, 0);
    cx.world_mut().despawn(root).expect("alive");
    cx.frame.draws.clear();
    cx.draw_world(1.0, 0.0, 0);
    assert_eq!(cx.drawing.scratch.skins.held(), (0, 1));
    (cx, model)
}

/// A spare copy of a skinned model's mesh goes once its model's mesh changes, and the renderer
/// removes it. A model read again changes its mesh.
#[test]
fn a_spare_skinned_copy_goes_once_its_models_mesh_is_another() {
    let (mut cx, model) = spare_fox();
    let kept = cx.gpu.meshes.kept();
    cx.project.loaded.made[model.index()].skinned[0] = Some(Arc::new(
        cx.project.loaded.made[model.index()].skinned[0]
            .as_deref()
            .expect("a skinned mesh")
            .clone(),
    ));
    cx.draw_world(1.0, 0.0, 0);
    assert_eq!(
        (cx.drawing.scratch.skins.held(), cx.gpu.meshes.kept()),
        ((0, 0), kept - 1)
    );
}

/// A spare copy no entity takes goes after `SPARE_FRAMES`, and the renderer removes it.
///
/// So a gone crowd's copies give back their memory.
#[test]
fn a_spare_skinned_copy_goes_once_its_time_is_up() {
    let (mut cx, _) = spare_fox();
    let kept = cx.gpu.meshes.kept();
    for _ in 1..crate::skins::SPARE_FRAMES {
        cx.frame.draws.clear();
        cx.draw_world(1.0, 0.0, 0);
    }
    assert_eq!(
        (cx.drawing.scratch.skins.held(), cx.gpu.meshes.kept()),
        ((0, 1), kept)
    );
    cx.draw_world(1.0, 0.0, 0);
    assert_eq!(
        (cx.drawing.scratch.skins.held(), cx.gpu.meshes.kept()),
        ((0, 0), kept - 1)
    );
}

/// A copy whose entity lives but is no longer skinned goes rather than staying spare.
///
/// The scene may still draw it, and the next Fox gets its own.
#[test]
fn a_skinned_copy_of_an_entity_still_alive_goes_rather_than_being_spare() {
    let mut cx = Context::seeded(1);
    let fox = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/models/fox");
    let model = cx
        .add_model("fox", fox.join("Fox.gltf"))
        .expect("the Fox reads");
    model.spawn(cx.world_mut(), Transform::IDENTITY);
    cx.draw_world(1.0, 0.0, 0);
    let model_mesh = cx.project.loaded.made[model.index()].meshes[0].index();
    let (part, draw) = (cx.world().query::<(Entity, &MeshDraw)>())
        .find(|(_, draw)| draw.parts().0 == model_mesh)
        .map(|(part, draw)| (part, *draw))
        .expect("the skinned part");
    let (_, shader, opaque, culls, params) = draw.parts();
    let quad = MeshDraw::from_parts(0, shader, opaque, culls, params).expect("a draw");
    let [(own, _)] = cx
        .frame
        .draws
        .skins()
        .map(|(mesh, _)| (mesh, ()))
        .collect::<Vec<_>>()[..]
    else {
        panic!("a skin");
    };
    let kept = cx.gpu.meshes.kept();
    cx.world_mut().insert(part, quad).expect("alive");
    cx.frame.draws.clear();
    cx.draw_world(1.0, 0.0, 0);
    assert_eq!(
        (cx.drawing.scratch.skins.held(), cx.gpu.meshes.kept()),
        ((0, 0), kept - 1)
    );
    model.spawn(cx.world_mut(), Transform::IDENTITY);
    cx.frame.draws.clear();
    cx.draw_world(1.0, 0.0, 0);
    let skins: Vec<u32> = cx.frame.draws.skins().map(|(mesh, _)| mesh).collect();
    assert!(
        skins.len() == 1 && skins[0] != own,
        "{skins:?} beside {own}"
    );
    assert_eq!(cx.gpu.meshes.kept(), kept);
}

/// Runs placement and skinning against `world` without modifying `world`'s resources.
fn skin_world(
    world: &World,
    (past, placed, skins): (&mut Past, &mut Placements, &mut Skins),
    made: &[crate::model::Made],
    (meshes, draws): (&mut Meshes, &mut Draws),
) {
    draws.clear();
    past.resolve(world);
    let held = world.component::<MeshDraw>();
    placed.place(world, held);
    placed.draw(world, past, 1.0, 0, held);
    skins.find(world, placed, made, meshes, draws);
}

/// `step_animation` resolves an animated model's nodes into the shared `ModelNodes` resource,
/// `copy_to_draw` shares it with the drawn world, and `Skins::find` reads it under a shared lock
/// without falling back or re-resolving.
#[test]
fn animated_skinning_shares_model_nodes_across_copy_to_draw() {
    use gg_world::models::ModelNodes;

    use crate::{WorldAnimation, step_animation};

    let mut cx = Context::seeded(1);
    let fox = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/models/fox");
    let model = cx
        .add_model("fox", fox.join("Fox.gltf"))
        .expect("the Fox reads");
    let root = model.spawn(cx.world_mut(), Transform::IDENTITY);
    let (clip, parts_len) = {
        let nodes = cx.world().assets().nodes(model).expect("its nodes");
        (nodes.clips[0].name.clone(), nodes.parts.len())
    };
    cx.world_mut().play(root, &clip, 0.0).expect("its clip");
    for _ in 0..8 {
        step_animation(cx.world_mut());
    }
    let version = cx.world().version();
    assert!(
        cx.world()
            .resource::<ModelNodes>()
            .expect("populated by step_animation")
            .read()
            .get(version, root, model, parts_len)
            .is_some(),
        "animated root cached in ModelNodes"
    );

    let mut draw_world = World::default();
    let drawn = draw_world.copy_to_draw(cx.world_mut(), None);
    assert_eq!(draw_world.version(), version);
    let draw_rev = draw_world
        .resource::<ModelNodes>()
        .expect("copied to draw world")
        .read()
        .rev();

    let (mut past, mut placed, mut skins, mut draws) = (
        Past::default(),
        Placements::default(),
        Skins::default(),
        Draws::default(),
    );
    skin_world(
        &draw_world,
        (&mut past, &mut placed, &mut skins),
        &cx.project.loaded.made,
        (&mut cx.gpu.meshes, &mut draws),
    );
    assert_eq!(
        draw_world
            .resource::<ModelNodes>()
            .expect("still present")
            .read()
            .rev(),
        draw_rev,
        "Skins::find hit the shared ModelNodes under read lock"
    );
    assert_eq!(skins.fallback_nodes().occupied_len(), 0);
    let skinned: Vec<Vec<Mat4>> = draws.skins().map(|(_, joints)| joints.to_vec()).collect();
    let [joints] = &skinned[..] else {
        panic!("one skinned root: {skinned:?}");
    };
    assert_eq!(joints.len(), 24);
    assert!(
        joints.iter().any(|j| !j.abs_diff_eq(Mat4::IDENTITY, 1e-4)),
        "animated pose moved joints away from bind pose"
    );

    // Another animation tick with unchanged world version keeps `clone_from` an O(1) skip.
    step_animation(cx.world_mut());
    assert_eq!(cx.world().version(), version);
    let _ = draw_world.copy_to_draw(cx.world_mut(), Some(drawn));
    assert_eq!(
        draw_world
            .resource::<ModelNodes>()
            .expect("still present")
            .read()
            .rev(),
        draw_rev,
        "unchanged ModelNodes skips clone_from work"
    );
}

/// Non-animated skinned roots use `Skins`'s fallback cache when no `ModelNodes` resource exists,
/// and populate the shared `ModelNodes` resource on a miss when one exists beside animated roots.
#[test]
fn non_animated_skinned_root_uses_fallback_or_shared_write_path() {
    use gg_world::models::ModelNodes;

    use crate::{WorldAnimation, step_animation};

    // Case 1: no `ModelNodes` resource in the world -> fallback cache only, never mutates world.
    let mut cx = Context::seeded(1);
    let fox = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/models/fox");
    let model = cx
        .add_model("fox", fox.join("Fox.gltf"))
        .expect("the Fox reads");
    let static_root = model.spawn(cx.world_mut(), Transform::IDENTITY);
    let parts_len = cx
        .world()
        .assets()
        .nodes(model)
        .expect("its nodes")
        .parts
        .len();
    assert!(cx.world().resource::<ModelNodes>().is_none());
    cx.draw_world(1.0, 0.0, 0);
    assert!(
        cx.world().resource::<ModelNodes>().is_none(),
        "Skins::find never inserts ModelNodes into the world"
    );
    assert_eq!(cx.drawing.scratch.skins.fallback_nodes().occupied_len(), 1);
    assert_eq!(cx.frame.draws.skins().count(), 1);
    let fallback_rev = cx.drawing.scratch.skins.fallback_nodes().rev();
    cx.frame.draws.clear();
    cx.draw_world(1.0, 0.0, 0);
    assert_eq!(
        cx.drawing.scratch.skins.fallback_nodes().rev(),
        fallback_rev,
        "second frame hits fallback cache"
    );

    // Case 2: animated root creates `ModelNodes`, non-animated root resolves via write upgrade
    // and stays cached across steady `copy_to_draw` ticks.
    let animated_root = model.spawn(cx.world_mut(), Transform::IDENTITY);
    let clip = cx.world().assets().nodes(model).expect("its nodes").clips[0]
        .name
        .clone();
    cx.world_mut()
        .play(animated_root, &clip, 0.0)
        .expect("its clip");
    step_animation(cx.world_mut());
    assert_eq!(
        cx.world()
            .resource::<ModelNodes>()
            .expect("created by step_animation")
            .read()
            .occupied_len(),
        1,
        "only the animated root resolved during step_animation"
    );

    let mut draw_world = World::default();
    let drawn = draw_world.copy_to_draw(cx.world_mut(), None);
    let (mut past, mut placed, mut skins, mut draws) = (
        Past::default(),
        Placements::default(),
        Skins::default(),
        Draws::default(),
    );
    skin_world(
        &draw_world,
        (&mut past, &mut placed, &mut skins),
        &cx.project.loaded.made,
        (&mut cx.gpu.meshes, &mut draws),
    );
    assert_eq!(draws.skins().count(), 2);
    assert_eq!(skins.fallback_nodes().occupied_len(), 0);
    let version = draw_world.version();
    let shared_rev = {
        let cache = draw_world.resource::<ModelNodes>().expect("copied").read();
        assert_eq!(cache.occupied_len(), 2);
        assert!(
            cache
                .get(version, animated_root, model, parts_len)
                .is_some()
        );
        assert!(cache.get(version, static_root, model, parts_len).is_some());
        cache.rev()
    };

    // Next tick + copy_to_draw preserves both entries on `draw_world` without re-resolving.
    step_animation(cx.world_mut());
    let _ = draw_world.copy_to_draw(cx.world_mut(), Some(drawn));
    skin_world(
        &draw_world,
        (&mut past, &mut placed, &mut skins),
        &cx.project.loaded.made,
        (&mut cx.gpu.meshes, &mut draws),
    );
    assert_eq!(draws.skins().count(), 2);
    assert_eq!(
        draw_world
            .resource::<ModelNodes>()
            .expect("copied")
            .read()
            .rev(),
        shared_rev,
        "both animated and non-animated roots hit under read lock"
    );
}

/// Cached model nodes invalidate and re-resolve cleanly on `despawn`, `set_field(ModelRoot)`,
/// `fit_model`, and `rewind`.
#[test]
fn model_nodes_cache_invalidates_on_despawn_set_field_fit_model_and_rewind() {
    use gg_world::models::ModelNodes;

    use crate::{WorldAnimation, step_animation};

    let scratch = crate::dirs::tests::Scratch::new("model-nodes-invalidation");
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let fox_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/models/fox");
    for file in ["Fox.gltf", "Fox.bin", "Texture.png"] {
        std::fs::copy(fox_dir.join(file), scratch.0.join(file)).expect("copied");
    }

    let mut cx = Context::seeded(1);
    let fox = cx
        .add_model("fox", fox_dir.join("Fox.gltf"))
        .expect("the Fox reads");
    let fox_alt = cx
        .add_model("fox_alt", scratch.0.join("Fox.gltf"))
        .expect("the second Fox reads");
    assert_ne!(fox, fox_alt);

    let root = fox.spawn(cx.world_mut(), Transform::IDENTITY);
    let (clip, parts_len, leaf_part, leaf_joint_idx) = {
        let world = cx.world();
        let nodes = world.assets().nodes(fox).expect("its nodes");
        let id = world.id(root).expect("alive");
        let skin_idx = nodes
            .parts
            .iter()
            .find_map(|p| p.skin.filter(|_| p.primitive.is_some()))
            .expect("a skinned part");
        let skin = &nodes.skins[skin_idx];
        let (joint_idx, &part) = skin
            .joints
            .iter()
            .enumerate()
            .find(|&(_, &part)| {
                let entity = crate::ecs::node_id(id, part as usize)
                    .and_then(|nid| world.entity(nid))
                    .expect("spawned");
                world.children(entity).expect("alive").next().is_none()
            })
            .expect("a leaf joint");
        (
            nodes.clips[0].name.clone(),
            nodes.parts.len(),
            part as usize,
            joint_idx,
        )
    };
    cx.world_mut().play(root, &clip, 0.0).expect("its clip");
    for _ in 0..8 {
        step_animation(cx.world_mut());
    }
    cx.draw_world(1.0, 0.0, 0);
    assert_eq!(cx.frame.draws.skins().count(), 1);
    let snapshot = cx.world().clone();

    // 1. Despawning a joint node invalidates the cache and skins that joint as identity.
    let leaf_entity = {
        let world = cx.world();
        world
            .resource::<ModelNodes>()
            .expect("cached")
            .read()
            .get(world.version(), root, fox, parts_len)
            .expect("resolved")[leaf_part]
            .expect("leaf alive")
    };
    cx.world_mut().despawn(leaf_entity).expect("alive");
    assert!(
        cx.world()
            .resource::<ModelNodes>()
            .expect("cached")
            .read()
            .get(cx.world().version(), root, fox, parts_len)
            .is_none(),
        "despawn invalidates cached version"
    );
    cx.frame.draws.clear();
    cx.draw_world(1.0, 0.0, 0);
    let joints_despawned: Vec<Mat4> = cx
        .frame
        .draws
        .skins()
        .next()
        .expect("still skinned")
        .1
        .to_vec();
    assert_eq!(joints_despawned[leaf_joint_idx], Mat4::IDENTITY);
    assert_eq!(
        cx.world()
            .resource::<ModelNodes>()
            .expect("cached")
            .read()
            .get(cx.world().version(), root, fox, parts_len)
            .expect("re-resolved")[leaf_part],
        None
    );

    // 2. Rewinding restores the despawned joint and invalidates the cache via bumped version.
    cx.world_mut().rewind(&snapshot);
    assert!(
        cx.world()
            .resource::<ModelNodes>()
            .expect("cached")
            .read()
            .get(cx.world().version(), root, fox, parts_len)
            .is_none(),
        "rewind bumps world.version() past both worlds"
    );
    cx.frame.draws.clear();
    cx.draw_world(1.0, 0.0, 0);
    assert!(
        cx.world()
            .resource::<ModelNodes>()
            .expect("cached")
            .read()
            .get(cx.world().version(), root, fox, parts_len)
            .expect("re-resolved after rewind")[leaf_part]
            .is_some()
    );

    // 3. `set_field(ModelRoot)` switches to another model and re-resolves the new model's nodes.
    let before_nodes = cx
        .world()
        .resource::<ModelNodes>()
        .expect("cached")
        .read()
        .get(cx.world().version(), root, fox, parts_len)
        .expect("resolved")
        .to_vec();
    cx.world_mut()
        .set_field(root, "ModelRoot", "0", &Value::Model(fox_alt))
        .expect("ModelRoot switches");
    assert!(
        cx.world()
            .resource::<ModelNodes>()
            .expect("cached")
            .read()
            .get(cx.world().version(), root, fox_alt, parts_len)
            .is_none()
    );
    step_animation(cx.world_mut());
    cx.frame.draws.clear();
    cx.draw_world(1.0, 0.0, 0);
    assert_eq!(cx.frame.draws.skins().count(), 1);
    let after_nodes = cx
        .world()
        .resource::<ModelNodes>()
        .expect("cached")
        .read()
        .get(cx.world().version(), root, fox_alt, parts_len)
        .expect("re-resolved for fox_alt")
        .to_vec();
    assert_ne!(
        after_nodes, before_nodes,
        "new model spawned fresh node entities"
    );

    // 4. `fit_model` invalidates the cache even when no entity rows move.
    #[cfg(feature = "dev")]
    {
        let was = cx.world().assets().nodes(fox_alt).expect("added").clone();
        cx.world_mut().fit_model(fox_alt, &was);
        assert!(
            cx.world()
                .resource::<ModelNodes>()
                .expect("cached")
                .read()
                .get(cx.world().version(), root, fox_alt, parts_len)
                .is_none(),
            "fit_model bumps version and invalidates cached nodes"
        );
        cx.frame.draws.clear();
        cx.draw_world(1.0, 0.0, 0);
        assert!(
            cx.world()
                .resource::<ModelNodes>()
                .expect("cached")
                .read()
                .get(cx.world().version(), root, fox_alt, parts_len)
                .is_some()
        );
    }
}

/// A world's model draw naming a material past the run's draws nothing, and is warned of once.
///
/// Text from a peer, a server or a snapshot can hold such a draw. An opaque one isn't held in the
/// scene, and a blending one isn't pushed. The run's own model draws beside them draw as ever.
#[test]
fn model_draws_naming_materials_the_run_lacks_draw_nothing() {
    use gg_core::math::Vec4;
    use gg_renderer::{AlphaMode, Material, ModelMesh, ModelVertex};

    let logged = crate::testing::logged();
    let mut cx = Context::seeded(1);
    let corner = ModelVertex {
        position: Vec3::ZERO,
        uv: Vec2::ZERO,
        color: Vec4::ONE,
        normal: Vec3::Z,
        tangent: Vec4::X,
    };
    let packed = ModelMesh::pack("triangle", &[corner; 3], vec![0, 1, 2], Vec::new());
    let mesh = (cx.gpu.meshes)
        .add_model("triangle", &packed.expect("a mesh"))
        .expect("a mesh");
    let mut draw = |alpha| {
        let material = cx.gpu.materials.add(&Material {
            alpha,
            ..Material::default()
        });
        MeshDraw::with_material(mesh, material, &cx.gpu.materials, &mut cx.gpu.shaders)
    };
    let (opaque, blended) = (draw(AlphaMode::Opaque), draw(AlphaMode::Blend));
    let past = |draw: MeshDraw| {
        let (mesh, shader, opaque, culls, params) = draw.parts();
        let mut params = params.to_vec();
        params[..4].copy_from_slice(&4_000_000_000u32.to_ne_bytes());
        MeshDraw::from_parts(mesh, shader, opaque, culls, &params).expect("parts")
    };
    let held = cx.world_mut().spawn((Transform::IDENTITY, opaque));
    cx.world_mut().spawn((Transform::IDENTITY, past(opaque)));
    cx.world_mut().spawn((Transform::IDENTITY, blended));
    cx.draw_world(1.0, 0.0, 0);
    let set: Vec<u32> = (cx.drawing.scene.changes().flatten())
        .filter_map(|(slot, set)| set.map(|_| slot))
        .collect();
    assert_eq!(set, [held.slot() as u32], "only the opaque draw in reach");
    let pushed = cx.frame.draws.len();
    cx.world_mut().spawn((Transform::IDENTITY, past(blended)));
    for _ in 0..2 {
        cx.frame.draws.clear();
        cx.draw_world(1.0, 0.0, 0);
        assert_eq!(
            cx.frame.draws.len(),
            pushed,
            "only the blending draw in reach"
        );
    }
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let warned = codes.iter().filter(|code| *code == "renderer.bad_draw");
    assert_eq!(warned.count(), 2, "each of the two, once: {codes:?}");
}

/// A world's draw through the engine's sprite shader draws nothing, and is warned of.
///
/// The sprite shader reads texture and sampler indices from its parameters, so text from a peer,
/// a server or a snapshot could have it index past the bindless set. Only the engine draws through
/// it, never from a world. The run's own sprite draws as ever.
#[test]
fn world_draws_through_the_sprite_shader_draw_nothing() {
    let logged = crate::testing::logged();
    let mut cx = Context::seeded(1);
    cx.world_mut()
        .spawn((Transform::IDENTITY, Sprite::default()));
    cx.draw_world(1.0, 0.0, 0);
    let pushed = cx.frame.draws.len();
    // A sprite's parameters, of the quad's mesh, with a sampler past every sampler.
    let mut params = [0; 52];
    params[36..40].copy_from_slice(&0xffff_fff0_u32.to_ne_bytes());
    let draw = MeshDraw::from_parts(0, 0, false, false, &params).expect("parts");
    cx.world_mut().spawn((Transform::IDENTITY, draw));
    for _ in 0..2 {
        cx.frame.draws.clear();
        cx.draw_world(1.0, 0.0, 0);
        assert_eq!(cx.frame.draws.len(), pushed, "only the sprite");
    }
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let warned = codes.iter().filter(|code| *code == "renderer.bad_draw");
    assert_eq!(warned.count(), 1, "{codes:?}");
}

/// A refused blending draw costs no allocation as frames check it again.
///
/// A table whose meshes change each frame has each of its rows checked again each frame. Only the
/// one warning writes why a draw is refused.
#[test]
fn a_refused_draw_checked_again_allocates_nothing() {
    let mut cx = Context::seeded(1);
    // Through the sprite shader, which no world's draw names.
    let draw = MeshDraw::from_parts(0, 0, false, false, &[0; 52]).expect("parts");
    let refused = cx.world_mut().spawn((Transform::IDENTITY, draw));
    let frame = |cx: &mut Context| {
        // Marks the table's meshes changed.
        *cx.world_mut().get_mut::<MeshDraw>(refused).expect("a draw") = draw;
        cx.frame.draws.clear();
        cx.draw_world(1.0, 0.0, 0);
    };
    // The first frames warn and grow what frames keep.
    for _ in 0..3 {
        frame(&mut cx);
    }
    let (allocated, ()) = crate::allocations::counted(|| {
        for _ in 0..3 {
            frame(&mut cx);
        }
    });
    assert_eq!(allocated, 0);
}

/// A world's draws are checked again once the run hands out more shaders or materials.
///
/// A world can come before the model whose draws it holds loads. A draw naming a shader not yet
/// handed out draws nothing. Once the model's shaders and materials come, a draw naming them
/// draws, opaque or blending. One naming a material past the run's still draws nothing, though
/// its shader, when first checked, was none of the model shaders.
#[test]
fn world_draws_are_checked_again_as_the_run_adds_shaders_and_materials() {
    use gg_core::math::Vec4;
    use gg_renderer::{AlphaMode, Material, ModelMesh, ModelVertex, Uploads};

    let logged = crate::testing::logged();
    let mut cx = Context::seeded(1);
    let corner = ModelVertex {
        position: Vec3::ZERO,
        uv: Vec2::ZERO,
        color: Vec4::ONE,
        normal: Vec3::Z,
        tangent: Vec4::X,
    };
    let packed = ModelMesh::pack("triangle", &[corner; 3], vec![0, 1, 2], Vec::new());
    let mesh = (cx.gpu.meshes)
        .add_model("triangle", &packed.expect("a mesh"))
        .expect("a mesh");
    // The model shaders come next, opaque, masked, then blended, as a model's load adds them.
    let (opaque, blended) = (cx.gpu.shaders.count(), cx.gpu.shaders.count() + 2);
    // An untinted model draw of `material` through `shader`, as a world's text holds it.
    let draw = |shader, writes_depth, material: u32| {
        let mut params = material.to_ne_bytes().to_vec();
        let floats = [1.0f32, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0];
        params.extend(floats.iter().flat_map(|float| float.to_ne_bytes()));
        MeshDraw::from_parts(mesh.index(), shader, writes_depth, true, &params).expect("parts")
    };
    let past = 4_000_000_000;
    let held = (cx.world_mut()).spawn((Transform::IDENTITY, draw(opaque, true, 0)));
    (cx.world_mut()).spawn((Transform::IDENTITY, draw(opaque, true, past)));
    (cx.world_mut()).spawn((Transform::IDENTITY, draw(blended, false, 1)));
    (cx.world_mut()).spawn((Transform::IDENTITY, draw(blended, false, past)));
    // The scene's slots set, and how many draws were pushed.
    let frame = |cx: &mut Context| {
        cx.frame.draws.clear();
        cx.draw_world(1.0, 0.0, 0);
        let set: Vec<u32> = (cx.drawing.scene.changes().flatten())
            .filter_map(|(slot, set)| set.map(|_| slot))
            .collect();
        Uploads::default().take_scene(&mut cx.drawing.scene);
        (set, cx.frame.draws.len())
    };
    let (set, pushed) = frame(&mut cx);
    assert_eq!(set, [0; 0], "no model shader yet");
    // The model loads.
    cx.gpu.shaders.add_model_shaders();
    for alpha in [AlphaMode::Opaque, AlphaMode::Blend] {
        let material = cx.gpu.materials.add(&Material {
            alpha,
            ..Material::default()
        });
        let own = MeshDraw::with_material(mesh, material, &cx.gpu.materials, &mut cx.gpu.shaders);
        assert_eq!(own.parts().1, [opaque, blended][material.index() as usize]);
    }
    let (set, now) = frame(&mut cx);
    assert_eq!(set, [held.slot() as u32], "only the opaque draw in reach");
    assert_eq!(now, pushed + 1, "only the blending draw in reach");
    assert_eq!(frame(&mut cx), (Vec::new(), now), "nothing more");
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let warned = codes.iter().filter(|code| *code == "renderer.bad_draw");
    assert_eq!(
        warned.count(),
        2,
        "the scene's and the draws', once each: {codes:?}"
    );
}

/// A record of calls that a layer and its ticker share.
type Calls = Shared<Vec<String>>;

/// Records each call by layer name, its ticker's too; handles events if `handles`.
struct Probe {
    name: &'static str,
    handles: bool,
    calls: Calls,
}

impl Layer for Probe {
    fn attach(&mut self, _: &mut Context) {
        self.calls
            .borrow_mut()
            .push(format!("attach {}", self.name));
    }
    fn detach(&mut self, _: &mut Context) {
        self.calls
            .borrow_mut()
            .push(format!("detach {}", self.name));
    }
    fn ticks(&mut self) -> Option<Ticks> {
        let (calls, name) = (self.calls.clone(), self.name);
        Some(Ticks::each(move |_, _| {
            calls.borrow_mut().push(format!("tick {name}"));
        }))
    }
    fn update(&mut self, _: &mut Context, _: Duration) {
        self.calls
            .borrow_mut()
            .push(format!("update {}", self.name));
    }
    fn event(&mut self, _: &mut Context, _: &Event<'_>) -> ControlFlow<()> {
        self.calls.borrow_mut().push(format!("event {}", self.name));
        if self.handles {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }
}

/// Records each event it's given, as `Debug` writes it, and handles none.
struct Seen(Rc<RefCell<Vec<String>>>);

impl Layer for Seen {
    fn event(&mut self, _: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        self.0.borrow_mut().push(format!("{event:?}"));
        ControlFlow::Continue(())
    }
}

/// Spawns an entity as it attaches, at each tick and as it detaches. If `rogue`, it also spawns one
/// as it updates.
struct Spawner {
    rogue: bool,
}

impl Layer for Spawner {
    fn attach(&mut self, cx: &mut Context) {
        cx.world_mut().spawn(Transform::IDENTITY);
    }
    fn detach(&mut self, cx: &mut Context) {
        cx.world_mut().spawn(Transform::IDENTITY);
    }
    fn ticks(&mut self) -> Option<Ticks> {
        Some(Ticks::each(|world, _| {
            world.spawn(Transform::IDENTITY);
        }))
    }
    fn update(&mut self, cx: &mut Context, _: Duration) {
        if self.rogue {
            cx.world_mut().spawn(Transform::IDENTITY);
        }
    }
}

/// Notes per key event whether the input state shows that key held.
struct Poll(Rc<RefCell<Vec<bool>>>);

impl Layer for Poll {
    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        if let Event::Key { key, .. } = *event {
            self.0.borrow_mut().push(cx.input().key_down(key));
        }
        ControlFlow::Continue(())
    }
}

/// Pushes overlay `o`, layer `a` and layer `b`, in this order. `b` handles events if `b_handles`.
///
/// Returns the stack, bottom to top `a b o`, with its call record.
fn probes(b_handles: bool) -> (Stack, Calls) {
    let calls = Calls::default();
    let probe = |name, handles| Probe {
        name,
        handles,
        calls: calls.clone(),
    };
    let mut stack = Stack::default();
    stack.push_overlay(probe("o", false));
    stack.push_layer(probe("a", false));
    stack.push_layer(probe("b", b_handles));
    (stack, calls)
}

#[test]
fn lifecycle_goes_up_the_stack_and_detach_comes_back_down() {
    let (mut stack, calls) = probes(false);
    let mut cx = Context::new(None);
    stack.attach(&mut cx).expect("loaded");
    stack.tick(&mut cx, Tick { number: 0 });
    stack.update(&mut cx, Duration::ZERO);
    stack.detach(&mut cx);
    assert_eq!(
        *calls.borrow(),
        [
            "attach a", "attach b", "attach o", "tick a", "tick b", "tick o", "update a",
            "update b", "update o", "detach o", "detach b", "detach a"
        ]
    );
    assert_eq!(stack.names(), ["Probe"; 3]);
    assert_eq!(short_name::<Vec<crate::inspector::Inspector>>(), "Vec");
}

/// What the app keeps for the user reads back as saved, also in the next run's context.
///
/// An unsaved file reads as none. A name that isn't only a file's name is refused, saving nothing.
/// A headless run reads and keeps nothing.
#[test]
fn the_apps_state_reads_back_as_it_was_kept() {
    let scratch = crate::dirs::tests::Scratch::new("app-state");
    let mut cx = Context::new(None);
    cx.keep_state_in(scratch.0.clone());
    assert_eq!(cx.read_state("projects.json").expect("read"), None);
    cx.save_state("projects.json", b"first").expect("kept");
    cx.save_state("projects.json", b"second")
        .expect("kept again");
    let mut next = Context::new(None);
    next.keep_state_in(scratch.0.clone());
    let read = next.read_state("projects.json").expect("read");
    assert_eq!(read.as_deref(), Some(&b"second"[..]));
    for name in ["", "..", "nested/projects.json", "../projects.json"] {
        let refused = cx.save_state(name, b"x").expect_err(name);
        assert_eq!(refused.code(), "engine.state", "{name:?}");
        assert_eq!(
            cx.read_state(name).err().map(|e| e.code().as_str()),
            Some("engine.state")
        );
    }
    let headless = Context::new(None);
    headless
        .save_state("projects.json", b"x")
        .expect("nothing kept");
    assert_eq!(headless.read_state("projects.json").expect("read"), None);
    let kept = std::fs::read_dir(&scratch.0).expect("listed").count();
    assert_eq!(kept, 1, "projects.json alone");
}

/// A game's own file that its reader refuses gives its backup, and warns.
#[test]
fn the_apps_state_loads_its_backup_if_its_damaged() {
    let scratch = crate::dirs::tests::Scratch::new("app-state-loads");
    let run = || {
        let mut cx = Context::new(None);
        cx.keep_state_in(scratch.0.clone());
        cx
    };
    let gold = |cx: &Context| {
        let read = |bytes: &[u8]| match str::from_utf8(bytes).map(str::parse::<u32>) {
            Ok(Ok(gold)) => Ok(gold),
            _ => Err("it isn't a number".to_owned()),
        };
        cx.load_state("gold", read).expect("a file's name")
    };
    let cx = run();
    assert_eq!(gold(&cx), None);
    cx.save_state("gold", b"5").expect("kept");
    let cx = run();
    assert_eq!(gold(&cx), Some(5));
    cx.save_state("gold", b"6").expect("kept");
    std::fs::write(scratch.0.join("gold"), "torn").expect("written");
    let logged = crate::testing::logged();
    let cx = run();
    assert_eq!(gold(&cx), Some(5));
    assert_eq!(*cx.ui.front.unread.borrow(), [("gold".to_owned(), true)]);
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert_eq!(codes, ["engine.state"]);
    let refused = cx.load_state("../gold", |_| Ok(()));
    assert_eq!(refused.expect_err("a path").code(), "engine.state");
}

/// Steps physics and navigation at its ticks, or doesn't.
struct Stepping(bool);

impl Layer for Stepping {
    fn ticks(&mut self) -> Option<Ticks> {
        let steps = self.0;
        Some(Ticks::each(move |world, _| {
            if steps {
                crate::step_navigation(world);
                crate::step_physics(world);
                crate::step_cameras(world);
            }
        }))
    }
}

/// A world holding a body, an agent and a camera rig that no layer steps warns
/// `physics.unstepped`, `navigation.unstepped` and `camera.unstepped`, once each, at the second
/// look a second apart. A world whose layer steps them, or that holds none, warns of nothing.
#[test]
fn bodies_agents_and_rigs_that_no_layer_steps_warn_once() {
    use crate::{CameraFollow, NavAgent, RigidBody2D};

    for (steps, holds) in [(false, true), (true, true), (false, false)] {
        let mut stack = Stack::default();
        stack.push_layer(Stepping(steps));
        let mut cx = Context::new(None);
        if holds {
            let world = cx.world_mut();
            world.spawn((Transform::IDENTITY, RigidBody2D::default()));
            world.spawn((Transform::IDENTITY, NavAgent::default()));
            world.spawn((Transform::IDENTITY, CameraFollow::default()));
        }
        stack.attach(&mut cx).expect("loaded");
        let logged = crate::testing::logged();
        for number in 0..64 * 3 {
            assert!(stack.tick(&mut cx, Tick { number }));
        }
        let codes: Vec<String> = logged.codes.try_iter().collect();
        let count = |code: &str| codes.iter().filter(|&logged| logged == code).count();
        let warned = usize::from(holds && !steps);
        assert_eq!(count("physics.unstepped"), warned, "{steps} {holds}");
        assert_eq!(count("navigation.unstepped"), warned, "{steps} {holds}");
        assert_eq!(count("camera.unstepped"), warned, "{steps} {holds}");
    }
}

struct Replacer;

impl Layer for Replacer {
    fn ticks(&mut self) -> Option<Ticks> {
        Some(Ticks::each(|world, _| {
            *world = World::default();
        }))
    }
}

/// A world a tick puts in the context's place shares the context's assets.
///
/// The textures the layers added stay named, and later textures are named after them.
#[test]
fn a_world_put_in_the_contexts_place_shares_its_assets() {
    let mut stack = Stack::default();
    stack.push_layer(Replacer);
    let mut cx = Context::new(None);
    stack.attach(&mut cx).expect("loaded");
    let add = |cx: &mut Context, path: &str| {
        let texture = cx.gpu.textures.add(path, [1, 1], &[0; 4], Mipmaps::None);
        let texture = texture.expect("a texture");
        cx.add_assets(|assets| assets.add_texture(texture, path.into(), path.into()));
        texture
    };
    let first = add(&mut cx, "first.png");
    stack.tick(&mut cx, Tick { number: 0 });
    let second = add(&mut cx, "second.png");
    stack.tick(&mut cx, Tick { number: 1 });
    let assets = cx.world().assets();
    assert_eq!(
        [first, second].map(|texture| assets.path(texture)),
        [Some("first.png"), Some("second.png")]
    );
}

/// A texture that a frame adds for itself, such as sand's, has no name. What a scene loads after it
/// is named all the same.
#[test]
fn a_texture_a_frame_added_keeps_no_scene_from_loading() {
    let dir = crate::dirs::tests::Scratch::new("layer-frames-texture");
    let png =
        crate::image::tests::png(png::ColorType::Rgba, png::BitDepth::Eight, 1, &[9; 4], None);
    std::fs::create_dir_all(&dir.0).expect("a directory");
    std::fs::write(dir.0.join("a.png"), &png).expect("a PNG");
    let mut cx = Context::seeded(1).root(&dir.0);
    let own = cx
        .gpu
        .textures
        .add_written("sand", [1, 1], &[0; 4])
        .expect("room");
    let added = cx.add_texture("a", "a.png").expect("a texture");
    let assets = cx.world().assets();
    assert_eq!(
        (assets.path(own), assets.path(added)),
        (None, Some("a.png"))
    );
}

#[test]
fn layers_change_the_world_as_they_attach_and_detach_and_at_their_ticks() {
    let mut stack = Stack::default();
    stack.push_layer(Spawner { rogue: false });
    let mut cx = Context::new(None);
    stack.attach(&mut cx).expect("loaded");
    stack.tick(&mut cx, Tick { number: 0 });
    stack.update(&mut cx, Duration::ZERO);
    stack.detach(&mut cx);
    assert_eq!(cx.world().query::<&Transform>().count(), 3);
}

struct Failer;

impl Layer for Failer {
    fn attach(&mut self, cx: &mut Context) {
        cx.fail(Error::new(TEST_FAILED, "it can't go on"));
    }
}

/// A layer that fails ends the run like an exit, logging its error by its code at once.
///
/// The layers still detach. Then the stack says the run failed, unlike after a plain exit.
#[test]
fn a_layer_that_fails_ends_the_run_with_its_error() {
    let logged = crate::testing::logged();
    let (mut stack, calls) = probes(false);
    stack.push_layer(Failer);
    let mut cx = Context::new(None);
    stack.attach(&mut cx).expect("loaded");
    assert!(cx.exiting());
    let codes = logged
        .codes
        .try_iter()
        .filter(|code| code.starts_with("test."));
    assert_eq!(codes.collect::<Vec<_>>(), ["test.failed"]);
    stack.detach(&mut cx);
    assert!(stack.failed());
    let detached = calls
        .borrow()
        .iter()
        .filter(|call| call.starts_with("detach"))
        .count();
    assert_eq!(detached, 3);

    let (mut stack, _) = probes(false);
    let mut cx = Context::new(None);
    stack.attach(&mut cx).expect("loaded");
    cx.exit();
    stack.detach(&mut cx);
    assert!(cx.exiting() && !stack.failed());
}

/// Each component type the engine registers has a doc, and so does each named field.
///
/// The Inspector shows the docs on hover.
#[test]
fn the_engines_components_and_their_named_fields_have_docs() {
    let cx = Context::new(None);
    let types = cx.world().types();
    let mut undocumented = Vec::new();
    for name in cx.world().component_types() {
        let info = types.info(types.find(name).expect("described"));
        if info.doc.is_empty() {
            undocumented.push(name.to_owned());
        }
        if let crate::reflect::Shape::Struct {
            fields,
            tuple: false,
        } = &info.shape
        {
            let bare = fields.iter().filter(|field| field.meta.doc.is_empty());
            undocumented.extend(bare.map(|field| format!("{name}.{}", field.name)));
        }
    }
    assert!(undocumented.is_empty(), "undocumented: {undocumented:?}");
}

#[test]
#[should_panic(expected = "only as it attaches or detaches")]
fn a_layer_changing_the_world_as_it_updates_is_a_bug() {
    let mut stack = Stack::default();
    stack.push_layer(Spawner { rogue: true });
    let mut cx = Context::new(None);
    stack.attach(&mut cx).expect("loaded");
    stack.update(&mut cx, Duration::ZERO);
}

#[test]
fn events_go_down_the_stack_until_a_layer_handles_them_but_releases_go_on() {
    let mut cx = Context::new(None);
    let (mut stack, calls) = probes(false);
    assert_eq!(
        stack.event(&mut cx, &Event::CursorEntered),
        ControlFlow::Continue(())
    );
    assert_eq!(*calls.borrow(), ["event o", "event b", "event a"]);

    // A press stops at the layer that handles it.
    let pad = crate::Pad(0);
    let stick = |value| Event::PadStick {
        pad,
        stick: crate::Stick::Left,
        value,
    };
    let trigger = |value| Event::PadTrigger {
        pad,
        trigger: crate::Trigger::Left,
        value,
    };
    let south = |pressed| Event::PadButton {
        pad,
        button: crate::PadButton::South,
        pressed,
    };
    for handled in [Event::CursorEntered, south(true)] {
        let (mut stack, calls) = probes(true);
        assert_eq!(stack.event(&mut cx, &handled), ControlFlow::Break(()));
        assert_eq!(*calls.borrow(), ["event o", "event b"], "{handled:?}");
    }

    // Releases go on so the layers below let go too. A stick or trigger away from rest reaches
    // them at rest.
    let seen = Rc::new(RefCell::new(Vec::new()));
    let mut stack = Stack::default();
    stack.push_layer(Seen(seen.clone()));
    stack.push_layer(Probe {
        name: "menu",
        handles: true,
        calls: Calls::default(),
    });
    for (handled, rest) in [
        (stick(Vec2::Y), stick(Vec2::ZERO)),
        (trigger(0.5), trigger(0.0)),
    ] {
        assert_eq!(stack.event(&mut cx, &handled), ControlFlow::Break(()));
        let seen: Vec<String> = seen.borrow_mut().drain(..).collect();
        assert_eq!(seen, [format!("{rest:?}")], "{handled:?}");
    }
    for lets_go in [
        Event::key(Key::Space, false, false),
        Event::MouseButton {
            button: crate::MouseButton::Left,
            pressed: false,
        },
        Event::Focused(false),
        south(false),
        stick(Vec2::ZERO),
        trigger(0.0),
    ] {
        let (mut stack, calls) = probes(true);
        assert_eq!(stack.event(&mut cx, &lets_go), ControlFlow::Break(()));
        assert_eq!(
            *calls.borrow(),
            ["event o", "event b", "event a"],
            "{lets_go:?}"
        );
    }
}

#[test]
fn the_input_state_takes_each_event_before_the_layers() {
    let held = Rc::new(RefCell::new(Vec::new()));
    let mut stack = Stack::default();
    stack.push_layer(Poll(held.clone()));
    let mut cx = Context::new(None);
    for pressed in [true, false] {
        let key = Event::key(Key::Space, pressed, false);
        let _ = stack.event(&mut cx, &key);
    }
    assert_eq!(*held.borrow(), [true, false]);
}

/// Keeps [`Layer::dev_ui`]'s default.
#[cfg(feature = "dev")]
struct Quiet;

#[cfg(feature = "dev")]
impl Layer for Quiet {}

/// Draws nothing, through a `dev_ui` of its own.
#[cfg(feature = "dev")]
struct Blank;

#[cfg(feature = "dev")]
impl Layer for Blank {
    fn dev_ui(&mut self, _: &mut Context, _: &mut DevUi<'_>) {}
}

/// Draws what the layer it wraps does, through a `dev_ui` of its own.
#[cfg(feature = "dev")]
struct Wrapper(Quiet);

#[cfg(feature = "dev")]
impl Layer for Wrapper {
    fn dev_ui(&mut self, cx: &mut Context, ui: &mut DevUi<'_>) {
        self.0.dev_ui(cx, ui);
    }
}

#[cfg(feature = "dev")]
fn draws_dev_ui(mut stack: Stack) -> bool {
    let egui = crate::egui_context();
    let mut dock = crate::dock::Dock::new(None, crate::chrome::Chrome::Os, None, false, &[]);
    let mut cx = Context::new(None);
    let mut draws = false;
    let mut output = egui.run_ui(egui::RawInput::default(), |root| {
        dock.begin(root);
        draws |= stack.dev_ui(&mut cx, &mut DevUi::new(root, &mut dock));
        dock.end(root);
    });
    // As the renderer would have.
    output.textures_delta.clear();
    draws
}

/// A layer draws UI unless its `dev_ui` is its type's default.
///
/// A layer with its own `dev_ui` draws, even when it draws nothing. So does a layer whose `dev_ui`
/// calls another layer's default.
#[cfg(feature = "dev")]
#[test]
fn layers_draw_dev_ui_unless_theirs_is_the_default() {
    let stack = |push: &dyn Fn(&mut Stack)| {
        let mut stack = Stack::default();
        push(&mut stack);
        stack
    };
    assert!(!draws_dev_ui(stack(&|_| {})), "no layers");
    assert!(!draws_dev_ui(stack(&|stack| {
        stack.push_layer(Quiet);
        stack.push_overlay(Quiet);
    })));
    assert!(draws_dev_ui(stack(&|stack| {
        stack.push_layer(Quiet);
        stack.push_overlay(Blank);
    })));
    assert!(draws_dev_ui(stack(
        &|stack| stack.push_layer(Wrapper(Quiet))
    )));
}

/// A run that reads a package loads from it what layers add and text names, with no files on disk.
///
/// - Textures, compressed, by path, by ID, and by ID in text.
/// - Cooked models, with levels of detail and compressed images.
/// - Scene text and scripts.
/// - Prefabs by ID.
/// - A baked sheet's cooked description, and the maps it names.
#[test]
fn a_run_loads_from_its_package_with_no_file_on_the_disk() {
    use crate::image::Compressed;
    use crate::image::tests::ktx2;
    use crate::package::{Kind, Package, Writer};

    let dir = crate::dirs::tests::Scratch::new("package-loads");
    // The root is never made, so whatever loads, loads from the package.
    let root = dir.0.join("game");
    // A block of BC7, in KTX2.
    let block = |size| ktx2(Compressed::Bc7Srgb.vulkan(), size, &[vec![0; 16]], true);
    // The glTF tests' model, cooked. Each primitive's triangles appear twice (the second level),
    // and each image is a block.
    let glb = crate::gltf::tests::model();
    let read = |_: &Path, _: u64| Ok(glb.clone());
    let mut model = (crate::gltf::read("m", Path::new("m.glb"), read, u64::MAX))
        .unwrap_or_else(|error| panic!("{error:#}"));
    for primitive in &mut model.primitives {
        let count = primitive.indices.len() as u32;
        primitive.indices.extend_from_within(..);
        let levels = vec![
            gg_renderer::Lod {
                start: 0,
                count,
                error: 0.0,
            },
            gg_renderer::Lod {
                start: count,
                count,
                error: 0.5,
            },
        ];
        let mesh = crate::model::pack_levels("m", primitive, levels).expect("a mesh");
        primitive.mesh = Some(mesh);
    }
    // Each image is compressed as its contents say, like the cooker does.
    let images: Vec<_> = (model.images.iter().enumerate())
        .map(|(i, image)| {
            let holds = crate::model::texels(&model.primitives, i);
            let format = Compressed::of(holds).vulkan();
            let size = image.size.map(|side| side.min(4));
            ktx2(format, size, &[vec![0; 16]], true)
        })
        .collect();
    let still = "local Still = gg.declare(\"Still\", { rate = 1 })\nreturn Still\n";
    let mut writer = Writer::new(".", Some("scenes/main.ron"), None);
    let id = 0x5f3c_9a1e_07b2_d846;
    writer
        .add("textures/stone.png", Some(id), Kind::Texture, block([1, 1]))
        .unwrap();
    let cooked = crate::cooked::encode(&model, &images);
    writer
        .add("models/m.glb", None, Kind::Model, cooked)
        .unwrap();
    let scene = b"(\n    entities: {},\n)\n".to_vec();
    writer
        .add("scenes/main.ron", None, Kind::File, scene.clone())
        .unwrap();
    writer
        .add("scripts/still.luau", None, Kind::File, still.into())
        .unwrap();
    let lamp = b"(\n    entities: {\n        \"0000000000000001\": (\n            Sprite: (\n                \
                     texture: Some(\"5f3c9a1e07b2d846\"),\n            ),\n        ),\n    },\n)\n";
    let lamp_id = 0x6b5e_1c3f_29d0_a487;
    writer
        .add(
            "prefabs/lamp.prefab",
            Some(lamp_id),
            Kind::File,
            lamp.to_vec(),
        )
        .unwrap();
    // A baked sheet: its colors (BC7 sRGB), normal map (BC5), and description cooked.
    writer
        .add("art/rock.png", None, Kind::Texture, block([1, 1]))
        .unwrap();
    let normal_block = ktx2(Compressed::Bc5.vulkan(), [1, 1], &[vec![0; 16]], true);
    writer
        .add("art/rock.normal.png", None, Kind::Texture, normal_block)
        .unwrap();
    let maps = ["color", "normal"].map(String::from);
    let cells = crate::sheet::SheetCells::from_parts(
        [[68, 132], [64, 128]],
        (2, 1),
        (Some(1.0), 1.0),
        [0.0, -0.25],
        &maps,
    );
    writer
        .add("art/rock.sheet", None, Kind::Sheet, cells.cooked())
        .unwrap();
    let path = dir.0.join("game.ggpk");
    writer.write(&path).unwrap();
    let mut cx = Context::seeded(1);
    cx.project.root = Some(root.clone());
    cx.project.files = Files::package(Arc::new(Package::open(&path).unwrap()), root.clone());
    assert!(cx.reads_package());
    let rock = (cx.add_texture("rock", root.join("art/rock.png")))
        .unwrap_or_else(|error| panic!("{error:#}"));
    let described = cx.project.assets.sheet(rock).expect("a baked sheet");
    assert_eq!(described.cells, cells);
    let normal = described.normal.expect("its normal map");
    assert_eq!(cx.project.assets.path(normal), Some("art/rock.normal.png"));
    assert_eq!(described.surface, None, "it has no surface map");

    let stone = (cx.add_texture("stone", root.join("textures/stone.png")))
        .unwrap_or_else(|error| panic!("{error:#}"));
    assert_eq!(
        cx.project.assets.name(stone),
        Some("5f3c9a1e07b2d846"),
        "named by its ID"
    );
    assert_eq!(cx.project.assets.path(stone), Some("textures/stone.png"));
    let again = cx.add_texture("again", root.join("textures/../textures/stone.png"));
    assert_eq!(again.expect("the same"), stone);
    let gone = cx.add_texture("gone", root.join("textures/gone.png"));
    assert_eq!(
        gone.expect_err("not in the package").code(),
        "asset.bad_texture"
    );
    let (meshes, textures) = (cx.gpu.meshes.count(), cx.gpu.textures.count());
    (cx.add_model("m", root.join("models/m.glb"))).unwrap_or_else(|error| panic!("{error:#}"));
    let added = (
        cx.gpu.meshes.count() - meshes,
        cx.gpu.textures.count() - textures,
    );
    let counts = (model.primitives.len() as u32, model.images.len() as u32 + 1);
    assert_eq!(
        added, counts,
        "a mesh for each primitive, a texture for each image and for the normal map's spread"
    );
    // By ID, like text names it. A run without `dev` finds the ID only in the package.
    cx.load_named([Asset::Texture("5f3c9a1e07b2d846")], false);
    assert_eq!(cx.project.assets.texture("5f3c9a1e07b2d846"), Some(stone));
    let unknown = cx.asset_path("0123456789abcdef", "texture", false);
    assert_eq!(unknown.expect_err("no such ID").code(), "asset.unknown_id");

    let read =
        crate::scene_files::read_scene_from(&root.join("scenes/main.ron"), &cx.project.files);
    assert_eq!(read.expect("the scene's text").as_bytes(), scene);
    let mut scripts = crate::Scripts::new().expect("Luau starts");
    let declared = scripts.load(&mut cx, root.join("scripts/still.luau"));
    assert_eq!(declared.expect("the script loads"), "Still");
    // A prefab by ID, whose instance's sprite shows the texture it names.
    cx.load_named([Asset::Prefab("6b5e1c3f29d0a487")], false);
    let prefab = (cx.project.assets.prefab("6b5e1c3f29d0a487")).expect("by its ID");
    assert_eq!(cx.project.assets.prefab_path(prefab), "prefabs/lamp.prefab");
    let placed = prefab.spawn(cx.world_mut(), Transform::IDENTITY);
    let placed = placed.unwrap_or_else(|error| panic!("{error:#}"));
    let sprite = cx.world().get::<Sprite>(placed).expect("the prefab's");
    assert_eq!(sprite.texture, Some(stone));
    // A scan, like the tool API's `assets` asks for, doesn't read the disk under the root or write
    // an ID file either.
    #[cfg(feature = "dev")]
    {
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("unlisted.png"), b"").unwrap();
        cx.scan_assets(true);
        assert!(
            !root.join("unlisted.png.meta").exists(),
            "an ID file written"
        );
    }
}

#[test]
fn a_sprite_sheet_loads_only_if_its_cells_fit_its_image() {
    let scratch = crate::dirs::tests::Scratch::new("sheet-cells");
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let path = scratch.0.join("tiles.png");
    let (rgba, eight) = (png::ColorType::Rgba, png::BitDepth::Eight);
    std::fs::write(&path, image::tests::png(rgba, eight, 64, &[0; 256], None)).expect("a PNG");
    let mut cx = Context::seeded(0);
    let count = cx.gpu.textures.count();
    for cell in [[0, 1], [16, 0], [65, 1], [16, 2]] {
        let error = (cx.add_sprite_sheet("tiles", &path, cell)).expect_err("cells that don't fit");
        assert_eq!(error.code(), "asset.bad_sheet_cells", "{cell:?}");
        let message = error.to_string();
        assert!(
            message.contains("\"tiles\"")
                && message.contains(&path.display().to_string())
                && message.contains("64x1"),
            "{message}"
        );
    }
    assert_eq!(cx.gpu.textures.count(), count, "they took no texture");
    let sheet = cx.add_sprite_sheet("tiles", &path, [64, 1]);
    let sheet = sheet.expect("a sheet");
    assert_eq!((sheet.size, sheet.cell), ([64, 1], [64, 1]));
}

#[test]
fn a_model_that_cant_be_read_fails_naming_its_file() {
    let path = Path::new("no such folder/truck.glb");
    let error = Context::seeded(0)
        .add_model("truck", path)
        .expect_err("no model");
    assert_eq!(error.code(), "asset.bad_model");
    let message = error.to_string();
    assert!(
        message.contains("\"truck\"") && message.contains(&path.display().to_string()),
        "{message}"
    );
}

/// A texture's file added again by another form of its path gives the first texture without
/// loading again.
///
/// A sprite sheet's file does the same (cut by the image's size). The first path's name stays, and
/// the other path names the texture too. Each add notes its own path, because a snapshot's asset
/// lines count the adds.
#[test]
fn a_texture_added_twice_loads_once_however_its_path_is_written() {
    let scratch = crate::dirs::tests::Scratch::new("texture-once");
    let root = scratch.0.clone();
    std::fs::create_dir_all(root.join("assets")).expect("a directory");
    let png = image::tests::png(
        png::ColorType::Rgba,
        png::BitDepth::Eight,
        4,
        &[9; 16],
        None,
    );
    std::fs::write(root.join("assets/tiles.png"), png).expect("a PNG");
    let plain = root.join("assets").join("tiles.png");
    // A path through `..`, which only resolving the file shows to be the same.
    let dotted = root.join("./assets/../assets/tiles.png");
    let mut cx = Context::seeded(0).root(root.clone());
    let texture = cx.add_texture("tiles", &plain).expect("a texture");
    let count = cx.gpu.textures.count();
    assert_eq!(cx.add_texture("again", &dotted).expect("it again"), texture);
    assert_eq!(cx.gpu.textures.count(), count, "loaded once");
    let sheet = cx
        .add_sprite_sheet("tiles", &dotted, [2, 1])
        .expect("a sheet");
    assert_eq!(
        (sheet.texture, sheet.size, sheet.cell),
        (texture, [4, 1], [2, 1])
    );
    let error = (cx.add_sprite_sheet("tiles", &plain, [8, 1])).expect_err("cells too wide");
    assert_eq!(error.code(), "asset.bad_sheet_cells");
    assert_eq!(cx.gpu.textures.count(), count);
    let (first, other) = ("assets/tiles.png", "assets/../assets/tiles.png");
    assert_eq!(cx.project.assets.path(texture), Some(first));
    assert_eq!(cx.project.assets.texture(other), Some(texture));
    let note = |name: &str| format!("texture {} 1 {count} {name}", cx.gpu.meshes.count());
    let added: Vec<&str> = (cx.project.assets.added())
        .iter()
        .map(|note| &**note)
        .collect();
    assert_eq!(added, [note(first), note(other), note(other)]);

    let mut sheet_first = Context::seeded(0).root(root);
    let sheet = (sheet_first.add_sprite_sheet("tiles", &dotted, [2, 1])).expect("a sheet");
    assert_eq!(sheet.size, [4, 1]);
    let texture = sheet_first
        .add_texture("tiles", &plain)
        .expect("its texture");
    assert_eq!(texture, sheet.texture);
    assert_eq!(sheet_first.gpu.textures.count(), count);
}

/// A texture whose ID file holds an ID is named by that ID, and found by ID or path.
///
/// A test's context reads the ID file from the root and writes none. A texture without an ID is
/// named by path. A model's images are named by the model's ID and their place. So a world hashes
/// alike once a texture's file is renamed with its ID file, but not without it.
#[cfg(feature = "dev")]
#[test]
fn a_texture_is_named_by_its_id_so_its_file_renamed_with_it_hashes_alike() {
    use gg_api::asset::Meta;

    let scratch = crate::dirs::tests::Scratch::new("named-by-id");
    let root = scratch.0.clone();
    std::fs::create_dir_all(root.join("assets")).expect("a directory");
    let png = image::tests::png(png::ColorType::Rgba, png::BitDepth::Eight, 1, &[9; 4], None);
    let write = |name: &str, bytes: &[u8]| {
        std::fs::write(root.join("assets").join(name), bytes).expect("written");
    };
    let meta = |id: &str| Meta::new(id.parse().expect("an ID")).text();
    let (stone, model) = ("5f3c9a1e07b2d846", "1d2c3b4a59687f0e");
    write("stone.png", &png);
    write("stone.png.meta", meta(stone).as_bytes());
    write("plain.png", &png);
    write("m.glb", &gltf::tests::model());
    write("m.glb.meta", meta(model).as_bytes());
    let mut cx = Context::seeded(0).root(root.clone());
    assert!(!root.join("assets/plain.png.meta").exists(), "none written");
    let dotted = "assets/./stone.png";
    let textured = cx
        .add_texture("stone", root.join(dotted))
        .expect("a texture");
    let plain = cx.add_texture("plain", root.join("assets/plain.png"));
    let plain = plain.expect("a texture");
    cx.add_model("m", root.join("assets/m.glb"))
        .expect("a model");
    cx.scan_assets(false);
    let assets = &cx.project.assets;
    assert_eq!(assets.name(textured), Some(stone));
    assert_eq!(assets.path(textured), Some(dotted));
    assert_eq!(
        [stone, dotted].map(|name| assets.texture(name)),
        [Some(textured); 2]
    );
    assert_eq!(assets.name(plain), Some("assets/plain.png"));
    let named: Vec<_> = assets.named_from((0, 0, 0, 0)).collect();
    let images = &named[1..named.len() - 1];
    assert_eq!(named[0], (stone, dotted));
    assert!(!images.is_empty(), "{named:?}");
    // The model itself, after the textures.
    assert_eq!(named.last(), Some(&(model, "assets/m.glb")));
    for (i, &image) in images.iter().enumerate() {
        let (id, path) = (format!("{model}#{i}"), format!("assets/m.glb#{i}"));
        assert_eq!(image, (&*id, &*path));
    }
    // A file outside the root has none of the ID of the file inside it. The outside file is given
    // by a working-directory path spelled like the inside file's.
    let stone_id = Some(stone.parse().expect("an ID"));
    assert_eq!(cx.asset_id(&root.join("assets/stone.png"), None), stone_id);
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let outside = assets::file_of(&manifest).expect("gg-engine's manifest");
    let spelled = Path::new("assets/stone.png");
    assert_eq!(cx.asset_id(spelled, Some(&outside)), None);

    let hash = |file: &str| {
        let mut cx = Context::seeded(0).root(root.clone());
        let texture = cx.add_texture("stone", root.join(file)).expect("a texture");
        let world = cx.world_mut();
        let sprite = Sprite {
            texture: Some(texture),
            ..Sprite::default()
        };
        world.spawn((Transform::IDENTITY, sprite));
        world.hash()
    };
    let before = hash("assets/stone.png");
    for name in ["stone.png", "stone.png.meta"] {
        let to = name.replacen("stone", "rock", 1);
        let assets = root.join("assets");
        std::fs::rename(assets.join(name), assets.join(to)).expect("renamed");
    }
    assert_eq!(hash("assets/rock.png"), before, "renamed with its ID file");
    std::fs::remove_file(root.join("assets/rock.png.meta")).expect("removed");
    assert_ne!(hash("assets/rock.png"), before, "by its path, without one");
}

/// A texture's file renamed with its ID file while loaded, then added by its new path, gives the
/// loaded texture.
///
/// This holds once the database has the new path. It loads nothing. A sheet cut from the file
/// does the same.
#[cfg(feature = "dev")]
#[test]
fn a_texture_renamed_while_loaded_loads_once_by_its_new_path() {
    use gg_api::asset::Meta;

    let scratch = crate::dirs::tests::Scratch::new("renamed-loaded");
    let root = scratch.0.clone();
    let assets = root.join("assets");
    std::fs::create_dir_all(&assets).expect("a directory");
    let png = image::tests::png(png::ColorType::Rgba, png::BitDepth::Eight, 2, &[9; 8], None);
    std::fs::write(assets.join("stone.png"), png).expect("written");
    let meta = Meta::new("5f3c9a1e07b2d846".parse().expect("an ID"));
    std::fs::write(assets.join("stone.png.meta"), meta.text()).expect("written");
    let mut cx = Context::seeded(0).root(root.clone());
    let stone = cx.add_texture("stone", assets.join("stone.png"));
    let stone = stone.expect("a texture");
    let alias = "assets/./stone.png";
    cx.load_named([Asset::Texture(alias)], false);
    assert_eq!(cx.project.assets.texture(alias), Some(stone));
    for name in ["stone.png", "stone.png.meta"] {
        let to = assets.join(name.replacen("stone", "rock", 1));
        std::fs::rename(assets.join(name), to).expect("renamed");
    }
    cx.scan_assets(false);
    let count = cx.project.assets.counts();
    let rock = cx.add_texture("rock", assets.join("rock.png"));
    assert_eq!(rock.expect("a texture"), stone);
    let sheet = cx.add_sprite_sheet("rock", assets.join("rock.png"), [1, 1]);
    assert_eq!(sheet.expect("a sheet").texture, stone);
    assert_eq!(cx.project.assets.counts(), count, "nothing loaded again");
    assert_eq!(cx.project.assets.texture("assets/rock.png"), Some(stone));
    assert_eq!(cx.project.assets.texture(alias), None);
    std::fs::copy(assets.join("rock.png"), assets.join("stone.png")).unwrap();
    cx.scan_assets(true);
    let other = cx
        .add_texture("replacement", assets.join("stone.png"))
        .unwrap();
    assert_ne!(other, stone);
    assert_eq!(cx.project.assets.texture("assets/stone.png"), Some(other));
    assert_eq!(cx.project.assets.texture("assets/rock.png"), Some(stone));
}

#[cfg(feature = "dev")]
#[test]
fn a_new_prefab_can_reuse_a_moved_prefabs_path() {
    let scratch = crate::dirs::tests::Scratch::new("reuse-prefab");
    let dir = &scratch.0;
    std::fs::create_dir_all(dir).unwrap();
    let make = |name: &str| {
        let text = format!(r#"(entities: {{"0000000000000001": (Name: ("{name}"))}})"#);
        std::fs::write(dir.join("a.prefab"), text).unwrap();
    };
    make("first");
    let mut cx = Context::seeded(0).root(dir.clone());
    cx.scan_assets(true);
    let first = cx.add_prefab("first", dir.join("a.prefab")).unwrap();
    for ext in ["prefab", "prefab.meta"] {
        std::fs::rename(dir.join(format!("a.{ext}")), dir.join(format!("b.{ext}"))).unwrap();
    }
    cx.scan_assets(true);
    make("second");
    cx.scan_assets(true);
    let id = cx
        .project
        .assets
        .catalog()
        .id("a.prefab")
        .unwrap()
        .to_string();
    cx.load_named([Asset::Prefab(&id)], false);
    let assets = &cx.project.assets;
    let second = assets.prefab(&id).unwrap();
    assert_ne!(first, second);
    assert_eq!(assets.prefab("a.prefab"), Some(second));
    assert_eq!(assets.prefab("b.prefab"), Some(first));
    assert_eq!(assets.prefab_name(second), id);
    assert!(assets.prefab_text(second).unwrap().contains("second"));
}

/// Calls `step` on `state` until `done` holds of it, checking first and every 5 ms after.
///
/// # Panics
///
/// - `done` hasn't held within 30 s. The panic's message is `what`.
fn until<T: ?Sized>(
    state: &mut T,
    what: &str,
    mut done: impl FnMut(&mut T) -> bool,
    mut step: impl FnMut(&mut T),
) {
    let until = std::time::Instant::now() + Duration::from_secs(30);
    while !done(state) {
        assert!(std::time::Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(5));
        step(state);
    }
}

/// Starts frames, in a run `recorded` or not, until `done` holds of the context.
///
/// # Panics
///
/// - `done` hasn't held within 30 s. The panic's message is `what`.
#[cfg(feature = "dev")]
fn reloaded_until(
    cx: &mut Context,
    recorded: bool,
    what: &str,
    done: impl FnMut(&mut Context) -> bool,
) {
    until(cx, what, done, |cx| cx.take_reloaded(recorded));
}

/// Writes `bytes` to `path`, dated an hour back, so that a run watching it loads it as it is.
#[cfg(feature = "dev")]
fn written_long_ago(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).expect("written");
    let an_hour_ago = std::time::SystemTime::now() - Duration::from_secs(60 * 60);
    let file = std::fs::File::options().write(true).open(path);
    (file.and_then(|file| file.set_modified(an_hour_ago))).expect("its time");
}

/// A run serving the tool API and writing ID files caches its assets' prints through the watching
/// thread.
///
/// So the next run recognizes an asset renamed while no run watched, by the ID file the rename
/// left. A run that writes no ID files reads no cache and moves nothing.
#[cfg(feature = "dev")]
#[test]
fn a_runs_start_keeps_the_id_of_an_asset_renamed_while_none_watched() {
    let scratch = crate::dirs::tests::Scratch::new("start-renamed");
    let root = scratch.0.join("game");
    std::fs::create_dir_all(&root).expect("a directory");
    std::fs::write(root.join("a.png"), "alpha").expect("an asset");
    let cache = scratch.0.join("cache").join("prints.json");
    let started = |serves, writes| {
        let mut cx = Context::seeded(1);
        cx.project.root = Some(root.clone());
        cx.dev.asset_cache = Some(cache.clone());
        cx.start_assets(serves, writes);
        cx
    };
    let cx = started(true, true);
    let a = cx.catalog().id("a.png").expect("an ID written");
    cx.ask_assets().expect("a thread watches");
    // The thread keeps the prints after it answers a look. A run's end waits for it up to
    // `asset_watch::STOP`. Wait until the cache holds a.png's print.
    let kept = |_: &mut ()| {
        std::fs::read_to_string(&cache).is_ok_and(|kept| kept.contains(&a.to_string()))
    };
    until(&mut (), "the thread kept the prints", kept, |_| {});
    drop(cx);
    std::fs::rename(root.join("a.png"), root.join("b.png")).expect("renamed");
    let reads = started(false, false);
    assert_eq!(reads.catalog().id("b.png"), None, "a run that writes none");
    assert!(root.join("a.png.meta").exists());
    let writes = started(false, true);
    assert_eq!(writes.catalog().id("b.png"), Some(a));
    assert!(!writes.watches_assets(), "a run that serves no API");
    assert!(!root.join("a.png.meta").exists(), "moved beside b.png");
}

/// In a run that reloads assets, an edited texture file gives the new image as a frame starts.
///
/// - The image goes under the texture's handle, at another size.
/// - A texture renamed with its ID file is followed where the database finds it, edits there
///   included.
/// - A stand-in takes its file's image once the file comes. It is then followed by the ID the
///   database gives.
/// - A texture renamed as a normal map keeps its colors and warns. A stand-in for an ID, made as
///   colors, takes each edit of its file as colors whatever the file's name says.
/// - A sheet's texture keeps its size and warns, because its cells would move.
/// - A stand-in for a file outside the asset root takes no image.
#[cfg(feature = "dev")]
#[test]
fn a_texture_edited_renamed_or_come_reloads_under_its_handle() {
    use gg_api::asset::Meta;

    let scratch = crate::dirs::tests::Scratch::new("reloaded");
    let root = scratch.0.join("game");
    let assets = root.join("assets");
    std::fs::create_dir_all(&assets).expect("a directory");
    let png = |width: u32| {
        let pixels = vec![9; width as usize * 4];
        image::tests::png(
            png::ColorType::Rgba,
            png::BitDepth::Eight,
            width,
            &pixels,
            None,
        )
    };
    written_long_ago(&assets.join("stone.png"), &png(1));
    let meta = Meta::new("5f3c9a1e07b2d846".parse().expect("an ID"));
    written_long_ago(&assets.join("stone.png.meta"), meta.text().as_bytes());
    written_long_ago(&assets.join("sheet.png"), &png(2));
    let logged = crate::testing::logged();
    let mut cx = Context::seeded(0).root(root.clone());
    cx.dev.hot_reload = Some(HotReload::start().expect("the thread"));
    let stone = cx.add_texture("stone", assets.join("stone.png"));
    let stone = stone.expect("a texture");
    let sheet = cx.add_sprite_sheet("sheet", assets.join("sheet.png"), [1, 1]);
    let sheet = sheet.expect("a sheet").texture;
    cx.load_named([Asset::Texture("assets/later.png")], true);
    let later = (cx.project.assets.texture("assets/later.png")).expect("a stand-in");

    let size = |cx: &Context, texture: Texture| {
        let loaded = cx.project.loaded.textures.values();
        loaded
            .copied()
            .find(|&(loaded, _)| loaded == texture)
            .map(|(_, size)| size)
    };
    std::fs::write(assets.join("stone.png"), png(3)).expect("an edit");
    reloaded_until(&mut cx, false, "the edit reloads", |cx| {
        size(cx, stone) == Some([3, 1])
    });

    // Renamed with its ID file and edited at once, before the database has it at the new path.
    for name in ["stone.png", "stone.png.meta"] {
        let to = assets.join(name.replacen("stone", "rock", 1));
        std::fs::rename(assets.join(name), to).expect("renamed");
    }
    std::fs::write(assets.join("rock.png"), png(4)).expect("an edit");
    cx.scan_assets(false);
    reloaded_until(&mut cx, false, "the edit where it is reloads", |cx| {
        size(cx, stone) == Some([4, 1])
    });
    assert_eq!(
        cx.loaded_asset("assets/rock.png").1,
        Some(gg_api::asset::sha256(&png(4)).as_str())
    );

    std::fs::write(assets.join("later.png"), png(5)).expect("its file comes");
    reloaded_until(&mut cx, false, "the stand-in gives way", |cx| {
        size(cx, later) == Some([5, 1])
    });
    let added = cx.add_texture("later", assets.join("later.png"));
    assert_eq!(added.expect("a texture"), later, "loaded once");
    // Given an ID file, which the database reads. Then renamed with the ID file and edited at
    // once.
    let meta = Meta::new("7a1b2c3d4f5a6b7c".parse().expect("an ID"));
    std::fs::write(assets.join("later.png.meta"), meta.text()).expect("written");
    cx.scan_assets(false);
    for name in ["later.png", "later.png.meta"] {
        let to = assets.join(name.replacen("later", "other", 1));
        std::fs::rename(assets.join(name), to).expect("renamed");
    }
    std::fs::write(assets.join("other.png"), png(6)).expect("an edit");
    cx.scan_assets(false);
    let moved = "the edit where the stand-in's file is now reloads";
    reloaded_until(&mut cx, false, moved, |cx| size(cx, later) == Some([6, 1]));

    let warned = |code: &'static str| {
        let logged = &logged;
        move |_: &mut Context| logged.codes.try_iter().any(|logged| logged == code)
    };
    for name in ["rock.png", "rock.png.meta"] {
        let to = assets.join(name.replacen("rock", "rock.normal", 1));
        std::fs::rename(assets.join(name), to).expect("renamed");
    }
    std::fs::write(assets.join("rock.normal.png"), png(5)).expect("an edit");
    cx.scan_assets(false);
    let changed = warned("asset.texture_changed");
    reloaded_until(&mut cx, false, "it's a normal map now", changed);
    assert_eq!(size(&cx, stone), Some([4, 1]));

    let id = "8b2c3d4e5f607182";
    cx.load_named([Asset::Texture(id)], true);
    let map = cx.project.assets.texture(id).expect("a stand-in");
    let meta = Meta::new(id.parse().expect("an ID"));
    std::fs::write(assets.join("map.normal.png.meta"), meta.text()).expect("written");
    for width in [2, 3] {
        std::fs::write(assets.join("map.normal.png"), png(width)).expect("written");
        cx.scan_assets(false);
        reloaded_until(&mut cx, false, "the stand-in takes it", |cx| {
            size(cx, map) == Some([width, 1])
        });
    }

    std::fs::write(assets.join("sheet.png"), png(7)).expect("an edit");
    let resized = warned("asset.sheet_resized");
    reloaded_until(&mut cx, false, "a sheet's texture keeps its size", resized);
    assert_eq!(size(&cx, sheet), Some([2, 1]));
    assert_eq!(
        cx.loaded_asset("assets/sheet.png").1,
        Some(gg_api::asset::sha256(&png(2)).as_str()),
        "a refused reload leaves the previous bytes in use"
    );

    // Outside the root, through `..`. A file already there is refused and not watched. A file
    // that comes after is refused as it comes.
    std::fs::write(scratch.0.join("there.png"), png(8)).expect("written");
    cx.load_named(["../there.png", "../after.png"].map(Asset::Texture), true);
    let there = (cx.project.assets.texture("../there.png")).expect("a stand-in");
    let after = (cx.project.assets.texture("../after.png")).expect("a stand-in");
    std::fs::write(scratch.0.join("there.png"), png(9)).expect("an edit");
    std::fs::write(scratch.0.join("after.png"), png(10)).expect("it comes");
    let outside = warned("asset.outside_root");
    reloaded_until(
        &mut cx,
        false,
        "a file outside the root is refused",
        outside,
    );
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(10));
        cx.take_reloaded(false);
    }
    assert_eq!((size(&cx, there), size(&cx, after)), (None, None));
}

/// An ID no asset has names the file the project's fetch list gives it, and `cargo gg fetch`.
///
/// The fetch list is read beside the manifest. An ID the list lacks names no file, and neither
/// does any ID in a context that isn't a project's game.
#[cfg(feature = "dev")]
#[test]
fn an_unknown_id_the_fetch_list_gives_names_what_fetches_it() {
    let scratch = crate::dirs::tests::Scratch::new("unknown-fetched");
    let dir = scratch.0.join("game");
    std::fs::create_dir_all(dir.join("content")).expect("a directory");
    let project = gg_api::Project {
        game: "tested".to_owned(),
        identifier: None,
        assets: "content".to_owned(),
        scenes: vec!["content/scenes".to_owned()],
        start: "content/scenes/main.ron".to_owned(),
        theme: None,
        fallback_fonts: Vec::new(),
        relay: None,
        icon: None,
        textures: Vec::new(),
    };
    std::fs::write(dir.join(gg_api::Project::FILE), project.text()).expect("written");
    let (id, hash) = (
        "44ae3d1eca56e109",
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
    );
    let list = format!(
        "[\n    (\n        from: \"https://example.com/sponza\",\n        into: \
             \"content/models/sponza\",\n        files: {{\n            \"Sponza.gltf\": \
             \"{hash}\",\n        }},\n        ids: {{\n            \"Sponza.gltf\": \
             \"{id}\",\n        }},\n    ),\n]\n"
    );
    std::fs::write(dir.join(gg_api::Fetch::FILE), list).expect("written");

    let cx = Context::seeded(0).project(&dir).expect("the project reads");
    let error = cx.asset_path(id, "model", false).expect_err("not fetched");
    let message = format!("{error:#}");
    assert_eq!(error.code(), "asset.unknown_id", "{message}");
    assert!(
        message.contains("`content/models/sponza/Sponza.gltf`")
            && message.contains("`cargo gg fetch`"),
        "{message}"
    );
    let other = cx.asset_path("0a1b2c3d4e5f6071", "model", false);
    let message = format!("{:#}", other.expect_err("no such ID"));
    assert!(!message.contains("fetch"), "{message}");

    let rooted = Context::seeded(0).root(dir.join("content"));
    let message = format!(
        "{:#}",
        rooted.asset_path(id, "model", false).expect_err("none")
    );
    assert!(!message.contains("fetch"), "{message}");
}

/// A scene file loads the textures it names that no layer added, once each.
///
/// The scene names them by ID or root-relative path, and they're named as a layer's add would
/// name them. A model's image loads with its model. A texture that can't load is refused where
/// named, saying why, and spawns nothing. It can't load if it is:
///
/// - not an image;
/// - missing;
/// - outside the root (absolute or `..`);
/// - an ID no asset has;
/// - an image the model lacks.
///
/// A run following another loads the scene and stands in for those. Asked by the tool API (a
/// lockstep joiner), it loads only what it was given.
#[cfg(feature = "dev")]
#[test]
fn a_scene_loads_the_textures_it_names_and_refuses_those_it_cant() {
    use gg_api::asset::Meta;

    let logged = crate::testing::logged();
    let scratch = crate::dirs::tests::Scratch::new("loaded-where-named");
    let root = scratch.0.join("game");
    for dir in ["assets", "scenes"] {
        std::fs::create_dir_all(root.join(dir)).expect("a directory");
    }
    let png = image::tests::png(png::ColorType::Rgba, png::BitDepth::Eight, 1, &[9; 4], None);
    let meta = |id: &str| Meta::new(id.parse().expect("an ID"));
    let (stone, model) = ("5f3c9a1e07b2d846", "1d2c3b4a59687f0e");
    let write = |name: &str, bytes: &[u8]| std::fs::write(root.join(name), bytes);
    write("assets/stone.png", &png).expect("written");
    write("assets/stone.png.meta", meta(stone).text().as_bytes()).expect("written");
    write("assets/plain.png", &png).expect("written");
    write("assets/bad.png", b"not a PNG").expect("written");
    write("assets/m.glb", &gltf::tests::model()).expect("written");
    write("assets/m.glb.meta", meta(model).text().as_bytes()).expect("written");
    std::fs::write(scratch.0.join("outside.png"), &png).expect("written");
    // A scene with a sprite of each texture named, with IDs from `first` on.
    let scene = |first: usize, names: &[&str]| -> PathBuf {
        let mut text = "(\n    entities: {\n".to_owned();
        for (i, name) in names.iter().enumerate() {
            text += &format!(
                "        \"{:016x}\": (\n            Sprite: (\n                texture: \
                     Some(\"{name}\"),\n            ),\n        ),\n",
                first + i
            );
        }
        text += "    },\n)\n";
        let path = root.join("scenes/s.ron");
        std::fs::write(&path, text).expect("written");
        path
    };
    let shown = |cx: &Context| -> Vec<String> {
        let sprites = cx.world().query::<&Sprite>();
        let names = sprites.filter_map(|sprite| cx.project.assets.name(sprite.texture?));
        names.map(str::to_owned).collect()
    };

    let mut cx = Context::seeded(0).root(root.clone());
    let count = cx.gpu.textures.count();
    let image = format!("{model}#0");
    let path = scene(
        0x1000,
        &[stone, "assets/plain.png", "assets/./stone.png", &image],
    );
    cx.load_scene_file(&path).expect("loaded");
    assert_eq!(
        cx.gpu.textures.count(),
        count + 5,
        "each once, the model's two images and its normal map's spread among them"
    );
    assert!(
        cx.project.assets.model(model).is_some(),
        "the model, with its image"
    );
    let mut names = shown(&cx);
    names.sort_unstable();
    assert_eq!(names, [&image, stone, stone, "assets/plain.png"]);

    let absolute = root
        .join("assets/plain.png")
        .to_string_lossy()
        .replace('\\', "/");
    let image = format!("{model}#9");
    let refused = [
        ("assets/bad.png", "asset.bad_texture"),
        ("assets/none.png", "asset.bad_texture"),
        ("../outside.png", "asset.outside_root"),
        (absolute.as_str(), "asset.outside_root"),
        ("0a1b2c3d4e5f6071", "asset.unknown_id"),
        (image.as_str(), "asset.model_image"),
    ];
    let entities = cx.world().entities(None).map_or(0, |e| e.len());
    let count = cx.gpu.textures.count();
    for &(name, why) in &refused {
        let error = cx
            .load_scene_file(scene(0x2000, &["assets/plain.png", name]))
            .expect_err(name);
        let message = format!("{error:#}");
        assert_eq!(error.code(), "asset.no_texture", "{message}");
        assert!(
            message.contains(why) && message.contains(".ron:"),
            "{message}"
        );
    }
    assert_eq!(cx.world().entities(None).map_or(0, |e| e.len()), entities);
    assert_eq!(cx.gpu.textures.count(), count, "nothing loaded");

    let mut following = Context::seeded(0).root(root.clone());
    following.name_as([]);
    following.session.follows = true;
    let _ = logged.codes.try_iter().count();
    let names: Vec<&str> = refused.iter().map(|&(name, _)| name).collect();
    following
        .load_scene_file(scene(0x1000, &names))
        .expect("stood in");
    let mut shown = shown(&following);
    shown.sort_unstable();
    let mut expected = names.clone();
    expected.sort_unstable();
    assert_eq!(shown, expected);
    let codes = logged
        .codes
        .try_iter()
        .filter(|code| code == "asset.stand_in");
    assert_eq!(codes.count(), refused.len());

    // Asked by the tool API, it loads only what it was given.
    let given = [(Arc::from(stone), Arc::from("assets/stone.png"))];
    let mut joiner = Context::seeded(0).root(root);
    joiner.name_as(given);
    joiner.session.follows = true;
    joiner.load_named([stone, "assets/plain.png"].map(Asset::Texture), false);
    assert!(joiner.project.assets.texture(stone).is_some());
    let plain = joiner
        .project
        .assets
        .not_found("texture", "assets/plain.png");
    assert!(plain.contains("asset.not_given"), "{plain}");
}

/// A scene naming a model by ID loads the model, and its root spawns the model's nodes.
///
/// When the model is edited, its nodes and materials reload into the root's nodes. A recorded run
/// keeps the old model instead, with a warning. Renamed with its ID file, the model takes edits
/// where it is, another model at its old path takes none of them, and a later run loads it by ID
/// from there.
#[cfg(feature = "dev")]
#[test]
fn a_scene_names_a_model_by_its_id_whose_nodes_reload_as_it_changes() {
    use gg_api::asset::Meta;

    let logged = crate::testing::logged();
    let scratch = crate::dirs::tests::Scratch::new("model-by-id");
    let root = scratch.0.join("game");
    for dir in ["assets", "scenes"] {
        std::fs::create_dir_all(root.join(dir)).expect("a directory");
    }
    let id = "3c4d5e6f708192a3";
    let gltf = |translation: [f32; 3], red: f32| {
        gltf::tests::triangle_gltf(|gltf| {
            gltf["nodes"][0]["translation"] = serde_json::json!(translation);
            let color = serde_json::json!([red, 1.0, 1.0, 1.0]);
            gltf["materials"][0]["pbrMetallicRoughness"]["baseColorFactor"] = color;
        })
    };
    let assets = root.join("assets");
    written_long_ago(&assets.join("tri.gltf"), gltf([0.0; 3], 1.0).as_bytes());
    let meta = Meta::new(id.parse().expect("an ID"));
    written_long_ago(&assets.join("tri.gltf.meta"), meta.text().as_bytes());
    let scene = root.join("scenes/s.ron");
    let text = format!(
        "(\n    entities: {{\n        \"0000000000000100\": (\n            ModelRoot: \
             (\"{id}\"),\n            Transform: (),\n        ),\n    }},\n)\n"
    );
    std::fs::write(&scene, text).expect("written");

    let mut cx = Context::seeded(0).root(root.clone());
    cx.dev.hot_reload = Some(HotReload::start().expect("the thread"));
    cx.load_scene_file(&scene).expect("loaded");
    let model = cx.project.assets.model(id).expect("loaded by its ID");
    assert_eq!(cx.project.assets.model_path(model), "assets/tri.gltf");
    // Its image, named through another path to its file.
    let image = "assets/./tri.gltf#0";
    cx.load_named([Asset::Texture(image)], false);
    let found = cx.project.assets.texture(image);
    assert!(found.is_some() && found == cx.project.assets.texture(&format!("{id}#0")));
    let placed = cx
        .world()
        .entity("0000000000000100".parse().expect("an ID"));
    let placed = placed.expect("its root");
    let node = |cx: &Context| -> Entity {
        let mut children = cx.world().children(placed).expect("alive");
        children.next().expect("its node")
    };
    let at = |cx: &Context| {
        cx.world()
            .get::<Transform>(node(cx))
            .expect("a node")
            .translation
    };
    let draw = |cx: &Context| *cx.world().get::<MeshDraw>(node(cx)).expect("a draw");
    assert_eq!(cx.world().get::<ModelNode>(node(&cx)), Some(&ModelNode(0)));
    assert_eq!(at(&cx), DVec3::ZERO);
    let drew = draw(&cx);

    let path = root.join("assets/tri.gltf");
    std::fs::write(&path, gltf([0.0, 5.0, 0.0], 0.5)).expect("an edit");
    let moved = |cx: &Context| at(cx) == DVec3::new(0.0, 5.0, 0.0);
    reloaded_until(&mut cx, false, "the node moves", |cx| moved(cx));
    // Its material's color changed in the materials table, where the draw reads it.
    assert_eq!(draw(&cx), drew, "the same draw, of the same material");

    let _ = logged.codes.try_iter().count();
    std::fs::write(&path, gltf([0.0, 7.0, 0.0], 0.5)).expect("an edit");
    let warned = |_: &mut Context| {
        logged
            .codes
            .try_iter()
            .any(|code| code == "asset.model_changed")
    };
    reloaded_until(&mut cx, true, "a recorded run warns", warned);
    assert!(moved(&cx), "and keeps its nodes");

    for name in ["tri.gltf", "tri.gltf.meta"] {
        let to = root.join("assets").join(name.replacen("tri", "moved", 1));
        std::fs::rename(root.join("assets").join(name), to).expect("renamed");
    }
    cx.scan_assets(false);
    written_long_ago(&path, gltf([1.0; 3], 1.0).as_bytes());
    let other = cx.add_model("other", &path).expect("a new model there");
    let was = cx.project.assets.nodes(other).expect("loaded").clone();
    let renamed = root.join("assets/moved.gltf");
    std::fs::write(renamed, gltf([0.0, 9.0, 0.0], 0.5)).expect("an edit");
    reloaded_until(&mut cx, false, "the node moves again", |cx| {
        at(cx) == DVec3::new(0.0, 9.0, 0.0)
    });
    assert_eq!(cx.project.assets.nodes(other), Some(&was));

    drop(cx);
    let mut cx = Context::seeded(0).root(root.clone());
    cx.load_scene_file(&scene).expect("loaded");
    let model = cx.project.assets.model(id).expect("loaded by its ID");
    assert_eq!(cx.project.assets.model_path(model), "assets/moved.gltf");
    assert!(cx.world().children(placed).expect("alive").next().is_some());
}

/// A scene naming a prefab by ID loads the prefab and the textures its text names.
///
/// The prefab's instance spawns the prefab's entities. When the prefab is edited, it reloads. The
/// instance takes what changed, except its own changes, by the time the thread's look since the
/// save is taken. A recorded run keeps the old prefab instead, with a warning. A run following
/// another stands in for a prefab it can't load: its instances are only their roots.
#[cfg(feature = "dev")]
#[test]
fn a_scene_names_a_prefab_by_its_id_whose_instances_reload_as_it_changes() {
    use gg_api::asset::Meta;

    let logged = crate::testing::logged();
    let scratch = crate::dirs::tests::Scratch::new("prefab-by-id");
    let root = scratch.0.join("game");
    for dir in ["assets", "scenes"] {
        std::fs::create_dir_all(root.join(dir)).expect("a directory");
    }
    let id = "4d5e6f708192a3b4";
    let text_of = |scale: f32, name: &str| {
        format!(
            "(\n    entities: {{\n        \"0000000000000001\": (\n            Name: \
                 (\"{name}\"),\n            Sprite: (\n                color: (1.0, 1.0, 1.0, \
                 1.0),\n                texture: Some(\"assets/stone.png\"),\n            \
                 ),\n        ),\n        \"0000000000000002\": (\n            Parent: \
                 (\"0000000000000001\"),\n            Transform: (\n                scale: \
                 ({scale}, {scale}, 1.0),\n            ),\n        ),\n    }},\n)\n"
        )
    };
    let assets = root.join("assets");
    written_long_ago(&assets.join("lamp.prefab"), text_of(2.0, "lamp").as_bytes());
    let meta = Meta::new(id.parse().expect("an ID"));
    written_long_ago(&assets.join("lamp.prefab.meta"), meta.text().as_bytes());
    let (color, depth) = (png::ColorType::Rgba, png::BitDepth::Eight);
    let png = crate::image::tests::png(color, depth, 1, &[255; 4], None);
    written_long_ago(&assets.join("stone.png"), &png);
    let scene = root.join("scenes/s.ron");
    let text = format!(
        "(\n    entities: {{\n        \"0000000000000100\": (\n            Name: \
             (\"mine\"),\n            PrefabRoot: (\"{id}\"),\n        ),\n    }},\n)\n"
    );
    std::fs::write(&scene, &text).expect("written");

    let mut cx = Context::seeded(0).root(root.clone());
    cx.dev.hot_reload = Some(HotReload::start().expect("the thread"));
    cx.load_scene_file(&scene).expect("loaded");
    let prefab = cx.project.assets.prefab(id).expect("loaded by its ID");
    assert_eq!(cx.project.assets.prefab_path(prefab), "assets/lamp.prefab");
    assert!(
        cx.project.assets.texture("assets/stone.png").is_some(),
        "what it names"
    );
    let placed = cx
        .world()
        .entity("0000000000000100".parse().expect("an ID"));
    let placed = placed.expect("its root");
    let child = |cx: &Context| -> Entity {
        let mut children = cx.world().children(placed).expect("alive");
        children.next().expect("its child")
    };
    let scale = |cx: &Context| {
        let transform = cx.world().get::<Transform>(child(cx));
        transform.expect("the prefab's").scale
    };
    assert_eq!(scale(&cx), Vec3::new(2.0, 2.0, 1.0));
    let name = |cx: &Context| cx.world().get::<Name>(placed).cloned();
    assert_eq!(name(&cx), Some(Name("mine".to_owned())), "its own");

    let path = root.join("assets/lamp.prefab");
    std::fs::write(&path, text_of(3.0, "post")).expect("an edit");
    let saved = std::time::SystemTime::now();
    // The edit is in place once the thread's look since the save is taken: `files_looked`.
    let looked = |cx: &mut Context| cx.assets_looked().is_some_and(|at| at >= saved);
    reloaded_until(&mut cx, false, "it looks since the save", looked);
    let grown = |cx: &Context| scale(cx) == Vec3::new(3.0, 3.0, 1.0);
    assert!(grown(&cx), "the instance takes it");
    assert_eq!(
        name(&cx),
        Some(Name("mine".to_owned())),
        "and keeps its own"
    );

    let _ = logged.codes.try_iter().count();
    std::fs::write(&path, text_of(4.0, "post")).expect("an edit");
    let warned = |_: &mut Context| {
        logged
            .codes
            .try_iter()
            .any(|code| code == "asset.prefab_changed")
    };
    reloaded_until(&mut cx, true, "a recorded run warns", warned);
    assert!(grown(&cx), "and keeps its instances");

    let mut follower = Context::seeded(0);
    follower.session.follows = true;
    follower.load_named([Asset::Prefab("assets/none.prefab")], true);
    let stand_in = follower
        .project
        .assets
        .prefab("assets/none.prefab")
        .expect("a stand-in");
    assert_eq!(follower.project.assets.prefab_text(stand_in), None);
    let world = follower.world_mut();
    let root = stand_in.spawn(world, Transform::IDENTITY).expect("spawned");
    assert_eq!(
        world.children(root).expect("alive").count(),
        0,
        "its root alone"
    );
}

/// A UI added by its file's asset ID is named by that ID and loads the texture it names.
///
/// - The UI's image fits the texture's size.
/// - A second add shares the file, yet is a UI of its own.
/// - Edited, the file reads again and each UI takes its nodes. What code set stays, and the focus
///   stays by name.
/// - An edit that doesn't read warns with its code and leaves the UIs as they were.
/// - Renamed with its ID file, the file is found by ID at the new path, which each UI lists. A
///   third add by that path shares it, and it reads again as it's edited there.
/// - A new file at the old path is its own.
#[cfg(feature = "dev")]
#[test]
fn a_ui_added_by_its_id_reloads_as_its_file_changes() {
    use gg_api::asset::Meta;

    use crate::{GameUi, Key, UiEvent};

    let logged = crate::testing::logged();
    let scratch = crate::dirs::tests::Scratch::new("ui-by-id");
    let root = scratch.0.join("game");
    std::fs::create_dir_all(root.join("ui")).expect("a directory");
    // A menu focused on `play` as added: a logo, a button of each name, a score.
    let menu = |buttons: &[&str]| {
        let buttons: String = (buttons.iter())
            .map(|name| format!("    button {name}\n"))
            .collect();
        format!(
            "data {{ score: 0 }}\nfocus: play\ncolumn {{\n    image logo {{ source: \
             \"ui/logo.png\" }}\n{buttons}    text score \"{{score}}\"\n}}\n"
        )
    };
    let logo = "ui/logo.png";
    let path = root.join("ui/menu.ui");
    written_long_ago(&path, menu(&["options", "play"]).as_bytes());
    let id = "6b7c8d9e0fa1b2c3";
    let meta = Meta::new(id.parse().expect("an ID"));
    written_long_ago(&root.join("ui/menu.ui.meta"), meta.text().as_bytes());
    let (color, depth) = (png::ColorType::Rgba, png::BitDepth::Eight);
    let png = crate::image::tests::png(color, depth, 2, &[255; 8], None);
    written_long_ago(&root.join(logo), &png);

    let mut cx = Context::seeded(0).root(root.clone());
    cx.dev.hot_reload = Some(HotReload::start().expect("the thread"));
    let ui = cx.add_ui("menu", id).expect("added by its ID");
    ui.draw(&mut cx);
    assert!(cx.project.assets.texture(logo).is_some(), "what it names");
    let listed = cx.ui_list();
    let (asset, at) = (&*listed.uis[0].asset, &*listed.uis[0].path);
    assert_eq!((asset, at), (id, "ui/menu.ui"));
    let size = ui.rect(&mut cx, "logo").expect("it shows").size;
    assert_eq!(size.to_array(), [2.0, 1.0], "its texture's size");
    ui.set(&mut cx, "score", 120);
    assert_eq!(ui.focused(&mut cx).as_deref(), Some("play"), "the file's");
    let up = ui.event(&mut cx, &Event::key(Key::ArrowUp, true, false));
    assert_eq!(up, Some(UiEvent::Focused("options".into())));
    let again = cx.add_ui("again", &path).expect("added");
    assert_eq!(cx.ui.uis.files(), 1, "the file read once");
    again.draw(&mut cx);
    assert_eq!(again.focused(&mut cx).as_deref(), Some("play"), "its own");

    // Whether `ui` has a node named `name`, once it's drawn.
    let has = |cx: &mut Context, ui: GameUi, name: &str| {
        ui.draw(cx);
        ui.rect(cx, name).is_some()
    };
    let score = |cx: &mut Context, ui: GameUi| {
        ui.draw(cx);
        cx.ui.uis.paint_text().to_owned()
    };
    let _ = logged.codes.try_iter().count();
    std::fs::write(&path, menu(&["play", "options", "settings"])).expect("an edit");
    let took = |cx: &mut Context| has(cx, ui, "settings");
    reloaded_until(&mut cx, false, "the UI takes its nodes", took);
    let reloaded = |code: String| code == gg_api::events::UI_RELOADED;
    assert_eq!(
        logged
            .codes
            .try_iter()
            .filter(|c| reloaded(c.clone()))
            .count(),
        1
    );
    assert!(
        has(&mut cx, again, "settings"),
        "the second UI takes them too"
    );
    // Focus stays on `options`, though the file focuses `play` and `options` has moved.
    assert_eq!(
        ui.focused(&mut cx).as_deref(),
        Some("options"),
        "by its name"
    );
    assert_eq!(again.focused(&mut cx).as_deref(), Some("play"));
    assert_eq!(score(&mut cx, ui), "120", "what code set");
    assert_eq!(score(&mut cx, again), "0");

    std::fs::write(&path, menu(&["play", "quit {"])).expect("an edit");
    let warned = |_: &mut Context| {
        let mut codes = logged.codes.try_iter();
        codes.any(|code| code == "ui.syntax")
    };
    reloaded_until(&mut cx, false, "an edit that doesn't read warns", warned);
    assert!(
        has(&mut cx, ui, "settings") && !has(&mut cx, ui, "quit"),
        "as it was"
    );

    // Renamed with its ID file, like `git mv` renames both.
    let renamed = root.join("ui/main.ui");
    std::fs::rename(&path, &renamed).expect("renamed");
    std::fs::rename(Meta::path(&path), Meta::path(&renamed)).expect("renamed");
    cx.scan_assets(false);
    let listed = cx.ui_list();
    let paths: Vec<&str> = listed.uis.iter().map(|ui| &*ui.path).collect();
    assert_eq!(paths, ["ui/main.ui"; 2]);
    let third = cx.add_ui("third", &renamed).expect("added by its new path");
    cx.add_ui("fourth", id).expect("added by its ID");
    assert_eq!(cx.ui.uis.files(), 1, "the file read once still");
    std::fs::write(&renamed, menu(&["play", "quit"])).expect("an edit");
    let quit = |cx: &mut Context| has(cx, third, "quit") && has(cx, ui, "quit");
    let what = "the file renamed reads again as it's edited";
    reloaded_until(&mut cx, false, what, quit);
    // A new file at the old path, without an ID file, is a file of its own, there and as it's
    // edited.
    std::fs::write(&path, menu(&["play", "new"])).expect("a new file");
    let fifth = cx.add_ui("fifth", &path).expect("added");
    assert_eq!(cx.ui.uis.files(), 2, "a file of its own");
    assert!(has(&mut cx, fifth, "new") && !has(&mut cx, ui, "new"));
    std::fs::write(&path, menu(&["play", "newer"])).expect("an edit");
    let newer = |cx: &mut Context| has(cx, fifth, "newer");
    reloaded_until(&mut cx, false, "the new file reads again", newer);
    assert!(!has(&mut cx, ui, "newer"));
}

/// A saved file that another uses, a saved theme, and a game's file that comes to replace one of
/// the engine's each reach the UIs as they run, with their focus kept.
///
/// What's refused warns with its place, and a save of the file it's about mends it: one that isn't
/// there yet, or a theme that lacks a token.
#[cfg(feature = "dev")]
#[test]
fn a_saved_used_file_and_a_saved_theme_reach_the_uis() {
    use crate::{Event, Key};

    let logged = crate::testing::logged();
    let scratch = crate::dirs::tests::Scratch::new("ui-used-theme");
    let root = scratch.0.clone();
    std::fs::create_dir_all(root.join("ui")).expect("a directory");
    let write = |path: &str, text: &str| {
        std::fs::create_dir_all(root.join(path).parent().expect("a folder")).expect("made");
        std::fs::write(root.join(path), text).expect("written");
    };
    let row = |label: &str| format!("component Row() {{ text \"{label}\" }}");
    for (path, text) in [
        ("ui/common.ui", row("OLD")),
        ("ui/night.theme", "type.body: 20".to_owned()),
        (
            "ui/menu.ui",
            "use \"ui/common.ui\"\ncolumn { Row; button a \"A\"; button b \"B\" }".to_owned(),
        ),
    ] {
        write(path, &text);
    }
    let mut cx = Context::seeded(0).root(root.clone());
    cx.project.theme = Some("ui/night.theme".to_owned());
    cx.dev.hot_reload = Some(HotReload::start().expect("the thread"));
    let menu = cx.add_ui("menu", "ui/menu.ui").expect("added");
    let built_in = "text \"OURS\"";
    let screen = (cx.add_ui_embedded("screen", "ui/front_end/test_only.ui", built_in))
        .expect("added, though no such file is there");
    menu.draw(&mut cx);
    for _ in 0..2 {
        menu.event(&mut cx, &Event::key(Key::ArrowDown, true, false));
    }
    assert_eq!(menu.focused(&mut cx).as_deref(), Some("b"));
    let says = |cx: &mut Context, ui: crate::GameUi, text: &str| {
        ui.draw(cx);
        cx.ui.uis.paint_text().contains(text)
    };
    let high = |cx: &mut Context| {
        // A button's text eases to its new size.
        cx.ui.uis.start_frame(Duration::from_millis(100));
        menu.draw(cx);
        menu.rect(cx, "a").expect("it shows").size.y
    };

    write("ui/common.ui", &row("NEW"));
    let what = "the used file reaches the UI";
    reloaded_until(&mut cx, false, what, |cx| says(cx, menu, "NEW"));
    let before = high(&mut cx);
    write("ui/night.theme", "type.body: 60");
    let what = "the theme reaches the UI";
    reloaded_until(&mut cx, false, what, |cx| high(cx) > before);
    write("ui/front_end/test_only.ui", "text \"THEIRS\"");
    let what = "the game's file replaces the one built in";
    reloaded_until(&mut cx, false, what, |cx| says(cx, screen, "THEIRS"));
    assert_eq!(menu.focused(&mut cx).as_deref(), Some("b"), "kept");

    // A token that the theme doesn't have, then does.
    let warned = |code: &'static str| {
        let codes = &logged.codes;
        move |_: &mut Context| codes.try_iter().any(|logged| logged == code)
    };
    let hot = "component Row() { text \"HOT\" { text.color: $color.hot } }";
    write("ui/common.ui", hot);
    reloaded_until(&mut cx, false, "no such token", warned("ui.no_token"));
    assert!(says(&mut cx, menu, "NEW"), "as it was");
    write("ui/night.theme", "type.body: 60\ncolor.hot: #ff0000");
    let what = "the theme mends the file";
    reloaded_until(&mut cx, false, what, |cx| says(cx, menu, "HOT"));
    // A file that isn't there, then is.
    let more = "use \"ui/more.ui\"\nuse \"ui/common.ui\"\ncolumn { Row; More; button b \"B\" }";
    write("ui/menu.ui", more);
    reloaded_until(&mut cx, false, "no such file", warned("ui.no_file"));
    assert!(says(&mut cx, menu, "HOT"), "as it was");
    write("ui/more.ui", "component More() { text \"MORE\" }");
    let what = "the file that came mends what uses it";
    reloaded_until(&mut cx, false, what, |cx| says(cx, menu, "MORE"));
    assert_eq!(menu.focused(&mut cx).as_deref(), Some("b"), "kept");
}

/// A UI lays out again when a font it writes in reloads.
///
/// It also lays out again when a texture an image shows reloads at another size, because the image
/// fits the texture.
#[cfg(feature = "dev")]
#[test]
fn a_ui_lays_out_again_as_its_font_or_texture_reloads() {
    let scratch = crate::dirs::tests::Scratch::new("ui-font-texture");
    let root = scratch.0.join("game");
    std::fs::create_dir_all(root.join("ui")).expect("a directory");
    let fonts = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts/Inter");
    let font_path = root.join("ui/a.ttf");
    std::fs::copy(fonts.join("Inter-Regular.ttf"), &font_path).expect("a font");
    let (color, depth) = (png::ColorType::Rgba, png::BitDepth::Eight);
    let image_of =
        |width| crate::image::tests::png(color, depth, width, &vec![255; 4 * width as usize], None);
    let logo = root.join("ui/logo.png");
    std::fs::write(&logo, image_of(2)).expect("a texture");
    let menu = "column { image logo { source: \"ui/logo.png\" }
        text label \"A WIDE LABEL\" { text.font: \"ui/a.ttf\" } }";
    std::fs::write(root.join("ui/menu.ui"), menu).expect("a UI");
    let mut cx = Context::seeded(0).root(root.clone());
    let ui = cx.add_ui("menu", "ui/menu.ui").expect("added");
    let size = |cx: &mut Context, name: &str| {
        ui.draw(cx);
        ui.rect(cx, name).expect("it shows").size.to_array()
    };
    assert_eq!(size(&mut cx, "logo"), [2.0, 1.0]);
    let regular = size(&mut cx, "label");

    std::fs::write(&logo, image_of(4)).expect("an edit");
    let texture = cx.project.assets.texture("ui/logo.png").expect("loaded");
    let files = package::Files::default();
    let image = crate::image::load_image("logo", &logo, &files).expect("an image");
    let image = crate::image::decode_texture("logo", &logo, image).expect("decoded");
    let read = ReadTexture::of("logo", &logo, image, None).expect("read");
    cx.reload_texture(texture, &logo, read);
    assert_eq!(size(&mut cx, "logo"), [4.0, 1.0], "fit to its new size");

    let font = cx.project.assets.font("ui/a.ttf").expect("loaded");
    let bold = font::read("a", &fonts.join("Inter-Bold.ttf")).expect("read");
    cx.reload_font(font, &font_path, bold);
    let bolder = size(&mut cx, "label");
    assert!(
        bolder[0] > regular[0],
        "bold is wider: {bolder:?} {regular:?}"
    );
}

/// A prefab change the world as edited can't take changes neither world: both take it or neither.
///
/// The world as edited can't take it because it hasn't registered a type the text names.
#[cfg(feature = "dev")]
#[test]
fn a_prefab_change_one_world_refuses_changes_neither() {
    #[derive(Clone, Debug, PartialEq, crate::Component)]
    struct Lit {
        bright: f32,
    }

    let mut cx = Context::seeded(0);
    let text = "(\n    entities: {\n        \"0000000000000001\": (\n            Name: \
                    (\"lamp\"),\n        ),\n    },\n)\n";
    let prefab = cx.add_assets(|assets| {
        assets.add_prefab(
            "lamp.prefab".into(),
            "lamp.prefab".into(),
            Some(text.into()),
        )
    });
    let root = prefab.spawn(cx.world_mut(), Transform::IDENTITY);
    let root = root.expect("spawned");
    // The world as edited, held aside as a copy plays. The copy registers a type the world as
    // edited hasn't.
    cx.dev.edited = Some(Edited {
        world: cx.world.clone(),
        ticks: 0,
        scenes: Vec::new(),
        cached: Vec::new(),
        open: scene_files::Open::default(),
        authors: Authors::default(),
        attached: false,
        played: Vec::new(),
        queued: Vec::new(),
    });
    cx.world_mut().register::<Lit>().expect("describes itself");
    let lit = text.replace(
        "Name: (\"lamp\"),",
        "Lit: (\n                bright: 2.0,\n            ),\n            Name: (\"lit\"),",
    );
    cx.reload_prefab(prefab, Path::new("lamp.prefab"), lit, false);
    let name = cx.world().get::<Name>(root).cloned();
    assert_eq!(name, Some(Name("lamp".to_owned())), "the copy as it was");
    assert_eq!(cx.world().get::<Lit>(root), None);
    let kept = cx.project.assets.prefab_text(prefab).map(|text| &**text);
    assert_eq!(kept, Some(text), "the prefab as it was");
}

/// A model a run following another can't load stands in as a model of no nodes.
///
/// So a scene naming the model loads, and its root spawns nothing. The model's image, when named,
/// stands in as a texture.
#[test]
fn a_model_that_cant_be_loaded_stands_in_for_a_following_run() {
    let logged = crate::testing::logged();
    let mut cx = Context::seeded(0);
    cx.session.follows = true;
    let (model, image) = ("assets/none.glb", "assets/none.glb#0");
    cx.load_named([Asset::Model(model), Asset::Texture(image)], true);
    let stand_in = cx.project.assets.model(model).expect("a stand-in");
    assert_eq!(cx.project.assets.nodes(stand_in), Some(&Nodes::default()));
    assert!(
        cx.project.assets.texture(image).is_some(),
        "its image's stand-in"
    );
    let stood_in = logged
        .codes
        .try_iter()
        .filter(|code| code == "asset.stand_in");
    assert_eq!(stood_in.count(), 2);
    let text = format!(
        "(\n    entities: {{\n        \"0000000000000100\": (\n            ModelRoot: (\"{model}\"),\n        ),\n    }},\n)\n"
    );
    let roots = cx.world_mut().load_scene(&text).expect("loaded");
    assert_eq!(cx.world().children(roots[0]).expect("alive").count(), 0);
}

/// A scene naming a text's font by ID loads and saves the font by that ID.
///
/// A text naming no font saves none. When the font's file is edited, the font bakes again under its
/// handle, and text lays out by the new file.
#[cfg(feature = "dev")]
#[test]
fn a_scene_names_a_texts_font_by_its_id_which_bakes_again_as_it_changes() {
    use gg_api::asset::Meta;

    let scratch = crate::dirs::tests::Scratch::new("font-by-id");
    let root = scratch.0.join("game");
    for dir in ["fonts", "scenes"] {
        std::fs::create_dir_all(root.join(dir)).expect("a directory");
    }
    let path = root.join("fonts/title.ttf");
    written_long_ago(&path, font::INTER.file);
    let id = "4d5e6f708192a3b4";
    let meta = Meta::new(id.parse().expect("an ID"));
    std::fs::write(root.join("fonts/title.ttf.meta"), meta.text()).expect("its ID file");
    let scene = root.join("scenes/s.ron");
    let text = format!(
        "(\n    entities: {{\n        \"0000000000000100\": (\n            Text: (\n\
             \x20               text: \"W\",\n                font: Some(\"{id}\"),\n\
             \x20           ),\n            Transform: (),\n        ),\n\
             \x20       \"0000000000000200\": (\n            Text: (),\n\
             \x20           Transform: (),\n        ),\n    }},\n)\n"
    );
    std::fs::write(&scene, text).expect("written");

    let mut cx = Context::seeded(0).root(root.clone());
    cx.dev.hot_reload = Some(HotReload::start().expect("the thread"));
    let roots = cx.load_scene_file(&scene).expect("loaded");
    let title = cx.project.assets.font(id).expect("loaded by its ID");
    assert_eq!(cx.project.assets.font_path(title), "fonts/title.ttf");
    let saved = cx.world().save_scene(&roots).expect("saved");
    assert!(saved.contains(&format!("font: Some(\"{id}\")")), "{saved}");
    assert!(saved.contains("font: None"), "{saved}");

    // How wide the font's W is, once its glyph is baked.
    let width = |cx: &mut Context| {
        let style = TextStyle {
            font: Some(title),
            size: 1.0,
            color: Vec4::ONE,
            align: [font::Align::Start; 2],
        };
        cx.gpu
            .fonts
            .lay_out(Mat4::IDENTITY, "W", &style, 0)
            .for_each(drop);
        while cx.gpu.fonts.place(&mut cx.gpu.textures) > 0 {}
        let mut glyphs = cx.gpu.fonts.lay_out(Mat4::IDENTITY, "W", &style, 0);
        glyphs.next().expect("a W").0.x_axis.x
    };
    let regular = width(&mut cx);
    std::fs::write(&path, font::INTER_BOLD.file).expect("an edit");
    reloaded_until(&mut cx, false, "the font bakes again", |cx| {
        width(cx) != regular
    });
    assert!(width(&mut cx) > regular, "bold is wider");
    assert_eq!(cx.project.assets.font(id), Some(title), "under its handle");
}

/// Text naming by ID a font, texture or model a layer added already loads and notes nothing again.
///
/// This holds in a run naming them by ID, and in a run naming them by path. A lockstep joiner names
/// them by path until its host's names come. So both runs note alike what their layers added, and
/// what's opaque in the host's world comes back in the joiner's. The path-naming run then uses
/// IDs.
#[cfg(feature = "dev")]
#[test]
fn text_naming_by_id_what_a_layer_added_notes_nothing_however_the_run_names_it() {
    use gg_api::asset::Meta;

    let scratch = crate::dirs::tests::Scratch::new("named-loaded");
    let root = scratch.0.join("game");
    for dir in ["fonts", "textures", "models"] {
        std::fs::create_dir_all(root.join(dir)).expect("a directory");
    }
    let png = image::tests::png(png::ColorType::Rgba, png::BitDepth::Eight, 1, &[9; 4], None);
    let model = gltf::tests::model();
    let files: [(&str, &[u8], &str); 3] = [
        ("fonts/title.ttf", font::INTER.file, "4d5e6f708192a3b4"),
        ("textures/tile.png", &png, "1a2b3c4d5e6f7081"),
        ("models/m.glb", &model, "8192a3b4c5d6e7f8"),
    ];
    for (path, bytes, id) in files {
        std::fs::write(root.join(path), bytes).expect("an asset");
        let meta = Meta::new(id.parse().expect("an ID"));
        std::fs::write(root.join(format!("{path}.meta")), meta.text()).expect("its ID file");
    }
    let [
        (font_path, _, font_id),
        (texture_path, _, texture_id),
        (model_path, _, model_id),
    ] = files;
    let mut notes = Vec::new();
    for by_paths in [false, true] {
        let mut cx = Context::seeded(0).root(root.clone());
        if by_paths {
            cx.name_as([]);
        }
        let font = cx.add_font("title", root.join(font_path)).expect("a font");
        let texture = cx.add_texture("tile", root.join(texture_path));
        let texture = texture.expect("a texture");
        let model = cx.add_model("m", root.join(model_path)).expect("a model");
        let added = cx.project.assets.added().to_vec();
        let named = [
            Asset::Font(font_id),
            Asset::Texture(texture_id),
            Asset::Model(model_id),
        ];
        cx.load_named(named, true);
        assert_eq!(cx.project.assets.added(), added, "noted again");
        assert_eq!(cx.project.assets.font(font_id), Some(font));
        assert_eq!(cx.project.assets.texture(texture_id), Some(texture));
        assert_eq!(cx.project.assets.model(model_id), Some(model));
        notes.push(added);
    }
    assert_eq!(notes[0], notes[1]);
}

/// A project's fallback fonts load with it, and text falls back to them in order.
///
/// One that doesn't load warns with its error's code, and text falls back to the others.
#[cfg(feature = "dev")]
#[test]
fn a_projects_fallback_fonts_load_with_it() {
    let logged = crate::testing::logged();
    let scratch = crate::dirs::tests::Scratch::new("fallback-fonts");
    let dir = scratch.0.join("game");
    std::fs::create_dir_all(dir.join("fonts")).expect("a directory");
    let fonts = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts");
    let hebrew = fonts.join("NotoSansHebrew/NotoSansHebrew-Regular.ttf");
    std::fs::copy(hebrew, dir.join("fonts/hebrew.ttf")).expect("a font");
    let project = gg_api::Project {
        game: "tested".to_owned(),
        identifier: None,
        assets: ".".to_owned(),
        scenes: vec!["scenes".to_owned()],
        start: "scenes/main.ron".to_owned(),
        theme: None,
        fallback_fonts: vec!["fonts/gone.ttf".to_owned(), "fonts/hebrew.ttf".to_owned()],
        relay: None,
        icon: None,
        textures: Vec::new(),
    };
    std::fs::write(dir.join(gg_api::Project::FILE), project.text()).expect("written");
    let cx = Context::seeded(0)
        .project(&dir)
        .expect("its manifest reads");
    let hebrew = cx.project.assets.font("fonts/hebrew.ttf").expect("loaded");
    assert_eq!(cx.gpu.fonts.fallback(), [hebrew]);
    let bad = logged
        .codes
        .try_iter()
        .filter(|code| code == "asset.bad_font");
    assert_eq!(bad.count(), 1, "the missing font warns");
}

/// A font a run following another can't load stands in.
///
/// So a scene naming the font loads, and its text draws in the engine's own font.
#[cfg(feature = "dev")]
#[test]
fn a_font_that_cant_be_loaded_stands_in_for_a_following_run() {
    let logged = crate::testing::logged();
    let mut cx = Context::seeded(0);
    cx.session.follows = true;
    let name = "fonts/none.ttf";
    cx.load_named([Asset::Font(name)], true);
    let stand_in = cx.project.assets.font(name).expect("a stand-in");
    let stood_in = logged
        .codes
        .try_iter()
        .filter(|code| code == "asset.stand_in");
    assert_eq!(stood_in.count(), 1);
    let text = format!(
        "(\n    entities: {{\n        \"0000000000000100\": (\n            Text: (\n\
             \x20               font: Some(\"{name}\"),\n            ),\n        ),\n    }},\n)\n"
    );
    cx.world_mut().load_scene(&text).expect("loaded");
    let inter = font::Text::default().style();
    let style = TextStyle {
        font: Some(stand_in),
        ..inter
    };
    let drawn = |cx: &mut Context, style: &TextStyle| -> Vec<_> {
        cx.gpu
            .fonts
            .lay_out(Mat4::IDENTITY, "Hi", style, 0)
            .collect()
    };
    drawn(&mut cx, &style);
    cx.gpu.fonts.place(&mut cx.gpu.textures);
    let stood_in = drawn(&mut cx, &style);
    assert_eq!(stood_in.len(), 2, "a glyph a letter");
    assert_eq!(
        stood_in,
        drawn(&mut cx, &inter),
        "as a text naming no font draws"
    );
}

/// A model's file added again gives the first model, adding none of its meshes or images again.
///
/// Each add notes the model.
#[test]
fn a_model_added_twice_loads_once() {
    let scratch = crate::dirs::tests::Scratch::new("model-once");
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let path = scratch.0.join("m.glb");
    std::fs::write(&path, gltf::tests::model()).expect("a model");
    let mut cx = Context::seeded(0);
    cx.add_model("m", &path).expect("a model");
    let counts = (cx.gpu.meshes.count(), cx.gpu.textures.count());
    assert!(counts.0 > 0 && counts.1 > 1, "{counts:?}");
    cx.add_model("again", &path).expect("it again");
    assert_eq!((cx.gpu.meshes.count(), cx.gpu.textures.count()), counts);
    let models = cx
        .project
        .assets
        .added()
        .iter()
        .filter(|note| note.starts_with("model "));
    assert_eq!(models.count(), 2);
}

/// Each texture, model, scene file, prefab, font, UI, sound and music loaded logs how long it took.
///
/// The time includes a texture's decode, a model's images and a font's read. A file added again
/// logs nothing. A scene that fails to load logs nothing either, and its error says why.
#[test]
fn loads_log_how_long_they_took() {
    let logged = crate::testing::logged();
    let scratch = crate::dirs::tests::Scratch::new("loads-logged");
    let root = scratch.0.clone();
    for dir in ["assets", "scenes"] {
        std::fs::create_dir_all(root.join(dir)).expect("a directory");
    }
    let png = image::tests::png(png::ColorType::Rgba, png::BitDepth::Eight, 1, &[9; 4], None);
    let write = |name: &str, bytes: &[u8]| std::fs::write(root.join(name), bytes);
    write("assets/stone.png", &png).expect("written");
    write("assets/plain.png", &png).expect("written");
    write("assets/m.glb", &gltf::tests::model()).expect("written");
    let inter = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts/Inter");
    let font = std::fs::read(inter.join("Inter-Regular.ttf")).expect("the engine's font");
    write("assets/inter.ttf", &font).expect("written");
    write("assets/menu.ui", b"button play").expect("written");
    let wav = audio::tests::wav(&[0; 480]);
    write("assets/chime.wav", &wav).expect("written");
    write("assets/theme.wav", &wav).expect("written");
    // A scene with a sprite of the texture named, with ID `id`, written to `file`.
    let scene = |file: &str, id: u64, name: &str| -> PathBuf {
        let sprite = format!("(Sprite: (texture: Some(\"{name}\")))");
        let text = format!("(entities: {{\"{id:016x}\": {sprite}}})");
        let path = root.join(file);
        std::fs::write(&path, text).expect("written");
        path
    };
    let mut cx = Context::seeded(0).root(root.clone());
    let _ = logged.codes.try_iter().count();
    cx.add_texture("stone", root.join("assets/stone.png"))
        .expect("a texture");
    cx.add_model("m", root.join("assets/m.glb"))
        .expect("a model");
    cx.add_texture("again", root.join("assets/stone.png"))
        .expect("it again");
    cx.add_model("again", root.join("assets/m.glb"))
        .expect("it again");
    cx.load_scene_file(scene("scenes/s.ron", 0x1000, "assets/plain.png"))
        .expect("loaded");
    let error = cx.load_scene_file(scene("scenes/s.ron", 0x2000, "assets/none.png"));
    assert_eq!(error.expect_err("no file").code(), "asset.no_texture");
    // A prefab of a texture loaded already, so it loads nothing of the texture.
    let prefab = scene("assets/p.prefab", 0x3000, "assets/plain.png");
    cx.add_prefab("p", &prefab).expect("a prefab");
    cx.add_prefab("again", &prefab).expect("it again");
    cx.add_font("inter", root.join("assets/inter.ttf"))
        .expect("a font");
    cx.add_ui("menu", root.join("assets/menu.ui"))
        .expect("a UI");
    cx.add_sound("chime", root.join("assets/chime.wav"))
        .expect("a sound");
    cx.add_music("theme", root.join("assets/theme.wav"))
        .expect("music");
    let codes: Vec<String> = (logged.codes.try_iter())
        .filter(|code| code.starts_with("asset.") || code.starts_with("scene."))
        .collect();
    // A test's context decodes each image as added, so each logs before its add does.
    let decoded = "asset.texture_decoded";
    assert_eq!(
        codes,
        [
            decoded,
            "asset.texture_loaded",
            decoded,
            decoded,
            "asset.model_loaded",
            decoded,
            "asset.texture_loaded",
            "scene.loaded",
            "asset.prefab_loaded",
            "asset.font_read",
            "asset.font_loaded",
            "asset.ui_loaded",
            "asset.sound_loaded",
            "asset.music_loaded",
        ]
    );
}

fn decoded(cx: &mut Context) {
    let view = Viewport {
        origin: [0, 0],
        size: [64, 64],
    };
    until(
        cx,
        "the images decode",
        |cx| cx.loading().decoding == 0,
        |cx| cx.extract(&mut render_thread::Extracted::default(), view),
    );
}

/// A texture whose header reads but whose pixels don't decode loads like any texture.
///
/// A PNG cut short is such a texture. It warns when its pixels are found bad. That happens off the
/// main thread in a run's context, and at once in a test's or replay's context. So both contexts
/// add the texture alike. A model whose image is such a file behaves the same.
#[test]
fn a_texture_that_reads_but_doesnt_decode_loads_and_warns() {
    let logged = crate::testing::logged();
    let scratch = crate::dirs::tests::Scratch::new("cut-texture");
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let mut png = image::tests::png(
        png::ColorType::Rgba,
        png::BitDepth::Eight,
        4,
        &[9; 16],
        None,
    );
    png.truncate(png.len() - 20);
    let path = scratch.0.join("cut.png");
    std::fs::write(&path, png).expect("a PNG, cut");
    #[cfg(feature = "dev")]
    let model = {
        let gltf = gltf::tests::triangle_gltf(|gltf| {
            gltf["images"][0] = serde_json::json!({"uri": "cut.png"});
        });
        let model = scratch.0.join("m.gltf");
        std::fs::write(&model, gltf).expect("a model");
        model
    };
    for threaded in [false, true] {
        let mut cx = Context::seeded(0).root(scratch.0.clone());
        if threaded {
            cx.gpu.loader = Loader::threaded();
        }
        let _ = logged.codes.try_iter().count();
        let cut = cx.add_texture("cut", &path);
        let cut = cut.expect("loaded, as its header reads");
        assert_eq!(cx.project.assets.path(cut), Some("cut.png"));
        #[cfg(feature = "dev")]
        (cx.add_model("m", &model)).expect("loaded, as its image's header reads");
        // The texture's image, and, with `dev`, the model's.
        let warned = if cfg!(feature = "dev") { 2 } else { 1 };
        assert_eq!(cx.loading().decoding, if threaded { warned } else { 0 });
        decoded(&mut cx);
        let codes = logged.codes.try_iter();
        let bad = codes.filter(|code| code == "asset.bad_texture");
        assert_eq!(bad.count(), warned as usize, "threaded: {threaded}");
    }
}

/// An asset of each kind is loaded once a layer adds it, and still once renamed with its ID file.
#[cfg(feature = "dev")]
#[test]
fn an_asset_renamed_since_it_loaded_is_loaded_still() {
    let scratch = crate::dirs::tests::Scratch::new("renamed-loaded");
    let root = &scratch.0;
    std::fs::create_dir_all(root).expect("a directory");
    let gltf = crate::gltf::tests::triangle_gltf(|_| {});
    let files: [(&str, &[u8]); 4] = [
        ("a.gltf", gltf.as_bytes()),
        ("a.ttf", font::INTER.file),
        (
            "a.prefab",
            b"(entities: {\"0000000000000001\": (Name: (\"A\"))})",
        ),
        ("a.ui", b"text \"A\""),
    ];
    for (file, bytes) in files {
        std::fs::write(root.join(file), bytes).expect("an asset");
    }
    let mut cx = Context::seeded(0).root(root.clone());
    cx.scan_assets(true);
    let loaded = |cx: &Context, stem: &str| {
        let file = |file: &str| file.replacen("a.", stem, 1);
        files.map(|(name, _)| cx.loaded_asset(&file(name)).0)
    };
    assert_eq!(loaded(&cx, "a."), [false; 4]);
    cx.add_model("a", root.join("a.gltf")).expect("a model");
    cx.add_font("a", root.join("a.ttf")).expect("a font");
    cx.add_prefab("a", root.join("a.prefab")).expect("a prefab");
    cx.add_ui("a", root.join("a.ui")).expect("a UI");
    assert_eq!(loaded(&cx, "a."), [true; 4]);
    for (file, _) in files {
        for from in [file.to_owned(), format!("{file}.meta")] {
            let to = from.replacen("a.", "b.", 1);
            std::fs::rename(root.join(from), root.join(to)).expect("renamed");
        }
    }
    cx.scan_assets(true);
    assert_eq!(loaded(&cx, "b."), [true; 4]);
}

/// A removed texture keeps its name, and the name still finds it.
///
/// So the world's hash reads nothing of the removal. Where text names the texture, it loads anew
/// under its own handle. The removal is noted once, by index and path. The engine's own textures
/// aren't removed.
#[test]
fn a_removed_texture_keeps_its_name_and_loads_anew_where_named() {
    let scratch = crate::dirs::tests::Scratch::new("removed-texture");
    let root = scratch.0.clone();
    std::fs::create_dir_all(root.join("assets")).expect("a directory");
    let png = image::tests::png(png::ColorType::Rgba, png::BitDepth::Eight, 1, &[9; 4], None);
    let path = root.join("assets/stone.png");
    std::fs::write(&path, png).expect("a PNG");
    let named = "assets/stone.png";
    let mut cx = Context::seeded(0).root(root);
    let stone = cx.add_texture("stone", &path).expect("a texture");
    let sprite = Sprite {
        texture: Some(stone),
        ..Sprite::default()
    };
    cx.world_mut().spawn((Transform::IDENTITY, sprite));
    let hash = cx.world().hash();
    cx.remove_texture(stone);
    cx.remove_texture(stone);
    assert_eq!(cx.world().hash(), hash, "the world reads nothing of it");
    assert_eq!(
        cx.project.assets.texture(named),
        Some(stone),
        "its name finds it still"
    );
    assert!(
        !cx.project.assets.has(&Asset::Texture(named)),
        "but nothing loaded has it"
    );
    let note = format!("removed texture {} {named}", stone.index());
    let notes = (cx.project.assets.added())
        .iter()
        .filter(|added| ***added == *note);
    assert_eq!(notes.count(), 1, "noted once");

    cx.load_named([Asset::Texture(named)], false);
    let anew = cx.project.assets.texture(named).expect("loaded anew");
    assert!(anew.index() > stone.index(), "under a handle of its own");
    assert_eq!(cx.project.assets.name(anew), Some(named));
    let added = cx.add_texture("again", &path).expect("its file again");
    assert_eq!(added, anew, "loaded once, anew");
    assert_eq!(cx.world().hash(), hash);
    #[cfg(feature = "dev")]
    {
        assert!(cx.loaded_asset(named).1.is_some());
        cx.remove_texture(anew);
        assert_eq!(cx.loaded_asset(named), (false, None));
    }
    let white = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        cx.remove_texture(Texture::WHITE);
    }));
    assert!(white.is_err(), "the engine's white texture");
}

fn drawn(world: &World, entity: Entity) -> Vec<Option<MeshDraw>> {
    let mut drawn = vec![world.get::<MeshDraw>(entity).copied()];
    for child in world.children(entity).expect("alive") {
        drawn.extend(self::drawn(world, child));
    }
    drawn
}

/// A removed model takes its meshes and images with it, noted once, and keeps its nodes.
///
/// So later roots spawn what earlier ones did. Its file loads anew as another model. Its meshes and
/// images aren't removed on their own.
#[test]
fn a_removed_model_takes_its_meshes_and_images_and_spawns_alike() {
    let scratch = crate::dirs::tests::Scratch::new("removed-model");
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let path = scratch.0.join("m.glb");
    std::fs::write(&path, gltf::tests::model()).expect("a model");
    let mut cx = Context::seeded(0).root(scratch.0.clone());
    let model = cx.add_model("m", &path).expect("a model");
    let made = cx.project.loaded.made[model.index()].clone();
    assert!(!made.meshes.is_empty() && !made.images.is_empty());
    let before = model.spawn(cx.world_mut(), Transform::IDENTITY);
    cx.remove_model(model);
    cx.remove_model(model);
    let after = model.spawn(cx.world_mut(), Transform::IDENTITY);
    let world = cx.world();
    assert_eq!(drawn(world, after), drawn(world, before), "spawned alike");
    assert!(
        made.meshes.iter().all(|&mesh| !cx.gpu.meshes.remove(mesh)),
        "its meshes gone"
    );
    assert!(
        made.images
            .iter()
            .all(|&(image, _)| cx.project.assets.removed(image))
    );
    assert_eq!(
        cx.project.assets.model("m.glb"),
        Some(model),
        "its name finds it still"
    );
    assert!(!cx.project.assets.has(&Asset::Model("m.glb")));
    let note = format!("removed model {} m.glb", model.index());
    let notes = (cx.project.assets.added())
        .iter()
        .filter(|added| ***added == *note);
    assert_eq!(notes.count(), 1, "noted once");

    let anew = cx.add_model("m", &path).expect("its file again");
    assert_ne!(anew, model);
    assert_eq!(cx.project.assets.model("m.glb"), Some(anew));
    let made = cx.project.loaded.made[anew.index()].clone();
    let (mesh, image) = (made.meshes[0], made.images[0].0);
    let alone = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        cx.remove_mesh(mesh);
    }));
    assert!(alone.is_err(), "a model's mesh alone");
    let alone = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        cx.remove_texture(image);
    }));
    assert!(alone.is_err(), "a model's image alone");
}

/// A removed texture is no longer watched.
///
/// An edit of its file reads nothing of it, unlike an edit of another texture's file.
#[cfg(feature = "dev")]
#[test]
fn a_removed_texture_is_watched_no_more() {
    let scratch = crate::dirs::tests::Scratch::new("removed-unwatched");
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let png = |width: u32| {
        let pixels = vec![9; width as usize * 4];
        image::tests::png(
            png::ColorType::Rgba,
            png::BitDepth::Eight,
            width,
            &pixels,
            None,
        )
    };
    for name in ["gone.png", "kept.png"] {
        written_long_ago(&scratch.0.join(name), &png(1));
    }
    let mut cx = Context::seeded(0).root(scratch.0.clone());
    cx.dev.hot_reload = Some(HotReload::start().expect("the thread"));
    let gone = cx.add_texture("gone", scratch.0.join("gone.png"));
    let gone = gone.expect("a texture");
    let kept = cx.add_texture("kept", scratch.0.join("kept.png"));
    let kept = kept.expect("a texture");
    cx.remove_texture(gone);
    for name in ["gone.png", "kept.png"] {
        std::fs::write(scratch.0.join(name), png(2)).expect("an edit");
    }
    let mut read = Vec::new();
    let what = "the kept texture reads again";
    until(
        &mut read,
        what,
        |read| read.contains(&kept),
        |read| {
            let hot_reload = cx.dev.hot_reload.as_ref().expect("started");
            while let Some(reloaded) = hot_reload.take() {
                if let Reloaded::Texture { texture, .. } = reloaded {
                    read.push(texture);
                }
            }
        },
    );
    assert!(!read.contains(&gone), "the removed one read again");
}

/// Checks that a sound's or music's file added again by another form of its path gives the first.
///
/// - `folder` under the root holds `name`.wav, of 480 frames, and `noise`, which begins as its
///   format does and ends there.
/// - `noise`, and `none` of its extension, which isn't there, are refused with `code`. The message
///   names what was added and its file.
fn read_once<T: Copy + PartialEq + std::fmt::Debug>(
    scratch: &str,
    [folder, name, noise]: [&str; 3],
    magic: &[u8],
    add: fn(&mut Context, &str, &Path) -> Result<T>,
    frames: fn(&Context, T) -> usize,
    code: &str,
) {
    let scratch = crate::dirs::tests::Scratch::new(scratch);
    let root = scratch.0.clone();
    std::fs::create_dir_all(root.join(folder)).expect("a directory");
    let wav = root.join(format!("{folder}/{name}.wav"));
    std::fs::write(&wav, audio::tests::wav(&[0; 480])).expect("a WAV");
    std::fs::write(root.join(format!("{folder}/{noise}")), magic).expect("a file");
    let mut cx = Context::seeded(0).root(root.clone());
    let first = add(&mut cx, name, &wav).expect("added");
    let dotted = root.join(format!("./{folder}/../{folder}/{name}.wav"));
    assert_eq!(add(&mut cx, "again", &dotted).expect("it again"), first);
    assert_eq!(frames(&cx, first), 480);
    let none = noise.replacen("noise", "none", 1);
    for (name, file) in [("noise", noise), ("none", &none)] {
        let path = root.join(format!("{folder}/{file}"));
        let error = add(&mut cx, name, &path).expect_err("refused");
        assert_eq!(error.code(), code);
        let message = error.to_string();
        let named = message.contains(&format!("{name:?}"));
        assert!(
            named && message.contains(&path.display().to_string()),
            "{message}"
        );
    }
}

/// Checks that a sound's or music's edited file reads again under its handle.
///
/// - `file`, in the scratch directory, is added by `add` at 480 frames and given to `play`.
/// - It's then edited to 960 frames, which `frames` reads once it has read again.
/// - `played` then checks what was added.
#[cfg(feature = "dev")]
fn read_again<T: Copy>(
    scratch: &str,
    file: &str,
    add: fn(&mut Context, &str, &Path) -> Result<T>,
    frames: fn(&Context, T) -> usize,
    play: fn(&mut Context, T),
    played: fn(&Context, T),
    what: &str,
) {
    let scratch = crate::dirs::tests::Scratch::new(scratch);
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let path = scratch.0.join(file);
    written_long_ago(&path, &audio::tests::wav(&[0; 480]));
    let mut cx = Context::seeded(0);
    cx.dev.hot_reload = Some(HotReload::start().expect("the thread"));
    let name = file.strip_suffix(".wav").unwrap_or(file);
    let added = add(&mut cx, name, &path).expect("added");
    play(&mut cx, added);
    std::fs::write(&path, audio::tests::wav(&[0; 960])).expect("an edit");
    reloaded_until(&mut cx, false, what, |cx| frames(cx, added) != 480);
    assert_eq!(frames(&cx, added), 960);
    played(&cx, added);
}

/// A sound's file added again by another form of its path gives the first sound, decoding nothing.
///
/// A file that isn't a sound or isn't there is refused, naming the sound and file.
#[test]
fn a_sound_decodes_once_however_its_path_is_written() {
    read_once(
        "sound-once",
        ["sounds", "chime", "noise.wav"],
        b"RIFF, but no more",
        |cx, name, path| cx.add_sound(name, path),
        |cx, sound| cx.output.audio.frames(sound),
        "asset.bad_sound",
    );
}

/// Queues a sound at each tick, at its entity, like a game's tick does.
struct Chime {
    sound: Sound,
    on: Entity,
}

impl Layer for Chime {
    fn ticks(&mut self) -> Option<Ticks> {
        let (sound, on) = (self.sound, self.on);
        Some(Ticks::each(move |world, _| {
            world.play_sound(sound, Place::On(on));
        }))
    }
}

/// The sounds a tick queues, every layer's, play once the tick has run.
///
/// So the world holds no sounds between ticks, whether or not the run plays sound.
#[test]
fn the_sounds_a_tick_queues_play_once_it_has_run() {
    let scratch = crate::dirs::tests::Scratch::new("sound-tick");
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let path = scratch.0.join("chime.wav");
    std::fs::write(&path, audio::tests::wav(&[0; 480])).expect("a WAV");
    let mut cx = Context::seeded(0);
    let sound = cx.add_sound("chime", &path).expect("a sound");
    let on = cx.world_mut().spawn(Transform::IDENTITY);
    let mut stack = Stack::default();
    stack.push_layer(Chime { sound, on });
    stack.push_overlay(Chime { sound, on });
    stack.attach(&mut cx).expect("attached");
    for number in 0..2 {
        stack.tick(&mut cx, Tick { number });
        assert_eq!(cx.world().sounds_queued().count(), 0);
    }
    // Past the layers' attach, as a tool's edit would.
    cx.world.play_sound(sound, Place::Nowhere);
    let queued: Vec<_> = cx.world().sounds_queued().collect();
    assert_eq!(queued, [(sound, Place::Nowhere)]);
}

/// A sound's edited file decodes again under its handle. Its plays take what the file holds.
#[cfg(feature = "dev")]
#[test]
fn a_sound_decodes_again_as_its_file_changes() {
    read_again(
        "sound-reload",
        "chime.wav",
        |cx, name, path| cx.add_sound(name, path),
        |cx, sound| cx.output.audio.frames(sound),
        |_, _| {},
        |_, _| {},
        "the sound decodes again",
    );
}

/// A sound file renders again as a recording it names changes, as well as when it changes itself.
#[cfg(feature = "dev")]
#[test]
fn a_sound_file_renders_again_as_its_recording_changes() {
    let scratch = crate::dirs::tests::Scratch::new("sound-file-reload");
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let recording = scratch.0.join("hum.wav");
    written_long_ago(&recording, &audio::tests::wav(&[0; 480]));
    let path = scratch.0.join("zap.sound");
    let text = r#"Sound(seconds: 0.02, layers: [Recording(file: "hum.wav")])"#;
    written_long_ago(&path, text.as_bytes());
    let mut cx = Context::seeded(0);
    cx.dev.hot_reload = Some(HotReload::start().expect("the thread"));
    let sound = cx.add_sound("zap", &path).expect("added");
    let loud = |cx: &mut Context| cx.output.audio.peak(sound) > 0.1;
    assert!(!loud(&mut cx), "the recording is silence");
    let square: Vec<i16> = (0..480)
        .map(|at| if at % 48 < 24 { 16_000 } else { -16_000 })
        .collect();
    std::fs::write(&recording, audio::tests::wav(&square)).expect("an edit");
    reloaded_until(&mut cx, false, "the sound file renders again", loud);
    assert_eq!(cx.output.audio.frames(sound), 960);
}

/// Music's file added again by another form of its path gives the first music, reading nothing.
///
/// A file that isn't music or isn't there is refused, naming the music and file.
#[test]
fn music_reads_once_however_its_path_is_written() {
    read_once(
        "music-once",
        ["music", "theme", "noise.ogg"],
        b"OggS, but no more",
        |cx, name, path| cx.add_music(name, path),
        |cx, music| cx.output.audio.music_frames(music),
        "asset.bad_music",
    );
}

/// Music's edited file reads again under its handle as it plays. Its plays take what the file
/// holds.
#[cfg(feature = "dev")]
#[test]
fn music_reads_again_as_its_file_changes() {
    read_again(
        "music-reload",
        "theme.wav",
        |cx, name, path| cx.add_music(name, path),
        |cx, music| cx.output.audio.music_frames(music),
        |cx, music| cx.play_music(Some(music), Duration::ZERO),
        |cx, music| assert_eq!(cx.music_playing(), Some(music)),
        "the music reads again",
    );
}

/// A shader's file added again with the same vertex and parameter types and blend gives the first
/// shader, compiled once.
///
/// This holds also by another path form in the root. Another blend, or other parameter types of
/// the same size, makes another shader.
#[cfg(feature = "dev")]
#[test]
fn a_shader_added_twice_loads_once_for_its_types_and_blend() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let path = root.join("tests/shaders/flat_color.slang");
    let dotted = root.join("tests/./shaders/flat_color.slang");
    let mut cx = Context::seeded(0).root(root);
    let added = |cx: &mut Context, path: &Path, blend| {
        let shader = cx.add_shader::<[f32; 3], Vec4>("flat", path, blend);
        format!("{:?}", shader.expect("the shader compiles"))
    };
    let flat = added(&mut cx, &path, Blend::Opaque);
    let count = cx.gpu.shaders.count();
    assert_eq!(added(&mut cx, &path, Blend::Opaque), flat);
    assert_eq!(added(&mut cx, &dotted, Blend::Opaque), flat);
    assert_eq!(
        (cx.gpu.shaders.sources().len(), cx.gpu.shaders.count()),
        (1, count)
    );
    assert_ne!(added(&mut cx, &path, Blend::Alpha), flat);
    assert_eq!(cx.gpu.shaders.sources().len(), 2);
    let array = cx.add_shader::<[f32; 3], [f32; 4]>("flat", &path, Blend::Opaque);
    array.expect("the shader compiles");
    assert_eq!(cx.gpu.shaders.sources().len(), 3);
    let shaders = cx
        .project
        .assets
        .added()
        .iter()
        .filter(|note| note.starts_with("shader "));
    assert_eq!(shaders.count(), 5);
}

/// A layer's relative path is from the asset root, not the working directory, as scene text's.
///
/// So it names the root's file, the one its absolute path names, and loads it once. The working
/// directory, gg-engine's where cargo runs tests, holds a file of the same relative path, which a
/// path outside the root names and loads apart.
#[cfg(feature = "dev")]
#[test]
fn a_relative_path_is_from_the_asset_root() {
    let scratch = crate::dirs::tests::Scratch::new("named-alike");
    let shaders = scratch.0.join("tests").join("shaders");
    std::fs::create_dir_all(&shaders).expect("a directory");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/shaders/flat_color.slang");
    std::fs::copy(&source, shaders.join("flat_color.slang")).expect("copied");
    let mut cx = Context::seeded(0).root(scratch.0.clone());
    let relative = Path::new("tests/shaders/flat_color.slang");
    assert_eq!(cx.resolve_path(relative), shaders.join("flat_color.slang"));
    for path in [relative, &shaders.join("flat_color.slang")] {
        let shader = cx.add_shader::<[f32; 3], Vec4>("flat", path, Blend::Opaque);
        shader.expect("the shader compiles");
    }
    assert_eq!(cx.gpu.shaders.sources().len(), 1, "one file");
    let shader = cx.add_shader::<[f32; 3], Vec4>("flat", &source, Blend::Opaque);
    shader.expect("the shader compiles");
    assert_eq!(cx.gpu.shaders.sources().len(), 2);
}

/// A build without `dev` refuses to compile a shader from disk when not running from a package.
#[cfg(not(feature = "dev"))]
#[test]
fn a_shipped_build_refuses_to_compile_a_shader_without_a_package() {
    let mut cx = Context::seeded(0);
    let error = cx
        .add_shader::<[f32; 3], Vec4>("flat", "shaders/flat_color.slang", Blend::Opaque)
        .expect_err("a build without dev refuses runtime shader compilation");
    assert_eq!(error.code(), gg_renderer::codes::RENDERER_NO_SLANGC);
}

/// What a layer outlines belongs only to the frame it's set in.
///
/// `outlined` says so until the frame takes the outline. A later call replaces an earlier one's.
#[test]
fn an_outline_is_its_frames_alone() {
    let viewport = Viewport {
        origin: [0, 0],
        size: [640, 360],
    };
    let mut frame = render_thread::Extracted::default();
    let mut cx = Context::seeded(1);
    let [first, later]: [EntityId; 2] =
        ["0123456789abcdef", "fedcba9876543210"].map(|id| id.parse().expect("an ID"));
    let orange = Vec4::new(1.0, 0.35, 0.02, 1.0);
    cx.outline(first, Vec4::ONE, 2.0);
    cx.outline(later, orange, 3.0);
    assert_eq!(cx.outlined(), Some((later, orange, 3.0)));
    cx.extract(&mut frame, viewport);
    assert_eq!(frame.outline, Some((orange, 3.0)));
    assert_eq!(cx.outlined(), None);
    cx.extract(&mut frame, viewport);
    assert_eq!(frame.outline, None, "the next frame outlines nothing");
}

/// A frame hands the renderer the sorted IDs of the outlined entity and everything under it.
///
/// - For a parent, that is its children and theirs, but not its siblings or its own parent.
/// - For a model's root, which draws nothing, that is its nodes.
/// - A gone entity gives no IDs.
///
/// The next frame reuses the IDs' memory.
#[test]
fn an_outline_covers_the_entity_and_every_entity_under_it() {
    let viewport = Viewport {
        origin: [0, 0],
        size: [640, 360],
    };
    let mut frame = render_thread::Extracted::default();
    let mut cx = Context::seeded(1);
    let (model, _) = crate::model::tests::added(&mut cx, "m", crate::model::tests::imported());
    let world = cx.world_mut();
    let root = model.spawn(world, Transform::IDENTITY);
    let [above, parent, child, grandchild, sibling] =
        [(); 5].map(|()| world.spawn(Transform::IDENTITY));
    for (entity, under) in [(parent, above), (child, parent), (grandchild, child)] {
        world.set_parent(entity, Some(under)).expect("alive");
    }
    world.set_parent(sibling, Some(above)).expect("alive");
    let id = |world: &World, entity| world.id(entity).expect("alive");
    let sorted = |mut ids: Vec<u64>| {
        ids.sort_unstable();
        ids
    };
    let outline = |cx: &mut Context, frame: &mut render_thread::Extracted, id| {
        cx.outline(id, Vec4::ONE, 2.0);
        cx.extract(frame, viewport);
        frame.outline_ids.clone()
    };

    let want = [parent, child, grandchild].map(|entity| id(cx.world(), entity).get());
    let parent_id = id(cx.world(), parent);
    let got = outline(&mut cx, &mut frame, parent_id);
    assert_eq!(got, sorted(want.to_vec()));

    let world = cx.world();
    let nodes = world.query::<(Entity, &ModelNode)>();
    let nodes = nodes.filter(|&(node, _)| world.node_root(node) == root);
    let mut want: Vec<u64> = nodes.map(|(node, _)| id(world, node).get()).collect();
    assert!(want.len() > 1, "a model with nodes");
    let root_id = id(world, root);
    want.push(root_id.get());
    let got = outline(&mut cx, &mut frame, root_id);
    assert_eq!(got, sorted(want));

    // Gone: outlined, but with no IDs to match.
    let gone = id(cx.world(), grandchild);
    cx.world_mut().despawn(grandchild).expect("alive");
    assert_eq!(outline(&mut cx, &mut frame, gone), Vec::<u64>::new());
    assert!(frame.outline.is_some());
}

/// A picture that a layer makes black hides that frame's view.
#[test]
fn a_black_picture_hides_the_view() {
    let mut cx = Context::seeded(1);
    for (dark, hidden) in [(0.99, false), (1.0, true), (0.0, false)] {
        cx.darken(dark);
        assert_eq!(handed_off(&mut cx).hidden, hidden, "{dark} dark");
    }
}

#[test]
fn layers_know_where_the_view_was_handed_off_while_it_had_an_area() {
    let mut cx = Context::new(None);
    assert_eq!(cx.view(), None);
    let mut frame = render_thread::Extracted::default();
    let view = Viewport {
        origin: [15, 60],
        size: [600, 450],
    };
    cx.extract(&mut frame, view);
    assert_eq!(cx.view(), Some(view));
    // Like while a tab shows over a dockspace's view, when the dock has the view nowhere.
    let nowhere = Viewport {
        origin: [0, 0],
        size: [0, 0],
    };
    cx.extract(&mut frame, nowhere);
    assert_eq!(cx.view(), None);
}

/// The calls a [`Keeper`] and its ticker record.
#[cfg(feature = "dev")]
type Kept = Arc<Mutex<Vec<&'static str>>>;

/// Records each call of its methods and its ticker's, and holds a queued command for its ticker.
#[cfg(feature = "dev")]
#[derive(Default)]
struct Keeper {
    calls: Kept,
    queued: Vec<u32>,
}

#[cfg(feature = "dev")]
fn call(calls: &Kept, name: &'static str) {
    calls.lock().expect("unpoisoned").push(name);
}

#[cfg(feature = "dev")]
impl Layer for Keeper {
    fn load(&mut self, _: &mut Context) -> Result<()> {
        call(&self.calls, "load");
        Ok(())
    }
    fn attach(&mut self, _: &mut Context) {
        call(&self.calls, "attach");
    }
    fn restored(&mut self, _: &mut Context) {
        call(&self.calls, "restored");
    }
    fn detach(&mut self, _: &mut Context) {
        call(&self.calls, "detach");
    }
    fn ticks(&mut self) -> Option<Ticks> {
        call(&self.calls, "ticks");
        Some(Ticks::new(Keeping {
            calls: Arc::clone(&self.calls),
            queued: std::mem::take(&mut self.queued),
        }))
    }
    fn update(&mut self, _: &mut Context, _: Duration) {
        call(&self.calls, "update");
    }
    fn event(&mut self, _: &mut Context, _: &Event<'_>) -> ControlFlow<()> {
        call(&self.calls, "event");
        ControlFlow::Break(())
    }
}

/// [`Keeper`]'s ticker.
#[cfg(feature = "dev")]
struct Keeping {
    calls: Kept,
    queued: Vec<u32>,
}

#[cfg(feature = "dev")]
impl Ticker for Keeping {
    fn tick(&mut self, _: &mut World, _: Tick) {
        call(&self.calls, "tick");
    }
    fn commands(&mut self) -> Option<&mut dyn Commands> {
        call(&self.calls, "commands");
        Some(&mut self.queued)
    }
    fn swapped(&mut self, _: &World) {
        call(&self.calls, "swapped");
    }
}

/// A development build's stack holds each layer in a `Hot`, which calls the layer's methods. The
/// layer's ticker is in a `Hot` of its own, which calls the ticker's.
///
/// Each `Hot` returns what those methods return. `layers_draw_dev_ui_unless_theirs_is_the_default`
/// checks `dev_ui` through it.
#[cfg(feature = "dev")]
#[test]
fn a_hot_layer_calls_the_layers_own_methods() {
    let mut hot = Hot(Keeper {
        queued: vec![7],
        ..Keeper::default()
    });
    let (mut cx, mut world) = (Context::new(None), World::default());
    hot.load(&mut cx).expect("loaded");
    hot.attach(&mut cx);
    hot.restored(&mut cx);
    let mut ticks = hot.ticks().expect("a ticker");
    ticks.swapped(&world);
    ticks.tick(&mut world, Tick { number: 0 });
    let queued = ticks.commands().map(|commands| commands.len());
    hot.update(&mut cx, Duration::ZERO);
    let handled = hot.event(&mut cx, &Event::CursorEntered);
    hot.detach(&mut cx);
    assert_eq!((queued, handled), (Some(1), ControlFlow::Break(())));
    let calls = [
        "load", "attach", "restored", "ticks", "swapped", "tick", "commands", "update", "event",
        "detach",
    ];
    assert_eq!(*hot.0.calls.lock().expect("unpoisoned"), calls);
}

/// Counts calls of its `restored`. Its ticker holds a queue of commands, which its tick leaves.
#[cfg(feature = "dev")]
struct Restorable {
    restored: Rc<std::cell::Cell<u32>>,
}

#[cfg(feature = "dev")]
impl Layer for Restorable {
    fn restored(&mut self, _: &mut Context) {
        self.restored.set(self.restored.get() + 1);
    }
    fn ticks(&mut self) -> Option<Ticks> {
        Some(applying(Vec::<u32>::new(), |_, _, _| {}))
    }
}

/// A queue of edits, which its layer logs.
#[cfg(feature = "dev")]
#[derive(Default)]
struct Edits(Vec<u32>);

#[cfg(feature = "dev")]
impl Commands for Edits {
    fn len(&self) -> usize {
        self.0.len()
    }
    fn value(&self, i: usize) -> Value {
        self.0[i].to_value()
    }
    fn push(&mut self, value: &Value) -> Result<()> {
        self.0.push(u32::from_value(value)?);
        Ok(())
    }
    fn edits(&self) -> bool {
        true
    }
    fn clear(&mut self) {
        self.0.clear();
    }
}

/// Its ticker queues edits, which its tick leaves.
#[cfg(feature = "dev")]
struct Editor;

#[cfg(feature = "dev")]
impl Layer for Editor {
    fn ticks(&mut self) -> Option<Ticks> {
        Some(applying(Edits::default(), |_, _, _| {}))
    }
}

/// `play` sets the world as edited aside while a copy plays with edits of its own.
///
/// The world as edited is set aside with its ticks, scene files and authors' edits. `stop`:
///
/// - restores that world with them;
/// - refills each layer's queue as it was at `play`, except a queue of edits, which it empties;
/// - has each layer pick up from the world once;
/// - returns the world's ticks.
///
/// A second `play` then starts alike. With no world held, `stop` changes nothing. A recorded run
/// refuses `stop`.
#[cfg(feature = "dev")]
#[test]
fn stop_brings_back_the_world_as_edited_that_play_held() {
    let restored = Rc::default();
    let mut stack = Stack::default();
    stack.push_layer(Restorable {
        restored: Rc::clone(&restored),
    });
    stack.push_layer(Editor);
    let mut cx = Context::seeded(1);
    let hero = cx.world_mut().spawn(Transform::IDENTITY);
    let file = SceneFile::new(
        "scenes/a.ron".into(),
        "scenes/a.ron".to_owned(),
        "(entities: {})\n".to_owned(),
    );
    cx.scene.scenes.loaded(file.clone());
    stack.attach(&mut cx).expect("loaded");
    let id = cx.world().id(hero).expect("alive");
    let set = |x: f32| Edit::Apply {
        author: "test".to_owned(),
        operations: vec![crate::ecs::Operation::Set {
            entity: id,
            component: "Transform".into(),
            path: "translation.x".to_owned(),
            value: Value::F64(f64::from(x)),
        }],
    };
    let queued = |stack: &mut Stack| stack.commands_of(0).expect("a queue").len();
    cx.apply_edit(set(1.0)).expect("set");
    let queue = stack.commands_of(0).expect("a queue");
    queue.push(&Value::UInt(7)).expect("queued");
    let edits = stack.commands_of(1).expect("a queue");
    edits.push(&Value::UInt(5)).expect("queued");
    assert_eq!(stack.stop(&mut cx), None, "nothing held");
    assert_eq!((queued(&mut stack), restored.get()), (1, 0));
    let (edited, hash) = (cx.world().serial(), cx.world().hash());
    stack.play(&mut cx, 40);
    let held = cx.dev.edited.as_ref().expect("the world as edited, held");
    assert_eq!((held.world.serial(), held.ticks), (edited, 40));
    assert_eq!(held.scenes, std::slice::from_ref(&file));
    assert_ne!(cx.world().serial(), edited, "a copy plays");
    let logs = cx.scene.authors.logs(cx.world());
    let copied: Vec<usize> = logs.map(|(_, log)| log.edits().count()).collect();
    assert_eq!(copied, [1], "a copy of the log, for the copy");
    // The copy's tick takes the queue, and play queues another command.
    let queue = stack.commands_of(0).expect("a queue");
    assert_eq!(queue.len(), 1, "the copy's first tick applies it");
    queue.clear();
    queue.push(&Value::UInt(9)).expect("queued");
    cx.apply_edit(set(2.0)).expect("set in the copy");
    cx.scene.scenes.files.clear();
    assert_eq!(stack.stop(&mut cx), Some(40));
    assert!(cx.dev.edited.is_none());
    assert_eq!((cx.world().serial(), cx.world().hash()), (edited, hash));
    assert_eq!(cx.scene.scenes.files, [file]);
    let logs = cx.scene.authors.logs(cx.world());
    let edits: Vec<usize> = logs.map(|(_, log)| log.edits().count()).collect();
    assert_eq!(edits, [1], "the edit made before `play` alone");
    assert_eq!(restored.get(), 1);
    let queue = stack.commands_of(0).expect("a queue");
    let again: Vec<Value> = (0..queue.len()).map(|i| queue.value(i)).collect();
    assert_eq!(again, [Value::UInt(7)], "as at `play`");
    assert_eq!(stack.commands_of(1).map(|edits| edits.len()), Some(0));
    stack.play(&mut cx, 40);
    assert_eq!(
        queued(&mut stack),
        1,
        "the second copy's first tick applies it too"
    );
    assert_eq!(stack.stop(&mut cx), Some(40));
    assert_eq!(stack.refuses_stop(), None);
    let dir = crate::dirs::tests::Scratch::new("stop-recorded");
    std::fs::create_dir_all(&dir.0).expect("a directory");
    let recorder = Recorder::create(&dir.0.join("run.recording"), "Tested");
    stack.record(recorder.expect("created"));
    assert!(stack.refuses_stop().is_some());
}

/// A restart in place keeps what the layers queued for the next tick of the world as edited.
///
/// A stopped run keeps the queued commands in its layers' queues. A playing copy keeps them with
/// the world as edited, and gives them again at `stop`. A layer the app no longer has loses its
/// own queue, with a warning.
#[cfg(feature = "dev")]
#[test]
fn a_restart_keeps_what_the_layers_queued_for_the_world_as_edited() {
    use crate::snapshot::{self, Run, Snapshot};

    let stacked = || {
        let mut stack = Stack::default();
        stack.push_layer(Restorable {
            restored: Rc::default(),
        });
        stack
    };
    let mut stack = stacked();
    let mut cx = Context::seeded(1);
    stack.attach(&mut cx).expect("loaded");
    let queue = stack.commands_of(0).expect("a queue");
    queue.push(&Value::UInt(7)).expect("queued");
    let none = scene_files::Open::default();
    let write = |cx: &Context, run: &Run, queued: &[(&str, Vec<Value>)]| {
        let of = snapshot::Of {
            world: cx.world(),
            scenes: &[],
            cached: &[],
            open: &none,
            scripts: &[],
            mods: &[],
            seen: None,
            took: false,
            sent: false,
            exposure: None,
        };
        let layers = ["Restorable"];
        let playback = snapshot::Playback {
            queued,
            ..snapshot::Playback::default()
        };
        let text = snapshot::write_paused(&of, run, playback, "Tested", &layers, 0);
        let snapshot = Snapshot::parse(text.expect("written"), "kept".to_owned(), "Tested");
        snapshot.expect("read")
    };
    let restored = |snapshot: &Snapshot| {
        let (mut stack, mut cx) = (stacked(), Context::seeded(2));
        (stack.restore(&mut cx, snapshot, true)).expect("restored");
        (stack, cx)
    };
    let queued_of = |stack: &mut Stack| {
        let queue = stack.commands_of(0).expect("a queue");
        (0..queue.len()).map(|i| queue.value(i)).collect::<Vec<_>>()
    };
    let queued = stack.queued();
    let stopped = write(&cx, &Run::Stopped, &stack.queued_by_name(&queued));
    let (mut again, _) = restored(&stopped);
    assert_eq!(queued_of(&mut again), [Value::UInt(7)], "a stopped run's");
    stack.play(&mut cx, 0);
    let queue = stack.commands_of(0).expect("a queue");
    queue.clear();
    let edited = cx.dev.edited.as_ref().expect("held");
    let held = Run::Held {
        world: Box::new(edited.world.clone()),
        scenes: Vec::new(),
        open: scene_files::Open::default(),
        ticks: 0,
    };
    let holding = write(&cx, &held, &stack.queued_by_name(&edited.queued));
    let (mut again, mut restored_cx) = restored(&holding);
    assert!(
        queued_of(&mut again).is_empty(),
        "the copy's own, taken by its tick"
    );
    assert_eq!(again.stop(&mut restored_cx), Some(0));
    assert_eq!(
        queued_of(&mut again),
        [Value::UInt(7)],
        "the world as edited's"
    );
    let logged = crate::testing::logged();
    let gone = write(&cx, &Run::Stopped, &[("Gone", vec![Value::UInt(1)])]);
    let (mut again, _) = restored(&gone);
    assert!(queued_of(&mut again).is_empty());
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(
        codes.iter().any(|code| code == "snapshot.queue_refused"),
        "{codes:?}"
    );
}

/// Without a window, as in headless runs and tests, a file dialog shows nothing, so it picks
/// nothing and pauses no frames.
#[cfg(feature = "dev")]
#[test]
fn a_file_dialog_without_a_window_picks_nothing() {
    let mut cx = Context::seeded(0);
    let dialog = crate::dialog::FileDialog {
        title: "Save the scene as",
        picks: crate::dialog::Picks::Save,
        filter: Some(("Scenes", &["ron"])),
        directory: Some(Path::new("scenes")),
        file_name: Some("grid.ron"),
    };
    assert_eq!(cx.pick_file(&dialog), None);
    assert!(!cx.frame.paused);
}

/// A run without a window takes its client's scale while the client says one, and 1 otherwise.
#[cfg(feature = "dev")]
#[test]
fn a_run_without_a_window_takes_its_clients_scale() {
    let mut cx = Context::seeded(1);
    assert_eq!(cx.scale(), 1.0);
    cx.set_client_scale(Some(2.0));
    assert_eq!(cx.scale(), 2.0);
    cx.set_client_scale(None);
    assert_eq!(cx.scale(), 1.0);
}

/// A layer's `try_attach` that fails fails the run like `Context::fail`, logging its code. The
/// layers above still attach, and a layer that writes `attach` attaches through the default.
#[test]
fn a_failed_try_attach_fails_the_run_and_the_layers_above_still_attach() {
    struct Failing;

    impl Layer for Failing {
        fn try_attach(&mut self, cx: &mut Context) -> Result<()> {
            cx.world_mut().spawn(crate::Transform::IDENTITY);
            Err(Error::new(GAME_NO_START, "no start scene"))
        }
    }

    struct Above;

    impl Layer for Above {
        fn attach(&mut self, cx: &mut Context) {
            cx.world_mut().spawn(crate::Transform::IDENTITY);
        }
    }

    let logged = crate::testing::logged();
    let mut stack = Stack::default();
    stack.push_layer(Failing);
    stack.push_layer(Above);
    let mut cx = Context::seeded(0);
    stack.attach(&mut cx).expect("loaded");
    assert!(cx.exiting() && cx.run.failed);
    let attached = cx.world().query::<&crate::Transform>().count();
    assert_eq!(attached, 2, "both attached");
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(
        codes.iter().any(|code| code == "game.no_start"),
        "{codes:?}"
    );
}

/// A frame draws a [`Parallax`](crate::Parallax) layer shifted as its camera sees it, or as a
/// viewpoint a layer sets sees it.
#[test]
fn a_frame_scrolls_parallax_layers_by_its_view() {
    let drawn_at = |frame: &Extracted, id: u64, x: f32, y: f32| {
        let mut expected = Draws::default();
        expected.draw_scene();
        let at = Mat4::from_translation(Vec3::new(x, y, 0.0));
        expected.extend_sprites(std::iter::once((at, Sprite::default(), id)));
        frame.draws == expected
    };
    let mut cx = Context::seeded(1);
    let layer = crate::Parallax {
        anchor: Vec2::new(2.0, 0.0),
        ..crate::Parallax::default()
    };
    let at = Transform::from_translation(DVec3::new(2.0, 0.0, 0.0));
    let entity = cx.world_mut().spawn((at, Sprite::default(), layer));
    let id = cx.world().id(entity).expect("alive").get();
    assert!(drawn_at(&handed_off(&mut cx), id, 2.0, 0.0), "no view");
    let camera = Camera {
        projection: Projection::Orthographic {
            height: 1.0,
            near: -1.0,
            far: 1.0,
        },
        primary: true,
    };
    let seen_from = Transform::from_translation(DVec3::new(10.0, 4.0, 0.0));
    cx.world_mut().spawn((seen_from, camera));
    assert!(
        drawn_at(&handed_off(&mut cx), id, 6.0, 2.0),
        "half the camera's way"
    );
    cx.set_viewpoint(Viewpoint {
        position: DVec3::new(-6.0, 0.0, 1.0),
        ..Viewpoint::default()
    });
    assert!(
        drawn_at(&handed_off(&mut cx), id, -2.0, 0.0),
        "the set viewpoint's"
    );
}

/// A development build reads a baked sheet's `.sheet` beside its colors and loads the maps it
/// names. A description that doesn't read leaves a plain texture, and a missing map a sheet
/// without it.
#[cfg(feature = "dev")]
#[test]
fn a_baked_sheets_description_loads_with_its_colors() {
    let dir = crate::dirs::tests::Scratch::new("sheet-loads");
    std::fs::create_dir_all(&dir.0).unwrap();
    let pixel =
        crate::image::tests::png(png::ColorType::Rgba, png::BitDepth::Eight, 1, &[9; 4], None);
    let sheet = gg_api::Sheet {
        look: Some("oblique".into()),
        models: vec!["cliff".into()],
        maps: ["color", "normal", "surface"].map(String::from).to_vec(),
        size: [68, 132],
        cell: [64, 128],
        gutter: 2,
        columns: 1,
        directions: 1,
        front: gg_api::Sheet::AS_MADE,
        tile: Some(1.0),
        pixels_per_metre: 64.0,
        y_scale: std::f32::consts::SQRT_2,
        span: 1.0,
        pivot: [0.0, -0.25],
        camera: [0.382_683_4, 0.0, 0.0, 0.923_879_5],
        glow: 0.0,
        relief: None,
        repeats: None,
        crisp: false,
        clips: Vec::new(),
        packed: None,
    };
    for file in ["cliff.png", "cliff.normal.png", "bad.png", "plain.png"] {
        std::fs::write(dir.0.join(file), &pixel).unwrap();
    }
    std::fs::write(dir.0.join("cliff.sheet"), sheet.text()).unwrap();
    std::fs::write(dir.0.join("bad.sheet"), "(").unwrap();
    let mut cx = Context::seeded(1);
    cx.project.root = Some(dir.0.clone());

    let cliff = cx.add_texture("cliff", "cliff.png").expect("loads");
    let described = cx.project.assets.sheet(cliff).expect("described");
    assert_eq!(described.cells.tiles, [1.0, 2.0]);
    let normal = described.normal.expect("its normal map");
    assert_eq!(cx.project.assets.path(normal), Some("cliff.normal.png"));
    assert_eq!(described.surface, None, "its surface map is missing");
    let shown =
        crate::WorldAnimation::baked(cx.world(), cliff, "cliff").expect("a model by its name");
    assert_eq!(shown.sprite.normal_map, Some(normal));
    assert_eq!(shown.transform.scale, crate::math::Vec3::new(1.0, 2.0, 1.0));
    for plain in ["bad.png", "plain.png"] {
        let texture = cx.add_texture(plain, plain).expect("loads");
        assert_eq!(cx.project.assets.sheet(texture), None, "{plain}");
    }
    // An invalid dev `.sheet` (gutter overflow, zero columns, bad tile) and an oversized one are
    // refused and fall back to plain textures.
    let bad_gutter = gg_api::Sheet {
        gutter: u32::MAX,
        ..sheet.clone()
    };
    let zero_cols = gg_api::Sheet {
        columns: 0,
        ..sheet.clone()
    };
    let neg_tile = gg_api::Sheet {
        tile: Some(-1.0),
        ..sheet.clone()
    };
    for file in [
        "overflow.png",
        "zero-cols.png",
        "neg-tile.png",
        "oversized.png",
    ] {
        std::fs::write(dir.0.join(file), &pixel).unwrap();
    }
    std::fs::write(dir.0.join("overflow.sheet"), bad_gutter.text()).unwrap();
    std::fs::write(dir.0.join("zero-cols.sheet"), zero_cols.text()).unwrap();
    std::fs::write(dir.0.join("neg-tile.sheet"), neg_tile.text()).unwrap();
    std::fs::write(
        dir.0.join("oversized.sheet"),
        vec![b' '; gg_api::Sheet::MOST_BYTES as usize + 1],
    )
    .unwrap();
    for plain in [
        "overflow.png",
        "zero-cols.png",
        "neg-tile.png",
        "oversized.png",
    ] {
        let texture = cx.add_texture(plain, plain).expect("loads");
        assert_eq!(cx.project.assets.sheet(texture), None, "{plain}");
    }
}

/// A trimmed sheet's textures draw by its layout, a shadow map's too, and count as the even sheet's
/// size, which they keep as the sheet is baked again and trimmed otherwise. One whose colors aren't the
/// size its description says is a plain texture.
#[cfg(feature = "dev")]
#[test]
fn a_trimmed_sheet_counts_as_the_even_one() {
    let dir = crate::dirs::tests::Scratch::new("sheet-trimmed");
    std::fs::create_dir_all(&dir.0).unwrap();
    let write = |file: &str, size: [u32; 2]| {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, size[0], size[1]);
        encoder.set_color(png::ColorType::Rgba);
        let mut writer = encoder.write_header().unwrap();
        let pixels = vec![200; (size[0] * size[1] * 4) as usize];
        writer.write_image_data(&pixels).unwrap();
        writer.finish().unwrap();
        std::fs::write(dir.0.join(file), bytes).unwrap();
    };
    let sheet = |size, cells| gg_api::Sheet {
        look: None,
        models: vec!["hop".into(), "fall".into()],
        maps: ["color", "shadow"].map(String::from).to_vec(),
        size: [72, 36],
        cell: [32, 32],
        gutter: 2,
        columns: 2,
        directions: 1,
        front: gg_api::Sheet::AS_MADE,
        tile: None,
        pixels_per_metre: 16.0,
        y_scale: 1.0,
        span: 2.0,
        pivot: [0.0; 2],
        camera: [0.0, 0.0, 0.0, 1.0],
        glow: 0.0,
        relief: None,
        repeats: None,
        crisp: false,
        clips: Vec::new(),
        packed: Some(gg_api::Packed { size, cells }),
    };
    let first = sheet([16, 12], vec![[8, 9, 10, 8, 1, 1], [0; 6]]);
    write("hero.png", [16, 12]);
    write("hero.shadow.png", [16, 12]);
    write("torn.png", [20, 12]);
    for name in ["hero", "torn"] {
        std::fs::write(dir.0.join(name).with_extension("sheet"), first.text()).unwrap();
    }
    let mut cx = Context::seeded(1);
    cx.project.root = Some(dir.0.clone());
    let layout = |cx: &Context, texture| cx.project.assets.packed().0.get(texture).cloned();

    let shadow = cx.add_texture("shadow", "hero.shadow.png").expect("loads");
    let hero = cx.add_texture("hero", "hero.png").expect("loads");
    let was = layout(&cx, hero).expect("it's trimmed");
    assert_eq!(layout(&cx, shadow).as_ref(), Some(&was));
    let described = cx.project.assets.sheet(hero).expect("described");
    assert_eq!(described.cells.size, [72, 36]);
    for file in ["hero.png", "hero.shadow.png"] {
        let cut = cx.add_sprite_sheet("hero", file, [36, 36]).expect("fits");
        assert_eq!(cut.size, [72, 36], "{file}");
    }

    let again = sheet([24, 20], vec![[8, 9, 10, 8, 1, 1], [4, 4, 20, 6, 1, 12]]);
    let mut reload = |texture, file: &str| {
        let path = dir.0.join(file);
        let image = crate::image::load_image(file, &path, &package::Files::default()).unwrap();
        let image = crate::image::decode_texture(file, &path, image).unwrap();
        let read = ReadTexture::of(file, &path, image, None);
        read.map(|read| cx.reload_texture(texture, &path, read))
    };
    std::fs::write(dir.0.join("hero.sheet"), again.text()).unwrap();
    reload(hero, "hero.png").expect_err("colors that the description doesn't pack yet");
    for (texture, file) in [(hero, "hero.png"), (shadow, "hero.shadow.png")] {
        write(file, [24, 20]);
        reload(texture, file).expect("they agree");
    }
    let now = layout(&cx, hero).expect("it's trimmed");
    assert_eq!(layout(&cx, shadow).as_ref(), Some(&now));
    assert_ne!(now, was, "a sheet cut into cells takes its new layout");
    let cut = cx
        .add_sprite_sheet("hero", "hero.png", [36, 36])
        .expect("fits");
    assert_eq!((cut.texture, cut.size), (hero, [72, 36]));

    let torn = cx.add_texture("torn", "torn.png").expect("loads");
    assert_eq!(cx.project.assets.sheet(torn), None);
    assert_eq!(layout(&cx, torn), None);
}

/// Baked sheets load with alpha-weighted mipmaps, `.normal.png` and `.surface.png` load as UNORM
/// maps (with the surface map paired to its sibling normal map), and hot-reloading either keeps its
/// map kind without panicking.
#[cfg(feature = "dev")]
#[test]
fn baked_sheets_and_sprite_maps_load_as_unorm_maps_and_reload_cleanly() {
    let dir = crate::dirs::tests::Scratch::new("sprite-maps");
    std::fs::create_dir_all(&dir.0).unwrap();
    let rgba = (png::ColorType::Rgba, png::BitDepth::Eight);
    let color = crate::image::tests::png(rgba.0, rgba.1, 4, &[200; 16], None);
    let [left, right] = [[191, 128, 255, 255], [64, 128, 255, 255]];
    let normal_bytes = [left, right, right, left].concat();
    let normal_png = crate::image::tests::png(rgba.0, rgba.1, 4, &normal_bytes, None);
    let surface_png =
        crate::image::tests::png(rgba.0, rgba.1, 4, &[255, 51, 0, 255].repeat(4), None);
    std::fs::write(dir.0.join("tile.png"), &color).unwrap();
    std::fs::write(dir.0.join("tile.normal.png"), &normal_png).unwrap();
    std::fs::write(dir.0.join("tile.surface.png"), &surface_png).unwrap();
    std::fs::write(dir.0.join("plain.png"), &color).unwrap();
    let sheet = gg_api::Sheet {
        look: Some("ortho".to_owned()),
        models: vec!["tile".to_owned()],
        maps: ["color", "normal", "surface"].map(String::from).to_vec(),
        size: [4, 1],
        cell: [4, 1],
        gutter: 0,
        columns: 1,
        directions: 1,
        front: gg_api::Sheet::AS_MADE,
        tile: Some(1.0),
        pixels_per_metre: 4.0,
        y_scale: 1.0,
        span: 1.0,
        pivot: [0.0, 0.0],
        camera: [0.0, 0.0, 0.0, 1.0],
        glow: 0.0,
        relief: None,
        repeats: None,
        crisp: false,
        clips: Vec::new(),
        packed: None,
    };
    std::fs::write(dir.0.join("tile.sheet"), sheet.text()).unwrap();

    let mut cx = Context::seeded(1);
    cx.project.root = Some(dir.0.clone());

    let uncompressed = crate::image::Image {
        size: [4, 1],
        pixels: Vec::new(),
        format: crate::image::Format::Rgba8,
    };
    assert_eq!(
        cx.texture_texels(&dir.0.join("tile.png")),
        gg_renderer::Texels::Color(gg_renderer::Mipmaps::AlphaWeighted)
    );
    assert_eq!(
        cx.texture_texels(&dir.0.join("plain.png")),
        gg_renderer::Texels::Color(gg_renderer::Mipmaps::None)
    );
    let normal_path = dir.0.join("tile.normal.png");
    assert_eq!(
        cx.texture_texels(&normal_path),
        gg_renderer::Texels::Map(gg_renderer::Map::Normal)
    );
    assert!(cx.paired_normals(&normal_path, &uncompressed).is_none());
    let surface_path = dir.0.join("tile.surface.png");
    assert_eq!(
        cx.texture_texels(&surface_path),
        gg_renderer::Texels::Map(gg_renderer::Map::MetallicRoughness)
    );
    assert!(
        cx.paired_normals(&surface_path, &uncompressed).is_some(),
        "surface map pairs with sibling normal map"
    );

    let tile = cx.add_texture("tile", "tile.png").expect("loads");
    // Cut into cells first, it's the same texture, described the same.
    let mut cut = Context::seeded(1).root(dir.0.clone());
    let sheet = cut.add_sprite_sheet("tile", "tile.png", [2, 1]);
    let sheet = sheet.expect("a sprite sheet").texture;
    assert_eq!(
        cut.project.assets.sheet(sheet),
        cx.project.assets.sheet(tile)
    );
    assert_eq!(cut.add_texture("tile", "tile.png").expect("loads"), sheet);
    let described = cx.project.assets.sheet(tile).expect("described");
    let normal = described.normal.expect("normal map");
    let surface = described.surface.expect("surface map");

    // Hot-reloading both maps keeps their UNORM map kind and doesn't panic in `Textures::replace`.
    let decoded_normal = crate::image::Image {
        size: [4, 1],
        pixels: normal_bytes,
        format: crate::image::Format::Rgba8,
    };
    let decoded_surface = crate::image::Image {
        size: [4, 1],
        pixels: [255, 51, 0, 255].repeat(4),
        format: crate::image::Format::Rgba8,
    };
    for (map, file, image) in [
        (normal, "tile.normal.png", decoded_normal),
        (surface, "tile.surface.png", decoded_surface),
    ] {
        let path = dir.0.join(file);
        let read = ReadTexture::of(file, &path, image, None).expect("read");
        let holds = gg_renderer::Texels::MapLevels(crate::sheet::map_kind(&path).expect("a map"));
        assert_eq!(
            read.texels, holds,
            "its levels are made before the main thread takes it"
        );
        cx.reload_texture(map, &path, read);
    }
}

/// Baked sheets in a cooked `.ggpk` load mipmapped BC7 sRGB colors, BC5 normal maps, BC7 UNORM
/// surface maps, and `exact` RGBA8 UNORM maps, while mismatched cooked formats are refused.
#[test]
fn baked_sheet_loads_cooked_maps_from_package() {
    use crate::image::Compressed;
    use crate::image::tests::ktx2;
    use crate::package::{Files, Kind, Package, Writer};
    use crate::sheet::SheetCells;
    use gg_renderer::{Map, Texels};

    let dir = crate::dirs::tests::Scratch::new("cooked-sprite-maps");
    std::fs::create_dir_all(&dir.0).unwrap();
    let pkg_path = dir.0.join("game.ggpk");
    let mut writer = Writer::new("assets", None, None);

    let levels = [vec![1; 16], vec![2; 16], vec![3; 16]];
    let maps = ["color", "normal", "surface"].map(String::from);
    let cells = SheetCells::from_parts(
        [[4, 4], [4, 4]],
        (0, 1),
        (Some(1.0), 1.0),
        [0.0, 0.0],
        &maps,
    )
    .cooked();

    // Compressed baked sheet: BC7 sRGB colors + BC5 normal + BC7 UNORM surface.
    writer
        .add("textures/tile.sheet", None, Kind::Sheet, cells.clone())
        .unwrap();
    writer
        .add(
            "textures/tile.png",
            None,
            Kind::Texture,
            ktx2(Compressed::Bc7Srgb.vulkan(), [4, 4], &levels, true),
        )
        .unwrap();
    writer
        .add(
            "textures/tile.normal.png",
            None,
            Kind::Texture,
            ktx2(Compressed::Bc5.vulkan(), [4, 4], &levels, true),
        )
        .unwrap();
    writer
        .add(
            "textures/tile.surface.png",
            None,
            Kind::Texture,
            ktx2(Compressed::Bc7Unorm.vulkan(), [4, 4], &levels, true),
        )
        .unwrap();

    // Exact baked sheet: RGBA8 sRGB colors + RGBA8 UNORM normal and surface maps.
    let rgba8_unorm = 37;
    let rgba8_srgb = 43;
    let rgba = [vec![128; 4 * 4 * 4]];
    writer
        .add("textures/exact.sheet", None, Kind::Sheet, cells)
        .unwrap();
    writer
        .add(
            "textures/exact.png",
            None,
            Kind::Texture,
            ktx2(rgba8_srgb, [4, 4], &rgba, true),
        )
        .unwrap();
    writer
        .add(
            "textures/exact.normal.png",
            None,
            Kind::Texture,
            ktx2(rgba8_unorm, [4, 4], &rgba, true),
        )
        .unwrap();
    writer
        .add(
            "textures/exact.surface.png",
            None,
            Kind::Texture,
            ktx2(rgba8_unorm, [4, 4], &rgba, true),
        )
        .unwrap();

    // Mismatched formats must still be refused.
    for (path, format) in [
        ("textures/bad_color_bc5.png", Compressed::Bc5.vulkan()),
        (
            "textures/bad_color_unorm.png",
            Compressed::Bc7Unorm.vulkan(),
        ),
        (
            "textures/bad_normal.normal.png",
            Compressed::Bc7Srgb.vulkan(),
        ),
        (
            "textures/bad_surface_bc5.surface.png",
            Compressed::Bc5.vulkan(),
        ),
        (
            "textures/bad_surface_srgb.surface.png",
            Compressed::Bc7Srgb.vulkan(),
        ),
    ] {
        writer
            .add(
                path,
                None,
                Kind::Texture,
                ktx2(format, [4, 4], &levels, true),
            )
            .unwrap();
    }

    writer.write(&pkg_path).unwrap();
    let package = Package::open(&pkg_path).unwrap();
    let mut cx = Context::seeded(1);
    cx.project.root = Some(dir.0.clone());
    cx.project.files = Files::package(Arc::new(package), dir.0.clone());

    let tile = cx
        .add_texture("tile", "textures/tile.png")
        .expect("cooked sheet loads");
    let described = cx.project.assets.sheet(tile).expect("sheet described");
    assert!(
        described.normal.is_some(),
        "cooked BC5 normal map loads with baked sheet"
    );
    assert!(
        described.surface.is_some(),
        "cooked BC7 UNORM surface map loads with baked sheet"
    );

    let normal_img = image::load_image(
        "normal",
        &dir.0.join("textures/tile.normal.png"),
        &cx.project.files,
    )
    .expect("BC5 normal reads");
    assert_eq!(
        normal_img.texels(Texels::Map(Map::Normal)),
        Texels::CompressedMap {
            map: Map::Normal,
            bc5: true,
            mipmapped: true,
        }
    );
    let surface_img = image::load_image(
        "surface",
        &dir.0.join("textures/tile.surface.png"),
        &cx.project.files,
    )
    .expect("BC7 UNORM surface reads");
    assert_eq!(
        surface_img.texels(Texels::Map(Map::MetallicRoughness)),
        Texels::CompressedMap {
            map: Map::MetallicRoughness,
            bc5: false,
            mipmapped: true,
        }
    );
    assert!(
        cx.paired_normals(&dir.0.join("textures/tile.surface.png"), &surface_img)
            .is_none(),
        "cooked compressed surface maps skip redundant sibling normal reads"
    );

    let exact = cx
        .add_texture("exact", "textures/exact.png")
        .expect("exact cooked sheet loads");
    let described = cx
        .project
        .assets
        .sheet(exact)
        .expect("exact sheet described");
    assert!(described.normal.is_some(), "exact UNORM normal map loads");
    assert!(described.surface.is_some(), "exact UNORM surface map loads");
    let exact_surface = image::load_image(
        "exact surface",
        &dir.0.join("textures/exact.surface.png"),
        &cx.project.files,
    )
    .expect("exact UNORM surface reads");
    assert!(
        cx.paired_normals(&dir.0.join("textures/exact.surface.png"), &exact_surface)
            .is_some(),
        "exact uncompressed surface map pairs with sibling exact normal map"
    );

    for path in [
        "textures/bad_color_bc5.png",
        "textures/bad_color_unorm.png",
        "textures/bad_normal.normal.png",
        "textures/bad_surface_bc5.surface.png",
        "textures/bad_surface_srgb.surface.png",
    ] {
        let error = cx
            .add_texture(path, path)
            .expect_err(&format!("{path} must be refused"));
        assert_eq!(error.code(), crate::codes::ASSET_BAD_TEXTURE, "{path}");
    }
}

#[test]
fn package_shader_exceeding_cap_is_refused() {
    let dir = crate::dirs::tests::Scratch::new("shader-cap");
    std::fs::create_dir_all(&dir.0).unwrap();
    let pkg_path = dir.0.join("game.ggpk");
    let mut writer = crate::package::Writer::new("assets", None, None);
    // 16 MiB + 4 bytes of zeros compresses to ~1 KiB in zstd, exercising the package read cap
    // without allocating a huge file on disk.
    writer
        .add(
            "shaders/huge.slang",
            None,
            crate::package::Kind::Shader,
            vec![0u8; (16 << 20) + 4],
        )
        .unwrap();
    writer.write(&pkg_path).unwrap();
    let package = crate::package::Package::open(&pkg_path).unwrap();
    let mut cx = Context::seeded(1);
    cx.project.root = Some(dir.0.clone());
    cx.project.files = crate::package::Files::package(Arc::new(package), dir.0.clone());
    let error = cx
        .add_shader::<gg_renderer::ModelVertex, ()>("huge", "shaders/huge.slang", Blend::Opaque)
        .expect_err("oversized packaged shader refused");
    assert_eq!(error.code(), gg_renderer::codes::RENDERER_BAD_SHADER);
    assert!(
        format!("{error:#}").contains("past the 16777216-byte limit"),
        "expected cap refusal, got: {error:#}"
    );
}

/// `Stack::drop_layers` drops pre-patch component and resource instances held by both
/// `TickThread::stand_in` and `SyncTest::world`, and keeps the tick thread usable afterwards
/// whether `draws` is enabled or not.
#[cfg(feature = "dev")]
#[test]
fn drop_layers_drops_worlds_held_by_tick_thread_and_sync_test() {
    #[derive(Clone, crate::Component)]
    #[reflect(opaque)]
    struct HeldComponent {
        _token: Arc<()>,
    }

    #[derive(Clone)]
    struct HeldResource {
        _token: Arc<()>,
    }

    struct Noop;

    impl Layer for Noop {
        fn ticks(&mut self) -> Option<Ticks> {
            Some(Ticks::new(Self))
        }
    }

    impl Ticker for Noop {
        fn tick(&mut self, _: &mut World, _: Tick) {}
    }

    for draws in [true, false] {
        let comp_token = Arc::new(());
        let res_token = Arc::new(());
        let mut stack = Stack::default();
        stack.push_layer(Noop);
        stack.sync_test();
        stack.tick_away(draws).expect("tick thread started");

        let mut cx = Context::seeded(1);
        let comp = HeldComponent {
            _token: Arc::clone(&comp_token),
        };
        cx.world_mut().spawn(comp);
        let res = HeldResource {
            _token: Arc::clone(&res_token),
        };
        cx.world_mut().insert_resource(res);
        stack.attach(&mut cx).expect("attached");

        let mut stepper = crate::main_loop::Stepper::default();
        let ran = stepper.step_batch(Tick::DT, |first, most, _| {
            stack.run_ticks(&mut cx, first, most, false, None, Instant::now(), 0.0)
        });
        if draws {
            assert_eq!(ran, 0);
            stack.collect(&mut cx, &mut stepper);
        } else {
            assert_eq!(ran, 1);
        }
        assert_eq!(stepper.ticks, 1);

        // Drop the context's world as `Restart::tear_down` does; only SyncTest (and stand_in when
        // `draws`) still hold copies.
        stack.detach_to_restart(&mut cx);
        drop(cx);
        let expected = if draws { 3 } else { 2 };
        assert_eq!(
            Arc::strong_count(&comp_token),
            expected,
            "draws={draws}: pre-teardown component copies"
        );
        assert_eq!(
            Arc::strong_count(&res_token),
            expected,
            "draws={draws}: pre-teardown resource copies"
        );

        stack.drop_layers();
        assert_eq!(
            Arc::strong_count(&comp_token),
            1,
            "draws={draws}: stand_in and sync_test dropped component"
        );
        assert_eq!(
            Arc::strong_count(&res_token),
            1,
            "draws={draws}: stand_in and sync_test dropped resource"
        );

        // Both the tick thread (`stand_in` invariant) and SyncTest stay usable after teardown.
        stack.push_layer(Noop);
        let mut cx = Context::seeded(2);
        stack.attach(&mut cx).expect("re-attached");
        let ran = stepper.step_batch(Tick::DT, |first, most, _| {
            stack.run_ticks(&mut cx, first, most, false, None, Instant::now(), 0.0)
        });
        if draws {
            assert_eq!(ran, 0);
            stack.collect(&mut cx, &mut stepper);
        } else {
            assert_eq!(ran, 1);
        }
        assert_eq!(stepper.ticks, 2);
        assert!(!cx.exiting(), "draws={draws}: tick ran");
    }
}

/// Restoring a snapshot taken during Play migrates Luau component schemas in the restored
/// `edited.world` immediately upon `Stack::restore`, before `stop()` is called.
#[cfg(feature = "dev")]
#[test]
fn restore_migrates_luau_component_schemas_in_held_edited_world() {
    use crate::snapshot::{self, Run, Snapshot};

    struct Scripted {
        scripts: crate::Scripts,
        reload_on_restore: Option<String>,
    }

    impl Layer for Scripted {
        fn load(&mut self, cx: &mut Context) -> Result<()> {
            self.scripts.load(cx, "counter.luau")?;
            Ok(())
        }

        fn attach(&mut self, cx: &mut Context) {
            let entity = cx.world_mut().spawn(Transform::IDENTITY);
            cx.world_mut()
                .add_default(entity, "Counter")
                .expect("Counter added");
            cx.world_mut()
                .set_field(entity, "Counter", "a", &Value::F64(42.0))
                .expect("a set");
        }

        fn restored(&mut self, cx: &mut Context) {
            if let Some(text) = self.reload_on_restore.take() {
                cx.apply_edit(Edit::Script {
                    path: "counter.luau".to_owned(),
                    text,
                })
                .expect("reloaded during restore");
            }
        }
    }

    let dir = crate::dirs::tests::Scratch::new("restore-migrates-held");
    std::fs::create_dir_all(&dir.0).expect("dir");
    let script_path = dir.0.join("counter.luau");
    std::fs::write(
        &script_path,
        "local Counter = gg.declare(\"Counter\", { a = 1 })\nreturn Counter\n",
    )
    .expect("v1 written");

    let mut stack = Stack::default();
    stack.push_layer(Scripted {
        scripts: crate::Scripts::new().expect("vm"),
        reload_on_restore: None,
    });
    let mut cx = Context::seeded(1).root(dir.0.clone());
    stack.attach(&mut cx).expect("attached");
    let entity = cx
        .world()
        .entities(Some("Counter"))
        .expect("query")
        .next()
        .expect("entity");
    let id = cx.world().id(entity).expect("id");

    stack.play(&mut cx, 0);
    let script = "counter.luau";
    let changed = "local Counter = gg.declare(\"Counter\", { a = 2 })\nreturn Counter\n";
    stack.offer_script(&mut cx, script.to_owned(), changed.to_owned());
    let before = cx.dev.counts;
    assert_eq!(before.scripts, 1);
    stack.offer_script(&mut cx, script.to_owned(), "local Counter = (".to_owned());
    assert_eq!(
        cx.dev.counts, before,
        "a refused script changed no revision"
    );
    let edited = cx.dev.edited.as_ref().expect("held");
    let held = Run::Held {
        world: Box::new(edited.world.clone()),
        scenes: Vec::new(),
        open: scene_files::Open::default(),
        ticks: 0,
    };
    let none = scene_files::Open::default();
    let applied = cx.script.hosts.applied();
    let of = snapshot::Of {
        world: cx.world(),
        scenes: &[],
        cached: &[],
        open: &none,
        scripts: &applied,
        mods: &[],
        seen: None,
        took: false,
        sent: false,
        exposure: None,
    };
    let text = snapshot::write(&of, &held, "Tested", &["Scripted"], 0).expect("snapshot written");
    let snapshot = Snapshot::parse(text, "kept".to_owned(), "Tested").expect("snapshot parsed");
    crate::restart::Restart::tear_down(&mut stack, &mut cx);

    // Update the script on disk (adding field `b`), and also reload during `Layer::restored`
    // (adding field `c` after `Stack::restore` cloned `loaded` for `restore_held`).
    std::fs::write(
        &script_path,
        "local Counter = gg.declare(\"Counter\", { a = 1, b = 7 })\nreturn Counter\n",
    )
    .expect("v2 written");
    let v3 = "local Counter = gg.declare(\"Counter\", { a = 1, b = 7, c = 9 })\nreturn Counter\n";

    let mut restored_stack = Stack::default();
    restored_stack.push_layer(Scripted {
        scripts: crate::Scripts::new().expect("vm"),
        reload_on_restore: Some(v3.to_owned()),
    });
    stack.take_layers(restored_stack);
    let mut restored_cx = Context::seeded(2).root(dir.0.clone());
    stack
        .restore(&mut restored_cx, &snapshot, true)
        .expect("restored");
    let after = restored_cx.dev.counts;
    assert_eq!(after.scripts, before.scripts + 1);
    assert_eq!(after.edits, before.edits + 1);
    assert_eq!(after.authored, before.authored + 1);

    let held = &restored_cx.dev.edited.as_ref().expect("held").world;
    let at = held.entity(id).expect("entity in held world");
    let field = |name: &str| held.get_field(at, "Counter", name).expect(name);
    assert_eq!(field("a"), Value::F64(42.0));
    assert_eq!(field("b"), Value::F64(7.0));
    assert_eq!(
        field("c"),
        Value::F64(9.0),
        "held edited.world migrated to current Luau schema during restore"
    );
}

/// On a multi-tick batch on the tick thread, side effects queued in tick 0 (audio, asks, rumbles,
/// UI sets) are drained at tick 0's end so `step_rewind` in tick 1 neither drops them when
/// rewinding nor snapshots them into the rewind ring when recording forward.
#[test]
fn multi_tick_batch_drains_side_effects_across_step_rewind() {
    use crate::audio::Bus;
    use crate::game_ui::WorldUi;
    use crate::player_input::PlayerInput;
    use crate::{Rewind, Rumble, WorldRumble, step_rewind};

    struct RewindSideEffects {
        rewind_at: u64,
    }

    impl Layer for RewindSideEffects {
        fn ticks(&mut self) -> Option<Ticks> {
            Some(Ticks::new(Self {
                rewind_at: self.rewind_at,
            }))
        }
    }

    impl Ticker for RewindSideEffects {
        fn tick(&mut self, world: &mut World, tick: Tick) {
            let action = if tick.number == self.rewind_at {
                "Held"
            } else {
                "Idle"
            };
            for rewind in world.query_mut::<&mut Rewind>() {
                rewind.action.clear();
                rewind.action.push_str(action);
            }
            if step_rewind(world) {
                return;
            }
            if tick.number == 0 {
                world.set_volume(Bus::Sounds, 0.25, Duration::ZERO);
                world.set_unsaved(true);
                world.rumble(
                    0,
                    Rumble {
                        low: 0.75,
                        high: 0.5,
                        duration: Duration::from_secs(10),
                    },
                );
                let mut ui = world.set_ui_for(None, "hud");
                ui.focus("b");
                ui.queue();
            }
        }
    }

    let setup = |rewind_at: u64| {
        let mut cx = Context::seeded(1);
        crate::rumble::tests::use_pad(&mut cx, 0);
        let ui = cx
            .add_ui_embedded(
                "hud",
                "ui/hud.ui",
                "column { button a \"A\"; button b \"B\" }",
            )
            .expect("ui added");
        ui.draw(&mut cx);
        ui.focus(&mut cx, "a").expect("focused a");
        ui.draw(&mut cx);
        cx.world_mut().spawn(Rewind {
            action: "Idle".to_owned(),
            ..Rewind::default()
        });
        cx.player.queued.push(PlayerInput::Action {
            player: 0,
            action: "Held".into(),
            value: Vec2::X,
        });
        let mut stack = Stack::default();
        stack.push_layer(RewindSideEffects { rewind_at });
        stack.attach(&mut cx).expect("attached");
        stack.tick_away(false).expect("tick thread started");
        (stack, cx, ui)
    };

    // Case 1: tick 0 records and queues side effects; tick 1 in the SAME batch rewinds to tick 0.
    // Tick 0's side effects must still reach `cx` instead of being overwritten by `step_rewind`.
    {
        let (mut stack, mut cx, ui) = setup(1);
        let ran = stack.run_ticks(&mut cx, 0, 2, false, None, Instant::now(), 0.0);
        assert_eq!(ran, Some((2, false)));
        assert_eq!(cx.volume(Bus::Sounds), 0.25, "audio kept");
        assert!(cx.unsaved(), "ask kept");
        let strengths = cx
            .mix_rumbles(true, Instant::now())
            .map(|shake| shake.map(|(strength, _)| strength));
        assert_eq!(strengths, [Some(0.75), Some(0.5)], "rumble kept");
        ui.draw(&mut cx);
        assert_eq!(ui.focused(&mut cx).as_deref(), Some("b"), "UI kept");
    }

    // Case 2: tick 0 records and queues side effects; tick 1 in the SAME batch records forward.
    // Tick 1's rewind snapshot must NOT capture tick 0's side effects, so rewinding in tick 2
    // must NOT replay them.
    {
        let (mut stack, mut cx, ui) = setup(2);
        let ran = stack.run_ticks(&mut cx, 0, 2, false, None, Instant::now(), 0.0);
        assert_eq!(ran, Some((2, false)));
        // Reset main-thread state after batch 1 applied tick 0's effects.
        cx.set_volume(Bus::Sounds, 1.0, Duration::ZERO);
        cx.set_unsaved(false);
        cx.player.rumbles.stop();
        ui.focus(&mut cx, "a").expect("focused a");
        ui.draw(&mut cx);

        let ran = stack.run_ticks(&mut cx, 2, 1, false, None, Instant::now(), 0.0);
        assert_eq!(ran, Some((1, false)));
        assert_eq!(cx.volume(Bus::Sounds), 1.0, "audio not replayed");
        assert!(!cx.unsaved(), "ask not replayed");
        let strengths = cx
            .mix_rumbles(true, Instant::now())
            .map(|shake| shake.map(|(strength, _)| strength));
        assert_eq!(strengths, [None, None], "rumble not replayed");
        ui.draw(&mut cx);
        assert_eq!(
            ui.focused(&mut cx).as_deref(),
            Some("a"),
            "UI set not snapshotted into rewind ring"
        );
    }
}

/// Frustum-culling every finite local light still emits a zero-intensity directional sentinel so
/// skyless scenes stay lit rather than flipping to full-bright unlit mode, whereas a world with no
/// lights emits an empty list.
#[test]
fn frustum_culled_local_lights_emit_zero_intensity_sentinel_while_unlit_worlds_stay_empty() {
    use gg_core::math::Quat;
    use gg_renderer::RenderLightKind;
    use gg_world::WorldInternal;

    let viewpoint = Viewpoint {
        position: DVec3::ZERO,
        rotation: Quat::IDENTITY,
        projection: Projection::Perspective {
            fov: 1.0,
            near: 0.1,
        },
    };

    // World with zero lights emits an empty light list (unlit mode).
    let mut cx = Context::seeded(1);
    cx.set_viewpoint(viewpoint);
    let empty = handed_off(&mut cx);
    assert!(empty.lights.is_empty());

    // World with a finite-range point light behind the camera (outside the frustum) emits a single
    // zero-intensity non-casting directional sentinel.
    cx.world_mut().advance();
    let light = cx.world_mut().spawn((
        Transform {
            translation: DVec3::new(0.0, 0.0, 50.0),
            ..Transform::IDENTITY
        },
        crate::Light {
            kind: crate::LightKind::Point,
            color: Vec3::ONE,
            intensity: 100.0,
            range: Some(5.0),
            shadows: false,
            ..crate::Light::default()
        },
    ));
    cx.set_viewpoint(viewpoint);
    let culled = handed_off(&mut cx);
    assert_eq!(culled.lights.len(), 1);
    assert_eq!(culled.lights[0].kind, RenderLightKind::Directional);
    assert_eq!(culled.lights[0].color, Vec3::ZERO);
    assert_eq!(culled.lights[0].direction, Vec3::NEG_Z);
    assert_eq!(culled.lights[0].range, None);
    assert_eq!(culled.lights[0].shadow_distance, None);

    // Moving the light into the frustum emits the real point light instead of the sentinel.
    cx.world_mut().advance();
    cx.world_mut()
        .get_mut::<Transform>(light)
        .expect("alive")
        .translation = DVec3::new(0.0, 0.0, -5.0);
    cx.set_viewpoint(viewpoint);
    let visible = handed_off(&mut cx);
    assert_eq!(visible.lights.len(), 1);
    assert_eq!(visible.lights[0].kind, RenderLightKind::Point);
    assert_eq!(visible.lights[0].color, Vec3::splat(100.0));

    // Despawning the only light returns to an empty light list (unlit mode).
    cx.world_mut().advance();
    cx.world_mut().despawn(light).expect("alive");
    cx.set_viewpoint(viewpoint);
    let cleared = handed_off(&mut cx);
    assert!(cleared.lights.is_empty());
}
