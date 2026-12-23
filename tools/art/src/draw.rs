//! Pixel art as text: `.px` files, drawn into sprite sheets (ARCHITECTURE.md's Art).
//!
//! A drawing is RON. Its parts are pictures in rows of characters, each a color of its palette. Its
//! frames lay parts over each other, and its clips play frames:
//!
//! ```ron
//! // A blob that hops.
//! (
//!     pixels_per_metre: 16,
//!     size: (12, 10),
//!     palette: {'k': "#2a1636", 'd': "#2f6f5e", 'm': "#4fae6a", 'l': "#a8e07a", 'w': "#ffffff"},
//!     ramps: ["dml"],
//!     accents: "w",
//!     outline: (key: 'k'),
//!     parts: {
//!         "body": "
//!             . . l l l m . .
//!             . l l m m m m .
//!             l l m m m m d d
//!             m m m m d d d d
//!             . m d d d d d .
//!         ",
//!         "eye": "
//!             w
//!             k
//!         ",
//!     },
//!     frames: {
//!         "low": [(part: "body", at: (2, 4)), (part: "eye", at: (6, 5))],
//!         "high": [(part: "body", at: (2, 2)), (part: "eye", at: (6, 3))],
//!     },
//!     clips: {"hop": (rate: 6, frames: ["low", "low", "high", "high"])},
//! )
//! ```
//!
//! # The drawing
//!
//! | Field | What it is | Default |
//! |---|---|---|
//! | `size` | A frame's pixels, across then down, 1 to 512 | Required |
//! | `palette` | Characters and their colors: `"#rrggbb"`, or a name in the look's palette | Required |
//! | `frames` | Each frame's layers, the farthest back first | None |
//! | `grounds` | Ground by name, as below: 16 joining tiles each, before the frames | None |
//! | `parts` | Pictures by name | None |
//! | `clips` | Animations by name. Without any, each frame is shown by its own name | None |
//! | `look` | The game's look, for its scale, light and named colors | None |
//! | `pixels_per_metre` | The scale, if not the look's | The look's |
//! | `pivot` | The point on the sprite's origin, in pixels from the top left | The bottom's middle, above its outline, or a tile's middle |
//! | `tile` | The side in metres of the tile each frame is, for a `TileMap` | None: sprites |
//! | `ramps` | Shades of one material, from dark to light, such as `"dml"` | None |
//! | `accents` | Characters that may stand as single pixels, such as an eye's glint | None |
//! | `outline` | A line round each frame's shape: its `key`, and the key it takes where light falls, `lit` | None |
//! | `base` | A baked sheet that `base` layers take frames of, from the asset root | None |
//!
//! - **Rows** read from the top. `.` is clear, and spaces between pixels don't count, so columns can
//!   be spaced to line up. A part's rows are all as long as its first.
//! - **A clip** has `frames`, a `rate` a second (8), and `loops` (true). A frame named twice in a row
//!   is held twice as long.
//! - **Counting** starts at 0, for rows, columns and places.
//!
//! # Layers
//!
//! | Field | What it is |
//! |---|---|
//! | `part` | The part it shows |
//! | `base` | The frame of the base it shows instead, as `"run/3"`: a clip or model, and its frame |
//! | `at` | Where its top left is in the frame. A base's origin is on the pivot, moved by `at` |
//! | `flip` | `Across`, `Down` or `Both` |
//! | `pair` | Whether it's drawn again, mirrored across the pivot, as wings and ears are |
//! | `swap` | Characters to draw as others, such as `{'l': 'm'}` for a leg in shade |
//! | `edge` | A character for a line round it where it covers what's behind |
//!
//! # Ground
//!
//! A ground is the 16 pieces of a `TileMap`'s `Joins::Dual`, made from parts of half a tile a side.
//! Some stand in for those left out:
//!
//! | Field | Where it shows |
//! |---|---|
//! | `fill` | Inside, all round it filled |
//! | `top` | Below an open side. Rows past half a tile stand above the ground, as grass does |
//! | `under` | Above an open side. `fill` by default |
//! | `side` | Beside an open side at its right, mirrored for the left. `fill` by default |
//! | `top_corner`, `under_corner` | Where `top` or `under` meets an open side at the right. `top`, and `side` or `under`, by default |
//! | `notch` | Below and left of an open corner. `fill` by default |
//!
//! - `fill`, `top` and `under` may be a tile wide, and `fill` and `side` a tile high, so their
//!   pattern repeats half as often.
//! - The pieces are the sheet's first cells, `<name>_0` to `<name>_15`: 1 for up left filled, 2 up
//!   right, 4 down left and 8 down right.
//!
//! # A base
//!
//! A 3D model can pose the frames. Its bake is drawn several times finer than the art, a whole
//! number of times: a recipe's `fine`. Each pixel takes the ramp or color nearest most of its
//! samples' materials, unlit, then the shade their light says. A ramp's shades share out the light
//! its material has, darkest to lightest. So edges stay hard, and every color is the drawing's.
//! Parts laid over it, such as a face, are kept when the model changes.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};

use gg_api::asset::Meta;
use gg_api::{Failure, Hex, Look, Sheet, SheetClip};

use crate::codes;
use crate::pixel::{Picture, oklab};
use crate::rules::{self, Cell, Set};
use crate::view::{Finding, found};

/// A drawing's extension.
pub const EXTENSION: &str = "px";

/// The most pixels a frame has a side.
const MOST_SIDE: u32 = 512;

/// The most frames a drawing's sheet holds, those a clip holds longer counted again.
const MOST_CELLS: usize = 4096;

/// Pixels round each cell of the sheet that repeat its edge.
const GUTTER: u32 = 1;

/// The most samples across a pixel that a base is drawn finer by.
const MOST_FINE: f32 = 32.0;

/// A map of a drawing, in its file's order. A key given twice is refused.
#[derive(Clone, Debug, PartialEq)]
pub struct Entries<K, V>(pub Vec<(K, V)>);

impl<K, V> Default for Entries<K, V> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<K: PartialEq, V> Entries<K, V> {
    fn find(&self, key: &K) -> Option<usize> {
        self.0.iter().position(|(held, _)| held == key)
    }
}

impl<'de, K, V> Deserialize<'de> for Entries<K, V>
where
    K: Deserialize<'de> + PartialEq + fmt::Debug,
    V: Deserialize<'de>,
{
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Reads<K, V>(std::marker::PhantomData<(K, V)>);
        impl<'de, K, V> Visitor<'de> for Reads<K, V>
        where
            K: Deserialize<'de> + PartialEq + fmt::Debug,
            V: Deserialize<'de>,
        {
            type Value = Entries<K, V>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = Entries::default();
                while let Some((key, value)) = map.next_entry::<K, V>()? {
                    if entries.find(&key).is_some() {
                        return Err(serde::de::Error::custom(format!("{key:?} is given twice")));
                    }
                    entries.0.push((key, value));
                }
                Ok(entries)
            }
        }
        deserializer.deserialize_map(Reads(std::marker::PhantomData))
    }
}

/// A `.px` file, as the module's docs describe it.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Drawing {
    #[serde(default)]
    pub look: Option<String>,
    #[serde(default)]
    pub pixels_per_metre: Option<f32>,
    pub size: [u32; 2],
    #[serde(default)]
    pub pivot: Option<[i32; 2]>,
    #[serde(default)]
    pub tile: Option<f32>,
    #[serde(default)]
    pub base: Option<String>,
    pub palette: Entries<char, String>,
    #[serde(default)]
    pub ramps: Vec<String>,
    #[serde(default)]
    pub accents: String,
    #[serde(default)]
    pub outline: Option<Outline>,
    #[serde(default)]
    pub parts: Entries<String, String>,
    #[serde(default)]
    pub grounds: Entries<String, Ground>,
    #[serde(default)]
    pub frames: Entries<String, Vec<Layer>>,
    #[serde(default)]
    pub clips: Entries<String, Clip>,
}

/// A line one pixel wide round a frame's shape, outside it.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outline {
    pub key: char,
    /// What it takes on the side the look's light falls on, the upper left without a look.
    #[serde(default)]
    pub lit: Option<char>,
}

/// A part or a base's frame, laid in a frame.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layer {
    #[serde(default)]
    pub part: Option<String>,
    #[serde(default)]
    pub base: Option<String>,
    #[serde(default)]
    pub at: [i32; 2],
    #[serde(default)]
    pub flip: Flip,
    #[serde(default)]
    pub pair: bool,
    #[serde(default)]
    pub swap: Entries<char, char>,
    #[serde(default)]
    pub edge: Option<char>,
}

/// The parts of a tile set that joins, by name, as the module's docs say.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ground {
    pub fill: String,
    pub top: String,
    #[serde(default)]
    pub under: Option<String>,
    #[serde(default)]
    pub side: Option<String>,
    #[serde(default)]
    pub top_corner: Option<String>,
    #[serde(default)]
    pub under_corner: Option<String>,
    #[serde(default)]
    pub notch: Option<String>,
}

/// How a layer is mirrored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
pub enum Flip {
    #[default]
    None,
    Across,
    Down,
    Both,
}

/// Frames played in order.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Clip {
    pub frames: Vec<String>,
    #[serde(default = "eight")]
    pub rate: f32,
    #[serde(default = "yes")]
    pub loops: bool,
    /// Metres a second a walk or run goes forward at, for a game to keep its feet from sliding.
    /// 0 for any other.
    #[serde(default)]
    pub speed: f32,
}

fn eight() -> f32 {
    8.0
}

fn yes() -> bool {
    true
}

/// A drawing, drawn.
#[derive(Clone, Debug, PartialEq)]
pub struct Drawn {
    pub sheet: Sheet,
    pub picture: Picture,
    /// Its frames in its file's order, by name, each the frame's pixels alone.
    pub frames: Vec<(String, Picture)>,
    /// What breaks pixel art's rules, and what's cut off or never shown.
    pub findings: Vec<Finding>,
}

impl Drawn {
    /// Writes its sheet at `sheet`, a path without an extension: the picture, its description, and
    /// the picture's ID file, which keeps the ID it has. Returns what it wrote.
    ///
    /// # Errors
    ///
    /// - `pixel.write`: one can't be written.
    /// - `asset.bad_meta`: the ID file there doesn't read.
    pub fn write(&self, sheet: &Path) -> Result<Vec<PathBuf>, Failure> {
        let [picture, described] =
            ["png", Sheet::EXTENSION].map(|extension| sheet.with_added_extension(extension));
        let failed = |path: &Path, error: std::io::Error| {
            let message = format!("{}: can't be written: {error}", path.display());
            Failure::new(codes::PIXEL_WRITE, message)
        };
        if let Some(folder) = sheet.parent() {
            std::fs::create_dir_all(folder).map_err(|error| failed(folder, error))?;
        }
        self.picture.write(&picture)?;
        std::fs::write(&described, self.sheet.text()).map_err(|error| failed(&described, error))?;
        crate::pixel::keep_exact(&picture)?;
        let id = Meta::path(&picture);
        Ok(vec![picture, described, id])
    }
}

/// Pixels by color: 0 is clear, `n` the palette's color `n - 1`.
#[derive(Clone)]
struct Pixels {
    size: [u32; 2],
    keys: Vec<u8>,
}

impl Pixels {
    fn new(size: [u32; 2]) -> Self {
        let keys = vec![0; (size[0] * size[1]) as usize];
        Self { size, keys }
    }

    fn at(&self, x: i64, y: i64) -> Option<usize> {
        let [wide, tall] = self.size.map(i64::from);
        ((0..wide).contains(&x) && (0..tall).contains(&y)).then_some((y * wide + x) as usize)
    }

    fn get(&self, x: i64, y: i64) -> u8 {
        self.at(x, y).map_or(0, |at| self.keys[at])
    }
}

/// The part a frame's pixel came from: its place among the drawing's, and its column and row.
type Source = Option<(usize, [u32; 2])>;

const BESIDE: [[i64; 2]; 4] = [[0, -1], [1, 0], [0, 1], [-1, 0]];

fn bad(message: String) -> Failure {
    Failure::new(codes::PX_BAD, message)
}

impl Drawing {
    /// Reads the drawing at `path`.
    ///
    /// # Errors
    ///
    /// - `px.read`: the file can't be read.
    /// - `px.bad`: its text isn't a drawing's. The message starts with the path, line and column.
    pub fn read(path: &Path) -> Result<Self, Failure> {
        let text = std::fs::read_to_string(path).map_err(|error| {
            let message = format!("can't read the drawing {}: {error}", path.display());
            Failure::new(codes::PX_READ, message)
        })?;
        Self::parse(&text).map_err(|failure| {
            Failure::new(
                failure.code,
                format!("{}:{}", path.display(), failure.message),
            )
        })
    }

    /// Reads a drawing's text.
    ///
    /// # Errors
    ///
    /// - `px.bad`: it isn't a drawing's. The message starts with the line and column.
    pub fn parse(text: &str) -> Result<Self, Failure> {
        let options = ron::Options::default()
            .with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME);
        options.from_str(text).map_err(|error| {
            let at = error.span.end;
            bad(format!("{}:{}: {}", at.line, at.col, error.code))
        })
    }

    /// The names of the files it takes from the asset root: its look's, and its base's sheets.
    pub fn uses(&self) -> Vec<String> {
        let mut uses = Vec::new();
        if let Some(look) = &self.look {
            uses.push(format!("{}/{look}.ron", Look::FOLDER));
        }
        if let Some(base) = &self.base {
            uses.push(format!("{base}.{}", Sheet::EXTENSION));
            uses.push(format!("{base}.png"));
            uses.push(format!("{base}.{FLAT}"));
        }
        uses
    }

    /// Draws it as `name`, with looks from asset root `assets` and its base's files where `find`
    /// says a path from the asset root is.
    ///
    /// # Errors
    ///
    /// - `px.bad`: a size, scale, rate or tile out of range; a color that isn't one; a character,
    ///   part, frame, clip or base it names but doesn't have; a part whose rows differ in length;
    ///   a ground without a tile, or whose parts aren't half of one; more than 4,096 frames, or a
    ///   sheet past 8,192 pixels a side.
    /// - `look.*`: its look doesn't read.
    /// - `px.base`: its base doesn't read, or isn't drawn a whole number of times finer.
    pub fn draw(
        &self,
        name: &str,
        assets: &Path,
        find: &dyn Fn(&str) -> PathBuf,
    ) -> Result<Drawn, Failure> {
        let named = |failure: Failure| {
            Failure::new(failure.code, format!("{name}.px: {}", failure.message))
        };
        self.drawn(name, assets, find).map_err(named)
    }

    fn drawn(
        &self,
        name: &str,
        assets: &Path,
        find: &dyn Fn(&str) -> PathBuf,
    ) -> Result<Drawn, Failure> {
        if !self.size.iter().all(|side| (1..=MOST_SIDE).contains(side)) {
            let [wide, tall] = self.size;
            return Err(bad(format!(
                "`size` is 1 to {MOST_SIDE} a side, not {wide}×{tall}"
            )));
        }
        let look = (self.look.as_deref())
            .map(|look| Look::find(assets, look))
            .transpose()?;
        let scale = match (self.pixels_per_metre, &look) {
            (Some(scale), _) => scale,
            (None, Some(look)) => look.pixels_per_metre,
            (None, None) => {
                return Err(bad("give it a `look` or `pixels_per_metre`".to_owned()));
            }
        };
        if !(scale.is_finite() && scale > 0.0) {
            return Err(bad(format!(
                "`pixels_per_metre` is {scale}, not more than 0"
            )));
        }
        if let Some(tile) = self.tile {
            let side = tile * scale;
            if self.size.iter().any(|&pixels| pixels as f32 != side) {
                let [wide, tall] = self.size;
                return Err(bad(format!(
                    "a tile of {tile} m at {scale} pixels a metre is {side} pixels a side, not \
                     {wide}×{tall}"
                )));
            }
        }
        let inks = Inks::of(self, look.as_ref())?;
        let parts = self.parts_drawn(&inks)?;
        let base = (self.base.as_deref())
            .map(|base| Base::read(base, scale, &inks, find))
            .transpose()?;
        let light = look.as_ref().map_or([-0.6, 0.8], |look| {
            let [x, y, _] = look.light;
            let long = libm::hypotf(x, y).max(f32::EPSILON);
            [x / long, y / long]
        });
        let mut findings = Vec::new();
        let mut frames = Vec::new();
        for (ground, of) in &self.grounds.0 {
            for piece in 0..16 {
                let (mut pixels, from) = self.piece(ground, of, piece, &parts)?;
                self.line(&mut pixels, &inks, light)?;
                frames.push((format!("{ground}_{piece}"), pixels, from));
            }
        }
        for (frame, layers) in &self.frames.0 {
            let drawn = self.frame(frame, layers, &inks, &parts, base.as_ref(), light)?;
            findings.extend(
                (drawn.2.into_iter())
                    .map(|message| found(codes::PX_CUT, format!("{name}: {frame}"), message)),
            );
            frames.push((frame.clone(), drawn.0, drawn.1));
        }
        if frames.is_empty() {
            return Err(bad("it has no `frames` or `grounds`".to_owned()));
        }
        let (cells, clips) = self.cells(name)?;
        let shown = |at: usize| cells.contains(&at);
        let unshown: Vec<&str> = (frames.iter().enumerate())
            .filter(|(at, _)| !shown(*at))
            .map(|(_, (frame, ..))| frame.as_str())
            .collect();
        if !unshown.is_empty() {
            findings.push(found(
                codes::PX_UNUSED,
                name.to_owned(),
                format!("no clip plays the frames {}", unshown.join(", ")),
            ));
        }
        findings.extend(rules::check(&self.set(name, &inks, &frames, &clips)));
        let names: Vec<String> = frames.iter().map(|(frame, ..)| frame.clone()).collect();
        let sheet = self.sheet(name, scale, look.as_ref(), cells.len(), &names, clips)?;
        let pictures: Vec<(String, Picture)> = (frames.iter())
            .map(|(frame, pixels, _)| (frame.clone(), inks.picture(pixels)))
            .collect();
        Ok(Drawn {
            picture: packed(&sheet, &cells, &pictures),
            sheet,
            frames: pictures,
            findings,
        })
    }

    /// Its parts' pixels.
    fn parts_drawn(&self, inks: &Inks) -> Result<Vec<Pixels>, Failure> {
        let drawn = self.parts.0.iter().map(|(part, rows)| {
            let rows: Vec<Vec<char>> = (rows.lines())
                .map(|row| row.chars().filter(|key| !key.is_whitespace()).collect())
                .filter(|row: &Vec<char>| !row.is_empty())
                .collect();
            let wide = rows.first().map_or(0, Vec::len);
            if wide == 0 {
                return Err(bad(format!("part {part:?} has no rows")));
            }
            let size = [wide as u32, rows.len() as u32];
            if size.iter().any(|&side| side > MOST_SIDE) {
                return Err(bad(format!(
                    "part {part:?} is {}×{}, past {MOST_SIDE} a side",
                    size[0], size[1]
                )));
            }
            let mut pixels = Pixels::new(size);
            for (y, row) in rows.iter().enumerate() {
                if row.len() != wide {
                    return Err(bad(format!(
                        "part {part:?}, row {y}: {} pixels, not {wide} as in row 0: {}",
                        row.len(),
                        row.iter().collect::<String>()
                    )));
                }
                for (x, &key) in row.iter().enumerate() {
                    pixels.keys[y * wide + x] = match key {
                        '.' => 0,
                        _ => inks.key(key).map_err(|failure| {
                            let place = format!("part {part:?}, row {y}, column {x}");
                            bad(format!("{place}: {}", failure.message))
                        })?,
                    };
                }
            }
            Ok(pixels)
        });
        drawn.collect()
    }

    /// Lays `layers` over each other: their pixels, where each came from, and what's cut off.
    fn frame(
        &self,
        name: &str,
        layers: &[Layer],
        inks: &Inks,
        parts: &[Pixels],
        base: Option<&Base>,
        light: [f32; 2],
    ) -> Result<(Pixels, Vec<Source>, Vec<String>), Failure> {
        let within = |message: String| bad(format!("frame {name:?}: {message}"));
        let mut frame = Pixels::new(self.size);
        let mut from: Vec<Source> = vec![None; frame.keys.len()];
        let mut cut = Vec::new();
        let pivot = self.origin();
        for layer in layers {
            let mut swaps: [u8; 256] = std::array::from_fn(|key| key as u8);
            for (key, to) in &layer.swap.0 {
                let (key, to) = (inks.key(*key), inks.key(*to));
                let (key, to) = (key.map_err(|it| within(it.message))?, to);
                swaps[usize::from(key)] = to.map_err(|it| within(it.message))?;
            }
            let posed;
            let (pixels, at, part, shown) = match (&layer.part, &layer.base) {
                (Some(part), None) => {
                    let place = self.parts.find(part).ok_or_else(|| {
                        let parts = self.parts.0.iter().map(|(part, _)| part.as_str());
                        within(format!("no part {part:?}; it has {}", listed(parts)))
                    })?;
                    let shown = format!("part {part:?}");
                    (&parts[place], layer.at.map(i64::from), Some(place), shown)
                }
                (None, Some(posing)) => {
                    let base =
                        base.ok_or_else(|| within("a `base` layer, but no `base`".to_owned()))?;
                    let at = [0, 1].map(|axis| i64::from(pivot[axis] + layer.at[axis]));
                    posed = base
                        .posed(posing, inks, self.size, at)
                        .map_err(|failure| within(failure.message))?;
                    (&posed, [0, 0], None, format!("base {posing:?}"))
                }
                _ => return Err(within("a layer has a `part` or a `base`".to_owned())),
            };
            let [wide, tall] = pixels.size.map(i64::from);
            let place = |x: i64, y: i64| {
                let x = match layer.flip {
                    Flip::Across | Flip::Both => wide - 1 - x,
                    Flip::None | Flip::Down => x,
                };
                let y = match layer.flip {
                    Flip::Down | Flip::Both => tall - 1 - y,
                    Flip::None | Flip::Across => y,
                };
                [at[0] + x, at[1] + y]
            };
            let (mut lost, mut covers) = (0, Vec::new());
            for y in 0..tall {
                for x in 0..wide {
                    let key = pixels.get(x, y);
                    if key == 0 {
                        continue;
                    }
                    let [to_x, to_y] = place(x, y);
                    let mirrored = [2 * i64::from(pivot[0]) - 1 - to_x, to_y];
                    let places = [Some([to_x, to_y]), layer.pair.then_some(mirrored)];
                    for [to_x, to_y] in places.into_iter().flatten() {
                        match frame.at(to_x, to_y) {
                            Some(to) => {
                                frame.keys[to] = swaps[usize::from(key)];
                                from[to] = part.map(|part| (part, [x as u32, y as u32]));
                                covers.push([to_x, to_y]);
                            }
                            None => lost += 1,
                        }
                    }
                }
            }
            if lost > 0 {
                cut.push(format!("{shown} has {lost} pixels outside the frame"));
            }
            if let Some(edge) = layer.edge {
                let edge = inks.key(edge).map_err(|it| within(it.message))?;
                let mut own = vec![false; frame.keys.len()];
                for &[x, y] in &covers {
                    own[frame.at(x, y).expect("placed inside")] = true;
                }
                for &[x, y] in &covers {
                    for [across, down] in BESIDE {
                        if let Some(to) = frame.at(x + across, y + down)
                            && !own[to]
                            && frame.keys[to] != 0
                        {
                            (frame.keys[to], from[to]) = (edge, None);
                        }
                    }
                }
            }
        }
        let unlined = self.line(&mut frame, inks, light)?;
        // A tile's shape goes on into the next.
        if unlined > 0 && self.tile.is_none() {
            cut.push(format!(
                "its shape touches the frame's edge, so {unlined} pixels of its outline are \
                 missing: enlarge `size` or move it"
            ));
        }
        Ok((frame, from, cut))
    }

    /// Draws its outline round `frame`'s shape. Returns how many of its pixels fall outside.
    fn line(&self, frame: &mut Pixels, inks: &Inks, light: [f32; 2]) -> Result<u32, Failure> {
        let Some(outline) = self.outline else {
            return Ok(0);
        };
        let key = inks.key(outline.key)?;
        let lit = outline.lit.map(|lit| inks.key(lit)).transpose()?;
        let shape = frame.clone();
        let [wide, tall] = self.size.map(i64::from);
        let mut unlined = 0;
        for y in -1..=tall {
            for x in -1..=wide {
                if shape.get(x, y) != 0 {
                    continue;
                }
                // Away from the shape, x right and y up.
                let (mut touches, mut away) = (false, [0.0, 0.0]);
                for [across, down] in BESIDE {
                    if shape.get(x + across, y + down) != 0 {
                        touches = true;
                        away[0] -= across as f32;
                        away[1] += down as f32;
                    }
                }
                if !touches {
                    continue;
                }
                let facing = away[0] * light[0] + away[1] * light[1] > 0.3;
                match shape.at(x, y) {
                    Some(at) => frame.keys[at] = lit.filter(|_| facing).unwrap_or(key),
                    None => unlined += 1,
                }
            }
        }
        Ok(unlined)
    }

    /// Piece `piece` of ground `name`: each quarter filled is a part by which sides of it are open.
    fn piece(
        &self,
        name: &str,
        ground: &Ground,
        piece: u32,
        parts: &[Pixels],
    ) -> Result<(Pixels, Vec<Source>), Failure> {
        let within = |message: String| bad(format!("ground {name:?}: {message}"));
        let [tile, tall] = self.size;
        if self.tile.is_none() || tile != tall || !tile.is_multiple_of(2) {
            return Err(within(
                "it needs a `tile` of an even number of pixels a side".to_owned(),
            ));
        }
        let half = tile / 2;
        let mut pixels = Pixels::new(self.size);
        let mut from: Vec<Source> = vec![None; pixels.keys.len()];
        // The upper quarters first, so what stands above the lower ones covers them.
        for corner in 0..4u32 {
            let [right, down] = [corner % 2 == 1, corner / 2 == 1];
            let filled = |corner: u32| piece >> corner & 1 == 1;
            if !filled(corner) {
                continue;
            }
            let (beside, over, across) =
                (filled(corner ^ 1), filled(corner ^ 2), filled(corner ^ 3));
            let or = |part: &Option<String>, other: &String| part.as_ref().unwrap_or(other).clone();
            let side = or(&ground.side, &ground.fill);
            let under = or(&ground.under, &ground.fill);
            let part = match (beside, over) {
                (true, true) if across => ground.fill.clone(),
                (true, true) => or(&ground.notch, &ground.fill),
                (true, false) if down => ground.top.clone(),
                (true, false) => under,
                (false, true) => side,
                (false, false) if down => or(&ground.top_corner, &ground.top),
                (false, false) => match (&ground.under_corner, &ground.side) {
                    (Some(corner), _) => corner.clone(),
                    (None, Some(side)) => side.clone(),
                    (None, None) => under,
                },
            };
            let place = self.parts.find(&part).ok_or_else(|| {
                let parts = self.parts.0.iter().map(|(part, _)| part.as_str());
                within(format!("no part {part:?}; it has {}", listed(parts)))
            })?;
            let shown = &parts[place];
            let [wide, high] = shown.size;
            // What stands above the ground, of a part under an open side.
            let above = match !over && down {
                true => high.saturating_sub(half),
                false => 0,
            };
            if !(wide == half || wide == tile)
                || !(high - above == half || high == tile)
                || above > half
            {
                return Err(within(format!(
                    "part {part:?} is {wide}×{high}, not half a tile, {half}×{half}, or a whole \
                     one across"
                )));
            }
            // A quarter shows its own part of a wider picture, and a side open at the left mirrors.
            let mirrored = right && (!beside || (over && !across));
            for y in 0..half + above {
                for x in 0..half {
                    let from_x = match mirrored {
                        true => half - 1 - x,
                        false if wide == tile && right => half + x,
                        false => x,
                    };
                    let from_y = match high - above == tile && down {
                        true => half + y,
                        false => y,
                    };
                    let key = shown.get(i64::from(from_x), i64::from(from_y));
                    if key == 0 {
                        continue;
                    }
                    let to_x = u32::from(right) * half + x;
                    let to_y = (u32::from(down) * half + y) - above;
                    let to = (to_y * tile + to_x) as usize;
                    (pixels.keys[to], from[to]) = (key, Some((place, [from_x, from_y])));
                }
            }
        }
        Ok((pixels, from))
    }

    /// The point on its origin, in pixels from a frame's top left.
    fn origin(&self) -> [i32; 2] {
        let [wide, tall] = self.size.map(|side| side as i32);
        self.pivot.unwrap_or(match self.tile {
            Some(_) => [wide / 2, tall / 2],
            None => [wide / 2, tall - i32::from(self.outline.is_some())],
        })
    }

    /// The frame each cell of its sheet shows, and its clips' cells.
    fn cells(&self, name: &str) -> Result<(Vec<usize>, Vec<SheetClip>), Failure> {
        if self.clips.0.is_empty() {
            let pieces = self.grounds.0.len() * 16;
            return Ok(((0..pieces + self.frames.0.len()).collect(), Vec::new()));
        }
        if self.tile.is_some() {
            return Err(bad(
                "a tile's frames are cells of a map, which plays them by `TileKind::frames`: \
                 leave out `clips`"
                    .to_owned(),
            ));
        }
        let (mut cells, mut clips) = (Vec::new(), Vec::new());
        for (clip, played) in &self.clips.0 {
            if !(played.rate.is_finite() && played.rate > 0.0) {
                return Err(bad(format!(
                    "clip {clip:?}'s rate is {}, not more than 0",
                    played.rate
                )));
            }
            if played.frames.is_empty() {
                return Err(bad(format!("clip {clip:?} has no frames")));
            }
            let first = cells.len() as u32;
            for frame in &played.frames {
                cells.push(self.frames.find(frame).ok_or_else(|| {
                    let frames = self.frames.0.iter().map(|(frame, _)| frame.as_str());
                    bad(format!(
                        "clip {clip:?} plays {frame:?}, which it doesn't have; it has {}",
                        listed(frames)
                    ))
                })?);
            }
            if cells.len() > MOST_CELLS {
                return Err(bad(format!("its clips have over {MOST_CELLS} frames")));
            }
            if !(played.speed.is_finite() && played.speed >= 0.0) {
                return Err(bad(format!(
                    "clip {clip:?}'s speed is {}, not 0 or more",
                    played.speed
                )));
            }
            clips.push(SheetClip {
                speed: played.speed,
                model: name.to_owned(),
                name: clip.clone(),
                first,
                frames: played.frames.len() as u32,
                rate: played.rate,
                loops: played.loops,
            });
        }
        Ok((cells, clips))
    }

    /// The description of its sheet of `cells` cells.
    fn sheet(
        &self,
        name: &str,
        scale: f32,
        look: Option<&Look>,
        cells: usize,
        frames: &[String],
        clips: Vec<SheetClip>,
    ) -> Result<Sheet, Failure> {
        let columns = (1..).find(|side: &usize| side * side >= cells);
        let columns = columns.expect("some square holds them");
        let grid = [columns, cells.div_ceil(columns)].map(|side| side as u32);
        let size = [0, 1].map(|axis| grid[axis] * (self.size[axis] + 2 * GUTTER));
        if size.iter().any(|&side| side > 8192) {
            let [wide, tall] = size;
            return Err(bad(format!(
                "its {cells} frames make a sheet of {wide}×{tall}, past 8,192 pixels a side: \
                 split it"
            )));
        }
        let [wide, tall] = self.size.map(|side| side as f32);
        let [x, y] = self.origin().map(|at| at as f32);
        let models = match clips.is_empty() {
            true => frames.to_vec(),
            false => vec![name.to_owned()],
        };
        let sheet = Sheet {
            look: self.look.clone(),
            models,
            maps: vec!["color".to_owned()],
            size,
            cell: self.size,
            gutter: GUTTER,
            columns: columns as u32,
            directions: 1,
            front: Sheet::AS_MADE,
            tile: self.tile,
            pixels_per_metre: scale,
            y_scale: 1.0,
            span: wide / scale,
            pivot: [x / wide - 0.5, 0.5 - y / tall],
            camera: look.map_or([0.0, 0.0, 0.0, 1.0], Look::rotation),
            glow: 0.0,
            repeats: None,
            crisp: true,
            clips,
        };
        sheet.check()?;
        Ok(sheet)
    }

    /// What the rules check of it.
    fn set(
        &self,
        name: &str,
        inks: &Inks,
        frames: &[(String, Pixels, Vec<Source>)],
        clips: &[SheetClip],
    ) -> Set {
        let cells = frames.iter().map(|(frame, pixels, from)| {
            let from = from.iter().map(|from| {
                from.map(|(part, [x, y])| format!("{:?} row {y}, column {x}", self.parts.0[part].0))
            });
            Cell {
                name: frame.clone(),
                size: pixels.size,
                keys: pixels.keys.clone(),
                from: from.collect(),
            }
        });
        let plays = self.clips.0.iter().zip(clips).map(|((clip, played), _)| {
            let frames = played.frames.iter();
            let cells = frames.filter_map(|frame| self.frames.find(frame)).collect();
            (clip.clone(), cells, played.loops)
        });
        Set {
            name: name.to_owned(),
            colors: (inks.colors.iter())
                .map(|&(key, color)| (key.to_string(), color))
                .collect(),
            ramps: inks.ramps.clone(),
            accents: inks.accents.clone(),
            cells: cells.collect(),
            clips: plays.collect(),
            drawn: true,
            tiles: self.tile.is_some(),
        }
    }
}

/// `names` as a sentence lists them.
fn listed<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let names: Vec<&str> = names.collect();
    match names.is_empty() {
        true => "none".to_owned(),
        false => names.join(", "),
    }
}

/// A drawing's colors. Color `n` is a pixel's `n + 1`.
struct Inks {
    colors: Vec<(char, [u8; 3])>,
    /// Its ramps' pixels, dark to light.
    ramps: Vec<Vec<u8>>,
    accents: Vec<u8>,
}

impl Inks {
    fn of(drawing: &Drawing, look: Option<&Look>) -> Result<Self, Failure> {
        let mut colors = Vec::new();
        for (key, color) in &drawing.palette.0 {
            if *key == '.' || key.is_whitespace() {
                return Err(bad(format!("{key:?} is clear, so it can't be a color")));
            }
            let named = || look.and_then(|look| look.palette.get(color).copied());
            let Hex(color) = Hex::parse(color).or_else(named).ok_or_else(|| {
                let looks = look.map(|look| look.palette.keys().map(String::as_str));
                let known = looks.map_or("none, without a look".to_owned(), listed);
                bad(format!(
                    "{key:?} is {color:?}, neither #rrggbb nor a color of the look's palette: \
                     {known}"
                ))
            })?;
            colors.push((*key, color));
        }
        if colors.is_empty() || colors.len() > 255 {
            return Err(bad(format!(
                "`palette` has 1 to 255 colors, not {}",
                colors.len()
            )));
        }
        let mut inks = Self {
            colors,
            ramps: Vec::new(),
            accents: Vec::new(),
        };
        let keys = |keys: &str| keys.chars().map(|key| inks.key(key)).collect();
        let ramps = drawing.ramps.iter().map(|ramp| keys(ramp)).collect();
        let (ramps, accents): (Result<_, Failure>, Result<_, _>) = (ramps, keys(&drawing.accents));
        (inks.ramps, inks.accents) = (ramps?, accents?);
        Ok(inks)
    }

    /// The pixel `key` stands for.
    fn key(&self, key: char) -> Result<u8, Failure> {
        let at = self.colors.iter().position(|&(held, _)| held == key);
        at.map(|at| at as u8 + 1).ok_or_else(|| {
            let keys: String = self.colors.iter().map(|&(key, _)| key).collect();
            bad(format!("{key:?} isn't in the palette, which has {keys}"))
        })
    }

    /// Its ramps, and each color of none alone. Accents are drawn by hand.
    fn groups(&self) -> Vec<Vec<u8>> {
        let alone = (1..=self.colors.len() as u8).filter(|key| {
            !self.accents.contains(key) && !self.ramps.iter().any(|ramp| ramp.contains(key))
        });
        let ramps = self.ramps.iter().filter(|ramp| !ramp.is_empty()).cloned();
        let groups: Vec<Vec<u8>> = ramps.chain(alone.map(|key| vec![key])).collect();
        match groups.is_empty() {
            true => vec![(1..=self.colors.len() as u8).collect()],
            false => groups,
        }
    }

    fn picture(&self, pixels: &Pixels) -> Picture {
        let rgba = pixels.keys.iter().flat_map(|&key| match key {
            0 => [0; 4],
            _ => {
                let [r, g, b] = self.colors[usize::from(key) - 1].1;
                [r, g, b, 255]
            }
        });
        Picture {
            size: pixels.size,
            pixels: rgba.collect(),
        }
    }
}

/// The sheet's picture: cell `n` shows frame `cells[n]`, its edge repeated in its gutter.
fn packed(sheet: &Sheet, cells: &[usize], frames: &[(String, Picture)]) -> Picture {
    let [across, down] = sheet.size;
    let mut pixels = vec![0; (across * down * 4) as usize];
    let [wide, tall] = sheet.cell;
    for (cell, &frame) in (0u32..).zip(cells) {
        let [left, top] = sheet.cell_at(cell).map(|at| at - GUTTER);
        let from = &frames[frame].1.pixels;
        for y in 0..tall + 2 * GUTTER {
            for x in 0..wide + 2 * GUTTER {
                let near = |at: u32, side: u32| at.saturating_sub(GUTTER).min(side - 1);
                let source = ((near(y, tall) * wide + near(x, wide)) * 4) as usize;
                let to = (((top + y) * across + left + x) * 4) as usize;
                pixels[to..to + 4].copy_from_slice(&from[source..source + 4]);
            }
        }
    }
    Picture {
        size: sheet.size,
        pixels,
    }
}

/// A baked sheet that poses frames.
struct Base {
    name: String,
    sheet: Sheet,
    /// Its colors as the look's studio lights them, which pick a pixel's shade.
    lit: Picture,
    /// Its materials' own colors, which pick its ramp. The lit ones in a sheet without them.
    flat: Option<Picture>,
    /// Its samples across a pixel of the art.
    fine: i64,
    /// Each group of [`Inks::groups`]'s colors, dark to light, and the least and most lightness its
    /// samples have in the whole sheet.
    groups: Vec<(Vec<u8>, [f32; 2])>,
}

/// The lightness left out at each end of a material's own, as its shares: a glint or a crack.
const ENDS: f32 = 0.03;

impl Base {
    fn read(
        name: &str,
        scale: f32,
        inks: &Inks,
        find: &dyn Fn(&str) -> PathBuf,
    ) -> Result<Self, Failure> {
        let failed =
            |message: String| Failure::new(codes::PX_BASE, format!("its base {name:?}: {message}"));
        let sheet = Sheet::read(&find(&format!("{name}.{}", Sheet::EXTENSION)))
            .map_err(|failure| failed(failure.message))?;
        let read = |extension: &str| {
            let picture = Picture::read(&find(&format!("{name}.{extension}")))
                .map_err(|failure| failed(failure.message))?;
            match picture.size == sheet.size {
                true => Ok(picture),
                false => Err(failed(format!(
                    "its {extension} isn't its description's size: bake it again"
                ))),
            }
        };
        let lit = read("png")?;
        let flat = (find(&format!("{name}.{FLAT}")).is_file())
            .then(|| read(FLAT))
            .transpose()?;
        let fine = sheet.pixels_per_metre / scale;
        let whole = fine.round();
        if !(1.0..=MOST_FINE).contains(&whole) || (fine - whole).abs() > 1e-3 {
            return Err(failed(format!(
                "drawn at {} pixels a metre, {fine} times the drawing's {scale}: bake it a whole \
                 number of times finer, 1 to {MOST_FINE}, such as `fine: 8`",
                sheet.pixels_per_metre
            )));
        }
        let mut base = Self {
            name: name.to_owned(),
            sheet,
            lit,
            flat,
            fine: whole as i64,
            groups: inks.groups().into_iter().map(|it| (it, [0.0; 2])).collect(),
        };
        // Every seventh sample says as much as all.
        let mut lights: Vec<Vec<f32>> = vec![Vec::new(); base.groups.len()];
        let mut known = BTreeMap::new();
        for at in (0..base.lit.pixels.len() / 4).step_by(7) {
            if let Some((group, light)) = base.sample(at, inks, &mut known) {
                lights[group].push(light);
            }
        }
        for ((_, ends), mut lights) in base.groups.iter_mut().zip(lights) {
            lights.sort_by(f32::total_cmp);
            let least = (lights.len() as f32 * ENDS) as usize;
            if let Some(most) = lights.len().checked_sub(least + 1) {
                *ends = [lights[least], lights[most]];
            }
        }
        Ok(base)
    }

    /// Sample `at`'s group and lightness, or `None` where it's clear.
    fn sample(&self, at: usize, inks: &Inks, known: &mut Known) -> Option<(usize, f32)> {
        let color = |picture: &Picture| {
            let rgba = &picture.pixels[at * 4..][..4];
            (rgba[3] >= 128).then_some([rgba[0], rgba[1], rgba[2]])
        };
        let lit = color(&self.lit)?;
        let flat = self.flat.as_ref().and_then(color).unwrap_or(lit);
        let (_, light) = *known.entry(lit).or_insert_with(|| self.seen(lit, inks));
        let (group, _) = *known.entry(flat).or_insert_with(|| self.seen(flat, inks));
        Some((group, light))
    }

    /// The group with the color nearest `color`, and its lightness.
    fn seen(&self, color: [u8; 3], inks: &Inks) -> (usize, f32) {
        let lab = oklab(color);
        let far = |key: &u8| {
            let of = oklab(inks.colors[usize::from(*key) - 1].1);
            of.iter()
                .zip(lab)
                .map(|(a, b)| (a - b) * (a - b))
                .sum::<f32>()
        };
        let nearest = (self.groups.iter().enumerate())
            .flat_map(|(at, (keys, _))| keys.iter().map(move |key| (far(key), at)))
            .min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        (nearest.map_or(0, |(_, at)| at), lab[0])
    }

    /// The cell `posing` names, `run/3` or a model.
    fn cell(&self, posing: &str) -> Result<u32, Failure> {
        let (name, frame) = match posing.rsplit_once('/') {
            Some((name, frame)) => {
                let frame = frame.parse::<u32>().map_err(|_| {
                    bad(format!(
                        "base {posing:?} isn't a clip or model and a frame, such as \"run/3\""
                    ))
                })?;
                (name, frame)
            }
            None => (posing, 0),
        };
        let cells = self.sheet.cells();
        let named = cells
            .iter()
            .find(|([model, clip], ..)| match clip.is_empty() {
                true => model == name,
                false => clip == name,
            });
        let Some((_, [first, frames, _], _)) = named else {
            let names = (cells.iter()).map(|([model, clip], ..)| match clip.is_empty() {
                true => model.as_str(),
                false => clip.as_str(),
            });
            return Err(bad(format!(
                "base {:?} has no {name:?}; it has {}",
                self.name,
                listed(names)
            )));
        };
        if frame >= *frames {
            return Err(bad(format!(
                "base {posing:?}: {name:?} has frames 0 to {}",
                frames - 1
            )));
        }
        Ok(first + frame)
    }

    /// `posing`'s frame in `inks`' colors, with its origin at `origin` of a picture of `size`.
    fn posed(
        &self,
        posing: &str,
        inks: &Inks,
        size: [u32; 2],
        origin: [i64; 2],
    ) -> Result<Pixels, Failure> {
        let [left, top] = self.sheet.cell_at(self.cell(posing)?).map(i64::from);
        let [wide, tall] = self.sheet.cell.map(i64::from);
        // The model's origin, in samples from its cell's top left.
        let middle = [
            ((self.sheet.pivot[0] + 0.5) * wide as f32).round() as i64,
            ((0.5 - self.sheet.pivot[1]) * tall as f32).round() as i64,
        ];
        let mut known = BTreeMap::new();
        let mut posed = Pixels::new(size);
        let mut votes = vec![(0u32, 0.0f32); self.groups.len()];
        for y in 0..i64::from(size[1]) {
            for x in 0..i64::from(size[0]) {
                votes.fill((0, 0.0));
                let mut covered = 0;
                for down in 0..self.fine {
                    for across in 0..self.fine {
                        let from_x = (x - origin[0]) * self.fine + across + middle[0];
                        let from_y = (y - origin[1]) * self.fine + down + middle[1];
                        if !(0..wide).contains(&from_x) || !(0..tall).contains(&from_y) {
                            continue;
                        }
                        let at = (top + from_y) * i64::from(self.sheet.size[0]) + left + from_x;
                        if let Some((group, light)) = self.sample(at as usize, inks, &mut known) {
                            covered += 1;
                            votes[group].0 += 1;
                            votes[group].1 += light;
                        }
                    }
                }
                if covered * 2 < self.fine * self.fine {
                    continue;
                }
                let most = (votes.iter().enumerate())
                    .max_by_key(|(at, (count, _))| (*count, usize::MAX - at));
                let (group, &(count, sum)) = most.expect("a palette has a color");
                let at = posed.at(x, y).expect("inside");
                posed.keys[at] = self.shade(group, sum / count as f32);
            }
        }
        tidy(&mut posed);
        Ok(posed)
    }

    /// Group `group`'s color for `light`, a lightness of the model's. The ramp's shades share out
    /// the lightness the material has across the sheet, so a drawing's contrast is its palette's.
    fn shade(&self, group: usize, light: f32) -> u8 {
        let (keys, [least, most]) = &self.groups[group];
        let along = (light - least) / (most - least).max(f32::EPSILON);
        let at = (along.clamp(0.0, 1.0) * keys.len() as f32) as usize;
        keys[at.min(keys.len() - 1)]
    }
}

/// The extension of a base's picture of its materials' own colors.
pub const FLAT: &str = "flat.png";

/// Colors seen before: their group and lightness.
type Known = BTreeMap<[u8; 3], (usize, f32)>;

/// Gives each pixel that stands alone among its 8 neighbors the color most beside it have.
fn tidy(pixels: &mut Pixels) {
    let [wide, tall] = pixels.size.map(i64::from);
    let was = pixels.clone();
    for y in 0..tall {
        for x in 0..wide {
            let key = was.get(x, y);
            if key == 0 {
                continue;
            }
            let around = (-1..=1).flat_map(|down| (-1..=1).map(move |across| [across, down]));
            let alike = around.filter(|&[across, down]| was.get(x + across, y + down) == key);
            if alike.count() > 1 {
                continue;
            }
            let beside = BESIDE.map(|[across, down]| was.get(x + across, y + down));
            let most = (beside.iter()).max_by_key(|key| {
                let count = beside.iter().filter(|other| other == key).count();
                (**key != 0, count, u8::MAX - **key)
            });
            let at = pixels.at(x, y).expect("inside");
            pixels.keys[at] = *most.expect("four sides");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A blob of 4 by 2 with an eye, that hops.
    const BLOB: &str = r##"(
        pixels_per_metre: 8,
        size: (6, 6),
        palette: {'k': "#201020", 'd': "#2f6f5e", 'l': "#a8e07a", 'w': "#ffffff"},
        ramps: ["dl"],
        accents: "w",
        outline: (key: 'k'),
        parts: {
            "body": "
                l l l d
                l d d d
            ",
            "eye": "w",
        },
        frames: {
            "low": [(part: "body", at: (1, 3)), (part: "eye", at: (3, 3))],
            "high": [(part: "body", at: (1, 1), flip: Across, swap: {'l': 'd'})],
        },
        clips: {"hop": (rate: 6, loops: false, speed: 1.5, frames: ["low", "low", "high"])},
    )"##;

    fn draw(text: &str) -> Result<Drawn, Failure> {
        Drawing::parse(text)?.draw("blob", Path::new("."), &|path| PathBuf::from(path))
    }

    /// A frame's pixels as the text of its colors' first letters: `#` for the outline.
    fn text(picture: &Picture) -> Vec<String> {
        let rows = picture.pixels.chunks(picture.size[0] as usize * 4);
        let key = |pixel: &[u8]| match pixel {
            [_, _, _, 0] => '.',
            [0x20, ..] => '#',
            [0x2f, ..] => 'd',
            [0xa8, ..] => 'l',
            _ => 'w',
        };
        rows.map(|row| row.chunks(4).map(key).collect()).collect()
    }

    /// Layers lie over each other, mirrored and in other colors, with a line round the whole.
    #[test]
    fn frames_lay_parts_over_each_other_and_line_them() {
        let drawn = draw(BLOB).expect("draws");
        let [low, high] = [0, 1].map(|at| text(&drawn.frames[at].1));
        assert_eq!(
            low,
            ["......", "......", ".####.", "#llwd#", "#lddd#", ".####."]
        );
        assert_eq!(
            high,
            [".####.", "#dddd#", "#dddd#", ".####.", "......", "......"]
        );
    }

    /// A pair is a layer and its mirror image across the pivot.
    #[test]
    fn a_pair_is_mirrored_across_the_pivot() {
        let high = r#"(part: "body", at: (1, 1), flip: Across, swap: {'l': 'd'})"#;
        assert!(BLOB.contains(high));
        let paired = BLOB
            .replace(high, r#"(part: "wing", at: (1, 1), pair: true)"#)
            .replace(r#""eye": "w","#, r#""eye": "w", "wing": "l d","#);
        let drawn = draw(&paired).expect("draws");
        assert_eq!(text(&drawn.frames[1].1)[1], "#lddl#");
        let aside = draw(&paired.replace("clips:", "pivot: (4, 5), clips:")).expect("draws");
        assert_eq!(text(&aside.frames[1].1)[1], "#ld##d", "one falls outside");
    }

    /// A clip's frames are cells in order, those held longer again, and the sprite stands on the
    /// middle of its base.
    #[test]
    fn a_clips_frames_are_its_sheets_cells() {
        let drawn = draw(BLOB).expect("draws");
        let sheet = &drawn.sheet;
        assert_eq!(
            (sheet.size, sheet.cell, sheet.columns),
            ([16, 16], [6, 6], 2)
        );
        assert_eq!((sheet.span, sheet.pivot), (0.75, [0.0, 0.5 - 5.0 / 6.0]));
        assert!(sheet.crisp);
        let clip = sheet.clip(None, "hop").expect("hop");
        assert_eq!(
            (clip.first, clip.frames, clip.rate, clip.loops, clip.speed),
            (0, 3, 6.0, false, 1.5)
        );
        for (cell, frame) in [(0, 0), (1, 0), (2, 1)] {
            let [left, top] = sheet.cell_at(cell);
            let row = |y: u32| {
                let at = (((top + y) * sheet.size[0] + left) * 4) as usize;
                &drawn.picture.pixels[at..at + 24]
            };
            for y in 0..6 {
                let at = (y * 24) as usize;
                assert_eq!(
                    row(y),
                    &drawn.frames[frame].1.pixels[at..at + 24],
                    "{cell} {y}"
                );
            }
        }
    }

    /// Without clips each frame goes by its own name, and a tile's frames fill their tile.
    #[test]
    fn frames_without_clips_go_by_their_names() {
        let still = BLOB.replace(
            r#"clips: {"hop": (rate: 6, loops: false, speed: 1.5, frames: ["low", "low", "high"])},"#,
            "tile: 0.75,",
        );
        let sheet = draw(&still).expect("draws").sheet;
        assert_eq!(
            (sheet.models, sheet.clips.len()),
            (vec!["low".into(), "high".into()], 0)
        );
        assert_eq!((sheet.tile, sheet.pivot), (Some(0.75), [0.0, 0.0]));
        let wrong = draw(&still.replace("0.75", "1.0")).expect_err("8 pixels a side");
        assert!(
            wrong.message.contains("8 pixels a side"),
            "{}",
            wrong.message
        );
    }

    /// A ground's pieces show the part each quarter's open sides ask for, mirrored to face left.
    #[test]
    fn a_grounds_pieces_come_from_its_parts() {
        let ground = r##"(
            pixels_per_metre: 4, size: (4, 4), tile: 1.0,
            palette: {'d': "#2f6f5e", 'l': "#a8e07a", 'w': "#ffffff"},
            parts: {
                "dirt": "dd dd",
                "grass": "l. ll dd",
                "edge": "dw dw",
                "corner": "lw dw",
            },
            grounds: {"hill": (fill: "dirt", top: "grass", side: "edge", top_corner: "corner")},
            frames: {"coin": [(part: "dirt")]},
        )"##;
        let ground = ground
            .replace("dd dd\"", "dd\ndd\"")
            .replace("l. ll dd", "l.\nll\ndd");
        let ground = ground
            .replace("dw dw\"", "dw\ndw\"")
            .replace("lw dw", "lw\ndw");
        let drawn = draw(&ground).expect("draws");
        let piece = |at: usize| text(&drawn.frames[at].1);
        assert_eq!(drawn.sheet.models.len(), 17);
        assert_eq!(
            (&*drawn.sheet.models[15], &*drawn.sheet.models[16]),
            ("hill_15", "coin")
        );
        assert_eq!(piece(0), ["....", "....", "....", "...."]);
        assert_eq!(piece(15), ["dddd", "dddd", "dddd", "dddd"]);
        assert_eq!(
            piece(12),
            ["....", "l.l.", "llll", "dddd"],
            "a floor, its blades above it"
        );
        assert_eq!(
            piece(5),
            ["dw..", "dw..", "dw..", "dw.."],
            "a wall open at its right"
        );
        assert_eq!(
            piece(10),
            ["..wd", "..wd", "..wd", "..wd"],
            "a wall open at its left"
        );
        assert_eq!(piece(4), ["....", "....", "lw..", "dw.."]);
        assert_eq!(piece(8), ["....", "....", "..wl", "..wd"]);
    }

    /// What's wrong is said with its place in the text.
    #[test]
    fn a_mistake_is_told_by_its_part_and_row() {
        let told = |from: &str, to: &str| {
            assert!(BLOB.contains(from), "{from}");
            let failure = draw(&BLOB.replacen(from, to, 1)).expect_err(to);
            assert_eq!(failure.code, codes::PX_BAD.as_str());
            failure.message
        };
        for (from, to, message) in [
            (
                "l d d d",
                "l d d",
                "part \"body\", row 1: 3 pixels, not 4 as in row 0: ldd",
            ),
            (
                "l d d d",
                "l d z d",
                "part \"body\", row 1, column 2: 'z' isn't in the palette",
            ),
            (
                "part: \"eye\"",
                "part: \"nose\"",
                "frame \"low\": no part \"nose\"; it has body, eye",
            ),
            ("\"low\", \"low\"", "\"up\"", "clip \"hop\" plays \"up\""),
            ("#ffffff", "white", "'w' is \"white\", neither #rrggbb nor"),
            ("'d': \"#2f6f5e\"", "'k': \"#2f6f5e\"", "'k' is given twice"),
            ("size: (6, 6)", "size: (0, 6)", "`size` is 1 to 512"),
            (
                "pixels_per_metre: 8,",
                "",
                "give it a `look` or `pixels_per_metre`",
            ),
        ] {
            let said = told(from, to);
            assert!(said.contains(message), "{said}");
        }
    }

    /// What reaches past the frame is found, with the outline it loses.
    #[test]
    fn a_shape_past_its_frame_is_found() {
        let cut = |drawn: Drawn| {
            let cuts = drawn.findings.into_iter().filter(|it| it.code == "px.cut");
            cuts.map(|it| it.message).collect::<Vec<_>>()
        };
        assert_eq!(cut(draw(BLOB).expect("draws")), Vec::<String>::new());
        let moved = BLOB.replace("at: (1, 3)", "at: (4, 3)");
        let [lost, line] = &cut(draw(&moved).expect("draws"))[..] else {
            panic!("a part and its outline");
        };
        assert!(
            lost.contains("part \"body\" has 4 pixels outside"),
            "{lost}"
        );
        assert!(line.contains("2 pixels of its outline"), "{line}");
    }

    /// A base's pixels take the material most of their samples have, then that ramp's shade.
    #[test]
    fn a_base_is_drawn_in_the_drawings_colors() {
        let dir = std::env::temp_dir().join(format!("gg-px-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a folder");
        // Squares of 2 by 2 pixels, 4 samples each a side: green in two shades, dark, and a sliver.
        let color = |x: u32, y: u32| match (x / 8, y / 8) {
            (0, 0) if (x + y).is_multiple_of(5) => [0x30, 0x20, 0x30, 255],
            (0, 0) => [0xa0, 0xd8, 0x70, 255],
            (1, 0) => [0x35, 0x70, 0x60, 255],
            (0, 1) => [0x24, 0x12, 0x24, 255],
            _ if x == 15 => [0xa0, 0xd8, 0x70, 255],
            _ => [0; 4],
        };
        let pixels = (0..16).flat_map(|y| (0..16).flat_map(move |x| color(x, y)));
        let picture = Picture {
            size: [16, 16],
            pixels: pixels.collect(),
        };
        picture.write(&dir.join("pose.png")).expect("written");
        let sheet = Sheet {
            look: None,
            models: vec!["pose".into()],
            maps: vec!["color".into()],
            size: [16, 16],
            cell: [16, 16],
            gutter: 0,
            columns: 1,
            directions: 1,
            front: Sheet::AS_MADE,
            tile: None,
            pixels_per_metre: 32.0,
            y_scale: 1.0,
            span: 0.5,
            pivot: [0.0, -0.5],
            camera: [0.0, 0.0, 0.0, 1.0],
            glow: 0.0,
            repeats: None,
            crisp: false,
            clips: Vec::new(),
        };
        std::fs::write(dir.join("pose.sheet"), sheet.text()).expect("written");
        let text_of = |posing: &str, scale: &str| {
            let text = format!(
                r##"(pixels_per_metre: {scale}, size: (4, 4), base: "pose",
                    palette: {{'k': "#201020", 'd': "#2f6f5e", 'l': "#a8e07a"}}, ramps: ["dl"],
                    frames: {{"a": [(base: "{posing}")]}})"##
            );
            Drawing::parse(&text)?.draw("blob", &dir, &|path| dir.join(path))
        };
        let drawn = text_of("pose/0", "8").expect("draws");
        assert_eq!(text(&drawn.frames[0].1), ["lldd", "lldd", "##..", "##.."]);
        let unknown = text_of("run/2", "8").expect_err("no run");
        assert!(
            unknown.message.contains("no \"run\"; it has pose"),
            "{}",
            unknown.message
        );
        assert_eq!(text_of("pose", "9").expect_err("not whole").code, "px.base");
        std::fs::remove_dir_all(&dir).expect("removed");
    }
}
