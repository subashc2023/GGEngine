//! A scene changed from a game's code as it plays: menu to level, level to level, or a level
//! again from its start.
//!
//! A layer's tick asks through [`World::change_scene`]. The engine swaps in the scene's entities
//! as that tick returns (`Context::change_asked_scene`). So the change is the simulation's own,
//! made alike in a replay, on every lockstep peer and in a tick run again. What the run keeps
//! beside the world (the watched scene file, the open scene) follows once the tick is final
//! (`Context::confirm_scene`). So a tick rollback takes back none of it.

use gg_core::{Error, Result};

use crate::cell_state::WorldCellsInternal;
use crate::codes;
use crate::ecs::Saved;
use crate::{Entity, World};

/// The scene a layer's tick asked for, by path from the asset root.
///
/// It's a resource that holds none between ticks, so no snapshot holds one. No hash, recording or
/// scene reads it.
#[derive(Clone, Default)]
pub(crate) struct Asked(Option<String>);

/// The scene the world's entities came from, as the last change put it in, and how many changes
/// there have been.
///
/// It's a resource, so rollback takes it back with the world. It's a saved resource, so a
/// snapshot, lockstep joiner and client have it. No hash, recording or scene reads it.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)]
pub struct SceneIn {
    /// How many times a scene changed.
    pub changes: u64,
    /// The scene's path from the asset root.
    pub path: String,
}

/// The scene changes refused, and the last one's code, scene and message.
///
/// A run logs the last one once the tick is final. It's a resource, so rollback takes it back with
/// the world. No hash, recording, scene or snapshot reads it.
///
/// It keeps the first `CODE_KEPT` bytes of the code, `PATH_KEPT` of the scene's path, there and
/// wherever the message quotes it, and `MESSAGE_KEPT` of the message ([`crate::cut`]). A script
/// may ask for a path of any length. Each copy of the world that a `Rewind` keeps holds the record,
/// so each counts [`REFUSED_MOST`], whether it holds one or not: a joiner lacks its host's record,
/// and a message may hold one machine's paths. A mod's room doesn't count it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Refused {
    pub count: u64,
    pub last: Option<(String, String, String)>,
}

/// The most bytes of a refusal's code that [`Refused`] keeps.
const CODE_KEPT: usize = 64;

/// The most bytes of a refused scene's path that [`Refused`] keeps.
const PATH_KEPT: usize = 64;

/// The most bytes of a refusal's message that [`Refused`] keeps, as many as a line `print` logs.
const MESSAGE_KEPT: usize = 4096;

/// The bytes of text [`Refused`] keeps of each part of its last refusal, together. A part cut
/// short also keeps the note [`crate::cut`] adds, up to 44 bytes more, which this leaves out.
pub const REFUSED_MOST: u64 = (CODE_KEPT + PATH_KEPT + MESSAGE_KEPT) as u64;

impl Saved for SceneIn {
    const NAME: &'static str = "scene";

    fn prediction_digest(&self, _: &World) -> Option<u64> {
        Some(crate::ecs::text_digest(&self.path) ^ self.changes)
    }

    /// Saves its changes, a space, then its path.
    fn save(&self, _: &World) -> Result<String> {
        Ok(format!("{} {}", self.changes, self.path))
    }

    fn load(text: &str, _: &World) -> Result<Self> {
        let read = text.split_once(' ').and_then(|(changes, path)| {
            let changes = changes.parse().ok()?;
            Some(Self {
                changes,
                path: path.to_owned(),
            })
        });
        read.ok_or_else(|| {
            let message = format!("`{text}` isn't a scene's changes and its path");
            Error::new(codes::SNAPSHOT_BAD, message)
        })
    }
}

impl World {
    /// Asks for the scene file `scene` to replace every entity once the asking layer's tick
    /// returns.
    ///
    /// `scene` is the file's `/`-separated path from the asset root, as `scenes/level2.ron`. The
    /// change comes before the next layer's tick. A menu starts a level, a level goes on to the
    /// next, or a level restarts by naming itself.
    ///
    /// Each layer's tick changes the scene at most once, to the last scene it asked for. A layer
    /// above may ask again in the same tick. A scene asked outside a tick (a layer's `update`,
    /// `event` or `attach`) is dropped with warning `scene.not_in_tick`. Queue a command for the
    /// tick instead.
    ///
    /// The engine reads the file once a run and keeps the text, so a tick run again, a replay and
    /// each lockstep peer read the same. It reads the project's scenes folders' files as the run
    /// starts. It reads from the package if the run has one, else from the disk. A development
    /// build takes a save of the file as an edit, at the tick a lockstep session's peers apply it.
    ///
    /// The engine loads each texture, model, font and prefab the scene names that no layer added,
    /// like `Context::load_scene_file` does. A texture or font that can't load is stood in
    /// (`asset.stand_in`). A model or prefab that can't load refuses the change. A server's
    /// session, server and clients alike, loads none. It refuses a scene naming an asset no layer
    /// loaded (`net.no_scene_change`). A later snapshot holds the scene's entities and loaded
    /// assets.
    ///
    /// What changes:
    ///
    /// - Every entity goes, the game's own too, as a despawn takes it, so no earlier handle names
    ///   one. The scene's entities spawn under the IDs it gives them. A layer keeping handles finds
    ///   them again at its next tick, as by a query.
    /// - [Resources](crate::Resource) stay, carrying state between scenes. What the world keeps of
    ///   its [cells](crate::Cells) goes with its entities.
    /// - The world stays the world, by its [serial](Self::serial).
    /// - Authors' edits applied before (the tool API's clients', the Inspector's) stay in their
    ///   logs. Undoing or redoing one is refused (`ops.scene_changed`), because the scene may have
    ///   put another entity under an ID the edit names, as a restarted level does. The entry
    ///   stays, with the slots it keeps, so no peer frees a slot another peer doesn't. Later edits
    ///   undo as usual.
    /// - Once the tick is final (at once in a run alone), the run logs `scene.replaced`. In a
    ///   development build the scene's file becomes the watched scene file and the project's open
    ///   scene.
    ///
    /// A scene that isn't found or doesn't load changes nothing. Once the tick is final, the
    /// engine logs the error and the world stays as it was. The codes:
    ///
    /// - `scene.not_found`, naming the scene.
    /// - `scene.bad_path` for a name that isn't a path inside the asset root.
    /// - `scene.case` for a name that isn't the file's exactly.
    /// - The scene's own, as `reflect.unknown_type`.
    pub fn change_scene(&mut self, scene: &str) {
        match self.resource_mut::<Asked>() {
            Some(Asked(asked)) => *asked = Some(scene.to_owned()),
            None => {
                self.insert_resource(Asked(Some(scene.to_owned())));
            }
        }
    }

    /// The scene a tick asked for, not yet gone in: for tests calling a game's ticks directly,
    /// where the engine doesn't change the scene.
    #[doc(hidden)]
    pub fn scene_asked(&self) -> Option<&str> {
        let asked = self.resource::<Asked>();
        asked.and_then(|Asked(asked)| asked.as_deref())
    }

    /// The scene the world's entities came from, by path from the asset root.
    ///
    /// The last [`change_scene`](Self::change_scene) put it in. `None` before the first change,
    /// as for a scene layers loaded as they attached. Snapshot restores, lockstep joiners and
    /// server clients have the scene of the world they took.
    pub fn scene(&self) -> Option<&str> {
        self.resource::<SceneIn>().map(|scene| scene.path.as_str())
    }

    /// Whether a tick asked for a scene that hasn't been taken yet.
    pub(crate) fn asks_scene_internal(&self) -> bool {
        self.resource::<Asked>()
            .is_some_and(|Asked(asked)| asked.is_some())
    }

    /// Takes the scene a tick asked for, by path from the asset root.
    pub(crate) fn take_asked_scene_internal(&mut self) -> Option<String> {
        self.resource_mut::<Asked>()
            .and_then(|Asked(asked)| asked.take())
    }

    /// How many scene changes the world refused ([`Refused`]).
    #[doc(hidden)]
    pub fn scenes_refused(&self) -> u64 {
        self.resource::<Refused>()
            .map_or(0, |refused| refused.count)
    }

    /// Notes that the world refused a change to `scene` with `error`, and returns the code, scene
    /// and message it keeps of it, cut short ([`Refused`]).
    #[doc(hidden)]
    pub fn refuse_scene(&mut self, scene: &str, error: &Error) -> &(String, String, String) {
        let path = crate::cut(scene, PATH_KEPT);
        let mut message = format!("{error:#}");
        // Errors such as `scene.not_found` and `scene.bad_path` name the path whole.
        if scene.len() > PATH_KEPT {
            message = message.replace(scene, &path);
        }
        let last = (
            crate::cut(error.code().as_str(), CODE_KEPT).into_owned(),
            path.into_owned(),
            crate::cut(&message, MESSAGE_KEPT).into_owned(),
        );
        if self.resource::<Refused>().is_none() {
            self.insert_resource(Refused::default());
        }
        let refused = self.resource_mut::<Refused>().expect("inserted");
        refused.count += 1;
        refused.last.insert(last)
    }

    /// The bytes of text the world keeps of its last refused scene change.
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    pub fn refused_bytes(&self) -> u64 {
        let last = self
            .resource::<Refused>()
            .and_then(|refused| refused.last.as_ref());
        last.map_or(0, |(code, scene, message)| {
            (code.len() + scene.len() + message.len()) as u64
        })
    }

    /// How many times a scene changed ([`SceneIn`]).
    #[doc(hidden)]
    pub fn scene_changes(&self) -> u64 {
        self.resource::<SceneIn>().map_or(0, |scene| scene.changes)
    }

    /// Puts the entities of scene `text`, from scene file `path`, in place of every entity of the
    /// world, and returns the scene's roots.
    ///
    /// [`change_scene`](Self::change_scene) describes the change. The world's entities are
    /// despawned, roots first with what's under them, in query order. What the world keeps of its
    /// cells is emptied with them, as [`Cells`](crate::Cells) says. The scene loads as
    /// [`load_scene`](Self::load_scene) loads it. All of it happens or, if refused, none.
    ///
    /// Fails, changing nothing, when `load_scene` would fail into the world without its entities.
    #[doc(hidden)]
    pub fn change_entities(&mut self, path: &str, text: &str) -> Result<Vec<Entity>> {
        let _zone = gg_core::zone!();
        self.scene_loads(text)?;
        let entities: Vec<Entity> = self.query::<Entity>().collect();
        let roots: Vec<Entity> = (entities.into_iter())
            .filter(|&entity| matches!(self.parent(entity), Ok(None)))
            .collect();
        for root in roots {
            self.despawn(root).expect("a root is alive");
        }
        self.empty_cells();
        let roots = self.load_scene(text).expect(
            "a scene that loads into the world without its entities loads once they've gone",
        );
        let changes = self.scene_changes() + 1;
        let path = path.to_owned();
        self.insert_resource(SceneIn { changes, path });
        Ok(roots)
    }
}
