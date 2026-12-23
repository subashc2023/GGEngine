//! `.model` files as models: what gg-model makes of one, in the shape a glTF file is read into.
//!
//! So whatever reads a model takes either: a game's [`add_model`](crate::Context::add_model), hot
//! reload, the cooker and the baker of sprites. A shipped game reads neither, because its package
//! holds models cooked.

use std::f32::consts::FRAC_1_SQRT_2;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use gg_core::math::{Mat4, Quat, Vec3};
use gg_core::{Error, Result};
pub(crate) use gg_model::Fineness;
use gg_model::{Built, Joining};
use gg_renderer::Workflow;

use crate::Transform;
use crate::codes;
use crate::gltf::{self, Imported, Part, Primitive};
pub(crate) use crate::luau::modeler::Given;
use crate::luau::modeler::{self, Made};
use crate::model;
use crate::package::Files;
use crate::skeleton::{Channel, Clip, Interpolation, Path as Moved, Skin};

/// The extension of model files.
pub(crate) const EXTENSION: &str = "model";

/// How far, in steps, a game's mesh of a model may stray from its shapes to shed triangles.
const SHED: f32 = 0.06;

/// The most a bone's place in metres, turn or size may stray for it to hold still.
const STILL: f32 = 1e-5;

/// The largest file read, as text.
const MAX_FILE: u64 = 16 << 20;

/// From a model file's space, z up and its front to -Y, to glTF's, y up and its front to +Z.
const STANDING: Quat = Quat::from_xyzw(-FRAC_1_SQRT_2, 0.0, 0.0, FRAC_1_SQRT_2);

/// What a model file made, for the artist who can't see it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Modeled {
    pub vertices: usize,
    pub triangles: usize,
    /// The spacing its mesh was made at, in metres.
    pub step: f32,
    /// Corners of the box that holds it, x to its left, y to its back and z up.
    pub low: Vec3,
    pub high: Vec3,
    pub bones: Vec<String>,
    /// Each clip's name, its seconds and the metres a second it goes forward at.
    pub clips: Vec<(String, f32, f32)>,
    /// How long it took to run, mesh and pose.
    pub ms: f32,
    /// What its pieces are and how many, for a file that makes a set: `ground`, `cliff`, `ledge`,
    /// `floor`, `wall`, `sides` or `several`.
    pub set: Option<(&'static str, u32)>,
    /// What it printed, a line each.
    pub printed: Vec<String>,
    /// What to look at, as advice.
    pub findings: Vec<Noticed>,
}

/// Something to look at in a model: what's hidden, thin, floating or underground, and the line that
/// made it.
#[derive(Clone, Debug, PartialEq)]
pub struct Noticed {
    /// `thin`, `hidden`, `floats`, `below` or `seam`.
    pub kind: &'static str,
    pub file: PathBuf,
    pub line: u32,
    pub message: String,
}

/// A piece of a set.
pub(crate) struct Piece {
    pub(crate) imported: Imported,
    /// Whether nothing of it shows.
    pub(crate) clear: bool,
}

/// What a file made: its pieces, one for a model.
pub(crate) struct Read {
    pub(crate) pieces: Vec<Piece>,
    /// Whether they join, and so go on past the metre of ground they're for.
    pub(crate) joins: bool,
    /// The files read, its own first.
    pub(crate) files: Vec<PathBuf>,
    pub(crate) modeled: Modeled,
}

/// Whether the file at `path` is a model file.
pub(crate) fn is_model(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case(EXTENSION))
}

fn bad(name: &str, path: &Path, why: &str) -> Error {
    let message = format!("model {name:?}, {}: {why}", path.display());
    Error::new(codes::ASSET_BAD_MODEL, message)
}

/// What the set that the model file at `path` makes is, as [`Modeled::set`] calls it, or `None` for one
/// model. It meshes nothing.
///
/// Fails as [`read_set`] does.
pub(crate) fn set_of(path: &Path, given: Given) -> Result<Option<&'static str>> {
    let name = path.display().to_string();
    let ran = run(&name, path, &Files::default(), given)?;
    Ok(match ran.made {
        Made::Model(_) => None,
        Made::Set(set) => Some(called(set.joining)),
    })
}

/// What a file calls a set's pieces that join so.
fn called(joining: Joining) -> &'static str {
    match joining {
        Joining::Ground => "ground",
        Joining::Cliff => "cliff",
        Joining::Ledge => "ledge",
        Joining::Floor => "floor",
        Joining::Wall => "wall",
        Joining::Sides => "sides",
        Joining::Apart => "several",
    }
}

/// Whether pieces of `kind`, as [`Modeled::set`] calls them, are a side view's, seen level.
pub(crate) fn is_level(kind: &str) -> bool {
    matches!(kind, "ledge" | "wall")
}

/// Runs the model file at `path`.
fn run(name: &str, path: &Path, from: &Files, given: Given) -> Result<modeler::Ran> {
    let from = from.clone();
    let read_file = move |file: &Path| {
        let bytes = from.read(file, MAX_FILE)?;
        String::from_utf8(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    };
    let text =
        read_file(path).map_err(|error| bad(name, path, "can't be read").with_source(error))?;
    modeler::run(path, &text, given, read_file).map_err(|why| bad(name, path, &why))
}

/// Like [`read_set`], for a file that makes one model. A set fails, because a game's model is one.
pub(crate) fn read(
    name: &str,
    path: &Path,
    from: &Files,
    given: Given,
    fineness: Fineness,
) -> Result<(Imported, Vec<PathBuf>, Modeled)> {
    let read = read_set(name, path, from, given, fineness)?;
    if let Some((kind, count)) = read.modeled.set {
        let why = format!(
            "it makes a set of {count} pieces (gg.{kind}), for a recipe to bake into a sheet, not a \
             model to place"
        );
        return Err(bad(name, path, &why));
    }
    let piece = read.pieces.into_iter().next().expect("a model");
    Ok((piece.imported, read.files, read.modeled))
}

/// Reads model `name`'s model file at `path`, meshed as finely as `fineness` where it doesn't say.
///
/// Fails with `asset.bad_model`, the artist's file and line in its message.
pub(crate) fn read_set(
    name: &str,
    path: &Path,
    from: &Files,
    given: Given,
    fineness: Fineness,
) -> Result<Read> {
    let zone = gg_core::zone!();
    zone.text(path.display());
    let start = Instant::now();
    let bad = |why: String| bad(name, path, &why);
    let ran = run(name, path, from, given)?;
    let mut modeled = Modeled {
        low: Vec3::INFINITY,
        high: Vec3::NEG_INFINITY,
        ..Modeled::default()
    };
    let (built, findings, joins) = match &ran.made {
        Made::Model(model) => {
            let mut built = model.build(fineness).map_err(bad)?;
            let findings = std::mem::take(&mut built.findings);
            (vec![Some(built)], findings, false)
        }
        Made::Set(set) => {
            let made = set.build(fineness).map_err(bad)?;
            modeled.set = Some((called(set.joining), made.pieces.len() as u32));
            (made.pieces, made.findings, set.joining != Joining::Apart)
        }
    };
    let mut pieces = Vec::with_capacity(built.len());
    for (index, built) in built.into_iter().enumerate() {
        let clear = built.is_none();
        let name = match modeled.set {
            Some(_) => format!("{name}/{index:02}"),
            None => name.to_owned(),
        };
        let imported = match built {
            Some(built) => import(&name, path, built, fineness, joins, &mut modeled)?,
            None => Imported::default(),
        };
        pieces.push(Piece { imported, clear });
    }
    modeled.findings = (findings.into_iter())
        .map(|finding| {
            let (file, line) = ran.place(finding.line);
            Noticed {
                kind: finding.kind,
                file: file.to_path_buf(),
                line,
                message: finding.message,
            }
        })
        .collect();
    modeled.printed.clone_from(&ran.printed);
    modeled.ms = start.elapsed().as_secs_f32() * 1000.0;
    Ok(Read {
        pieces,
        joins,
        files: ran.files,
        modeled,
    })
}

/// `built` as a glTF file would be read, counted into `modeled`. One that `joins` others is a tile's.
fn import(
    name: &str,
    path: &Path,
    built: Built,
    fineness: Fineness,
    joins: bool,
    modeled: &mut Modeled,
) -> Result<Imported> {
    modeled.step = built.step;
    let bones = built.bones.iter().map(|bone| bone.name.to_string());
    modeled.bones = bones.collect();
    let mut imported = Imported::default();
    for bone in &built.bones {
        let head = bone.ends[0];
        let transform = match bone.parent {
            Some(parent) => {
                let parent = &built.bones[parent];
                let back = parent.turn.inverse();
                placed(
                    back * (head - parent.ends[0]),
                    back * bone.turn,
                    Vec3::splat(bone.size()),
                )
            }
            None => placed(
                STANDING * head,
                STANDING * bone.turn,
                Vec3::splat(bone.size()),
            ),
        };
        imported.parts.push(Part {
            name: Some(bone.name.clone()),
            transform,
            parent: bone.parent,
            primitive: None,
            light: None,
            skin: None,
        });
    }
    if !built.bones.is_empty() {
        let binds = built.bones.iter().map(|bone| {
            let rest =
                Mat4::from_rotation_translation(STANDING * bone.turn, STANDING * bone.ends[0]);
            rest.inverse()
        });
        imported.skins.push(Skin {
            joints: (0..built.bones.len() as u32).collect(),
            inverse_binds: binds.collect(),
        });
    }
    let rigged = !built.bones.is_empty();
    for (index, mesh) in built.meshes.into_iter().enumerate() {
        let count = mesh.positions.len();
        if count == 0 {
            continue;
        }
        modeled.vertices += count;
        modeled.triangles += mesh.indices.len() / 3;
        // A piece goes on past its tile, which isn't its size.
        let stands = modeled.set.is_some_and(|(kind, _)| is_level(kind));
        let tile = |at: &&Vec3| {
            let within = !stands || (0.0..=1.0).contains(&at.z);
            !joins || at.x.abs().max(at.y.abs()) <= 0.5 && within
        };
        for &at in mesh.positions.iter().filter(tile) {
            modeled.low = modeled.low.min(at);
            modeled.high = modeled.high.max(at);
        }
        let stand = |of: Vec<Vec3>| of.into_iter().map(|v| [v.x, v.z, -v.y]).collect();
        imported.parts.push(Part {
            name: None,
            transform: Transform::IDENTITY,
            parent: None,
            primitive: Some(imported.primitives.len()),
            light: None,
            skin: rigged.then_some(0),
        });
        imported.primitives.push(Primitive {
            name: format!("{name}/{index}"),
            positions: stand(mesh.positions),
            uvs: vec![[0.0; 2]; count],
            colors: mesh
                .colors
                .into_iter()
                .map(|c| [c.x, c.y, c.z, 1.0])
                .collect(),
            normals: stand(mesh.normals),
            tangents: vec![[1.0, 0.0, 0.0, 1.0]; count],
            joints: mesh.joints,
            weights: mesh.weights,
            reach: None,
            indices: mesh.indices,
            mesh: None,
            material: gltf::Material {
                workflow: Workflow::MetallicRoughness {
                    metallic: mesh.surface.metallic,
                    roughness: mesh.surface.roughness,
                },
                emissive: mesh.surface.glow.to_array(),
                tint: mesh.surface.tint,
                ..gltf::Material::default()
            },
        });
    }
    // A clip poses each bone that any does, or a bone would keep the pose of the clip before.
    let places = |bone: usize| built.clips.iter().flat_map(move |track| &track.bones[bone]);
    let moves: Vec<[bool; 2]> = (imported.parts.iter().take(built.bones.len()).enumerate())
        .map(|(bone, part)| {
            let rest = part.transform.translation.as_vec3();
            let rest = if built.bones[bone].parent.is_none() {
                STANDING.inverse() * rest
            } else {
                rest
            };
            let far = |a: Vec3, b: Vec3| (a - b).length_squared() > STILL * STILL;
            [
                places(bone).any(|&(at, ..)| far(at, rest)),
                places(bone).any(|&(.., size)| far(size, part.transform.scale)),
            ]
        })
        .collect();
    for track in &built.clips {
        let mut channels = Vec::with_capacity(track.bones.len() * 3);
        for ((part, places), bone) in track.bones.iter().enumerate().zip(&built.bones) {
            let root = bone.parent.is_none();
            let mut channel = |path: Moved, width: usize, mut values: Vec<f32>| {
                let first = values[..width].to_vec();
                let still = |value: &[f32]| {
                    let each = value.iter().zip(&first);
                    each.into_iter().all(|(a, b)| (a - b).abs() < STILL)
                };
                // What holds still takes a key.
                let keys = match values.chunks_exact(width).all(still) {
                    true => 1,
                    false => track.times.len(),
                };
                values.truncate(keys * width);
                channels.push(Channel {
                    part: part as u32,
                    path,
                    interpolation: Interpolation::Linear,
                    times: track.times[..keys].to_vec(),
                    values,
                });
            };
            let stand = |at: Vec3| if root { STANDING * at } else { at };
            let turned = |turn: Quat| if root { STANDING * turn } else { turn };
            let each = places.iter();
            let [shifts, sizes] = moves[part];
            if shifts {
                let values = each.clone().flat_map(|(at, ..)| stand(*at).to_array());
                channel(Moved::Translation, 3, values.collect());
            }
            let values = each
                .clone()
                .flat_map(|(_, turn, _)| turned(*turn).to_array());
            channel(Moved::Rotation, 4, values.collect());
            if sizes {
                let values = each.flat_map(|(.., size)| size.to_array());
                channel(Moved::Scale, 3, values.collect());
            }
        }
        let long = track.times.last().copied().unwrap_or(0.0);
        modeled.clips.push((track.name.clone(), long, track.speed));
        imported.said.push((track.loops, track.speed));
        imported
            .clips
            .push(Clip::new(track.name.clone(), long, channels));
    }
    if fineness == Fineness::Usual {
        // A game draws it at any size, over and over, so its flat sides shouldn't cost what its
        // curves do. A bake draws it once.
        for primitive in &mut imported.primitives {
            model::shed(primitive, built.step * SHED);
        }
    }
    // A bake poses every vertex it draws, and asks for no more.
    if fineness == Fineness::Usual {
        gltf::bound(name, path, &mut imported)?;
    }
    Ok(imported)
}

fn placed(translation: Vec3, rotation: Quat, scale: Vec3) -> Transform {
    Transform {
        translation: translation.as_dvec3(),
        rotation: rotation.normalize(),
        scale,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A dressed body cooks into a package and reads back with every clip as it was, though the bones that
    /// hold still have a key or none.
    #[test]
    fn a_body_reads_back_from_a_package() {
        let dir = std::env::temp_dir().join(format!("gg-body-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a folder");
        let path = dir.join("cat.model");
        let text = "local b = gg.quadruped{ like = 'cat' }\n\
                    return { body = b, step = 0.03, parts = b.skin, clips = { 'run', 'sit' } }";
        std::fs::write(&path, text).expect("written");
        let from = Files::default();
        let read = read("cat", &path, &from, Given::default(), Fineness::Usual).expect("a model");
        let mut imported = read.0;
        let moved = |clip: &Clip| clip.channels.len();
        let bones = read.2.bones.len();
        assert!(imported.clips.iter().all(|clip| moved(clip) < bones * 2));
        assert!(
            imported
                .primitives
                .iter()
                .all(|primitive| primitive.reach.is_some())
        );
        for primitive in &mut imported.primitives {
            primitive.mesh = Some(model::model_mesh("cat", primitive).expect("a mesh"));
        }
        let bytes = crate::cooked::encode(&imported, &[]);
        let back = crate::cooked::decode("cat", &path, &bytes).expect("read back");
        assert_eq!(back.clips, imported.clips);
        assert_eq!(back.skins, imported.skins);
        std::fs::remove_dir_all(&dir).expect("removed");
    }

    /// A model for a game sheds the triangles of its flat sides, not its edges, its curves or where
    /// its colors change. One for a bake keeps them all.
    #[test]
    fn a_games_model_sheds_flat_triangles() {
        let dir = std::env::temp_dir().join(format!("gg-modeler-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a folder");
        let path = dir.join("slab.model");
        let text = "return gg.box({0, 0, 0}, {1, 1, 0.2}, 0):paint('#ffffff')\
                    :spot(gg.box({0.5, 0, 0}, {1, 2, 2}, 0), '#ff0000', 0.001)";
        std::fs::write(&path, text).expect("written");
        let made = |fineness: Fineness| {
            let from = Files::default();
            let read = read("slab", &path, &from, Given::default(), fineness).expect("a model");
            read.0.primitives.into_iter().next().expect("a mesh")
        };
        let (game, bake) = (made(Fineness::Usual), made(Fineness::Step(1.0 / 110.0)));
        assert!(bake.indices.len() > 100_000 && game.indices.len() < bake.indices.len() / 20);
        for corner in [[0.5, 0.1, 0.5], [-0.5, -0.1, 0.5]].map(Vec3::from) {
            let near = game
                .positions
                .iter()
                .map(|&at| (Vec3::from(at) - corner).length());
            let near = near.fold(f32::INFINITY, f32::min);
            assert!(
                near < 0.002,
                "the nearest vertex to {corner} is {near} m off"
            );
        }
        // Red stays on its side.
        for (at, color) in game.positions.iter().zip(&game.colors) {
            assert_eq!(at[0] > 0.0, color[1] < 0.5, "{at:?} is {color:?}");
        }
        std::fs::remove_dir_all(&dir).expect("removed");
    }
}
