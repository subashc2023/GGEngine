//! The scenes other than the open one that authors edited as a copy played.
//!
//! A playing copy's ticks may change its scene, and authors go on editing what plays. The world as
//! edited holds only the open scene. So each other scene edited has a world of its own, made of its
//! file's text, which takes the edits in place of the world as edited
//! ([`Through`](super::through::Through)). It never ticks. `stop` leaves it, a scene save writes
//! it, a scene change of the copy puts it in as edited, and opening the scene ends it.

use std::borrow::Cow;

use tracing::{Dispatch, dispatcher};

use gg_core::{Error, Result};

use super::Context;
use crate::codes;
use crate::ecs::Opaque;
use crate::edits::{Authors, rows};
use crate::scene_files::{self, Open, OpenTracker, SceneFile};
use crate::snapshot::SavedWorld;
use crate::{EntityId, World};

/// A scene other than the open one, as authors edited it while a copy played it.
pub(crate) struct KeptScene {
    /// Its entities alone, as edited: none that the game's code made, nor its cells'.
    pub(crate) world: World,
    /// Its file as last applied, and no other. A list, so it trades with the context's.
    files: Vec<SceneFile>,
    pub(crate) open: Open,
    pub(crate) authors: Authors,
    /// Tells whether it differs from its file.
    tracker: OpenTracker,
}

impl KeptScene {
    /// The scene of `file` with the entities of `text`, in a world with `types`' types and assets.
    ///
    /// Fails like [`World::load_scene`].
    pub(crate) fn new(types: &World, file: SceneFile, text: &str) -> Result<Self> {
        let mut world = types.emptied();
        world.change_entities(&file.author, text)?;
        Ok(Self::of(world, file))
    }

    /// The scene of `file` as `world` holds it.
    pub(crate) fn of(world: World, file: SceneFile) -> Self {
        let open = Open {
            author: Some(file.author.clone()),
            ..Open::default()
        };
        Self {
            world,
            files: vec![file],
            open,
            authors: Authors::default(),
            tracker: OpenTracker::default(),
        }
    }

    /// The scene as `open` and the authors' logs say, both of its world.
    pub(crate) fn with(mut self, open: Open, authors: Authors) -> Self {
        (self.open, self.authors) = (open, authors);
        self
    }

    /// A copy, to write while the run goes on, with the authors' logs if `logs`.
    pub(crate) fn copied(&self, logs: bool) -> Self {
        let world = self.world.clone();
        let (from, to) = (self.world.serial(), world.serial());
        Self {
            authors: match logs {
                true => self.authors.copied(from, to),
                false => Authors::default(),
            },
            world,
            files: self.files.clone(),
            open: self.open.clone(),
            tracker: OpenTracker::default(),
        }
    }

    pub(crate) fn file(&self) -> &SceneFile {
        &self.files[0]
    }

    pub(crate) fn file_mut(&mut self) -> &mut SceneFile {
        &mut self.files[0]
    }

    /// The scene's path from the asset root.
    pub(crate) fn name(&self) -> &str {
        &self.file().author
    }

    /// The scene's text as edited.
    ///
    /// Fails like [`World::save_entities`].
    pub(crate) fn text(&self) -> Result<String> {
        let owned = scene_files::owned(&self.world, &self.files, &self.open);
        self.world.save_entities(&owned)
    }

    /// The authors' logs, in about `budget` bytes, for a world made of the scene's text.
    pub(crate) fn history(&self, budget: usize) -> Option<SavedWorld> {
        SavedWorld::capture(&self.world, &self.authors, &self.open, budget, true)
    }

    /// Whether a save would change what its file holds, as
    /// [`unsaved`](crate::scene_files::unsaved) compares the open scene.
    pub(crate) fn unsaved(&mut self) -> bool {
        self.tracker
            .kept_unsaved(&self.world, &self.files[0], &self.open)
    }

    /// Takes `saved` as its file. The entities it leaves out, `made`, stay the scene's, for an undo.
    pub(crate) fn saved(&mut self, saved: SceneFile, made: Vec<EntityId>) {
        self.files = vec![saved];
        self.open.made = made;
        self.open.edited = false;
    }

    fn trade(&mut self, cx: &mut Context) {
        std::mem::swap(&mut cx.world, &mut self.world);
        std::mem::swap(&mut cx.scene.authors, &mut self.authors);
        std::mem::swap(&mut cx.scene.scenes.files, &mut self.files);
        std::mem::swap(&mut cx.scene.scenes.open, &mut self.open);
    }
}

/// What keeps an author's edit of the playing copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Keeper {
    /// The world as edited, whose scene the copy plays.
    Edited,
    /// The scene at this place in [`Dev::kept`](super::Dev::kept).
    Kept(usize),
}

impl Context {
    /// What keeps an edit of the playing copy's scene, if there is such a world yet.
    ///
    /// `None` while no copy plays, and before the first edit of another scene.
    pub(crate) fn keeper_made(&self) -> Option<Keeper> {
        self.dev.edited.as_ref()?;
        let Some(scene) = self.playing_scene() else {
            return Some(Keeper::Edited);
        };
        let at = self.dev.kept.iter().position(|kept| kept.name() == scene)?;
        Some(Keeper::Kept(at))
    }

    /// The scene the playing copy changed to, by path from the asset root, where it isn't the open
    /// scene.
    pub(crate) fn playing_scene(&self) -> Option<&str> {
        let edited = self.dev.edited.as_ref()?;
        let changed = self.world.scene_changes() != edited.world.scene_changes();
        let scene = self.world.scene().filter(|_| changed)?;
        (edited.open.author.as_deref() != Some(scene)).then_some(scene)
    }

    /// Like [`keeper_made`](Self::keeper_made), first making the scene's world if there's none.
    ///
    /// Fails with `play.not_kept` where nothing can keep the edit: no copy plays, the scene has no
    /// file in the project's scenes folders, where alone a save writes, or its file as last applied
    /// no longer loads.
    pub(crate) fn keeper(&mut self) -> Result<Keeper> {
        if let Some(keeper) = self.keeper_made() {
            return Ok(keeper);
        }
        let file = self.playing_scene().and_then(|scene| {
            let mut files = self.scene.scenes.files.iter();
            files.find(|file| file.author == scene)
        });
        let saves = |file: &&SceneFile| {
            self.project.start.is_some() && scene_files::in_scenes_folders(self, &file.path)
        };
        let Some(file) = file.filter(saves).cloned() else {
            let message = "the playing copy has changed to a scene that no file in a project's \
                           scenes folders holds";
            return Err(Error::new(codes::PLAY_NOT_KEPT, message));
        };
        let text = file.text.clone();
        let kept = KeptScene::new(&self.world, file, &text).map_err(|error| {
            let message = "the playing copy's scene file, as last applied, no longer loads";
            Error::new(codes::PLAY_NOT_KEPT, message).with_source(error)
        })?;
        if let Some(edited) = &mut self.dev.edited {
            // The watch goes on looking at the file once the copy has stopped.
            scene_files::cache(&mut edited.cached, kept.file().clone());
        }
        self.dev.kept.push(kept);
        Ok(Keeper::Kept(self.dev.kept.len() - 1))
    }

    /// The world of `keeper`, from [`keeper_made`](Self::keeper_made) since the last change.
    pub(crate) fn kept_world(&self, keeper: Keeper) -> &World {
        match keeper {
            Keeper::Edited => &self.dev.edited.as_ref().expect("a copy plays").world,
            Keeper::Kept(at) => &self.dev.kept[at].world,
        }
    }

    /// Like [`kept_world`](Self::kept_world), as an edit of the field at `path` of `entity`'s
    /// `component` finds it: a copy with the entity's map made, if the edit makes it first
    /// ([`rows::needs_map`]).
    pub(crate) fn kept_made(
        &self,
        keeper: Keeper,
        entity: EntityId,
        component: &str,
        path: &str,
    ) -> Cow<'_, World> {
        let mut world = Cow::Borrowed(self.kept_world(keeper));
        if rows::needs_map(&world, component, Some(path)) {
            let quiet = Dispatch::none();
            dispatcher::with_default(&quiet, || rows::make_maps(world.to_mut(), &[entity]));
        }
        world
    }

    /// Makes the maps of the entities `maps` in `keeper`'s world ([`rows::make_maps`]), unlogged.
    pub(crate) fn make_kept_maps(&mut self, keeper: Keeper, maps: &[EntityId]) {
        self.in_keeper(keeper, |cx| rows::make_maps(&mut cx.world, maps));
    }

    /// The path of the scene that keeps edits of the playing copy, where it isn't the open scene.
    pub(crate) fn kept_in(&self) -> Option<&str> {
        match self.keeper_made()? {
            Keeper::Edited => None,
            Keeper::Kept(at) => Some(self.dev.kept[at].name()),
        }
    }

    /// The authors' logs of `keeper`'s world.
    pub(crate) fn kept_authors(&self, keeper: Keeper) -> &Authors {
        match keeper {
            Keeper::Edited => &self.dev.edited.as_ref().expect("a copy plays").authors,
            Keeper::Kept(at) => &self.dev.kept[at].authors,
        }
    }

    /// Runs `f` with `keeper`'s world in the copy's place, unlogged, as
    /// [`in_edited`](Self::in_edited) says.
    pub(crate) fn in_keeper<R>(&mut self, keeper: Keeper, f: impl FnOnce(&mut Self) -> R) -> R {
        match keeper {
            Keeper::Edited => self.in_edited(f).expect("a copy plays"),
            Keeper::Kept(at) => {
                let quiet = Dispatch::none();
                dispatcher::with_default(&quiet, || self.in_kept(at, f))
            }
        }
    }

    /// Runs `f` with the kept scene at `at` in the context's world's place, whether a copy plays
    /// or not. To `f`, none does.
    pub(crate) fn in_kept<R>(&mut self, at: usize, f: impl FnOnce(&mut Self) -> R) -> R {
        let mut kept = self.dev.kept.remove(at);
        let edited = self.dev.edited.take();
        kept.trade(self);
        let done = f(self);
        kept.trade(self);
        self.dev.edited = edited;
        self.dev.kept.insert(at, kept);
        self.share_with_all();
        done
    }

    /// Has the authors undo and redo in this world what `history`, scene `from`'s, holds.
    pub(crate) fn take_history(&mut self, history: SavedWorld, from: &str) {
        let open = &mut self.scene.scenes.open;
        self.scene.authors = history.restore(&mut self.world, Opaque::Keep, open, from);
    }

    /// Ends `author`'s gesture in every world that keeps edits.
    pub(crate) fn seal_kept(&mut self, author: &str) {
        let edited = self.dev.edited.iter_mut().map(|edited| &mut edited.authors);
        let kept = self.dev.kept.iter_mut().map(|kept| &mut kept.authors);
        for authors in edited.chain(kept) {
            authors.seal(author);
        }
    }
}
