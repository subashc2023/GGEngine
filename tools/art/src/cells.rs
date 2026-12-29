//! What a project's scenes and prefabs show of a sheet by its cells' numbers, and which of it a sheet
//! laid out anew moved from under them.
//!
//! A sprite with a `SheetClip` names its art, so a new layout can't move it. Still props, tiles, bullets
//! and a flipbook alone hold a cell's number or place. So a build holds a sheet's last layout to its new
//! one ([`moved`]), and its stamp keeps what moved until the scenes follow ([`standing`]).
//!
//! Art renamed where it stands hasn't moved. Names that only count, as `c00` and `c01`, hide a move.
//! Numbers in scripts and code aren't read.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use gg_api::Sheet;
use gg_api::asset::{self, Meta};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::codes;
use crate::recipe::Place;

/// The most cells one entry is held to: a tile's looks times its frames can be any number.
const MOST: u32 = 1 << 16;

/// Something in a scene or prefab that shows other art than it did, by a sheet's cells' numbers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Moved {
    /// The scene's or prefab's file, from the project's folder.
    pub file: String,
    /// The entity's ID.
    pub entity: String,
    /// The component, and a tile's symbol.
    pub part: String,
    /// The sheet's path from the asset root, without extension.
    pub sheet: String,
    /// The cells it shows, in words.
    pub shows: String,
    /// The art that was there.
    pub was: Vec<String>,
}

/// A sheet's art by its cells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    /// Cells across and down.
    grid: [u32; 2],
    /// Each cell's art, as `fox/run/3@1`: the model, the clip, its frame and the direction.
    cells: Vec<Option<String>>,
    /// Each clip's name facing one way, by its first cell and its frames.
    clips: BTreeMap<[u32; 2], String>,
}

impl Layout {
    pub fn of(sheet: &Sheet) -> Self {
        let grid = sheet.grid();
        let count = u64::from(grid[0]) * u64::from(grid[1]);
        let mut cells = vec![None; count.min(u64::from(MOST)) as usize];
        let mut clips = BTreeMap::new();
        let directions = sheet.directions.max(1);
        for ([model, clip], [first, frames, turn], _) in sheet.cells() {
            let called = match clip.is_empty() {
                true => model,
                false => format!("{model}/{clip}"),
            };
            for direction in 0..directions {
                let facing = match directions {
                    1 => String::new(),
                    _ => format!("@{direction}"),
                };
                let from = first.saturating_add(direction.saturating_mul(turn));
                if frames > 1 {
                    clips.insert([from, frames], format!("{called}{facing}"));
                }
                for frame in 0..frames {
                    let at = from.saturating_add(frame) as usize;
                    if let Some(cell) = cells.get_mut(at) {
                        *cell = Some(match frames {
                            1 => format!("{called}{facing}"),
                            _ => format!("{called}/{frame}{facing}"),
                        });
                    }
                }
            }
        }
        Self { grid, cells, clips }
    }

    /// The layout of the sheet at `base`, a path without extension, if one that reads is there.
    pub fn read(base: &Path) -> Option<Self> {
        let sheet = Sheet::read(&base.with_added_extension(Sheet::EXTENSION));
        sheet.ok().map(|sheet| Self::of(&sheet))
    }

    /// Every name in it, clips' too.
    fn names(&self) -> HashSet<&str> {
        let cells = self.cells.iter().flatten();
        cells.chain(self.clips.values()).map(|it| &**it).collect()
    }

    /// The art `shows` shows, a cell each, or a whole clip as one. `None` if this isn't the grid it cuts,
    /// or it isn't in one cell.
    fn shown(&self, shows: &Shows) -> Option<Vec<Option<&str>>> {
        let run = |first: u32, count: u32| {
            let cells = (first..first.saturating_add(count.min(MOST)))
                .map(|at| self.cells.get(at as usize)?.as_deref());
            Some(cells.collect())
        };
        match *shows {
            Shows::Book { grid, .. } if grid != self.grid => None,
            Shows::Book { first, frames, .. } => match self.clips.get(&[first, frames]) {
                Some(clip) => Some(vec![Some(clip)]),
                None => run(first, frames),
            },
            Shows::Cells { first, count } => run(first, count),
            Shows::Place([from, to]) => {
                let mut cell = [0; 2];
                for axis in 0..2 {
                    let cells = f64::from(self.grid[axis]);
                    let ends = [from[axis], to[axis]].map(|end| f64::from(end) * cells);
                    let [first, last] = [ends[0].min(ends[1]), ends[0].max(ends[1])];
                    // A place's ends are rounded.
                    let at = (first + 0.001).floor();
                    if !(at >= 0.0 && last <= at + 1.001) {
                        return None;
                    }
                    cell[axis] = at as u32;
                }
                run(
                    cell[1].saturating_mul(self.grid[0]).saturating_add(cell[0]),
                    1,
                )
            }
        }
    }

    /// The art `shows` showed in this layout that isn't where it was in `new`.
    ///
    /// A cell whose old name is gone and whose new one is new was only renamed.
    fn moved(&self, new: &Self, shows: &Shows) -> Vec<String> {
        let Some(before) = self.shown(shows) else {
            return Vec::new();
        };
        let (old_names, new_names) = (self.names(), new.names());
        let gone: Vec<&str> = match new.shown(shows) {
            Some(after) if after.len() == before.len() => (before.iter().zip(after))
                .filter_map(|(&was, now)| Some((was?, now)))
                .filter(|&(was, now)| {
                    now != Some(was)
                        && (new_names.contains(was)
                            || now.is_none_or(|now| old_names.contains(now)))
                })
                .map(|(was, _)| was)
                .collect(),
            _ => before.into_iter().flatten().collect(),
        };
        gone.into_iter().map(str::to_owned).collect()
    }
}

/// Which of a sheet's cells an entry shows.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Shows {
    /// Cells from `first` on, of a grid of its own.
    Book {
        grid: [u32; 2],
        first: u32,
        frames: u32,
    },
    /// Cells from `first` on, as the sheet lays them out.
    Cells { first: u32, count: u32 },
    /// A part of the sheet between two corners, from 0 to 1.
    Place([[f32; 2]; 2]),
}

impl fmt::Display for Shows {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let run = |f: &mut fmt::Formatter<'_>, first: u32, count: u32| match count {
            0 | 1 => write!(f, "cell {first}"),
            _ => write!(f, "cells {first} to {}", first.saturating_add(count - 1)),
        };
        match *self {
            Self::Book {
                grid: [columns, rows],
                first,
                frames,
            } => {
                run(f, first, frames)?;
                write!(f, " of {columns} by {rows}")
            }
            Self::Cells { first, count } => run(f, first, count),
            Self::Place([[x, y], [right, bottom]]) => {
                write!(f, "the part from ({x}, {y}) to ({right}, {bottom})")
            }
        }
    }
}

/// An entry of a scene or prefab that shows a sheet's cells by number.
#[derive(Debug, PartialEq)]
struct Use {
    entity: String,
    name: String,
    part: String,
    texture: String,
    shows: Shows,
}

/// The parts of a scene or prefab that say which cells it shows. RON skips the others.
#[derive(Deserialize)]
struct Scene {
    entities: BTreeMap<String, Parts>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Parts {
    #[serde(rename = "Name")]
    name: Called,
    #[serde(rename = "Sprite")]
    sprite: Pictured,
    #[serde(rename = "Flipbook")]
    book: Book,
    #[serde(rename = "SheetClip")]
    clip: Clip,
    #[serde(rename = "TileMap")]
    map: Tiled,
    #[serde(rename = "TileWorld")]
    world: Tiled,
    #[serde(rename = "BulletEmitter2D")]
    bullets: Pictured,
}

#[derive(Default, Deserialize)]
struct Called(String);

/// A sprite, or an emitter of bullets, which has a cell in place of a part.
#[derive(Deserialize)]
#[serde(default)]
struct Pictured {
    texture: Option<String>,
    rect: Vec<(f32, f32)>,
    cell: u32,
}

impl Default for Pictured {
    fn default() -> Self {
        Self {
            texture: None,
            rect: vec![(0.0, 0.0), (1.0, 1.0)],
            cell: u32::MAX,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Book {
    columns: u32,
    rows: u32,
    first: u32,
    frames: u32,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Clip {
    name: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Tiled {
    sheet: Option<String>,
    legend: Vec<Tile>,
}

#[derive(Deserialize)]
struct Tile {
    symbol: String,
    cell: u32,
    #[serde(default)]
    variants: u32,
    #[serde(default)]
    frames: u32,
    #[serde(default)]
    joins: Joins,
}

/// As gg-sim's `Joins`.
#[derive(Clone, Copy, Default, Deserialize)]
enum Joins {
    #[default]
    Alone,
    Sides,
    Dual,
    Turned,
    Walls,
}

/// What `text`, a scene's or prefab's, shows by cells' numbers.
fn uses(text: &str) -> Result<Vec<Use>, ron::error::SpannedError> {
    let scene: Scene = ron::from_str(text)?;
    let mut uses = Vec::new();
    for (entity, parts) in scene.entities {
        let mut add = |part: String, texture: &str, shows| {
            uses.push(Use {
                entity: entity.clone(),
                name: parts.name.0.clone(),
                part,
                texture: texture.to_owned(),
                shows,
            });
        };
        if let Some(texture) = &parts.sprite.texture
            && parts.clip.name.is_empty()
        {
            let Book {
                columns,
                rows,
                first,
                frames,
            } = parts.book;
            match frames {
                0 => {
                    let corner =
                        |at: usize| (parts.sprite.rect.get(at)).map_or([0.0; 2], |&(x, y)| [x, y]);
                    let shows = Shows::Place([corner(0), corner(1)]);
                    add("Sprite".into(), texture, shows);
                }
                _ => {
                    let grid = [columns, rows];
                    let shows = Shows::Book {
                        grid,
                        first,
                        frames,
                    };
                    add("Flipbook".into(), texture, shows);
                }
            }
        }
        // `u32::MAX` is the whole texture.
        if let Some(texture) = &parts.bullets.texture
            && parts.bullets.cell != u32::MAX
        {
            let shows = Shows::Cells {
                first: parts.bullets.cell,
                count: 1,
            };
            add("BulletEmitter2D".into(), texture, shows);
        }
        for (part, tiled) in [("TileMap", &parts.map), ("TileWorld", &parts.world)] {
            let Some(sheet) = &tiled.sheet else {
                continue;
            };
            for tile in &tiled.legend {
                let looks = match tile.joins {
                    Joins::Alone => 1,
                    Joins::Turned => 5,
                    Joins::Sides | Joins::Dual | Joins::Walls => 16,
                };
                let sets = tile.variants.max(1).saturating_mul(tile.frames.max(1));
                let shows = Shows::Cells {
                    first: tile.cell,
                    count: sets.saturating_mul(looks),
                };
                add(format!("{part} {:?}", tile.symbol), sheet, shows);
            }
        }
    }
    Ok(uses)
}

/// The project's scenes and prefabs.
fn files(place: &Place) -> BTreeSet<PathBuf> {
    let scenes = gg_api::Project::read(&place.project)
        .map(|project| project.scene_dirs(&place.project))
        .unwrap_or_default();
    let of = |root: &Path, extension: &'static str| {
        let (found, _) = asset::files(root);
        let files = found.into_iter().map(|found| found.file);
        files.filter(move |file| file.extension().is_some_and(|its| its == extension))
    };
    let scenes = scenes.iter().flat_map(|dir| of(dir, "ron"));
    scenes.chain(of(&place.assets, "prefab")).collect()
}

/// How scenes name the texture of the sheet at `sheet`, a path from the asset root: by its ID, or its
/// path.
fn named(place: &Place, sheet: &str) -> Vec<String> {
    let colors = Sheet::picture(Path::new(sheet), "color");
    let id = Meta::read(&Meta::path(&place.assets.join(&colors))).ok();
    let id = id.map(|meta| meta.id.to_string());
    id.into_iter().chain([place_path(&colors)]).collect()
}

fn place_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// What scenes and prefabs show of `sheet`, laid out as `old`, that `new` moves from under them.
///
/// `sheet` is a path from the asset root, without extension. A finding comes for each file that shows it
/// and doesn't read.
pub fn moved(place: &Place, sheet: &str, old: &Layout, new: &Layout) -> (Vec<Moved>, Vec<Value>) {
    let mut unread = Vec::new();
    if old == new {
        return (Vec::new(), unread);
    }
    let named = named(place, sheet);
    let mut moved = Vec::new();
    for file in files(place) {
        let text = fs::read_to_string(&file).unwrap_or_default();
        if !named.iter().any(|name| text.contains(&**name)) {
            continue;
        }
        let uses = match uses(&text) {
            Ok(uses) => uses,
            Err(error) => {
                let message =
                    format!("it shows {sheet}, laid out anew, and can't be read: {error}");
                let code = codes::SHEET_UNREAD.as_str();
                unread.push(json!({"code": code, "file": place.shown(&file), "message": message}));
                continue;
            }
        };
        for its in uses.iter().filter(|its| named.contains(&its.texture)) {
            let was = old.moved(new, &its.shows);
            if !was.is_empty() {
                moved.push(Moved {
                    file: place.shown(&file),
                    entity: its.entity.clone(),
                    part: its.part.clone(),
                    sheet: sheet.to_owned(),
                    shows: its.shows.to_string(),
                    was,
                });
            }
        }
    }
    (moved, unread)
}

/// Which of `moved` still show what they shouldn't, each with a finding, by the layouts `layout` gives of
/// sheets by path.
///
/// One that shows other cells now, or another sheet, was seen to. So was one whose art came back. A file
/// that doesn't read keeps its own.
pub fn standing(
    place: &Place,
    moved: &[Moved],
    layout: impl Fn(&str) -> Option<Layout>,
) -> Vec<(Moved, Value)> {
    let mut read: BTreeMap<&str, Option<Vec<Use>>> = BTreeMap::new();
    let mut sheets: BTreeMap<&str, Option<(Layout, Vec<String>)>> = BTreeMap::new();
    let mut left = Vec::new();
    for its in moved {
        let sheet = sheets
            .entry(&its.sheet)
            .or_insert_with(|| Some((layout(&its.sheet)?, named(place, &its.sheet))));
        let Some((layout, named)) = sheet else {
            continue;
        };
        let uses = read.entry(&its.file).or_insert_with(|| {
            let text = fs::read_to_string(place.file(&its.file));
            text.map_or(Some(Vec::new()), |text| uses(&text).ok())
        });
        let mut name = its.entity.clone();
        if let Some(uses) = uses {
            let held = uses.iter().find(|held| {
                held.entity == its.entity
                    && held.part == its.part
                    && named.contains(&held.texture)
                    && held.shows.to_string() == its.shows
            });
            let Some(held) = held else {
                continue;
            };
            let now = layout.shown(&held.shows).unwrap_or_default();
            if (its.was.iter()).all(|was| now.contains(&Some(&**was))) {
                continue;
            }
            if !held.name.is_empty() {
                name.clone_from(&held.name);
            }
        }
        let finding = json!({
            "code": codes::SHEET_MOVED.as_str(),
            "file": its.file,
            "entity": its.entity,
            "message": its.told(&name, layout),
        });
        left.push((its.clone(), finding));
    }
    left
}

impl Moved {
    /// Whether it's of the same entry as `other`, showing the same cells.
    pub fn same(&self, other: &Self) -> bool {
        let entry = |its: &Self| {
            [&its.file, &its.entity, &its.part, &its.sheet, &its.shows].map(String::clone)
        };
        entry(self) == entry(other)
    }

    /// What's wrong with it, and what to do, for the entity called `name`.
    fn told(&self, name: &str, now: &Layout) -> String {
        let art = match &*self.was {
            [one] => one.clone(),
            [one, other] => format!("{one} and {other}"),
            [one, rest @ ..] => format!("{one} and {} more", rest.len()),
            [] => String::new(),
        };
        let first = self.was.first().map_or("", |first| first);
        let clip = now.clips.iter().find(|(_, clip)| **clip == *first);
        let cell = || (now.cells.iter()).position(|cell| cell.as_deref() == Some(first));
        let place = match (clip, cell()) {
            (Some(([from, frames], _)), _) => {
                let to = from.saturating_add(frames.saturating_sub(1));
                format!("{first} is cells {from} to {to} now")
            }
            (None, Some(at)) => format!("{first} is cell {at} now"),
            (None, None) => format!("{first} isn't on it now"),
        };
        let [columns, rows] = now.grid;
        let name_it = match self.part == "Flipbook" {
            true => ", or name its clip in a `SheetClip`, which no layout moves",
            false => "",
        };
        format!(
            "{name}'s {} showed {art} by {}, but {} is laid out anew, {columns} by {rows}: {place}. \
             Show it by its new cells{name_it}. If it's right already, take it out of its recipe's \
             stamp's `moved`",
            self.part, self.shows, self.sheet
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sheet of `columns` by 2 cells of 10 pixels with a gutter, a model a cell, and `clips`: each
    /// one's name, first cell and frames, of the first model.
    fn layout(columns: u32, models: &[&str], clips: &[(&str, u32, u32)]) -> Layout {
        let clips: Vec<String> = (clips.iter())
            .map(|(name, first, frames)| {
                format!(
                    r#"(model: "{}", name: "{name}", first: {first}, frames: {frames}, rate: 8.0, loops: true)"#,
                    models[0]
                )
            })
            .collect();
        let text = format!(
            r#"(look: None, models: {models:?}, maps: ["color"], size: ({}, 24), cell: (10, 10), gutter: 1,
                columns: {columns}, directions: 1, tile: None, pixels_per_metre: 10.0, y_scale: 1.0,
                span: 1.0, pivot: (0.0, 0.0), camera: (0.0, 0.0, 0.0, 1.0), glow: 0.0, clips: [{}])"#,
            columns * 12,
            clips.join(", ")
        );
        Layout::of(&Sheet::parse(&text).expect("a sheet"))
    }

    fn cells(first: u32, count: u32) -> Shows {
        Shows::Cells { first, count }
    }

    /// Art that other art took the place of has moved, and so has what the sheet dropped. Art renamed
    /// where it stands hasn't, nor what's past a sheet's art both times.
    #[test]
    fn art_moves_when_other_art_takes_its_cells() {
        let old = layout(3, &["crate", "torch_0", "torch_1", "skull"], &[]);
        assert!(old.moved(&old, &cells(0, 4)).is_empty());
        let swapped = layout(3, &["skull", "torch_0", "torch_1", "crate"], &[]);
        assert_eq!(old.moved(&swapped, &cells(0, 1)), ["crate"]);
        assert!(old.moved(&swapped, &cells(1, 2)).is_empty());
        assert_eq!(old.moved(&swapped, &cells(0, 9)), ["crate", "skull"]);
        let renamed = layout(3, &["box", "torch_0", "torch_1", "skull"], &[]);
        assert!(old.moved(&renamed, &cells(0, 4)).is_empty());
        // The torch is gone, and the skull, which stood elsewhere, is where it burned.
        let without = layout(3, &["crate", "skull"], &[]);
        assert_eq!(old.moved(&without, &cells(1, 2)), ["torch_0", "torch_1"]);
        assert!(old.moved(&without, &cells(5, 1)).is_empty());
    }

    /// A place in a sheet, or a flipbook's own grid, is of the grid it was made for. One across cells was
    /// never of one.
    #[test]
    fn another_grid_moves_every_place_but_what_still_lies_in_its_art() {
        let names = ["crate", "torch_0", "torch_1", "skull"];
        let (old, wider) = (layout(2, &names, &[]), layout(4, &names, &[]));
        let place = |x: f32, right: f32| Shows::Place([[x, 0.05], [right, 0.45]]);
        assert_eq!(old.moved(&wider, &place(0.55, 0.95)), ["torch_0"]);
        assert!(old.moved(&wider, &place(0.05, 0.2)).is_empty());
        // Mirrored.
        assert_eq!(old.moved(&wider, &place(0.95, 0.55)), ["torch_0"]);
        assert!(old.moved(&wider, &place(0.3, 0.7)).is_empty());
        let book = |columns| Shows::Book {
            grid: [columns, 2],
            first: 1,
            frames: 2,
        };
        assert_eq!(old.moved(&wider, &book(2)), ["torch_0", "torch_1"]);
        assert!(
            old.moved(&wider, &book(4)).is_empty(),
            "it was wrong before"
        );
        assert!(
            old.moved(&wider, &cells(1, 2)).is_empty(),
            "by number alone"
        );
    }

    /// A flipbook that played a whole clip has it moved if the clip has other cells or more of them.
    #[test]
    fn a_clip_drawn_at_another_rate_moves_from_a_flipbook() {
        let old = layout(6, &["fox"], &[("idle", 0, 2), ("run", 2, 4)]);
        let run = Shows::Book {
            grid: [6, 2],
            first: 2,
            frames: 4,
        };
        assert!(old.moved(&old, &run).is_empty());
        let smoother = layout(6, &["fox"], &[("idle", 0, 2), ("run", 2, 8)]);
        assert_eq!(old.moved(&smoother, &run), ["fox/run"]);
        let renamed = layout(6, &["fox"], &[("idle", 0, 2), ("sprint", 2, 4)]);
        assert!(old.moved(&renamed, &run).is_empty());
    }

    /// Every component that numbers cells is read, among others of any kind. A sprite that names its
    /// clip isn't one, nor bullets that show a whole texture.
    #[test]
    fn a_scenes_numbers_are_read() {
        let text = r#"(entities: {
            "01": (
                Camera: (projection: Perspective(fov: 0.6, near: 0.1), primary: true),
                Name: ("Crate"),
                Sprite: (color: (1.0, 1.0, 1.0, 1.0), texture: Some("ab"), rect: [(0.5, 0.0), (0.75, 0.5)],
                    sampler: NearestClamp, normal_map: None),
                Tweens: ([(property: Alpha, to: Number(-0.5), curve: Sine)]),
            ),
            "02": (
                Flipbook: (columns: 6, rows: 5, first: 16, frames: 2, rate: 6.0, playback: Loop),
                Sprite: (texture: Some("ab")),
            ),
            "03": (
                Flipbook: (columns: 6, rows: 5, first: 16, frames: 2),
                SheetClip: (name: "torch", direction: 0),
                Sprite: (texture: Some("ab")),
            ),
            "04": (
                TileMap: (sheet: Some("cd"), columns: 1, rows: 1, tiles: ["=="], legend: [
                    (symbol: "=", cell: 4, variants: 2, frames: 1, joins: Dual, under: ""),
                    (symbol: ".", cell: 40, variants: 1, frames: 3, joins: Alone, under: ""),
                ]),
            ),
            "05": (BulletEmitter2D: (texture: Some("ef"), cell: 7)),
            "06": (BulletEmitter2D: (texture: Some("ef"), cell: 4294967295)),
        })"#;
        let read = uses(text).expect("a scene");
        let told: Vec<String> = (read.iter())
            .map(|its| format!("{} {} {}: {}", its.entity, its.part, its.texture, its.shows))
            .collect();
        let expected = [
            "01 Sprite ab: the part from (0.5, 0) to (0.75, 0.5)",
            "02 Flipbook ab: cells 16 to 17 of 6 by 5",
            "04 TileMap \"=\" cd: cells 4 to 35",
            "04 TileMap \".\" cd: cells 40 to 42",
            "05 BulletEmitter2D ef: cell 7",
        ];
        assert_eq!(told, expected);
        assert_eq!(read[0].name, "Crate");
        assert!(uses("(entities: {").is_err());
    }
}
