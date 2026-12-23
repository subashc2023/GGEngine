//! Pieces of art: one picture each, or a model seen from eight sides, by name.
//!
//! [`files`] finds the art in a folder, [`read`] and [`drawn`] make pieces of it, and [`paired`] puts
//! two sets of pieces side by side by their names.

use std::path::{Path, PathBuf};

use serde::Serialize;

use gg_api::{Failure, Sheet};

use crate::canvas::Rect;
use crate::codes;
use crate::draw::{self, Drawn};
use crate::pixel::Picture;
use crate::recipe;
use crate::view::Art;

/// A piece of art.
#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    /// Its name, then the others it answers to, such as `idle_2` and `hero_idle_2`.
    pub names: Vec<String>,
    /// Its picture, or a model's from each of eight sides, its front first, turning to its left.
    pub sides: Vec<Picture>,
}

impl Piece {
    pub fn name(&self) -> &str {
        self.names.first().map_or("", String::as_str)
    }

    /// Whether it's a model, which has a picture a side.
    pub fn is_model(&self) -> bool {
        self.sides.len() > 1
    }
}

/// What a file of art is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A PNG, or a sheet by its path without an extension or any of its files.
    Picture,
    /// Pixel art as text, a `.px` file.
    Drawing,
    /// A model: `.model`, `.glb` or `.gltf`.
    Model,
}

/// What `path` is, by its extension.
pub fn kind(path: &Path) -> Kind {
    let extension = path.extension().and_then(|extension| extension.to_str());
    match extension {
        Some(draw::EXTENSION) => Kind::Drawing,
        Some(recipe::MODEL | "glb" | "gltf") => Kind::Model,
        _ => Kind::Picture,
    }
}

/// `paths`, each folder among them as the art in it, by name. Of a drawing or a model and the
/// picture it bakes to beside it, the text counts. A sheet's other maps don't.
///
/// # Errors
///
/// - `view.bad`: a folder can't be read, or holds no art.
pub fn files(paths: &[PathBuf]) -> Result<Vec<PathBuf>, Failure> {
    let mut found = Vec::new();
    for path in paths {
        if !path.is_dir() {
            found.push(path.clone());
            continue;
        }
        let entries = std::fs::read_dir(path).map_err(|error| {
            let message = format!("can't read {}: {error}", path.display());
            Failure::new(codes::VIEW_BAD, message)
        })?;
        let art = |path: &Path| {
            let extension = path.extension().and_then(|extension| extension.to_str());
            extension == Some("png") || kind(path) != Kind::Picture
        };
        let mut held: Vec<PathBuf> = (entries.flatten().map(|entry| entry.path()))
            .filter(|path| path.is_file() && art(path) && !is_map(path))
            .collect();
        let rank = |path: &Path| match (kind(path), path.extension()) {
            (Kind::Drawing, _) => 0,
            (Kind::Model, Some(extension)) if extension == recipe::MODEL => 1,
            (Kind::Model, _) => 2,
            (Kind::Picture, _) => 3,
        };
        held.sort_by_key(|path| (path.with_extension(""), rank(path)));
        held.dedup_by_key(|path| path.with_extension(""));
        if held.is_empty() {
            let message = format!("{} holds no PNGs, .px files or models", path.display());
            return Err(Failure::new(codes::VIEW_BAD, message));
        }
        found.extend(held);
    }
    Ok(found)
}

/// Whether `path` is a sheet's normals, shadow or the like: `NAME.normal.png` beside `NAME.sheet`.
fn is_map(path: &Path) -> bool {
    let stem = path.with_extension("");
    stem.extension().is_some() && stem.with_extension(Sheet::EXTENSION).is_file()
}

/// The pieces of the PNG or sheet at `path`: a PNG is one, and a sheet has one a model or frame.
///
/// # Errors
///
/// - `pixel.read`, `sheet.bad` or `sheet.read`: it doesn't read.
/// - `view.bad`: its picture isn't its sheet's size.
pub fn read(path: &Path) -> Result<Vec<Piece>, Failure> {
    let art = Art::read(path)?;
    let cells = art.rows.iter().flat_map(|(row, cells, _)| {
        let count = cells.len();
        cells.iter().enumerate().map(move |(at, &cell)| {
            let name = match count {
                1 => row.clone(),
                _ => format!("{row}_{at}"),
            };
            (name, cell)
        })
    });
    let cells: Vec<(String, Rect)> = cells.collect();
    let alone = cells.len() == 1;
    let pieces = cells.into_iter().map(|(name, cell)| Piece {
        names: names(&art.name, &name, alone),
        sides: vec![cut(&art.picture, cell)],
    });
    Ok(pieces.collect())
}

/// The pieces of a drawing called `name`: a frame each.
pub fn drawn(name: &str, drawn: &Drawn) -> Vec<Piece> {
    let alone = drawn.frames.len() == 1;
    let pieces = drawn.frames.iter().map(|(frame, picture)| Piece {
        names: names(name, frame, alone),
        sides: vec![picture.clone()],
    });
    pieces.collect()
}

/// The model called `name`, from the sheet at `sheet` that shows it from eight sides, or as a sprite.
/// A set that joins is a piece each.
///
/// # Errors
///
/// - As [`read`].
pub fn modeled(name: &str, sheet: &Path) -> Result<Vec<Piece>, Failure> {
    let art = Art::read(sheet)?;
    let alone = art.rows.len() == 1;
    if alone && art.sides.len() > 1 {
        let sides = art.sides.iter().map(|&cell| cut(&art.picture, cell));
        return Ok(vec![Piece {
            names: vec![name.to_owned()],
            sides: sides.collect(),
        }]);
    }
    let pieces = art.rows.iter().map(|(row, cells, _)| Piece {
        names: names(name, row, alone),
        sides: vec![cut(&art.picture, cells[0])],
    });
    Ok(pieces.collect())
}

/// What the part `name` of the file `file` answers to. A file's only piece goes by the file's name.
fn names(file: &str, name: &str, alone: bool) -> Vec<String> {
    let mut names = match (name, alone) {
        ("", _) => vec![file.to_owned()],
        (name, true) => vec![file.to_owned(), name.to_owned()],
        (name, false) => vec![name.to_owned(), format!("{file}_{name}")],
    };
    names.dedup();
    names
}

/// `cell` of `picture`, a picture of its own.
fn cut(picture: &Picture, [left, top, wide, tall]: Rect) -> Picture {
    let rows = (top..top + tall).flat_map(|y| {
        let from = ((y * picture.size[0] + left) * 4) as usize;
        &picture.pixels[from..from + wide as usize * 4]
    });
    Picture {
        size: [wide, tall],
        pixels: rows.copied().collect(),
    }
}

/// The pieces no other goes by the name of.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Alone {
    pub ours: Vec<String>,
    pub theirs: Vec<String>,
}

/// `name` as names are matched.
pub fn plain(name: &str) -> String {
    let letters = name.chars().map(|letter| match letter {
        '-' | ' ' | '/' | '.' => '_',
        letter => letter.to_ascii_lowercase(),
    });
    letters.collect()
}

/// Two pieces of one name, theirs first.
pub type Pair<'a> = (&'a Piece, &'a Piece);

/// `ours` beside `theirs` by name, theirs first, in their order, and what has no partner. Names
/// match whatever their case, and with `-`, `_`, `/` or a space between words.
///
/// # Errors
///
/// - `compare.none`: no piece of one is in the other.
/// - `compare.kind`: a model's partner is a picture.
pub fn paired<'a>(
    ours: &'a [Piece],
    theirs: &'a [Piece],
) -> Result<(Vec<Pair<'a>>, Alone), Failure> {
    let known = |pieces: &[Piece]| -> Vec<Vec<String>> {
        let names = pieces.iter().map(|piece| {
            let mut names: Vec<String> = piece.names.iter().map(|name| plain(name)).collect();
            // A file's name and a frame's together say more than either.
            names.sort_by_key(|name| std::cmp::Reverse(name.len()));
            names
        });
        names.collect()
    };
    let (our_names, their_names) = (known(ours), known(theirs));
    let mut taken = vec![false; ours.len()];
    let mut partners = vec![None; theirs.len()];
    // Whole names first, so that `idle` of one file doesn't take `idle` of another.
    let longest = our_names.iter().chain(&their_names).map(Vec::len).max();
    for depth in 0..2 * longest.unwrap_or(0) {
        for (their, names) in their_names.iter().enumerate() {
            if partners[their].is_some() {
                continue;
            }
            let found = our_names.iter().enumerate().position(|(our, own)| {
                let mut matches = names.iter().enumerate().flat_map(|(a, name)| {
                    let own = own.iter().enumerate();
                    own.map(move |(b, own)| (a + b, own == name))
                });
                !taken[our] && matches.any(|(at, same)| same && at <= depth)
            });
            if let Some(our) = found {
                taken[our] = true;
                partners[their] = Some(our);
            }
        }
    }
    let (mut pairs, mut alone) = (Vec::new(), Alone::default());
    for (their, partner) in theirs.iter().zip(partners) {
        let Some(our) = partner.map(|at| &ours[at]) else {
            alone.theirs.push(their.name().to_owned());
            continue;
        };
        if our.is_model() != their.is_model() {
            let message = format!(
                "{} is a picture in one, and a model seen from eight sides in the other: name a look \
                 that draws one direction, to have a sprite of it",
                their.name()
            );
            return Err(Failure::new(codes::COMPARE_KIND, message));
        }
        pairs.push((their, our));
    }
    let left = ours.iter().zip(taken).filter(|(_, taken)| !taken);
    alone.ours = left.map(|(piece, _)| piece.name().to_owned()).collect();
    if pairs.is_empty() {
        let some = |names: &[String]| names[..names.len().min(8)].join(", ");
        let message = format!(
            "no piece has a partner of its name: ours are {}; theirs {}",
            some(&alone.ours),
            some(&alone.theirs)
        );
        return Err(Failure::new(codes::COMPARE_NONE, message));
    }
    Ok((pairs, alone))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(names: &[&str]) -> Piece {
        Piece {
            names: names.iter().map(|&name| name.to_owned()).collect(),
            sides: vec![Picture {
                size: [1, 1],
                pixels: vec![0; 4],
            }],
        }
    }

    /// A frame finds its partner by its file's name and its own, or by its own, and what has none
    /// is told.
    #[test]
    fn pieces_pair_by_name() {
        let ours = [
            piece(&["idle", "ghost_idle"]),
            piece(&["idle", "hero_idle"]),
            piece(&["coin", "still"]),
            piece(&["tree"]),
        ];
        let theirs = [
            piece(&["hero-idle"]),
            piece(&["Coin"]),
            piece(&["idle"]),
            piece(&["rock"]),
        ];
        let (pairs, alone) = paired(&ours, &theirs).expect("pairs");
        let found: Vec<(&str, &str)> = (pairs.iter())
            .map(|(their, our)| (their.name(), our.names[our.names.len() - 1].as_str()))
            .collect();
        let want = [
            ("hero-idle", "hero_idle"),
            ("Coin", "still"),
            ("idle", "ghost_idle"),
        ];
        assert_eq!(found, want);
        assert_eq!(
            (alone.ours, alone.theirs),
            (vec!["tree".to_owned()], vec!["rock".to_owned()])
        );
        let none = paired(&ours[3..], &theirs[3..]).expect_err("no pairs");
        assert_eq!(none.code, codes::COMPARE_NONE.as_str());
    }
}
