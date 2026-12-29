//! The scenes a local restart keeps besides the open one, as authors edited them ([`KeptScene`]).
//!
//! Each is its text as edited and its file's as last applied, because it holds nothing a scene file
//! doesn't. Its world's bytes go along for where the text doesn't load or save, as when a field it
//! or a prefab names is gone: a load of bytes leaves out what the build's types lack.

use serde::{Deserialize, Serialize};
use tracing::warn;

use gg_core::{Error, Result, base64};
use gg_world::WorldInternal;

use super::{SavedWorld, Snapshot, WARNED};
use crate::ecs::{Budget, Opaque};
use crate::edits::Authors;
use crate::layer::KeptScene;
use crate::scene_files::{Open, SceneFile, path_of};
use crate::{Context, World};

#[derive(Serialize, Deserialize)]
struct SavedScene {
    author: String,
    file: String,
    /// `None` where it doesn't save, as while a prefab it links doesn't load.
    edited: Option<String>,
    /// The world's bytes ([`World::save_packed`]), in base64.
    world: String,
    made: Vec<String>,
    /// `None` if it had no room.
    history: Option<SavedWorld>,
}

/// Writes `kept`'s `kept` line, with `room` bytes for its history.
///
/// A scene whose world doesn't save is left out with a warning.
pub(super) fn write(out: &mut String, kept: &KeptScene, room: usize) {
    let mut world = Vec::new();
    if let Err(error) = kept.world.save_packed(&mut world, None, false) {
        gg_core::log_warn!(
            error,
            scene = kept.name(),
            "the snapshot leaves out {}'s unsaved edits, which don't save: {error:#}",
            kept.name()
        );
        return;
    }
    let made = kept.open.made.iter();
    let made = made.filter(|&&id| kept.world.entity(id).is_some());
    let saved = SavedScene {
        author: kept.name().to_owned(),
        file: kept.file().text.to_string(),
        edited: kept.text().ok(),
        world: base64::encode(&world),
        made: made.map(ToString::to_string).collect(),
        history: kept.history(room),
    };
    out.push_str("kept ");
    out.push_str(&serde_json::to_string(&saved).expect("strings and numbers"));
    out.push('\n');
}

impl Snapshot {
    /// The kept scenes the snapshot holds, with the types and assets of `cx`'s world.
    ///
    /// Warns of each that loads without what the build's types lack, such as after a rebuild that
    /// took a field away. Warns of each that doesn't load at all, and leaves it out.
    pub(crate) fn restore_kept(&self, cx: &mut Context) -> Vec<KeptScene> {
        let mut scenes = Vec::new();
        for line in &self.kept {
            match serde_json::from_slice::<SavedScene>(&self.file[line.clone()]) {
                Ok(saved) => scenes.extend(self.restore_scene(cx, saved)),
                Err(error) => warn!(
                    code = gg_world::codes::SNAPSHOT_CHANGED.as_str(),
                    path = %self.from,
                    "The snapshot's unsaved edits of a scene the game played are damaged, and \
                     lost: {error}"
                ),
            }
        }
        scenes
    }

    fn restore_scene(&self, cx: &mut Context, saved: SavedScene) -> Option<KeptScene> {
        let author = saved.author;
        let path = path_of(cx.project.root.as_deref(), &author);
        let file = SceneFile::new(path, author.clone(), saved.file);
        if let Some(edited) = &saved.edited {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a text that doesn't load gives way to the world's bytes"
            )]
            let _ = cx.load_scene_assets(edited);
        }
        // Both name assets as the snapshot's run did, such as by the ID of a file deleted since.
        let mut types = cx.world().emptied();
        let own = self.share_named(&mut types);
        let text = saved
            .edited
            .and_then(|edited| KeptScene::new(&types, file.clone(), &edited).ok());
        let kept = match text {
            Some(kept) => Ok(kept),
            None => {
                let world = self.refitted(&types, &author, &saved.world);
                world.map(|world| KeptScene::of(world, file))
            }
        };
        let mut kept = match kept {
            Ok(kept) => kept,
            Err(error) => {
                gg_core::log_warn!(
                    error,
                    path = %self.from,
                    scene = author,
                    "{author} no longer loads as edited, so its unsaved edits are lost: {error:#}"
                );
                return None;
            }
        };
        kept.world.share_assets(&own);
        let made = saved.made.iter().filter_map(|id| id.parse().ok());
        let mut open = Open {
            author: Some(author),
            made: made.collect(),
            edited: true,
        };
        let authors = match saved.history {
            Some(history) => self.restore_logs(history, &mut kept.world, &mut open),
            None => {
                warn!(
                    code = gg_world::codes::SNAPSHOT_CHANGED.as_str(),
                    path = %self.from,
                    scene = kept.name(),
                    "The snapshot had no room for {}'s undo history: its unsaved edits stay, but \
                     can't be undone",
                    kept.name()
                );
                Authors::default()
            }
        };
        Some(kept.with(open, authors))
    }

    /// Scene `scene`'s world as the types of `types` can hold it, from its `bytes`.
    ///
    /// Warns of what they can't. The game never draws this world, so what the bytes can't bring
    /// back of a model's meshes isn't missed.
    ///
    /// Fails like [`World::load_packed_within`], and with `snapshot.syntax` for bytes that aren't
    /// base64.
    fn refitted(&self, types: &World, scene: &str, bytes: &str) -> Result<World> {
        let mut world = types.emptied();
        let bytes = base64::decode(bytes).ok_or_else(|| {
            let message = "the scene's world isn't base64";
            Error::new(gg_world::codes::SNAPSHOT_SYNTAX, message)
        })?;
        let changes = world.load_packed_within(&bytes, Opaque::Omit, &Budget::default())?;
        let count = changes.iter().count();
        if count > 0 {
            let named = changes.iter().take(WARNED).map(|(change, _)| change);
            warn!(
                code = gg_world::codes::SNAPSHOT_CHANGED.as_str(),
                path = %self.from,
                scene,
                changes = count,
                "{scene}'s unsaved edits are restored otherwise than they were made, to match its \
                 types as they are: {}",
                named.collect::<Vec<_>>().join("; ")
            );
        }
        Ok(world)
    }
}
