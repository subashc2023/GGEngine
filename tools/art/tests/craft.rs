//! The Craft apps driven headless through gg-art's sessions: each draws a known picture and
//! exports it, the export reads back at the colors drawn, and a write outside the write root is
//! refused, leaving no file.
//!
//! `GG_SKIP_CRAFT_TESTS` skips them, as CI's jobs set it. Without it, an app whose command-line
//! tool isn't found fails its test in CI and skips it elsewhere, saying so. `gg setup` installs
//! them, and `GG_PHOTOCRAFT`, `GG_VECTORCRAFT` and `GG_ANICRAFT` name others.

#![allow(clippy::let_underscore_must_use, reason = "tests discard freely")]

use std::path::{Path, PathBuf};
use std::time::Duration;

use gg_art::craft::{App, Roots, Session};
use gg_art::pixel::Picture;
use serde_json::json;

const BACKGROUND: [u8; 3] = [0x1b, 0x24, 0x33];
const GOLD: [u8; 3] = [0xf2, 0xc1, 0x4e];
const RED: [u8; 3] = [0xe8, 0x5d, 0x4a];

/// A fresh folder for one app's test: `write` inside it, and `outside` beside `write`.
fn folders(app: &str) -> (PathBuf, PathBuf) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("craft-{app}"));
    let _ = std::fs::remove_dir_all(&dir);
    let write = dir.join("write");
    std::fs::create_dir_all(&write).expect("a folder");
    (write, dir.join("outside.png"))
}

/// A session of app `name` for test `test`, or `None` if the test is skipped.
fn session(test: &str, name: &str, write: &Path) -> Option<Session> {
    let app = App::named(name).expect("an app");
    if !gg_art::test_runs(test, "GG_SKIP_CRAFT_TESTS", || app.find()) {
        return None;
    }
    let roots = Roots {
        read: vec![],
        write: write.to_path_buf(),
    };
    let images = write.join("images");
    let started = Session::start(app, &roots, &images, Duration::from_secs(120));
    Some(started.unwrap_or_else(|failure| panic!("{}: {}", failure.code, failure.message)))
}

fn near(picture: &Picture, [x, y]: [u32; 2], color: [u8; 3], what: &str) {
    let at = ((y * picture.size[0] + x) * 4) as usize;
    let texel = &picture.pixels[at..at + 4];
    let close = (0..3).all(|channel| texel[channel].abs_diff(color[channel]) <= 8);
    assert!(
        close && texel[3] >= 250,
        "{what} at {x},{y} is {texel:?}, not {color:?}"
    );
}

/// What a refused write leaves: the call fails and no file is made.
fn refused(session: &mut Session, tool: &str, args: serde_json::Value, outside: &Path) {
    let called = session.call(tool, args);
    let failed = called.map_or(true, |called| !called.ok);
    assert!(
        failed,
        "{}: a write outside the root is refused",
        session.app.name
    );
    assert!(
        !outside.exists(),
        "{}: and leaves no file",
        session.app.name
    );
}

#[test]
#[cfg_attr(gg_skip_craft_tests, ignore = "GG_SKIP_CRAFT_TESTS is set")]
fn photocraft_draws_and_exports() {
    let (write, outside) = folders("photocraft");
    let Some(mut app) = session("photocraft_draws_and_exports", "photocraft", &write) else {
        return;
    };
    app.done(
        "doc_new",
        json!({"width": 64, "height": 64, "background": "#1b2433", "name": "check"}),
    )
    .expect("a document");
    app.command(
        "shape.create",
        json!({"kind": "ellipse", "rect": [16, 16, 32, 32], "fill": "#f2c14e", "name": "Disc"}),
    )
    .expect("a disc");
    let preview = app
        .done("render_preview", json!({"max_side": 64}))
        .expect("a preview");
    assert_eq!(preview.images.len(), 1);
    assert!(
        Picture::read(&preview.images[0]).is_ok(),
        "the preview is a PNG"
    );
    let png = write.join("pc.png");
    app.done("doc_export", json!({"path": png}))
        .expect("exported");
    let picture = Picture::read(&png).expect("reads");
    assert_eq!(picture.size, [64, 64]);
    near(&picture, [32, 32], GOLD, "the disc");
    near(&picture, [2, 2], BACKGROUND, "the background");
    refused(&mut app, "doc_export", json!({"path": outside}), &outside);
    let commands = app.commands(Some("shape.create")).expect("listed");
    assert!(commands.to_string().contains("shape.create"));
}

#[test]
#[cfg_attr(gg_skip_craft_tests, ignore = "GG_SKIP_CRAFT_TESTS is set")]
fn vectorcraft_draws_and_exports() {
    let (write, outside) = folders("vectorcraft");
    let Some(mut app) = session("vectorcraft_draws_and_exports", "vectorcraft", &write) else {
        return;
    };
    app.command(
        "file.new",
        json!({"name": "check", "width": 64, "height": 64, "units": "Pixels"}),
    )
    .expect("a document");
    for (shape, x, y, side, fill) in [
        ("rectangle", 0, 0, 64, "#1b2433"),
        ("ellipse", 16, 16, 32, "#f2c14e"),
    ] {
        let args = json!({"shape": shape, "x": x, "y": y, "width": side, "height": side,
                          "fill": fill, "stroke": "none"});
        app.done("draw_shape", args).expect("drawn");
    }
    let png = write.join("vc.png");
    app.done("export", json!({"path": png})).expect("exported");
    let picture = Picture::read(&png).expect("reads");
    assert_eq!(picture.size, [64, 64]);
    near(&picture, [32, 32], GOLD, "the disc");
    near(&picture, [2, 2], BACKGROUND, "the background");
    refused(&mut app, "export", json!({"path": outside}), &outside);
}

#[test]
#[cfg_attr(gg_skip_craft_tests, ignore = "GG_SKIP_CRAFT_TESTS is set")]
fn anicraft_animates_and_exports_a_sheet() {
    let (write, outside) = folders("anicraft");
    let Some(mut app) = session("anicraft_animates_and_exports_a_sheet", "anicraft", &write) else {
        return;
    };
    let steps = json!([
        {"command": "file.new", "params": {"width": 32, "height": 32, "fps": 4}},
        {"command": "draw.rect", "params": {"x": 0, "y": 0, "w": 32, "h": 32,
                                            "fill": "#1b2433", "stroke": "#1b2433"}},
        {"command": "layer.new", "params": {"name": "ball"}},
        {"command": "draw.ellipse", "params": {"x": 2, "y": 10, "w": 12, "h": 12,
                                               "fill": "#f2c14e", "stroke": "#f2c14e"}},
        {"command": "timeline.insert_blank_keyframe", "params": {"frame": 3}},
        {"command": "timeline.goto", "params": {"frame": 3}},
        {"command": "draw.ellipse", "params": {"x": 18, "y": 10, "w": 12, "h": 12,
                                               "fill": "#e85d4a", "stroke": "#e85d4a"}},
        {"command": "timeline.insert_frame", "params": {"layer": 1, "frame": 3}},
    ]);
    app.done("anicraft_run_script", json!({"steps": steps}))
        .expect("animated");
    let sheet = write.join("sheet.png");
    let params = json!({"path": sheet, "columns": 4, "padding": 0});
    app.command("file.export_sprite_sheet", params)
        .expect("exported");
    let picture = Picture::read(&sheet).expect("reads");
    assert_eq!(picture.size, [128, 32]);
    near(&picture, [8, 16], GOLD, "frame 0's ball");
    near(&picture, [96 + 24, 16], RED, "frame 3's ball");
    near(&picture, [96 + 8, 16], BACKGROUND, "frame 3's left");
    let params = json!({"path": outside});
    refused(
        &mut app,
        "anicraft_run",
        json!({"command": "file.export_png", "params": params}),
        &outside,
    );
}
