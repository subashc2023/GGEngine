//! Trimmed sheets drawn as the even sheets they hold, by a run embedded in a tool.
//!
//! The same world draws twice: from two sheets as a bake writes them, and from the same two trimmed
//! (`gg_api::Packed`). The captures are the same but for rounding. The world has sprites plain,
//! turned, mirrored, small, snapped, of a map of the sheet and of several cells; clips; a particle; a tile map; and,
//! seen at a tilt, cut and blended billboards, lit, one casting its shadow.
//!
//! It needs a GPU and the validation layer, like the GPU tests do (lavapipe serves).

use std::fs;
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use gg_api::{Client, Packed, Sheet};
use gg_engine::math::{DVec3, Quat, Vec2, Vec3, Vec4};
use gg_engine::{
    Antialiasing, App, Billboard, Context, EmitterShape, Entity, Error, Flipbook, Layer, Light,
    ParticleEmitter, Playback, Projection, Sampler, Sprite, Texture, Tick, Ticker, Ticks, Tile,
    TileMap, Transform, Viewpoint, World, WorldAnimation as _,
};

use crate::png_file::write_png;
use crate::{reference, session};

/// How long to wait before failing rather than hanging. A debug build under validation starts
/// slowly.
const DEADLINE: Duration = Duration::from_secs(60);

/// The view's size the client asks for.
const SIZE: [u32; 2] = [960, 540];

/// The scene the client wants: 2 a scene, the even sheets' first.
static WANTED: AtomicUsize = AtomicUsize::new(0);
/// 1 more than the scene shown for [`SETTLED`] ticks, its clips at their ends.
static SHOWN: AtomicUsize = AtomicUsize::new(0);

const SETTLED: u32 = 20;

/// Cells across a sheet, of 32 by 48 pixels, 2 round each, in 2 rows.
const COLUMNS: u32 = 4;
const CELL: [u32; 2] = [32, 48];
const STRIDE: [u32; 2] = [36, 52];

/// The sheets, without their extension: loose things, and pieces of ground.
const SHEETS: [&str; 2] = ["things", "tiles"];

fn sheet(tile: Option<f32>) -> Sheet {
    Sheet {
        look: None,
        models: (0..COLUMNS * 2).map(|model| format!("m{model}")).collect(),
        maps: ["color", "normal", "shadow"].map(str::to_owned).to_vec(),
        size: [COLUMNS * STRIDE[0], 2 * STRIDE[1]],
        cell: CELL,
        gutter: 2,
        columns: COLUMNS,
        directions: 1,
        front: Sheet::AS_MADE,
        tile,
        pixels_per_metre: 32.0,
        y_scale: 1.0,
        span: 1.0,
        // The ground's square is a cell's lower 32 rows.
        pivot: [0.0, -1.0 / 6.0],
        camera: [0.0, 0.0, 0.0, 1.0],
        glow: 0.0,
        relief: None,
        repeats: None,
        crisp: false,
        clips: Vec::new(),
        packed: None,
    }
}

/// What map `map` of a sheet shows at a pixel of cell `cell`: an oval with a soft edge, its middle and
/// size its cell's own, on the ground's square if the sheet is of `tiles`. Cell 3 of the things is
/// clear, and cell 5 fills its cell. Shadows lie down and right of what casts them.
fn pixel(tiles: bool, map: &str, cell: u32, [x, y]: [u32; 2]) -> [u8; 4] {
    let shadow = map == "shadow";
    let middle = Vec2::new(9.0 + 2.0 * cell as f32, 14.0 + 3.0 * cell as f32);
    let half = Vec2::new(4.0 + cell as f32, 9.0 - cell as f32 * 0.5);
    let at =
        Vec2::new(x as f32, y as f32) + 0.5 - if shadow { Vec2::splat(5.0) } else { Vec2::ZERO };
    let within = 1.0 - ((at - middle) / half).length();
    let ground = tiles && !shadow && y >= 16;
    let alpha = match cell {
        3 if !tiles => 0.0,
        5 => 1.0,
        _ if ground => 1.0,
        _ => (within * 3.0).clamp(0.0, 1.0),
    };
    let alpha = (alpha * 255.0) as u8;
    match map {
        _ if alpha == 0 => Sheet::clear(map),
        "normal" => [(90 + x * 2) as u8, (170 - y) as u8, 220, 255],
        "shadow" => [0, 0, 0, alpha / 2],
        _ => [
            (40 + x * 6) as u8,
            (230 - y * 4) as u8,
            (30 + cell * 28) as u8,
            alpha,
        ],
    }
}

/// Writes sheet `name` of `dir`, trimmed or not.
fn write(dir: &Path, name: &str, tiles: bool, trims: bool) {
    let mut sheet = sheet(tiles.then_some(1.0));
    // A pixel of the even grid, whose gutters repeat its cells' edges.
    let even = |map: &str, [x, y]: [u32; 2]| {
        let cell = y / STRIDE[1] * COLUMNS + x / STRIDE[0];
        let inside = |at: u32, side: u32| at.saturating_sub(2).min(side - 1);
        let at = [
            inside(x % STRIDE[0], CELL[0]),
            inside(y % STRIDE[1], CELL[1]),
        ];
        pixel(tiles, map, cell, at)
    };
    // Each piece's place in the even grid and in the PNG, and its size: side by side in a row.
    let mut pieces: Vec<[[u32; 2]; 3]> = Vec::new();
    if trims {
        let mut cells = Vec::new();
        for cell in 0..COLUMNS * 2 {
            let start = [cell % COLUMNS, cell / COLUMNS];
            let start = [0, 1].map(|axis| start[axis] * STRIDE[axis] + 2);
            let shown = (0..CELL[0] * CELL[1]).map(|at| [at % CELL[0], at / CELL[0]]);
            let shown: Vec<[u32; 2]> = shown
                .filter(|&at| {
                    let maps = ["color", "shadow"];
                    maps.iter().any(|map| pixel(tiles, map, cell, at)[3] > 0)
                })
                .collect();
            if shown.is_empty() {
                cells.push([0; 6]);
                continue;
            }
            let mut boxed = [0; 6];
            let mut piece = [[0; 2]; 3];
            for axis in 0..2 {
                // Whole texels of the second mip, then a clear one round them, or the gutters.
                let least = shown.iter().map(|at| at[axis]).min().expect("shown") & !1;
                let most = (shown.iter().map(|at| at[axis]).max().expect("shown") + 2) & !1;
                let (low, high) = (least.saturating_sub(1), (most + 1).min(CELL[axis]));
                piece[0][axis] = start[axis] + least - 2;
                piece[2][axis] = most - least + 4;
                piece[1][axis] = match axis {
                    0 => pieces.last().map_or(0, |last| last[1][0] + last[2][0]),
                    _ => 0,
                };
                boxed[axis] = low;
                boxed[axis + 2] = high - low;
                boxed[axis + 4] = piece[1][axis] + low + 2 - least;
            }
            cells.push(boxed);
            pieces.push(piece);
        }
        let ends = |axis: usize| {
            pieces
                .iter()
                .map(move |piece| piece[1][axis] + piece[2][axis])
        };
        let size = [0, 1].map(|axis| ends(axis).max().expect("a piece"));
        sheet.packed = Some(Packed { size, cells });
    } else {
        pieces.push([[0; 2], [0; 2], sheet.size]);
    }
    for map in &sheet.maps {
        let extension = match map.as_str() {
            "color" => "png".to_owned(),
            map => format!("{map}.png"),
        };
        write_png(
            &dir.join(name).with_extension(extension),
            sheet.held(),
            |x, y| {
                let piece = pieces.iter().find(|[_, at, size]| {
                    (at[0]..at[0] + size[0]).contains(&x) && (at[1]..at[1] + size[1]).contains(&y)
                });
                match piece {
                    Some([from, at, _]) => even(map, [from[0] + x - at[0], from[1] + y - at[1]]),
                    None => Sheet::clear(map),
                }
            },
        );
    }
    fs::write(dir.join(name).with_extension("sheet"), sheet.text()).expect("the sheet is written");
}

/// Loads the sheets, and sees each scene as it's meant to be seen.
#[derive(Default)]
struct Views {
    /// Its ticks, from when the sheets load until they start.
    scenes: Option<Scenes>,
}

/// Spawns the wanted scene, from the even or the trimmed sheets.
#[derive(Default)]
struct Scenes {
    /// The things' colors and shadows and the tiles' colors, even then trimmed.
    textures: Vec<[Texture; 3]>,
    spawned: Vec<Entity>,
    still: Option<Entity>,
    /// The scene shown, and for how many ticks.
    shown: Option<(usize, u32)>,
}

impl Scenes {
    fn spawn(&mut self, world: &mut World, wanted: usize) {
        for entity in self.spawned.drain(..) {
            world.despawn(entity).expect("it's alive");
        }
        let [things, shadows, tiles] = self.textures[wanted % 2];
        let at = |x: f64, y: f64, scale: [f32; 2]| Transform {
            translation: DVec3::new(x, y, 0.0),
            scale: Vec3::new(scale[0], scale[1], 1.0),
            ..Transform::IDENTITY
        };
        let shown = |cell: usize| world.baked(things, &format!("m{cell}")).expect("a cell");
        let cell = |cell: usize| Sprite {
            texture: Some(things),
            rect: shown(cell).sprite.rect,
            ..Sprite::default()
        };
        let baked = [0, 2].map(shown);
        let mirrored = |sprite: Sprite| Sprite {
            rect: [
                Vec2::new(sprite.rect[1].x, sprite.rect[0].y),
                Vec2::new(sprite.rect[0].x, sprite.rect[1].y),
            ],
            ..sprite
        };
        let sprites = [0, 1, 2, 4, 5, 6].map(cell);
        let mut spawned = Vec::new();
        if wanted / 2 == 0 {
            spawned.push(world.spawn((at(-6.0, 2.0, [2.0, 3.0]), sprites[0])));
            let turned = Transform {
                rotation: Quat::from_rotation_z(0.5),
                ..at(-3.5, 2.0, [2.0, 3.0])
            };
            spawned.push(world.spawn((turned, mirrored(sprites[1]))));
            for (index, sprite) in sprites.into_iter().enumerate() {
                let small = at(-1.6 + 0.4 * index as f64, 3.31, [0.31, 0.47]);
                spawned.push(world.spawn((small, sprite)));
            }
            let clip = Flipbook {
                columns: COLUMNS,
                rows: 2,
                first: 0,
                frames: 3,
                rate: 60.0,
                playback: Playback::Once,
                ..Flipbook::default()
            };
            spawned.push(world.spawn((at(-1.0, 1.5, [1.5, 2.2]), sprites[0], clip)));
            let [_, last] = baked;
            let mut whole = last.transform;
            whole.translation += DVec3::new(0.6, 1.5, 0.0);
            spawned.push(world.spawn((whole, last.sprite, last.flipbook, last.clip)));
            // The four cells of the first row.
            let several = Sprite {
                rect: [Vec2::ZERO, Vec2::new(1.0, 0.5)],
                ..sprites[0]
            };
            spawned.push(world.spawn((at(4.6, 1.9, [4.5, 1.6]), several)));
            let shadow = Sprite {
                texture: Some(shadows),
                ..sprites[1]
            };
            spawned.push(world.spawn((at(-6.0, -2.0, [2.0, 3.0]), shadow)));
            let crisp = Sprite {
                sampler: Sampler::NearestClamp,
                snap: true,
                ..sprites[3]
            };
            spawned.push(world.spawn((at(5.013, -2.027, [2.0, 3.0]), crisp)));
            let map = TileMap {
                sheet: Some(tiles),
                tiles: ["abcd", "bdac", "e  f"].map(str::to_owned).to_vec(),
                legend: "abcdef"
                    .chars()
                    .zip([0, 1, 2, 4, 5, 6])
                    .map(|(symbol, cell)| Tile::new(symbol, cell))
                    .collect::<Vec<_>>()
                    .into(),
                ..TileMap::default()
            };
            // Off the pixels' middles, where the nearest texel would be either of two.
            spawned.push(world.spawn((at(-3.01, -0.607, [1.0, 1.0]), map)));
        } else {
            let floor = Sprite {
                color: Vec4::new(0.6, 0.62, 0.6, 1.0),
                lit: true,
                cutoff: Some(0.5),
                ..Sprite::default()
            };
            spawned.push(world.spawn((at(0.0, 0.0, [14.0, 14.0]), floor)));
            let stands = Billboard {
                pivot: Vec2::new(0.0, -0.5),
            };
            let lit = baked[0].sprite;
            for (x, sprite) in [
                (
                    -2.5,
                    Sprite {
                        cutoff: Some(0.4),
                        ..lit
                    },
                ),
                (
                    0.0,
                    mirrored(Sprite {
                        cutoff: Some(0.4),
                        ..lit
                    }),
                ),
                (
                    2.5,
                    Sprite {
                        rect: sprites[4].rect,
                        ..lit
                    },
                ),
            ] {
                spawned.push(world.spawn((at(x, 0.5, [2.0, 3.0]), sprite, stands)));
            }
        }
        // One particle, which lies along its slow way up. It outlives its emitter, which so stays, and
        // takes each scene's texture.
        let still = ParticleEmitter {
            rate: 0.0,
            burst_size: 1,
            burst_count: 1,
            lifetime: [1e4; 2],
            speed: [1e-3; 2],
            shape: EmitterShape::Cone {
                angle: 0.0,
                radius: 0.0,
            },
            acceleration: Vec3::ZERO,
            size: [2.5; 2],
            color: [Vec4::ONE; 2],
            stretch: 1.0,
            texture: Some(things),
            cells: [COLUMNS, 2],
            ..ParticleEmitter::default()
        };
        match self.still {
            Some(entity) => *world.get_mut(entity).expect("it stays") = still,
            None => self.still = Some(world.spawn((at(2.6, -2.2, [1.0, 1.0]), still))),
        }
        let sun = Transform {
            rotation: Quat::from_rotation_y(0.6) * Quat::from_rotation_x(-0.5),
            ..Transform::IDENTITY
        };
        spawned.push(world.spawn((sun, Light::default())));
        self.spawned = spawned;
    }
}

impl Ticker for Scenes {
    fn tick(&mut self, world: &mut World, _: Tick) {
        let wanted = WANTED.load(Ordering::Relaxed);
        let ticks = match self.shown {
            Some((shown, ticks)) if shown == wanted => ticks + 1,
            _ => {
                self.spawn(world, wanted);
                0
            }
        };
        self.shown = Some((wanted, ticks));
        if ticks == SETTLED {
            SHOWN.store(wanted + 1, Ordering::Relaxed);
        }
    }
}

impl Layer for Views {
    fn load(&mut self, cx: &mut Context) -> Result<(), Error> {
        let mut scenes = Scenes::default();
        for kind in ["even", "trimmed"] {
            let [things, tiles] = SHEETS.map(|name| format!("{kind}/{name}"));
            scenes.textures.push([
                cx.add_texture("things", format!("{things}.png"))?,
                cx.add_texture("shadows", format!("{things}.shadow.png"))?,
                cx.add_texture("tiles", format!("{tiles}.png"))?,
            ]);
        }
        self.scenes = Some(scenes);
        cx.set_antialiasing(Some(Antialiasing::None));
        cx.set_clear_color([0.1, 0.12, 0.2, 1.0]);
        Ok(())
    }

    fn ticks(&mut self) -> Option<Ticks> {
        self.scenes.take().map(Ticks::new)
    }

    fn update(&mut self, cx: &mut Context, _: Duration) {
        cx.set_viewpoint(match WANTED.load(Ordering::Relaxed) / 2 {
            0 => Viewpoint {
                position: DVec3::new(0.0, 0.0, 10.0),
                projection: Projection::Orthographic {
                    height: 8.0,
                    near: 0.1,
                    far: 100.0,
                },
                ..Viewpoint::default()
            },
            _ => Viewpoint {
                position: DVec3::new(0.0, -7.0, 6.0),
                rotation: Quat::from_rotation_x(0.85),
                projection: Projection::Perspective {
                    fov: 0.7,
                    near: 0.1,
                },
            },
        });
    }
}

pub(super) fn run() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("trimmed");
    for (kind, trims) in [("even", false), ("trimmed", true)] {
        let dir = dir.join(kind);
        fs::create_dir_all(&dir).expect("the test's directory is made");
        for (name, tiles) in SHEETS.into_iter().zip([false, true]) {
            write(&dir, name, tiles, trims);
        }
    }
    let app = App::new("Trimmed Test").root(dir).layer(Views::default());
    let status = session::drive(app, "Trimmed Test", ["--embedded"], DEADLINE, check);
    assert_eq!(
        status,
        ExitCode::SUCCESS,
        "the run ended cleanly, without validation messages"
    );
}

/// Captures each scene from the even sheets and from the trimmed ones, and compares the two.
fn check(client: &mut Client) {
    let _view = reference::view(client, SIZE, DEADLINE);
    let mut capture = |wanted: usize| {
        WANTED.store(wanted, Ordering::Relaxed);
        let start = Instant::now();
        while SHOWN.load(Ordering::Relaxed) != wanted + 1 {
            assert!(start.elapsed() < DEADLINE, "scene {wanted} never settled");
            thread::sleep(Duration::from_millis(5));
        }
        reference::capture(client, SIZE).expect("nothing streams")
    };
    for scene in 0..2 {
        let [even, trimmed] = [0, 1].map(|kind| capture(scene * 2 + kind));
        let apart = even.iter().zip(&trimmed).map(|(a, b)| a.abs_diff(*b));
        let most = apart.clone().max().expect("pixels");
        let few = apart.filter(|&apart| apart > 2).count();
        let shown = even.as_chunks::<4>().0;
        let shown = shown.iter().filter(|pixel| **pixel != shown[0]).count();
        assert!(shown > 40_000, "scene {scene} shows {shown} pixels");
        if few <= 40 {
            continue;
        }
        let paths = [("even", &even), ("trimmed", &trimmed)].map(|(kind, pixels)| {
            let name = format!("trimmed-{scene}-{kind}.png");
            let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
            let pixels = pixels.as_chunks::<4>().0;
            write_png(&path, SIZE, |x, y| pixels[(y * SIZE[0] + x) as usize]);
            path.display().to_string()
        });
        panic!(
            "scene {scene} from trimmed sheets differs from the even ones': {few} channels by over \
             2, the most by {most}. See {}",
            paths.join(" and ")
        );
    }
}
