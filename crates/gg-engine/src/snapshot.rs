//! Snapshot files: a run's world saved whole, as lines of text around the world's bytes.
//!
//! A run given `--restore` starts from one, in another process, after a crash or rebuild. The run
//! goes on where the world was. In order, a file holds:
//!
//! - the app, the engine and build, and the layers from the bottom up;
//! - the ticks run, and the world's hash;
//! - `unsaved` and whether its scenes hold edits that their files lack, or one whose file no
//!   longer loads, for `gg run`, which keeps such a file for recovery. A restore doesn't read it.
//!   The world a host or a server sends has no such line;
//! - each named type's shape: a digest of its fields' and variants' names and types, in order. The
//!   hash digests values by these shapes. A restore checks the hash only where all the shapes
//!   match. So a reordered enum's variants, which come back by name, don't warn;
//! - the assets the layers added and removed, which name what's opaque in the world. The shaders
//!   and meshes the engine added when first asked for come among them, in order;
//! - for a local run with game meshes, an optional `asset slots` line giving the texture count
//!   and a digest of paths in slot order. Old files lack it and keep the original index check;
//! - each texture's name, with its path, where its run named the texture otherwise than by path
//!   (as by ID). Values name textures by these names. A run that names them otherwise (after an
//!   ID file changed) reads them by these names. A lockstep joiner takes these names as its own,
//!   because its host's world comes named by them;
//! - the scripts the layers loaded: path from the project's root, and text as last applied. A
//!   lockstep joiner runs these in place of its own, and a server's client keeps its own. A
//!   restored run reads its files, and runs these where a file fails to load;
//! - the mods: manifest text, then each script's path in its folder and text. A lockstep joiner
//!   runs these in place of its own. A restored run loads the mods installed, and one of these, or
//!   all, where its files fail to load;
//! - `took` if the world came from a lockstep host or a server
//!   ([`SessionPart::took_world`](crate::layer::SessionPart::took_world)), so its saves are that
//!   run's. A run restored from the file writes no saves file either. The world a host or a
//!   server sends has no such line;
//! - `exposure` and the game's view's exposure value, if its auto exposure adapted it. The
//!   restored run's view adapts anew from there, so its first frames don't flash. The world a host
//!   or a server sends has no such line;
//! - an optional `history` line of local authors' undo and redo stacks, what their edits took out
//!   of the world, and field marks;
//! - a `kept` line for each scene other than the open one that authors edited as a copy played it,
//!   as JSON: its path, its file's text as last applied, its text and world as edited, the IDs made
//!   and the authors' history of it;
//! - for a local run, a `prefab` line for each prefab that an instance links, in a world, in what
//!   its cells gone out keep or in the history, for each that those prefabs link, and for each whose
//!   file's text the run refused. It holds the prefab's path and the text that made its instances,
//!   written like a recording's values. A restored run that can stop has them take what the file
//!   holds now in its place;
//! - the scene files' texts the run keeps for scene changes
//!   ([`Context::scene_text`](crate::Context::scene_text)), on `cached` lines: path, author and
//!   text, written like a recording's values. A snapshot of what a server's client sees leaves
//!   out the cells' files, because a client never reads them;
//! - the scene files: path, author and text as last applied, written like a recording's values.
//!   The restored run watches them;
//! - the open scene: its file's author or none, and the IDs it made, written the same way;
//! - the world: `world`, its byte count and its living entities' count, then its bytes as
//!   [`World::save_packed`] writes them, then a line break. The count lets a tool read the file
//!   without reading the bytes;
//! - `stopped` for a run the tool API stopped. For a run playing a copy of the world as edited
//!   (held aside): `edited`, that world's ticks and hash, then its `cached` texts that the run's
//!   lack or hold otherwise, such as those of cells the copy left, then its scene files, open scene
//!   and world, written like the run's;
//! - `queued` lines, one per layer, by its name. A line holds the commands the layer queued for the
//!   next tick of the world as edited, as its `attach` does. Only a stopped run or one holding a
//!   world as edited has them. The restored run's `play` gives them again;
//! - `paused` if its simulation was paused, as the tool API's `pause` leaves it;
//! - `end`.
//!
//! A snapshot written before snapshots held the open scene has no `open` line. Then the start
//! scene's file is open, if its scene files hold it. One written before the `took` line reads as
//! a world of its own run's.
//!
//! A restored run finds each project scene file by its author under its own asset root and
//! clears external paths for host, server, or taken worlds
//! ([`scene_files::restored`](crate::scene_files::restored)).
//!
//! A file of version 2 holds each world as text lines in place of its bytes, as
//! [`World::save_whole`] writes them, and still loads. Every other line is as version 3's.
//!
//! A lockstep host or a server sends its world as a file of version 3, playing. Its joiner or
//! client refuses any other, and loads its world within a budget ([`Snapshot::sent`]). The world's
//! physics holds no rapier state: the joiner or client makes it again from the world's components
//! ([`Of::sent`]).
//!
//! ```text
//! gg-snapshot 3
//! app Sandbox
//! engine 0.1.0 debug
//! layers Sandbox PerfPanel Inspector
//! ticks 1234
//! hash 58183b6352a09a44 fb695ce29daa8479
//! unsaved false
//! shape Transform 3c1f9a07d2e85b64
//! asset engine shader 1 text
//! asset texture 1 2 2 assets/checkerboard.png
//! named List([String("5f3c9a1e07b2d846"), String("assets/checkerboard.png")])
//! script List([String("scripts/spin.luau"), String("local Spin = ...")])
//! mod List([String("(name: \"rainbow\", ..."), String("rainbow.luau"), String("local ...")])
//! cached List([String("/game/scenes/ui.ron"), String("scenes/ui.ron"), String("(entities: ...")])
//! scene List([String("/game/scenes/grid.ron"), String("scenes/grid.ron"), String("(entities: ...")])
//! open List([Some(String("scenes/grid.ron")), List([String("1a2b3c4d5e6f7081")])])
//! world 1841207 10000
//! <1,841,207 bytes>
//! end
//! ```

mod draws;
#[cfg(feature = "dev")]
mod history;
#[cfg(feature = "dev")]
mod kept;
#[cfg(feature = "dev")]
pub(crate) use history::{History, MOST_BYTES, SavedWorld};

use std::collections::{HashMap, HashSet};
use std::fs;
use std::ops::Range;
use std::path::Path;
#[cfg(feature = "dev")]
use std::sync::Arc;
use std::sync::Mutex;

use gg_core::{Error, Result};
use gg_diag::Code;
#[cfg(feature = "dev")]
use gg_world::WorldInternal;
#[cfg(feature = "dev")]
use gg_world::registry::AssetRefs;
use tracing::{info, warn};

use crate::assets::Asset;
use crate::cells::{CellState, Seen, WorldCellsInternal};
use crate::codes;
use crate::ecs::{Budget, MOST_SCENE, Opaque, WorldHash};
use crate::luau::ModText;
use crate::recording::text::{Text, read_mod, read_named, read_quoted, read_strings};
use crate::reflect::{Field, Shape, Type, TypeIndex, Types, Value};
use crate::scene_files::{Open, SceneFile};
use crate::{EntityId, World};

/// A snapshot file's first line: the format and its version.
///
/// A change to its lines, its values' text or its worlds' bytes bumps the version if old files
/// can't be read by it.
const FORMAT: &str = "gg-snapshot 3";

/// The first line of a file whose worlds are text lines ([`World::save_whole`]), which loads still.
const TEXT_FORMAT: &str = "gg-snapshot 2";

/// The most lines a snapshot from a host or server may have, its world's bytes counting as one.
///
/// A snapshot's lines are indexed before they're read, 32 bytes a line. A run writes a line for
/// each type, asset, script, mod and scene file it keeps: far fewer.
const MOST_LINES: usize = 1 << 20;

/// How many of a load's changes a restore warns of one by one (`snapshot.changed`). One more
/// warning counts the rest, because a world from another run may note millions, at 5 to 8 µs a
/// warning.
const WARNED: usize = 16;

/// What a snapshot's run is doing. A restored run goes on doing it.
pub(crate) enum Run {
    /// Playing from its start, holding no world as edited.
    Playing,
    /// Stopped, as the tool API's `stop` and `--stopped` leave it.
    #[cfg(feature = "dev")]
    Stopped,
    /// Playing a copy of the world as edited, while holding that world aside (the tool API's
    /// `play`).
    ///
    /// It holds that world's scene files as last applied, its open scene and its ticks.
    #[cfg(feature = "dev")]
    Held {
        world: Box<World>,
        scenes: Vec<SceneFile>,
        open: Open,
        ticks: u64,
    },
}

/// What a snapshot is of: a run's world, scene files as last applied, open scene, scripts (path
/// and text as last applied) and mods.
pub(crate) struct Of<'r> {
    pub(crate) world: &'r World,
    pub(crate) scenes: &'r [SceneFile],
    /// The scene files' texts the run keeps for scene changes
    /// ([`Context::scene_text`](crate::Context::scene_text)).
    pub(crate) cached: &'r [SceneFile],
    pub(crate) open: &'r Open,
    pub(crate) scripts: &'r [(String, String)],
    pub(crate) mods: &'r [ModText],
    /// What a server's client sees, or `None` for the world whole.
    ///
    /// It is written and hashed as [`World::save_seen`] and [`World::hash_seen`] say. The cells'
    /// file texts are left out, because a client never reads them.
    pub(crate) seen: Option<&'r Seen>,
    /// Whether the world came from a lockstep host or a server
    /// ([`SessionPart::took_world`](crate::layer::SessionPart::took_world)): the file's `took`
    /// line.
    pub(crate) took: bool,
    /// Whether the snapshot goes to another run, a lockstep joiner or a server's client. Its
    /// worlds' resources are then written as such a run reads them
    /// ([`Saved::save_sent`](crate::ecs::Saved::save_sent)): physics without rapier's state.
    pub(crate) sent: bool,
    /// The game's view's exposure value as its auto exposure adapted it, if it did: the file's
    /// `exposure` line. `None` for a snapshot sent to another run, whose view is its own.
    pub(crate) exposure: Option<f32>,
}

/// The snapshot file of `of` for app `app`, with `layers` from the bottom up, after `ticks` ticks.
///
/// Its run is doing `run`, its simulation isn't paused, and no layer has commands queued.
///
/// Fails like [`World::save_packed`].
pub(crate) fn write(of: &Of, run: &Run, app: &str, layers: &[&str], ticks: u64) -> Result<Vec<u8>> {
    write_paused(of, run, Playback::default(), app, layers, ticks)
}

/// The local run's playback state, absent from snapshots sent to another run.
#[derive(Default)]
pub(crate) struct Playback<'a> {
    pub(crate) paused: bool,
    pub(crate) queued: &'a [(&'a str, Vec<Value>)],
    /// Whether the scenes hold edits that their files lack.
    #[cfg(feature = "dev")]
    pub(crate) unsaved: Option<bool>,
    #[cfg(feature = "dev")]
    pub(crate) history: Option<&'a History>,
    #[cfg(feature = "dev")]
    pub(crate) kept: &'a [crate::layer::KeptScene],
    /// The scene files' texts the world as edited keeps ([`Edited`](crate::layer::Edited)).
    #[cfg(feature = "dev")]
    pub(crate) edited_cached: &'a [SceneFile],
    /// The prefabs whose files hold a text the run refused, which go on with what they held.
    #[cfg(feature = "dev")]
    pub(crate) refused: &'a [crate::Prefab],
}

/// Like [`write()`], with a paused simulation and queued commands.
///
/// The simulation is paused if `paused` (the file's `paused` line). `queued` holds each layer's
/// commands queued for the next tick of the world as edited, by the layer's name, bottom up. A
/// stopped run's commands are in its layers' queues. A run holding a world as edited holds them
/// with that world.
///
/// Fails like `write`.
pub(crate) fn write_paused(
    of: &Of,
    run: &Run,
    playback: Playback<'_>,
    app: &str,
    layers: &[&str],
    ticks: u64,
) -> Result<Vec<u8>> {
    use std::fmt::Write as _;

    use crate::recording::engine;

    let _zone = gg_core::zone!();
    let Of {
        world,
        scenes,
        cached,
        open,
        scripts,
        mods,
        seen,
        took,
        sent,
        exposure,
    } = *of;
    // Text lines gather in `out`, and go to `file` before each world's bytes and at the end.
    let mut file = Vec::new();
    let mut out = String::new();
    let written = "a string takes any text";
    writeln!(out, "{FORMAT}").expect(written);
    writeln!(out, "app {app}").expect(written);
    writeln!(out, "engine {}", engine()).expect(written);
    writeln!(out, "layers {}", layers.join(" ")).expect(written);
    writeln!(out, "ticks {ticks}").expect(written);
    writeln!(out, "hash {}", world.hash_seen(seen)).expect(written);
    #[cfg(feature = "dev")]
    if let Some(unsaved) = playback.unsaved {
        writeln!(out, "unsaved {unsaved}").expect(written);
    }
    #[cfg(feature = "dev")]
    let present_shapes = {
        let mut present = shapes_for(world.types(), world.present_type_indices(seen));
        if let Run::Held { world: held, .. } = run {
            for (name, digest) in shapes_for(held.types(), held.present_type_indices(None)) {
                if !present.iter().any(|(existing, _)| *existing == name) {
                    present.push((name, digest));
                }
            }
        }
        present
    };
    #[cfg(not(feature = "dev"))]
    let present_shapes = shapes_for(world.types(), world.present_type_indices(seen));
    for (name, shape) in present_shapes {
        writeln!(out, "shape {name} {shape:016x}").expect(written);
    }
    let mut game_mesh = false;
    for added in world.assets().added() {
        writeln!(out, "asset {added}").expect(written);
        game_mesh |= added.starts_with("mesh ");
    }
    if game_mesh && !sent && !took {
        let count = world.assets().counts().0 as u32;
        let slots = draws::texture_slots(world, count);
        writeln!(out, "asset slots {count} {slots:016x}").expect(written);
    }
    for (name, path) in world.assets().named_from((0, 0, 0, 0)) {
        out.push_str("named ");
        crate::recording::text::write_named(&mut out, name, path);
        out.push('\n');
    }
    for (path, text) in scripts {
        let strings = [path, text].map(|string| Value::String(string.clone()));
        out.push_str("script ");
        crate::recording::text::write(&mut out, &Value::List(strings.into()), world);
        out.push('\n');
    }
    for text in mods {
        out.push_str("mod ");
        crate::recording::text::write_mod(&mut out, text);
        out.push('\n');
    }
    if took {
        out.push_str("took\n");
    }
    if let Some(exposure) = exposure {
        writeln!(out, "exposure {exposure}").expect(written);
    }
    #[cfg(feature = "dev")]
    if !sent && !took {
        let held = usize::from(matches!(run, Run::Held { .. }));
        let room = history::share(1 + held + playback.kept.len());
        if let Some(history) = playback.history {
            history.write(&mut out, world, open, run, room);
        }
        for scene in playback.kept {
            kept::write(&mut out, scene, room);
        }
        write_prefabs(&mut out, world, run, &playback);
    }
    let folder = seen
        .and(world.world_cells())
        .map(|(_, cells, _)| &cells.folder);
    let cell_file = |scene: &SceneFile| {
        let name = folder.and_then(|folder| scene.author.strip_prefix(folder.as_str()));
        let name = name.and_then(|name| name.strip_prefix('/'));
        name.and_then(crate::cells::Cell::of_file).is_some()
    };
    let files = cached.iter().filter(|scene| !cell_file(scene));
    write_files(&mut out, "cached ", files, world);
    write_scenes(&mut out, scenes, open, world);
    write_world(&mut file, &mut out, world, seen, sent)?;
    // Entities in queued commands are the world as edited's.
    #[cfg_attr(
        not(feature = "dev"),
        allow(unused_mut, reason = "only development builds hold a world as edited")
    )]
    let mut edited = world;
    match run {
        Run::Playing => {}
        #[cfg(feature = "dev")]
        Run::Stopped => out.push_str("stopped\n"),
        #[cfg(feature = "dev")]
        Run::Held {
            world,
            scenes,
            open,
            ticks,
        } => {
            writeln!(out, "edited {ticks} {}", world.hash()).expect(written);
            let texts: HashMap<&str, &str> = (cached.iter())
                .map(|file| (file.author.as_str(), &*file.text))
                .collect();
            let files = playback.edited_cached.iter();
            let own = files.filter(|file| texts.get(file.author.as_str()) != Some(&&*file.text));
            write_files(&mut out, "cached ", own, world);
            write_scenes(&mut out, scenes, open, world);
            write_world(&mut file, &mut out, world, None, sent)?;
            edited = world;
        }
    }
    for (layer, commands) in playback
        .queued
        .iter()
        .filter(|(_, commands)| !commands.is_empty())
    {
        write!(out, "queued {layer} ").expect(written);
        crate::recording::text::write(&mut out, &Value::List(commands.clone()), edited);
        out.push('\n');
    }
    if playback.paused {
        out.push_str("paused\n");
    }
    out.push_str("end\n");
    file.extend_from_slice(out.as_bytes());
    Ok(file)
}

/// Writes a `prefab` line for each prefab whose text a restart needs beside its file's.
///
/// - Those that the instances of the worlds, of what cells gone out keep and of the logs link, and
///   those that these prefabs link: a restart finds what the texts gave the instances.
/// - Those refused, which spawn as they did until their files load.
///
/// A restart takes one that only a script, another field or a scene's file names as any start does.
#[cfg(feature = "dev")]
fn write_prefabs(out: &mut String, world: &World, run: &Run, playback: &Playback<'_>) {
    let _zone = gg_core::zone!();
    let mut linked: HashSet<_> = playback.refused.iter().copied().collect();
    world.linked_prefabs(&mut linked);
    if let Run::Held { world, .. } = run {
        world.linked_prefabs(&mut linked);
    }
    if let Some(history) = playback.history {
        history.linked_prefabs(world, run, &mut linked);
    }
    for kept in playback.kept {
        kept.world.linked_prefabs(&mut linked);
        for (_, log) in kept.authors.logs(&kept.world) {
            log.linked_prefabs(&kept.world, &mut linked);
        }
    }
    let mut assets = AssetRefs {
        prefabs: linked.into_iter().collect(),
        ..AssetRefs::default()
    };
    world.expand_prefab_assets(&mut assets);
    assets.prefabs.sort_unstable();
    for prefab in assets.prefabs {
        // A stand-in has none.
        let Some(text) = world.assets().prefab_text(prefab) else {
            continue;
        };
        let strings = [world.assets().prefab_path(prefab), text];
        let strings = strings.map(|string| Value::String(string.to_owned()));
        out.push_str("prefab ");
        crate::recording::text::write(out, &Value::List(strings.into()), world);
        out.push('\n');
    }
}

/// Writes `out`'s lines into `file`, then `world`'s `world` line and bytes, seeing what `seen`
/// sees, for another run if `sent` ([`World::save_packed`]).
///
/// Fails like `save_packed`.
fn write_world(
    file: &mut Vec<u8>,
    out: &mut String,
    world: &World,
    seen: Option<&Seen>,
    sent: bool,
) -> Result<()> {
    let mut bytes = Vec::new();
    world.save_packed(&mut bytes, seen, sent)?;
    file.extend_from_slice(out.as_bytes());
    out.clear();
    let entities = world.entities(None).map_or(0, |entities| entities.len());
    file.extend_from_slice(format!("world {} {entities}\n", bytes.len()).as_bytes());
    file.extend_from_slice(&bytes);
    file.push(b'\n');
    Ok(())
}

/// Writes a line of `kind` per scene file of `files` with a Unicode path.
fn write_files<'a>(
    out: &mut String,
    kind: &str,
    files: impl IntoIterator<Item = &'a SceneFile>,
    world: &World,
) {
    for file in files {
        if let Some(path) = file.path.to_str() {
            let strings = [path, &file.author, &file.text];
            let strings = strings.map(|string| Value::String(string.to_owned()));
            out.push_str(kind);
            crate::recording::text::write(out, &Value::List(strings.into()), world);
            out.push('\n');
        }
    }
}

/// Writes a `scene` line per scene file of `scenes`, then `open`'s `open` line.
///
/// A scene file with a non-Unicode path is left out, and isn't watched after a restore. If the open
/// file is a left-out one, the scene is untitled. It then owns what the file's text holds as well
/// as what it made. Only development builds save that.
///
/// The IDs made of entities gone from `world` that a log keeps for an undo are left out. The
/// `history` line has them, with what brings them back.
fn write_scenes(out: &mut String, scenes: &[SceneFile], open: &Open, world: &World) {
    use crate::recording::text;

    write_files(out, "scene ", scenes, world);
    let left_out = (open.author.as_ref())
        .and_then(|author| scenes.iter().find(|scene| scene.author == *author))
        .filter(|scene| scene.path.to_str().is_none());
    #[cfg_attr(
        not(feature = "dev"),
        allow(unused_mut, reason = "only development builds add to it")
    )]
    let mut made: Vec<EntityId> = (open.made.iter().copied())
        .filter(|&id| world.entity(id).is_some() || !world.keeps_id(id))
        .collect();
    #[cfg(feature = "dev")]
    if let Some(file) = left_out {
        // A text as last applied loaded at the time, so it reads as a scene's RON.
        made.extend(World::scene_ids(&file.text).unwrap_or_default());
        made.sort_unstable();
        made.dedup();
    }
    let author = open.author.as_ref().filter(|_| left_out.is_none());
    let author = author.map(|author| Box::new(Value::String(author.clone())));
    let made = made.iter().map(|id| Value::String(id.to_string()));
    let mut parts = vec![Value::Option(author), Value::List(made.collect())];
    if open.edited {
        parts.push(Value::Bool(true));
    }
    let open = Value::List(parts);
    out.push_str("open ");
    text::write(out, &open, world);
    out.push('\n');
}

/// The open scene that an `open` line's text `line` gives ([`write_scenes`]), read by its shape
/// like [`read_strings`].
///
/// It is the file's author or none, and the IDs made.
fn read_open(line: &str) -> Option<Open> {
    let rest = line.strip_prefix("List([")?;
    let (author, rest) = match rest.strip_prefix("None") {
        Some(rest) => (None, rest),
        None => {
            let (author, rest) = read_quoted(rest.strip_prefix("Some(")?)?;
            (Some(author), rest.strip_prefix(')')?)
        }
    };
    let mut rest = rest.strip_prefix(", List([")?;
    let mut made = Vec::new();
    while !rest.starts_with("])") {
        if !made.is_empty() {
            rest = rest.strip_prefix(", ")?;
        }
        let (id, after) = read_quoted(rest)?;
        made.push(id.parse().ok()?);
        rest = after;
    }
    // Whether it was edited comes last. Older snapshots omit it.
    let edited = match &rest["])".len()..] {
        "])" | ", Bool(false)])" => false,
        ", Bool(true)])" => true,
        _ => return None,
    };
    Some(Open {
        author,
        made,
        edited,
    })
}

/// The world hash that `text` gives: content and layout, in hex, as [`WorldHash`] writes them.
fn world_hash(text: &str) -> Option<WorldHash> {
    let (content, layout) = text.split_once(' ')?;
    let hex = |text: &str| u64::from_str_radix(text, 16).ok();
    Some(WorldHash {
        content: hex(content)?,
        layout: hex(layout)?,
    })
}

/// What a restored run takes again of an `asset` line
/// ([`Context::load_restored`](crate::Context::load_restored)).
///
/// - A texture, model, font or prefab to load, from the path after the mesh, shader and texture
///   counts: `texture 1 1 2 assets/logo.png` (added by a layer) or `named texture 1 1 2
///   assets/logo.png` (loaded where text named it). A model's line has its two types' names and
///   sizes after the path, whatever build wrote them.
/// - One that went by no name, by its line after `forgotten `
///   ([`Assets::forget`](crate::assets::Assets::forget)).
/// - A removal of a texture or model by index and path (`removed texture 2 assets/logo.png`), or
///   of a mesh by index (`removed mesh 3`).
/// - A shader or mesh the engine added when first asked for, by index and name
///   (`engine shader 5 text`, `engine mesh 2 grid`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Again<'a> {
    Load {
        asset: Asset<&'a str>,
        named: bool,
    },
    Forgotten {
        asset: Asset<&'a str>,
        named: bool,
    },
    RemoveTexture(u32, &'a str),
    RemoveModel(usize, &'a str),
    RemoveMesh(u32),
    Engine {
        mesh: bool,
        index: u32,
        name: &'a str,
    },
}

/// Where each asset named by ID in `names` (path, then name) moved, by its old path.
///
/// An asset moved where `catalog` holds its ID for another path and its old file is gone: a rename
/// whose ID file moved.
#[cfg(feature = "dev")]
fn moved<'n>(
    names: impl Iterator<Item = (&'n Arc<str>, &'n Arc<str>)>,
    catalog: &crate::assets::Catalog,
) -> HashMap<Arc<str>, Arc<str>> {
    names
        .filter_map(|(path, name)| {
            let now = catalog.path(name.parse().ok()?)?;
            (now != &**path && !catalog.present(path)).then(|| (path.clone(), now.into()))
        })
        .collect()
}

/// `line`, an `asset` line's words, naming the path its asset `moved` to, if it moved.
#[cfg(feature = "dev")]
pub(crate) fn repointed(line: &str, moved: &HashMap<Arc<str>, Arc<str>>) -> Option<String> {
    let path = match again(line)? {
        Again::Load {
            asset:
                Asset::Texture(path) | Asset::Model(path) | Asset::Font(path) | Asset::Prefab(path),
            ..
        } => path,
        Again::RemoveTexture(_, path) | Again::RemoveModel(_, path) => path,
        Again::Forgotten { .. } | Again::RemoveMesh(_) | Again::Engine { .. } => return None,
    };
    let now = moved.get(path)?;
    // The kind and counts precede the path. A model's types follow it.
    let at = path.as_ptr() as usize - line.as_ptr() as usize;
    Some(format!("{}{now}{}", &line[..at], &line[at + path.len()..]))
}

/// Repoints `file`, a snapshot file, like [`Snapshot::follow`] repoints a snapshot.
///
/// It's for a run that sends its world to another: a lockstep host to its joiner, or a server to
/// its clients. Its assets named by ID whose files `catalog` (the sender's database) found renamed
/// go by their files' current paths. So the other run loads each from where its file is, even if
/// its own disk holds no ID files. Only the `asset` and `named` lines change.
#[cfg(feature = "dev")]
pub(crate) fn follow_file(file: Vec<u8>, catalog: &crate::assets::Catalog) -> Vec<u8> {
    let header = |line: &[u8]| {
        [
            "app ", "engine ", "layers ", "ticks ", "hash ", "shape ", "asset ", "named ",
        ]
        .iter()
        .any(|kind| line.starts_with(kind.as_bytes()))
    };
    // The header's lines come before any world's bytes.
    let lines = file.split(|&byte| byte == b'\n').skip(1);
    let lines = lines
        .take_while(|line| header(line))
        .map(std::str::from_utf8);
    let named = lines.filter_map(|line| {
        let named = line.ok()?.strip_prefix("named ")?;
        read_named(named)
    });
    let names: Vec<(Arc<str>, Arc<str>)> = named.collect();
    let moved = moved(names.iter().map(|(name, path)| (path, name)), catalog);
    if moved.is_empty() {
        return file;
    }
    let mut followed = Vec::with_capacity(file.len());
    let mut lines = file.split_inclusive(|&byte| byte == b'\n');
    followed.extend(lines.next().into_iter().flatten());
    let mut rest = lines.next();
    while let Some(line) = rest {
        let words = std::str::from_utf8(line).map(|line| line.trim_end_matches('\n'));
        let Ok(words) = words.map_err(|_| ()).and_then(|words| {
            if header(words.as_bytes()) {
                Ok(words)
            } else {
                Err(())
            }
        }) else {
            break;
        };
        if let Some(added) = words.strip_prefix("asset ")
            && let Some(repointed) = repointed(added, &moved)
        {
            followed.extend_from_slice(format!("asset {repointed}\n").as_bytes());
        } else if let Some((name, path)) = words.strip_prefix("named ").and_then(read_named)
            && let Some(now) = moved.get(&path)
        {
            let mut text = "named ".to_owned();
            crate::recording::text::write_named(&mut text, &name, now);
            text.push('\n');
            followed.extend_from_slice(text.as_bytes());
        } else {
            followed.extend_from_slice(line);
        }
        rest = lines.next();
    }
    // The first line past the header, and every one after it, as they were.
    if let Some(line) = rest {
        followed.extend_from_slice(line);
    }
    for line in lines {
        followed.extend_from_slice(line);
    }
    followed
}

/// What a restored run takes again of `line`.
///
/// Returns `None` for a mesh's or shader's line, because the run's layers add those as they load.
pub(crate) fn again(line: &str) -> Option<Again<'_>> {
    if let Some(line) = line.strip_prefix("forgotten ") {
        return match again(line)? {
            Again::Load { asset, named } => Some(Again::Forgotten { asset, named }),
            _ => None,
        };
    }
    let (named, line) = match line.strip_prefix("named ") {
        Some(rest) => (true, rest),
        None => (false, line),
    };
    let (kind, rest) = line.split_once(' ')?;
    if !named && kind == "engine" {
        let (kind, rest) = rest.split_once(' ')?;
        let (index, name) = rest.split_once(' ')?;
        let mesh = match kind {
            "shader" => false,
            "mesh" => true,
            _ => return None,
        };
        let index = index.parse().ok()?;
        return Some(Again::Engine { mesh, index, name });
    }
    if !named && kind == "removed" {
        let (kind, rest) = rest.split_once(' ')?;
        let (index, path) = match rest.split_once(' ') {
            Some((index, path)) => (index, Some(path)),
            None => (rest, None),
        };
        return match (kind, path) {
            ("texture", Some(path)) => Some(Again::RemoveTexture(index.parse().ok()?, path)),
            ("model", Some(path)) => Some(Again::RemoveModel(index.parse().ok()?, path)),
            ("mesh", None) => Some(Again::RemoveMesh(index.parse().ok()?)),
            _ => None,
        };
    }
    // Three counts, then the path.
    let path = rest.splitn(4, ' ').nth(3)?;
    let asset = match kind {
        "texture" => Asset::Texture(path),
        "model" => Asset::Model(path.rsplitn(5, ' ').nth(4)?),
        "font" => Asset::Font(path),
        "prefab" => Asset::Prefab(path),
        _ => return None,
    };
    Some(Again::Load { asset, named })
}

/// Writes the snapshot `file` at `path` whole or not at all, keeping the last one on failure.
///
/// Fails with `snapshot.file` if it can't.
#[cfg(feature = "dev")]
pub(crate) fn save(path: &Path, file: &[u8]) -> Result<()> {
    crate::dirs::write_whole(path, file).map_err(|error| {
        let message = format!("can't write the snapshot {}", path.display());
        Error::new(codes::SNAPSHOT_FILE, message)
            .with_about(crate::assets::about_file(None, path))
            .with_source(error)
    })
}

/// Each named type of `types` at `indices` by name, with its shape's digest.
///
/// A shape is its fields' and variants' names, kinds and types, in order. [`World::hash`] digests
/// values by these shapes. A field naming another type takes that type's name, not its shape,
/// because the other type's own digest covers its shape. The digest is 64-bit FNV-1a, alike on
/// every platform.
fn shapes_for(types: &Types, indices: impl IntoIterator<Item = TypeIndex>) -> Vec<(&str, u64)> {
    use std::fmt::Write as _;

    fn field_types(out: &mut String, types: &Types, fields: &[Field]) {
        for field in fields {
            write!(out, "{}:", field.name).expect("a string takes any text");
            ty(out, types, &field.ty);
            out.push(',');
        }
    }
    fn ty(out: &mut String, types: &Types, of: &Type) {
        match of {
            Type::Option(inner) | Type::List(inner) | Type::Array(inner, _) => {
                let kind = match of {
                    Type::Option(_) => "Option",
                    Type::List(_) => "List",
                    _ => "Array",
                };
                out.push_str(kind);
                out.push('<');
                ty(out, types, inner);
                if let Type::Array(_, len) = of {
                    write!(out, ";{len}").expect("a string takes any text");
                }
                out.push('>');
            }
            Type::Named(index) => out.push_str(&types.info(*index).name),
            leaf => write!(out, "{leaf:?}").expect("a string takes any text"),
        }
    }
    let mut text = String::new();
    indices
        .into_iter()
        .map(|index| {
            let info = types.info(index);
            text.clear();
            match &info.shape {
                Shape::Struct { fields, tuple } => {
                    text.push_str(if *tuple { "tuple(" } else { "struct(" });
                    field_types(&mut text, types, fields);
                }
                Shape::Enum(variants) => {
                    text.push_str("enum(");
                    for variant in variants {
                        let tuple = if variant.tuple { "tuple" } else { "struct" };
                        write!(text, "{} {tuple}(", variant.name).expect("a string takes any text");
                        field_types(&mut text, types, &variant.fields);
                        text.push_str("),");
                    }
                }
                Shape::Opaque => text.push_str("opaque("),
            }
            text.push(')');
            let digest = (text.bytes()).fold(0xcbf2_9ce4_8422_2325_u64, |digest, byte| {
                (digest ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
            });
            (&*info.name, digest)
        })
        .collect()
}

/// A snapshot file as a restored run reads it.
///
/// It holds the checked header, the world and what its run was doing. The world is loaded once
/// the layers have loaded.
pub(crate) struct Snapshot {
    /// Where it came from: a file's path or a lockstep host.
    pub(crate) from: String,
    /// The file's bytes.
    file: Vec<u8>,
    /// Whether a lockstep host or a server sent it. Its world then loads within
    /// [`Budget::another_run`].
    sent: bool,
    /// The layers' names from the bottom up, as its `layers` line gives them.
    layers: String,
    ticks: u64,
    hash: WorldHash,
    /// Each named type's shape digest as its run had it, by name ([`shapes_for`]).
    ///
    /// It is empty for a file written before snapshots held shapes.
    shapes: Vec<(String, u64)>,
    /// What its run's layers added, in order, and the textures it loaded where text named them.
    assets: Vec<String>,
    texture_slots: Option<(u32, u64)>,
    /// The name its run gave each texture it named otherwise than by path, keyed by path.
    ///
    /// The snapshot's values name textures by these names.
    #[cfg(feature = "dev")]
    pub(crate) names: HashMap<Arc<str>, Arc<str>>,
    /// Scripts: a path from the project's root and the text as last applied.
    pub(crate) scripts: Vec<(String, String)>,
    pub(crate) mods: Vec<ModText>,
    /// Whether its world came from a lockstep host or a server, as its `took` line says.
    pub(crate) took: bool,
    /// The game's view's exposure value its run last adapted to, as its `exposure` line says.
    pub(crate) exposure: Option<f32>,
    pub(crate) scenes: Vec<SceneFile>,
    /// The scene files' texts its run kept for scene changes.
    pub(crate) cached: Vec<SceneFile>,
    /// `None` for a snapshot written before snapshots held the open scene.
    pub(crate) open: Option<Open>,
    world: WorldAt,
    #[cfg(feature = "dev")]
    history: Option<Range<usize>>,
    /// The `kept` lines' bytes, read once a local run restores them.
    #[cfg(feature = "dev")]
    kept: Vec<Range<usize>>,
    /// Prefabs: a path from the asset root and the text that made its instances.
    #[cfg(feature = "dev")]
    pub(crate) prefabs: Vec<(String, String)>,
    pub(crate) stopped: bool,
    /// Whether its simulation was paused. A pause lasts across a stop.
    #[cfg(feature = "dev")]
    pub(crate) paused: bool,
    /// The world as edited, if taken while a copy of it played.
    pub(crate) held: Option<Held>,
    /// Each layer's commands queued for the next tick of the world as edited, as a list per layer.
    ///
    /// They are keyed by the layer's name, bottom up.
    #[cfg(feature = "dev")]
    queued: Vec<(String, Text)>,
    /// The type changes `snapshot.changed` warned of, one by one or by their count, kept only for
    /// a world as edited still to load. Only looked up; never iterated.
    ///
    /// The world as edited is restored after the world, with the same types. Keeping these means it
    /// warns only of its own changes. Without one, nothing loads after the world, so nothing is
    /// kept. So a sent snapshot holds no copy of another run's notes, which may be millions,
    /// outside its load's budget.
    warned: Mutex<HashSet<String>>,
}

/// The world as edited that a snapshot holds.
///
/// It holds the ticks, the hash, the texts kept for scene changes that the run's lack or hold
/// otherwise, the scene files as last applied, the open scene (if any) and the line indexes.
pub(crate) struct Held {
    #[cfg(feature = "dev")]
    pub(crate) ticks: u64,
    #[cfg(feature = "dev")]
    hash: WorldHash,
    #[cfg(feature = "dev")]
    pub(crate) cached: Vec<SceneFile>,
    #[cfg(feature = "dev")]
    pub(crate) scenes: Vec<SceneFile>,
    #[cfg(feature = "dev")]
    pub(crate) open: Option<Open>,
    #[cfg(feature = "dev")]
    world: WorldAt,
}

/// Where a snapshot file holds a world.
#[derive(Clone)]
enum WorldAt {
    /// Its bytes ([`World::save_packed`]).
    Packed(Range<usize>),
    /// A version 2 file's text lines ([`World::save_whole`]): the first line's number, from 1,
    /// and the lines' bytes.
    Lines(usize, Range<usize>),
}

/// The lines of `file`, a snapshot file, each with where it is ([`each_line`]).
///
/// Fails, saying why, for a line that isn't UTF-8 or a world cut short.
fn split(file: &[u8]) -> std::result::Result<(Vec<&str>, Vec<Range<usize>>), String> {
    let (mut lines, mut places) = (Vec::new(), Vec::new());
    for line in each_line(file) {
        let (line, place) = line?;
        lines.push(line);
        places.push(place);
    }
    Ok((lines, places))
}

/// Each line of `file`, a snapshot file, with where it is.
///
/// In a file of [`FORMAT`], a `world` line takes the bytes its byte count gives and the line break
/// after them. Its place is theirs. Each line ends at a line break, one before it dropped.
///
/// It ends after a line that fails, saying why: one that isn't UTF-8, or a world cut short.
fn each_line(
    file: &[u8],
) -> impl Iterator<Item = std::result::Result<(&str, Range<usize>), String>> {
    let (mut at, mut number, mut packed) = (0, 0, false);
    std::iter::from_fn(move || {
        if at >= file.len() {
            return None;
        }
        number += 1;
        let start = at;
        let end =
            (file[at..].iter().position(|&byte| byte == b'\n')).map_or(file.len(), |n| at + n);
        let bytes = &file[at..end];
        let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
        let Ok(line) = std::str::from_utf8(bytes) else {
            at = file.len();
            return Some(Err(format!("line {number}: it isn't UTF-8")));
        };
        if number == 1 {
            packed = line == FORMAT;
        }
        let next = end + 1;
        match packed.then(|| world_line(line)).flatten() {
            Some(count) => {
                let bytes = next..next.saturating_add(count);
                if file.get(bytes.end) != Some(&b'\n') {
                    at = file.len();
                    return Some(Err(format!("line {number}: its world is cut short")));
                }
                at = bytes.end + 1;
                Some(Ok((line, bytes)))
            }
            None => {
                at = next;
                Some(Ok((line, start..end)))
            }
        }
    })
}

/// The byte count of `line` if it's a `world` line: `world`, the byte count and the entity count.
fn world_line(line: &str) -> Option<usize> {
    let mut counts = line.strip_prefix("world ")?.split(' ');
    let bytes = counts.next()?.parse().ok()?;
    counts.next()?.parse::<usize>().ok()?;
    counts.next().is_none().then_some(bytes)
}

impl Snapshot {
    /// Reads the snapshot file at `path` for app `app`, checking its header.
    ///
    /// Fails with:
    ///
    /// - `snapshot.file` if it can't be read;
    /// - `snapshot.format` if it isn't a snapshot of this format, is another app's, or is cut short
    ///   (its last line isn't `end`).
    pub(crate) fn read(path: &Path, app: &str) -> Result<Self> {
        let file = fs::read(path).map_err(|error| {
            let message = format!("can't read the snapshot {}", path.display());
            Error::new(codes::SNAPSHOT_FILE, message)
                .with_about(crate::assets::about_file(None, path))
                .with_source(error)
        })?;
        Self::parse(file, path.display().to_string(), app)
    }

    /// Reads snapshot file `file` from `from` for app `app`, checking its header and what follows
    /// its world.
    ///
    /// One of these follows the world:
    ///
    /// - `stopped`, then `end`;
    /// - `edited`, the ticks and hash of the world as edited, its scene files, open scene and
    ///   lines, with no `stopped` or other `edited` after;
    /// - `end`, for a run playing from its start.
    ///
    /// Any of them takes `paused` before `end` if the run was paused. The lines before the world
    /// are read by their shapes, as written, so a line of another shape builds nothing of the rest
    /// ([`read_strings`]).
    ///
    /// Fails with `snapshot.format` like [`read`](Self::read). It also fails for a bad scene file
    /// or open scene line, a line that isn't UTF-8, or anything else after the world.
    pub(crate) fn parse(file: impl Into<Vec<u8>>, from: String, app: &str) -> Result<Self> {
        let file = file.into();
        let refused = |what: String| Error::new(codes::SNAPSHOT_FORMAT, format!("{from}: {what}"));
        let (lines, places) = split(&file).map_err(refused)?;
        let packed = match lines.first() {
            Some(&FORMAT) => true,
            Some(&TEXT_FORMAT) => false,
            _ => {
                return Err(refused(format!(
                    "it isn't a snapshot of this engine's, whose first line is `{FORMAT}`, or \
                     `{TEXT_FORMAT}` for one whose worlds are text"
                )));
            }
        };
        // Where the world from line `at` to line `end` is.
        let world_at = |at: usize, end: usize| {
            if !packed {
                let bytes = match at < end {
                    true => places[at].start..places[end - 1].end,
                    false => places[at].start..places[at].start,
                };
                return Ok(WorldAt::Lines(at + 1, bytes));
            }
            match (lines[at].strip_prefix("world "), end == at + 1) {
                (Some(_), true) => Ok(WorldAt::Packed(places[at].clone())),
                _ => Err(refused(format!(
                    "line {}: a world is `world`, its byte and entity counts, and its bytes",
                    at + 1
                ))),
            }
        };
        if lines.last() != Some(&"end") {
            return Err(refused(
                "it's cut short: its last line isn't `end`".to_owned(),
            ));
        }
        let field = |at: usize, key: &str| {
            let line = lines.get(at).and_then(|line| line.strip_prefix(key));
            let value =
                line.and_then(|line| line.strip_prefix(' ').or((line.is_empty()).then_some("")));
            value.ok_or_else(|| refused(format!("line {}: it isn't `{key} ...`", at + 1)))
        };
        let theirs = field(1, "app")?;
        if theirs != app {
            return Err(refused(format!("it's app `{theirs}`'s, not `{app}`'s")));
        }
        let layers = field(3, "layers")?.to_owned();
        let ticks = field(4, "ticks")?;
        let ticks = ticks
            .parse()
            .map_err(|_| refused(format!("`{ticks}` isn't a number of ticks")))?;
        let hash = field(5, "hash")?;
        let hash =
            world_hash(hash).ok_or_else(|| refused(format!("`{hash}` isn't a world's hash")))?;
        // `gg run`'s alone. A file written before the line has none.
        let unsaved = (lines.get(6)).is_some_and(|line| line.starts_with("unsaved "));
        let mut world = 6 + usize::from(unsaved);
        let mut shapes = Vec::new();
        while let Some(shape) = lines
            .get(world)
            .and_then(|line| line.strip_prefix("shape "))
        {
            let read = (shape.split_once(' '))
                .and_then(|(name, digest)| Some((name, u64::from_str_radix(digest, 16).ok()?)));
            let (name, digest) = read.ok_or_else(|| {
                refused(format!(
                    "line {}: a type's shape is its name and a digest in hex",
                    world + 1
                ))
            })?;
            shapes.push((name.to_owned(), digest));
            world += 1;
        }
        let mut assets = Vec::new();
        let mut texture_slots = None;
        while let Some(added) = lines
            .get(world)
            .and_then(|line| line.strip_prefix("asset "))
        {
            if let Some(slots) = added.strip_prefix("slots ") {
                let read = slots.split_once(' ').and_then(|(count, digest)| {
                    Some((count.parse().ok()?, u64::from_str_radix(digest, 16).ok()?))
                });
                texture_slots = Some(read.ok_or_else(|| {
                    refused(format!(
                        "line {}: texture slots need a count and a digest in hex",
                        world + 1
                    ))
                })?);
            } else {
                assets.push(added.to_owned());
            }
            world += 1;
        }
        #[cfg(feature = "dev")]
        let mut names = HashMap::new();
        while let Some(named) = lines
            .get(world)
            .and_then(|line| line.strip_prefix("named "))
        {
            let parsed = read_named(named).ok_or_else(|| {
                refused(format!(
                    "line {}: a texture's name is a list of it and the path it names",
                    world + 1
                ))
            })?;
            #[cfg(feature = "dev")]
            {
                let (name, path) = parsed;
                names.insert(path, name);
            }
            #[cfg(not(feature = "dev"))]
            let _ = parsed;
            world += 1;
        }
        let mut scripts = Vec::new();
        while let Some(script) = lines
            .get(world)
            .and_then(|line| line.strip_prefix("script "))
        {
            let read = read_strings::<2>(script).map(|[path, text]| (path, text));
            scripts.push(read.ok_or_else(|| {
                refused(format!(
                    "line {}: a script is a list of its path and its text",
                    world + 1
                ))
            })?);
            world += 1;
        }
        let mut mods = Vec::new();
        while let Some(text) = lines.get(world).and_then(|line| line.strip_prefix("mod ")) {
            mods.push(read_mod(text).ok_or_else(|| {
                refused(format!(
                    "line {}: a mod is a list of its manifest's text, then each of its scripts' \
                     path and text",
                    world + 1
                ))
            })?);
            world += 1;
        }
        // A file written before the line had none.
        let took = lines.get(world) == Some(&"took");
        if took {
            world += 1;
        }
        // Likewise, and a file whose view didn't adapt has none.
        let line = lines.get(world).copied().unwrap_or_default();
        let exposure = match line.strip_prefix("exposure ") {
            Some(value) => {
                let value = value.parse::<f32>().ok().filter(|value| value.is_finite());
                let value = value.ok_or_else(|| {
                    refused(format!(
                        "line {}: an exposure is a finite exposure value",
                        world + 1
                    ))
                })?;
                world += 1;
                Some(value)
            }
            None => None,
        };
        // Read local history only after loading its world. A damaged history can't block a restart.
        let history = lines
            .get(world)
            .is_some_and(|line| line.starts_with("history "));
        #[cfg(feature = "dev")]
        let history_bytes =
            history.then(|| places[world].start + "history ".len()..places[world].end);
        world += usize::from(history);
        #[cfg(feature = "dev")]
        let mut kept = Vec::new();
        while (lines.get(world)).is_some_and(|line| line.starts_with("kept ")) {
            #[cfg(feature = "dev")]
            kept.push(places[world].start + "kept ".len()..places[world].end);
            world += 1;
        }
        let mut prefabs = Vec::new();
        while let Some(prefab) = lines
            .get(world)
            .and_then(|line| line.strip_prefix("prefab "))
        {
            let read = read_strings::<2>(prefab).map(|[path, text]| (path, text));
            prefabs.push(read.ok_or_else(|| {
                refused(format!(
                    "line {}: a prefab is a list of its path and its text",
                    world + 1
                ))
            })?);
            world += 1;
        }
        #[cfg(not(feature = "dev"))]
        drop(prefabs);
        // The `kind` scene files from line `at` and the next line's index.
        let read_files = |mut at: usize, kind: &str| {
            let mut scenes = Vec::new();
            while let Some(scene) = lines.get(at).and_then(|line| line.strip_prefix(kind)) {
                let read = read_strings::<3>(scene)
                    .map(|[path, author, text]| SceneFile::new(path.into(), author, text));
                let scene = read.ok_or_else(|| {
                    refused(format!(
                        "line {}: a scene file is a list of its path, its author and its text",
                        at + 1
                    ))
                })?;
                scenes.push(scene);
                at += 1;
            }
            Ok((scenes, at))
        };
        let (cached, world) = read_files(world, "cached ")?;
        // The scene lines from `at`, the open scene's if any, and the next line's index.
        let read_scenes = |at: usize| {
            let (scenes, mut at) = read_files(at, "scene ")?;
            let mut open = None;
            if let Some(line) = lines.get(at).and_then(|line| line.strip_prefix("open ")) {
                open = Some(read_open(line).ok_or_else(|| {
                    refused(format!(
                        "line {}: the open scene is a list of its file's author, or none, and the \
                         IDs it made",
                        at + 1
                    ))
                })?);
                at += 1;
            }
            Ok((scenes, open, at))
        };
        let (scenes, open, world) = read_scenes(world)?;
        // `paused` (last before `end`) if the run was paused, else `end`.
        let mut last = lines.len() - 1;
        let paused = last > world && lines[last - 1] == "paused";
        if paused {
            last -= 1;
        }
        // The `queued` lines, before `paused`.
        #[cfg(feature = "dev")]
        let mut queued = Vec::new();
        while last > world
            && let Some(line) = lines[last - 1].strip_prefix("queued ")
        {
            last -= 1;
            let Some((layer, commands)) = line.split_once(' ').and_then(|(layer, commands)| {
                let from = "queued ".len() + layer.len() + 2;
                let commands = Text::parse(commands, from).ok()?;
                matches!(commands, Text::List(_)).then_some((layer, commands))
            }) else {
                return Err(refused(format!(
                    "line {}: a layer's queued commands are its name and a list of them",
                    last + 1
                )));
            };
            #[cfg(feature = "dev")]
            queued.push((layer.to_owned(), commands));
            #[cfg(not(feature = "dev"))]
            let _ = (layer, commands);
        }
        #[cfg(feature = "dev")]
        queued.reverse();
        // The world's lines end at `end`, `paused`, `stopped` or `edited`. No world line starts
        // with those.
        let tails =
            |line: &str| line == "stopped" || line == "paused" || line.starts_with("edited ");
        let end = (world..=last)
            .find(|&at| at == last || tails(lines[at]))
            .expect("the last is");
        let (mut stopped, mut held) = (false, None);
        if end != last && lines[end] == "paused" {
            let what = format!("line {}: `paused` comes last, before `end`", end + 1);
            return Err(refused(what));
        }
        if lines[end] == "stopped" {
            if end + 1 != last {
                let what = format!(
                    "line {}: `stopped` is followed by `end` alone, or by `paused` and `end`",
                    end + 1
                );
                return Err(refused(what));
            }
            stopped = true;
        } else if let Some(edited) = lines[end].strip_prefix("edited ") {
            let read = edited
                .split_once(' ')
                .and_then(|(ticks, hash)| Some((ticks.parse::<u64>().ok()?, world_hash(hash)?)));
            let (ticks, hash) = read.ok_or_else(|| {
                refused(format!(
                    "line {}: `edited` is followed by the ticks and the hash of the world as \
                     edited",
                    end + 1
                ))
            })?;
            let (cached, first) = read_files(end + 1, "cached ")?;
            let (scenes, open, first) = read_scenes(first)?;
            if let Some(at) = (first..last).find(|&at| tails(lines[at])) {
                return Err(refused(format!(
                    "line {}: a snapshot holds one world as edited, or is stopped, but not both",
                    at + 1
                )));
            }
            let world = world_at(first, last)?;
            #[cfg(feature = "dev")]
            {
                held = Some(Held {
                    ticks,
                    hash,
                    cached,
                    scenes,
                    open,
                    world,
                });
            }
            #[cfg(not(feature = "dev"))]
            {
                let _ = (ticks, hash, cached, scenes, open, world);
                held = Some(Held {});
            }
        }
        let world = world_at(world, end)?;
        Ok(Self {
            from,
            layers,
            ticks,
            hash,
            shapes,
            assets,
            texture_slots,
            #[cfg(feature = "dev")]
            names,
            scripts,
            mods,
            took,
            exposure,
            scenes,
            cached,
            open,
            world,
            stopped,
            #[cfg(feature = "dev")]
            history: history_bytes,
            #[cfg(feature = "dev")]
            kept,
            #[cfg(feature = "dev")]
            prefabs,
            #[cfg(feature = "dev")]
            paused,
            held,
            #[cfg(feature = "dev")]
            queued,
            file,
            sent: false,
            warned: Mutex::default(),
        })
    }

    /// Reads snapshot file `file`, the world a lockstep host or a server sent from `from`, for app
    /// `app`, like [`parse`](Self::parse).
    ///
    /// Its world loads within [`Budget::another_run`]. Before it indexes the lines, it refuses
    /// what this build never sends, and more lines than one sends:
    ///
    /// - `snapshot.format` for version 2, and for an `unsaved`, `history`, `kept`, `prefab`, `queued`,
    ///   `stopped`, `edited` or `paused` line;
    /// - `snapshot.too_large` for more than [`MOST_LINES`] lines, before they're indexed.
    ///
    /// Fails like `parse`, and with `snapshot.too_large` for a scene file's text over
    /// [`MOST_SCENE`] bytes, kept for scene changes or applied.
    pub(crate) fn sent(file: Vec<u8>, from: String, app: &str) -> Result<Self> {
        let refused = |code: Code, what: String| Error::new(code, format!("{from}: {what}"));
        for (number, line) in (1..).zip(each_line(&file)) {
            let (line, _) = line.map_err(|what| refused(codes::SNAPSHOT_FORMAT, what))?;
            if number == 1 && line != FORMAT {
                let what = format!("a world from another run comes as `{FORMAT}`, as bytes");
                return Err(refused(codes::SNAPSHOT_FORMAT, what));
            }
            if number > MOST_LINES {
                let what = format!(
                    "line {number}: a snapshot from another run holds at most {MOST_LINES} lines"
                );
                return Err(refused(gg_world::codes::SNAPSHOT_TOO_LARGE, what));
            }
            let word = line.split_once(' ').map_or(line, |(word, _)| word);
            if matches!(
                word,
                "unsaved"
                    | "history"
                    | "kept"
                    | "prefab"
                    | "queued"
                    | "stopped"
                    | "edited"
                    | "paused"
            ) {
                let what = format!("line {number}: no run sends another a `{word}` line");
                return Err(refused(codes::SNAPSHOT_FORMAT, what));
            }
        }
        let mut snapshot = Self::parse(file, from, app)?;
        if snapshot.texture_slots.is_some() {
            let why = format!(
                "{}: no run sends another an `asset slots` line",
                snapshot.from
            );
            return Err(Error::new(codes::SNAPSHOT_FORMAT, why));
        }
        let mut texts = snapshot.scenes.iter().chain(&snapshot.cached);
        if let Some(scene) = texts.find(|scene| scene.text.len() > MOST_SCENE) {
            return Err(Error::new(
                gg_world::codes::SNAPSHOT_TOO_LARGE,
                format!(
                    "{}: the scene file {}'s text is {} bytes, past the {MOST_SCENE} a run reads \
                     of its own",
                    snapshot.from,
                    scene.author,
                    scene.text.len()
                ),
            ));
        }
        snapshot.sent = true;
        Ok(snapshot)
    }

    /// Whether a lockstep host or a server sent this snapshot.
    pub(crate) fn is_sent(&self) -> bool {
        self.sent
    }

    /// The `asset` lines, in order.
    ///
    /// They hold what its run's layers added and removed, what the run loaded where text named it,
    /// and what the engine added when first asked for. A restored run takes them again before its
    /// world. It skips the lines its own layers noted alike
    /// ([`Context::load_restored`](crate::Context::load_restored)).
    pub(crate) fn added(&self) -> &[String] {
        &self.assets
    }

    /// Repoints each texture, model, font and prefab its run named by ID to its file's current path.
    ///
    /// It repoints an asset only where `catalog` (the restored run's database) holds that ID for
    /// another path, and the old file is gone: a rename whose ID file moved. It rewrites the
    /// `asset` lines (removals too) and the names. So the run loads the asset from the new path,
    /// and the run's own `asset` line, now the snapshot's, keeps what's opaque. An asset whose
    /// file is still in place keeps its path, even if a copy took its ID. A model's images keep
    /// their paths.
    ///
    /// A prefab whose path another was saved at goes by its ID as its path, without a name of its
    /// own. It's repointed, and named, once `catalog` holds that ID for a file again.
    #[cfg(feature = "dev")]
    pub(crate) fn follow(&mut self, catalog: &crate::assets::Catalog) {
        let mut moved = moved(self.names.iter(), catalog);
        let back = self.assets.iter().filter_map(|line| {
            let Again::Load { asset, .. } = again(line)? else {
                return None;
            };
            let id = asset.name();
            let now = catalog.path(id.parse().ok().filter(|_| crate::assets::is_id(id))?)?;
            Some((Arc::from(id), Arc::from(now)))
        });
        let back: Vec<(Arc<str>, Arc<str>)> = back.collect();
        moved.extend(back.iter().cloned());
        if moved.is_empty() {
            return;
        }
        for line in &mut self.assets {
            if let Some(repointed) = repointed(line, &moved) {
                *line = repointed;
            }
        }
        for (path, _) in &mut self.prefabs {
            if let Some(now) = moved.get(&**path) {
                *path = now.to_string();
            }
        }
        let names = self.names.drain().map(|(path, name)| {
            let now = moved.get(&path).cloned().unwrap_or(path);
            (now, name)
        });
        self.names = names
            .chain(back.into_iter().map(|(id, now)| (now, id)))
            .collect();
    }

    /// Each layer's commands queued for the next tick of the world as edited, by its name, bottom
    /// up.
    ///
    /// The commands' entities are those with their IDs in `world`, the world as edited.
    #[cfg(feature = "dev")]
    pub(crate) fn queued<'s>(
        &'s self,
        world: &'s World,
    ) -> impl Iterator<Item = (&'s str, Vec<Value>)> {
        self.queued.iter().map(|(layer, commands)| {
            let commands = match commands.value(world) {
                Value::List(commands) => commands,
                _ => unreachable!("read as a list"),
            };
            (layer.as_str(), commands)
        })
    }

    /// The present named types of `world` whose shapes differ from those its run had
    /// ([`shapes_for`]).
    fn reshaped(&self, world: &World) -> Vec<&str> {
        let now: HashMap<&str, u64> = shapes_for(world.types(), world.present_type_indices(None))
            .into_iter()
            .collect();
        let reshaped = self
            .shapes
            .iter()
            .filter(|(name, shape)| (now.get(name.as_str())).is_some_and(|now| now != shape));
        reshaped.map(|(name, _)| name.as_str()).collect()
    }

    /// Loads the snapshot's world into `world`, replacing its entities
    /// ([`World::load_packed_within`]).
    ///
    /// The layers (`layers`, bottom up) have registered its component types and added its assets.
    ///
    /// - Opaque state comes back if the layers added the snapshot's assets first, in order.
    ///   A local restart can also match game draws by mesh name, shader path and types.
    /// - A texture that its values name by its run's name (as by an ID since changed) comes back
    ///   by that name's path. The hash is checked under the run's names. The run then names the
    ///   texture its own way.
    /// - Each change made to match current types is logged once.
    ///
    /// Returns the ticks the simulation had run. The run goes on from them.
    ///
    /// Fails like `load_packed_within`, past [`Budget::another_run`] for a snapshot sent
    /// ([`sent`](Self::sent)).
    pub(crate) fn restore(&self, world: &mut World, layers: &[&str]) -> Result<u64> {
        self.restore_with(world, layers, false)
    }

    /// Like [`restore`](Self::restore), keeping slots named vacant out of the free list so a
    /// server's joining client mirrors the server's undo-vacant slots from tick 0.
    pub(crate) fn restore_keeping_vacant(&self, world: &mut World, layers: &[&str]) -> Result<u64> {
        self.restore_with(world, layers, true)
    }

    fn restore_with(&self, world: &mut World, layers: &[&str], keep_vacant: bool) -> Result<u64> {
        let path = &self.from;
        if !self.layers.split_whitespace().eq(layers.iter().copied()) {
            // A layer the snapshot lacks, like one an edit added, picks up without attaching.
            let added: Vec<_> = (layers.iter())
                .filter(|layer| !self.layers.split_whitespace().any(|had| had == **layer))
                .collect();
            let (layer, picks, its) = match added.len() {
                1 => ("Layer", "picks", "its"),
                _ => ("Layers", "pick", "their"),
            };
            let unattached = if added.is_empty() {
                String::new()
            } else {
                format!(
                    ". {layer} {} {picks} up from it without attaching: what {its} `attach` \
                     builds shows after a fresh start, such as `gg rebuild --fresh`'s",
                    crate::reflect::list(added)
                )
            };
            warn!(
                code = codes::SNAPSHOT_OTHER_LAYERS.as_str(),
                path = %path,
                "The snapshot is of layers `{}`, from the bottom up, but the app's are `{}`: its \
                 world is restored all the same{unattached}",
                self.layers,
                layers.join(" ")
            );
        }
        self.load(world, &self.world, self.hash, "world", keep_vacant)?;
        let entities = world.entities(None).map_or(0, |entities| entities.len());
        info!(path = %path, ticks = self.ticks, entities, "Restored the world from a snapshot");
        Ok(self.ticks)
    }

    /// Like [`restore`](Self::restore) for the world as edited, into `world`.
    ///
    /// `world` is a copy of the world as the layers loaded it. Does nothing if the snapshot holds
    /// no world as edited.
    ///
    /// Fails like `restore`.
    #[cfg(feature = "dev")]
    pub(crate) fn restore_held(&self, world: &mut World) -> Result<()> {
        let Some(held) = &self.held else {
            return Ok(());
        };
        self.load(world, &held.world, held.hash, "world as edited", false)?;
        let entities = world.entities(None).map_or(0, |entities| entities.len());
        info!(
            path = %self.from,
            ticks = held.ticks,
            entities,
            "Restored the world as edited from a snapshot"
        );
        Ok(())
    }

    /// Whether `world`'s assets start with the snapshot's, in order. Otherwise, how a local game's
    /// draws match them, if they do.
    fn matched(&self, world: &World, keep_vacant: bool) -> (bool, Option<draws::Draws>) {
        let added = world.assets().added();
        let same = self.assets.len() <= added.len()
            && (self.assets.iter())
                .zip(added)
                .all(|(theirs, ours)| *theirs == **ours);
        // Only local games rebind their draws. A server's or peer's world keeps the strict
        // index check, including when restored from a file of a world it sent.
        if same || self.sent || self.took || keep_vacant {
            return (same, None);
        }
        // Extra textures after the original slots don't change any saved handle.
        let same_textures = self.texture_slots.is_some_and(|(count, digest)| {
            count as usize <= world.assets().counts().0
                && draws::texture_slots(world, count) == digest
        });
        let draws = draws::Draws::matched(&self.assets, added, same_textures);
        (same, draws)
    }

    /// Names `world`'s textures as the snapshot's run did, and returns its own assets, to share
    /// again once what the snapshot holds is read.
    #[cfg(feature = "dev")]
    fn share_named(&self, world: &mut World) -> Arc<crate::assets::Assets> {
        let own = Arc::clone(world.shared_assets());
        // By path, because two assets of one file's go by one name.
        let named: HashMap<&str, &str> = (own.named_from((0, 0, 0, 0)))
            .map(|(name, path)| (path, name))
            .collect();
        let alike = named.len() == self.names.len()
            && (self.names.iter()).all(|(path, name)| named.get(&**path) == Some(&&**name));
        if !alike {
            let mut theirs = (*own).clone();
            theirs.rename(&self.names);
            world.share_assets(&Arc::new(theirs));
        }
        own
    }

    /// Loads the world `at` like [`restore`](Self::restore), checking its saved `hash` and calling
    /// it `what` in warnings.
    ///
    /// Fails like [`World::load_packed_within`], or [`World::load_whole_within`] for text. A
    /// snapshot sent loads within [`Budget::another_run`], and the run's own unbounded.
    fn load(
        &self,
        world: &mut World,
        at: &WorldAt,
        hash: WorldHash,
        what: &str,
        keep_vacant: bool,
    ) -> Result<()> {
        let path = &self.from;
        let (same, draws) = self.matched(world, keep_vacant);
        let remap;
        let opaque = match draws {
            Some(draws) => {
                remap = move |draw| draws.restore(draw);
                Opaque::Draws(&remap)
            }
            None => Opaque::from(same),
        };
        // The snapshot's values and hash use its run's texture names. So a run that names the
        // textures otherwise (after an ID file changed) loads by those names, then goes on with
        // its own.
        #[cfg(feature = "dev")]
        let own = self.share_named(world);
        // A world from another run loads within a budget of its own.
        let budget = match self.sent {
            true => Budget::another_run(),
            false => Budget::default(),
        };
        let loaded = match at {
            WorldAt::Packed(bytes) if keep_vacant => {
                world.load_packed_keeping_vacant_within(&self.file[bytes.clone()], same, &budget)
            }
            WorldAt::Packed(bytes) => {
                world.load_packed_within(&self.file[bytes.clone()], opaque, &budget)
            }
            WorldAt::Lines(first, bytes) => {
                let text = std::str::from_utf8(&self.file[bytes.clone()]);
                let text = text.expect("a version 2 file's lines are UTF-8, as it was read");
                let lines = (*first..).zip(text.lines());
                if keep_vacant {
                    world.load_whole_keeping_vacant_within(lines, same, &budget)
                } else {
                    world.load_whole_within(lines, opaque, &budget)
                }
            }
        };
        let restored = loaded.as_ref().ok();
        let restored = restored.map(|changes| world.hash_as_saved(changes));
        // Texts that no load reads until later name assets too: those that cells gone out keep, and
        // those of prefabs that only code spawns.
        let assets = world.assets();
        if assets.watches_names() {
            let cells = world.resource::<CellState>().into_iter();
            let kept = cells.flat_map(|cells| cells.kept.values().flat_map(|kept| &kept.texts));
            let prefabs = assets.prefab_texts().map(|(_, text)| text);
            for text in kept.map(|kept| &*kept.text).chain(prefabs) {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "it finds each asset by its name, which is all it's for"
                )]
                let _ = world.scene_assets(text);
            }
        }
        #[cfg(feature = "dev")]
        world.share_assets(&own);
        let changes = loaded.map_err(|error| {
            let message = format!("{path}: {error:#}");
            Error::new(error.code(), message)
        })?;
        // Each note is short, however long the text it quotes: the load shortened it. The first
        // [`WARNED`] are warned of one by one, and the rest by their count, because a load from
        // another run may note millions. Every change goes in `warned`, counted ones too, so the
        // world as edited shows none of them again.
        let mut warned = self.warned.lock().expect("no thread panics holding it");
        let (mut shown, mut rest, mut values) = (0, 0_u64, 0_u64);
        for (change, count) in changes.iter() {
            if warned.contains(change) {
                continue;
            }
            if self.held.is_some() {
                warned.insert(change.to_owned());
            }
            if shown == WARNED {
                (rest, values) = (rest + 1, values.saturating_add(count));
                continue;
            }
            shown += 1;
            warn!(
                code = gg_world::codes::SNAPSHOT_CHANGED.as_str(),
                path = %path,
                count,
                "The {what} is restored otherwise than it was saved, to match its types as they \
                 are: {change}"
            );
        }
        if rest > 0 {
            warn!(
                code = gg_world::codes::SNAPSHOT_CHANGED.as_str(),
                path = %path,
                changes = rest,
                count = values,
                "The {what} is restored otherwise than it was saved, to match its types as they \
                 are, in {rest} more ways, for {values} values in all"
            );
        }
        drop(warned);
        if changes.redrawn() > 0 {
            info!(
                path = %path,
                nodes = changes.redrawn(),
                "The {what}'s model nodes take their models' draws again, as the layers added \
                 other assets than the snapshot's run did"
            );
        }
        let restored = restored.expect("hashed once loaded");
        if changes.is_empty() && restored != hash {
            let reshaped = self.reshaped(world);
            if reshaped.is_empty() {
                warn!(
                    code = codes::SNAPSHOT_HASH.as_str(),
                    path = %path,
                    "The {what} restored hashes {restored}, where the {what} saved hashed {hash}: \
                     it goes on otherwise than it would have"
                );
            } else {
                info!(
                    path = %path,
                    "The {what} restored hashes otherwise than saved, unchecked: {} changed the \
                     order or types of their fields or variants, by which it digests values",
                    crate::reflect::list(reshaped)
                );
            }
        }
        Ok(())
    }
}

// The tests write snapshots, and only development builds do that.
#[cfg(all(test, feature = "dev"))]
mod tests {
    use super::*;
    use crate::dirs::tests::Scratch;
    use crate::layer::Stack;
    use crate::{Context, Layer, MeshDraw, Sprite, Text, Transform};

    /// [`super::write`] for `world`, with no scripts or mods, as a version 2 file ([`as_text`]).
    fn write(
        world: &World,
        scenes: &[SceneFile],
        open: &Open,
        run: &Run,
        app: &str,
        layers: &[&str],
        ticks: u64,
    ) -> Result<String> {
        let of = Of {
            world,
            scenes,
            cached: &[],
            open,
            scripts: &[],
            mods: &[],
            seen: None,
            took: false,
            sent: false,
            exposure: None,
        };
        let file = super::write(&of, run, app, layers, ticks);
        file.map(|file| as_text(&file, world, run))
    }

    /// [`super::write_paused`] as a version 2 file ([`as_text`]).
    fn write_paused(
        of: &Of,
        run: &Run,
        paused: bool,
        queued: &[(&str, Vec<Value>)],
        app: &str,
        layers: &[&str],
        ticks: u64,
    ) -> Result<String> {
        let file = super::write_paused(
            of,
            run,
            Playback {
                paused,
                queued,
                ..Playback::default()
            },
            app,
            layers,
            ticks,
        );
        file.map(|file| as_text(&file, of.world, run))
    }

    /// `file`, a snapshot of `world` with `run`, as a version 2 file: its worlds as text lines.
    ///
    /// Tests that change a file's lines read it so, and loading it tests version 2's files.
    fn as_text(file: &[u8], world: &World, run: &Run) -> String {
        let held = match run {
            Run::Held { world, .. } => Some(&**world),
            Run::Playing | Run::Stopped => None,
        };
        let mut worlds = [Some(world), held].into_iter().flatten();
        let (lines, _) = split(file).expect("a snapshot's lines");
        let mut text = format!("{TEXT_FORMAT}\n");
        for line in &lines[1..] {
            if line.starts_with("world ") {
                let world = worlds.next().expect("a world per `world` line");
                world.save_whole(&mut text).expect("saved");
            } else {
                text.push_str(line);
                text.push('\n');
            }
        }
        text
    }

    /// A version 3 file reads as the version 2 file of the same worlds, world for world.
    /// `world`'s snapshot file, playing, with no scenes open.
    fn written(world: &World) -> String {
        let none = Open::default();
        write(world, &[], &none, &Run::Playing, "Tested", &[], 0).expect("written")
    }

    #[test]
    fn a_packed_snapshot_restores_as_its_text_does() {
        let mut saved = Context::seeded(1);
        Drawn::<3>.load(&mut saved).expect("loaded");
        let quad = MeshDraw::from_parts(0, 0, false, false, &[]).expect("a draw");
        let world = saved.world_mut();
        // More rows than a chunk holds, a parent, and opaque state.
        for n in 0..5_000 {
            let at = Transform::from_translation(gg_core::math::DVec3::splat(f64::from(n)));
            world.spawn((at, Sprite::default()));
        }
        let parent = world.spawn((Transform::IDENTITY, quad));
        let child = world.spawn((Transform::IDENTITY,));
        world.set_parent(child, Some(parent)).expect("no cycle");
        let held = Run::Held {
            world: Box::new(saved.world().clone()),
            scenes: Vec::new(),
            open: Open::default(),
            ticks: 3,
        };
        let first = saved
            .world()
            .entities(None)
            .expect("all")
            .next()
            .expect("one");
        saved.world_mut().despawn(first).expect("alive");
        let none = Open::default();
        let of = Of {
            world: saved.world(),
            scenes: &[],
            cached: &[],
            open: &none,
            scripts: &[],
            mods: &[],
            seen: None,
            took: false,
            sent: false,
            exposure: None,
        };
        let file = super::write(&of, &held, "Tested", &[], 9).expect("written");
        let text = as_text(&file, saved.world(), &held);
        assert!(
            file.len() < text.len(),
            "{} bytes, against {} as text",
            file.len(),
            text.len()
        );
        let restored = [file, text.into_bytes()].map(|file| {
            let snapshot = Snapshot::parse(file, "a test".to_owned(), "Tested").expect("read");
            let mut world = Context::seeded(2);
            Drawn::<3>.load(&mut world).expect("loaded");
            snapshot.restore(world.world_mut(), &[]).expect("restored");
            let mut held = world.world().clone();
            snapshot.restore_held(&mut held).expect("restored");
            let mut texts = [String::new(), String::new()];
            world.world().save_whole(&mut texts[0]).expect("saved");
            held.save_whole(&mut texts[1]).expect("saved");
            (world.world().hash(), held.hash(), texts)
        });
        assert_eq!(restored[0], restored[1]);
        assert_eq!(restored[0].0, saved.world().hash());
    }

    fn loads(snapshot: &Snapshot) -> Vec<Asset<&str>> {
        let taken = snapshot.added().iter().filter_map(|line| again(line));
        let loads = taken.filter_map(|again| match again {
            Again::Load { asset, .. } => Some(asset),
            _ => None,
        });
        loads.collect()
    }

    /// `asset` lines give what a restore takes again.
    ///
    /// - A texture's, model's, font's or prefab's line gives its path, spaces included, and
    ///   whether text named it (`named ` prefix). A model's line gives it with any types.
    /// - A forgotten one's line gives the same, as forgotten.
    /// - A removal gives its index and path. A mesh's removal gives only the index.
    /// - An engine's shader or mesh gives its index and name.
    /// - A mesh's or shader's line gives nothing.
    #[test]
    fn asset_lines_give_what_a_restore_takes_again() {
        use Again::{Engine, Forgotten, Load, RemoveMesh, RemoveModel, RemoveTexture};
        let model = format!(
            "model 3 4 2 assets/a truck.glb {}",
            crate::layer::model_types()
        );
        let named_model = format!("named {model}");
        let lines = [
            (
                "texture 1 1 2 assets/a stone.png",
                Some(Load {
                    asset: Asset::Texture("assets/a stone.png"),
                    named: false,
                }),
            ),
            (
                "named texture 1 1 2 assets/a stone.png",
                Some(Load {
                    asset: Asset::Texture("assets/a stone.png"),
                    named: true,
                }),
            ),
            (
                model.as_str(),
                Some(Load {
                    asset: Asset::Model("assets/a truck.glb"),
                    named: false,
                }),
            ),
            (
                named_model.as_str(),
                Some(Load {
                    asset: Asset::Model("assets/a truck.glb"),
                    named: true,
                }),
            ),
            (
                "model 3 4 2 m.glb gg::Vertex 48 gg::Params 64",
                Some(Load {
                    asset: Asset::Model("m.glb"),
                    named: false,
                }),
            ),
            (
                "font 3 4 5 fonts/a title.ttf",
                Some(Load {
                    asset: Asset::Font("fonts/a title.ttf"),
                    named: false,
                }),
            ),
            (
                "named font 3 4 5 fonts/a title.ttf",
                Some(Load {
                    asset: Asset::Font("fonts/a title.ttf"),
                    named: true,
                }),
            ),
            (
                "named prefab 1 1 1 prefabs/a tree.prefab",
                Some(Load {
                    asset: Asset::Prefab("prefabs/a tree.prefab"),
                    named: true,
                }),
            ),
            ("mesh 2 1 1 floor game::Corner 20", None),
            ("named mesh 2 1 1 floor game::Corner 20", None),
            ("shader 1 2 1 shaders/a.slang game::V 12 () 0 Opaque", None),
            ("named removed texture 2 assets/a stone.png", None),
            ("named engine shader 2 model masked", None),
            (
                "removed texture 2 assets/a stone.png",
                Some(RemoveTexture(2, "assets/a stone.png")),
            ),
            (
                "removed model 0 assets/a truck.glb",
                Some(RemoveModel(0, "assets/a truck.glb")),
            ),
            (
                "forgotten named texture 1 1 2 assets/a stone.png",
                Some(Forgotten {
                    asset: Asset::Texture("assets/a stone.png"),
                    named: true,
                }),
            ),
            ("forgotten removed mesh 3", None),
            ("removed mesh 3", Some(RemoveMesh(3))),
            ("removed mesh 3 floor", None),
            ("removed texture two a.png", None),
            ("removed shader 1", None),
            (
                "engine shader 2 model masked",
                Some(Engine {
                    mesh: false,
                    index: 2,
                    name: "model masked",
                }),
            ),
            (
                "engine mesh 1 grid",
                Some(Engine {
                    mesh: true,
                    index: 1,
                    name: "grid",
                }),
            ),
            ("engine shader five text", None),
            ("engine texture 1 white", None),
        ];
        for (line, taken) in lines {
            assert_eq!(again(line), taken, "{line}");
        }
    }

    /// A snapshot read back restores its world, ticks, scripts, mods, scene files and open scene.
    ///
    /// A snapshot written before snapshots held the open scene holds none. Refused: another app's
    /// or format's, a cut-short one, and one with a bad open scene, script or mod line.
    #[test]
    fn a_snapshot_restores_the_world_it_was_taken_of() {
        let mut saved = Context::seeded(1);
        let world = saved.world_mut();
        let made = world.spawn((Transform::IDENTITY, Sprite::default()));
        // A path and a text that need escapes.
        let scene = SceneFile::new(
            "scenes/a \"grid\".ron".into(),
            "scenes/grid.ron".to_owned(),
            "(entities: {\n})\n".to_owned(),
        );
        let scenes = [scene];
        // Edited since saved, which the restored run's status says.
        let open = Open {
            author: Some("scenes/grid.ron".to_owned()),
            made: vec![saved.world().id(made).expect("alive")],
            edited: true,
        };
        let scripts = [(
            "scripts/a \"spin\".luau".to_owned(),
            "return gg.declare(\"Spin\", {})\n".to_owned(),
        )];
        let mods = [ModText {
            manifest: "(name: \"a \\\"mod\\\"\")\n".to_owned(),
            files: vec![("a.luau".to_owned(), "return 1\n".to_owned())],
        }];
        let of = Of {
            world: saved.world(),
            scenes: &scenes,
            cached: &scenes,
            open: &open,
            scripts: &scripts,
            mods: &mods,
            seen: None,
            took: false,
            sent: false,
            exposure: None,
        };
        let text = write_paused(&of, &Run::Playing, false, &[], "Tested", &["Tester"], 77);
        let text = text.expect("written");
        let thread = std::thread::current().id();
        let dir = Scratch::new(&format!("snapshot-{thread:?}"));
        fs::create_dir_all(&dir.0).expect("a directory");
        let path = dir.0.join("tested.snapshot");
        save(&path, text.as_bytes()).expect("saved");
        let snapshot = Snapshot::read(&path, "Tested").expect("read");
        assert_eq!(
            (&snapshot.scripts[..], &snapshot.scenes[..], &snapshot.open),
            (&scripts[..], &scenes[..], &Some(open))
        );
        assert_eq!(snapshot.mods, mods);
        let mod_line = text.lines().find(|line| line.starts_with("mod "));
        let mod_line = format!("{}\n", mod_line.expect("a mod line"));
        // A script's path without its text.
        let textless = "mod List([String(\"(name: \\\"a\\\")\"), String(\"a.luau\")])\n";
        let script_line = text.lines().find(|line| line.starts_with("script "));
        let script_line = format!("{}\n", script_line.expect("a script line"));
        let pathless = "script List([String(\"scripts/spin.luau\")])\n";
        let open_line = text.lines().find(|line| line.starts_with("open "));
        let open_line = format!("{}\n", open_line.expect("an open line"));
        let older = text.replace(&open_line, "");
        let older = Snapshot::parse(older, "older".to_owned(), "Tested").expect("read");
        assert_eq!(older.open, None);
        let mut restored = Context::seeded(2);
        let ticks = snapshot.restore(restored.world_mut(), &["Tester"]);
        assert_eq!(ticks.expect("restored"), 77);
        assert_eq!(restored.world().hash(), saved.world().hash());
        let refused = Snapshot::read(&path, "Other")
            .err()
            .map(|error| error.code().to_string());
        assert_eq!(refused.as_deref(), Some("snapshot.format"));
        for broken in [
            text.replace(TEXT_FORMAT, "gg-snapshot 0"),
            text.replace("\nend\n", "\n"),
            text.replace(&open_line, "open List([None])\n"),
            text.replace(&open_line, "open List([None, List([String(\"nope\")])])\n"),
            text.replace(
                &open_line,
                "open List([None, List([]), String(\"edited\")])\n",
            ),
            text.replace(&script_line, pathless),
            text.replace(&mod_line, textless),
        ] {
            save(&path, broken.as_bytes()).expect("saved");
            let refused = Snapshot::read(&path, "Tested")
                .err()
                .map(|error| error.code().to_string());
            assert_eq!(refused.as_deref(), Some("snapshot.format"), "{broken}");
        }
        let missing = Snapshot::read(&dir.0.join("none.snapshot"), "Tested");
        assert_eq!(
            missing
                .err()
                .map(|error| error.code().to_string())
                .as_deref(),
            Some("snapshot.file")
        );
    }

    /// A snapshot of a world that came from another run says so on a `took` line, after its mods.
    ///
    /// A snapshot without the line, as written before snapshots held it, reads as a world of its
    /// own run's. All else reads alike either way, packed or as text.
    #[test]
    fn a_snapshot_says_whether_its_world_came_from_another_run() {
        let saved = Context::seeded(1);
        let (author, text) = ("scenes/a.ron".to_owned(), "(entities: {\n})\n".to_owned());
        let scenes = [SceneFile::new("/game/scenes/a.ron".into(), author, text)];
        let mods = [ModText {
            manifest: "(name: \"rainbow\")\n".to_owned(),
            files: vec![("a.luau".to_owned(), "return 1\n".to_owned())],
        }];
        let none = Open::default();
        let of = |took| Of {
            world: saved.world(),
            scenes: &scenes,
            cached: &scenes,
            open: &none,
            scripts: &[],
            mods: &mods,
            seen: None,
            took,
            sent: false,
            exposure: None,
        };
        let written = |took| {
            let text = write_paused(&of(took), &Run::Playing, false, &[], "Tested", &[], 3);
            text.expect("written")
        };
        let (took, own) = (written(true), written(false));
        let lines: Vec<&str> = took.lines().collect();
        let at = lines.iter().position(|line| line.starts_with("mod "));
        assert_eq!(lines[at.expect("a mod line") + 1], "took");
        let untaken = took.replace("\ntook\n", "\n");
        assert_eq!(untaken, own, "the line alone differs");
        let read = |text| Snapshot::parse(text, "a test".to_owned(), "Tested").expect("read");
        let packed = super::write(&of(true), &Run::Playing, "Tested", &[], 3).expect("written");
        let (took, own) = (read(took.into_bytes()), read(own.into_bytes()));
        let packed = read(packed);
        assert_eq!([took.took, packed.took, own.took], [true, true, false]);
        for snapshot in [&took, &packed] {
            assert_eq!(snapshot.mods, own.mods);
            let files = (&snapshot.scenes, &snapshot.cached);
            assert_eq!(files, (&own.scenes, &own.cached));
        }
    }

    /// A snapshot keeps the game's view's adapted exposure on an `exposure` line, after `took`.
    ///
    /// A snapshot without the line, of a view that didn't adapt or written before snapshots held
    /// it, reads as none. A line whose value isn't a finite number is refused.
    #[test]
    fn a_snapshot_keeps_its_views_adapted_exposure() {
        let saved = Context::seeded(1);
        let none = Open::default();
        let of = |exposure| Of {
            world: saved.world(),
            scenes: &[],
            cached: &[],
            open: &none,
            scripts: &[],
            mods: &[],
            seen: None,
            took: true,
            sent: false,
            exposure,
        };
        let written = |exposure| {
            let text = write_paused(&of(exposure), &Run::Playing, false, &[], "Tested", &[], 3);
            text.expect("written")
        };
        let (adapted, unadapted) = (written(Some(11.25)), written(None));
        let lines: Vec<&str> = adapted.lines().collect();
        let at = lines.iter().position(|&line| line == "took");
        assert_eq!(lines[at.expect("a took line") + 1], "exposure 11.25");
        let without = adapted.replace("\nexposure 11.25\n", "\n");
        assert_eq!(without, unadapted, "the line alone differs");
        let read = |text: Vec<u8>| Snapshot::parse(text, "a test".to_owned(), "Tested");
        let packed = super::write(&of(Some(11.25)), &Run::Playing, "Tested", &[], 3);
        let packed = read(packed.expect("written")).expect("read");
        assert_eq!(packed.exposure, Some(11.25));
        let text = read(adapted.clone().into_bytes()).expect("read");
        assert_eq!(text.exposure, Some(11.25));
        let unadapted = read(unadapted.into_bytes()).expect("read");
        assert_eq!(unadapted.exposure, None);
        let broken = adapted.replace("exposure 11.25", "exposure inf");
        let refused = read(broken.into_bytes()).err();
        let refused = refused.map(|error| error.code().to_string());
        assert_eq!(refused.as_deref(), Some("snapshot.format"));
    }

    /// The open scene of a file with a non-Unicode path (left out) is written untitled.
    ///
    /// The untitled scene owns what the file's text holds as well as what it made.
    #[cfg(any(windows, unix))]
    #[test]
    fn the_open_scene_of_a_file_left_out_is_written_untitled() {
        // A path that isn't Unicode, like one on disk may be.
        #[cfg(windows)]
        let path = {
            use std::os::windows::ffi::OsStringExt;
            std::ffi::OsString::from_wide(&[0x61, 0xD800, 0x2E, 0x72, 0x6F, 0x6E])
        };
        #[cfg(unix)]
        let path = {
            use std::os::unix::ffi::OsStringExt;
            std::ffi::OsString::from_vec(b"a\xFF.ron".to_vec())
        };
        let mut world = World::seeded(1);
        let [a, b] = [0, 1].map(|_| world.spawn(Transform::IDENTITY));
        let text = world.save_scene(&[a]).expect("saved");
        let [a, b] = [a, b].map(|entity| world.id(entity).expect("alive"));
        let scenes = [SceneFile::new(path.into(), "scenes/a.ron".to_owned(), text)];
        let open = Open {
            author: Some("scenes/a.ron".to_owned()),
            made: vec![b],
            edited: false,
        };
        let text = write(&world, &scenes, &open, &Run::Playing, "Tested", &[], 0);
        let snapshot = Snapshot::parse(text.expect("written"), "left".to_owned(), "Tested");
        let snapshot = snapshot.expect("read");
        assert!(snapshot.scenes.is_empty());
        let mut made = vec![a, b];
        made.sort_unstable();
        assert_eq!(
            snapshot.open,
            Some(Open {
                author: None,
                made,
                edited: false
            })
        );
    }

    /// A snapshot keeps what its run was doing.
    ///
    /// - A snapshot taken while a copy of the world as edited played holds that world too. That
    ///   world comes back at its ticks with its scene files. A type change both worlds share warns
    ///   once.
    /// - A stopped snapshot says so, and holds only the run's world.
    /// - A snapshot playing from its start says neither.
    ///
    /// A stopped snapshot holding a world as edited is refused, and so is one with a broken
    /// `stopped` or `edited` line.
    #[test]
    fn a_snapshot_keeps_what_its_run_was_doing() {
        let mut edited = Context::seeded(1);
        edited
            .world_mut()
            .spawn((Transform::IDENTITY, Sprite::default()));
        let mut copy = edited.world().clone();
        copy.spawn(Transform::IDENTITY);
        let scene = |author: &str| {
            let path = format!("scenes/{author}.ron");
            SceneFile::new(
                path.into(),
                author.to_owned(),
                "(entities: {\n})\n".to_owned(),
            )
        };
        // Only the open scene of the world as edited is flagged edited. The copy's line is as it
        // was before the flag existed.
        let open = |author: &str| Open {
            author: Some(author.to_owned()),
            made: Vec::new(),
            edited: author == "edited",
        };
        let run = Run::Held {
            world: Box::new(edited.world().clone()),
            scenes: vec![scene("edited")],
            open: open("edited"),
            ticks: 40,
        };
        let (scenes, opened) = ([scene("copy")], open("copy"));
        let text = write(&copy, &scenes, &opened, &run, "Tested", &["Tester"], 77);
        let held_text = text.expect("written");
        let snapshot = Snapshot::parse(held_text.clone(), "held".to_owned(), "Tested");
        let snapshot = snapshot.expect("read");
        assert!(!snapshot.stopped);
        assert_eq!(snapshot.scenes, [scene("copy")]);
        assert_eq!(snapshot.open, Some(open("copy")));
        let held = snapshot.held.as_ref().expect("the world as edited");
        assert_eq!((held.ticks, &held.scenes[..]), (40, &[scene("edited")][..]));
        assert_eq!(held.open, Some(open("edited")));
        let [mut running, mut kept] = [2, 3].map(Context::seeded);
        let ticks = snapshot.restore(running.world_mut(), &["Tester"]);
        assert_eq!(ticks.expect("restored"), 77);
        snapshot.restore_held(kept.world_mut()).expect("restored");
        assert_eq!(running.world().hash(), copy.hash());
        assert_eq!(kept.world().hash(), edited.world().hash());
        // Saved before a rebuild added a field to both worlds' sprites.
        let older = held_text.replace("(\"texture\", None), ", "");
        assert_ne!(older, held_text);
        let snapshot = Snapshot::parse(older, "older".to_owned(), "Tested").expect("read");
        let logged = crate::testing::logged();
        let [mut running, mut kept] = [5, 6].map(Context::seeded);
        (snapshot.restore(running.world_mut(), &["Tester"])).expect("restored");
        snapshot.restore_held(kept.world_mut()).expect("restored");
        let codes: Vec<String> = logged.codes.try_iter().collect();
        let changed = codes.iter().filter(|&code| code == "snapshot.changed");
        assert_eq!(changed.count(), 1, "{codes:?}");
        let none = Open::default();
        let stopped_text = write(&copy, &[], &none, &Run::Stopped, "Tested", &[], 0);
        let stopped_text = stopped_text.expect("written");
        let snapshot = Snapshot::parse(stopped_text.clone(), "stopped".to_owned(), "Tested");
        let snapshot = snapshot.expect("read");
        assert!(snapshot.stopped && snapshot.held.is_none());
        let mut running = Context::seeded(4);
        snapshot
            .restore(running.world_mut(), &[])
            .expect("restored");
        assert_eq!(running.world().hash(), copy.hash());
        let playing = write(&copy, &[], &none, &Run::Playing, "Tested", &[], 0).expect("written");
        let snapshot = Snapshot::parse(playing, "playing".to_owned(), "Tested").expect("read");
        assert!(!snapshot.stopped && snapshot.held.is_none());
        for broken in [
            held_text.replace("\nend\n", "\nstopped\nend\n"),
            stopped_text.replace("stopped\nend\n", "stopped\nedited 0 0 0\nend\n"),
            held_text.replace("edited 40 ", "edited forty "),
        ] {
            let refused = Snapshot::parse(broken.clone(), "broken".to_owned(), "Tested");
            let refused = refused.err().map(|error| error.code().to_string());
            assert_eq!(refused.as_deref(), Some("snapshot.format"), "{broken}");
        }
    }

    /// A paused run's snapshot says so, whatever else it was doing. An unpaused one says
    /// nothing, like snapshots before pauses were kept.
    #[test]
    fn a_snapshot_keeps_whether_its_run_was_paused() {
        let mut world = World::seeded(1);
        world.spawn(Transform::IDENTITY);
        let none = Open::default();
        let of = Of {
            world: &world,
            scenes: &[],
            cached: &[],
            open: &none,
            scripts: &[],
            mods: &[],
            seen: None,
            took: false,
            sent: false,
            exposure: None,
        };
        let held = Run::Held {
            world: Box::new(world.clone()),
            scenes: Vec::new(),
            open: Open::default(),
            ticks: 3,
        };
        let mut kept = Vec::new();
        for run in [Run::Playing, Run::Stopped, held] {
            for paused in [false, true] {
                let text = write_paused(&of, &run, paused, &[], "Tested", &[], 5).expect("written");
                assert_eq!(text.contains("\npaused\n"), paused);
                let snapshot = Snapshot::parse(text, "paused".to_owned(), "Tested");
                let snapshot = snapshot.expect("read");
                let mut restored = Context::seeded(2);
                snapshot
                    .restore(restored.world_mut(), &[])
                    .expect("restored");
                assert_eq!(restored.world().hash(), world.hash());
                kept.push((snapshot.paused, snapshot.stopped, snapshot.held.is_some()));
            }
        }
        assert_eq!(
            kept,
            [
                (false, false, false),
                (true, false, false),
                (false, true, false),
                (true, true, false),
                (false, false, true),
                (true, false, true),
            ]
        );
        let stopped =
            write_paused(&of, &Run::Stopped, true, &[], "Tested", &[], 5).expect("written");
        let broken = stopped.replace("stopped\npaused\n", "paused\nstopped\n");
        let refused = Snapshot::parse(broken, "broken".to_owned(), "Tested");
        let refused = refused.err().map(|error| error.code().to_string());
        assert_eq!(refused.as_deref(), Some("snapshot.format"));
    }

    /// A stopped run's snapshot, and one holding a world as edited, keep each layer's queued
    /// commands.
    ///
    /// The commands are those queued for that world's next tick. They come before `paused`, with
    /// their entities by ID. A layer with no commands writes no line. A line that isn't a layer's
    /// name and a list is refused.
    #[test]
    fn queued_commands_come_back_with_the_world_as_edited() {
        let mut world = World::seeded(1);
        let hero = world.spawn(Transform::IDENTITY);
        let none = Open::default();
        let of = Of {
            world: &world,
            scenes: &[],
            cached: &[],
            open: &none,
            scripts: &[],
            mods: &[],
            seen: None,
            took: false,
            sent: false,
            exposure: None,
        };
        let commands = vec![Value::UInt(7), Value::Entity(hero)];
        let queued = [("Keeper", commands.clone()), ("Idle", Vec::new())];
        let held = || Run::Held {
            world: Box::new(world.clone()),
            scenes: Vec::new(),
            open: Open::default(),
            ticks: 3,
        };
        for (run, paused) in [(Run::Stopped, false), (held(), true)] {
            let text = write_paused(&of, &run, paused, &queued, "Tested", &[], 5);
            let text = text.expect("written");
            let id = world.id(hero).expect("alive");
            let line = format!("queued Keeper List([UInt(7), Entity(\"{id}\")])\n");
            let after = if paused { "paused\nend\n" } else { "end\n" };
            assert!(text.ends_with(&format!("{line}{after}")), "{text}");
            assert!(!text.contains("queued Idle"), "{text}");
            let snapshot = Snapshot::parse(text.clone(), "queued".to_owned(), "Tested");
            let snapshot = snapshot.expect("read");
            let read: Vec<_> = snapshot.queued(&world).collect();
            assert_eq!(read, [("Keeper", commands.clone())]);
            assert_eq!(snapshot.paused, paused);
            let mut restored = Context::seeded(2);
            (snapshot.restore(restored.world_mut(), &[])).expect("restored");
            assert_eq!(restored.world().hash(), world.hash());
            let broken = text.replace(&line, "queued Keeper UInt(7)\n");
            let refused = Snapshot::parse(broken, "broken".to_owned(), "Tested");
            let refused = refused.err().map(|error| error.code().to_string());
            assert_eq!(refused.as_deref(), Some("snapshot.format"));
        }
    }

    /// A snapshot from a host or server holds only what another run sends: version 3, playing, in
    /// at most [`MOST_LINES`] lines, its scene files' texts at most [`MOST_SCENE`] bytes. Its world
    /// loads within a world from another run's budget.
    #[test]
    fn a_sent_snapshot_holds_only_what_another_run_sends() {
        let mut world = World::seeded(1);
        world.spawn(Transform::IDENTITY);
        let none = Open::default();
        let of = Of {
            world: &world,
            scenes: &[],
            cached: &[],
            open: &none,
            scripts: &[],
            mods: &[],
            seen: None,
            took: false,
            sent: false,
            exposure: None,
        };
        let sent = |file: Vec<u8>| Snapshot::sent(file, "the host".to_owned(), "Tested");
        let playing = super::write(&of, &Run::Playing, "Tested", &[], 5).expect("written");
        let snapshot = sent(playing.clone()).expect("read");
        let mut restored = Context::seeded(2);
        (snapshot.restore(restored.world_mut(), &[])).expect("restored");
        assert_eq!(restored.world().hash(), world.hash());
        let held = Run::Held {
            world: Box::new(world.clone()),
            scenes: Vec::new(),
            open: Open::default(),
            ticks: 3,
        };
        let queued = [("Keeper", vec![Value::UInt(7)])];
        for file in [
            as_text(&playing, &world, &Run::Playing).into_bytes(),
            super::write(&of, &Run::Stopped, "Tested", &[], 5).expect("written"),
            super::write(&of, &held, "Tested", &[], 5).expect("written"),
            super::write_paused(
                &of,
                &Run::Playing,
                Playback {
                    paused: true,
                    ..Playback::default()
                },
                "Tested",
                &[],
                5,
            )
            .expect("written"),
            super::write_paused(
                &of,
                &Run::Playing,
                Playback {
                    queued: &queued,
                    ..Playback::default()
                },
                "Tested",
                &[],
                5,
            )
            .expect("written"),
            super::write_paused(
                &of,
                &Run::Playing,
                Playback {
                    unsaved: Some(false),
                    ..Playback::default()
                },
                "Tested",
                &[],
                5,
            )
            .expect("written"),
        ] {
            let text = String::from_utf8_lossy(&file).into_owned();
            Snapshot::parse(file.clone(), "a file".to_owned(), "Tested").expect("read");
            let refused = sent(file).err().map(|error| error.code().to_string());
            assert_eq!(refused.as_deref(), Some("snapshot.format"), "{text}");
        }
        // Lines past the most are refused before they're indexed, 32 bytes a line.
        let mut file = format!("{FORMAT}\n").into_bytes();
        file.resize(file.len() + MOST_LINES, b'\n');
        let (allocated, refused) = crate::allocations::bytes(|| sent(file));
        let error = refused.err().expect("refused");
        assert_eq!(error.code(), "snapshot.too_large", "{error}");
        assert!(allocated < 1 << 20, "{allocated} bytes");
        // A scene file's text past the most, kept for scene changes or applied.
        let long = [SceneFile::new(
            "scenes/a.ron".into(),
            "scenes/a.ron".to_owned(),
            "x".repeat(MOST_SCENE + 1),
        )];
        for (cached, scenes) in [(&long[..], &[][..]), (&[][..], &long[..])] {
            let of = Of {
                cached,
                scenes,
                ..of
            };
            let file = super::write(&of, &Run::Playing, "Tested", &[], 5).expect("written");
            let refused = sent(file).err().map(|error| error.code().to_string());
            assert_eq!(refused.as_deref(), Some("snapshot.too_large"));
        }
    }

    /// A component that takes 512 KiB in place.
    #[derive(Clone, crate::Component)]
    struct Big {
        data: [u64; 1 << 16],
    }

    /// A sent snapshot's world loads within 4 GiB past its bytes.
    ///
    /// Rows of [`Big`] whose room would take more are refused before any row is made. Fewer rows go
    /// on to be read, and are refused for their empty chunk. So is a file's world, which loads
    /// unbounded.
    #[test]
    fn a_sent_world_loads_within_4_gib() {
        let world = World::seeded(1);
        let none = Open::default();
        let of = Of {
            world: &world,
            scenes: &[],
            cached: &[],
            open: &none,
            scripts: &[],
            mods: &[],
            seen: None,
            took: false,
            sent: false,
            exposure: None,
        };
        let written = super::write(&of, &Run::Playing, "Tested", &[], 0).expect("written");
        let at = (written.windows(7).position(|line| line == b"\nworld ")).expect("a world line");
        let varint = |bytes: &mut Vec<u8>, mut n: u64| {
            while n >= 0x80 {
                bytes.push(n as u8 | 0x80);
                n >>= 7;
            }
            bytes.push(n as u8);
        };
        // The file, its world `rows` rows of `Big` whose chunk is empty.
        let file = |rows: u64| {
            let mut bytes = vec![1];
            bytes.extend_from_slice(&1u64.to_le_bytes());
            varint(&mut bytes, rows);
            bytes.extend_from_slice(&[0, 0, 0, 1, 3]);
            bytes.extend_from_slice(b"Big");
            bytes.extend_from_slice(&[0, 1, 4]);
            bytes.extend_from_slice(b"data");
            bytes.extend_from_slice(&[17, 1, 64, 0]);
            varint(&mut bytes, 1 << 16);
            bytes.extend_from_slice(&[1, 1, 3]);
            bytes.extend_from_slice(b"Big");
            bytes.extend_from_slice(&[18, 0]);
            varint(&mut bytes, rows);
            for slot in 0..rows {
                varint(&mut bytes, slot);
            }
            for id in 1..=rows {
                bytes.extend_from_slice(&id.to_le_bytes());
            }
            bytes.extend_from_slice(&[1, 0, 0, 0, 0]);
            let mut file = written[..=at].to_vec();
            file.extend_from_slice(format!("world {} {rows}\n", bytes.len()).as_bytes());
            file.extend_from_slice(&bytes);
            file.extend_from_slice(b"\nend\n");
            file
        };
        let restored = |snapshot: Result<Snapshot>| {
            let mut restored = Context::seeded(2);
            restored.world_mut().register::<Big>().expect("registered");
            let before = (restored.world().serial(), restored.world().hash());
            let error = snapshot.and_then(|snapshot| snapshot.restore(restored.world_mut(), &[]));
            let after = (restored.world().serial(), restored.world().hash());
            assert!(after == before, "unchanged");
            error.err().map(|error| error.code().to_string())
        };
        // Each row is charged 1.5 MiB: its room, its chunk's, and room to double. So 3,000 rows
        // pass 4 GiB, and 2,000 don't.
        let sent = |rows| Snapshot::sent(file(rows), "the host".to_owned(), "Tested");
        assert_eq!(restored(sent(3000)).as_deref(), Some("snapshot.too_large"));
        assert_eq!(restored(sent(2000)).as_deref(), Some("snapshot.syntax"));
        let read = Snapshot::parse(file(3000), "a file".to_owned(), "Tested");
        assert_eq!(restored(read).as_deref(), Some("snapshot.syntax"));
    }

    /// A component the restoring runs don't register, so their loads note it left out.
    #[derive(Clone, crate::Component)]
    struct Unknown(u32);

    /// A snapshot keeps the changes it warned of only for a world as edited still to load. So a
    /// sent snapshot, which holds none, keeps no copy of another run's notes, which its load's
    /// budget held and which may be millions.
    #[test]
    fn only_a_world_as_edited_still_to_load_keeps_what_was_warned_of() {
        let mut world = World::seeded(1);
        world.spawn(Unknown(7));
        let none = Open::default();
        let of = Of {
            world: &world,
            scenes: &[],
            cached: &[],
            open: &none,
            scripts: &[],
            mods: &[],
            seen: None,
            took: false,
            sent: false,
            exposure: None,
        };
        let held = Run::Held {
            world: Box::new(world.clone()),
            scenes: Vec::new(),
            open: Open::default(),
            ticks: 3,
        };
        let playing = super::write(&of, &Run::Playing, "Tested", &[], 5).expect("written");
        let edited = super::write(&of, &held, "Tested", &[], 5).expect("written");
        let sent = |file| Snapshot::sent(file, "the host".to_owned(), "Tested");
        let read = |file| Snapshot::parse(file, "a file".to_owned(), "Tested");
        for (snapshot, kept) in [
            (sent(playing.clone()), 0),
            (read(playing), 0),
            (read(edited), 1),
        ] {
            let snapshot = snapshot.expect("read");
            let mut restored = Context::seeded(2);
            (snapshot.restore(restored.world_mut(), &[])).expect("restored");
            let warned = snapshot.warned.lock().expect("unpoisoned");
            assert_eq!(warned.len(), kept, "{warned:?}");
        }
    }

    /// A component of one field, which a snapshot's text may give many more.
    #[derive(Clone, crate::Component)]
    struct Fielded {
        z: u32,
    }

    /// A restore warns of its load's first changes one by one, and of the rest by their count.
    ///
    /// Here a world's component gives 100 fields its type lacks, so the load notes 100 changes: 16
    /// warnings, then one of the other 84.
    #[test]
    fn a_restore_warns_of_its_first_changes_and_counts_the_rest() {
        let mut world = World::seeded(1);
        world.spawn(Fielded { z: 7 });
        let text = written(&world);
        let given: String = (0..100)
            .map(|at| format!("(\"f{at:03}\", UInt(0)), "))
            .collect();
        let text = text.replacen("(\"z\", ", &format!("{given}(\"z\", "), 1);
        assert!(text.contains("f099"), "{text}");
        let read = Snapshot::parse(text, "a file".to_owned(), "Tested");
        let snapshot = read.expect("read");
        let mut restored = Context::seeded(2);
        let registered = restored.world_mut().register::<Fielded>();
        registered.expect("registered");
        let logged = crate::testing::logged();
        (snapshot.restore(restored.world_mut(), &[])).expect("restored");
        let codes: Vec<String> = logged.codes.try_iter().collect();
        let changed = codes.iter().filter(|&code| code == "snapshot.changed");
        assert_eq!(changed.count(), 17, "{codes:?}");
    }

    /// The world as edited warns of none of the changes the world's restore warned of, counted
    /// ones included.
    ///
    /// Here both worlds give the same 100 fields their type lacks. The world's restore warns 16
    /// times and counts the other 84, so the world as edited's warns of nothing.
    #[cfg(feature = "dev")]
    #[test]
    fn the_world_as_edited_warns_of_no_change_the_world_counted() {
        let mut world = World::seeded(1);
        world.spawn(Fielded { z: 7 });
        let held = Run::Held {
            world: Box::new(world.clone()),
            scenes: Vec::new(),
            open: Open::default(),
            ticks: 3,
        };
        let none = Open::default();
        let text = write(&world, &[], &none, &held, "Tested", &[], 5).expect("written");
        let given: String = (0..100)
            .map(|at| format!("(\"f{at:03}\", UInt(0)), "))
            .collect();
        let text = text.replace("(\"z\", ", &format!("{given}(\"z\", "));
        assert_eq!(text.matches("f099").count(), 2, "{text}");
        let read = Snapshot::parse(text, "a file".to_owned(), "Tested");
        let snapshot = read.expect("read");
        let mut restored = Context::seeded(2);
        let registered = restored.world_mut().register::<Fielded>();
        registered.expect("registered");
        let logged = crate::testing::logged();
        let changed = || {
            let codes = logged.codes.try_iter();
            codes.filter(|code| code == "snapshot.changed").count()
        };
        (snapshot.restore(restored.world_mut(), &[])).expect("restored");
        assert_eq!(changed(), 17, "the world's");
        let mut edited = restored.world().clone();
        snapshot.restore_held(&mut edited).expect("restored");
        assert_eq!(changed(), 0, "the world as edited's");
    }

    /// A snapshot's header lines are read by their shapes.
    ///
    /// A line of another shape is refused at its first part out of shape, before it's read whole.
    /// The layers line is kept as its text.
    #[test]
    fn a_snapshot_s_header_lines_are_read_by_their_shapes() {
        let mut world = World::seeded(1);
        world.spawn(Transform::IDENTITY);
        let scene = SceneFile::new(
            "scenes/a.ron".into(),
            "scenes/a.ron".to_owned(),
            "(entities: {\n})\n".to_owned(),
        );
        let open = Open {
            author: Some("scenes/a.ron".to_owned()),
            made: vec![EntityId::new(7).expect("an ID")],
            edited: false,
        };
        let scripts = [("scripts/a.luau".to_owned(), "return 1\n".to_owned())];
        let mods = [ModText {
            manifest: "(name: \"a\")\n".to_owned(),
            files: vec![("a.luau".to_owned(), "return 2\n".to_owned())],
        }];
        let of = Of {
            world: &world,
            scenes: std::slice::from_ref(&scene),
            cached: std::slice::from_ref(&scene),
            open: &open,
            scripts: &scripts,
            mods: &mods,
            seen: None,
            took: false,
            sent: false,
            exposure: None,
        };
        let file = super::write(&of, &Run::Playing, "Tested", &["Tester"], 5).expect("written");
        let text = as_text(&file, &world, &Run::Playing);
        let named = "named List([String(\"5f3c9a1e07b2d846\"), String(\"assets/a b.png\")])\n";
        let text = text.replacen("script ", &format!("{named}script "), 1);
        let prefab = "prefab List([String(\"a.prefab\"), String(\"(entities: {})\")])\n";
        let text = text.replacen("cached ", &format!("{prefab}cached "), 1);
        let snapshot = Snapshot::parse(text.clone(), "a file".to_owned(), "Tested").expect("read");
        assert_eq!(
            (&snapshot.scripts[..], &snapshot.mods[..], &snapshot.open),
            (&scripts[..], &mods[..], &Some(open))
        );
        assert_eq!(
            (&snapshot.scenes[..], &snapshot.cached[..]),
            (&[scene.clone()][..], &[scene][..])
        );
        let prefab = ("a.prefab".to_owned(), "(entities: {})".to_owned());
        assert_eq!(snapshot.prefabs, [prefab]);
        let names: Vec<_> = snapshot.names.iter().collect();
        assert_eq!(names.len(), 1);
        assert_eq!(
            (&**names[0].0, &**names[0].1),
            ("assets/a b.png", "5f3c9a1e07b2d846")
        );
        // 100,000 values out of shape would take 4.8 MB as trees.
        let nones = format!("List([{}])", vec!["None"; 100_000].join(", "));
        for kind in [
            "named", "script", "mod", "prefab", "cached", "scene", "open",
        ] {
            let line = text
                .lines()
                .find(|line| line.starts_with(&format!("{kind} ")));
            let line = line.expect("a line of the kind");
            let broken = text.replace(line, &format!("{kind} {nones}"));
            let (allocated, refused) = crate::allocations::bytes(|| {
                Snapshot::parse(broken.into_bytes(), "broken".to_owned(), "Tested")
            });
            let refused = refused.err().map(|error| error.code().to_string());
            assert_eq!(refused.as_deref(), Some("snapshot.format"), "{kind}");
            assert!(allocated < 1 << 20, "{kind}: {allocated} bytes");
        }
        // 100,000 layers would take 4 MB as strings of their own.
        let layers = text.lines().find(|line| line.starts_with("layers "));
        let many = format!("layers {}", vec!["Tester"; 100_000].join(" "));
        let file = text
            .replace(layers.expect("the layers"), &many)
            .into_bytes();
        let (allocated, read) =
            crate::allocations::bytes(|| Snapshot::parse(file, "many layers".to_owned(), "Tested"));
        read.expect("read");
        assert!(allocated < 1 << 20, "{allocated} bytes");
    }

    /// An enum as it was before its variants were reordered.
    #[derive(Clone, Copy, Debug, PartialEq, crate::Component)]
    #[reflect(name = "Mood")]
    enum Mood {
        Calm,
        Angry,
    }

    /// The same enum with its variants reordered. Values name the variants.
    #[derive(Clone, Copy, Debug, PartialEq, crate::Component)]
    #[reflect(name = "Mood")]
    enum Reordered {
        Angry,
        Calm,
    }

    /// A world restored after a type's variants were reordered comes back by the variants' names.
    ///
    /// It hashes otherwise, unwarned, because the type's shape differs, and the hash digests by
    /// shapes. If its values changed instead, it warns `snapshot.hash`. It also warns for a file
    /// written before snapshots held shapes.
    #[test]
    fn a_reordered_enum_restores_unwarned() {
        let mut saved = World::seeded(1);
        let angry = saved.spawn(Mood::Angry);
        let id = saved.id(angry).expect("alive");
        let text = written(&saved);
        assert!(text.contains("\nshape Mood "), "{text}");
        let restored = |text: &str, reordered: bool| {
            let logged = crate::testing::logged();
            let mut world = World::seeded(2);
            let snapshot = Snapshot::parse(text.to_owned(), "mood".to_owned(), "Tested");
            let snapshot = snapshot.expect("read");
            let mood = if reordered {
                world.register::<Reordered>().expect("described");
                snapshot.restore(&mut world, &[]).expect("restored");
                let entity = world.entity(id).expect("restored");
                *world.get::<Reordered>(entity).expect("a mood") == Reordered::Angry
            } else {
                world.register::<Mood>().expect("described");
                snapshot.restore(&mut world, &[]).expect("restored");
                let entity = world.entity(id).expect("restored");
                *world.get::<Mood>(entity).expect("a mood") == Mood::Angry
            };
            let codes: Vec<String> = logged.codes.try_iter().collect();
            (mood, codes.iter().any(|code| code == "snapshot.hash"))
        };
        assert_eq!(restored(&text, false), (true, false), "as saved");
        assert_eq!(restored(&text, true), (true, false), "reordered");
        let calm = text.replace("Variant(\"Angry\"", "Variant(\"Calm\"");
        assert_ne!(calm, text);
        assert!(restored(&calm, false).1, "another value");
        let unshaped: String = (text.lines())
            .filter(|line| !line.starts_with("shape "))
            .map(|line| format!("{line}\n"))
            .collect();
        assert_eq!(
            restored(&unshaped, true),
            (true, true),
            "written before shapes"
        );
    }

    /// Adds a mesh of `N`-float vertices as it loads.
    struct Drawn<const N: usize>;

    impl<const N: usize> Layer for Drawn<N> {
        fn load(&mut self, cx: &mut Context) -> Result<()> {
            cx.add_mesh("tri", &[[0.0f32; N]; 3], &[0, 1, 2])
                .expect("a mesh");
            Ok(())
        }
    }

    /// Adding a mesh and a shader shifts both handles. A repeated shader add takes no new slot.
    #[test]
    fn game_draws_follow_their_assets_across_a_restart() {
        use gg_core::math::Vec4;
        use gg_renderer::Blend;

        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let path = root.join("tests/shaders/flat_color.slang");
        let (spirv, _) = gg_renderer::compile_shader("flat", &path).expect("compiled");
        let load = |cx: &mut Context, extra: bool| {
            cx.add_texture("first", "tests/references/settings_brutal.png")
                .expect("a texture");
            if extra {
                cx.add_texture("extra", "tests/references/settings.png")
                    .expect("a texture");
            }
            let shader = |cx: &mut Context, blend| {
                cx.add_shader_spirv::<[f32; 3], Vec4>("flat", &path, spirv.clone(), blend)
                    .expect("a shader")
            };
            let mesh = |cx: &mut Context, name: &str| {
                cx.add_mesh(name, &[[0.0f32; 3]; 3], &[0, 1, 2])
                    .expect("a mesh")
            };
            if extra {
                mesh(cx, "other");
                shader(cx, Blend::Alpha);
            }
            let tri = mesh(cx, "triangle one");
            let flat = shader(cx, Blend::Opaque);
            shader(cx, Blend::Alpha);
            shader(cx, Blend::Opaque);
            let draw = MeshDraw::new(tri, flat, Vec4::new(0.25, 0.5, 0.75, 1.0));
            (draw, draw.with_mesh(mesh(cx, "triangle two")))
        };
        let mut saved = Context::seeded(1).root(root);
        let (draw, second) = load(&mut saved, false);
        let entity = saved.world_mut().spawn((Transform::IDENTITY, draw));
        let other = saved.world_mut().spawn((Transform::IDENTITY, second));
        let held = Run::Held {
            world: Box::new(saved.world().clone()),
            scenes: vec![],
            open: Open::default(),
            ticks: 1,
        };
        let world = saved.world();
        let of = Of {
            world,
            scenes: &[],
            cached: &[],
            open: &Open::default(),
            scripts: &[],
            mods: &[],
            seen: None,
            took: false,
            sent: false,
            exposure: None,
        };
        let packed = super::write(&of, &held, "Tested", &[], 2).expect("written");
        let text = as_text(&packed, world, &held);
        // The same named textures in other slots make the parameter bytes unsafe to reuse.
        let mut swapped = Context::seeded(2).root(root);
        swapped
            .add_texture("extra", "tests/references/settings.png")
            .expect("a texture");
        load(&mut swapped, true);
        let snapshot = Snapshot::parse(text.clone(), "a test".into(), "Tested").expect("read");
        snapshot
            .restore(swapped.world_mut(), &[])
            .expect("restored");
        assert_eq!(swapped.world().get::<MeshDraw>(entity), None);

        for file in [packed, text.into_bytes()] {
            let snapshot = Snapshot::parse(file, "a test".into(), "Tested").expect("read");
            let mut restored = Context::seeded(2).root(root);
            let (expected, next) = load(&mut restored, true);
            assert_ne!(draw.parts().0, expected.parts().0);
            assert_ne!(draw.parts().1, expected.parts().1);
            let mut edited = restored.world().clone();
            snapshot
                .restore(restored.world_mut(), &[])
                .expect("restored");
            snapshot.restore_held(&mut edited).expect("restored");
            for restored in [restored.world(), &edited] {
                assert_eq!(restored.get::<MeshDraw>(entity), Some(&expected));
                assert_eq!(restored.hash(), world.hash());
            }
            assert!(snapshot.warned.lock().expect("unlocked").is_empty());

            // An ambiguous name loses only its own row's draw, including on packed fallback.
            restored
                .add_mesh("triangle one", &[[0.0f32; 3]; 3], &[0, 1, 2])
                .expect("a mesh");
            snapshot
                .restore(restored.world_mut(), &[])
                .expect("restored");
            assert_eq!(restored.world().get::<MeshDraw>(entity), None);
            assert_eq!(restored.world().get::<MeshDraw>(other), Some(&next));
            assert_eq!(snapshot.warned.lock().expect("unlocked").len(), 1);
        }
        // A world received from another process still requires the same asset order.
        let sent = Of { sent: true, ..of };
        let file = super::write(&sent, &Run::Playing, "Tested", &[], 2).expect("written");
        let snapshot = Snapshot::sent(file, "a peer".into(), "Tested").expect("read");
        let mut peer = Context::seeded(3).root(root);
        load(&mut peer, true);
        snapshot.restore(peer.world_mut(), &[]).expect("restored");
        assert_eq!(peer.world().get::<MeshDraw>(entity), None);
    }

    /// A draw without a game mesh and shader needs the same assets in the same order.
    #[test]
    fn what_is_opaque_comes_back_where_the_same_assets_were_added() {
        let mut saved = Context::seeded(3);
        Drawn::<3>.load(&mut saved).expect("loaded");
        let quad = MeshDraw::from_parts(0, 0, false, false, &[]).expect("a draw");
        let drawn = saved.world_mut().spawn((Transform::IDENTITY, quad));
        let text = written(saved.world());
        let thread = std::thread::current().id();
        let dir = Scratch::new(&format!("snapshot-opaque-{thread:?}"));
        fs::create_dir_all(&dir.0).expect("a directory");
        let path = dir.0.join("drawn.snapshot");
        save(&path, text.as_bytes()).expect("saved");
        let snapshot = Snapshot::read(&path, "Tested").expect("read");
        let mut same = Context::seeded(4);
        Drawn::<3>.load(&mut same).expect("loaded");
        snapshot.restore(same.world_mut(), &[]).expect("restored");
        assert_eq!(same.world().get::<MeshDraw>(drawn), Some(&quad));
        let mut wider = Context::seeded(5);
        Drawn::<4>.load(&mut wider).expect("loaded");
        for mut other in [Context::seeded(5), wider] {
            snapshot.restore(other.world_mut(), &[]).expect("restored");
            assert_eq!(other.world().get::<MeshDraw>(drawn), None);
            assert_eq!(
                other.world().get::<Transform>(drawn),
                Some(&Transform::IDENTITY)
            );
        }
    }

    const STONE: &str = "assets/stone.png";
    const STONE_ID: &str = "5f3c9a1e07b2d846";

    fn stone_dir(name: &str) -> Scratch {
        let dir = Scratch::new(name);
        fs::create_dir_all(dir.0.join("assets")).expect("a directory");
        let png =
            crate::image::tests::png(png::ColorType::Rgba, png::BitDepth::Eight, 1, &[9; 4], None);
        fs::write(dir.0.join(STONE), png).expect("a PNG");
        dir
    }

    fn triangle(cx: &mut Context) -> crate::Mesh<[f32; 3]> {
        cx.add_mesh("tri", &[[0.0; 3]; 3], &[0, 1, 2])
            .expect("a mesh")
    }

    fn named_stone(root: &Path) -> (Context, crate::Entity, crate::Texture) {
        let meta = gg_api::asset::Meta::new(STONE_ID.parse().expect("an ID"));
        fs::write(root.join("assets/stone.png.meta"), meta.text()).expect("its ID file");
        let mut saved = Context::seeded(3).root(root.to_owned());
        saved.load_named([Asset::Texture(STONE_ID)], false);
        let stone = saved.world().assets().texture(STONE_ID).expect("loaded");
        let sprite = Sprite {
            texture: Some(stone),
            ..Sprite::default()
        };
        let shown = saved.world_mut().spawn((Transform::IDENTITY, sprite));
        (saved, shown, stone)
    }

    /// What's opaque comes back after the snapshot's run removed and reloaded assets.
    ///
    /// The run loaded a texture where text named it, removed it, reloaded it and removed a mesh.
    /// The restored run takes these again in order. So its notes are the snapshot's, and every
    /// index lines up.
    #[test]
    fn what_is_opaque_comes_back_after_a_removal_and_a_reload() {
        let dir = stone_dir("snapshot-removed");
        let root = dir.0.clone();
        let mut saved = Context::seeded(3).root(root.clone());
        let tri = triangle(&mut saved);
        saved.load_named([Asset::Texture(STONE)], false);
        let first = saved.world().assets().texture(STONE).expect("loaded");
        saved.remove_texture(first);
        saved.load_named([Asset::Texture(STONE)], false);
        let anew = saved.world().assets().texture(STONE).expect("loaded anew");
        assert_ne!(anew, first);
        saved.remove_mesh(tri);
        let draw = MeshDraw::from_parts(tri.index(), 0, false, false, &[]).expect("a draw");
        let sprite = Sprite {
            texture: Some(anew),
            ..Sprite::default()
        };
        let drawn = saved.world_mut().spawn((Transform::IDENTITY, draw, sprite));
        let text = written(saved.world());
        assert!(
            text.contains(&format!("asset removed mesh {}\n", tri.index())),
            "{text}"
        );
        let snapshot = Snapshot::parse(text, "a test".to_owned(), "Tested").expect("read");

        let mut restored = Context::seeded(4).root(root);
        triangle(&mut restored);
        restored.load_restored(snapshot.added());
        let notes = restored.world().assets().added().to_vec();
        assert_eq!(notes, saved.world().assets().added(), "every note alike");
        snapshot
            .restore(restored.world_mut(), &[])
            .expect("restored");
        let world = restored.world();
        assert_eq!(world.get::<MeshDraw>(drawn), Some(&draw));
        assert_eq!(world.get::<Sprite>(drawn), Some(&sprite));
        assert_eq!(world.hash(), saved.world().hash());
        assert!(world.assets().removed(first) && !world.assets().removed(anew));
        restored.remove_mesh(tri);
        assert_eq!(
            restored.world().assets().added(),
            notes,
            "removed again already"
        );
    }

    /// Shapes come back under their handles, drawing.
    ///
    /// One shape is one a layer asked for as it attached. A restored run's layers don't ask for it
    /// again. The other shape is one text named. Each is made again at its note, with no file to
    /// find.
    #[test]
    fn shapes_come_back_under_their_handles() {
        let mut saved = Context::seeded(3);
        let sphere = saved.shape(crate::Shape::Sphere);
        saved.load_named([Asset::Model("gg:cube")], false);
        let cube = saved.world().assets().model("gg:cube").expect("loaded");
        let models = [sphere, cube];
        let world = saved.world_mut();
        let roots = models.map(|model| model.spawn(world, Transform::IDENTITY));
        let text = written(saved.world());
        let snapshot = Snapshot::parse(text, "a test".to_owned(), "Tested");
        let snapshot = snapshot.expect("read");

        let mut restored = Context::seeded(4);
        restored.load_restored(snapshot.added());
        let notes = restored.world().assets().added();
        assert_eq!(notes, saved.world().assets().added(), "every note alike");
        snapshot
            .restore(restored.world_mut(), &[])
            .expect("restored");
        let world = restored.world();
        for (root, model) in roots.into_iter().zip(models) {
            let root_model = world.get::<crate::ModelRoot>(root);
            assert_eq!(root_model, Some(&crate::ModelRoot(model)));
            let mut nodes = world.children(root).expect("alive");
            let node = nodes.next().expect("a node");
            assert!(world.get::<MeshDraw>(node).is_some(), "drawing");
        }
        assert_eq!(world.hash(), saved.world().hash());
    }

    /// A model's nodes draw after a restore into a run whose layers added a mesh first.
    ///
    /// A rebuild whose `load` adds a mesh does that. The nodes take their parts' draws in that run,
    /// unwarned. A draw without a matching game shader is left out with `snapshot.changed`.
    #[test]
    fn nodes_draw_again_and_a_draw_without_a_matching_shader_is_warned_of() {
        let tri = |cx: &mut Context| {
            let tri = cx.add_mesh("tri", &[[0.0f32; 3]; 3], &[0, 1, 2]);
            tri.expect("a mesh")
        };
        let mut saved = Context::seeded(3);
        let own = tri(&mut saved);
        saved.load_named([Asset::Model("gg:cube")], false);
        let cube = saved.world().assets().model("gg:cube").expect("loaded");
        let root = cube.spawn(saved.world_mut(), Transform::IDENTITY);
        let snapshot = |saved: &Context| {
            let text = written(saved.world());
            Snapshot::parse(text, "a test".to_owned(), "Tested").expect("read")
        };
        let nodes_only = snapshot(&saved);
        let draw = MeshDraw::from_parts(own.index(), 0, false, false, &[]).expect("a draw");
        let drawn = saved.world_mut().spawn((Transform::IDENTITY, draw));
        let with_code = snapshot(&saved);

        for (snapshot, warned) in [(nodes_only, 0), (with_code, 1)] {
            let mut restored = Context::seeded(4);
            let first = restored.add_mesh("first", &[[0.0f32; 2]; 3], &[0, 1, 2]);
            first.expect("a mesh");
            tri(&mut restored);
            restored.load_restored(snapshot.added());
            let logged = crate::testing::logged();
            (snapshot.restore(restored.world_mut(), &[])).expect("restored");
            let codes: Vec<String> = logged.codes.try_iter().collect();
            let changed = codes.iter().filter(|&code| code == "snapshot.changed");
            assert_eq!(changed.count(), warned, "{codes:?}");
            assert!(
                !codes.iter().any(|code| code == "snapshot.hash"),
                "{codes:?}"
            );
            let world = restored.world_mut();
            let anew = cube.spawn(world, Transform::IDENTITY);
            let node_draw = |world: &World, root| {
                let node = world.children(root).expect("alive").next().expect("a node");
                world.get::<MeshDraw>(node).copied()
            };
            let theirs = node_draw(world, anew).expect("drawing");
            assert_eq!(node_draw(world, root), Some(theirs), "this run's draw");
            assert_ne!(
                Some(theirs),
                node_draw(saved.world(), root),
                "indices shifted"
            );
            assert_eq!(world.get::<MeshDraw>(drawn), None);
        }
    }

    /// What's opaque comes back after the snapshot's run drew a circle between two loads.
    ///
    /// Drawing the circle added the engine's circle shader. The restored run adds the shader again
    /// at its note. So the texture's note, and every index after it, are the snapshot's.
    #[test]
    fn what_is_opaque_comes_back_after_a_frame_drew_between_loads() {
        let dir = stone_dir("snapshot-drew");
        let root = dir.0.clone();
        let mut saved = Context::seeded(3).root(root.clone());
        let tri = triangle(&mut saved);
        saved.draw_circle(crate::math::Mat4::IDENTITY, crate::Circle::default());
        saved.load_named([Asset::Texture(STONE)], false);
        let draw = MeshDraw::from_parts(tri.index(), 0, false, false, &[]).expect("a draw");
        let drawn = saved.world_mut().spawn((Transform::IDENTITY, draw));
        let text = written(saved.world());
        let snapshot = Snapshot::parse(text, "a test".to_owned(), "Tested");
        let snapshot = snapshot.expect("read");

        let mut restored = Context::seeded(4).root(root);
        triangle(&mut restored);
        restored.load_restored(snapshot.added());
        let notes = restored.world().assets().added();
        assert_eq!(notes, saved.world().assets().added(), "every note alike");
        snapshot
            .restore(restored.world_mut(), &[])
            .expect("restored");
        assert_eq!(restored.world().get::<MeshDraw>(drawn), Some(&draw));
        assert_eq!(restored.world().hash(), saved.world().hash());
    }

    /// Only matching asset notes let a removal replay. Legacy notes omit the named prefix.
    #[test]
    fn a_removal_is_taken_again_only_where_the_notes_line_up() {
        let dir = stone_dir("snapshot-parted");
        let context = |seed| Context::seeded(seed).root(dir.0.clone());
        let mut saved = context(3);
        let tri = triangle(&mut saved);
        saved.load_named([Asset::Texture(STONE)], false);
        let loaded = saved.world().assets().texture(STONE).expect("loaded");
        saved.remove_texture(loaded);
        let text = written(saved.world());
        let note = format!(
            "asset named texture {} 1 {} {STONE}",
            tri.index() + 1,
            loaded.index() + 1
        );
        let removed = format!("asset removed texture {} {STONE}", loaded.index());
        assert!(text.contains(&format!("{note}\n{removed}\n")), "{text}");
        let snapshot = Snapshot::parse(text.clone(), "named".to_owned(), "Tested").expect("read");

        // A rebuilt layer adds its own texture at the old index, with or without a later mesh.
        for extra_mesh in [false, true] {
            let mut newer = context(4);
            triangle(&mut newer);
            let own = newer
                .add_texture("stone", dir.0.join(STONE))
                .expect("a texture");
            assert_eq!(own, loaded);
            if extra_mesh {
                newer
                    .add_mesh("more", &[[0.0f32; 3]; 3], &[0, 1, 2])
                    .expect("a mesh");
            }
            let notes = newer.world().assets().added().to_vec();
            newer.load_restored(snapshot.added());
            let assets = newer.world().assets();
            assert!(!assets.removed(own), "extra mesh: {extra_mesh}");
            assert_eq!(assets.added(), notes, "extra mesh: {extra_mesh}");
        }

        let legacy = text.replace("asset named ", "asset ");
        let legacy = Snapshot::parse(legacy, "legacy".to_owned(), "Tested").expect("read");
        for matching in [snapshot, legacy] {
            let mut restored = context(5);
            triangle(&mut restored);
            restored.load_restored(matching.added());
            let assets = restored.world().assets();
            assert!(assets.removed(loaded));
            let notes: Vec<&str> = assets.added().iter().map(AsRef::as_ref).collect();
            assert_eq!(notes, matching.added());
        }
    }

    /// A run whose ID files since gave a texture another ID still restores each texture the
    /// snapshot names by ID.
    ///
    /// A checkout can change the ID files like that. The world hashes as saved under the
    /// snapshot's names, so no change is warned of. The run then goes on by its own name, and so
    /// hashes otherwise.
    #[test]
    fn a_texture_comes_back_by_the_name_its_snapshot_gave_it() {
        let logged = crate::testing::logged();
        let dir = stone_dir("snapshot-named");
        let root = dir.0.clone();
        let named = |id: &str| {
            let meta = gg_api::asset::Meta::new(id.parse().expect("an ID"));
            fs::write(root.join("assets/stone.png.meta"), meta.text()).expect("its ID file");
            let mut cx = Context::seeded(3).root(root.clone());
            let stone = cx.add_texture("stone", root.join("assets/stone.png"));
            (cx, stone.expect("a texture"))
        };
        let (mut saved, stone) = named("5f3c9a1e07b2d846");
        let sprite = Sprite {
            texture: Some(stone),
            ..Sprite::default()
        };
        let shown = saved.world_mut().spawn((Transform::IDENTITY, sprite));
        let text = written(saved.world());
        let line = "named List([String(\"5f3c9a1e07b2d846\"), String(\"assets/stone.png\")])";
        assert!(text.lines().any(|named| named == line), "{text}");
        assert!(text.contains("Texture(\"5f3c9a1e07b2d846\")"), "{text}");
        let snapshot = Snapshot::parse(text, "a test".to_owned(), "Tested").expect("read");
        let (mut restored, stone) = named("0a1b2c3d4e5f6071");
        let _ = logged.codes.try_iter().count();
        snapshot
            .restore(restored.world_mut(), &[])
            .expect("restored");
        let codes: Vec<String> = logged.codes.try_iter().collect();
        let warned = codes.iter().filter(|code| code.starts_with("snapshot."));
        assert_eq!(warned.count(), 0, "{codes:?}");
        let world = restored.world();
        assert_eq!(world.get::<Sprite>(shown), Some(&sprite));
        assert_eq!(world.assets().name(stone), Some("0a1b2c3d4e5f6071"));
        assert_ne!(world.hash(), saved.world().hash());
    }

    /// A missing texture gets a stand-in at the same slot and path.
    ///
    /// The restore checks the hash with the snapshot's names. Play then uses the local catalog,
    /// where a missing file has only its path.
    #[test]
    fn a_texture_loaded_where_named_comes_back_or_stands_in() {
        let logged = crate::testing::logged();
        let dir = stone_dir("snapshot-loaded");
        let root = dir.0.clone();
        let (saved, shown, stone) = named_stone(&root);
        let text = written(saved.world());
        let snapshot = Snapshot::parse(text, "a test".to_owned(), "Tested");
        let snapshot = snapshot.expect("read");
        assert_eq!(loads(&snapshot), [Asset::Texture("assets/stone.png")]);
        // A run following another, with no name for the file, finds the ID by its own database.
        let mut following = Context::seeded(3).root(root.clone());
        following.name_as([]);
        following.load_named([Asset::Texture(STONE_ID)], true);
        let assets = following.world().assets();
        assert_eq!(assets.texture(STONE_ID), Some(stone));
        assert_eq!(assets.name(stone), Some(STONE_ID));

        for (gone, stood_in) in [(false, 0), (true, 1)] {
            if gone {
                fs::remove_file(root.join("assets/stone.png")).expect("removed");
            }
            let mut restored = Context::seeded(3).root(root.clone());
            let _ = logged.codes.try_iter().count();
            let restoring = Stack::default().restore(&mut restored, &snapshot, false);
            restoring.expect("restored");
            let codes: Vec<String> = logged.codes.try_iter().collect();
            let warned = codes.iter().filter(|code| code.starts_with("snapshot."));
            assert_eq!(warned.count(), 0, "{codes:?}");
            let stand_ins = codes.iter().filter(|code| *code == "asset.stand_in");
            assert_eq!(stand_ins.count(), stood_in, "{codes:?}");
            let world = restored.world();
            let texture = world.get::<Sprite>(shown).and_then(|sprite| sprite.texture);
            assert_eq!(texture, Some(stone), "file missing: {gone}");
            assert_eq!(world.assets().path(stone), Some(STONE));
            if gone {
                assert_eq!(world.assets().name(stone), Some(STONE));
                assert_ne!(world.hash(), saved.world().hash());
            } else {
                assert_eq!(world.assets().name(stone), Some(STONE_ID));
                assert_eq!(world.hash(), saved.world().hash());
            }
        }
    }

    /// A font loaded where text named it, by ID, is loaded again from its `asset` line's path.
    ///
    /// So a text in that font comes back in it, with no change warned of.
    #[test]
    fn a_font_loaded_where_named_comes_back() {
        let logged = crate::testing::logged();
        let dir = Scratch::new("snapshot-font");
        let root = dir.0.clone();
        fs::create_dir_all(root.join("fonts")).expect("a directory");
        fs::write(root.join("fonts/title.ttf"), crate::font::INTER.file).expect("a font");
        let id = "6f708192a3b4c5d6";
        let meta = gg_api::asset::Meta::new(id.parse().expect("an ID"));
        fs::write(root.join("fonts/title.ttf.meta"), meta.text()).expect("its ID file");
        let mut saved = Context::seeded(3).root(root.clone());
        saved.load_named([Asset::Font(id)], false);
        let title = saved.world().assets().font(id).expect("loaded");
        let text = Text {
            font: Some(title),
            ..Text::default()
        };
        let shown = saved.world_mut().spawn((Transform::IDENTITY, text));
        let text = written(saved.world());
        let snapshot = Snapshot::parse(text, "a test".to_owned(), "Tested");
        let snapshot = snapshot.expect("read");
        assert_eq!(loads(&snapshot), [Asset::Font("fonts/title.ttf")]);
        let mut restored = Context::seeded(3).root(root);
        let _ = logged.codes.try_iter().count();
        let restoring = Stack::default().restore(&mut restored, &snapshot, false);
        restoring.expect("restored");
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert!(
            !codes.iter().any(|code| code.starts_with("snapshot.")),
            "{codes:?}"
        );
        let world = restored.world();
        let font = world.get::<Text>(shown).and_then(|text| text.font);
        assert_eq!(font.map(|font| world.assets().font_name(font)), Some(id));
    }

    /// A texture renamed since comes back from where its file is, once the snapshot follows it.
    ///
    /// The texture was loaded where text named it. Its file was since renamed with its ID file, as
    /// the watcher moves it. It comes back with no change warned of, and its `asset` line follows
    /// too. A texture whose file is still in place, after a copy took its ID, keeps its path.
    #[test]
    fn a_texture_renamed_since_comes_back_from_where_its_file_is() {
        let logged = crate::testing::logged();
        let dir = stone_dir("snapshot-renamed");
        let root = dir.0.clone();
        let (saved, shown, stone) = named_stone(&root);
        let text = written(saved.world());
        let assets = root.join("assets");
        let parsed = || Snapshot::parse(text.clone(), "a test".to_owned(), "Tested").expect("read");
        // A copy with its ID file, while the texture's file stays put: no rename. A first scan
        // gives the copy the ID, because it comes first by path.
        for name in ["stone.png", "stone.png.meta"] {
            fs::copy(assets.join(name), assets.join(format!("a_{name}"))).expect("copied");
        }
        let copied = Context::seeded(3).root(root.clone());
        let mut kept = parsed();
        kept.follow(copied.catalog());
        assert_eq!(loads(&kept), [Asset::Texture("assets/stone.png")]);
        for name in ["a_stone.png", "a_stone.png.meta"] {
            fs::remove_file(assets.join(name)).expect("removed");
        }
        for name in ["stone.png", "stone.png.meta"] {
            let to = assets.join(name.replace("stone", "pillar"));
            fs::rename(assets.join(name), to).expect("moved");
        }

        let mut restored = Context::seeded(3).root(root.clone());
        let mut snapshot = parsed();
        snapshot.follow(restored.catalog());
        assert_eq!(loads(&snapshot), [Asset::Texture("assets/pillar.png")]);
        let _ = logged.codes.try_iter().count();
        let restoring = Stack::default().restore(&mut restored, &snapshot, false);
        restoring.expect("restored");
        let codes: Vec<String> = logged.codes.try_iter().collect();
        let warned = codes.iter().filter(|code| code.starts_with("snapshot."));
        assert_eq!(warned.count(), 0, "{codes:?}");
        assert!(
            !codes.iter().any(|code| code == "asset.stand_in"),
            "{codes:?}"
        );
        let world = restored.world();
        let texture = world.get::<Sprite>(shown).and_then(|sprite| sprite.texture);
        assert_eq!(texture, Some(stone));
        assert_eq!(world.assets().path(stone), Some("assets/pillar.png"));
        assert_eq!(world.assets().name(stone), Some(STONE_ID));
        assert_eq!(world.hash(), saved.world().hash());
    }

    #[derive(Clone, Copy, Debug, PartialEq, crate::Component)]
    #[reflect(name = "UnusedShape")]
    struct UnusedA {
        first: i32,
        second: u32,
    }

    #[derive(Clone, Copy, Debug, PartialEq, crate::Component)]
    #[reflect(name = "UnusedShape")]
    struct UnusedB {
        second: u32,
        first: i32,
    }

    #[derive(Clone, Copy, Debug, PartialEq, crate::Reflect)]
    struct InnerDetail {
        tag: u32,
    }

    #[derive(Clone, Copy, Debug, PartialEq, crate::Component)]
    struct OuterHolder {
        detail: Option<InnerDetail>,
    }

    /// A type that's gone, as with its script's file, and that nothing held is restored without a
    /// word, with every entity in its order. A value changed beside it still warns `snapshot.hash`.
    #[test]
    fn a_type_gone_since_that_nothing_held_restores_unwarned() {
        let mut saved = World::seeded(1);
        let held = saved.spawn((
            Mood::Calm,
            UnusedA {
                first: 1,
                second: 2,
            },
        ));
        saved.spawn(Transform::IDENTITY);
        saved.spawn(Mood::Angry);
        saved.despawn(held).expect("alive");
        let text = written(&saved);
        let restored = |text: &str| {
            let logged = crate::testing::logged();
            let mut world = World::seeded(2);
            world.register::<Transform>().expect("described");
            world.register::<Mood>().expect("described");
            let snapshot = Snapshot::parse(text.to_owned(), "gone".to_owned(), "Tested");
            let restored = snapshot.expect("read").restore(&mut world, &[]);
            restored.expect("restored");
            let order = |world: &World| world.query::<crate::Entity>().collect::<Vec<_>>();
            assert_eq!(order(&world), order(&saved));
            let codes = logged.codes.try_iter();
            codes.filter(|code| !code.is_empty()).collect::<Vec<_>>()
        };
        assert!(restored(&text).is_empty());
        let calm = text.replace("Variant(\"Angry\"", "Variant(\"Calm\"");
        assert_ne!(calm, text);
        assert_eq!(restored(&calm), ["snapshot.hash"]);
    }

    /// Snapshots record shapes only for types reachable from present entities or saved resources
    /// (including `Run::Held`'s edited world), and an unused reshaped type never suppresses
    /// `snapshot.hash`.
    #[test]
    fn unused_reshaped_type_does_not_suppress_snapshot_hash_warning() {
        let mut saved = World::seeded(1);
        saved.register::<UnusedA>().expect("described");
        let entity = saved.spawn(Mood::Angry);
        let _ = entity;
        let text = written(&saved);
        assert!(text.contains("\nshape Mood "), "{text}");
        assert!(
            !text.contains("\nshape UnusedShape "),
            "unused registered type omitted: {text}"
        );

        // Nested field types of a present component are included, as are types present only in
        // `Run::Held`'s edited world.
        let mut edited = World::seeded(2);
        edited.spawn(OuterHolder {
            detail: Some(InnerDetail { tag: 7 }),
        });
        let run = Run::Held {
            world: Box::new(edited),
            scenes: Vec::new(),
            open: Open::default(),
            ticks: 0,
        };
        let held_text =
            write(&saved, &[], &Open::default(), &run, "Tested", &[], 0).expect("written");
        assert!(held_text.contains("\nshape OuterHolder "), "{held_text}");
        assert!(held_text.contains("\nshape InnerDetail "), "{held_text}");

        // Even a legacy snapshot listing `shape UnusedShape` must still warn `snapshot.hash` when
        // a restored value changed and `UnusedShape` has no entities in the restored world.
        let legacy = text.replace(
            "\nshape Mood ",
            "\nshape UnusedShape 0000000000000001\nshape Mood ",
        );
        let tampered = legacy.replace("Variant(\"Angry\"", "Variant(\"Calm\"");
        assert_ne!(tampered, legacy);
        let logged = crate::testing::logged();
        let mut restored = World::seeded(3);
        restored.register::<Mood>().expect("described");
        restored.register::<UnusedB>().expect("described");
        let snapshot =
            Snapshot::parse(tampered, "unused-shape".to_owned(), "Tested").expect("read");
        snapshot.restore(&mut restored, &[]).expect("restored");
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert!(
            codes.iter().any(|code| code == "snapshot.hash"),
            "unused reshaped type must not suppress snapshot.hash: {codes:?}"
        );
    }
}
