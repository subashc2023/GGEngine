//! `gg art compare`, `style` and `lineup`'s pieces: what they're given, drawn or baked first.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::thread;

use gg_api::{Failure, Look};
use gg_art::draw::Drawing;
use gg_art::pieces::{self, Kind, Piece};
use gg_art::recipe;

use super::{Baking, Cooker, ROUND, assets, baked};
use crate::bad;

/// How many models are baked at once.
const AT_ONCE: usize = 4;
/// Degrees the camera looks down at models without a look named, so that their tops show too.
const PITCH: &str = "30";

/// Makes pieces of files: draws `.px` files and bakes models, all in one look.
///
/// A model is seen from eight sides, all of it in the cell. In a look named that draws one direction,
/// as a side view's does, it's a sprite instead, one picture at the look's scale.
pub struct Maker<'a> {
    /// The look models are baked in, if not `side` seen from a little above.
    pub look: Option<&'a str>,
    /// The side in metres of the tile a sprite is framed round, if not its origin.
    pub tile: Option<f32>,
    /// The project's manifest, whose asset root has the look and whose engine has the cooker.
    pub manifest: Option<&'a Path>,
}

/// A file's pieces. A model's file, its name and its pieces: none if it isn't baked.
enum Source {
    Read(Vec<Piece>),
    Model(PathBuf, String, Vec<Piece>),
}

impl Source {
    /// Every name its pieces answer to, as names are matched.
    fn names(&self) -> Vec<String> {
        match self {
            Self::Read(pieces) => {
                let names = pieces.iter().flat_map(|piece| &piece.names);
                names.map(|name| pieces::plain(name)).collect()
            }
            Self::Model(_, name, _) => vec![pieces::plain(name)],
        }
    }

    fn pieces(self) -> Vec<Piece> {
        match self {
            Self::Model(_, name, pieces) if pieces.is_empty() => vec![Piece {
                names: vec![name],
                sides: Vec::new(),
            }],
            Self::Read(pieces) | Self::Model(.., pieces) => pieces,
        }
    }
}

impl Maker<'_> {
    /// The pieces of each of `paths`, folders' included.
    ///
    /// # Errors
    ///
    /// - `gg.args`: a tile without a look that draws one direction.
    /// - As [`pieces::files`], [`pieces::read`], drawing and baking fail.
    pub fn make(&self, paths: &[PathBuf]) -> Result<Vec<Piece>, Failure> {
        let mut sources = self.sources(paths)?;
        self.fill(&mut sources, |_| true)?;
        Ok(sources.into_iter().flat_map(Source::pieces).collect())
    }

    /// The pieces of `ours` and `theirs`, to pair. A model that no other has the name of has no
    /// pictures, because baking takes a while.
    ///
    /// # Errors
    ///
    /// - As [`Self::make`].
    pub fn both(&self, ours: &[PathBuf], theirs: &[PathBuf]) -> Result<[Vec<Piece>; 2], Failure> {
        let mut sets = [self.sources(ours)?, self.sources(theirs)?];
        let names = sets.each_ref().map(|set| {
            let names = set.iter().flat_map(Source::names);
            names.collect::<BTreeSet<String>>()
        });
        // A sprite's set that joins has names of its own, known once it's baked.
        let all = self.sprites()?;
        for (set, others) in sets.iter_mut().zip(names.iter().rev()) {
            self.fill(set, |name| all || others.contains(&pieces::plain(name)))?;
        }
        Ok(sets.map(|set| set.into_iter().flat_map(Source::pieces).collect()))
    }

    /// Each file of `paths`, all but models read.
    fn sources(&self, paths: &[PathBuf]) -> Result<Vec<Source>, Failure> {
        let assets = assets(self.manifest)?.unwrap_or_else(|| PathBuf::from("."));
        let mut sources = Vec::new();
        for path in paths {
            let (path, name) = renamed(path);
            for path in pieces::files(&[path])? {
                let mut read = match pieces::kind(&path) {
                    Kind::Model => {
                        let name = name.clone().unwrap_or_else(|| named(&path));
                        sources.push(Source::Model(path, name, Vec::new()));
                        continue;
                    }
                    Kind::Picture => pieces::read(&path)?,
                    Kind::Drawing => {
                        let name = named(&path);
                        let drawing = Drawing::read(&path)?;
                        // A kit has no frames: the files that use it draw it.
                        if drawing.size == [0, 0] {
                            continue;
                        }
                        let drawn = drawing.draw(&name, &assets, &|file| assets.join(file))?;
                        pieces::drawn(&name, &drawn)
                    }
                };
                if let (Some(name), [piece]) = (&name, &mut read[..]) {
                    piece.names = vec![name.clone()];
                }
                sources.push(Source::Read(read));
            }
        }
        Ok(sources)
    }

    /// Bakes the models of `sources` whose names are `wanted`.
    fn fill(&self, sources: &mut [Source], wanted: impl Fn(&str) -> bool) -> Result<(), Failure> {
        let models = sources.iter_mut().filter_map(|source| match source {
            Source::Model(path, name, pieces) if wanted(name) => {
                Some(((path.clone(), name.clone()), pieces))
            }
            _ => None,
        });
        let (paths, places): (Vec<(PathBuf, String)>, Vec<_>) = models.unzip();
        for (place, baked) in places.into_iter().zip(self.bake(&paths)?) {
            *place = baked;
        }
        Ok(())
    }

    /// Whether models are sprites, because the look draws one direction.
    fn sprites(&self) -> Result<bool, Failure> {
        let Some(look) = self.look else {
            return Ok(false);
        };
        let assets = assets(self.manifest)?.unwrap_or_else(|| PathBuf::from("."));
        Ok(Look::find(&assets, look)?.directions == 1)
    }

    /// The pieces of each of `models`, in their order: several of a set that joins.
    fn bake(&self, models: &[(PathBuf, String)]) -> Result<Vec<Vec<Piece>>, Failure> {
        if models.is_empty() {
            return Ok(Vec::new());
        }
        let assets = assets(self.manifest)?.unwrap_or_else(|| PathBuf::from("."));
        let cooker = Cooker::of(self.manifest.and_then(Path::parent))?;
        let sprites = self.sprites()?;
        if self.tile.is_some() && !sprites {
            let message = "`tile` frames sprites: name a `look` that draws one direction";
            return Err(bad(message.to_owned()));
        }
        let folder = scratch()?;
        let one = |at: usize, (path, name): &(PathBuf, String)| {
            let sheet = folder.join(at.to_string());
            let round = Baking {
                models: vec![path.clone()],
                sheet: sheet.clone(),
                look: self.look.unwrap_or("side").to_owned(),
                tile: self.tile,
                strip: None,
                directions: Some(if sprites { 1 } else { 8 }),
                front: Some(-90.0),
                rate: None,
                clips: Vec::new(),
                still: true,
                gutter: 0,
                columns: 0,
                shadow: false,
                fine: 1,
                manifest: None,
            };
            let mut extra = match sprites {
                true => Vec::new(),
                false => vec!["--fit".to_owned(), ROUND.to_string()],
            };
            if self.look.is_none() {
                extra.extend(["--pitch", PITCH].map(str::to_owned));
            }
            if path.extension().is_some_and(|its| its == recipe::MODEL) {
                extra.extend(["--sets", "tiles"].map(str::to_owned));
            }
            baked(&round, &cooker, &assets, &sheet, &extra)?;
            pieces::modeled(name, &sheet)
        };
        let made = thread::scope(|scope| {
            let mut made = Vec::with_capacity(models.len());
            for (chunk, paths) in models.chunks(AT_ONCE).enumerate() {
                let started: Vec<_> = (paths.iter().enumerate())
                    .map(|(at, path)| {
                        let one = &one;
                        scope.spawn(move || one(chunk * AT_ONCE + at, path))
                    })
                    .collect();
                for baking in started {
                    made.push(baking.join().expect("a bake doesn't panic")?);
                }
            }
            Ok(made)
        });
        #[expect(
            clippy::let_underscore_must_use,
            reason = "what's left in the system's temporary folder harms nothing"
        )]
        let _ = std::fs::remove_dir_all(&folder);
        made
    }
}

/// `path`, and the name `PATH=NAME` gives its piece.
fn renamed(path: &Path) -> (PathBuf, Option<String>) {
    let text = path.to_str().filter(|_| !path.exists());
    match text.and_then(|text| text.rsplit_once('=')) {
        Some((path, name)) => (PathBuf::from(path), Some(name.to_owned())),
        None => (path.to_path_buf(), None),
    }
}

fn named(path: &Path) -> String {
    let stem = path.file_stem().unwrap_or_default();
    stem.to_string_lossy().into_owned()
}

/// A new folder for one call to bake into, as `gg mcp` runs several at once.
fn scratch() -> Result<PathBuf, Failure> {
    let temporary = std::env::temp_dir();
    let made = gg_api::nonce().and_then(|nonce| {
        let folder = temporary.join(format!("gg-art-pieces-{}", &nonce[..16]));
        std::fs::create_dir_all(&folder).map(|()| folder)
    });
    made.map_err(|error| {
        let message = format!("can't make a folder in {}: {error}", temporary.display());
        Failure::new(gg_art::codes::VIEW_BAD, message)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `gg mcp` runs each call on a thread of one process, and each removes its folder.
    #[test]
    fn two_comparisons_at_once_bake_into_folders_of_their_own() {
        let folders = [scratch(), scratch()].map(|folder| folder.expect("a folder"));
        for folder in &folders {
            let _ = std::fs::remove_dir_all(folder);
        }
        assert_ne!(folders[0], folders[1]);
    }

    /// A folder's drawings give a piece a frame, a kit among them gives none, and `FILE=NAME` names
    /// a file's only piece.
    #[test]
    fn drawings_give_their_frames() {
        let dir = std::env::temp_dir().join(format!("gg-art-made-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a folder");
        let write = |name: &str, text: &str| std::fs::write(dir.join(name), text).expect("written");
        write(
            "kit.px",
            r##"(palette: {'r': "#c03028"}, parts: {"dot": "r"})"##,
        );
        let using = |frames: &str| {
            format!(
                r#"(pixels_per_metre: 8, size: (2, 2), uses: ["kit.px"], frames: {{{frames}}})"#
            )
        };
        write("coin.px", &using(r#""still": [(part: "dot", at: (0, 0))]"#));
        write(
            "orb.px",
            &using(r#""on": [(part: "dot", at: (0, 0))], "off": [(part: "dot", at: (1, 1))]"#),
        );
        let maker = Maker {
            look: None,
            tile: None,
            manifest: None,
        };
        let names = |path: PathBuf| {
            let made = maker.make(&[path]).expect("pieces");
            let names = made.iter().map(|piece| piece.name().to_owned());
            names.collect::<Vec<String>>()
        };
        assert_eq!(names(dir.clone()), ["coin", "on", "off"]);
        assert_eq!(names(dir.join("coin.px=penny")), ["penny"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
