//! Projects: the hub over the panels, a switch to another project, the recovery of unsaved edits
//! an earlier run kept, and a project's folders.

use std::fs;
use std::io::{self, Write};
use std::mem;
use std::path::{Path, PathBuf};
use std::process::Child;

use gg_engine::Context;
use gg_engine::dialog::{FileDialog, Picks};
use serde_json::Value;
use tracing::{info, warn};

use crate::codes;
use crate::file::Message;
use crate::hub::{self};

use super::{Closing, Game, Level};
#[cfg(doc)]
use gg_engine::Layer;

/// The extension of the snapshot a recovery restarts from, beside the one `gg run` kept, such as
/// `sandbox.restoring` beside `sandbox.recovery`.
pub(super) const RESTORING: &str = "restoring";

/// Unsaved edits an earlier run kept, as `gg run`'s event `recoverable` names them.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Kept {
    /// The snapshot that holds them.
    pub(super) snapshot: PathBuf,
    /// How long ago they were kept, in seconds, if gg could tell.
    pub(super) ago: Option<u64>,
}

impl Kept {
    /// What `recoverable` names, or `None` if it names no snapshot.
    pub(super) fn of(recoverable: &Value) -> Option<Self> {
        let snapshot = recoverable["snapshot"].as_str()?;
        Some(Self {
            snapshot: PathBuf::from(snapshot),
            ago: recoverable["kept_s"].as_u64(),
        })
    }
}

/// `seconds` ago, roughly, as the recovery prompt says it, such as ` 5 minutes ago`.
fn ago(seconds: u64) -> String {
    let (count, unit) = match seconds {
        0..60 => return " under a minute ago".to_owned(),
        60..3_600 => (seconds / 60, "minute"),
        3_600..86_400 => (seconds / 3_600, "hour"),
        _ => (seconds / 86_400, "day"),
    };
    let plural = if count == 1 { "" } else { "s" };
    format!(" {count} {unit}{plural} ago")
}

/// The project's folders, as its manifest names them.
///
/// - The asset root. The open scene's file is named from it.
/// - The scene folders. The dialogs start there when the open scene has no file.
/// - The start scene.
pub(super) struct Folders {
    pub(super) root: PathBuf,
    pub(super) scenes: Vec<PathBuf>,
    pub(super) start: Option<PathBuf>,
}

impl Game {
    /// Whether the hub shows over the panels.
    ///
    /// It shows while no project is open. It also shows from Open Project until the user goes back
    /// from it or another project opens.
    pub(super) fn hub_shows(&self) -> bool {
        self.dir.is_none() || self.hub.asked
    }

    /// Opens the project in `dir`, as the hub picked it, in place of the one open.
    ///
    /// - While no game has served, the project opens at once.
    /// - Otherwise it opens like a close of the editor goes, as [`close`](Self::close) says. The
    ///   prompt asks whether to save unsaved edits first. Once the close is granted, the switch
    ///   goes, as [`switch`](Self::switch) does.
    /// - The project already open opens nothing, and the hub gives way to it.
    /// - No project opens while a close is under way.
    pub(super) fn switch_to(&mut self, dir: PathBuf) {
        if self
            .dir
            .as_deref()
            .is_some_and(|open| hub::same(open, &dir))
        {
            self.hub.asked = false;
            return;
        }
        if self.closing != Closing::No {
            return;
        }
        self.switching = Some(dir);
        if self.close().is_continue() {
            self.closing = Closing::Granted;
        }
    }

    /// Opens the project in `dir` in place of the one open, if one is.
    ///
    /// - Lets go of the open project's game, closing its run's stdin, which ends the run. The run
    ///   goes on ending meanwhile. After a close granted, the run is told to `discard` first
    ///   ([`end_run`](Self::end_run)), so it keeps no snapshot of the edits the user dropped.
    /// - Logs what was measured of the open project's view, and empties the view. Otherwise the
    ///   view would show the old game's last frame until the new game's first, through the new
    ///   project's build.
    /// - Makes the layer the new project's, as it starts, except the hub, the Logs, the runs
    ///   ending and where the toolbar is. Notes the project opened, and starts its run, as
    ///   [`start`](Self::start) does.
    ///
    /// With `restore`, the project is the one open, and its run starts from that snapshot
    /// ([`recover`](Self::recover)). The run let go of then writes `discard`, like a close granted.
    pub(super) fn switch(&mut self, cx: &mut Context, dir: PathBuf, restore: Option<PathBuf>) {
        let discard = restore.is_some() || self.discards();
        self.disconnect();
        if let Some(child) = self.end_run(discard) {
            let ran = self.dir.clone().unwrap_or_default();
            self.ending.push((ran, child));
        }
        self.measures.report();
        cx.hide_pixels();
        let mut opened = Game::new(Some(dir.clone()), self.view.link.clone());
        opened.release = self.release;
        opened.hub = mem::take(&mut self.hub);
        opened.ending = mem::take(&mut self.ending);
        opened.logs = mem::take(&mut self.logs);
        opened.view.toolbar.placement = mem::take(&mut self.view.toolbar.placement);
        *self = opened;
        match &restore {
            Some(snapshot) => self.log(
                Level::Info,
                format!("Recovering the unsaved edits in {}", snapshot.display()),
            ),
            None => {
                info!(
                    code = codes::EDITOR_PROJECT.as_str(),
                    dir = %dir.display(),
                    "Opened a project"
                );
                self.log(
                    Level::Info,
                    format!("Opened the project in {}", dir.display()),
                );
            }
        }
        self.restore = restore;
        self.hub.opened(&dir);
        self.hub.save(cx);
        self.start();
    }

    /// Whether letting go of `gg run` now writes `discard` first: the user granted the close
    /// after saving or choosing Don't Save, or no game has served, so nothing was edited.
    /// Choosing Keep for recovery (`Closing::Kept`) leaves `discards()` false so `gg run` preserves
    /// the snapshot.
    pub(super) fn discards(&self) -> bool {
        self.closing.discards() || !self.served
    }

    /// Lets go of `gg run`, closing its stdin, which ends the run. Returns the run, still ending.
    ///
    /// It writes `discard` first if `discard`, so `gg run` keeps no snapshot for recovery.
    /// Otherwise it keeps unsaved edits for the next run to offer. Either way, one an earlier run
    /// kept stays until the recovery prompt is answered.
    pub(super) fn end_run(&mut self, discard: bool) -> Option<Child> {
        let (child, mut stdin) = self.run.take()?;
        if discard {
            // A run that already ended has no stdin to write to.
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a run that ended has no stdin, and then nothing needs the discard"
            )]
            let _ = writeln!(stdin, "discard");
        }
        drop(stdin);
        Some(child)
    }

    /// What the recovery prompt says of `kept`.
    pub(super) fn recovery_text(kept: &Kept) -> String {
        let ago = kept.ago.map(ago).unwrap_or_default();
        format!(
            "This project's last run ended with unsaved edits{ago}, as when the editor crashes or \
             is killed. Recover restarts the game from them, in place of what's open now. \
             Discard drops them."
        )
    }

    /// Restarts the project's run from the unsaved edits an earlier run kept, as the recovery
    /// prompt's Recover chose.
    ///
    /// - The snapshot moves to [`RESTORING`] beside it, so no later run offers it again or
    ///   replaces it as it ends. Each recovery's move replaces the last.
    /// - The run open is let go of with `discard`, as [`switch`](Self::switch) does to the same
    ///   project with the snapshot. What it edited is lost.
    /// - A snapshot that can't move says why, and the run open goes on.
    pub(super) fn recover(&mut self, cx: &mut Context) {
        let (Some(kept), Some(dir)) = (self.recoverable.take(), self.dir.clone()) else {
            return;
        };
        let restoring = kept.snapshot.with_extension(RESTORING);
        if let Err(error) = fs::rename(&kept.snapshot, &restoring) {
            let text = format!(
                "can't move {} to {}: {error}",
                kept.snapshot.display(),
                restoring.display()
            );
            warn!(code = codes::EDITOR_RECOVERY.as_str(), "{text}");
            self.log(Level::Error, text.clone());
            let title = "Can't recover the unsaved edits".to_owned();
            self.message = Some(Message { title, text });
            return;
        }
        self.switch(cx, dir, Some(restoring));
    }

    /// Drops the unsaved edits an earlier run kept, as the recovery prompt's Discard chose.
    pub(super) fn discard_kept(&mut self) {
        let Some(kept) = self.recoverable.take() else {
            return;
        };
        let shown = kept.snapshot.display();
        match fs::remove_file(&kept.snapshot) {
            Ok(()) => self.log(Level::Info, format!("Discarded the edits kept in {shown}")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                let text = format!("can't remove {shown}: {error}");
                warn!(code = codes::EDITOR_RECOVERY.as_str(), "{text}");
                self.log(Level::Warn, text);
            }
        }
    }

    /// Picks a project's manifest with the OS's dialog, from [`Layer::dev_ui`], and opens its
    /// project.
    ///
    /// The project opens as [`switch_to`](Self::switch_to) does. The hub says why if the
    /// manifest's folder isn't a project's or the manifest doesn't read.
    pub(super) fn browse(&mut self, cx: &mut Context) {
        let games = self.hub_games();
        let picked = cx.pick_file(&FileDialog {
            title: "Open a project's manifest",
            picks: Picks::Open,
            filter: Some(("Project manifests", &["ron"])),
            directory: games.as_deref(),
            file_name: Some(gg_api::Project::FILE),
        });
        let Some(picked) = picked else {
            return;
        };
        let dir = picked.parent().map(Path::to_owned).unwrap_or_default();
        let found = gg_api::Project::find(&dir).is_some_and(|found| found == dir);
        let read = gg_api::Project::read(&dir);
        match read {
            Ok(_) if found => self.switch_to(dir),
            Ok(_) => self.hub.refuse(format!(
                "{} isn't a game's project: its folder holds no Cargo.toml beside its manifest",
                dir.display()
            )),
            Err(failure) => self
                .hub
                .refuse(format!("[{}] {}", failure.code, failure.message)),
        }
    }

    /// Picks the folder for the hub's New Project with the OS's dialog, from [`Layer::dev_ui`],
    /// starting in `start`, and has the form make it there.
    pub(super) fn pick_folder(&mut self, cx: &mut Context, start: Option<&Path>) {
        let picked = cx.pick_file(&FileDialog {
            title: "Choose the folder to make the project in",
            picks: Picks::Folder,
            filter: None,
            directory: start,
            file_name: None,
        });
        if let Some(folder) = picked {
            self.hub.make_in(folder);
        }
    }

    /// The folder Open's dialog starts in: the open project's parent, else the workspace's games.
    fn hub_games(&self) -> Option<PathBuf> {
        let parent = self.dir.as_deref().and_then(Path::parent);
        parent.map(Path::to_owned).or_else(|| self.hub.games())
    }
}

/// The folders of the project in `dir`, as its manifest names them.
///
/// If the manifest doesn't read (`gg run` says why), `dir` is the asset root, with no scene
/// folders.
pub(super) fn folders(dir: &Path) -> Folders {
    match gg_api::Project::read(dir) {
        Ok(project) => Folders {
            root: project.assets_dir(dir),
            scenes: project.scene_dirs(dir),
            start: Some(project.start_path(dir)),
        },
        Err(_) => Folders {
            root: dir.to_owned(),
            scenes: Vec::new(),
            start: None,
        },
    }
}
