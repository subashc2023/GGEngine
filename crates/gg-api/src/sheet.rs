//! Sheets' descriptions: what a bake drew into a set of sprite sheets, and how to show them
//! (ARCHITECTURE.md's Art).
//!
//! A bake writing `rocks.png` writes `rocks.sheet` beside it: this, as RON. The sheets' maps are
//! `rocks.png` for colors and `rocks.<map>.png` for the rest, each [`Sheet::size`].

use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::{
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::Failure;
use crate::codes;
use crate::project::is_folder_name;

/// A clip's cells as [`Sheet::cells`] gives them to the engine, which doesn't build on this crate.
///
/// - Its model and name.
/// - Its first cell, its frames and the cells from one direction's first to the next's.
/// - Its frames a second, whether it loops, and its [`SheetClip::speed`].
pub type ClipCells = ([String; 2], [u32; 3], (f32, bool, f32));

/// A clip baked into a sheet: a model's animation as cells played in order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SheetClip {
    /// Its model, by name among the sheet's models.
    pub model: String,
    /// The animation's name, or empty for a model without any, which has a cell.
    pub name: String,
    /// Its first cell facing row 0, counted row by row from the sheet's top left. Direction `k`'s
    /// cells start `k * frames` after it.
    pub first: u32,
    /// Its cells, one after another, from `first` on.
    pub frames: u32,
    /// Cells a second that play it at its speed.
    pub rate: f32,
    /// Whether it ends where it starts, so it plays round.
    pub loops: bool,
    /// Metres a second a walk or run goes forward at, played at its rate: a game that moves it
    /// faster plays it faster by as much, for its feet not to slide. 0 for any other.
    #[serde(default, skip_serializing_if = "none")]
    pub speed: f32,
}

fn none(speed: &f32) -> bool {
    *speed == 0.0
}

fn as_made() -> f32 {
    Sheet::AS_MADE
}

fn is_as_made(front: &f32) -> bool {
    *front == Sheet::AS_MADE
}

/// A set of sprite sheets' description, as its `.sheet` file holds it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sheet {
    /// The look the models were drawn in, by name, if one was named.
    pub look: Option<String>,
    /// The models, by their files' names without extensions, in their cells' order.
    pub models: Vec<String>,
    /// The maps drawn: `color`, then `normal` and `surface` unless its look isn't
    /// [`lit`](crate::Look::lit), then those of `shadow`, `glow`, `tint` and
    /// `height` that apply. `color` is `<name>.png`; the rest are `<name>.<map>.png`.
    pub maps: Vec<String>,
    /// The sheets' size in pixels, across then down.
    pub size: [u32; 2],
    /// A cell's size in pixels, across then down, without its gutters.
    pub cell: [u32; 2],
    /// Pixels round each cell that repeat its edge.
    pub gutter: u32,
    /// Models across a sheet: model `m` is column `m % columns`.
    pub columns: u32,
    /// Cells a model has, one per direction, down: row `k` faces `k` of them counterclockwise
    /// from `front`.
    pub directions: u32,
    /// Where row 0 faces, in degrees counterclockwise from the ground's +X.
    /// [`AS_MADE`](Self::AS_MADE) unless the file says, and always for a tile's pieces.
    #[serde(default = "as_made", skip_serializing_if = "is_as_made")]
    pub front: f32,
    /// The side in metres of the ground's square that framed each cell, for a tile's pieces;
    /// `None` for cells framed round the models' origin.
    pub tile: Option<f32>,
    /// Screen pixels a metre across.
    pub pixels_per_metre: f32,
    /// What screen y is stretched by: 1 / sin(pitch) for a look whose ground is square on
    /// screen.
    pub y_scale: f32,
    /// Metres a cell spans across: a sprite's scale that shows its model at its size.
    pub span: f32,
    /// Where the models' origin is in a cell, from -0.5 to 0.5, across then up.
    pub pivot: [f32; 2],
    /// The camera they were drawn from, a quaternion x, y, z, w, as [`Look::rotation`] gives
    /// it.
    ///
    /// [`Look::rotation`]: crate::Look::rotation
    pub camera: [f32; 4],
    /// The linear emission that 255 stands for in the glow map.
    pub glow: f32,
    /// The metres over z = 0 that 0 and 255 stand for in the height map, if it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relief: Option<[f32; 2]>,
    /// The metres after which a backdrop's cell repeats across; `None` for any other bake.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeats: Option<f32>,
    /// Whether it's pixel art, whose pixels show as squares however far they're enlarged.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub crisp: bool,
    /// What the models play, if any moves: cells then lie clip by clip, `columns` across, instead
    /// of a column a model.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clips: Vec<SheetClip>,
}

impl Sheet {
    /// The extension of a sheet's description.
    pub const EXTENSION: &str = "sheet";

    /// Every map a sheet can have, as [`maps`](Self::maps) names them.
    pub const MAPS: [&str; 7] = [
        "color", "normal", "surface", "shadow", "glow", "tint", "height",
    ];

    /// The picture of `map`, one of [`MAPS`](Self::MAPS), of the sheet at `base`, a path without an
    /// extension.
    pub fn picture(base: &Path, map: &str) -> PathBuf {
        match map {
            "color" => base.with_added_extension("png"),
            map => base.with_added_extension(format!("{map}.png")),
        }
    }

    /// The [`front`](Self::front) of a model as made, which faces the ground's -Y.
    pub const AS_MADE: f32 = -90.0;

    /// The most bytes a `.sheet` file may hold: 1 MiB.
    pub const MOST_BYTES: u64 = 1 << 20;

    /// Clip `name` of model `model`, or of the first model that has it if `None`.
    pub fn clip(&self, model: Option<&str>, name: &str) -> Option<&SheetClip> {
        (self.clips.iter())
            .find(|clip| clip.name == name && model.is_none_or(|model| clip.model == model))
    }

    /// Every clip's cells, or every model's in a sheet without clips, whose clip's name is empty.
    pub fn cells(&self) -> Vec<ClipCells> {
        let columns = self.columns.max(1);
        if self.clips.is_empty() {
            return (0u32..)
                .zip(&self.models)
                .map(|(at, model)| {
                    let first = at / columns * self.directions * columns + at % columns;
                    let names = [model.clone(), String::new()];
                    (names, [first, 1, columns], (0.0, false, 0.0))
                })
                .collect();
        }
        (self.clips.iter())
            .map(|clip| {
                let names = [clip.model.clone(), clip.name.clone()];
                let cells = [clip.first, clip.frames, clip.frames];
                (names, cells, (clip.rate, clip.loops, clip.speed))
            })
            .collect()
    }

    /// The pixel at the top left of cell `cell`, counted row by row, inside its gutter.
    pub fn cell_at(&self, cell: u32) -> [u32; 2] {
        let columns = self.columns.max(1);
        let [width, height] = self.cell.map(|side| side + 2 * self.gutter);
        [
            self.gutter + cell % columns * width,
            self.gutter + cell / columns * height,
        ]
    }

    /// The pixel at the top left of model `model`'s cell facing row `direction`, inside its
    /// gutter, in a sheet without clips.
    pub fn at(&self, model: usize, direction: u32) -> [u32; 2] {
        let columns = self.columns.max(1) as usize;
        let row = (model / columns) as u32 * self.directions + direction;
        let column = (model % columns) as u32;
        let [width, height] = self.cell.map(|side| side + 2 * self.gutter);
        [self.gutter + column * width, self.gutter + row * height]
    }

    /// The description as its file's text.
    pub fn text(&self) -> String {
        let config = ron::ser::PrettyConfig::new().struct_names(false);
        let mut text = ron::ser::to_string_pretty(self, config).expect("a sheet serializes");
        text.push('\n');
        text
    }

    /// Reads a sheet's text, and checks it like [`check`](Self::check).
    ///
    /// # Errors
    ///
    /// - `sheet.bad`: the text isn't a sheet's, such as one with an unknown field, or `check`
    ///   fails. The message starts with the line and column where ron stopped for syntax errors.
    pub fn parse(text: &str) -> Result<Self, Failure> {
        let sheet: Self = ron::from_str(text).map_err(|error| {
            let at = error.span.end;
            let message = format!("{}:{}: {}", at.line, at.col, error.code);
            Failure::new(codes::SHEET_BAD, message)
        })?;
        sheet.check()?;
        Ok(sheet)
    }

    /// Checks the sheet's dimensions, grid layout, float fields and map names.
    ///
    /// # Errors
    ///
    /// - `sheet.bad`: zero `size`, `cell`, `columns` or `directions`; gutter or grid arithmetic
    ///   overflow; `size` too small to hold the grid; non-finite or out-of-range float fields; or
    ///   empty, duplicate or unsafe `maps` entries.
    pub fn check(&self) -> Result<(), Failure> {
        let bad = |message: String| Err(Failure::new(codes::SHEET_BAD, message));
        if self.size[0] == 0 || self.size[1] == 0 {
            return bad(format!(
                "`size` must have non-zero width and height, not {}×{}",
                self.size[0], self.size[1]
            ));
        }
        if self.cell[0] == 0 || self.cell[1] == 0 {
            return bad(format!(
                "`cell` must have non-zero width and height, not {}×{}",
                self.cell[0], self.cell[1]
            ));
        }
        if self.columns == 0 {
            return bad("`columns` must be at least 1".to_owned());
        }
        if self.directions == 0 {
            return bad("`directions` must be at least 1".to_owned());
        }
        if !self.front.is_finite() {
            return bad("`front` must be finite".to_owned());
        }
        let Some(double_gutter) = self.gutter.checked_mul(2) else {
            return bad("`gutter` overflows".to_owned());
        };
        let Some(cell_w) = self.cell[0].checked_add(double_gutter) else {
            return bad("`cell` width with gutters overflows".to_owned());
        };
        let Some(cell_h) = self.cell[1].checked_add(double_gutter) else {
            return bad("`cell` height with gutters overflows".to_owned());
        };
        let Some(grid_w) = cell_w.checked_mul(self.columns) else {
            return bad("`columns` width overflows".to_owned());
        };
        if grid_w > self.size[0] {
            return bad(format!(
                "`size` width {} is smaller than {} columns of {} pixels",
                self.size[0], self.columns, cell_w
            ));
        }
        let rows = if self.clips.is_empty() {
            let model_rows = self.models.len().max(1).div_ceil(self.columns as usize);
            (u32::try_from(model_rows).ok()).and_then(|rows| rows.checked_mul(self.directions))
        } else {
            let mut cells = 0;
            for clip in &self.clips {
                if clip.frames == 0 {
                    return bad(format!("clip `{}` has no frames", clip.name));
                }
                if !clip.rate.is_finite() || clip.rate < 0.0 {
                    return bad(format!(
                        "clip `{}`'s rate must be finite and not below 0",
                        clip.name
                    ));
                }
                if !clip.speed.is_finite() || clip.speed < 0.0 {
                    return bad(format!(
                        "clip `{}`'s speed must be finite and not below 0",
                        clip.name
                    ));
                }
                if !self.models.contains(&clip.model) {
                    return bad(format!(
                        "clip `{}` is of `{}`, which isn't one of `models`",
                        clip.name, clip.model
                    ));
                }
                let end = (clip.frames.checked_mul(self.directions))
                    .and_then(|frames| frames.checked_add(clip.first));
                let Some(end) = end else {
                    return bad(format!("clip `{}`'s cells overflow", clip.name));
                };
                cells = cells.max(end);
            }
            Some(cells.div_ceil(self.columns))
        };
        let Some(rows) = rows else {
            return bad("grid rows overflow".to_owned());
        };
        let Some(grid_h) = cell_h.checked_mul(rows) else {
            return bad("grid height overflows".to_owned());
        };
        if grid_h > self.size[1] {
            return bad(format!(
                "`size` height {} is smaller than {} rows of {} pixels",
                self.size[1], rows, cell_h
            ));
        }
        if self
            .tile
            .is_some_and(|side| !side.is_finite() || side <= 0.0)
        {
            return bad("`tile` must be finite and positive".to_owned());
        }
        if !self.pixels_per_metre.is_finite() || self.pixels_per_metre <= 0.0 {
            return bad("`pixels_per_metre` must be finite and positive".to_owned());
        }
        if !self.y_scale.is_finite() || self.y_scale <= 0.0 {
            return bad("`y_scale` must be finite and positive".to_owned());
        }
        if !self.span.is_finite() || self.span <= 0.0 {
            return bad("`span` must be finite and positive".to_owned());
        }
        if !self.pivot.into_iter().all(f32::is_finite) {
            return bad("`pivot` must be finite".to_owned());
        }
        if !self.camera.into_iter().all(f32::is_finite) {
            return bad("`camera` must be finite".to_owned());
        }
        if self
            .repeats
            .is_some_and(|width| !width.is_finite() || width <= 0.0)
        {
            return bad("`repeats` must be finite and positive".to_owned());
        }
        if !self.glow.is_finite() || self.glow < 0.0 {
            return bad("`glow` must be finite and non-negative".to_owned());
        }
        if (self.relief).is_some_and(|[low, high]| !(low <= high && (high - low).is_finite())) {
            return bad("`relief` must be finite, its lowest first".to_owned());
        }
        if self.maps.is_empty() {
            return bad("`maps` must name at least one map".to_owned());
        }
        for (index, map) in self.maps.iter().enumerate() {
            if map.starts_with('.') || !is_folder_name(map) {
                return bad(format!(
                    "`maps` holds `{map}`, which isn't a valid map name"
                ));
            }
            if self.maps[..index].contains(map) {
                return bad(format!("`maps` holds `{map}` twice"));
            }
        }
        Ok(())
    }

    /// Reads a sheet's description and checks it like [`check`](Self::check).
    ///
    /// # Errors
    ///
    /// - `sheet.read`: the file can't be read, isn't a regular file, isn't UTF-8, or is over
    ///   [`MOST_BYTES`](Self::MOST_BYTES).
    /// - `sheet.bad`: its text isn't a sheet's, or fails [`check`](Self::check). The message
    ///   starts with the path.
    pub fn read(path: &Path) -> Result<Self, Failure> {
        let unread = |detail: &dyn std::fmt::Display| {
            let message = format!("can't read the sheet {}: {detail}", path.display());
            Failure::new(codes::SHEET_READ, message)
        };
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
        let file = options.open(path).map_err(|error| unread(&error))?;
        let meta = file.metadata().map_err(|error| unread(&error))?;
        if !meta.is_file() {
            return Err(unread(&"not a regular file"));
        }
        if meta.len() > Self::MOST_BYTES {
            return Err(unread(&format!("file exceeds {} bytes", Self::MOST_BYTES)));
        }
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        file.take(Self::MOST_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| unread(&error))?;
        if bytes.len() as u64 > Self::MOST_BYTES {
            return Err(unread(&format!("file exceeds {} bytes", Self::MOST_BYTES)));
        }
        let text = String::from_utf8(bytes).map_err(|error| unread(&error))?;
        Self::parse(&text).map_err(|failure| {
            let message = format!("{}: {}", path.display(), failure.message);
            Failure::new(failure.code, message)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sheet() -> Sheet {
        Sheet {
            look: Some("oblique".into()),
            models: vec!["a".into(), "b".into(), "c".into()],
            maps: vec!["color".into(), "normal".into(), "surface".into()],
            size: [136, 272],
            cell: [64, 128],
            gutter: 2,
            columns: 2,
            directions: 1,
            front: Sheet::AS_MADE,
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
        }
    }

    #[test]
    fn a_sheets_text_reads_back() {
        let sheet = sheet();
        let read = Sheet::parse(&sheet.text()).expect("reads");
        assert_eq!(read, sheet);
    }

    #[test]
    fn cells_wrap_into_rows_of_models_inside_their_gutters() {
        let sheet = sheet();
        assert_eq!(sheet.at(0, 0), [2, 2]);
        assert_eq!(sheet.at(1, 0), [70, 2]);
        assert_eq!(sheet.at(2, 0), [2, 134]);
    }

    /// A sheet of clips lays its cells row by row, finds a clip by its model or by name alone, and
    /// refuses clips its size can't hold.
    #[test]
    fn clips_lie_row_by_row() {
        let clip = |model: &str, name: &str, first, frames| SheetClip {
            speed: 0.0,
            model: model.into(),
            name: name.into(),
            first,
            frames,
            rate: 12.0,
            loops: true,
        };
        let sheet = Sheet {
            clips: vec![clip("a", "idle", 0, 1), clip("b", "run", 1, 3)],
            ..sheet()
        };
        assert_eq!(Sheet::parse(&sheet.text()).expect("reads"), sheet);
        assert_eq!(sheet.cell_at(1), [70, 2]);
        assert_eq!(sheet.cell_at(2), [2, 134]);
        assert_eq!(sheet.clip(None, "run").expect("found").first, 1);
        assert_eq!(sheet.clip(Some("a"), "run"), None);
        for bad in [
            clip("b", "run", 1, 4),
            clip("b", "run", 1, 0),
            clip("z", "run", 1, 3),
            clip("b", "run", u32::MAX, 3),
        ] {
            let sheet = Sheet {
                clips: vec![bad],
                ..sheet.clone()
            };
            let error = sheet.check().expect_err("a bad clip");
            assert_eq!(error.code, codes::SHEET_BAD.as_str());
        }
    }

    #[test]
    fn sheet_read_and_check_refuse_invalid_fields() {
        let dir = std::env::temp_dir().join(format!("gg-api-sheet-invalid-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp dir");

        let valid_path = dir.join("valid.sheet");
        fs::write(&valid_path, sheet().text()).expect("valid sheet");
        assert_eq!(Sheet::read(&valid_path).expect("valid reads"), sheet());

        type Change = fn(&mut Sheet);
        let cases: [(Change, &str); 35] = [
            (|s| s.size = [0, 272], "size"),
            (|s| s.size = [136, 0], "size"),
            (|s| s.cell = [0, 128], "cell"),
            (|s| s.cell = [64, 0], "cell"),
            (|s| s.columns = 0, "columns"),
            (|s| s.directions = 0, "directions"),
            (|s| s.gutter = u32::MAX, "gutter"),
            (|s| s.gutter = u32::MAX / 2 + 1, "gutter"),
            (
                |s| {
                    s.cell = [u32::MAX, 128];
                    s.gutter = 1;
                },
                "cell",
            ),
            (|s| s.size = [135, 272], "size"),
            (|s| s.size = [136, 263], "size"),
            (|s| s.directions = 2, "size"),
            (|s| s.front = f32::NAN, "front"),
            (|s| s.tile = Some(0.0), "tile"),
            (|s| s.tile = Some(-1.0), "tile"),
            (|s| s.tile = Some(f32::NAN), "tile"),
            (|s| s.tile = Some(f32::INFINITY), "tile"),
            (|s| s.pixels_per_metre = 0.0, "pixels_per_metre"),
            (|s| s.pixels_per_metre = f32::NAN, "pixels_per_metre"),
            (|s| s.y_scale = -1.0, "y_scale"),
            (|s| s.y_scale = f32::INFINITY, "y_scale"),
            (|s| s.span = 0.0, "span"),
            (|s| s.span = f32::NAN, "span"),
            (|s| s.pivot = [f32::NAN, 0.0], "pivot"),
            (|s| s.pivot = [0.0, f32::NEG_INFINITY], "pivot"),
            (|s| s.camera = [f32::NAN, 0.0, 0.0, 1.0], "camera"),
            (|s| s.glow = -0.5, "glow"),
            (|s| s.glow = f32::INFINITY, "glow"),
            (|s| s.relief = Some([1.0, 0.0]), "relief"),
            (|s| s.relief = Some([0.0, f32::NAN]), "relief"),
            (|s| s.maps.clear(), "maps"),
            (|s| s.maps = vec!["".into()], "maps"),
            (|s| s.maps = vec!["../evil".into()], "maps"),
            (|s| s.maps = vec!["CON".into()], "maps"),
            (|s| s.maps = vec!["color".into(), "color".into()], "maps"),
        ];
        for (index, (change, field)) in cases.into_iter().enumerate() {
            let mut bad = sheet();
            change(&mut bad);
            let check_err = bad.check().expect_err(field);
            assert_eq!(check_err.code, codes::SHEET_BAD, "case {index} ({field})");
            assert!(
                check_err.message.contains(field),
                "case {index}: {check_err:?}"
            );

            let path = dir.join(format!("bad-{index}.sheet"));
            fs::write(&path, bad.text()).expect("write bad sheet");
            let read_err = Sheet::read(&path).expect_err(field);
            assert_eq!(read_err.code, codes::SHEET_BAD, "case {index} ({field})");
            assert!(
                read_err.message.contains(field),
                "case {index}: {read_err:?}"
            );
        }
        for bad_map in ["/abs", "a/b", r"a\b", ".hidden", "normal.", "lpt0"] {
            let mut bad = sheet();
            bad.maps = vec![bad_map.into()];
            let err = bad.check().expect_err(bad_map);
            assert_eq!(err.code, codes::SHEET_BAD, "{bad_map:?}");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_and_non_regular_sheet_files_are_refused() {
        let dir = std::env::temp_dir().join(format!("gg-api-sheet-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp dir");
        let big = dir.join("big.sheet");
        fs::write(&big, vec![b' '; Sheet::MOST_BYTES as usize + 1]).expect("big file");

        let refused = Sheet::read(&big).expect_err("oversized sheet refused");
        assert_eq!(refused.code, codes::SHEET_READ);

        let dir_err = Sheet::read(&dir).expect_err("directory refused");
        assert_eq!(dir_err.code, codes::SHEET_READ);

        let _ = fs::remove_dir_all(&dir);
    }
}
