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
//! | `size` | A frame's pixels, across then down, 1 to 512 | Required, except of a kit |
//! | `palette` | Characters and their colors: `"#rrggbb"`, or a name in the look's palette | Required, here or in a kit |
//! | `uses` | Kits: `.px` files, from this one's folder, or the engine's `gg:tiny`, `gg:onebit` and `gg:hd2d`, whose palettes, ramps, accents and parts it has too | None |
//! | `frames` | Each frame's layers, the farthest back first | None |
//! | `grounds` | Ground by name, as below: 16 joining tiles each, before the frames | None |
//! | `walls` | Walls by name, as below: 16 joining pieces each, after the grounds | None |
//! | `parts` | Pictures by name | None |
//! | `clips` | Animations by name. A frame that none plays and no frame lays is a still, shown by its own name | None |
//! | `look` | The game's look, for its scale, light and named colors | None |
//! | `pixels_per_metre` | The scale, if not the look's | The look's |
//! | `pivot` | The point on the sprite's origin, in pixels from the top left | The bottom's middle, above its outline if that isn't open, or a tile's middle |
//! | `tile` | The side in metres of the tile each frame is, for a `TileMap`. A frame taller than its tile stands on it and rises over the row behind | None: sprites |
//! | `ramps` | Shades of one material, from dark to light, such as `"dml"` | None |
//! | `accents` | Characters that may stand as single pixels, such as an eye's glint | None |
//! | `outline` | A line round each frame's shape, as below | None |
//! | `base` | A baked sheet that `base` layers take frames of, from the asset root | None |
//! | `poses` | Layers over every frame of the base's clips, which are then all drawn, as below | None |
//!
//! - **Rows** read from the top. `.` is clear, and spaces between pixels don't count, so columns can
//!   be spaced to line up. A part's rows are all as long as its first.
//! - **A clip** has `frames`, a `rate` a second (8), and `loops` (true). A frame named twice in a row
//!   is held twice as long. One named `fox/run` is the clip `run` of the sheet's model `fox`.
//! - **Counting** starts at 0, for rows, columns and places.
//! - **A kit** is a drawing or a part of one. What this file names itself goes over a kit's of the
//!   same name, and a later kit's over an earlier's. Ramps and accents add up.
//!
//! # The outline
//!
//! | Field | What it is |
//! |---|---|
//! | `key` | Its color |
//! | `wide` | 1 pixel, the default, or 2: every place within 2 across and 2 down of the shape, except the far corners. At 2, pixels drawn in its color by hand are part of the line, so it has none round them |
//! | `lit` | The key it takes on the side the look's light falls on |
//! | `open` | `Down`, `Up`, `Left` or `Right`: the side without a line past the shape's last pixel, as under feet |
//! | `own` | Frames, grounds and walls with a key of their own, such as `{"boulder": 's'}` among wooden things, or `'.'` for no line. `lit` leaves them out |
//!
//! # Layers
//!
//! A layer has one of the first five:
//!
//! | Field | What it is |
//! |---|---|
//! | `part` | A part |
//! | `frame` | A frame above it in the file, without its outline, to lay parts over or `swap` colors of |
//! | `fill` | One color, over `size` pixels: by default the rest of the frame, down and right of `at` |
//! | `base` | A frame of the base, as `"run/3"`: a clip or model, and its frame. `"fox/run/3@1"` says which model's, and which row of the bake's directions, 0 by default |
//! | `clear` | A part whose pixels, of any color, are cut out of what's below. An outline lines the hole |
//! | `at` | Where its top left is in the frame. A base's origin is on the pivot, moved by `at` |
//! | `on` | A color painted on the model as a mark, by its key. The part's middle goes on the mark's, moved by `at`. Where the mark doesn't show, neither does the part |
//! | `flip` | `Across`, `Down` or `Both` |
//! | `pair` | Whether it's drawn again, mirrored across the pivot, as wings and ears are |
//! | `swap` | Characters to draw as others, such as `{'l': 'm'}` for a leg in shade. One the layer doesn't hold is found |
//! | `edge` | A character for a line round it where it covers what's behind, or round the hole it cuts |
//! | `lined` | Whether the outline goes round it where it covers what's behind, as wide and with its corners cut alike: a door or a window in a wall |
//!
//! In a file with a `tile`, what reaches past one side of the frame comes in at the other: left and
//! right, and up and down too where frames are square.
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
//! # Walls
//!
//! A wall seen from above and in front shows its top, and its face where nothing joins it in front.
//! It's the 16 pieces of a `TileMap`'s `Joins::Walls`, made from two parts:
//!
//! | Field | What it is |
//! |---|---|
//! | `top` | The part its top repeats, whose sides go into a tile's |
//! | `face` | The part its face repeats, as wide, and as high as goes into the wall's height |
//! | `rim` | A color for the row inside its top's line at the back and sides, where light catches it. None by default |
//!
//! ```ron
//! // A stone wall a tile high, on tiles of 16 pixels, and a banner to hang on it.
//! (
//!     pixels_per_metre: 16, tile: 1.0, size: (16, 32),
//!     palette: {'k': "#3f2631", 'i': "#52607c", 's': "#8b9bb4", 'l': "#c0cbdc", 'r': "#e84537"},
//!     outline: (key: 'k', wide: 2, open: Down),
//!     parts: {"stone": "s", "bricks": "iiii\nsssi\nsssi\nsssi"},
//!     walls: {"wall": (top: "stone", face: "bricks", rim: 'l')},
//!     frames: {"banner": [(fill: 'r', at: (5, 18), size: (6, 10))]},
//! )
//! ```
//!
//! - It's as high as `size` is taller than the tile.
//! - The drawing's outline goes round its top, the front edge too, and down its face's sides. It's
//!   inside the tile, its corners cut as any outline's are, and `open` is `Down` or left out.
//! - Its patterns line up with the map's tiles, so what a frame draws over the face, in the cell's
//!   lowest rows, meets its bricks.
//! - Its pieces follow the grounds', `<name>_0` to `<name>_15`, by the same numbers.
//!
//! # A base
//!
//! A 3D model can pose the frames. Its bake is drawn several times finer than the art, a whole
//! number of times: a recipe's `fine`. Each pixel takes the ramp or color nearest most of its
//! samples' materials, unlit, then the shade their light says. A ramp's shades share out the light
//! its material has in the whole sheet, darkest to lightest, or by their own lightness for a material
//! that hardly varies. So edges stay hard, and every color is the drawing's.
//! Parts laid over it, such as a face, are kept when the model changes.
//!
//! `poses` draws a whole cast. Every clip of the base becomes one of the drawing, in all the bake's
//! directions, and its layers lie over each frame:
//!
//! ```ron
//! // The town's people: `art/.town/people` is baked from their models, 8 times finer.
//! (
//!     look: "hd2d",
//!     size: (40, 46),
//!     base: "art/.town/people",
//!     uses: ["gg:hd2d"],
//!     outline: (key: 'k', open: Down),
//!     poses: [(part: "eyes", on: '!'), (part: "eye", on: '?')],
//! )
//! ```
//!
//! - Its clips are `fox/run`, or `fox` for a model without any. Their frames are `fox/run/0@0`, as a
//!   `base` layer names them. A frame or clip the file has by that name replaces it.
//! - A mark's color is no pixel's: what's round it shows there. A mark counts where at least half of
//!   the most that any frame shows of it is in sight, so one before a face is gone from its side.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};

use gg_api::asset::Meta;
use gg_api::{Failure, Hex, Look, Sheet, SheetClip};
use gg_diag::Code;

use crate::codes;
use crate::pixel::{Picture, oklab};
use crate::recipe::OWN;
use crate::rules::{self, Cell, Set};
use crate::view::{Finding, found};

/// A drawing's extension.
pub const EXTENSION: &str = "px";

/// The most pixels a frame has a side.
const MOST_SIDE: u32 = 512;

/// The most frames a drawing's sheet holds, those a clip holds longer counted again.
const MOST_CELLS: usize = 4096;

/// Pixels round each cell of the sheet, so a sampler never reads the next. They repeat the edge of
/// what meets others there, and are clear round what an outline ends.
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
    /// 0 of a kit without one.
    #[serde(default)]
    pub size: [u32; 2],
    #[serde(default)]
    pub pivot: Option<[i32; 2]>,
    #[serde(default)]
    pub tile: Option<f32>,
    #[serde(default)]
    pub base: Option<String>,
    #[serde(default)]
    pub uses: Vec<String>,
    #[serde(default)]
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
    pub walls: Entries<String, Wall>,
    #[serde(default)]
    pub frames: Entries<String, Vec<Layer>>,
    #[serde(default)]
    pub clips: Entries<String, Clip>,
    /// The layers over each frame of the base's clips, if it draws them all.
    #[serde(default)]
    pub poses: Option<Vec<Layer>>,
    /// The rows its clips are drawn in and where the first faces, as [`Sheet`] has them, if its
    /// `poses` took its base's.
    #[serde(skip)]
    facing: Option<(u32, f32)>,
    /// The files [`Drawing::read`] found its kits in.
    #[serde(skip)]
    kits: Vec<PathBuf>,
    /// Its palette's colors that are only its kits', which it needn't use.
    #[serde(skip)]
    shared: Vec<char>,
}

/// A line round a frame's shape, outside it.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outline {
    pub key: char,
    /// What it takes on the side the look's light falls on, the upper left without a look.
    #[serde(default)]
    pub lit: Option<char>,
    #[serde(default = "one")]
    pub wide: u32,
    #[serde(default)]
    pub open: Option<Side>,
    /// The key of each frame, ground or wall that has its own, `.` for one without a line.
    #[serde(default)]
    pub own: Entries<String, char>,
}

/// The key in `own` of what has no line.
const NO_LINE: char = '.';

impl Outline {
    /// The key of the line of the frame, ground or wall `name`, if it has one.
    fn of(&self, name: &str) -> Option<char> {
        let own = self.own.0.iter().find(|(own, _)| own == name);
        Some(own.map_or(self.key, |&(_, key)| key)).filter(|&key| key != NO_LINE)
    }
}

/// A side of a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub enum Side {
    Up,
    Right,
    Down,
    Left,
}

/// A part, another frame, a color or a base's frame, laid in a frame.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layer {
    #[serde(default)]
    pub part: Option<String>,
    #[serde(default)]
    pub frame: Option<String>,
    #[serde(default)]
    pub fill: Option<char>,
    #[serde(default)]
    pub size: Option<[u32; 2]>,
    #[serde(default)]
    pub base: Option<String>,
    #[serde(default)]
    pub clear: Option<String>,
    #[serde(default)]
    pub at: [i32; 2],
    /// The color of the mark on the base's model that its middle goes on.
    #[serde(default)]
    pub on: Option<char>,
    #[serde(default)]
    pub flip: Flip,
    #[serde(default)]
    pub pair: bool,
    #[serde(default)]
    pub swap: Entries<char, char>,
    #[serde(default)]
    pub edge: Option<char>,
    #[serde(default)]
    pub lined: bool,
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

/// A wall seen from above and in front, as the module's docs say.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wall {
    pub top: String,
    pub face: String,
    #[serde(default)]
    pub rim: Option<char>,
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

fn one() -> u32 {
    1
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

    /// As `at`, or for one that `wraps`, a place past a side is as far in from the other. A tile
    /// taller than wide stands, so its top meets nothing.
    fn over(&self, [x, y]: [i64; 2], wraps: bool) -> Option<usize> {
        let [wide, tall] = self.size.map(i64::from);
        match wraps {
            true if wide == tall => self.at(x.rem_euclid(wide), y.rem_euclid(tall)),
            true => self.at(x.rem_euclid(wide), y),
            false => self.at(x, y),
        }
    }
}

/// The part a frame's pixel came from: its place among the drawing's, and its column and row.
type Source = Option<(usize, [u32; 2])>;

const BESIDE: [[i64; 2]; 4] = [[0, -1], [1, 0], [0, 1], [-1, 0]];

/// The kits that every drawing can use, by name after [`OWN`].
const KITS: [(&str, &str); 3] = [
    ("tiny", include_str!("kits/tiny.px")),
    ("hd2d", include_str!("kits/hd2d.px")),
    ("onebit", include_str!("kits/onebit.px")),
];

fn bad(message: String) -> Failure {
    Failure::new(codes::PX_BAD, message)
}

impl Drawing {
    /// Reads the drawing at `path`, and the kits it uses.
    ///
    /// # Errors
    ///
    /// - `px.read`: the file or a kit can't be read.
    /// - `px.bad`: its text or a kit's isn't a drawing's, or a kit uses the file that uses it. The
    ///   message starts with the path, then the line and column.
    pub fn read(path: &Path) -> Result<Self, Failure> {
        Self::read_for(path, &mut Vec::new())
    }

    /// Reads the drawing at `path` for `users`, the files that use it, the first one first.
    fn read_for(path: &Path, users: &mut Vec<PathBuf>) -> Result<Self, Failure> {
        let unread = |error: std::io::Error| {
            let message = format!("can't read the drawing {}: {error}", path.display());
            Failure::new(codes::PX_READ, message)
        };
        let text = std::fs::read_to_string(path).map_err(unread)?;
        let own = std::path::absolute(path).map_err(unread)?;
        let mut drawing = Self::parse(&text).map_err(|failure| {
            Failure::new(
                failure.code,
                format!("{}:{}", path.display(), failure.message),
            )
        })?;
        users.push(own.clone());
        // The last first, since what's there already stays.
        for name in drawing.uses.clone().iter().rev() {
            if let Some(kit) = name.strip_prefix(OWN) {
                drawing.share(Self::built_in(kit).map_err(|why| {
                    bad(format!("{}: it uses {name:?}, and {why}", path.display()))
                })?);
                drawing.kits.push(format!("{name}.{EXTENSION}").into());
                continue;
            }
            let mut kit = own.clone();
            kit.pop();
            for part in name.split('/').filter(|&part| part != ".") {
                match part {
                    ".." => _ = kit.pop(),
                    _ => kit.push(part),
                }
            }
            if users.contains(&kit) {
                let message = format!("{}: it uses {name:?}, which uses it", path.display());
                return Err(bad(message));
            }
            drawing.share(Self::read_for(&kit, users)?);
            drawing.kits.push(kit);
        }
        users.pop();
        Ok(drawing)
    }

    /// The engine's own kit `name`, or why there's none.
    fn built_in(name: &str) -> Result<Self, String> {
        let kit = KITS.iter().find(|(known, _)| *known == name);
        let Some((_, text)) = kit else {
            let known: Vec<_> = KITS
                .iter()
                .map(|(name, _)| format!("{OWN}{name}"))
                .collect();
            return Err(format!("the engine's kits are {}", known.join(", ")));
        };
        Ok(Self::parse(text).expect("a test reads every kit of the engine's"))
    }

    /// Takes the colors, parts, ramps and accents of `kit` that it doesn't have.
    fn share(&mut self, kit: Self) {
        for (key, color) in kit.palette.0 {
            if self.palette.find(&key).is_none() {
                self.palette.0.push((key, color));
                self.shared.push(key);
            }
        }
        for (part, rows) in kit.parts.0 {
            if self.parts.find(&part).is_none() {
                self.parts.0.push((part, rows));
            }
        }
        self.ramps.extend(kit.ramps);
        self.accents += &kit.accents;
        self.kits.extend(kit.kits);
    }

    /// Reads a drawing's text alone, without the kits it uses.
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

    /// The files it takes: its look's and its base's sheets by their paths from the asset root, and
    /// its kits by whole paths, which stay themselves when joined to the root. The engine's own kits
    /// are by name, as `gg:tiny.px`.
    pub fn uses(&self) -> Vec<String> {
        let kits = self.kits.iter();
        let mut uses: Vec<String> = kits.map(|kit| kit.to_string_lossy().into_owned()).collect();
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
    ///   a ground or wall without a tile, or whose parts don't fit one; more than 4,096 frames, or a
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
        let whole = self.posed(find).map_err(named)?;
        whole.drawn(name, assets, find).map_err(named)
    }

    /// It with a frame and a clip for each of the base's that its `poses` draw.
    fn posed(&self, find: &dyn Fn(&str) -> PathBuf) -> Result<Cow<'_, Self>, Failure> {
        let Some(over) = &self.poses else {
            return Ok(Cow::Borrowed(self));
        };
        let base = (self.base.as_deref())
            .ok_or_else(|| bad("its `poses` are a `base`'s, and it has none".to_owned()))?;
        let sheet = Base::described(base, find)?;
        let mut whole = self.clone();
        whole.facing = Some((sheet.directions, sheet.front));
        for ([model, clip], [_, frames, _], (rate, loops, speed)) in sheet.cells() {
            let pose = match clip.is_empty() {
                true => model,
                false => format!("{model}/{clip}"),
            };
            let named = (0..sheet.directions)
                .flat_map(|row| (0..frames).map(move |frame| format!("{frame}@{row}")));
            let named: Vec<String> = named.map(|at| format!("{pose}/{at}")).collect();
            for frame in &named {
                if whole.frames.find(frame).is_none() {
                    let posed = Layer {
                        base: Some(frame.clone()),
                        ..Layer::default()
                    };
                    let layers = [posed].into_iter().chain(over.iter().cloned());
                    whole.frames.0.push((frame.clone(), layers.collect()));
                }
            }
            if whole.clips.find(&pose).is_none() {
                let played = Clip {
                    frames: named,
                    // One that stands is a frame, whatever its rate.
                    rate: if rate > 0.0 { rate } else { 1.0 },
                    loops,
                    speed,
                };
                whole.clips.0.push((pose, played));
            }
        }
        Ok(Cow::Owned(whole))
    }

    /// The rows its clips are drawn in.
    fn rows(&self) -> usize {
        self.facing.map_or(1, |(rows, _)| rows.max(1) as usize)
    }

    fn drawn(
        &self,
        name: &str,
        assets: &Path,
        find: &dyn Fn(&str) -> PathBuf,
    ) -> Result<Drawn, Failure> {
        if self.size == [0, 0] {
            return Err(bad(
                "it has no `size`: a kit is drawn by the files that use it".to_owned(),
            ));
        }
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
            let [wide, tall] = self.size;
            if wide as f32 != side || tall < wide {
                return Err(bad(format!(
                    "a tile of {tile} m at {scale} pixels a metre is {side} pixels across and at \
                     least as tall, not {wide}×{tall}"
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
        if let Some(wide) = self.outline.as_ref().map(|outline| outline.wide)
            && !(1..=2).contains(&wide)
        {
            return Err(bad(format!(
                "`outline` is 1 or 2 pixels `wide`, not {wide}"
            )));
        }
        for (own, _) in self.outline.iter().flat_map(|outline| &outline.own.0) {
            let sets = [self.grounds.find(own), self.walls.find(own)];
            if self.frames.find(own).is_none() && sets == [None; 2] {
                let frames = self.frames.0.iter().map(|(frame, _)| frame.as_str());
                return Err(bad(format!(
                    "`outline` has a key for {own:?}, which isn't a frame, ground or wall; it has {}",
                    listed(frames)
                )));
            }
        }
        if let Some((both, _)) =
            (self.walls.0.iter()).find(|(wall, _)| self.grounds.find(wall).is_some())
        {
            return Err(bad(format!("{both:?} is both a ground and a wall")));
        }
        let mut findings = Vec::new();
        let mut frames = Vec::new();
        // Each frame before its outline, for those below it to lay.
        let mut shapes: Vec<(Pixels, Vec<Source>)> = Vec::new();
        for (ground, of) in &self.grounds.0 {
            for piece in 0..16 {
                let (mut pixels, from) = self.piece(ground, of, piece, &parts)?;
                self.line(ground, &mut pixels, &inks, light)?;
                frames.push((format!("{ground}_{piece}"), pixels, from));
            }
        }
        for (wall, of) in &self.walls.0 {
            for piece in 0..16 {
                let (pixels, from) = self.wall_piece(wall, of, piece, &inks, &parts)?;
                frames.push((format!("{wall}_{piece}"), pixels, from));
            }
        }
        for (frame, layers) in &self.frames.0 {
            let (shape, from, mut wrong) =
                self.frame(frame, layers, &inks, &parts, base.as_ref(), &shapes)?;
            let mut pixels = shape.clone();
            let unlined = self.line(frame, &mut pixels, &inks, light)?;
            // A tile's shape goes on into the next.
            if unlined > 0 && self.tile.is_none() {
                let message = format!(
                    "its shape is too near the frame's edge, so {unlined} pixels of its outline \
                     are missing: enlarge `size`, move it, or for a thing that stands, leave the \
                     outline `open: Down`"
                );
                wrong.push((codes::PX_UNLINED, message));
            }
            findings.extend(
                (wrong.into_iter())
                    .map(|(code, message)| found(code, format!("{name}: {frame}"), message)),
            );
            frames.push((frame.clone(), pixels, from.clone()));
            shapes.push((shape, from));
        }
        if frames.is_empty() {
            return Err(bad("it has no `frames`, `grounds` or `walls`".to_owned()));
        }
        let (cells, clips) = self.cells(name)?;
        let forgotten = self.forgotten();
        if !forgotten.is_empty() {
            let message = format!(
                "no clip plays the frames {}, which are named like those one does: add them to it, or \
                 give a still a name of its own",
                forgotten.join(", ")
            );
            findings.push(found(codes::PX_UNUSED, name.to_owned(), message));
        }
        findings.extend(rules::check(&self.set(name, &inks, &frames, &clips)));
        let names: Vec<String> = frames.iter().map(|(frame, ..)| frame.clone()).collect();
        let sheet = self.sheet(scale, look.as_ref(), cells.len(), &names, clips)?;
        let pictures: Vec<(String, Picture)> = (frames.iter())
            .map(|(frame, pixels, _)| (frame.clone(), inks.picture(pixels)))
            .collect();
        Ok(Drawn {
            picture: packed(&sheet, &cells, &pictures, self.meets()),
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

    /// Whether a frame lays frame `name` in it.
    fn lays(&self, name: &str) -> bool {
        let mut layers = self.frames.0.iter().flat_map(|(_, layers)| layers);
        layers.any(|layer| layer.frame.as_deref() == Some(name))
    }

    /// The frames that no clip plays and no frame lays.
    fn stills(&self) -> impl Iterator<Item = (usize, &str)> {
        let played = |frame: &String| {
            self.clips
                .0
                .iter()
                .any(|(_, clip)| clip.frames.contains(frame))
        };
        (self.frames.0.iter().enumerate())
            .filter(move |(_, (frame, _))| !played(frame) && !self.lays(frame))
            .map(|(at, (frame, _))| (at, frame.as_str()))
    }

    /// The stills that look like a clip's frames left out of it: `run 3` beside a clip `run`, or
    /// beside `run 2` in one.
    fn forgotten(&self) -> Vec<&str> {
        let family = |name: &str| {
            let counts = |letter: char| letter.is_ascii_digit() || " _-".contains(letter);
            name.trim_end_matches(counts).to_owned()
        };
        let clips = self.clips.0.iter();
        let families: Vec<String> = clips
            .flat_map(|(name, clip)| clip.frames.iter().chain([name]))
            .map(|name| family(name))
            .collect();
        (self.stills().map(|(_, frame)| frame))
            .filter(|frame| families.contains(&family(frame)))
            .collect()
    }

    /// Lays `layers` over each other, `shapes` being the frames before this one: their pixels, where
    /// each came from, and what's cut off or swaps nothing.
    fn frame(
        &self,
        name: &str,
        layers: &[Layer],
        inks: &Inks,
        parts: &[Pixels],
        base: Option<&Base>,
        shapes: &[(Pixels, Vec<Source>)],
    ) -> Result<(Pixels, Vec<Source>, Told), Failure> {
        let within = |message: String| bad(format!("frame {name:?}: {message}"));
        let mut frame = Pixels::new(self.size);
        let mut from: Vec<Source> = vec![None; frame.keys.len()];
        let mut wrong = Told::new();
        let pivot = self.origin();
        let wraps = self.tile.is_some();
        // The base's frame laid last, and where its origin is.
        let mut posed: Option<(&str, [i64; 2])> = None;
        for layer in layers {
            let mut swaps: [u8; 256] = std::array::from_fn(|key| key as u8);
            for (key, to) in &layer.swap.0 {
                let (key, to) = (inks.key(*key), inks.key(*to));
                let (key, to) = (key.map_err(|it| within(it.message))?, to);
                swaps[usize::from(key)] = to.map_err(|it| within(it.message))?;
            }
            if layer.size.is_some() && layer.fill.is_none() {
                return Err(within("only a `fill` has a `size`".to_owned()));
            }
            let made;
            let mut of: &[Source] = &[];
            if layer.clear.is_some() && !layer.swap.0.is_empty() {
                return Err(within("a `clear` has no colors to `swap`".to_owned()));
            }
            let part = match (&layer.part, &layer.clear) {
                (Some(_), Some(_)) => {
                    return Err(within(
                        "a layer is a `part` or a `clear`, not both".to_owned(),
                    ));
                }
                (part, clear) => part.as_ref().or(clear.as_ref()),
            };
            let shows = (part, &layer.frame, layer.fill, &layer.base);
            let (pixels, at, part, shown) = match shows {
                (Some(part), None, None, None) => {
                    let place = self.parts.find(part).ok_or_else(|| {
                        let parts = self.parts.0.iter().map(|(part, _)| part.as_str());
                        within(format!("no part {part:?}; it has {}", listed(parts)))
                    })?;
                    let shown = format!("part {part:?}");
                    (&parts[place], layer.at.map(i64::from), Some(place), shown)
                }
                (None, Some(frame), None, None) => {
                    let above = &self.frames.0[..shapes.len()];
                    let place = above.iter().position(|(above, _)| above == frame);
                    let place = place.ok_or_else(|| {
                        let above = above.iter().map(|(frame, _)| frame.as_str());
                        within(format!(
                            "no frame {frame:?} above it; there's {}",
                            listed(above)
                        ))
                    })?;
                    of = &shapes[place].1;
                    let shown = format!("frame {frame:?}");
                    (&shapes[place].0, layer.at.map(i64::from), None, shown)
                }
                (None, None, Some(key), None) => {
                    let rest = [0, 1].map(|axis| {
                        let rest = i64::from(self.size[axis]) - i64::from(layer.at[axis]);
                        rest.clamp(1, i64::from(MOST_SIDE)) as u32
                    });
                    let size = layer.size.unwrap_or(rest);
                    if !size.iter().all(|side| (1..=MOST_SIDE).contains(side)) {
                        let [wide, tall] = size;
                        return Err(within(format!(
                            "a fill's `size` is 1 to {MOST_SIDE} a side, not {wide}×{tall}"
                        )));
                    }
                    let mut filled = Pixels::new(size);
                    filled
                        .keys
                        .fill(inks.key(key).map_err(|it| within(it.message))?);
                    made = filled;
                    (
                        &made,
                        layer.at.map(i64::from),
                        None,
                        format!("fill {key:?}"),
                    )
                }
                (None, None, None, Some(posing)) => {
                    let base =
                        base.ok_or_else(|| within("a `base` layer, but no `base`".to_owned()))?;
                    let at = [0, 1].map(|axis| i64::from(pivot[axis] + layer.at[axis]));
                    made = base
                        .posed(posing, inks, self.size, at)
                        .map_err(|failure| within(failure.message))?;
                    posed = Some((posing, at));
                    (&made, [0, 0], None, format!("base {posing:?}"))
                }
                _ => {
                    return Err(within(
                        "a layer has one of `part`, `frame`, `fill`, `base` and `clear`".to_owned(),
                    ));
                }
            };
            let [wide, tall] = pixels.size.map(i64::from);
            let at = match (layer.on, base.zip(posed)) {
                (None, _) => at,
                (Some(_), None) => {
                    return Err(within(
                        "`on` is a mark of a `base` layer's, which comes before it".to_owned(),
                    ));
                }
                (Some(mark), Some((base, (posing, origin)))) => {
                    let mark = inks.key(mark).map_err(|it| within(it.message))?;
                    let mark = inks.colors[usize::from(mark) - 1].1;
                    let Some(middle) = base.mark(posing, mark, origin)? else {
                        continue;
                    };
                    let from = |axis: usize, side: i64| {
                        at[axis] + (middle[axis] - side as f32 / 2.0).round() as i64
                    };
                    [from(0, wide), from(1, tall)]
                }
            };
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
                    let source = match part {
                        Some(part) => Some((part, [x as u32, y as u32])),
                        None => of.get((y * wide + x) as usize).copied().flatten(),
                    };
                    let [to_x, to_y] = place(x, y);
                    let mirrored = [2 * i64::from(pivot[0]) - 1 - to_x, to_y];
                    let places = [Some([to_x, to_y]), layer.pair.then_some(mirrored)];
                    for [to_x, to_y] in places.into_iter().flatten() {
                        match frame.over([to_x, to_y], wraps) {
                            Some(to) => {
                                (frame.keys[to], from[to]) = match &layer.clear {
                                    Some(_) => (0, None),
                                    None => (swaps[usize::from(key)], source),
                                };
                                covers.push([to_x, to_y]);
                            }
                            None => lost += u32::from(layer.clear.is_none()),
                        }
                    }
                }
            }
            if lost > 0 {
                let message = format!("{shown} has {lost} pixels outside the frame");
                wrong.push((codes::PX_CUT, message));
            }
            // A pose of the base needn't show every material.
            let idle: Vec<char> = (layer.swap.0.iter().map(|&(key, _)| key))
                .filter(|&key| layer.base.is_none() && !inks.held(pixels).contains(&key))
                .collect();
            if !idle.is_empty() {
                let message = format!(
                    "{shown} has no {} to `swap`: it holds {}",
                    listed_keys(&idle),
                    listed_keys(&inks.held(pixels))
                );
                wrong.push((codes::PX_UNUSED, message));
            }
            let line = match (&self.outline, layer.lined) {
                (_, false) => None,
                (Some(outline), true) => Some((
                    outline.of(name).unwrap_or(outline.key),
                    lined(i64::from(outline.wide)).collect(),
                )),
                (None, true) => {
                    let message = "is `lined`, and the drawing has no `outline`".to_owned();
                    return Err(within(message));
                }
            };
            let edge = layer.edge.map(|edge| (edge, BESIDE.to_vec()));
            for (edge, near) in line.into_iter().chain(edge) {
                let edge = inks.key(edge).map_err(|it| within(it.message))?;
                let mut own = vec![false; frame.keys.len()];
                for &at in &covers {
                    own[frame.over(at, wraps).expect("placed inside")] = true;
                }
                for &[x, y] in &covers {
                    for [across, down] in &near {
                        if let Some(to) = frame.over([x + across, y + down], wraps)
                            && !own[to]
                            && frame.keys[to] != 0
                        {
                            (frame.keys[to], from[to]) = (edge, None);
                        }
                    }
                }
            }
        }
        Ok((frame, from, wrong))
    }

    /// Draws its outline round the shape of `frame`, the frame or ground `name`. Returns how many of
    /// its pixels fall outside.
    fn line(
        &self,
        name: &str,
        frame: &mut Pixels,
        inks: &Inks,
        light: [f32; 2],
    ) -> Result<u32, Failure> {
        let line = (self.outline.as_ref()).and_then(|outline| Some((outline, outline.of(name)?)));
        let Some((outline, key)) = line else {
            return Ok(0);
        };
        let key = inks.key(key)?;
        let owned = outline.own.0.iter().any(|(own, _)| own == name);
        let lit = outline.lit.filter(|_| !owned);
        let lit = lit.map(|lit| inks.key(lit)).transpose()?;
        let shape = frame.clone();
        let [wide, tall] = self.size.map(i64::from);
        // From the first column and row the shape has to the last.
        let mut ends = [[wide, tall], [-1, -1]];
        for y in 0..tall {
            for x in (0..wide).filter(|&x| shape.get(x, y) != 0) {
                ends = [
                    [ends[0][0].min(x), ends[0][1].min(y)],
                    [ends[1][0].max(x), ends[1][1].max(y)],
                ];
            }
        }
        let open = |x: i64, y: i64| match outline.open {
            None => false,
            Some(Side::Up) => y < ends[0][1],
            Some(Side::Right) => x > ends[1][0],
            Some(Side::Down) => y > ends[1][1],
            Some(Side::Left) => x < ends[0][0],
        };
        let reach = i64::from(outline.wide);
        let near: Vec<[i64; 2]> = lined(reach).collect();
        // What's drawn in a thick line's color, such as the dark under a helmet, would grow to a blob.
        let line = (outline.wide > 1).then_some(key);
        let mut unlined = 0;
        for y in -reach..tall + reach {
            for x in -reach..wide + reach {
                if shape.get(x, y) != 0 || open(x, y) {
                    continue;
                }
                // Away from the shape, x right and y up.
                let (mut touches, mut away) = (false, [0.0f32; 2]);
                for [across, down] in &near {
                    let beside = shape.get(x + across, y + down);
                    if beside != 0 && Some(beside) != line {
                        touches = true;
                        away[0] -= *across as f32;
                        away[1] += *down as f32;
                    }
                }
                if !touches {
                    continue;
                }
                let long = away[0].abs().max(away[1].abs()).max(1.0);
                let facing = (away[0] * light[0] + away[1] * light[1]) / long > 0.3;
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
        if self.tile.is_none() || !tile.is_multiple_of(2) {
            return Err(within(
                "it needs a `tile` of an even number of pixels a side".to_owned(),
            ));
        }
        let half = tile / 2;
        // Its square is the lowest of a frame taller than its tile.
        let head = tall - tile;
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
                    let to_y = (head + u32::from(down) * half + y) - above;
                    let to = (to_y * tile + to_x) as usize;
                    (pixels.keys[to], from[to]) = (key, Some((place, [from_x, from_y])));
                }
            }
        }
        Ok((pixels, from))
    }

    /// Piece `piece` of wall `name`. Each quarter filled shows its top, raised by the wall's height,
    /// and one open in front its face below that, down to the ground.
    fn wall_piece(
        &self,
        name: &str,
        wall: &Wall,
        piece: u32,
        inks: &Inks,
        parts: &[Pixels],
    ) -> Result<(Pixels, Vec<Source>), Failure> {
        let within = |message: String| bad(format!("wall {name:?}: {message}"));
        let [tile, tall] = self.size;
        let high = tall - tile.min(tall);
        if self.tile.is_none() || !tile.is_multiple_of(2) || high == 0 {
            return Err(within(
                "it needs a `tile` of an even number of pixels, and a `size` taller than it by the \
                 wall's height"
                    .to_owned(),
            ));
        }
        let part = |part: &String, [across, down]: [u32; 2], fits: &str| {
            let place = self.parts.find(part).ok_or_else(|| {
                let parts = self.parts.0.iter().map(|(part, _)| part.as_str());
                within(format!("no part {part:?}; it has {}", listed(parts)))
            })?;
            let [wide, tall] = parts[place].size;
            if !across.is_multiple_of(wide) || !down.is_multiple_of(tall) {
                return Err(within(format!(
                    "part {part:?} is {wide}×{tall}, which doesn't repeat into {fits}, \
                     {across}×{down}"
                )));
            }
            Ok((place, [wide, tall].map(i64::from)))
        };
        let top = part(&wall.top, [tile, tile], "a tile")?;
        let face = part(&wall.face, [tile, high], "its face")?;
        let rim = wall.rim.map(|rim| inks.key(rim)).transpose()?;
        let line = (self.outline.as_ref()).and_then(|outline| Some((outline, outline.of(name)?)));
        if let Some((outline, _)) = line
            && !matches!(outline.open, None | Some(Side::Down))
        {
            return Err(within(
                "its `outline` is `open: Down`, or not at all".to_owned(),
            ));
        }
        let reach = line.map_or(0, |(outline, _)| i64::from(outline.wide));
        let ringed = line.is_some_and(|(outline, _)| outline.open.is_none());
        let line = line.map_or(Ok(0), |(_, key)| inks.key(key))?;
        let [tile, high] = [tile, high].map(i64::from);
        let half = tile / 2;
        if half <= reach {
            return Err(within(format!("a tile {tile} pixels across is all line")));
        }
        // On the ground, from the piece's top left. Each quarter goes on past the piece.
        let filled = |x: i64, y: i64| {
            let corner = u32::from(x >= half) | u32::from(y >= half) << 1;
            piece >> corner & 1 == 1
        };
        let within_line = |x: i64, y: i64| {
            let mut near = (-reach..=reach)
                .flat_map(|down| (-reach..=reach).map(move |across| [across, down]));
            filled(x, y) && near.all(|[across, down]| filled(x + across, y + down))
        };
        // A pattern lines up with the map's tiles, whose corner is the piece's middle.
        let patterned = |(place, [wide, tall]): (usize, [i64; 2]), x: i64, y: i64| {
            let [x, y] = [(x + half).rem_euclid(wide), y.rem_euclid(tall)];
            (parts[place].get(x, y), Some((place, [x as u32, y as u32])))
        };
        let mut pixels = Pixels::new(self.size);
        let mut from: Vec<Source> = vec![None; pixels.keys.len()];
        // A row of the top past the piece, under the next one's: a pixel on the edge between them
        // never shows what's behind.
        for y in 0..=tile {
            for x in (0..tile).filter(|&x| filled(x, y)) {
                let shown = if within_line(x, y) {
                    let beside = [[-1, 0], [1, 0], [0, -1]];
                    let lit = |[across, down]: [i64; 2]| !within_line(x + across, y + down);
                    match rim.filter(|_| beside.into_iter().any(lit)) {
                        Some(rim) => (rim, None),
                        None => patterned(top, x, y + half),
                    }
                } else if !filled(x, y + 1)
                    || lined(reach).any(|[across, down]| within_line(x + across, y + down))
                {
                    (line, None)
                } else {
                    // A far corner at the back, as any outline's. At the front its face goes on.
                    continue;
                };
                let to = (y * tile + x) as usize;
                (pixels.keys[to], from[to]) = shown;
            }
        }
        for x in (0..tile).filter(|&x| filled(x, 0) && !filled(x, half)) {
            // How far in it is from the face's end, if the wall ends beside it.
            let beside = if x < half { half } else { half - 1 };
            let ends = !filled(beside, 0);
            let along = if x < half { half - 1 - x } else { x - half };
            for y in 0..high {
                let up = high - 1 - y;
                let [side, foot] = [ends && along < reach, ringed && up < reach];
                let shown = match side || foot {
                    true if side && foot && along + up == 0 => (0, None),
                    true => (line, None),
                    false => patterned(face, x, y),
                };
                let to = ((half + y) * tile + x) as usize;
                (pixels.keys[to], from[to]) = shown;
            }
        }
        Ok((pixels, from))
    }

    /// Whether its frames' sides may meet others', as a tile's do and a backdrop's. What an outline
    /// goes round ends inside its frame.
    fn meets(&self) -> bool {
        self.tile.is_some() || self.outline.is_none()
    }

    /// The point on its origin, in pixels from a frame's top left.
    fn origin(&self) -> [i32; 2] {
        let [wide, tall] = self.size.map(|side| side as i32);
        let line = (self.outline.as_ref()).filter(|outline| outline.open != Some(Side::Down));
        self.pivot.unwrap_or(match self.tile {
            Some(_) => [wide / 2, tall - wide / 2],
            None => [wide / 2, tall - line.map_or(0, |line| line.wide as i32)],
        })
    }

    /// The frame each cell of its sheet shows, and its clips' cells.
    fn cells(&self, name: &str) -> Result<(Vec<usize>, Vec<SheetClip>), Failure> {
        if self.clips.0.is_empty() {
            let pieces = (self.grounds.0.len() + self.walls.0.len()) * 16;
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
            let rows = self.rows();
            if !played.frames.len().is_multiple_of(rows) {
                return Err(bad(format!(
                    "clip {clip:?} has {} frames, which {rows} directions can't share",
                    played.frames.len()
                )));
            }
            let (model, clip) = clip.split_once('/').unwrap_or((name, clip));
            clips.push(SheetClip {
                speed: played.speed,
                model: model.to_owned(),
                name: clip.to_owned(),
                first,
                frames: (played.frames.len() / rows) as u32,
                rate: played.rate,
                loops: played.loops,
            });
        }
        // A still is a clip of one frame, unless a clip has its name.
        for (at, still) in self.stills() {
            if self.clips.0.iter().any(|(clip, _)| clip == still) {
                continue;
            }
            clips.push(SheetClip {
                speed: 0.0,
                model: name.to_owned(),
                name: still.to_owned(),
                first: cells.len() as u32,
                frames: 1,
                rate: 0.0,
                loops: false,
            });
            cells.extend(std::iter::repeat_n(at, self.rows()));
        }
        Ok((cells, clips))
    }

    /// The description of its sheet of `cells` cells.
    fn sheet(
        &self,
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
            false => {
                let mut models: Vec<String> = Vec::new();
                for clip in &clips {
                    if !models.contains(&clip.model) {
                        models.push(clip.model.clone());
                    }
                }
                models
            }
        };
        let (directions, front) = self.facing.unwrap_or((1, Sheet::AS_MADE));
        let sheet = Sheet {
            look: self.look.clone(),
            models,
            maps: vec!["color".to_owned()],
            size,
            cell: self.size,
            gutter: GUTTER,
            columns: columns as u32,
            directions,
            front,
            tile: self.tile,
            pixels_per_metre: scale,
            y_scale: 1.0,
            span: wide / scale,
            pivot: [x / wide - 0.5, 0.5 - y / tall],
            camera: look.map_or([0.0, 0.0, 0.0, 1.0], Look::rotation),
            glow: 0.0,
            relief: None,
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
        // Each direction plays by itself.
        let plays = (self.clips.0.iter().zip(clips)).flat_map(|((clip, played), of)| {
            let rows = played.frames.chunks(of.frames.max(1) as usize);
            rows.map(|frames| {
                let cells = frames.iter().filter_map(|frame| self.frames.find(frame));
                (clip.clone(), cells.collect(), played.loops)
            })
        });
        Set {
            name: name.to_owned(),
            colors: (inks.colors.iter())
                .map(|&(key, color)| (key.to_string(), color))
                .collect(),
            ramps: inks.ramps.clone(),
            accents: inks.accents.clone(),
            shared: self
                .shared
                .iter()
                .filter_map(|&key| inks.key(key).ok())
                .collect(),
            line: (self.outline.iter())
                .flat_map(|outline| {
                    let own = outline.own.0.iter().map(|&(_, key)| key);
                    own.chain([outline.key]).chain(outline.lit)
                })
                .filter_map(|key| inks.key(key).ok())
                .collect(),
            cells: cells.collect(),
            clips: plays.collect(),
            drawn: true,
            wide: self.outline.as_ref().map_or(0, |outline| outline.wide),
            tiles: self.tile.is_some(),
        }
    }
}

/// The places a line `reach` pixels wide takes round a pixel: all within its reach but the far
/// corners, which rounds what it rings.
pub(crate) fn lined(reach: i64) -> impl Iterator<Item = [i64; 2]> {
    (-reach..=reach)
        .flat_map(move |down| (-reach..=reach).map(move |across| [across, down]))
        .filter(move |step| !step.iter().all(|along| along.abs() == reach))
}

/// What's wrong in a frame, before it's known whose it is.
type Told = Vec<(Code, String)>;

/// Characters as a finding names them.
fn listed_keys(keys: &[char]) -> String {
    let quoted: Vec<String> = keys.iter().map(|key| format!("'{key}'")).collect();
    quoted.join(", ")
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
    /// The colors of marks that parts go on, which no pixel takes.
    marks: Vec<u8>,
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
            marks: Vec::new(),
        };
        let keys = |keys: &str| keys.chars().map(|key| inks.key(key)).collect();
        let ramps = drawing.ramps.iter().map(|ramp| keys(ramp)).collect();
        let (ramps, accents): (Result<_, Failure>, Result<_, _>) = (ramps, keys(&drawing.accents));
        let layers = drawing.frames.0.iter().flat_map(|(_, layers)| layers);
        let marks: BTreeSet<char> = layers.filter_map(|layer| layer.on).collect();
        let marks: Result<_, Failure> = marks.into_iter().map(|key| inks.key(key)).collect();
        (inks.ramps, inks.accents, inks.marks) = (ramps?, accents?, marks?);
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

    /// The characters of the colors `pixels` has, in the palette's order.
    fn held(&self, pixels: &Pixels) -> Vec<char> {
        let keys = (1..).zip(&self.colors);
        keys.filter(|(at, _)| pixels.keys.contains(at))
            .map(|(_, &(key, _))| key)
            .collect()
    }

    /// Its ramps, and each color of none alone. Accents are drawn by hand.
    fn groups(&self) -> Vec<Vec<u8>> {
        let alone = (1..=self.colors.len() as u8).filter(|key| {
            !self.accents.contains(key)
                && !self.marks.contains(key)
                && !self.ramps.iter().any(|ramp| ramp.contains(key))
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

/// The sheet's picture: cell `n` shows frame `cells[n]`, its edge repeated in its gutter if it
/// `meets` others there.
///
/// A sprite may show its cell's gutter with it, as a `Flipbook`'s does. An edge repeated there would
/// draw its outline a pixel wider.
fn packed(sheet: &Sheet, cells: &[usize], frames: &[(String, Picture)], meets: bool) -> Picture {
    let [across, down] = sheet.size;
    let mut pixels = vec![0; (across * down * 4) as usize];
    let [wide, tall] = sheet.cell;
    for (cell, &frame) in (0u32..).zip(cells) {
        let [left, top] = sheet.cell_at(cell).map(|at| at - GUTTER);
        let from = &frames[frame].1.pixels;
        let inside = |at: u32, side: u32| (GUTTER..side + GUTTER).contains(&at);
        for y in 0..tall + 2 * GUTTER {
            for x in 0..wide + 2 * GUTTER {
                if !(meets || inside(x, wide) && inside(y, tall)) {
                    continue;
                }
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
    /// The colors of its models' marks, and the most samples of each that a cell shows.
    marks: Vec<([u8; 3], i64)>,
    /// Whether each sample is of a mark or its blurred edge. Empty without marks.
    marked: Vec<bool>,
}

/// The lightness left out at each end of a material's own, as its shares: a glint or a crack.
const ENDS: f32 = 0.03;

/// The samples round a mark that hold some of its color, mixed with what it's painted on.
const BLUR: u32 = 2;

/// The least that a material's lightness varies for its ramp's shades to share it out. One plainer
/// than that, as the skin of a person alone, takes the shades nearest its own.
const PLAIN: f32 = 0.14;

impl Base {
    fn failed(name: &str, message: &str) -> Failure {
        Failure::new(codes::PX_BASE, format!("its base {name:?}: {message}"))
    }

    /// The description of base `name`.
    fn described(name: &str, find: &dyn Fn(&str) -> PathBuf) -> Result<Sheet, Failure> {
        Sheet::read(&find(&format!("{name}.{}", Sheet::EXTENSION)))
            .map_err(|failure| Self::failed(name, &failure.message))
    }

    fn read(
        name: &str,
        scale: f32,
        inks: &Inks,
        find: &dyn Fn(&str) -> PathBuf,
    ) -> Result<Self, Failure> {
        let failed = |message: String| Self::failed(name, &message);
        let sheet = Self::described(name, find)?;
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
            marks: Vec::new(),
            marked: Vec::new(),
        };
        for &key in &inks.marks {
            let mark = inks.colors[usize::from(key) - 1].1;
            let cells = (0..)
                .take_while(|&cell| base.sheet.cell_at(cell)[1] < base.sheet.size[1])
                .map(|cell| base.showing(cell, mark).0);
            let most = cells.max().unwrap_or(0);
            base.marks.push((mark, most));
        }
        base.marked = base.near_marks();
        // Every seventh sample says as much as all.
        let mut lights: Vec<Vec<f32>> = vec![Vec::new(); base.groups.len()];
        let mut known = BTreeMap::new();
        for at in (0..base.lit.pixels.len() / 4).step_by(7) {
            if let Sample::Of(group, light) = base.sample(at, inks, &mut known) {
                lights[group].push(light);
            }
        }
        for ((keys, ends), mut lights) in base.groups.iter_mut().zip(lights) {
            lights.sort_by(f32::total_cmp);
            let least = (lights.len() as f32 * ENDS) as usize;
            if let Some(most) = lights.len().checked_sub(least + 1) {
                *ends = [lights[least], lights[most]];
                if ends[1] - ends[0] < PLAIN {
                    let own = |key: &u8| oklab(inks.colors[usize::from(*key) - 1].1)[0];
                    let own = keys.iter().map(own);
                    *ends = own.fold([f32::MAX, f32::MIN], |[least, most], light| {
                        [least.min(light), most.max(light)]
                    });
                }
            }
        }
        Ok(base)
    }

    /// What sample `at` is of.
    fn sample(&self, at: usize, inks: &Inks, known: &mut Known) -> Sample {
        let color = |picture: &Picture| {
            let rgba = &picture.pixels[at * 4..][..4];
            (rgba[3] >= 128).then_some([rgba[0], rgba[1], rgba[2]])
        };
        let Some(lit) = color(&self.lit) else {
            return Sample::Clear;
        };
        let flat = self.flat.as_ref().and_then(color).unwrap_or(lit);
        if self.marked.get(at) == Some(&true) {
            return Sample::Mark;
        }
        let (_, light) = *known.entry(lit).or_insert_with(|| self.seen(lit, inks));
        let (group, _) = *known.entry(flat).or_insert_with(|| self.seen(flat, inks));
        Sample::Of(group, light)
    }

    /// A model's origin, in samples from its cell's top left.
    fn middle(&self) -> [i64; 2] {
        let [wide, tall] = self.sheet.cell.map(|side| side as f32);
        let [x, y] = self.sheet.pivot;
        [(x + 0.5) * wide, (0.5 - y) * tall].map(|at| at.round() as i64)
    }

    /// The samples of `posing`'s cell, by their places from its model's origin.
    fn samples(&self, posing: &str) -> Result<impl Fn([i64; 2]) -> Option<usize>, Failure> {
        let [left, top] = self.sheet.cell_at(self.cell(posing)?).map(i64::from);
        let [wide, tall] = self.sheet.cell.map(i64::from);
        let middle = self.middle();
        let across = i64::from(self.sheet.size[0]);
        Ok(move |[x, y]: [i64; 2]| {
            let [x, y] = [x + middle[0], y + middle[1]];
            let inside = (0..wide).contains(&x) && (0..tall).contains(&y);
            inside.then_some(((top + y) * across + left + x) as usize)
        })
    }

    /// The middle of the mark of color `mark` in `posing`'s frame, in pixels of a picture that has
    /// its origin at `origin`. `None` if less than half of it shows, as from the side of a face.
    fn mark(
        &self,
        posing: &str,
        mark: [u8; 3],
        origin: [i64; 2],
    ) -> Result<Option<[f32; 2]>, Failure> {
        let (count, sum) = self.showing(self.cell(posing)?, mark);
        let most = self.marks.iter().find(|(known, _)| *known == mark);
        let most = most.map_or(0, |&(_, most)| most);
        let from = self.middle();
        // A sample's middle is half of one past its place.
        let middle = [0, 1].map(|axis| {
            let mean = sum[axis] as f32 / count.max(1) as f32 + 0.5 - from[axis] as f32;
            origin[axis] as f32 + mean / self.fine as f32
        });
        Ok((count > 0 && count * 2 >= most).then_some(middle))
    }

    /// Which samples are of a mark, or within [`BLUR`] of one.
    fn near_marks(&self) -> Vec<bool> {
        let picture = self.flat.as_ref().unwrap_or(&self.lit);
        let mut near = vec![false; picture.pixels.len() / 4 * usize::from(!self.marks.is_empty())];
        let [wide, tall] = picture.size;
        for at in 0..near.len() {
            let rgba = &picture.pixels[at * 4..][..4];
            let is = |&(mark, _): &([u8; 3], i64)| alike(mark, [rgba[0], rgba[1], rgba[2]]);
            if rgba[3] < 128 || !self.marks.iter().any(is) {
                continue;
            }
            let (x, y) = (at as u32 % wide, at as u32 / wide);
            for y in y.saturating_sub(BLUR)..=(y + BLUR).min(tall - 1) {
                for x in x.saturating_sub(BLUR)..=(x + BLUR).min(wide - 1) {
                    near[(y * wide + x) as usize] = true;
                }
            }
        }
        near
    }

    /// The samples of color `mark` in cell `cell`, and the sums of their places in it.
    fn showing(&self, cell: u32, mark: [u8; 3]) -> (i64, [i64; 2]) {
        let picture = self.flat.as_ref().unwrap_or(&self.lit);
        let [left, top] = self.sheet.cell_at(cell);
        let [wide, tall] = self.sheet.cell;
        let (mut count, mut sum) = (0, [0; 2]);
        for y in 0..tall {
            let row = (((top + y) * picture.size[0] + left) * 4) as usize;
            let Some(row) = picture.pixels.get(row..row + wide as usize * 4) else {
                break;
            };
            for (x, rgba) in (0..).zip(row.as_chunks::<4>().0) {
                if rgba[3] >= 128 && alike(mark, [rgba[0], rgba[1], rgba[2]]) {
                    count += 1;
                    sum = [sum[0] + x, sum[1] + i64::from(y)];
                }
            }
        }
        (count, sum)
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

    /// The cell `posing` names: `run/3`, `fox/run/3` or a model, then `@1` for a row but the first.
    fn cell(&self, posing: &str) -> Result<u32, Failure> {
        let (posed, row) = match posing.rsplit_once('@') {
            Some((posed, row)) => (posed, row.parse::<u32>().ok()),
            None => (posing, Some(0)),
        };
        let rows = self.sheet.directions;
        let row = row.filter(|row| *row < rows).ok_or_else(|| {
            bad(format!(
                "base {posing:?}: after `@` is the row it faces, 0 to {}",
                rows - 1
            ))
        })?;
        let (name, frame) = match posed.rsplit_once('/') {
            Some((name, frame)) => {
                let frame = frame.parse::<u32>().map_err(|_| {
                    bad(format!(
                        "base {posing:?} isn't a clip or model and a frame, such as \"run/3\""
                    ))
                })?;
                (name, frame)
            }
            None => (posed, 0),
        };
        let cells = self.sheet.cells();
        let named = cells
            .iter()
            .find(|([model, clip], ..)| match clip.is_empty() {
                true => model == name,
                false => clip == name || name.split_once('/') == Some((model, clip)),
            });
        let Some((_, [first, frames, turn], _)) = named else {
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
        Ok(first + row * turn + frame)
    }

    /// `posing`'s frame in `inks`' colors, with its origin at `origin` of a picture of `size`.
    fn posed(
        &self,
        posing: &str,
        inks: &Inks,
        size: [u32; 2],
        origin: [i64; 2],
    ) -> Result<Pixels, Failure> {
        let samples = self.samples(posing)?;
        let mut known = BTreeMap::new();
        let mut posed = Pixels::new(size);
        let mut votes = vec![(0u32, 0.0f32); self.groups.len()];
        for y in 0..i64::from(size[1]) {
            for x in 0..i64::from(size[0]) {
                votes.fill((0, 0.0));
                let mut covered = 0;
                for down in 0..self.fine {
                    for across in 0..self.fine {
                        let from_x = (x - origin[0]) * self.fine + across;
                        let from_y = (y - origin[1]) * self.fine + down;
                        let Some(at) = samples([from_x, from_y]) else {
                            continue;
                        };
                        match self.sample(at, inks, &mut known) {
                            Sample::Clear => continue,
                            Sample::Mark => {}
                            Sample::Of(group, light) => {
                                votes[group].0 += 1;
                                votes[group].1 += light;
                            }
                        }
                        covered += 1;
                    }
                }
                if covered * 2 < self.fine * self.fine {
                    continue;
                }
                let most = (votes.iter().enumerate())
                    .max_by_key(|(at, (count, _))| (*count, usize::MAX - at));
                let (group, &(count, sum)) = most.expect("a palette has a color");
                let at = posed.at(x, y).expect("inside");
                posed.keys[at] = match count {
                    // A mark alone.
                    0 => posed.get(x - 1, y),
                    _ => self.shade(group, sum / count as f32),
                };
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

/// What a sample of a base is of.
enum Sample {
    Clear,
    Mark,
    /// A material: its group and lightness.
    Of(usize, f32),
}

/// Whether two colors are one that a bake rounded.
fn alike(a: [u8; 3], b: [u8; 3]) -> bool {
    a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 2)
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

    use crate::recipe::{Place, Recipe};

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

    /// A line 2 wide is every place within 2 across and down, except the far corners. Pixels drawn in
    /// its color are part of it, as of one 1 wide they aren't. Its open side has none.
    #[test]
    fn an_outline_is_two_wide_and_open_below() {
        let of = |outline: &str| {
            let text = format!(
                r##"(pixels_per_metre: 8, size: (7, 7), outline: ({outline}),
                    palette: {{'k': "#201020", 'd': "#2f6f5e", 'w': "#ffffff"}},
                    frames: {{"it": [(fill: 'd', at: (3, 3), size: (1, 2)),
                        (fill: 'k', at: (0, 4), size: (1, 1))]}})"##
            );
            draw(&text)
        };
        let whole = of("key: 'k', wide: 2").expect("draws");
        let round = [
            ".......", "..###..", ".#####.", ".##d##.", "###d##.", ".#####.", "..###..",
        ];
        assert_eq!(text(&whole.frames[0].1), round);
        assert_eq!(whole.sheet.pivot[1], 0.5 - 5.0 / 7.0, "above its line");
        let open = of("key: 'k', wide: 2, open: Down").expect("draws");
        assert_eq!(text(&open.frames[0].1)[..5], round[..5]);
        assert_eq!(text(&open.frames[0].1)[5..], [".......", "......."]);
        assert_eq!(open.sheet.pivot[1], -0.5, "it stands on the frame's bottom");
        let lit = of("key: 'k', wide: 2, lit: 'w'").expect("draws");
        assert_eq!(
            text(&lit.frames[0].1)[1..4],
            ["..www..", ".wwww#.", ".wwd##."]
        );
        let thin = of("key: 'k'").expect("draws");
        assert_eq!(
            text(&thin.frames[0].1)[3..6],
            ["#.#d#..", "###d#..", "#..#..."]
        );
        assert!(of("key: 'k', wide: 3").is_err());
    }

    /// A door's line in a wall is the outline's: as wide, its corners cut alike, and none past the
    /// frame. One drawn by hand that cuts them deeper is found.
    #[test]
    fn a_lined_layer_takes_the_outline_inside_a_shape() {
        let of = |outline: &str, layers: &str| {
            draw(&format!(
                r##"(pixels_per_metre: 8, size: (14, 10), {outline}
                    palette: {{'k': "#201020", 'd': "#2f6f5e", 'w': "#ffffff"}},
                    frames: {{"it": [(fill: 'w', at: (2, 2), size: (10, 8)), {layers}]}})"##
            ))
        };
        let line = "outline: (key: 'k', wide: 2, open: Down),";
        let door = "(fill: 'd', at: (5, 6), size: (4, 4), lined: true)";
        let drawn = of(line, door).expect("draws");
        let rows = text(&drawn.frames[0].1);
        assert_eq!(
            rows[3..],
            [
                "##wwwwwwwwww##",
                "##ww######ww##",
                "##w########w##",
                "##w##dddd##w##",
                "##w##dddd##w##",
                "##w##dddd##w##",
                "##w##dddd##w##",
            ]
        );
        let corners = |drawn: &Drawn| {
            let found = drawn.findings.iter().filter(|it| it.code == "px.corners");
            found.map(|it| it.message.clone()).collect::<Vec<_>>()
        };
        assert_eq!(corners(&drawn), [""; 0]);
        let by_hand =
            "(fill: 'k', at: (4, 4), size: (6, 6)), (fill: 'k', at: (3, 6), size: (8, 4)),
                       (fill: 'd', at: (5, 6), size: (4, 4))";
        let told = corners(&of(line, by_hand).expect("draws"));
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains("(3, 5); (10, 5)"), "{told:?}");
        let error = of("", door).expect_err("no outline");
        assert!(error.message.contains("no `outline`"), "{}", error.message);
    }

    /// A gutter shown with its cell doesn't widen an outline: it's clear there. A tile's, and what
    /// has no outline to end it, repeat their edge for what they meet.
    #[test]
    fn only_what_meets_others_fills_its_gutter() {
        let gutter = |fields: &str| {
            let drawn = draw(&format!(
                r##"(pixels_per_metre: 4, size: (4, 4), {fields}
                    palette: {{'k': "#201020", 'd': "#2f6f5e"}},
                    frames: {{"it": [(fill: 'd', at: (1, 1), size: (2, 3))]}})"##
            ))
            .expect("draws");
            let rows = text(&drawn.picture);
            (rows[0].clone(), rows[3].clone(), rows[5].clone())
        };
        let told = |rows: [&str; 3]| (rows[0].into(), rows[1].into(), rows[2].into());
        assert_eq!(
            gutter("outline: (key: 'k', open: Down),"),
            told(["......", ".#dd#.", "......"])
        );
        assert_eq!(
            gutter("outline: (key: 'k', open: Down), tile: 1.0,"),
            told(["..##..", "##dd##", "##dd##"])
        );
        assert_eq!(gutter(""), told(["......", "..dd..", "..dd.."]));
    }

    /// What stands on the frame's bottom loses no outline there, only at the sides left closed.
    #[test]
    fn an_open_side_is_not_cut() {
        let standing = BLOB.replace("at: (1, 3)", "at: (1, 4)");
        let codes = |text: &str| {
            let findings = draw(text).expect("draws").findings.into_iter();
            findings.map(|it| it.code).collect::<Vec<_>>()
        };
        assert_eq!(codes(&standing), ["px.unlined"]);
        let open = standing.replace("key: 'k'", "key: 'k', open: Down");
        assert_eq!(codes(&open), Vec::<&str>::new());
        assert_eq!(
            codes(&open.replace("open: Down", "open: Up")),
            ["px.unlined"]
        );
    }

    /// A frame lies in a later one without its outline, in other colors, under more parts.
    #[test]
    fn a_frame_lies_in_a_later_frame() {
        let high = r#"(part: "body", at: (1, 1), flip: Across, swap: {'l': 'd'})"#;
        let again = r#"(frame: "low", at: (0, -2), swap: {'d': 'l'}), (part: "eye", at: (1, 2))"#;
        assert!(BLOB.contains(high));
        let laid = BLOB.replace(high, again);
        let drawn = draw(&laid).expect("draws");
        assert_eq!(
            text(&drawn.frames[1].1),
            [".####.", "#llwl#", "#wlll#", ".####.", "......", "......"]
        );
        let itself = laid.replace(r#"frame: "low""#, r#"frame: "high""#);
        let said = draw(&itself).expect_err("a loop").message;
        assert!(
            said.contains(r#"no frame "high" above it; there's low"#),
            "{said}"
        );
    }

    /// A frame that no clip plays and no frame lays is a still of the sheet, by its name. One named
    /// like a clip's frames is told as left out.
    #[test]
    fn a_still_stands_beside_clips() {
        let unplayed = BLOB.replace(r#"["low", "low", "high"]"#, r#"["high"]"#);
        let drawn = draw(&unplayed).expect("draws");
        let clips = drawn.sheet.clips.iter();
        let clips: Vec<_> = clips
            .map(|clip| (&*clip.name, clip.first, clip.frames))
            .collect();
        assert_eq!(clips, [("hop", 0, 1), ("low", 1, 1)]);
        assert_eq!(drawn.findings, []);
        let forgotten = unplayed.replace("\"low\"", "\"hop 2\"");
        let findings = draw(&forgotten).expect("draws").findings;
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].code, "px.unused");
        assert!(findings[0].message.contains("hop 2"), "{findings:?}");
        // One that another lays is only a part of it.
        let laid = unplayed.replace(
            r#"(part: "body", at: (1, 1)"#,
            r#"(frame: "low"), (part: "body", at: (1, 1)"#,
        );
        assert_eq!(draw(&laid).expect("draws").sheet.clips.len(), 1);
    }

    /// A clear layer cuts a part's shape out of what's below, and the outline lines the hole.
    #[test]
    fn a_part_is_cut_out() {
        let of = |layer: &str, outline: &str| {
            let text = format!(
                r##"(pixels_per_metre: 8, size: (7, 5), {outline} palette: {{'k': "#201020", 'd': "#2f6f5e",
                    'l': "#a8e07a"}}, parts: {{"eye": "k.\nkk"}},
                    frames: {{"it": [(fill: 'l', at: (1, 0), size: (5, 5)), {layer}]}})"##
            );
            Ok::<_, Failure>(text_of(&draw(&text)?))
        };
        fn text_of(drawn: &Drawn) -> Vec<String> {
            text(&drawn.frames[0].1)
        }
        let cut = of(r#"(clear: "eye", at: (2, 1))"#, "").expect("draws");
        assert_eq!(cut, [".lllll.", ".l.lll.", ".l..ll.", ".lllll.", ".lllll."]);
        let turned = of(r#"(clear: "eye", at: (4, 3), flip: Across, edge: 'd')"#, "");
        assert_eq!(
            turned.expect("draws")[2..],
            [".lllld.", ".llld..", ".lld..."]
        );
        let lined = of(r#"(clear: "eye", at: (2, 1))"#, "outline: (key: 'k'),");
        assert_eq!(lined.expect("draws")[1..3], ["#l#lll#", "#l##ll#"]);
        assert!(of(r#"(clear: "eye", part: "eye")"#, "").is_err());
        assert!(of(r#"(clear: "eye", swap: {'k': 'd'})"#, "").is_err());
    }

    /// A frame may have an outline key of its own, and only a frame there is.
    #[test]
    fn a_frame_has_its_own_outline() {
        let own = BLOB.replace("key: 'k'", "key: 'k', lit: 'l', own: {\"high\": 'd'}");
        let drawn = draw(&own).expect("draws");
        assert!(text(&drawn.frames[0].1).concat().contains('#'));
        let high = text(&drawn.frames[1].1);
        assert_eq!(high[0], ".dddd.");
        assert!(!high.concat().contains(['#', 'l']), "{high:?}");
        let other = draw(&own.replace("\"high\": 'd'", "\"hop\": 'd'"));
        let said = other.expect_err("no such frame").message;
        assert!(said.contains("\"hop\", which isn't a frame"), "{said}");
    }

    /// A fill covers the rest of the frame, or its size.
    #[test]
    fn a_fill_covers_the_frame_or_its_size() {
        let of = |fill: &str| {
            draw(&format!(
                r##"(pixels_per_metre: 8, size: (4, 3), palette: {{'d': "#2f6f5e", 'l': "#a8e07a"}},
                    frames: {{"it": [(fill: 'd'), {fill}]}})"##
            ))
        };
        let shown = |fill: &str| text(&of(fill).expect("draws").frames[0].1);
        assert_eq!(shown("(fill: 'l', at: (1, 1))"), ["dddd", "dlll", "dlll"]);
        assert_eq!(
            shown("(fill: 'l', at: (1, 0), size: (2, 1))"),
            ["dlld", "dddd", "dddd"]
        );
        assert!(of("(fill: 'l', size: (0, 1))").is_err());
        assert!(of("(fill: 'l', part: \"it\")").is_err());
    }

    /// What a tile's layer has past a side comes in at the other. A sprite's is cut.
    #[test]
    fn a_tiles_layers_wrap() {
        let of = |tile: &str| {
            draw(&format!(
                r##"(pixels_per_metre: 4, size: (4, 4), {tile}
                    palette: {{'d': "#2f6f5e", 'l': "#a8e07a"}}, parts: {{"leaf": "ld\nll"}},
                    frames: {{"it": [(part: "leaf", at: (3, -1))]}})"##
            ))
            .expect("draws")
        };
        let tile = of("tile: 1.0,");
        assert_eq!(text(&tile.frames[0].1), ["l..l", "....", "....", "d..l"]);
        assert!(!tile.findings.iter().any(|it| it.code == "px.cut"));
        let sprite = of("");
        assert_eq!(text(&sprite.frames[0].1), ["...l", "....", "....", "...."]);
        assert!(sprite.findings.iter().any(|it| it.code == "px.cut"));
    }

    /// A file has its kits' colors, ramps, accents and parts under its own, and a recipe that draws
    /// it reads its kits too.
    #[test]
    fn a_file_uses_its_kits() {
        let dir = std::env::temp_dir().join(format!("gg-px-kit-{}", std::process::id()));
        let write = |file: &str, text: &str| {
            let path = dir.join("art").join(file);
            std::fs::create_dir_all(path.parent().expect("a folder")).expect("made");
            std::fs::write(&path, text).expect("written");
            path
        };
        write(
            "colors.px",
            r##"(palette: {'d': "#ffffff", 'l': "#a8e07a", 'z': "#123456"}, accents: "l",
                parts: {"leaf": "l"})"##,
        );
        write(
            "town/kit.px",
            r##"(uses: ["../colors.px"], palette: {'d': "#2f6f5e"}, ramps: ["dl"], accents: "d",
                parts: {"leaf": "ld", "stem": "d"})"##,
        );
        let tree = write(
            "town/tree.px",
            r##"(pixels_per_metre: 8, size: (3, 1), uses: ["kit.px"], parts: {"stem": "l"},
                frames: {"it": [(part: "leaf"), (part: "stem", at: (2, 0))]})"##,
        );
        let read = Drawing::read(&tree).expect("reads");
        assert_eq!(
            (&*read.ramps, &*read.accents),
            (&["dl".to_owned()][..], "dl")
        );
        let drawn = read.draw("tree", &dir, &|path| dir.join(path));
        let drawn = drawn.expect("draws");
        assert_eq!(text(&drawn.frames[0].1), ["ldl"]);
        assert!(drawn.findings.is_empty(), "{:?}", drawn.findings);
        let place = Place {
            project: dir.clone(),
            assets: dir.clone(),
            engine: None,
        };
        let recipe = r#"(draw: [(file: "town/tree.px", sheet: "tree")])"#;
        let recipe = Recipe::read(&write("tree.art", recipe)).expect("a recipe");
        assert_eq!(
            place.inputs("tree", &recipe),
            [
                "art/tree.art",
                "art/town/tree.px",
                "art/colors.px",
                "art/town/kit.px"
            ]
        );
        write("colors.px", r#"(uses: ["town/tree.px"])"#);
        let round = Drawing::read(&tree).expect_err("a loop").message;
        assert!(
            round.contains("it uses \"town/tree.px\", which uses it"),
            "{round}"
        );
        let alone = Drawing::parse("()")
            .expect("a kit")
            .draw("kit", &dir, &|_| dir.clone());
        assert!(alone.expect_err("a kit").message.contains("no `size`"));
        std::fs::remove_dir_all(&dir).expect("removed");
    }

    /// The engine's own kits read, and a person made of `gg:tiny`'s parts has nothing to mend.
    #[test]
    fn the_engines_kits_draw() {
        for (name, _) in KITS {
            Drawing::built_in(name).expect("reads");
        }
        let dir = std::env::temp_dir().join(format!("gg-px-own-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("made");
        let path = dir.join("squire.px");
        let write = |text: &str| std::fs::write(&path, text).expect("written");
        write(
            r#"(pixels_per_metre: 16, size: (16, 16), uses: ["gg:tiny"],
                outline: (key: 'k', wide: 2, open: Down), frames: {"squire": [
                (part: "mail", at: (3, 10)), (part: "belt", at: (5, 13)),
                (part: "leg", at: (5, 14), pair: true), (part: "hand", at: (2, 12), pair: true),
                (part: "face", at: (4, 5)), (part: "hair", at: (4, 3))]})"#,
        );
        let read = Drawing::read(&path).expect("reads");
        assert_eq!(read.uses(), ["gg:tiny.px"]);
        let drawn = read.draw("squire", &dir, &|path| dir.join(path));
        let drawn = drawn.expect("draws");
        assert!(drawn.findings.is_empty(), "{:?}", drawn.findings);
        write(r#"(uses: ["gg:tinny"])"#);
        let why = Drawing::read(&path).expect_err("no such kit").message;
        assert!(
            why.ends_with("the engine's kits are gg:tiny, gg:hd2d, gg:onebit"),
            "{why}"
        );
        std::fs::remove_dir_all(&dir).expect("removed");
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
        let wrong = draw(&still.replace("0.75", "1.0")).expect_err("8 pixels across");
        assert!(
            wrong.message.contains("8 pixels across"),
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

    /// A wall a tile of 8 pixels across and half a tile high, in a line 2 wide.
    const WALL: &str = r##"(
        pixels_per_metre: 8, size: (8, 12), tile: 1.0,
        palette: {'k': "#20162a", 's': "#2f6f5e", 'l': "#a8e07a", 'b': "#ffffff"},
        outline: (key: 'k', wide: 2, open: Down),
        parts: {"stone": "s", "bricks": "bsss\nssbs"},
        walls: {"wall": (top: "stone", face: "bricks", rim: 'l')},
        frames: {"nail": [(fill: 'l', at: (3, 9), size: (2, 2))]},
    )"##;

    /// [`WALL`], its rows broken as a file's are.
    fn wall() -> String {
        WALL.replace("\\n", "\n")
    }

    /// Every edge of a wall's top has the drawing's line, in front too, over its face. Its far
    /// corners at the back are cut as any outline's, and its face's sides are lined to the ground.
    #[test]
    fn a_walls_pieces_are_lined_on_every_side() {
        let drawn = draw(&wall()).expect("draws");
        let piece = |at: usize| text(&drawn.frames[at].1);
        assert_eq!(drawn.sheet.models.len(), 17);
        assert_eq!(&*drawn.sheet.models[15], "wall_15");
        assert_eq!(drawn.sheet.pivot, [0.0, 0.5 - 8.0 / 12.0]);
        let clear = "........";
        assert_eq!(piece(0), [clear; 12]);
        let front = ["dddddddd", "dddddddd", "########", "########"];
        let face = ["wdddwddd", "ddwdddwd", "wdddwddd", "ddwdddwd"];
        assert_eq!(piece(3), [&front[..], &face, &[clear; 4]].concat());
        assert_eq!(
            piece(8)[4..9],
            [".....###", "....####", "....##ll", "....##ld", "....##ld"],
            "an end's back corner"
        );
        assert_eq!(
            piece(1),
            [
                "dl##....", "dl##....", "####....", "####....", "wd##....", "dd##....", "wd##....",
                "dd##....", clear, clear, clear, clear
            ],
            "an end's front corner, square down to the ground"
        );
        assert_eq!(piece(15)[..8], ["dddddddd"; 8]);
    }

    /// Where a wall meets another from in front, its lines run into the other's and the tops join.
    #[test]
    fn a_wall_joins_another_from_in_front() {
        let drawn = draw(&wall()).expect("draws");
        let shown = text(&drawn.frames[1 | 2 | 8].1);
        let expected = [
            "dddddddd", "dddddddd", "######ld", "######ld", "wddd##ld", "ddwd##ld", "wddd##ld",
            "ddwd##ld",
        ];
        assert_eq!(shown[..8], expected);
    }

    /// A wall whose outline isn't open in front of its feet is lined there too. One with no line of
    /// its own has none, and a tile's frame rises without coming in below.
    #[test]
    fn a_walls_line_is_the_drawings() {
        let closed = draw(&wall().replace(", open: Down", "")).expect("draws");
        let shown = text(&closed.frames[1].1);
        assert_eq!(
            shown[4..8],
            ["wd##....", "dd##....", "####....", "###....."]
        );
        let bare = wall().replace(
            "open: Down",
            "open: Down, own: {\"wall\": '.', \"nail\": '.'}",
        );
        let bare = draw(&bare).expect("draws");
        assert_eq!(
            text(&bare.frames[1].1)[..5],
            ["dddl....", "dddl....", "dddl....", "dddl....", "wddd...."]
        );
        assert_eq!(text(&bare.frames[16].1)[9], "...ll...");
        let tall = draw(&wall().replace("(3, 9)", "(3, 11)")).expect("draws");
        let cut = tall
            .findings
            .iter()
            .any(|found| found.code == codes::PX_CUT);
        assert!(cut, "{:?}", tall.findings);
    }

    #[test]
    fn a_wall_that_cannot_be_drawn_says_why() {
        let told = |from: &str, to: &str| {
            let failure = draw(&wall().replace(from, to)).expect_err(to);
            assert_eq!(failure.code, codes::PX_BAD);
            failure.message
        };
        assert!(told("(8, 12)", "(8, 8)").contains("taller than it"));
        assert!(told("(8, 12)", "(8, 6)").contains("at least as tall"));
        assert!(told("(8, 12)", "(8, 11)").contains("doesn't repeat into its face, 8×3"));
        assert!(told("open: Down", "open: Up").contains("`open: Down`"));
        assert!(told("top: \"stone\"", "top: \"slate\"").contains("no part \"slate\""));
        let both = "grounds: {\"wall\": (fill: \"stone\", top: \"stone\")}, walls:";
        assert!(told("walls:", both).contains("both a ground and a wall"));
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
            let cuts = drawn.findings.into_iter();
            let cuts = cuts.filter(|it| ["px.cut", "px.unlined"].contains(&it.code));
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

    /// A `swap` of a character its layer doesn't hold is told, with those it does.
    #[test]
    fn a_swap_of_nothing_is_found() {
        let swapped = BLOB.replace(
            r#"(part: "eye", at: (3, 3))"#,
            r#"(part: "eye", at: (3, 3), swap: {'l': 'd', 'w': 'l'})"#,
        );
        assert_ne!(swapped, BLOB);
        let drawn = draw(&swapped).expect("draws");
        let told = (drawn.findings.iter()).find(|it| it.code == "px.unused");
        let message = &told.expect("found").message;
        assert!(
            message.contains("part \"eye\" has no 'l' to `swap`: it holds 'w'"),
            "{message}"
        );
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
            relief: None,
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

    /// `poses` draws every clip of a base in each direction, with parts on the marks that show. A frame
    /// or a clip of the file's own replaces the base's.
    #[test]
    fn a_cast_is_posed_in_every_direction() {
        let dir = std::env::temp_dir().join(format!("gg-px-cast-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a folder");
        // Two models of a clip of 2 frames, 2 directions each: cells of 4 by 4 pixels, 4 samples each
        // a side. A model is a plain square with a mark a pixel wide, further right in its second frame
        // and out of sight in the second direction, where the first model is a pixel shorter.
        let color = |cell: u32, x: u32, y: u32| {
            let (model, back, frame) = (cell / 4, cell / 2 % 2, cell % 2);
            let mark = 4 + 4 * frame;
            match (x, y) {
                _ if model == 0 && back == 1 && y < 4 => [0; 4],
                (_, 5..9) if back == 0 && (mark..mark + 4).contains(&x) => [0, 255, 199, 255],
                // A sliver of it.
                (15, 5..9) if model == 1 => [0, 255, 199, 255],
                _ if model == 0 => [0x2f, 0x6f, 0x5e, 255],
                _ => [0xa8, 0xe0, 0x7a, 255],
            }
        };
        let pixels = (0..32)
            .flat_map(|y| (0..64).flat_map(move |x| color(y / 16 * 4 + x / 16, x % 16, y % 16)));
        let picture = Picture {
            size: [64, 32],
            pixels: pixels.collect(),
        };
        picture.write(&dir.join("cast.png")).expect("written");
        let clip = |model: &str, first| SheetClip {
            model: model.into(),
            name: "walk".into(),
            first,
            frames: 2,
            rate: 6.5,
            loops: true,
            speed: 1.2,
        };
        let sheet = Sheet {
            look: None,
            models: vec!["ada".into(), "bo".into()],
            maps: vec!["color".into()],
            size: [64, 32],
            cell: [16, 16],
            gutter: 0,
            columns: 4,
            directions: 2,
            front: 0.0,
            tile: None,
            pixels_per_metre: 32.0,
            y_scale: 1.0,
            span: 0.5,
            pivot: [0.0, -0.5],
            camera: [0.0, 0.0, 0.0, 1.0],
            glow: 0.0,
            relief: None,
            repeats: None,
            crisp: false,
            clips: vec![clip("ada", 0), clip("bo", 4)],
        };
        std::fs::write(dir.join("cast.sheet"), sheet.text()).expect("written");
        let drawn = |more: &str| {
            let text = format!(
                r##"(pixels_per_metre: 8, size: (4, 4), base: "cast",
                    palette: {{'d': "#2f6f5e", 'l': "#a8e07a", 'k': "#201020", '!': "#00ffc8"}},
                    parts: {{"eye": "k", "hat": "kkkk"}}, {more})"##
            );
            Drawing::parse(&text)?.draw("cast", &dir, &|path| dir.join(path))
        };
        let cast = drawn(
            r#"poses: [(part: "eye", on: '!')],
               frames: {"bo/walk/1@1": [(base: "bo/walk/1@1"), (part: "hat")]}"#,
        );
        let cast = cast.expect("draws");
        assert_eq!((cast.sheet.directions, cast.sheet.front), (2, 0.0));
        assert_eq!(cast.sheet.models, ["ada", "bo"]);
        let bo = cast.sheet.clip(Some("bo"), "walk").expect("a clip");
        assert_eq!((bo.first, bo.frames, bo.rate, bo.speed), (4, 2, 6.5, 1.2));
        let frame = |name: &str| {
            let found = cast.frames.iter().find(|(frame, _)| frame == name);
            text(&found.expect(name).1).join("/")
        };
        for (name, shows) in [
            ("ada/walk/0@0", "dddd/d#dd/dddd/dddd"),
            ("ada/walk/1@0", "dddd/dd#d/dddd/dddd"),
            ("ada/walk/1@1", "..../dddd/dddd/dddd"),
            ("bo/walk/0@0", "llll/l#ll/llll/llll"),
            ("bo/walk/0@1", "llll/llll/llll/llll"),
            ("bo/walk/1@1", "####/llll/llll/llll"),
        ] {
            assert_eq!(frame(name), shows, "{name}");
        }
        // Its own clip shares its frames out among the directions.
        let own = r#"poses: [], clips: {"ada/walk": (frames: ["ada/walk/0@0", "ada/walk/0@1"])}"#;
        let clips = drawn(own).expect("draws").sheet.clips;
        assert_eq!((clips[0].frames, clips[0].rate), (1, 8.0));
        for (more, said) in [
            (
                r#"poses: [], clips: {"ada/walk": (frames: ["ada/walk/0@0"])}"#,
                "has 1 frames, which 2 directions can't share",
            ),
            (
                r#"frames: {"a": [(base: "ada/walk/0@2")]}"#,
                "after `@` is the row it faces, 0 to 1",
            ),
            (
                r#"frames: {"a": [(part: "eye", on: '!')]}"#,
                "`on` is a mark of a `base` layer's, which comes before it",
            ),
        ] {
            let why = drawn(more).expect_err(more).message;
            assert!(why.contains(said), "{why}");
        }
        std::fs::remove_dir_all(&dir).expect("removed");
    }
}
