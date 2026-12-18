//! Sheets' descriptions: what a bake drew into a set of sprite sheets, and how to show them
//! (ARCHITECTURE.md's Art).
//!
//! A bake writing `rocks.png` writes `rocks.sheet` beside it: this, as RON. The sheets' maps are
//! `rocks.png` for colors and `rocks.<map>.png` for the rest, each [`Sheet::size`].

use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::{fs, path::Path};

use serde::{Deserialize, Serialize};

use crate::Failure;
use crate::codes;

/// A set of sprite sheets' description, as its `.sheet` file holds it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sheet {
    /// The look the models were drawn in, by name, if one was named.
    pub look: Option<String>,
    /// The models, by their files' names without extensions, in their cells' order.
    pub models: Vec<String>,
    /// The maps drawn: `color`, `normal` and `surface`, then those of `shadow`, `glow` and `tint`
    /// that apply. `color` is `<name>.png`; the rest are `<name>.<map>.png`.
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
    /// from the ground's +X. A tile's pieces turn from the model as made instead, its front to
    /// -Y.
    pub directions: u32,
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
}

impl Sheet {
    /// The extension of a sheet's description.
    pub const EXTENSION: &str = "sheet";

    /// The most bytes a `.sheet` file may hold: 1 MiB.
    pub const MOST_BYTES: u64 = 1 << 20;

    /// The pixel at the top left of model `model`'s cell facing row `direction`, inside its
    /// gutter.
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

    /// Reads a sheet's description.
    ///
    /// # Errors
    ///
    /// - `sheet.read`: the file can't be read, isn't a regular file, isn't UTF-8, or is over
    ///   [`MOST_BYTES`](Self::MOST_BYTES).
    /// - `sheet.bad`: its text isn't a sheet's. The message starts with the path, then the line
    ///   and column where ron stopped.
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
        ron::from_str(&text).map_err(|error| {
            let at = error.span.end;
            let message = format!("{}:{}:{}: {}", path.display(), at.line, at.col, error.code);
            Failure::new(codes::SHEET_BAD, message)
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
            tile: Some(1.0),
            pixels_per_metre: 64.0,
            y_scale: std::f32::consts::SQRT_2,
            span: 1.0,
            pivot: [0.0, -0.25],
            camera: [0.382_683_4, 0.0, 0.0, 0.923_879_5],
            glow: 0.0,
        }
    }

    #[test]
    fn a_sheets_text_reads_back() {
        let sheet = sheet();
        let read: Sheet = ron::from_str(&sheet.text()).expect("reads");
        assert_eq!(read, sheet);
    }

    #[test]
    fn cells_wrap_into_rows_of_models_inside_their_gutters() {
        let sheet = sheet();
        assert_eq!(sheet.at(0, 0), [2, 2]);
        assert_eq!(sheet.at(1, 0), [70, 2]);
        assert_eq!(sheet.at(2, 0), [2, 134]);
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
