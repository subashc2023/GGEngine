//! The Assets panel's thumbnails of textures, models and sounds ([`gg_engine::Thumbnails`]), drawn
//! on a thread of their own, one at a time, of the cells shown.
//!
//! - A cell shown without its thumbnail asks for it. The thread draws the first cell asked for in a
//!   frame, top first, once it's done with the last. So cells scrolled past are never drawn.
//! - The thread keeps them on disk, in the editor's cache directory, and a kept one is read back.
//! - A thumbnail is drawn again once a file it was drawn from changes, as the panel lists again.
//! - Only the entries listed keep theirs in memory, so another folder's are read back from disk.
//! - The thread stops its renderer after [`REST`] without a thumbnail, and ends with the panel.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, SystemTime};

use gg_engine::egui::{self, ColorImage, TextureHandle, TextureOptions};
use gg_engine::{Thumbnail, has_thumbnail};
use tracing::{debug, warn};

use crate::codes;

/// A thumbnail's longer side, in pixels: a cell's 48-point icon at more than 2 pixels a point.
pub(crate) const SIDE: u32 = 128;

/// How long the thread keeps its models' renderer, and its Vulkan device, without a thumbnail.
const REST: Duration = Duration::from_secs(30);

/// The app whose cache directory keeps the thumbnails: the editor's [`App`](gg_engine::App) name,
/// so they're beside its pipeline cache.
const APP: &str = "Editor";

/// The thumbnails of the files the panel lists, and the thread that draws them.
#[derive(Default)]
pub(crate) struct Thumbnails {
    known: HashMap<PathBuf, Known>,
    /// The files shown this frame without a thumbnail, in the order drawn.
    wanted: Vec<PathBuf>,
    /// The file the thread is drawing.
    asked: Option<PathBuf>,
    /// Started with the first file asked for.
    thread: Option<Drawer>,
}

/// The thread's ends: files to draw, and what it drew.
struct Drawer {
    asks: Sender<PathBuf>,
    answers: Receiver<(PathBuf, Result<Option<Thumbnail>, String>)>,
}

enum Known {
    /// Shown. `thumbnail` holds its files' stamps, without its pixels, which `texture` holds.
    Drawn {
        texture: TextureHandle,
        thumbnail: Thumbnail,
    },
    /// It has none, as of the file's modified time and length then: the cell keeps its icon.
    Failed(Option<(SystemTime, u64)>),
}

impl Known {
    /// Whether it still holds for its files.
    fn is_current(&self, path: &Path) -> bool {
        match self {
            Self::Drawn { thumbnail, .. } => thumbnail.is_current(),
            Self::Failed(stamp) => *stamp == stamp_of(path),
        }
    }
}

/// `path`'s modified time and length, if it has them.
fn stamp_of(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

impl Thumbnails {
    /// Takes what the thread drew, as textures of `ctx`. Called each frame before the cells.
    pub(crate) fn take(&mut self, ctx: &egui::Context) {
        let Some(thread) = &self.thread else {
            return;
        };
        while let Ok((path, drawn)) = thread.answers.try_recv() {
            if self.asked.as_ref() == Some(&path) {
                self.asked = None;
            }
            let known = match drawn {
                Ok(Some(mut thumbnail)) => {
                    let size = thumbnail.size.map(|side| side as usize);
                    let image = ColorImage::from_rgba_unmultiplied(size, &thumbnail.pixels);
                    let name = format!("gg editor thumbnail {}", path.display());
                    let texture = ctx.load_texture(name, image, TextureOptions::LINEAR);
                    thumbnail.pixels = Vec::new();
                    Known::Drawn { texture, thumbnail }
                }
                Ok(None) => Known::Failed(stamp_of(&path)),
                Err(why) => {
                    debug!(path = %path.display(), "No thumbnail: {why}");
                    Known::Failed(stamp_of(&path))
                }
            };
            self.known.insert(path, known);
        }
    }

    /// The thumbnail of the file at `path`, shown this frame, and its size in pixels.
    ///
    /// Asks for it if it's not known and the file has one.
    pub(crate) fn of(&mut self, path: &Path) -> Option<(&TextureHandle, [u32; 2])> {
        match self.known.get(path) {
            Some(Known::Drawn { texture, thumbnail }) => Some((texture, thumbnail.size)),
            Some(Known::Failed(_)) => None,
            None => {
                let asked = self.asked.as_deref() == Some(path);
                if !asked && has_thumbnail(path) {
                    self.wanted.push(path.to_path_buf());
                }
                None
            }
        }
    }

    /// Has the thread draw the first file asked for this frame, if it's drawing none. Called each
    /// frame after the cells. `ctx` repaints when the thread is done.
    pub(crate) fn ask(&mut self, ctx: &egui::Context) {
        let wanted = std::mem::take(&mut self.wanted);
        let Some(first) = wanted.into_iter().next() else {
            return;
        };
        if self.asked.is_some() {
            return;
        }
        let thread = self.thread.get_or_insert_with(|| start(ctx.clone()));
        if thread.asks.send(first.clone()).is_ok() {
            self.asked = Some(first);
        }
    }

    /// Forgets the thumbnails of files not in `listed`, and those whose files changed, so they're
    /// asked for again.
    pub(crate) fn keep<'a>(&mut self, listed: impl Iterator<Item = &'a Path>) {
        let listed: std::collections::HashSet<&Path> = listed.collect();
        (self.known)
            .retain(|path, known| listed.contains(path.as_path()) && known.is_current(path));
    }

    /// Whether the file at `path` has its thumbnail.
    #[cfg(test)]
    pub(crate) fn has(&self, path: &Path) -> bool {
        matches!(self.known.get(path), Some(Known::Drawn { .. }))
    }

    /// Whether the thread is drawing or anything is asked for.
    #[cfg(test)]
    pub(crate) fn busy(&self) -> bool {
        self.asked.is_some()
    }
}

/// Starts the thread, which repaints `ctx` as it answers.
///
/// Tests' threads keep nothing on disk.
fn start(ctx: egui::Context) -> Drawer {
    let (asks, asked) = mpsc::channel::<PathBuf>();
    let (answer, answers) = mpsc::channel();
    let spawned = thread::Builder::new()
        .name("gg editor thumbnails".into())
        .spawn(move || {
            let mut thumbnails = if cfg!(test) {
                gg_engine::Thumbnails::in_dir(None)
            } else {
                gg_engine::Thumbnails::new(APP)
            };
            loop {
                match asked.recv_timeout(REST) {
                    Ok(path) => {
                        let drawn = thumbnails.of(&path, SIDE);
                        if answer
                            .send((path, drawn.map_err(|error| format!("{error:#}"))))
                            .is_err()
                        {
                            return;
                        }
                        ctx.request_repaint();
                    }
                    Err(RecvTimeoutError::Timeout) => thumbnails.rest(),
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        });
    if let Err(error) = spawned {
        warn!(
            code = codes::EDITOR_NO_THUMBNAILS.as_str(),
            "The thumbnails' thread can't start: {error}"
        );
    }
    Drawer { asks, answers }
}
