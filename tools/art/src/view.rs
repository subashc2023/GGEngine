//! `gg art view`: art as a player sees it, in one picture, with what's measurably wrong in it.
//!
//! A sheet's clips lie a row each, in every direction they're drawn in. Below, its cells stand at the game's size on a dark, a light and
//! the game's own background, then enlarged. A tile set is laid out as a level, and a backdrop's
//! layer twice side by side, where seams show. Ground baked straight down is repeated 3 × 3 and lit
//! from a low sun, by `ground.rs`. What's found is about how art reads and moves, which a sheet's
//! cells on a transparent ground hide.
//!
//! Pixel art is a sheet that says it's `crisp`, or a PNG whose ID file says `exact`. Its frames are
//! enlarged between rulers that count its pixels, and it's held to `rules.rs` too.

use std::path::{Path, PathBuf};

use serde::Serialize;

use gg_api::asset::Meta;
use gg_api::{Failure, Sheet, SheetClip};
use gg_diag::Code;

use crate::canvas::{Canvas, DARK, GREY, LIGHT, Rect, WIDTH, backdrop, shown};
use crate::codes;
use crate::ground::{self, Ground, Maps};
use crate::pixel::{Picture, oklab};
use crate::rules;

/// How a tile set's pieces join, as gg-engine's `Joins` names its ways.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Joins {
    /// A piece a corner: bits 1 up-left, 2 up-right, 4 down-left, 8 down-right.
    #[default]
    Dual,
    /// A piece a tile: bits 1 up, 2 right, 4 down, 8 left.
    Sides,
    /// Whole tiles, side by side in any order.
    Whole,
}

/// What [`view`] shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Viewing {
    /// Sheets, by their path without an extension or any of their files, and PNGs without one.
    pub pictures: Vec<PathBuf>,
    /// A picture of the game to stand them on, such as a capture.
    pub over: Option<PathBuf>,
    /// The game's screen pixels a pixel of the art takes. If not given, 1, or 3 for pixel art.
    pub scale: Option<f32>,
    pub joins: Joins,
    /// Whether the pictures are ground that repeats, though no sheet says so.
    pub repeats: bool,
    /// Where the picture goes, a PNG.
    pub out: PathBuf,
    /// Sheets of a model standing, a cell each way it faces, shown first.
    pub round: Vec<PathBuf>,
    /// Sheets of 16 pieces, and how each's join, shown last, each after the first over the first's
    /// ground.
    pub sets: Vec<(PathBuf, Joins)>,
}

/// Something in a picture that reads or moves badly.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Finding {
    pub code: &'static str,
    /// The picture's file name, and the model, clip or cell in it.
    pub about: String,
    pub message: String,
    /// The others of the same picture with the same fault.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<String>,
}

/// What [`view`] drew and found.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Viewed {
    pub view: PathBuf,
    /// Its size in pixels.
    pub size: [u32; 2],
    /// What each band of it shows, top to bottom: the pixel it starts at, and its words.
    pub bands: Vec<(u32, String)>,
    /// What each ground in it measures.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub grounds: Vec<Ground>,
    pub findings: Vec<Finding>,
}

/// Clear pixels round what a band shows.
const PAD: u32 = 12;
/// The most rows of clips a sheet shows.
const MOST_ROWS: usize = 24;
/// The most pixels that every direction of a sheet's clips takes, down the view. With more, each clip
/// shows its frames toward the viewer, then one of them each way.
const MOST_TALL: u32 = 2400;
/// The most frames a clip shows, but for pixel art's, which are each drawn by hand.
const MOST_FRAMES: usize = 8;

/// How far a shape's edge must stand from what's behind it, in OKLab, to be seen at a glance.
const SEEN: f32 = 0.13;
/// The least share of its edge that must, for its shape to be read.
const READS: f32 = 0.55;
/// How many pixels in from its edge a shape is still its edge, as an outline and the color it holds are.
const RIM: u32 = 2;
/// The least its lightness must vary, as a standard deviation, not to look like a flat cutout.
const SHADED: f32 = 0.03;
/// A step between frames this many times the clip's usual one is a jump.
const JUMP: f32 = 2.6;
/// The mean difference from a clip's first frame, in OKLab, under which nothing moved.
const STILL: f32 = 0.0004;
/// Two edges that meet show a seam where their pixels differ so many times as much as across the
/// strongest line inside their pieces, past a difference too small to see.
const SEAM: f32 = 1.5;
const SEEN_SEAM: f32 = 0.035;
/// Or where one side is lighter or of another color all along, by so many times as much as across any
/// line inside, as a step that noise doesn't hide.
const STEP: f32 = 2.0;
const SEEN_STEP: f32 = 0.02;

/// Art as it's viewed: a picture's pixels, its cells and what they are.
pub(crate) struct Art {
    pub name: String,
    pub picture: Picture,
    /// Each model or clip: its name, its cells, and whether it loops. A clip has several.
    pub rows: Vec<(String, Vec<Rect>, bool)>,
    kind: Kind,
    /// Whether it's pixel art.
    crisp: bool,
    /// Its first model's cell facing each way, if it has no clips.
    pub sides: Vec<Rect>,
    /// Which way each row of the sheet faces, if there are several, and which of them is nearest the
    /// viewer.
    ways: Vec<String>,
    front: usize,
    /// Each of `rows`' cells in every direction, one after another, if there are several.
    turned: Vec<Vec<Rect>>,
    /// The pixels a metre of ground baked straight down is drawn at.
    ground: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Sprites,
    Tiles,
    Backdrop,
}

/// Draws `viewing`'s pictures as a player sees them into one, and measures them.
///
/// # Errors
///
/// - `pixel.read`: a picture isn't a PNG that decodes.
/// - `sheet.bad` or `sheet.read`: a sheet's description doesn't read.
/// - `view.bad`: no pictures, a scale outside 0.05 to 16, or a sheet larger than its picture.
/// - `pixel.write`: the view can't be written.
pub fn view(viewing: &Viewing) -> Result<Viewed, Failure> {
    let bad = |message: String| Failure::new(codes::VIEW_BAD, message);
    if let Some(scale) = viewing.scale
        && !(0.05..=16.0).contains(&scale)
    {
        return Err(bad(format!("a scale is 0.05 to 16, not {scale}")));
    }
    if viewing.pictures.is_empty() && viewing.sets.is_empty() {
        return Err(bad("a view takes 1 or more sheets or pictures".to_owned()));
    }
    let over = viewing.over.as_deref().map(Picture::read).transpose()?;
    let mut canvas = Canvas::default();
    let mut findings = Vec::new();
    let mut grounds = Vec::new();
    for path in &viewing.round {
        let art = Art::read(path)?;
        let name = art.rows.first().map_or("", |(name, ..)| name);
        let words = format!("{name} from all round, its front first, turning to its left");
        art.cells(&mut canvas, words, &art.sides, 1.0);
    }
    for path in &viewing.pictures {
        let art = Art::read(path)?;
        let usual = if art.crisp { 3.0 } else { 1.0 };
        let scale = viewing.scale.unwrap_or(usual);
        if art.is_ground() || viewing.repeats {
            grounds.extend(art.repeated(path, &mut canvas, &mut findings)?);
            // What repeats alone is all shown.
            if art.rows.len() < 16 {
                continue;
            }
        }
        if art.crisp {
            art.ruled(&mut canvas);
            findings.extend(art.breaks());
        }
        match art.kind {
            Kind::Sprites => {
                art.clips(&mut canvas);
                art.stands(&mut canvas, over.as_ref(), scale);
                if !art.crisp {
                    art.enlarged(&mut canvas);
                }
                art.moves(&mut findings);
                art.reads(over.as_ref(), scale, &mut findings);
            }
            Kind::Tiles => {
                // Other tiles stand alone, unless the view is told how they join.
                if art.is_set() || viewing.joins != Joins::Dual && art.rows.len() >= 16 {
                    art.level(&mut canvas, viewing.joins, scale, None);
                    art.meets(viewing.joins, &mut findings);
                }
                art.clips(&mut canvas);
            }
            Kind::Backdrop => {
                art.repeats(&mut canvas, over.as_ref());
                art.closes(&mut findings);
            }
        }
    }
    let mut first: Option<Art> = None;
    for (path, joins) in &viewing.sets {
        let art = Art::read(path)?;
        if art.is_ground() && *joins == Joins::Whole {
            grounds.extend(art.repeated(path, &mut canvas, &mut findings)?);
            continue;
        }
        // As much of the level as fits, no smaller than a player sees it.
        let across = art.rows.first().map_or(1, |(_, cells, _)| cells[0][2] * 16);
        let fit = (WIDTH as f32 / across.max(1) as f32).max(1.0);
        let scale = viewing.scale.unwrap_or(fit);
        art.level(&mut canvas, *joins, scale, first.as_ref());
        art.meets(*joins, &mut findings);
        art.clips(&mut canvas);
        first.get_or_insert(art);
    }
    let bands = std::mem::take(&mut canvas.bands);
    Ok(Viewed {
        view: viewing.out.clone(),
        size: canvas.write(&viewing.out)?,
        bands,
        grounds,
        findings: grouped(findings),
    })
}

impl Art {
    /// The sheet or picture at `path`: a sheet's path without an extension, any of its files, or a
    /// PNG without a description.
    pub(crate) fn read(path: &Path) -> Result<Self, Failure> {
        let stem = stem(path);
        let beside = |extension: &str| PathBuf::from(format!("{}.{extension}", stem.display()));
        let picture = Picture::read(&beside("png"))?;
        let name = stem.file_name().unwrap_or_default().to_string_lossy();
        let name = name.into_owned();
        let described = beside(Sheet::EXTENSION);
        if !described.is_file() {
            let whole = [0, 0, picture.size[0], picture.size[1]];
            let rows = vec![(String::new(), vec![whole], false)];
            let kind = Kind::Sprites;
            let meta = std::fs::read_to_string(Meta::path(&beside("png"))).ok();
            let meta = meta.and_then(|text| Meta::parse(&text).ok());
            return Ok(Self {
                name,
                picture,
                rows,
                kind,
                crisp: meta.is_some_and(|meta| meta.exact),
                sides: vec![whole],
                ways: Vec::new(),
                front: 0,
                turned: Vec::new(),
                ground: None,
            });
        }
        let sheet = Sheet::read(&described)?;
        if sheet.size != picture.size {
            let message = format!(
                "{} is {}×{} pixels, not the {}×{} its sheet says: bake it again",
                beside("png").display(),
                picture.size[0],
                picture.size[1],
                sheet.size[0],
                sheet.size[1]
            );
            return Err(Failure::new(codes::VIEW_BAD, message));
        }
        let [across, down] = sheet.cell;
        let cell = |[x, y]: [u32; 2]| [x, y, across, down];
        let several = sheet.models.len() > 1;
        let named = |clip: &SheetClip| match (several, clip.name.is_empty()) {
            (true, false) => format!("{}/{}", clip.model, clip.name),
            (_, true) => clip.model.clone(),
            _ => clip.name.clone(),
        };
        let frames = |clip: &SheetClip, count: u32| {
            let cells = (0..count).map(|at| cell(sheet.cell_at(clip.first + at)));
            cells.collect::<Vec<Rect>>()
        };
        let rows = if sheet.clips.is_empty() {
            (sheet.models.iter().enumerate())
                .map(|(model, name)| (name.clone(), vec![cell(sheet.at(model, 0))], false))
                .collect()
        } else {
            (sheet.clips.iter())
                .map(|clip| (named(clip), frames(clip, clip.frames), clip.loops))
                .collect()
        };
        let several = sheet.directions > 1;
        let around = |model: usize| {
            let cells = (0..sheet.directions).map(|k| cell(sheet.at(model, k)));
            cells.collect::<Vec<Rect>>()
        };
        let turned = match (several, sheet.clips.is_empty()) {
            (false, _) => Vec::new(),
            (true, true) => (0..sheet.models.len()).map(around).collect(),
            (true, false) => (sheet.clips.iter())
                .map(|clip| frames(clip, clip.frames * sheet.directions))
                .collect(),
        };
        let angle = |k: u32| sheet.front + k as f32 * 360.0 / sheet.directions as f32;
        let ways = (0..sheet.directions).filter(|_| several);
        let off = |k: u32| (angle(k) + 90.0 + 180.0).rem_euclid(360.0) - 180.0;
        let front = (0..sheet.directions).min_by(|&a, &b| off(a).abs().total_cmp(&off(b).abs()));
        let kind = match (sheet.repeats, sheet.tile) {
            (Some(_), _) => Kind::Backdrop,
            (None, Some(_)) => Kind::Tiles,
            _ => Kind::Sprites,
        };
        Ok(Self {
            name,
            picture,
            rows,
            kind,
            crisp: sheet.crisp,
            ground: ground::is_ground(&sheet).then_some(sheet.pixels_per_metre),
            sides: match sheet.clips.is_empty() {
                true => around(0),
                false => Vec::new(),
            },
            ways: ways.map(|k| way(angle(k), sheet.directions)).collect(),
            front: front.unwrap_or(0) as usize,
            turned,
        })
    }

    /// Row `row`'s cells facing way `way`, or its only ones.
    fn facing(&self, row: usize, way: usize) -> &[Rect] {
        let cells = &self.rows[row].1;
        let from = way * cells.len();
        let turned = self.turned.get(row);
        turned.map_or(cells, |all| &all[from..from + cells.len()])
    }

    /// Row `row`'s first cell, as near to facing the viewer as it's drawn.
    fn face(&self, row: usize) -> Rect {
        self.facing(row, self.front)[0]
    }

    /// Whether it's ground to look at piece by piece: one that repeats alone, a joining set, or a
    /// scene's textures. Small floors lie side by side in any order instead.
    fn is_ground(&self) -> bool {
        let alone = self.rows.len() == 1 || self.is_set();
        self.ground
            .is_some_and(|fine| alone || fine >= ground::CLOSE)
    }

    /// Whether its first pieces are a set that joins: 16 of one name, numbered.
    fn is_set(&self) -> bool {
        let named = |row: &(String, Vec<Rect>, bool)| {
            let name = row.0.trim_end_matches(|c: char| c.is_ascii_digit());
            (name.len() < row.0.len()).then(|| name.to_owned())
        };
        let first = self.rows.first().and_then(named);
        let alike = self.rows.iter().take_while(|row| named(row) == first);
        first.is_some() && alike.count() == 16
    }

    fn about(&self, row: &str) -> String {
        match row {
            "" => self.name.clone(),
            row => format!("{}: {row}", self.name),
        }
    }

    /// The pixel `x`, `y` of `rect`.
    fn pixel(&self, rect: Rect, x: u32, y: u32) -> [u8; 4] {
        let at = ((rect[1] + y) * self.picture.size[0] + rect[0] + x) as usize * 4;
        let pixel = &self.picture.pixels[at..at + 4];
        [pixel[0], pixel[1], pixel[2], pixel[3]]
    }

    /// Each clip's frames in a row for each way it faces, or several models' cells together, at the
    /// art's own size, or pixel art's 3 times that.
    fn clips(&self, canvas: &mut Canvas) {
        let (scale, size) = match self.crisp {
            true => (3.0, "3×"),
            false => (1.0, "its own size"),
        };
        let (stills, moving): (Vec<usize>, Vec<usize>) =
            (0..self.rows.len()).partition(|&row| self.rows[row].1.len() == 1);
        // How many ways a clip faces beside each other, and what all of them take down the view.
        let sized = |side: u32| (side as f32 * scale).ceil() as u32 + PAD;
        let shown = |row: usize| match self.crisp {
            true => self.rows[row].1.len(),
            false => self.rows[row].1.len().min(MOST_FRAMES),
        };
        let beside = |row: usize| {
            let wide = shown(row) as u32 * sized(self.rows[row].1[0][2]);
            ((WIDTH - PAD) / wide).max(1) as usize
        };
        let moving = &moving[..moving.len().min(MOST_ROWS)];
        let tall = |row: &usize| {
            let bands = self.ways.len().div_ceil(beside(*row)) as u32;
            bands * (sized(self.rows[*row].1[0][3]) + 2 * PAD)
        };
        let every = self.crisp || moving.iter().map(tall).sum::<u32>() <= MOST_TALL;
        for &row in moving {
            let (name, cells, loops) = &self.rows[row];
            let (count, plays) = (cells.len(), if *loops { "loops" } else { "plays once" });
            // A sheet too tall for all of them keeps to a row a clip, its frames toward the viewer first.
            let others = self.ways.len().saturating_sub(1);
            let across = ((WIDTH - PAD) / sized(cells[0][2])) as usize;
            let most = match every {
                true => MOST_FRAMES,
                false => MOST_FRAMES.min(across.saturating_sub(others)).max(3),
            };
            let mut words = format!("{}, {count} frames, {plays}", self.about(name));
            if !self.crisp && most < count {
                words = format!("{words}, {most} of them shown");
            }
            if self.ways.is_empty() {
                self.cells(canvas, words, &self.sampled(cells, *loops, most), scale);
            } else if every {
                let ways: Vec<usize> = (0..self.ways.len()).collect();
                for ways in ways.chunks(beside(row)) {
                    let facing: Vec<&str> = ways.iter().map(|&at| self.ways[at].as_str()).collect();
                    let words = format!("{words}, facing {}", facing.join(", then "));
                    let turned = ways.iter().map(|&at| self.facing(row, at));
                    let turned = turned.flat_map(|cells| self.sampled(cells, *loops, most));
                    self.cells(canvas, words, &turned.collect::<Vec<_>>(), scale);
                }
            } else {
                // A quarter in, where a walk's legs are apart.
                let frame = count / 4;
                let others: Vec<usize> = (0..self.ways.len())
                    .filter(|&at| at != self.front)
                    .collect();
                let facing: Vec<&str> = others.iter().map(|&at| self.ways[at].as_str()).collect();
                let words = format!(
                    "{words}, facing {}; then its frame {frame} facing {}",
                    self.ways[self.front],
                    facing.join(", ")
                );
                let mut turned = self.sampled(self.facing(row, self.front), *loops, most);
                turned.extend(others.iter().map(|&at| self.facing(row, at)[frame]));
                self.cells(canvas, words, &turned, scale);
            }
        }
        // Each model's sides beside each other, and those past the most from the front alone.
        let sided = match self.ways.is_empty() {
            true => 0,
            false => stills.len().min(MOST_ROWS),
        };
        for &row in &stills[..sided] {
            let words = format!(
                "{}, {size}: facing {}",
                self.about(&self.rows[row].0),
                self.ways.join(", ")
            );
            self.cells(canvas, words, &self.turned[row], scale);
        }
        let left = &stills[sided..];
        if !left.is_empty() {
            let cells: Vec<Rect> = left.iter().map(|&row| self.face(row)).collect();
            let names: Vec<&str> = left.iter().map(|&row| self.rows[row].0.as_str()).collect();
            let stills = if moving.is_empty() { "" } else { "stills, " };
            let words = format!("{}, {stills}{size}: {}", self.name, names.join(", "));
            self.cells(canvas, words, &cells, scale);
        }
    }

    /// The frames of a clip that are shown of its `cells`: up to `most`, evenly through it, unless it's
    /// pixel art.
    fn sampled(&self, cells: &[Rect], loops: bool, most: usize) -> Vec<Rect> {
        let count = cells.len();
        if self.crisp || count <= most {
            return cells.to_vec();
        }
        // The last too if it's held.
        let (steps, span) = (most - usize::from(!loops), count - usize::from(!loops));
        (0..most).map(|at| cells[at * span / steps]).collect()
    }

    /// `cells` side by side on grey, wrapped, each `scale` times its size.
    fn cells(&self, canvas: &mut Canvas, words: String, cells: &[Rect], scale: f32) {
        let sized = |side: u32| (side as f32 * scale).ceil() as u32;
        let (wide, tall) = cells.iter().fold((1, 1), |(wide, tall), cell| {
            (wide.max(sized(cell[2])), tall.max(sized(cell[3])))
        });
        let across = ((WIDTH - PAD) / (wide + PAD)).max(1);
        let rows = (cells.len() as u32).div_ceil(across);
        let top = canvas.band(words, rows * (tall + PAD) + PAD, GREY);
        for (at, &cell) in (0u32..).zip(cells) {
            let x = PAD + at % across * (wide + PAD);
            let y = top + PAD + at / across * (tall + PAD);
            canvas.draw(&self.picture, cell, [x, y], scale);
        }
    }

    /// Its first cells at the game's size on dark, light and the game's own picture.
    fn stands(&self, canvas: &mut Canvas, over: Option<&Picture>, scale: f32) {
        let (places, [wide, tall]) = self.places(scale);
        let words = format!(
            "{} at the game's size, {scale}×, on dark, light and grey",
            self.name
        );
        let words = match over {
            Some(_) => words.replace("grey", "the game's picture"),
            None => words,
        };
        let top = canvas.band(words, tall, GREY);
        for (at, ground) in [Some(DARK), Some(LIGHT), None].into_iter().enumerate() {
            let left = at as u32 * wide;
            match (ground, over) {
                (Some(color), _) => canvas.fill([left, top, wide, tall], color),
                (None, Some(over)) => canvas.behind(over, [left, top, wide, tall]),
                (None, None) => {}
            }
            for (cell, [x, y]) in &places {
                canvas.draw(&self.picture, *cell, [left + x, top + y], scale);
            }
        }
    }

    /// Where its first cells stand in a band's third at `scale`, side by side as far as they fit, and the
    /// third's size.
    fn places(&self, scale: f32) -> (Vec<(Rect, [u32; 2])>, [u32; 2]) {
        let firsts: Vec<Rect> = (0..self.rows.len()).map(|row| self.face(row)).collect();
        let sized = |side: u32| (side as f32 * scale).ceil() as u32;
        let tallest = firsts.iter().map(|cell| sized(cell[3])).max().unwrap_or(1);
        let [wide, tall] = [WIDTH / 3, (tallest + 2 * PAD).max(160)];
        let mut x = PAD;
        let places = firsts.into_iter().map_while(|cell| {
            let left = x;
            x += sized(cell[2]) + PAD;
            let y = tall - PAD - sized(cell[3]);
            (left + sized(cell[2]) <= wide).then_some((cell, [left, y]))
        });
        (places.collect(), [wide, tall])
    }

    /// Its first cells, enlarged to see how they're drawn.
    fn enlarged(&self, canvas: &mut Canvas) {
        let widest = self.rows.iter().map(|(_, cells, _)| cells[0][2]).max();
        let zoom = (420 / widest.unwrap_or(1).max(1)).clamp(1, 6);
        if zoom < 2 {
            return;
        }
        let across = ((WIDTH - PAD) / (widest.unwrap_or(1) * zoom + PAD)).max(1) as usize;
        let cells: Vec<Rect> = (0..self.rows.len()).map(|row| self.face(row)).collect();
        let shown = &cells[..cells.len().min(across * 2)];
        let words = format!("{}, enlarged {zoom}×", self.name);
        self.cells(canvas, words, shown, zoom as f32);
    }

    /// Its frames that differ, with the clip and frame each is first in.
    fn distinct(&self) -> Vec<(String, Rect)> {
        let mut distinct: Vec<(String, Rect)> = Vec::new();
        for (name, cells, _) in &self.rows {
            for (at, &cell) in cells.iter().enumerate() {
                if distinct
                    .iter()
                    .any(|&(_, held)| self.differ(held, cell) == 0.0)
                {
                    continue;
                }
                let shown = match cells.len() {
                    1 => name.clone(),
                    _ => format!("{name} {at}"),
                };
                distinct.push((shown, cell));
            }
        }
        distinct
    }

    /// Its frames enlarged between rulers, whose numbers are the columns and rows of their pixels.
    fn ruled(&self, canvas: &mut Canvas) {
        /// What the rulers take, left and above.
        const RULER: [u32; 2] = [30, 18];
        /// The tallest band an agent still reads.
        const TALLEST: u32 = 1400;
        let frames = self.distinct();
        let (wide, tall) = (frames.iter()).fold((1, 1), |(wide, tall), (_, cell)| {
            (wide.max(cell[2]), tall.max(cell[3]))
        });
        let laid = |zoom: u32| {
            let taken = [wide * zoom + RULER[0] + PAD, tall * zoom + RULER[1] + PAD];
            let across = ((WIDTH - PAD) / taken[0]).max(1);
            (
                across,
                (frames.len() as u32).div_ceil(across) * taken[1] + PAD,
                taken,
            )
        };
        let zoom = (3..=20).rev().find(|&zoom| {
            let (across, high, taken) = laid(zoom);
            high <= TALLEST && across * taken[0] + PAD <= WIDTH
        });
        let zoom = zoom.unwrap_or(2);
        let (across, high, taken) = laid(zoom);
        let names: Vec<&str> = frames.iter().map(|(name, _)| name.as_str()).collect();
        let words = format!(
            "{}, {zoom}×, rulers counting pixels from 0, row by row: {}",
            self.name,
            names.join(", ")
        );
        let top = canvas.band(words, high, GREY);
        // Numbers far enough apart to read.
        let every = if zoom >= 7 { 4 } else { 8 };
        for (at, (_, cell)) in (0u32..).zip(&frames) {
            let left = PAD + at % across * taken[0] + RULER[0];
            let top = top + PAD + at / across * taken[1] + RULER[1];
            canvas.draw(&self.picture, *cell, [left, top], zoom as f32);
            for x in (0..cell[2]).step_by(every) {
                canvas.fill([left + x * zoom, top - 5, 2, 4], LIGHT);
                canvas.number(x, [left + x * zoom, top - 17]);
            }
            for y in (0..cell[3]).step_by(every) {
                canvas.fill([left - 5, top + y * zoom, 4, 2], LIGHT);
                canvas.number(y, [left - 28, top + y * zoom]);
            }
        }
    }

    /// What breaks pixel art's rules in it.
    fn breaks(&self) -> Vec<Finding> {
        match rules::of_picture(&self.name, &self.picture, self.distinct()) {
            Some(set) => rules::check(&set),
            None => vec![found(
                codes::PX_COLORS,
                self.name.clone(),
                "over 255 colors, which no palette has: cut them with `gg art pixel --colors N`"
                    .to_owned(),
            )],
        }
    }

    /// A tile set laid out as a level of steps, a pit, an island and a cave, over `ground`'s whole
    /// piece if there's another.
    fn level(&self, canvas: &mut Canvas, joins: Joins, scale: f32, ground: Option<&Self>) {
        const LEVEL: [&str; 7] = [
            "................",
            "...........###..",
            "..##...#........",
            "..####......#...",
            "########..######",
            "####..##..######",
            "########..######",
        ];
        let solid = |x: i32, y: i32| {
            // Past its sides the level goes on as it ends.
            let row = LEVEL[y.clamp(0, LEVEL.len() as i32 - 1) as usize].as_bytes();
            row[x.clamp(0, row.len() as i32 - 1) as usize] == b'#'
        };
        let first = self.rows[0].1[0];
        let side = first[2] as f32 * scale;
        // Room for what rises over the topmost row's squares.
        let head = match flat(first) {
            [_, _, wide, tall] if tall > wide => ((tall - wide) as f32 * scale).ceil() as u32,
            _ => 0,
        };
        let (wide, tall) = (LEVEL[0].len() as i32, LEVEL.len() as i32);
        let words = format!("{} laid out as a level, {scale}×", self.name);
        let high = (side * (tall as f32 - 1.0)) as u32;
        let above = canvas.band(words, high + head, LIGHT);
        let top = above + head;
        let bit = |on: bool, bit: usize| if on { bit } else { 0 };
        if let Some(ground) = ground.filter(|ground| ground.rows.len() >= 16) {
            let cell = flat(ground.rows[15].1[0]);
            let scale = side / cell[2].max(1) as f32;
            // Over what rises too, from as many whole rows up, cut at the band's top.
            let rows = (head as f32 / side).ceil() as i32;
            for y in -rows..tall - 1 {
                let y = (y as f32 * side).round() as i32 + top as i32;
                let cut = ((above as i32 - y).max(0) as f32 / scale).round() as u32;
                let [left, from, across, down] = cell;
                if cut >= down {
                    continue;
                }
                let part = [left, from + cut, across, down - cut];
                for x in 0..wide {
                    let x = (x as f32 * side).round() as u32;
                    canvas.draw(
                        &ground.picture,
                        part,
                        [x, y.max(above as i32) as u32],
                        scale,
                    );
                }
            }
        }
        for y in 0..tall {
            for x in 0..wide {
                let (piece, at) = match joins {
                    Joins::Dual if y + 1 < tall => (
                        bit(solid(x, y), 1)
                            | bit(solid(x + 1, y), 2)
                            | bit(solid(x, y + 1), 4)
                            | bit(solid(x + 1, y + 1), 8),
                        [x, y],
                    ),
                    Joins::Sides if y > 0 && solid(x, y) => (
                        bit(solid(x, y - 1), 1)
                            | bit(solid(x + 1, y), 2)
                            | bit(solid(x, y + 1), 4)
                            | bit(solid(x - 1, y), 8),
                        [x, y - 1],
                    ),
                    // Each by chance, the same at every look.
                    Joins::Whole if y > 0 => {
                        let pick =
                            ((x as u32 * 7919) ^ (y as u32 * 104_729)).wrapping_mul(0x9e37_79b9);
                        ((pick >> 16) as usize % self.rows.len(), [x, y - 1])
                    }
                    _ => continue,
                };
                if joins == Joins::Dual && piece == 0 {
                    continue;
                }
                let mut cell = self.rows[piece].1[0];
                let [x, y] = at.map(|at| (at as f32 * side).round() as u32);
                if joins == Joins::Dual {
                    cell = flat(cell);
                }
                // A piece taller than its square rises over the one above.
                let rise = ((cell[3].saturating_sub(cell[2])) as f32 * scale).round() as u32;
                canvas.draw(
                    &self.picture,
                    cell,
                    [x, (top + y).saturating_sub(rise)],
                    scale,
                );
            }
        }
    }

    /// Its pieces that repeat, 3 × 3 and under a low sun, and what they measure: a joining set's
    /// whole piece, or each of the first few. `path` is what it was read from.
    fn repeated(
        &self,
        path: &Path,
        canvas: &mut Canvas,
        findings: &mut Vec<Finding>,
    ) -> Result<Vec<Ground>, Failure> {
        const MOST: usize = 4;
        let maps = Maps::beside(&stem(path), self.picture.size)?;
        let rows = match self.is_set() {
            true => &self.rows[15..16],
            false => &self.rows[..self.rows.len().min(MOST)],
        };
        let mut grounds = Vec::new();
        for (name, cells, _) in rows {
            let about = match self.rows.len() {
                1 => self.name.clone(),
                _ => self.about(name),
            };
            let cell = cells[0];
            // Pixel art and small tiles are held to their own rules.
            let close = self.ground.or(self.crisp.then_some(0.0));
            let of = (&self.picture, cell);
            grounds.push(ground::show(&about, of, &maps, close, canvas, findings));
            for (down, way) in [
                (false, "right side doesn't meet its left"),
                (true, "bottom doesn't meet its top"),
            ] {
                if let Some(gap) = self.seam(cell, cell, down) {
                    let message = format!("its {way}, {gap}: it shows a seam as it repeats");
                    findings.push(found(codes::VIEW_SEAM, about.clone(), message));
                }
            }
        }
        Ok(grounds)
    }

    /// A backdrop's layer twice, side by side, shrunk to fit.
    fn repeats(&self, canvas: &mut Canvas, over: Option<&Picture>) {
        let cell = self.rows[0].1[0];
        let scale = (WIDTH as f32 / (2 * cell[2]) as f32).min(1.0);
        let tall = (cell[3] as f32 * scale).ceil() as u32;
        let words = format!("{} twice, side by side, {scale:.2}×", self.name);
        let top = canvas.band(words, tall, LIGHT);
        if let Some(over) = over {
            canvas.behind(over, [0, top, WIDTH, tall]);
        }
        for at in 0..2 {
            let x = (at as f32 * cell[2] as f32 * scale).round() as u32;
            canvas.draw(&self.picture, cell, [x, top], scale);
        }
    }

    /// Finds clips that jump, hitch as they come round or don't move.
    fn moves(&self, findings: &mut Vec<Finding>) {
        for (name, cells, loops) in &self.rows {
            if cells.len() < 2 {
                continue;
            }
            let mut steps: Vec<f32> = (cells.windows(2))
                .map(|pair| self.differ(pair[0], pair[1]))
                .collect();
            // From the first frame, as a gentle clip's neighbors hardly differ.
            if (cells[1..].iter()).all(|&cell| self.differ(cells[0], cell) < STILL) {
                let message = format!("its {} frames are alike: it doesn't move", cells.len());
                findings.push(found(codes::VIEW_STILL, self.about(name), message));
                continue;
            }
            if *loops {
                steps.push(self.differ(cells[cells.len() - 1], cells[0]));
            }
            if steps.len() < 4 {
                continue;
            }
            // A frame that pixel art holds longer takes no step.
            let mut sorted = steps.clone();
            sorted.retain(|&step| step > 0.0);
            sorted.sort_by(f32::total_cmp);
            if sorted.len() < 4 {
                continue;
            }
            let usual = sorted[sorted.len() / 2].max(STILL);
            for (at, &step) in steps.iter().enumerate() {
                if step > usual * JUMP && step > 0.012 {
                    let next = (at + 1) % cells.len();
                    let message = format!(
                        "it jumps from frame {at} to {next}, {:.1} times its usual step",
                        step / usual
                    );
                    findings.push(found(codes::VIEW_JUMP, self.about(name), message));
                }
            }
        }
    }

    /// The mean difference in OKLab between two cells, their clear pixels as grey.
    fn differ(&self, a: Rect, b: Rect) -> f32 {
        let mut sum = 0.0;
        for y in 0..a[3] {
            for x in 0..a[2] {
                let [one, two] = [self.pixel(a, x, y), self.pixel(b, x, y)];
                if one != two {
                    sum += apart(shown(one, GREY), shown(two, GREY));
                }
            }
        }
        sum / (a[2] * a[3]).max(1) as f32
    }

    /// How many of `cell`'s pixels lie along its top, right, bottom and left, and the colors of all in
    /// it.
    fn solid(&self, cell: Rect) -> ([u32; 4], Vec<[f32; 3]>) {
        let (mut sides, mut opaque) = ([0u32; 4], Vec::new());
        for (x, y) in (0..cell[3]).flat_map(|y| (0..cell[2]).map(move |x| (x, y))) {
            let [r, g, b, a] = self.pixel(cell, x, y);
            if a < 128 {
                continue;
            }
            opaque.push(oklab([r, g, b]));
            sides[0] += u32::from(y == 0);
            sides[1] += u32::from(x + 1 == cell[2]);
            sides[2] += u32::from(y + 1 == cell[3]);
            sides[3] += u32::from(x == 0);
        }
        (sides, opaque)
    }

    /// The share of the edge of `cell`'s shape that stands out from what `behind` says is at a pixel
    /// beside it.
    fn stands_out(&self, cell: Rect, behind: impl Fn(i64, i64) -> [u8; 3]) -> f32 {
        let [wide, tall] = [cell[2], cell[3]].map(i64::from);
        let inside = |x: i64, y: i64| (0..wide).contains(&x) && (0..tall).contains(&y);
        let solid = |x: i64, y: i64| {
            let pixel = inside(x, y).then(|| self.pixel(cell, x as u32, y as u32));
            pixel.filter(|pixel| pixel[3] >= 128)
        };
        let near = -i64::from(RIM)..=i64::from(RIM);
        let (mut edge, mut seen) = (0u32, 0u32);
        for (x, y) in (0..tall).flat_map(|y| (0..wide).map(move |x| (x, y))) {
            if solid(x, y).is_none() {
                continue;
            }
            for (beside_x, beside_y) in [(x + 1, y), (x - 1, y), (x, y + 1), (x, y - 1)] {
                if solid(beside_x, beside_y).is_some() {
                    continue;
                }
                let back = oklab(behind(beside_x, beside_y));
                let around = near.clone().flat_map(|y| near.clone().map(move |x| (x, y)));
                let mut rim = around.filter_map(|(dx, dy)| solid(x + dx, y + dy));
                edge += 1;
                seen += u32::from(rim.any(|[r, g, b, _]| distance(oklab([r, g, b]), back) >= SEEN));
            }
        }
        seen as f32 / edge.max(1) as f32
    }

    /// Finds cells cut off, flat, or lost against what's behind them where [`stands`](Self::stands) draws
    /// them, `scale` times their size.
    fn reads(&self, over: Option<&Picture>, scale: f32, findings: &mut Vec<Finding>) {
        let (places, size) = self.places(scale);
        for (row, (name, cells, _)) in self.rows.iter().enumerate() {
            for (at, way) in self.ways.iter().enumerate().filter(|_| !self.crisp) {
                let cell = self.facing(row, at)[0];
                // The first way's are told with the rest below.
                if at > 0 {
                    self.cut(
                        cell,
                        &format!("{}, facing {way}", self.about(name)),
                        findings,
                    );
                }
            }
            let cell = cells[0];
            let (_, opaque) = self.solid(cell);
            if opaque.is_empty() {
                let message = "nothing in it is opaque".to_owned();
                findings.push(found(codes::VIEW_EMPTY, self.about(name), message));
                continue;
            }
            self.cut(cell, &self.about(name), findings);
            let count = opaque.len() as f32;
            let middle =
                [0, 1, 2].map(|axis| opaque.iter().map(|lab| lab[axis]).sum::<f32>() / count);
            let varies = opaque
                .iter()
                .map(|lab| (lab[0] - middle[0]) * (lab[0] - middle[0]))
                .sum::<f32>()
                / count;
            // Pixel art in one color is read by its shape and holes.
            let one = self.crisp && opaque.iter().all(|lab| *lab == opaque[0]);
            if varies.sqrt() < SHADED && !one {
                let message =
                    "its lightness barely varies, so it reads as a flat cutout: light it \
                               with the look's studio, or paint it in more tones"
                        .to_owned();
                findings.push(found(codes::VIEW_FLAT, self.about(name), message));
            }
            if let Some(over) = over {
                // One past those that fit stands where the first does.
                let place = places.get(row).or(places.first());
                let [left, top] = place.map_or([0, 0], |(_, at)| *at).map(i64::from);
                let reads = self.stands_out(self.face(row), |x, y| {
                    let at = |at: i64, from| from + ((at as f32 + 0.5) * scale) as i64;
                    let at = [at(x, left), at(y, top)].map(|at| at.max(0) as u32);
                    backdrop(over, size, at).unwrap_or(GREY)
                });
                if reads < READS {
                    let message = format!(
                        "{:.0}% of its edge is lost against the picture behind it, under {SEEN} apart \
                         in OKLab: shift its lightness or the backdrop's, or give it an outline",
                        100.0 * (1.0 - reads)
                    );
                    findings.push(found(codes::VIEW_FAINT, self.about(name), message));
                }
            }
        }
    }

    /// Finds the sides of its cell that cut off the shape in `cell`, called `about`.
    fn cut(&self, cell: Rect, about: &str, findings: &mut Vec<Finding>) {
        let (sides, opaque) = self.solid(cell);
        let whole = opaque.len() as u32 == cell[2] * cell[3];
        for (side, count) in ["top", "right", "bottom", "left"].iter().zip(sides) {
            // Pixel art's cells fit it to the pixel.
            if count > 2 && !whole && !self.crisp {
                let message = format!("{count} pixels are cut off at its cell's {side}");
                findings.push(found(codes::VIEW_CUT, about.to_owned(), message));
            }
        }
    }

    /// Finds pieces whose edges don't match those they meet.
    fn meets(&self, joins: Joins, findings: &mut Vec<Finding>) {
        // The bits of a piece's right side as its neighbor's left has them, and its bottom's.
        let matches = |a: usize, b: usize, down: bool| match (joins, down) {
            (Joins::Dual, false) => (a >> 1 & 1, a >> 3 & 1) == (b & 1, b >> 2 & 1),
            (Joins::Dual, true) => (a >> 2 & 1, a >> 3 & 1) == (b & 1, b >> 1 & 1),
            (Joins::Sides, false) => a & 2 != 0 && b & 8 != 0,
            (Joins::Sides, true) => a & 4 != 0 && b & 1 != 0,
            (Joins::Whole, _) => true,
        };
        let mut worst: Option<(Seam, usize, usize, bool)> = None;
        let mut broken = 0;
        let pieces = match joins {
            Joins::Whole => self.rows.len(),
            _ => 16,
        };
        for a in 0..pieces {
            for b in 0..pieces {
                for down in [false, true] {
                    let empty = joins == Joins::Dual && (a == 0 || b == 0);
                    if empty || !matches(a, b, down) {
                        continue;
                    }
                    let (one, two) = (flat(self.rows[a].1[0]), flat(self.rows[b].1[0]));
                    // One that stands covers what lies behind it, so their edges don't meet on screen.
                    if down && two[3] > two[2] {
                        continue;
                    }
                    if let Some(gap) = self.seam(one, two, down) {
                        broken += 1;
                        if worst.is_none_or(|(most, ..)| gap.of() > most.of()) {
                            worst = Some((gap, a, b, down));
                        }
                    }
                }
            }
        }
        if let Some((gap, a, b, down)) = worst {
            let way = if down { "above" } else { "left of" };
            let message = format!(
                "{broken} pairs of pieces show a seam; the worst is piece {a} {way} piece {b}, {gap}"
            );
            findings.push(found(codes::VIEW_SEAM, self.name.clone(), message));
        }
    }

    /// Finds a backdrop whose sides don't meet.
    fn closes(&self, findings: &mut Vec<Finding>) {
        let cell = self.rows[0].1[0];
        if let Some(gap) = self.seam(cell, cell, false) {
            let message = format!(
                "its right side doesn't meet its left, {gap}: it shows a seam as it repeats"
            );
            findings.push(found(codes::VIEW_SEAM, self.name.clone(), message));
        }
    }

    /// The seam that shows between `one`'s right side and `two`'s left, or its bottom and the other's top
    /// with `down`, if one does.
    fn seam(&self, one: Rect, two: Rect, down: bool) -> Option<Seam> {
        let along = if down { one[2] } else { one[3].min(two[3]) };
        let at = |cell: Rect, line: u32, along: u32| match down {
            false => self.pixel(cell, line, along),
            true => self.pixel(cell, along, line),
        };
        // Between two neighboring lines: how far apart their pixels are, and their middles.
        let between = |one: Rect, last: u32, two: Rect, first: u32, along: u32| {
            let (mut far, mut step) = (0.0, [0.0; 3]);
            for along in 0..along {
                let (a, b) = (at(one, last, along), at(two, first, along));
                if a[3] == 0 && b[3] == 0 {
                    continue;
                }
                let [a, b] = [a, b].map(|pixel| oklab(shown(pixel, GREY)));
                far += distance(a, b);
                (0..3).for_each(|axis| step[axis] += b[axis] - a[axis]);
            }
            let count = along.max(1) as f32;
            [far / count, distance(step.map(|sum| sum / count), [0.0; 3])]
        };
        let last = if down { one[3] } else { one[2] } - 1;
        let [gap, step] = between(one, last, two, 0, along);
        if gap <= SEEN_SEAM && step <= SEEN_STEP {
            return None;
        }
        let mut inside = [0.0_f32; 2];
        for cell in [one, two] {
            let (lines, along) = match down {
                true => (cell[3], cell[2]),
                false => (cell[2], cell[3]),
            };
            for line in 1..lines {
                let here = between(cell, line - 1, cell, line, along);
                inside = [0, 1].map(|at| inside[at].max(here[at]));
            }
        }
        let shows = gap > SEEN_SEAM && gap > inside[0] * SEAM;
        let steps = step > SEEN_STEP && step > inside[1] * STEP;
        match (shows, steps) {
            (_, true) => Some(Seam::Step(step, inside[1])),
            (true, false) => Some(Seam::Gap(gap, inside[0])),
            (false, false) => None,
        }
    }
}

/// A seam between two edges, in OKLab, and the most there is of the same across a line inside them.
#[derive(Clone, Copy, Debug)]
enum Seam {
    /// How far apart their pixels are.
    Gap(f32, f32),
    /// How far apart their colors are all along.
    Step(f32, f32),
}

impl Seam {
    fn of(self) -> f32 {
        let (Self::Gap(far, _) | Self::Step(far, _)) = self;
        far
    }
}

impl std::fmt::Display for Seam {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (far, inside, how) = match self {
            Self::Gap(far, inside) => (far, inside, "apart"),
            Self::Step(far, inside) => (far, inside, "a step"),
        };
        write!(
            f,
            "{far:.3} {how} in OKLab where no line inside is over {inside:.3}"
        )
    }
}

/// Which way `degrees` counterclockwise from the right is, as a player sees it on the ground, for one of
/// so many `directions`.
fn way(degrees: f32, directions: u32) -> String {
    const WAYS: [&str; 8] = [
        "right",
        "right and away",
        "away",
        "left and away",
        "left",
        "left and toward the viewer",
        "toward the viewer",
        "right and toward the viewer",
    ];
    match directions {
        ..=8 => WAYS[(degrees / 45.0).round().rem_euclid(8.0) as usize].to_owned(),
        _ => format!("{:.0}° left of the right", degrees.rem_euclid(360.0)),
    }
}

/// The path without its extension of the sheet or picture at `path`, which may be without one.
fn stem(path: &Path) -> PathBuf {
    let known = |extension: &str| path.extension().is_some_and(|its| its == extension);
    match known("png") || known(Sheet::EXTENSION) {
        true => path.with_extension(""),
        false => path.to_path_buf(),
    }
}

/// A dual piece's `cell` as a tile map draws it: ground that hardly rises as its square alone, and a
/// cliff whole.
fn flat(cell: Rect) -> Rect {
    let [left, top, wide, tall] = cell;
    let rise = tall.saturating_sub(wide);
    if rise * 4 < wide {
        [left, top + rise, wide, tall - rise]
    } else {
        cell
    }
}

pub(crate) fn found(code: Code, about: String, message: String) -> Finding {
    Finding {
        code: code.as_str(),
        about,
        message,
        also: Vec::new(),
    }
}

/// `findings` with those of one picture and fault as one, so a sheet's shared fault is said once.
fn grouped(findings: Vec<Finding>) -> Vec<Finding> {
    let mut groups: Vec<Finding> = Vec::new();
    for finding in findings {
        let picture = |about: &str| about.split(": ").next().map(str::to_owned);
        let same = |group: &&mut Finding| {
            group.code == finding.code && picture(&group.about) == picture(&finding.about)
        };
        match groups.iter_mut().find(same) {
            Some(group) => {
                let name = finding
                    .about
                    .rsplit(": ")
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                if !group.also.contains(&name) && !group.about.ends_with(&format!(": {name}")) {
                    group.also.push(name);
                }
            }
            None => groups.push(finding),
        }
    }
    groups
}

pub(crate) fn apart(a: [u8; 3], b: [u8; 3]) -> f32 {
    distance(oklab(a), oklab(b))
}

pub(crate) fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    let square: f32 = a.iter().zip(b).map(|(a, b)| (a - b) * (a - b)).sum();
    square.sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes `name`.png of `size`, each pixel `pixel(x, y)`, and `name`.sheet if given.
    fn write(
        name: &str,
        size: [u32; 2],
        pixel: impl Fn(u32, u32) -> [u8; 4],
        sheet: Option<Sheet>,
    ) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gg-view-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a folder");
        let pixels = (0..size[1])
            .flat_map(|y| (0..size[0]).map(move |x| (x, y)))
            .flat_map(|(x, y)| pixel(x, y))
            .collect();
        let path = dir.join(name);
        (Picture { size, pixels })
            .write(&path.with_extension("png"))
            .expect("written");
        if let Some(sheet) = sheet {
            std::fs::write(path.with_extension("sheet"), sheet.text()).expect("written");
        }
        path
    }

    fn sheet(size: [u32; 2], cell: [u32; 2], models: usize) -> Sheet {
        Sheet {
            look: None,
            models: (0..models).map(|at| format!("m{at}")).collect(),
            maps: vec!["color".into()],
            size,
            cell,
            gutter: 0,
            columns: size[0] / cell[0],
            directions: 1,
            front: Sheet::AS_MADE,
            tile: None,
            pixels_per_metre: 32.0,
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
        }
    }

    fn codes_of(path: PathBuf, over: Option<PathBuf>) -> Vec<&'static str> {
        let viewing = Viewing {
            out: path.with_extension("view.png"),
            pictures: vec![path],
            over,
            ..Viewing::default()
        };
        let viewed = view(&viewing).expect("viewed");
        assert!(viewed.view.is_file() && viewed.size[0] == WIDTH);
        viewed.findings.iter().map(|found| found.code).collect()
    }

    /// A shaded ball inside its cell reads well; a flat square cut at its cell's side doesn't, nor
    /// a ball the color of what's behind it.
    #[test]
    fn a_sprite_is_told_flat_cut_off_or_faint() {
        let ball = |x: u32, y: u32| {
            let (dx, dy) = (x as f32 - 16.0, y as f32 - 16.0);
            let lit = (150.0 - 5.0 * dy - 3.0 * dx).clamp(0.0, 255.0) as u8;
            [
                lit,
                lit,
                lit,
                if dx * dx + dy * dy < 144.0 { 255 } else { 0 },
            ]
        };
        let good = write("ball", [32, 32], ball, None);
        assert_eq!(codes_of(good.clone(), None), [""; 0]);
        let square = |x: u32, _| [200, 60, 60, if x < 20 { 255 } else { 0 }];
        let flat = write("square", [32, 32], square, None);
        let expected = ["view.cut", "view.flat"];
        assert_eq!(codes_of(flat, None), expected);
        let grey = write("ground", [64, 64], |_, _| [150, 150, 150, 255], None);
        let over = Some(grey.with_extension("png"));
        // Lit from a side, it stands out there. One that hardly is, is lost all round, unless a dark
        // line rings it.
        assert_eq!(codes_of(good, over.clone()), [""; 0]);
        let dim = |lined: bool| {
            move |x: u32, y: u32| {
                let (dx, dy) = (x as f32 - 16.0, y as f32 - 16.0);
                let far = dx * dx + dy * dy;
                let lit = (150.0 - 1.6 * dy).clamp(0.0, 255.0) as u8;
                let ring = if lined && far > 110.0 { 20 } else { lit };
                [ring, ring, ring, if far < 144.0 { 255 } else { 0 }]
            }
        };
        let codes = |codes: Vec<&'static str>| codes.contains(&"view.faint");
        let lost = write("dim", [32, 32], dim(false), None);
        assert!(codes(codes_of(lost, over.clone())));
        // Its middle color is the backdrop's all the same.
        let lined = write("lined", [32, 32], dim(true), None);
        assert!(!codes(codes_of(lined, over)));
    }

    /// Pixel art in one color is read by its shape, and stills beside a clip share a band.
    #[test]
    fn one_color_is_no_cutout_in_pixel_art() {
        let clip = |name: &str, first: u32, frames: u32| SheetClip {
            speed: 0.0,
            model: "m0".into(),
            name: name.into(),
            first,
            frames,
            rate: 4.0,
            loops: frames > 1,
        };
        let described = Sheet {
            crisp: true,
            clips: vec![clip("hop", 0, 2), clip("key", 2, 1), clip("ring", 3, 1)],
            ..sheet([64, 16], [16, 16], 1)
        };
        let block = |x: u32, y: u32| {
            let inside = (4..12).contains(&(x % 16)) && (4 + x / 32..12).contains(&y);
            [255, 255, 255, if inside { 255 } else { 0 }]
        };
        let path = write("one_color", [64, 16], block, Some(described));
        let viewed = view(&Viewing {
            out: path.with_extension("view.png"),
            pictures: vec![path],
            ..Viewing::default()
        });
        let viewed = viewed.expect("viewed");
        let codes: Vec<_> = viewed.findings.iter().map(|found| found.code).collect();
        assert_eq!(codes, ["view.still"]);
        let stills = viewed
            .bands
            .iter()
            .filter(|(_, words)| words.contains("key, ring"));
        assert!(stills.count() >= 1, "{:?}", viewed.bands);
    }

    /// A square that steps evenly loops well; one that leaps back is told, and one that stays.
    #[test]
    fn a_clip_is_told_to_jump_or_stand_still() {
        let clip = |loops| SheetClip {
            speed: 0.0,
            model: "m0".into(),
            name: "run".into(),
            first: 0,
            frames: 8,
            rate: 12.0,
            loops,
        };
        let described = |loops| Sheet {
            clips: vec![clip(loops)],
            ..sheet([256, 32], [32, 32], 1)
        };
        // A square 8 across, at `place(frame)`, lighter toward its top.
        let moving = |place: fn(u32) -> u32| {
            move |x: u32, y: u32| {
                let from = place(x / 32);
                let inside = (from..from + 8).contains(&(x % 32)) && (8..24).contains(&y);
                [240 - (y * 6) as u8, 90, 90, if inside { 255 } else { 0 }]
            }
        };
        let round = write(
            "round",
            [256, 32],
            moving(|at| 6 + at.min(8 - at)),
            Some(described(true)),
        );
        assert_eq!(codes_of(round, None), [""; 0]);
        let leaps = write(
            "leaps",
            [256, 32],
            moving(|at| 6 + at),
            Some(described(true)),
        );
        assert_eq!(codes_of(leaps, None), ["view.jump"]);
        let still = write("still", [256, 32], moving(|_| 6), Some(described(true)));
        assert_eq!(codes_of(still, None), ["view.still"]);
    }

    /// A sheet's clips are shown each way they face, baked or drawn, and what's cut off in one of them
    /// is told.
    #[test]
    fn every_direction_is_shown_and_named() {
        // Rows of 4 cells of 16 pixels, a shade a direction. The last is cut off at its left.
        let pixel = |x: u32, y: u32| {
            let (row, column) = (y / 16, x % 16);
            let inside = (4..12).contains(&(y % 16)) && ((4..12).contains(&column) || row == 3);
            let shade = (60 + row * 40 + y % 16 * 4) as u8;
            [shade, shade, shade, if inside { 255 } else { 0 }]
        };
        let clip = SheetClip {
            model: "m0".into(),
            name: "walk".into(),
            first: 0,
            frames: 4,
            rate: 8.0,
            loops: true,
            speed: 0.0,
        };
        for crisp in [false, true] {
            let described = Sheet {
                directions: 4,
                front: 0.0,
                columns: 4,
                clips: vec![clip.clone()],
                crisp,
                ..sheet([64, 64], [16, 16], 1)
            };
            let path = write(&format!("turns{crisp}"), [64, 64], pixel, Some(described));
            let viewed = view(&Viewing {
                out: path.with_extension("view.png"),
                pictures: vec![path],
                ..Viewing::default()
            });
            let viewed = viewed.expect("viewed");
            let facing = "facing right, then away, then left, then toward the viewer";
            let band = viewed
                .bands
                .iter()
                .find(|(_, words)| words.ends_with(facing));
            let (top, _) = band.expect("each way").clone();
            let picture = Picture::read(&viewed.view).expect("read");
            let scale = if crisp { 3 } else { 1 };
            // The middle of each way's first frame.
            for way in 0..4 {
                let x = PAD + way * 4 * (16 * scale + PAD) + 8 * scale;
                let band_y = (top..top + 200).map(|y| ((y * WIDTH + x) * 4) as usize);
                let shade = (60 + way * 40 + 8 * 4) as u8;
                let shown = band_y.into_iter().any(|at| picture.pixels[at] == shade);
                assert!(shown, "way {way}, crisp {crisp}");
            }
            let cut = viewed.findings.iter().find(|it| it.code == "view.cut");
            let about = cut.map(|it| it.about.ends_with(": walk, facing toward the viewer"));
            assert_eq!(about, (!crisp).then_some(true), "{:?}", viewed.findings);
        }
    }

    /// A backdrop that ends as it starts repeats clean; a ramp across shows its seam.
    #[test]
    fn a_backdrop_is_told_its_seam() {
        let described = || Sheet {
            repeats: Some(4.0),
            crisp: false,
            ..sheet([128, 16], [128, 16], 1)
        };
        let wave = |x: u32, _| [64 + (x.min(128 - x)) as u8 * 2, 80, 90, 255];
        let clean = write("wave", [128, 16], wave, Some(described()));
        assert_eq!(codes_of(clean, None), [""; 0]);
        let ramp = |x: u32, _| [64 + x as u8, 80, 90, 255];
        let seam = write("ramp", [128, 16], ramp, Some(described()));
        assert_eq!(codes_of(seam, None), ["view.seam"]);
        // Noise isn't a seam, nor does it hide one: a ground that's lighter to its left.
        let told = |lift: u32| {
            let size = [128, 64];
            let described = Sheet {
                repeats: Some(4.0),
                ..sheet(size, size, 1)
            };
            let noisy = move |x: u32, y: u32| {
                let hash = gg_sha256::sha256(&[x as u8, y as u8]);
                let noise = u8::from_str_radix(&hash[..2], 16).expect("hex") / 5;
                let shade = 90 + noise + ((128 - x) * lift / 128) as u8;
                [shade, shade, shade, 255]
            };
            codes_of(
                write(&format!("noise{lift}"), size, noisy, Some(described)),
                None,
            )
        };
        assert_eq!(told(0), [""; 0]);
        assert_eq!(told(40), ["view.seam"]);
    }

    /// Ground baked straight down shows once, 3 × 3, measured, and is told its seam. One as fine as a
    /// scene's texture is held to a photograph's contrast, and a small tile isn't.
    #[test]
    fn ground_from_above_is_shown_as_it_repeats() {
        let ground = |name: &str, fine: f32| {
            let described = Sheet {
                tile: Some(1.0),
                pixels_per_metre: fine,
                ..sheet([64, 64], [64, 64], 1)
            };
            let path = write(
                name,
                [64, 64],
                |x, _| [64 + x as u8 * 2, 90, 80, 255],
                Some(described),
            );
            let viewed = view(&Viewing {
                out: path.with_extension("view.png"),
                pictures: vec![path],
                ..Viewing::default()
            });
            viewed.expect("viewed")
        };
        let (small, fine) = (ground("small_floor", 64.0), ground("fine_floor", 512.0));
        assert_eq!((small.bands.len(), small.grounds.len()), (1, 1));
        assert_eq!(small.findings.len(), 1, "{:?}", small.findings);
        let codes: Vec<&str> = fine.findings.iter().map(|found| found.code).collect();
        assert_eq!(codes, ["view.plain", "view.repeat", "view.seam"]);
        assert_eq!(small.findings[0].code, "view.seam");
    }

    /// Dual pieces cut from one ground meet; one piece of another color shows seams.
    #[test]
    fn a_tile_sets_seams_are_told() {
        let described = || Sheet {
            tile: Some(1.0),
            ..sheet([128, 128], [32, 32], 16)
        };
        let ground = |odd: u8| {
            move |x: u32, y: u32| {
                let piece = y / 32 * 4 + x / 32;
                let quadrant = (x % 32 / 16) + 2 * (y % 32 / 16);
                let solid = piece >> quadrant & 1 == 1;
                let shade = if piece == 15 { odd } else { 90 };
                [shade, 70, 60, if solid { 255 } else { 0 }]
            }
        };
        let clean = write("ground16", [128, 128], ground(90), Some(described()));
        assert_eq!(codes_of(clean, None), [""; 0]);
        let odd = write("odd16", [128, 128], ground(200), Some(described()));
        assert_eq!(codes_of(odd, None), ["view.seam"]);
        // As many tiles with names of their own don't join.
        let mut loose = described();
        loose.models[2] = "well".to_owned();
        let loose = write("loose16", [128, 128], ground(200), Some(loose));
        assert_eq!(codes_of(loose, None), [""; 0]);
    }

    /// A second set is laid out over the first one's ground, and one that rises has room above.
    #[test]
    fn a_set_lies_over_the_first() {
        let set = |name: &str, tall: u32, color: [u8; 3]| {
            let described = Sheet {
                tile: Some(1.0),
                ..sheet([128, tall * 4], [32, tall], 16)
            };
            let [r, g, b] = color;
            let pixel = move |x: u32, y: u32| {
                let piece = y / tall * 4 + x / 32;
                let quadrant = (x % 32 / 16) + 2 * (y % tall / (tall / 2));
                [r, g, b, if piece >> quadrant & 1 == 1 { 255 } else { 0 }]
            };
            write(name, [128, tall * 4], pixel, Some(described))
        };
        let (lava, cliff) = (
            set("lava", 32, [250, 90, 20]),
            set("cliff", 64, [60, 60, 66]),
        );
        let viewed = view(&Viewing {
            out: lava.with_extension("view.png"),
            sets: vec![(lava, Joins::Dual), (cliff, Joins::Dual)],
            scale: Some(1.0),
            ..Viewing::default()
        });
        let viewed = viewed.expect("viewed");
        let picture = Picture::read(&viewed.view).expect("read");
        let at = |x: u32, y: u32| picture.pixels[((y * WIDTH + x) * 4) as usize];
        let tops: Vec<u32> = viewed.bands.iter().map(|(top, _)| *top).collect();
        let [first, below, second, last] = tops[..] else {
            panic!("two bands a set: {:?}", viewed.bands);
        };
        // Open sky over the first set, and its ground behind the second, up to the band's top.
        assert_eq!((at(4, first + 2), at(4, second + 2)), (LIGHT[0], 250));
        assert_eq!(last - second, below - first + 32, "room for a tile's rise");
    }

    /// Whole tiles are laid side by side, and one that doesn't meet another is told.
    #[test]
    fn whole_tiles_lie_side_by_side() {
        let tiles = |name: &str, last: u8| {
            let described = Sheet {
                tile: Some(1.0),
                ..sheet([96, 32], [32, 32], 3)
            };
            let pixel = move |x: u32, _: u32| [if x < 64 { 90 } else { last }, 70, 60, 255];
            let tiles = write(name, [96, 32], pixel, Some(described));
            let viewed = view(&Viewing {
                out: tiles.with_extension("view.png"),
                sets: vec![(tiles, Joins::Whole)],
                ..Viewing::default()
            });
            viewed.expect("viewed")
        };
        let codes = |viewed: &Viewed| {
            let codes = viewed.findings.iter().map(|found| found.code);
            codes.collect::<Vec<_>>()
        };
        let clean = tiles("slabs", 90);
        assert_eq!(codes(&clean), [""; 0]);
        // Every place of the level has one.
        let picture = Picture::read(&clean.view).expect("read");
        let top = clean.bands[0].0;
        let rows = (top + 2..clean.bands[1].0 - 2).step_by(8);
        for (x, y) in rows.flat_map(|y| (0..WIDTH).step_by(16).map(move |x| (x, y))) {
            let at = ((y * WIDTH + x) * 4) as usize;
            assert_eq!(picture.pixels[at..at + 3], [90, 70, 60], "{x}, {y}");
        }
        assert_eq!(codes(&tiles("odd_slabs", 200)), ["view.seam"]);
    }
}
