//! A model's file as a bake takes it: what frames and tells of its models, and what draws them.
//!
//! The first, a file's [`Facts`], is kept between bakes, so a file whose cells are kept too is run, to
//! learn which modules it reads, and neither meshed nor drawn.

use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use gg_core::math::{Mat4, Vec3};
use gg_core::{Error, Result};
use gg_sha256::sha256;
use serde::{Deserialize, Serialize};

use super::kept::Kept;
use super::{Bake, Extent, Framing, PIECE, Palette, Placed, STEPS, Seeing, fits, named, pose};
use crate::gltf::{self, Imported};
use crate::modeler::{self, Fineness, Modeled, Noticed};
use crate::package::Files;
use crate::{codes, model};

/// A model as a sheet is framed and laid out by it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Model {
    /// As [`Baked::names`](super::Baked::names) has it.
    pub(super) name: String,
    /// Whether its cells are clear.
    pub(super) clear: bool,
    /// Its brightest emission.
    pub(super) glow: f32,
    /// Whether a material of it is a team's to color.
    pub(super) tint: bool,
    /// Its reach over every pose and direction: its own, and its shadow's and what a piece shows past its
    /// metre as well.
    pub(super) own: Extent,
    pub(super) whole: Extent,
    /// Every clip its file has.
    pub(super) known: Vec<String>,
    /// What's drawn of it, or one still pose.
    pub(super) motions: Vec<pose::Motion>,
    /// What each of its motions reaches facing each way, a motion's directions together.
    pub(super) reaches: Vec<Extent>,
}

/// What a file's models are to the bake of a sheet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Facts {
    pub(super) models: Vec<Model>,
    /// What a `.model` file made.
    pub(super) told: Option<Told>,
}

/// A model ready to draw: a mesh a pose, each packed.
pub(super) struct Meshed {
    pub(super) name: String,
    pub(super) path: PathBuf,
    pub(super) imported: Imported,
    pub(super) poses: Vec<Placed>,
}

/// A model's file, read as far as a bake of a sheet needs it.
pub(super) struct Source {
    pub(super) path: PathBuf,
    pub(super) facts: Facts,
    /// What it and all that it reads are, with the bake's settings, if they're kept.
    pub(super) key: Option<String>,
    models: Models,
}

/// How far a file's models are read: as opened where its facts were kept, so that they're meshed from the
/// text that `key` names, though the file is saved again meanwhile.
enum Models {
    Opened(Opened),
    /// `None` for a clear one.
    Meshed(Vec<Option<Meshed>>),
}

/// A file opened, and not meshed yet.
enum Opened {
    Text(Box<modeler::Opened>),
    /// With the files read, and when it began to read them.
    Gltf(Box<Imported>, Vec<PathBuf>, SystemTime),
}

impl Source {
    /// Reads the file at `path` for `bake`, its colors named by `palette`, or takes its facts from `kept`.
    ///
    /// Fails as [`bake_with`](super::bake_with) does for what's wrong in one file.
    pub(super) fn read(
        path: &Path,
        bake: &Bake,
        palette: &Palette,
        kept: Option<&Kept>,
    ) -> Result<Self> {
        let start = Instant::now();
        let opened = Opened::of(path, palette)?;
        let key = kept.and_then(|kept| {
            // Where its cells lie in the sheets is no part of them.
            let bake = Bake {
                gutter: 0,
                columns: 0,
                ..bake.clone()
            };
            let digests = opened.digests()?;
            Some(kept.key(&format!("{path:?}\n{digests:?}\n{palette:?}\n{bake:?}")))
        });
        let known = kept.zip(key.as_ref()).and_then(|(kept, key)| {
            let text = String::from_utf8(kept.get(key)?).ok()?;
            let mut facts: Facts = ron::from_str(&text).ok()?;
            if let Some(told) = &mut facts.told {
                told.ms = start.elapsed().as_secs_f32() * 1000.0;
            }
            Some(facts)
        });
        let (facts, models) = match known {
            Some(facts) => (facts, Models::Opened(opened)),
            None => {
                let (facts, meshed) = opened.mesh(path, bake)?;
                if let Some((kept, key)) = kept.zip(key.as_ref())
                    && let Ok(text) = ron::to_string(&facts)
                {
                    kept.put(key, text.as_bytes());
                }
                (facts, Models::Meshed(meshed))
            }
        };
        Ok(Self {
            path: path.to_path_buf(),
            facts,
            key,
            models,
        })
    }

    /// The file's one glTF model `name`, `imported` already.
    #[cfg(feature = "dev")]
    pub(super) fn of(
        name: &str,
        path: &Path,
        imported: Imported,
        bake: &Bake,
        framing: Framing,
    ) -> Result<Self> {
        let (model, meshed) = measured(
            name.to_owned(),
            name.to_owned(),
            path,
            imported,
            false,
            bake,
            framing,
        )?;
        Ok(Self {
            path: path.to_path_buf(),
            facts: Facts {
                models: vec![model],
                told: None,
            },
            key: None,
            models: Models::Meshed(vec![Some(meshed)]),
        })
    }

    /// Takes its models to draw, `None` for a clear one, meshed now if they weren't.
    pub(super) fn take_meshed(&mut self, bake: &Bake) -> Result<Vec<Option<Meshed>>> {
        match std::mem::replace(&mut self.models, Models::Meshed(Vec::new())) {
            Models::Meshed(meshed) => Ok(meshed),
            Models::Opened(opened) => Ok(opened.mesh(&self.path, bake)?.1),
        }
    }
}

impl Opened {
    fn of(path: &Path, palette: &Palette) -> Result<Self> {
        let name = path.display().to_string();
        if modeler::is_model(path) {
            let given = modeler::Given {
                palette: palette.clone(),
            };
            return Ok(Self::Text(Box::new(modeler::open(&name, path, given)?)));
        }
        let began = SystemTime::now();
        let (imported, files) = gltf::read_listing(&name, path, &Files::default())?;
        Ok(Self::Gltf(Box::new(imported), files, began))
    }

    /// Every file read, with its SHA-256, or `None` if one may not be as it was read.
    fn digests(&self) -> Option<Vec<(PathBuf, String)>> {
        let (files, began) = match self {
            Self::Text(opened) => {
                let texts = opened.texts().iter();
                return Some(
                    texts
                        .map(|(file, text)| (file.clone(), sha256(text.as_bytes())))
                        .collect(),
                );
            }
            Self::Gltf(_, files, began) => (files, began),
        };
        let digest = |file: &PathBuf| {
            let digest = sha256(&std::fs::read(file).ok()?);
            let saved = std::fs::metadata(file).and_then(|data| data.modified());
            (saved.ok()? < *began).then(|| (file.clone(), digest))
        };
        files.iter().map(digest).collect()
    }

    /// Its models, posed and packed for `bake`, and what frames them.
    fn mesh(self, path: &Path, bake: &Bake) -> Result<(Facts, Vec<Option<Meshed>>)> {
        let name = path.display().to_string();
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let framing = Framing::of(bake);
        let opened = match self {
            Self::Text(opened) => opened,
            Self::Gltf(imported, ..) => {
                let stem = stem.into_owned();
                let (model, meshed) = measured(stem, name, path, *imported, false, bake, framing)?;
                let facts = Facts {
                    models: vec![model],
                    told: None,
                };
                return Ok((facts, vec![Some(meshed)]));
            }
        };
        let fine = match bake.pixels_per_metre {
            Some(scale) => Fineness::Step(1.0 / (scale * STEPS)),
            None => Fineness::Across(bake.cell as f32 * STEPS),
        };
        let made = opened.mesh(&name, path, fine)?;
        if let Some((kind, _)) = made.modeled.set.filter(|_| made.joins) {
            fits(kind, &name, bake)?;
        }
        let is_set = made.modeled.set.is_some();
        let (mut models, mut all) = (Vec::new(), Vec::new());
        for (index, piece) in made.pieces.into_iter().enumerate() {
            let own = piece.name.unwrap_or_else(|| format!("{index:02}"));
            let called = |of: &str, between: char| match is_set {
                true => format!("{of}{between}{own}"),
                false => of.to_owned(),
            };
            let (short, long) = (called(&stem, '_'), called(&name, '/'));
            if piece.clear {
                models.push(Model::clear(short));
                all.push(None);
                continue;
            }
            let (model, meshed) =
                measured(short, long, path, piece.imported, made.joins, bake, framing)?;
            models.push(model);
            all.push(Some(meshed));
        }
        let facts = Facts {
            models,
            told: Some(Told::of(made.modeled)),
        };
        Ok((facts, all))
    }
}

impl Model {
    /// A set's piece that shows nothing.
    fn clear(name: String) -> Self {
        Self {
            name,
            clear: true,
            glow: 0.0,
            tint: false,
            own: Extent::default(),
            whole: Extent::default(),
            known: Vec::new(),
            motions: vec![pose::Motion::still()],
            reaches: Vec::new(),
        }
    }
}

/// `imported` posed as `bake` says and packed, as model `long` of the file at `path`, `short` in the
/// sheet's description, and what frames it as `framing` says. One that `joins` goes on past its metre.
fn measured(
    short: String,
    long: String,
    path: &Path,
    mut imported: Imported,
    joins: bool,
    bake: &Bake,
    framing: Framing,
) -> Result<(Model, Meshed)> {
    let named = named(&bake.clips)?;
    let known = (imported.clips.iter())
        .map(|clip| clip.name.clone())
        .collect();
    if !bake.still && !named.is_empty() {
        choose(&mut imported, &named);
    }
    imported.primitives.iter_mut().for_each(model::trim);
    let materials = || (imported.primitives.iter()).map(|primitive| &primitive.material);
    let glow = (materials().flat_map(|material| material.emissive)).fold(0.0_f32, f32::max);
    let tint = materials().any(|material| material.tint);
    let drawn = |clip: &str| {
        let given = named.iter().find(|(name, _)| *name == clip);
        (given.and_then(|&(_, drawn)| drawn)).unwrap_or(pose::Drawn::Rate(bake.rate))
    };
    let (poses, motions) = match framing {
        #[cfg(feature = "dev")]
        Framing::Centered => (vec![Placed::of(&imported)], vec![pose::Motion::still()]),
        _ => pose::pose(&mut imported, drawn, bake.still),
    };
    let Seeing {
        view,
        faces,
        squash,
    } = Seeing::of(bake);
    let (mut own, mut whole) = (Extent::default(), Extent::default());
    let mut reaches = Vec::with_capacity(motions.len() * faces.len());
    let mut left = &poses[..];
    for motion in &motions {
        let taken;
        (taken, left) = left.split_at(motion.frames as usize);
        for &face in &faces {
            let mut all = Extent::default();
            let onto = |matrix: Mat4| view * matrix * face;
            let (seen_by, shaded_by) = (onto(Mat4::IDENTITY), squash.map(onto));
            for placed in taken {
                for &(part, primitive) in &placed.drawn {
                    for &position in &imported.primitives[primitive].positions {
                        let at = placed.places[part].transform_point3(Vec3::from(position));
                        let seen = seen_by.transform_point3(at);
                        // What a piece shows past its own metre is its neighbors' to frame.
                        match joins && at.x.abs().max(at.z.abs()) > PIECE {
                            true => own.reach = own.reach.max(seen.length()),
                            false => own.add(seen),
                        }
                        all.add(seen);
                        if let Some(shaded_by) = shaded_by {
                            let shaded = shaded_by.transform_point3(at);
                            whole.add(shaded);
                            all.add(shaded);
                        }
                    }
                }
            }
            reaches.push(all);
        }
    }
    let empty = poses.iter().all(|placed| placed.drawn.is_empty());
    if empty || own.reach.is_nan() || own.reach <= 0.0 {
        let message = format!("{long} draws nothing");
        return Err(Error::new(codes::BAKE_EMPTY, message));
    }
    whole.merge(own);
    // Each pose is drawn once, so levels of detail would take most of a bake to no end.
    model::pack_whole(&long, &mut imported)?;
    let model = Model {
        name: short,
        clear: false,
        glow,
        tint,
        own,
        whole,
        known,
        motions,
        reaches,
    };
    let meshed = Meshed {
        name: long,
        path: path.to_path_buf(),
        imported,
        poses,
    };
    Ok((model, meshed))
}

/// Keeps the clips `named` of `imported`, in that order.
fn choose(imported: &mut Imported, named: &[(&str, Option<pose::Drawn>)]) {
    let at = |&(name, _): &(&str, _)| imported.clips.iter().position(|clip| clip.name == name);
    let kept: Vec<usize> = named.iter().filter_map(at).collect();
    imported.said = (kept.iter())
        .filter_map(|&at| imported.said.get(at).copied())
        .collect();
    imported.clips = kept.iter().map(|&at| imported.clips[at].clone()).collect();
}

/// [`Modeled`], as text holds it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Told {
    counts: [usize; 3],
    costs: Vec<(PathBuf, u32, usize)>,
    step: f32,
    bounds: [[f32; 3]; 2],
    bones: Vec<String>,
    clips: Vec<(String, f32, f32)>,
    ms: f32,
    set: Option<(String, u32)>,
    printed: Vec<String>,
    read: Vec<(PathBuf, String)>,
    findings: Vec<(String, PathBuf, u32, String)>,
}

impl Told {
    /// Takes every field by name, so that one added to [`Modeled`] can't be left out of what's kept.
    fn of(modeled: Modeled) -> Self {
        let Modeled {
            vertices,
            triangles,
            in_game,
            costs,
            step,
            low,
            high,
            bones,
            clips,
            ms,
            set,
            printed,
            read,
            findings,
        } = modeled;
        let told = |noticed: Noticed| {
            let Noticed {
                kind,
                file,
                line,
                message,
            } = noticed;
            (kind.to_owned(), file, line, message)
        };
        Self {
            counts: [vertices, triangles, in_game],
            costs,
            step,
            bounds: [low, high].map(|corner| corner.to_array()),
            bones,
            clips,
            ms,
            set: set.map(|(kind, count)| (kind.to_owned(), count)),
            printed,
            read,
            findings: findings.into_iter().map(told).collect(),
        }
    }

    pub(super) fn modeled(self) -> Modeled {
        // A few bytes a finding or set, for as long as the process bakes.
        let fixed = |kind: String| -> &'static str { kind.leak() };
        let [vertices, triangles, in_game] = self.counts;
        let [low, high] = self.bounds.map(Vec3::from);
        Modeled {
            vertices,
            triangles,
            in_game,
            costs: self.costs,
            step: self.step,
            low,
            high,
            bones: self.bones,
            clips: self.clips,
            ms: self.ms,
            set: self.set.map(|(kind, count)| (fixed(kind), count)),
            printed: self.printed,
            read: self.read,
            findings: (self.findings.into_iter())
                .map(|(kind, file, line, message)| Noticed {
                    kind: fixed(kind),
                    file,
                    line,
                    message,
                })
                .collect(),
        }
    }
}
