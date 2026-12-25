//! Steady-state frames allocate nothing, on any thread, in an app whose layers draw no development
//! UI (egui's allocates).
//!
//! The app draws what games draw:
//!
//! - Sprites, circles, meshes, glTF models and a skinned Fox.
//! - A turning hierarchy, and wrapping drifters whose ticks despawn and spawn entities.
//! - Colliders' outlines.
//! - Text, also on the canvas: Latin with Arabic and Hebrew among it, and Arabic and Hebrew
//!   with Latin among them, their glyphs from the engine's fallback faces.
//! - A UI from its file, its data set each frame, with input that changes nothing.
//! - A second UI of that file with a scroll scrolled and a drop-down open.
//! - A settings screen of 30 rows, its list written whole each frame and its focus moving through
//!   it, so its highlight glides, its rows scroll and fade, and its styles' sounds are asked for.
//! - Particles, and an outline.
//! - Sounds that loop from more entities than play at once, heard as the view moves. None in a
//!   window, where kira allocates as one starts.
//! - A sand grid that never settles, its texture written where its cells change.
//! - A tile world, its chunks made where the view sees them.
//! - Two lamps that cast shadows, one still over what moves and one that moves.
//!
//! A pivot carries a camera round. The camera sees the scene under an environment with every effect
//! on: temporal antialiasing, bloom, color grading, ambient occlusion, bounce light, fog,
//! reflections, auto exposure, depth of field, motion blur, lens, and an atmosphere. The ticks raise the atmosphere's
//! sun, and its light is prefiltered again each degree. The view is blurred, as behind a menu, and
//! shown by a player's display settings. In a window whose display takes it, that's in HDR. Then
//! the environment switches to SMAA, and frames are counted again once the switch has settled.
//!
//! Last, the view looks straight down without perspective, so it culls sprites by chunk. It sees
//! part of a still field of sprites, more than one job fills, the drifters moving between
//! chunks, and items going round a ring of transport lines, some of them past the view's edge.
//! Then it shows them as the map, whose chunks' images are drawn again as drifters move. Then the
//! world holds, as behind a pause menu, until frames keep the blurred view and draw only the UI.
//! Frames are counted again after each switch.
//!
//! The run is the engine's main loop, headless, without the tool API or readings of the machine
//! (`--no-system`), whose threads allocate as they look. Each frame steps three fifths of a tick,
//! so frames draw between ticks. Counting starts after the first frames. By then every image the
//! attach added has decoded off the main thread and streamed to the GPU.
//!
//! Every frame before the hold outlines an entity, and picks at the view's middle, as the frame
//! before had it, and outside the view. Those held do neither, because either draws the view.
//! Headless, each answer comes back in the frame it's due: four frames after the ask, or two for
//! the pick outside. The pick outside finds nothing.
//!
//! The test runs in one process with a main of its own, so no other test's threads run beside it.
//! It counts every allocation through Rust's allocator, on any thread. The Vulkan loader, driver,
//! validation layer and VMA go uncounted. It needs a GPU like the GPU tests, and
//! `GG_SKIP_GPU_TESTS` skips it.
//!
//! `--windowed` runs the app in a window, for hand checks of frames the mouse moves and clicks
//! over: `cargo test -p gg-engine --test frames -- --windowed`. Run it without `dev`, because its
//! watcher of the assets' files allocates. Run it with no gamepad connected, because gilrs
//! allocates. Its UIs are silent ([`QUIET`]), because kira allocates as a sound starts. Run it twice
//! after shaders change: the first run's thread that makes pipelines ahead allocates while frames
//! are counted, and later runs find them in the pipeline cache.

// Unsafe code is for the allocator that counts, in `common`, and for setting the environment. See
// the SAFETY comments.
#![allow(unsafe_code)]

mod common;
#[path = "support/png.rs"]
mod png_file;

use std::collections::VecDeque;
use std::f32::consts::TAU;
use std::fmt::Write as _;
use std::fs;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gg_engine::math::{self, DVec3, Mat4, Quat, Vec2, Vec3, Vec4};
use gg_engine::{
    Actions, Align, AnimationPlayer, Antialiasing, App, Atmosphere, AutoExposure, Belt, Binding,
    Blend, BounceLight, BoxCollider2D, Camera, Change, Circle, CircleCollider2D, ColorFilter,
    ColorGrading, Commands, Component, Context, DepthOfField, Entity, Environment, Event, Fog,
    Font, GameUi, ItemLooks, Key, Layer, Lens, Light, LightKind, Mesh, MeshDraw, Model, MotionBlur,
    MouseButton, ParticleBlend, ParticleEmitter, Pick, Play, PlayerSettings, Projection, Queue,
    Queued, Reflect, Reflections, Shader, Sky, SoundLoop, Source, Sprite, SpriteSheet, Text,
    TextStyle, Texture, Tick, Ticker, Ticks, Tile, TileGen, TileWorld, Transform, Viewpoint, World,
    step_animation, step_belts,
};
use serde_json::json;

use crate::common::Counted;

/// Seeds the world's IDs, so every run draws its entities in one order.
const SEED: u64 = 0x5eed_f2a3;
/// Frames run before counting. A run's first frames size what the engine and the app keep. These
/// cover three periods of what the ticks move, and many turns of every pool.
const WARM_UP: u64 = 320;
/// Frames counted: more than a period of every motion.
const COUNTED: u64 = 110;
/// Frames run after the switch to SMAA before counting again, because SMAA's first frame makes its
/// passes and images. Then the frames counted after the switch.
const SMAA_WARM_UP: u64 = 16;
const SMAA_COUNTED: u64 = 24;
/// The frame from which the view looks straight down, its frames run before counting, and those
/// counted. The frames before counting cover a period of the drifters, whose sprites the view
/// draws more or fewer of as they cross chunks, so the frame's buffers grow to hold the most.
const TOP_DOWN_FROM: u64 = WARM_UP + COUNTED + SMAA_WARM_UP + SMAA_COUNTED;
const TOP_DOWN_WARM_UP: u64 = PERIOD * 5 / 3 + 8;
const TOP_DOWN_COUNTED: u64 = 24;
/// The frame from which the view shows the map, its frames run before counting, and those counted.
/// The first frames make the map's page and draw every chunk's image.
const MAP_FROM: u64 = TOP_DOWN_FROM + TOP_DOWN_WARM_UP + TOP_DOWN_COUNTED;
const MAP_WARM_UP: u64 = PERIOD * 5 / 3 + 8;
const MAP_COUNTED: u64 = 24;
/// The frame from which the world holds, its frames run before counting, and those counted. The
/// renderer draws a still view for 65 frames before it keeps it.
const HELD_FROM: u64 = MAP_FROM + MAP_WARM_UP + MAP_COUNTED;
const HELD_WARM_UP: u64 = 80;
const HELD_COUNTED: u64 = 16;
/// Every frame the app runs. The last frame comes after the last counted.
const FRAMES: u64 = HELD_FROM + HELD_WARM_UP + HELD_COUNTED + 1;
/// The still field's sprites, a unit apart, across and down, from its least corner.
const STILL: [usize; 2] = [192, 32];
const STILL_FROM: Vec2 = Vec2::new(20.0, -16.0);
/// The straight-down view's middle and height. It sees 2,400 of the field's sprites, at one z, so
/// several jobs fill their quads. It culls the field's chunks past x = 128.
const TOP_DOWN_AT: DVec3 = DVec3::new(40.0, 0.0, 50.0);
const TOP_DOWN_HEIGHT: f32 = 64.0;
/// View pixels per unit below which the view shows the map: more than the straight-down view's.
const MAP_BELOW: f32 = 4.0;
/// Ticks a drifter takes to return to its start, the parent to turn round, and the camera to go
/// round.
const PERIOD: u64 = 64;
const DRIFTERS: usize = 2_000;
/// The drifters' field, around the origin.
const FIELD: Vec2 = Vec2::new(16.0, 9.0);
/// A pool of sprites with colliders and their children. Each tick replaces the oldest `REPLACED`,
/// like a game's bullets and particles come and go.
const SUBTREES: usize = 256;
const REPLACED: usize = 16;
/// A pool of model copies. Each tick replaces the oldest.
const COPIES: usize = 8;
/// Frames whose picks the app keeps: more than an answer takes to come back.
const ASKED: usize = 8;
/// Ticks the sun takes to rise a degree. Past each degree, its light is prefiltered again. That
/// happens only a few times in the frames counted, because prefiltering is slow on lavapipe.
const SUN_TICKS: u64 = 16;
/// Transport lines in a ring above the still field, each 8 units long, the last feeding the first,
/// and the items each starts with.
const LINES: usize = 20;
const LINES_FROM: Vec2 = Vec2::new(-20.0, 20.0);
const ITEMS: u32 = 10;
/// A headless run's view, in pixels. It is small because allocations are alike at any size.
/// lavapipe drew 1280 by 720 on CI's two CPUs in about 820 ms a frame, which made this the
/// longest test.
const SIZE: [u32; 2] = [160, 90];

/// Answers that came back:
///
/// - To picks at the view's middle: those that found an entity, and those that found none.
/// - To picks outside the view, which find none.
/// - Answers in the wrong frame, or finding an entity outside the view.
static FOUND: AtomicU64 = AtomicU64::new(0);
static MISSED: AtomicU64 = AtomicU64::new(0);
static OUTSIDE: AtomicU64 = AtomicU64::new(0);
static ASTRAY: AtomicU64 = AtomicU64::new(0);

/// What the counted frames allocated: antialiased temporally, by SMAA, seen straight down, and as
/// the map.
static ALLOCATED: Mutex<[Option<Counted>; 5]> = Mutex::new([const { None }; 5]);

/// A drifter: where it starts, how far it goes a tick, and its z. It goes a whole number of fields
/// in `PERIOD` ticks, so it's back each period.
#[derive(Clone, Component)]
struct Drifter {
    start: Vec2,
    velocity: Vec2,
    z: f32,
}

impl Drifter {
    fn new(i: usize) -> Self {
        let mix = |salt: u64| {
            let mut z = (i as u64 ^ salt).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            z = (z ^ (z >> 31)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            (z >> 40) as f32 / (1u64 << 24) as f32
        };
        let ways = [-2.0, -1.0, 1.0, 2.0];
        let way = Vec2::new(ways[i % 4], ways[i / 4 % 4]);
        Self {
            start: Vec2::new(mix(1), mix(2)) * FIELD,
            velocity: way * FIELD / PERIOD as f32,
            z: (i % 4) as f32 * 0.1,
        }
    }

    fn at(&self, tick: u64) -> Transform {
        let moved = self.start + self.velocity * (tick % PERIOD) as f32;
        let at = moved.rem_euclid(FIELD) - FIELD / 2.0;
        Transform {
            translation: at.extend(self.z).as_dvec3(),
            scale: Vec3::splat(0.2),
            ..Transform::IDENTITY
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Spin,
    Jump,
}

/// A press or let-go of an action's button, like a game's command: plain data the tick applies.
/// Here the tick applies it by forgetting. A tick takes one for each button, the last.
#[derive(Reflect)]
struct Press {
    /// Spin's button, or else Jump's.
    spin: bool,
    /// Pressed, or else let go.
    down: bool,
}

/// What the app draws with, added by its attach.
struct Assets {
    quad: Mesh<[f32; 3]>,
    opaque: Shader<[f32; 3], Vec4>,
    blended: Shader<[f32; 3], Vec4>,
    texture: Texture,
    sheet: SpriteSheet,
    /// Opaque, so its copies draw in runs that the order of their IDs doesn't split.
    plain: Model,
    font: Font,
    /// In the view's bottom right corner.
    ui: GameUi,
    /// Another UI of the same file, over the first. Its scroll is at its last button, and its
    /// drop-down's options are open.
    open: GameUi,
    /// At the view's left, clear of its middle.
    settings: GameUi,
}

/// The app: what it spawns as it attaches, and what it draws each frame.
#[derive(Default)]
struct Scene {
    dir: PathBuf,
    /// Whether its UIs are silent.
    quiet: bool,
    assets: Option<Assets>,
    turning: Option<Entity>,
    /// Asks the next tick to switch the environment to SMAA.
    smaa: Arc<AtomicBool>,
    actions: Actions<Act>,
    /// What the actions did since the last tick.
    commands: Queue<Press>,
    /// The ticks, from the attach until the run takes them.
    moves: Option<Moves>,
    frames: u64,
    /// Tickets of the last frames' picks, by frame number modulo `ASKED`. Each holds the pick at
    /// the view's middle, then the pick outside it.
    asked: [Option<[Pick; 2]>; ASKED],
    /// Written again in its memory each frame.
    text: String,
    /// Written again in its memory each frame: text that runs right to left.
    rtl: String,
}

fn pressed(key: Key) -> Event<'static> {
    Event::Key {
        key,
        pressed: true,
        repeat: false,
    }
}

/// The lamp that moves, at tick `tick`: a unit round its place, once each [`PERIOD`] ticks.
fn lamp_at(tick: u64) -> Transform {
    let turn = TAU * (tick % PERIOD) as f32 / PERIOD as f32;
    let (sin, cos) = math::libm::sincosf(turn);
    Transform {
        translation: DVec3::new(3.0 + f64::from(cos), 1.0, 3.0 + f64::from(sin)),
        ..Transform::IDENTITY
    }
}

/// The atmosphere's sun at tick `tick`: 30° up, a degree higher every [`SUN_TICKS`] ticks.
fn sun_at(tick: u64) -> Transform {
    let up = math::to_radians(30.0 + tick as f32 / SUN_TICKS as f32);
    Transform {
        rotation: Quat::from_rotation_x(-up),
        ..Transform::IDENTITY
    }
}

/// The app's ticks: what they move, spawn and despawn.
struct Moves {
    commands: Queued<Press>,
    smaa: Arc<AtomicBool>,
    turning: Entity,
    /// Carries the camera round.
    pivot: Entity,
    /// The emitter the ticks burst.
    sparks: Entity,
    sun: Entity,
    lamp: Entity,
    /// The tick `smaa` asks switches it to SMAA.
    environment: Entity,
    texture: Texture,
    sheet: SpriteSheet,
    plain: Model,
    subtrees: VecDeque<Entity>,
    copies: VecDeque<Entity>,
    /// The drifters that wrapped at a tick: empty between ticks.
    wrapped: Mutex<Vec<Entity>>,
}

impl Scene {
    fn assets(&self) -> &Assets {
        self.assets.as_ref().expect("attached")
    }
}

impl Moves {
    /// Spawns the pool's newest subtree: a sprite with a box collider and a sprite child. In every
    /// eighth `slot`, the child is a circle with a circle collider instead, disc and ring by turns.
    fn spawn_subtree(&mut self, world: &mut World, slot: usize) {
        let at = Transform {
            translation: DVec3::new(f64::from(slot as f32 * 0.05), -3.0, 0.5),
            scale: Vec3::splat(0.3),
            ..Transform::IDENTITY
        };
        let sprite = self.sheet.sprite([1, 1], [1, 1]);
        let root = world.spawn((at, sprite, BoxCollider2D::default()));
        let below = Transform {
            translation: DVec3::new(0.0, -1.0, 0.0),
            ..Transform::IDENTITY
        };
        let child = if slot.is_multiple_of(8) {
            let thickness = if slot.is_multiple_of(16) { 1.0 } else { 0.25 };
            let circle = Circle {
                thickness,
                ..Circle::default()
            };
            world.spawn((below, circle, CircleCollider2D::default()))
        } else {
            let textured = Sprite {
                texture: Some(self.texture),
                ..Sprite::default()
            };
            world.spawn((below, textured))
        };
        world.set_parent(child, Some(root)).expect("both alive");
        self.subtrees.push_back(root);
    }

    fn spawn_copy(&mut self, world: &mut World, x: f32) {
        let at = Transform {
            translation: DVec3::new(f64::from(x), 3.0, -1.0),
            ..Transform::IDENTITY
        };
        let copy = self.plain.spawn(world, at);
        self.copies.push_back(copy);
    }
}

impl Scene {
    /// Writes the settings' rows, as a settings screen does each frame, moves the focus up and down
    /// through them, and draws them.
    fn draw_settings(&self, cx: &mut Context, fill: f32) {
        let settings = self.assets().settings;
        settings.set_fmt(cx, "help", format_args!("Frame {}", self.frames));
        let mut rows = settings.list(cx, "rows");
        for row in 0..ROWS {
            let shape = ["toggle", "slider", "choice"][row as usize % 3];
            let on = (self.frames / 16 + row).is_multiple_of(2);
            let fraction = (fill + row as f32 / ROWS as f32).fract();
            rows.item(row)
                .set("label", "A setting of the game's")
                .set("shape", shape)
                .set_fmt("text", format_args!("{:.0}", fraction * 100.0))
                .set("fraction", fraction)
                .set("on", on);
        }
        drop(rows);
        // Down through every row in a hundred or so frames, then back up.
        if self.frames.is_multiple_of(4) {
            let down = (self.frames / (4 * ROWS)).is_multiple_of(2);
            let key = if down { Key::ArrowDown } else { Key::ArrowUp };
            let _ = settings.event(cx, &pressed(key));
        }
        settings.draw(cx);
    }
}

impl Layer for Scene {
    fn attach(&mut self, cx: &mut Context) {
        if self.quiet {
            let path = self.dir.join("quiet.theme");
            fs::write(&path, QUIET).expect("the theme is written");
            cx.set_ui_theme(path).expect("the theme reads");
        }
        // They also show the engine's own pointer, which a windowed run's frames keep.
        cx.set_player_settings(PlayerSettings {
            hdr: true,
            brightness: 1.2,
            color_filter: ColorFilter::Deuteranopia,
            ..PlayerSettings::default()
        });
        cx.set_view_blur(0.5);
        let shader = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/shaders/flat_color.slang");
        #[cfg(feature = "dev")]
        let (opaque, blended) = (
            cx.add_shader("flat color", &shader, Blend::Opaque),
            cx.add_shader("flat color, blended", &shader, Blend::Alpha),
        );
        #[cfg(not(feature = "dev"))]
        let (opaque, blended) = {
            let (spirv, _) = gg_engine::cook::compile_shader("flat color", &shader)
                .expect("the shader compiles");
            (
                cx.add_shader_spirv("flat color", &shader, spirv.clone(), Blend::Opaque),
                cx.add_shader_spirv("flat color, blended", &shader, spirv, Blend::Alpha),
            )
        };
        let corners = [
            [-0.5, -0.5, 0.0],
            [0.5, -0.5, 0.0],
            [0.5, 0.5, 0.0],
            [-0.5, 0.5, 0.0],
        ];
        let quad = cx.add_mesh("quad", &corners, &[0, 1, 2, 0, 2, 3]);
        cx.add_sound("hum", self.dir.join("hum.sound"))
            .expect("the hum renders");
        let texture = cx.add_texture("checker", self.dir.join("checker.png"));
        let sheet = cx.add_sprite_sheet("cells", self.dir.join("cells.png"), [8, 8]);
        let pair = cx.add_model("pair", self.dir.join("pair.gltf"));
        let plain = cx.add_model("plain", self.dir.join("plain.gltf"));
        let fox = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/models/fox/Fox.gltf");
        let fox = cx.add_model("fox", fox);
        let inter =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts/Inter/Inter-Regular.ttf");
        let font = cx.add_font("inter", inter);
        let ui = cx.add_ui("corner", self.dir.join("corner.ui"));
        let open = cx.add_ui("open", self.dir.join("corner.ui"));
        let settings = cx.add_ui("settings", self.dir.join("settings.ui"));
        let open = open.expect("the UI reads");
        // Scroll by focusing the last button, as the first event has it, then open the drop-down.
        open.focus(cx, "three").expect("a button");
        let _ = open.event(cx, &Event::Focused(true));
        open.focus(cx, "mode").expect("a drop-down");
        assert_eq!(open.event(cx, &pressed(Key::Enter)), None, "opened");
        // The open options take the down arrow and light the second option. The focus stays.
        assert_eq!(open.event(cx, &pressed(Key::ArrowDown)), None);
        assert_eq!(open.focused(cx).as_deref(), Some("mode"), "open");
        let assets = Assets {
            quad: quad.expect("the quad is whole triangles"),
            opaque: opaque.expect("the shader compiles"),
            blended: blended.expect("the shader compiles"),
            texture: texture.expect("the checker loads"),
            sheet: sheet.expect("the cells load"),
            plain: plain.expect("the plain model loads"),
            font: font.expect("Inter bakes"),
            ui: ui.expect("the UI reads"),
            open,
            settings: settings.expect("the settings read"),
        };
        let pair = pair.expect("the pair loads");
        let fox = fox.expect("the Fox loads");

        let world = cx.world_mut();
        for i in 0..DRIFTERS {
            let drifter = Drifter::new(i);
            let sprite = match i % 4 {
                0 => Sprite {
                    color: Vec4::new(0.9, 0.3, 0.2, 1.0),
                    ..Sprite::default()
                },
                1 => Sprite {
                    color: Vec4::new(0.2, 0.5, 0.9, 0.5),
                    ..Sprite::default()
                },
                2 => Sprite {
                    texture: Some(assets.texture),
                    ..Sprite::default()
                },
                _ => assets.sheet.sprite([(i / 4 % 2) as u32, 0], [1, 1]),
            };
            world.spawn((drifter.at(0), drifter, sprite));
        }
        let looks = ItemLooks {
            size: 0.3,
            sprites: vec![assets.sheet.sprite([0, 1], [1, 1]), Sprite::default()],
        };
        world.spawn(looks);
        let lines: Vec<Entity> = (0..LINES)
            .map(|n| {
                let mut belt = Belt::default();
                for i in 0..ITEMS {
                    assert!(belt.insert(i * 200, i % 2));
                }
                let x = LINES_FROM.x + 8.0 * n as f32;
                let at = Transform {
                    translation: Vec3::new(x, LINES_FROM.y, 0.05).as_dvec3(),
                    ..Transform::IDENTITY
                };
                world.spawn((at, belt))
            })
            .collect();
        for (n, &line) in lines.iter().enumerate() {
            let belt = world.get_mut::<Belt>(line).expect("alive");
            belt.feeds = Some(lines[(n + 1) % LINES]);
        }
        for i in 0..STILL[0] * STILL[1] {
            let across = Vec2::new((i % STILL[0]) as f32, (i / STILL[0]) as f32);
            let at = Transform {
                translation: (STILL_FROM + across).extend(0.05).as_dvec3(),
                scale: Vec3::splat(0.8),
                ..Transform::IDENTITY
            };
            let shade = (i % 7) as f32 / 7.0;
            let sprite = Sprite {
                color: Vec4::new(shade, 0.6, 1.0 - shade, 1.0),
                ..Sprite::default()
            };
            let still = world.spawn((at, sprite));
            if i % 100 == 0 && !self.quiet {
                let hum = SoundLoop::of("hum");
                world.insert(still, hum).expect("just spawned");
            }
        }
        let at = |x: f32, y: f32, z: f32| Transform {
            translation: Vec3::new(x, y, z).as_dvec3(),
            ..Transform::IDENTITY
        };
        let red = MeshDraw::new(assets.quad, assets.opaque, Vec4::new(0.8, 0.1, 0.1, 1.0));
        let parent = world.spawn((at(0.0, 0.0, 1.0), red));
        let glass = MeshDraw::new(assets.quad, assets.blended, Vec4::new(0.1, 0.8, 0.1, 0.5));
        let glass = world.spawn((at(1.5, 0.0, 0.0), glass));
        let sprite = world.spawn((at(-1.5, 0.0, 0.0), assets.sheet.sprite([0, 1], [1, 1])));
        let grandchild = world.spawn((at(0.0, 1.0, 0.0), Sprite::default()));
        // Its glyphs bake as the first frame draws it.
        let label = Text {
            text: "Turning".to_owned(),
            size: 0.4,
            ..Text::default()
        };
        let label = world.spawn((at(0.0, -1.0, 0.0), label));
        // Soft, beside the opaque square it's a child of, so frames find the view's distances.
        let fountain = ParticleEmitter {
            rate: 300.0,
            softness: 0.5,
            ..ParticleEmitter::default()
        };
        let fountain = world.spawn((at(0.0, 2.0, 0.0), fountain));
        let sparks = ParticleEmitter {
            rate: 0.0,
            burst_size: 200,
            blend: ParticleBlend::Additive,
            ..ParticleEmitter::default()
        };
        let sparks = world.spawn((at(3.0, -3.0, 0.0), sparks));
        let grid = Transform {
            scale: Vec3::new(0.05, 0.05, 1.0),
            ..at(-5.0, 4.0, -1.0)
        };
        world.spawn((grid, common::busy_sand()));
        // A tile world under everything, made where drawn: its ore and glowing grass draw.
        let tiles = TileWorld {
            legend: vec![
                Tile::new('o', 0),
                Tile {
                    glow: 2.0,
                    ..Tile::new('g', 0)
                },
            ]
            .into(),
            ..TileWorld::default()
        };
        let ground = Transform {
            scale: Vec3::new(0.25, 0.25, 1.0),
            ..at(0.0, -4.0, -2.0)
        };
        world.spawn((ground, tiles, TileGen::default()));
        let children = [(glass, parent), (sprite, parent), (grandchild, sprite)];
        let more = [(label, parent), (fountain, parent)];
        for (child, parent) in children.into_iter().chain(more) {
            world.set_parent(child, Some(parent)).expect("both alive");
        }
        let pivot = world.spawn(Transform::IDENTITY);
        let tilt = Quat::from_rotation_x(-0.25);
        let looking = Transform {
            translation: (tilt * Vec3::new(0.0, 0.0, 16.0)).as_dvec3(),
            rotation: tilt,
            ..Transform::IDENTITY
        };
        let projection = Projection::Perspective {
            fov: 1.0,
            near: 0.1,
        };
        let camera = world.spawn((
            looking,
            Camera {
                projection,
                primary: true,
            },
        ));
        world.set_parent(camera, Some(pivot)).expect("both alive");
        // Every effect is on, each in passes of its own. Color grading bakes its table each frame.
        // The occlusion needs the atmosphere as a sky. Reflections trace the view's depth against
        // the colors each frame keeps for the next. Exposure is metered and read back each frame.
        // Bounce light gathers what it traces again each frame, as something moves each tick.
        let environment = world.spawn(Environment {
            auto_exposure: Some(AutoExposure::default()),
            bounce_light: Some(BounceLight::default()),
            sky: Sky::Atmosphere(Atmosphere::default()),
            color_grading: ColorGrading {
                saturation: 1.2,
                ..ColorGrading::IDENTITY
            },
            fog: Some(Fog::default()),
            reflections: Some(Reflections::default()),
            depth_of_field: Some(DepthOfField::default()),
            motion_blur: Some(MotionBlur::default()),
            lens: Lens {
                vignette: 0.5,
                chromatic_aberration: 1.0,
                grain: 0.1,
            },
            ..Environment::default()
        });
        let sun = world.spawn((sun_at(0), Light::default()));
        let [_, lamp] = [at(-3.0, 1.0, 3.0), lamp_at(0)].map(|there| {
            let light = Light {
                kind: LightKind::Point,
                intensity: 4000.0,
                range: Some(8.0),
                ..Light::default()
            };
            world.spawn((there, light))
        });
        // A mirrored copy culls the other way.
        pair.spawn(world, at(-4.0, 0.0, 2.0));
        let mirrored = Transform {
            scale: Vec3::new(-1.0, 1.0, 1.0),
            ..at(4.0, 0.0, 2.0)
        };
        pair.spawn(world, mirrored);
        // The Fox's units are centimeters.
        let below = Transform {
            scale: Vec3::splat(0.04),
            ..at(-4.0, -3.0, 2.0)
        };
        let fox = fox.spawn(world, below);
        let running = AnimationPlayer(vec![Play::new("Run")]);
        world.insert(fox, running).expect("just spawned");
        let mut moves = Moves {
            commands: self.commands.queued(),
            smaa: Arc::clone(&self.smaa),
            turning: parent,
            pivot,
            sparks,
            sun,
            lamp,
            environment,
            texture: assets.texture,
            sheet: assets.sheet,
            plain: assets.plain,
            subtrees: VecDeque::new(),
            copies: VecDeque::new(),
            // Room for every drifter to wrap at once, so the list never grows at a tick.
            wrapped: Mutex::new(Vec::with_capacity(DRIFTERS)),
        };
        self.assets = Some(assets);
        for slot in 0..SUBTREES {
            moves.spawn_subtree(world, slot);
        }
        for i in 0..COPIES {
            moves.spawn_copy(world, i as f32);
        }
        self.turning = Some(parent);
        self.moves = Some(moves);
        cx.set_colliders_shown(true);
        let click = Binding::Button(Source::Button(MouseButton::Left));
        self.actions.bind(Act::Spin, click).expect("a button");
        let space = Binding::Button(Source::Key(Key::Space));
        self.actions.bind(Act::Jump, space).expect("a button");
    }

    fn ticks(&mut self) -> Option<Ticks> {
        self.moves.take().map(Ticks::new)
    }

    fn update(&mut self, cx: &mut Context, _: Duration) {
        if self.frames >= TOP_DOWN_FROM {
            cx.set_viewpoint(Viewpoint {
                position: TOP_DOWN_AT,
                rotation: Quat::IDENTITY,
                projection: Projection::Orthographic {
                    height: TOP_DOWN_HEIGHT,
                    near: 0.1,
                    far: 100.0,
                },
            });
        }
        if self.frames == MAP_FROM {
            cx.set_map_view(Some(MAP_BELOW));
        }
        let held = self.frames >= HELD_FROM;
        cx.hold_world(held);
        let assets = self.assets();
        let (quad, opaque) = (assets.quad, assets.opaque);
        let cell = assets.sheet.sprite([1, 0], [1, 1]);
        // These entity-less draws stay away from the view's middle, where they'd hide what picks
        // find.
        let below = Mat4::from_translation(Vec3::new(0.0, -5.0, 0.0));
        cx.draw(quad, opaque, below, Vec4::new(0.5, 0.5, 0.5, 1.0));
        let (left, right) = (Vec3::new(-2.0, -5.0, 0.0), Vec3::new(2.0, -5.0, 0.0));
        cx.draw_line(left, right, Vec4::new(0.9, 0.9, 0.2, 1.0), 2.0);
        let above = Mat4::from_translation(Vec3::new(0.0, 5.0, 0.0));
        cx.draw_sprite(above, cell);
        cx.draw_rect(above, Vec4::new(0.2, 0.9, 0.9, 1.0), 1.0);
        let ring = Circle {
            thickness: 0.25,
            ..Circle::default()
        };
        cx.draw_circle(Mat4::from_translation(Vec3::new(1.5, 5.0, 0.0)), ring);
        // Same-length text shaped again each frame, kerned, over three lines, the last with
        // Hebrew and Arabic among its Latin. It's in the world, so it stays as the world holds.
        self.text.clear();
        let shown = self.frames.min(HELD_FROM);
        let written = write!(
            self.text,
            "Frame {shown:06}\nAVA Æ€ ‘f’ \u{7}漢\nPeace: \u{5e9}\u{5dc}\u{5d5}\u{5dd} {shown:06} \u{633}\u{644}\u{627}\u{645}"
        );
        written.expect("a string takes any text");
        // Arabic, then Hebrew, each line from the right, with the frame's number among them.
        self.rtl.clear();
        let written = write!(
            self.rtl,
            "\u{645}\u{631}\u{62d}\u{628}\u{627} {shown:06} GG\n\u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{5e2}\u{5d5}\u{5dc}\u{5dd}"
        );
        written.expect("a string takes any text");
        let style = TextStyle {
            font: Some(self.assets().font),
            size: 0.5,
            color: Vec4::new(0.9, 0.9, 0.9, 1.0),
            align: [Align::Start, Align::End],
        };
        let corner = Mat4::from_translation(Vec3::new(-6.0, -6.0, 0.0));
        cx.draw_text(corner, &self.text, &style);
        let other = Mat4::from_translation(Vec3::new(6.0, -6.0, 0.0));
        cx.draw_text(other, &self.rtl, &style);
        // Away from the view's middle. The cursor is found too, like a menu finds what it's over.
        let mut canvas = cx.canvas([Align::End, Align::Start]);
        let backing = Mat4::from_translation(Vec3::new(-200.0, -80.0, 0.0))
            * Mat4::from_scale(Vec3::new(360.0, 120.0, 1.0));
        let shade = Sprite {
            color: Vec4::new(0.0, 0.0, 0.0, 0.5),
            ..Sprite::default()
        };
        canvas.draw_sprite(backing, shade);
        let on_canvas = TextStyle {
            size: 40.0,
            align: [Align::End, Align::Center],
            ..style
        };
        let inset = Mat4::from_translation(Vec3::new(-40.0, -80.0, 0.0));
        canvas.draw_text(inset, &self.text, &on_canvas);
        let _ = canvas.cursor();
        // A text that changes each frame and one set to what it says, a bar that fills and a color
        // that flashes. Then a name the file doesn't have, which warned once, in the warm-up.
        let ui = self.assets().ui;
        let fill = (self.frames % 64) as f32 / 64.0;
        ui.set(cx, "frame", &self.text);
        ui.set(cx, "title", "CORNER");
        ui.set(cx, "fill", fill);
        ui.set(cx, "flash", Vec4::new(1.0, fill, fill, 1.0));
        ui.set(cx, "renamed", "GONE");
        let (mut uis, world) = cx.uis_and_world();
        let alive = world.query::<&Transform>().count();
        ui.set(&mut uis, "alive", alive > 0);
        // Keys that change nothing: a letter the text field takes no text for, and a step down from
        // the last control.
        for key in [Key::KeyA, Key::ArrowDown] {
            let _ = ui.event(cx, &pressed(key));
        }
        ui.draw(cx);
        self.draw_settings(cx, fill);
        self.assets().open.draw(cx);
        if !held {
            let turning = self.turning.expect("attached");
            let turning = cx.world().id(turning).expect("alive");
            cx.outline(turning, Vec4::new(1.0, 0.6, 0.1, 1.0), 1.0);
        }
        self.frames += 1;
        let frame = self.frames;
        let asked = |back: u64| {
            let frame = frame.checked_sub(back)?;
            self.asked[frame as usize % ASKED]
        };
        for &(pick, entity) in cx.picked() {
            let inside = asked(4).is_some_and(|[inside, _]| inside == pick);
            let outside = asked(2).is_some_and(|[_, outside]| outside == pick);
            let counted = match (inside, outside, entity) {
                (true, _, Some(_)) => &FOUND,
                (true, _, None) => &MISSED,
                (_, true, None) => &OUTSIDE,
                _ => &ASTRAY,
            };
            counted.fetch_add(1, Ordering::Relaxed);
        }
        // The view's middle as the last frame had it, or a headless run's at first. Also a point
        // left of the window.
        let middle = cx
            .view()
            .map_or(SIZE.map(|side| f64::from(side) / 2.0), |view| {
                let [x, y] = view.origin.map(f64::from);
                let [width, height] = view.size.map(f64::from);
                [x + width / 2.0, y + height / 2.0]
            });
        let picks = [middle, [-1.0, middle[1]]];
        self.asked[frame as usize % ASKED] =
            (!held).then(|| picks.map(|at| cx.pick(at).expect("two a frame")));
        let stop = |window: usize| {
            let counted = common::stop();
            ALLOCATED.lock().expect("no thread panicked holding it")[window] = Some(counted);
        };
        if self.frames == WARM_UP {
            // The attach's assets must be decoded and streamed, so the counted frames draw all.
            let loading = cx.loading();
            assert!(loading.is_empty(), "still on its way: {loading:?}");
            common::start();
        } else if self.frames == WARM_UP + COUNTED {
            stop(0);
            self.smaa.store(true, Ordering::Relaxed);
        } else if self.frames == TOP_DOWN_FROM {
            stop(1);
        } else if self.frames == MAP_FROM {
            stop(2);
        } else if self.frames == HELD_FROM {
            stop(3);
        } else if self.frames == FRAMES - 1 {
            stop(4);
        } else if [
            WARM_UP + COUNTED + SMAA_WARM_UP,
            TOP_DOWN_FROM + TOP_DOWN_WARM_UP,
            MAP_FROM + MAP_WARM_UP,
            HELD_FROM + HELD_WARM_UP,
        ]
        .contains(&self.frames)
        {
            common::start();
        }
    }

    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        // While the world holds, the menu takes the input, as the front end's pause does. Presses
        // queued then would wait for a tick that doesn't come, so their queue would grow.
        if cx.world_held() {
            return ControlFlow::Continue(());
        }
        let Self {
            actions, commands, ..
        } = self;
        actions.event(cx, event, |change| {
            let (act, down) = match change {
                Change::Pressed(act) => (act, true),
                Change::Released(act) => (act, false),
                _ => return,
            };
            let spin = act == Act::Spin;
            // A frame held up, as on a loaded machine, brings every click since at once. A press
            // each would grow the queue past the room the warm-up's clicks made.
            commands.with_pending(|pending| {
                match pending.iter_mut().find(|press| press.spin == spin) {
                    Some(press) => press.down = down,
                    None => pending.push(Press { spin, down }),
                }
            });
        });
        ControlFlow::Continue(())
    }
}

impl Ticker for Moves {
    fn tick(&mut self, world: &mut World, tick: Tick) {
        self.commands.drain().for_each(drop);
        let found = &self.wrapped;
        world
            .query_mut::<(Entity, &Drifter, &mut Transform)>()
            .par_for_each(|(entity, drifter, transform)| {
                let to = drifter.at(tick.number + 1);
                let moved = (to.translation - transform.translation).truncate().abs();
                if moved.cmpgt((FIELD / 2.0).as_dvec2()).any() {
                    found.lock().expect("no job panics holding it").push(entity);
                }
                *transform = to;
            });
        let wrapped = self.wrapped.get_mut().expect("no job panicked holding it");
        for &entity in wrapped.iter() {
            let reset = world.reset_interpolation(entity);
            reset.expect("a drifter is alive");
        }
        wrapped.clear();
        let turn = TAU * ((tick.number + 1) % PERIOD) as f32 / PERIOD as f32;
        let transform = world.get_mut::<Transform>(self.turning).expect("alive");
        transform.rotation = Quat::from_rotation_z(turn);
        let transform = world.get_mut::<Transform>(self.pivot).expect("alive");
        transform.rotation = Quat::from_rotation_y(turn);
        *world.get_mut::<Transform>(self.sun).expect("alive") = sun_at(tick.number + 1);
        *world.get_mut::<Transform>(self.lamp).expect("alive") = lamp_at(tick.number + 1);
        if tick.number.is_multiple_of(16) {
            let emitter = world
                .get_mut::<ParticleEmitter>(self.sparks)
                .expect("alive");
            emitter.burst_count += 1;
        }
        for i in 0..REPLACED {
            let oldest = self.subtrees.pop_front().expect("a full pool");
            world.despawn(oldest).expect("alive");
            let slot = (tick.number as usize * REPLACED + i) % SUBTREES;
            self.spawn_subtree(world, slot);
        }
        let oldest = self.copies.pop_front().expect("a full pool");
        world.despawn(oldest).expect("alive");
        self.spawn_copy(world, (tick.number % COPIES as u64) as f32);
        if self.smaa.swap(false, Ordering::Relaxed) {
            let environment = world.get_mut::<Environment>(self.environment);
            let environment = environment.expect("alive");
            environment.antialiasing = Antialiasing::Smaa;
        }
        step_animation(world);
        step_belts(world);
    }

    fn commands(&mut self) -> Option<&mut dyn Commands> {
        Some(&mut self.commands)
    }
}

/// Writes the app's assets to `dir`: a checker, a sheet of 2 by 2 cells, and two quad models. The
/// models share a buffer and the checker. The pair is an opaque, double-sided, textured quad and a
/// blended one; the plain model is opaque.
fn write_assets(dir: &Path) {
    fs::create_dir_all(dir).expect("the test's directory is made");
    let checker = |x: u32, y: u32| {
        let light = (x / 4 + y / 4).is_multiple_of(2);
        let shade = if light { 230 } else { 40 };
        [shade, shade, shade, 255]
    };
    png_file::write_png(&dir.join("checker.png"), [16, 16], checker);
    let cells = |x: u32, y: u32| [(x / 8 * 200) as u8, (y / 8 * 200) as u8, 120, 255];
    png_file::write_png(&dir.join("cells.png"), [16, 16], cells);
    let hum = "Sound(seconds: 0.5, loops: true, layers: [Tone(hz: 110)])";
    fs::write(dir.join("hum.sound"), hum).expect("the sound is written");

    let corners = [
        -1.0f32, -1.0, 0.0, 1.0, -1.0, 0.0, 1.0, 1.0, 0.0, -1.0, 1.0, 0.0,
    ];
    let uvs = [0.0f32, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0];
    let floats = corners.into_iter().chain(uvs).flat_map(f32::to_le_bytes);
    let indices = [0u16, 1, 2, 0, 2, 3].into_iter().flat_map(u16::to_le_bytes);
    let bin: Vec<u8> = floats.chain(indices).collect();
    fs::write(dir.join("quad.bin"), &bin).expect("the buffer is written");
    let quad = |material: u32| {
        json!({
            "attributes": {"POSITION": 0, "TEXCOORD_0": 1},
            "indices": 2,
            "material": material,
        })
    };
    let model = |primitives: serde_json::Value| {
        json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0}],
            "meshes": [{"primitives": primitives}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3",
                 "min": [-1, -1, 0], "max": [1, 1, 0]},
                {"bufferView": 1, "componentType": 5126, "count": 4, "type": "VEC2"},
                {"bufferView": 2, "componentType": 5123, "count": 6, "type": "SCALAR"},
            ],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": 48},
                {"buffer": 0, "byteOffset": 48, "byteLength": 32},
                {"buffer": 0, "byteOffset": 80, "byteLength": 12},
            ],
            "buffers": [{"uri": "quad.bin", "byteLength": bin.len()}],
            "materials": [
                {"pbrMetallicRoughness": {"baseColorTexture": {"index": 0}}, "doubleSided": true},
                {
                    "pbrMetallicRoughness": {"baseColorFactor": [0.2, 0.4, 0.9, 0.5]},
                    "alphaMode": "BLEND",
                },
                {"pbrMetallicRoughness": {"baseColorTexture": {"index": 0}}},
            ],
            "textures": [{"source": 0}],
            "images": [{"uri": "checker.png"}],
        })
    };
    let pair = model(json!([quad(0), quad(1)]));
    fs::write(dir.join("pair.gltf"), pair.to_string()).expect("the pair is written");
    let plain = model(json!([quad(2)]));
    fs::write(dir.join("plain.gltf"), plain.to_string()).expect("the plain model is written");
    fs::write(dir.join("corner.ui"), CORNER).expect("the UI is written");
    fs::write(dir.join("settings.ui"), SETTINGS).expect("the settings are written");
}

/// How many rows the settings have.
const ROWS: u64 = 30;

/// A UI in the view's bottom right corner, away from its middle, where the picks look. Its scroll
/// has more buttons than it shows. Its text field is focused, with its caret and text drawn.
const CORNER: &str = r#"
data { title: "CORNER"; frame: ""; fill: 0.5; flash: #ffffff; alive: true }
focus: typed
column corner {
    anchor: end end
    margin: 24; padding: 16; gap: 8
    fill: #000000@0.6; radius: 16; shadow: 0 4 12 #000000@0.5
    text title "{title}" {
        text.size: 32; text.color: {flash}
        text.outline: 0.05 #000000; text.shadow: 0 0.05 0.05 #000000
    }
    text "{frame}" { text.size: 24; show: {alive} }
    bar { width: 240; height: 10; value: {fill} }
    row { gap: 8
        button go "GO"
        button stop "STOP" { disabled: true }
        image { source: checker.png; width: 32 }
    }
    row { gap: 8
        slider volume { value: 0.5 }
        toggle sound "ON" { on: true }
        dropdown mode { options: ["A", "B"] }
    }
    scroll lines { width: 240; height: 60
        button one "ONE"
        button two "TWO"
        button three "THREE"
    }
    field typed "TYPED"
}
"#;

/// A settings screen at the view's left, with tabs, a scroll of rows that a list makes, what the
/// focused one does, and prompts.
const SETTINGS: &str = r#"
data {
    tabs: [ { key: display, label: "Display" }, { key: audio, label: "Audio" } ]
    tab: "display"
    rows: [ { key: 0, label: "", shape: "toggle", text: "", fraction: 0, on: false } ]
    help: ""
}
wasd: true
column page {
    anchor: start start
    width: 900; height: 900
    padding: 40; gap: $space.l
    fill: $color.black@0.6
    row { gap: $space.l; highlight: TabUnderline follows selected
        for tab_ in tabs {
            button tab "{tab_.label}" { style: tab; selected: {tab_.key == tab} }
        }
    }
    scroll rows {
        width: fill; height: fill; fade: 72
        focus: group
        highlight: MenuHighlight
        for row in rows {
            SettingRow { ..row }
        }
    }
    text "{help}" { style: body; wrap: true }
    Footer { confirm: "Change"; back: "Back" }
}
"#;

/// The theme of a windowed run, whose UIs make no sound.
const QUIET: &str = "
sound.move: none
sound.confirm: none
sound.back: none
sound.change: none
sound.deny: none
";

fn main() {
    if gg_engine::profile::ENABLED {
        panic!(
            "Tracy's client allocates as it records; run the allocation test without the tracy \
             feature"
        );
    }
    let windowed = std::env::args().any(|arg| arg == "--windowed");
    if windowed && cfg!(feature = "dev") {
        panic!(
            "the watcher of the assets' files, which `dev` adds, allocates as it looks at them: \
             run the windowed check without it, as `cargo test -p gg-engine --test frames -- \
             --windowed`"
        );
    }
    // CI runners without a GPU or Vulkan driver (Windows, macOS) set this. Linux CI runs the test
    // on lavapipe.
    if std::env::var_os("GG_SKIP_GPU_TESTS").is_some_and(|value| !value.is_empty()) {
        println!("the frames test skipped: GG_SKIP_GPU_TESTS is set");
        println!("test frames ... ignored");
        return;
    }
    // Overlays such as Steam's and OBS's load into every instance as implicit layers and can add
    // validation errors. The loader warns of each layer it disables, in a general message.
    // `RUST_LOG` quiets that message by naming only its target, so the rest keeps the default
    // filter. An environment's filter could log, and so allocate, as the frames run (trace level
    // logs every event). Each sound that starts logs too, and the settings' focus makes one a move.
    // SAFETY: no other thread exists yet to read the environment.
    unsafe {
        std::env::set_var("VK_LOADER_LAYERS_DISABLE", "~implicit~");
        let quiet = "gg_gpu::vulkan::general=error,gg_engine::audio=info";
        std::env::set_var("RUST_LOG", quiet);
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("frames");
    write_assets(&dir);
    let scene = Scene {
        dir: dir.clone(),
        quiet: windowed,
        ..Scene::default()
    };
    let app = App::new("Frames")
        .bounce_light()
        .root(&dir)
        .seeded(SEED)
        .headless_step(Tick::DT * 3 / 5)
        .layer(scene);
    // Four threads, so the job system has threads of its own on a two-CPU machine too. No readings
    // of the machine: their thread allocates as it reads, once a second.
    let frames = FRAMES.to_string();
    let size = format!("{}x{}", SIZE[0], SIZE[1]);
    let mut args = vec!["--frames", &frames, "--threads", "4", "--no-system"];
    if !windowed {
        // No tool API: in a development build, its runs watch the assets' files on threads that
        // allocate as they look. See docs/PLAN.md's Deferred.
        args.extend(["--headless", "--no-api", "--size", &size]);
    }
    assert_eq!(
        gg_engine::run_with(app, args),
        ExitCode::SUCCESS,
        "the run failed, as its log says"
    );
    let allocated = std::mem::take(&mut *ALLOCATED.lock().expect("no thread panicked holding it"));
    let how = if windowed { "in a window" } else { "headless" };
    let windows = [
        (COUNTED, "antialiased temporally"),
        (SMAA_COUNTED, "by SMAA"),
        (TOP_DOWN_COUNTED, "seen straight down"),
        (MAP_COUNTED, "as the map"),
        (HELD_COUNTED, "held behind a menu"),
    ];
    for (counted, (frames, antialiased)) in allocated.into_iter().zip(windows) {
        let Some(counted) = counted else {
            panic!("the run ended before its {frames} frames {antialiased} were counted");
        };
        if counted.allocations > 0 {
            panic!("{frames} frames {antialiased} allocated {counted}");
        }
        println!("{frames} frames {how}, {antialiased}, allocated nothing");
    }
    // Headless, every frame renders, so each answer comes back when due, as the world holds. A
    // window's answers may not come back, because a minimized window doesn't render.
    if !windowed {
        let frames = HELD_FROM;
        let [found, missed, outside, astray] =
            [&FOUND, &MISSED, &OUTSIDE, &ASTRAY].map(|count| count.load(Ordering::SeqCst));
        assert_eq!(astray, 0, "answers came back in frames they weren't due");
        assert_eq!(found + missed, frames, "picks at the middle answered");
        assert!(found > 0, "no pick at the middle found an entity");
        assert_eq!(outside, frames, "the picks outside the view answered");
        println!("{found} picks of {} found an entity", found + missed);
    }
}
