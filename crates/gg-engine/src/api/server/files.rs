//! Threads writing captures' PNGs and snapshots, and pruning their directories.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};

use gg_api::{Captured, Failure, Fitted, FrameShot, Framed, Heard, Refined, Snapshotted};
use gg_core::{Error, Result};

use super::connection::Reply;
use super::failure;
use super::view::{FilmShot, api_viewpoint, crop, scaled};
use crate::World;
use crate::codes;
use crate::package::Files;
use crate::render_thread::Shot;
use crate::scene_files::{Open, SceneFile};
use crate::snapshot::{self, Run};

/// How many newest PNGs the `captures` directory beside the executable keeps.
///
/// Captures without a path go there. Older PNGs are removed, earlier runs' PNGs too.
const KEPT_CAPTURES: usize = 32;

/// How many newest snapshots the `snapshots` directory beside the executable keeps.
///
/// Snapshots without a path go there. `gg run` removes its own snapshots, kept in a subdirectory of
/// its own.
const KEPT_SNAPSHOTS: usize = 8;

/// A snapshot for the writing thread. `ticks` is when it was taken.
pub(super) struct Taken {
    pub(super) world: World,
    /// The scene files the layers loaded, which the restored run watches.
    pub(super) scenes: Vec<SceneFile>,
    /// The scene files' texts the run keeps for its scene changes.
    pub(super) cached: Vec<SceneFile>,
    pub(super) open: Open,
    /// The scripts the layers loaded, each a path and its text as last applied.
    pub(super) scripts: Vec<(String, String)>,
    pub(super) mods: Vec<crate::luau::ModText>,
    /// Whether the world came from a lockstep host or a server. If so, the restored run writes no
    /// saves file either.
    pub(super) took: bool,
    /// The game's view's exposure value as its auto exposure adapted it, if it did.
    pub(super) exposure: Option<f32>,
    /// What the run was doing, with any world as edited it held. The restored run goes on doing it.
    pub(super) run: Run,
    pub(super) history: Option<snapshot::History>,
    /// The scenes besides the open one that authors edited.
    pub(super) kept: Vec<crate::layer::KeptScene>,
    /// The scene files' texts that a world as edited held aside keeps.
    pub(super) edited_cached: Vec<SceneFile>,
    /// The prefabs whose files hold a text the run refused.
    pub(super) refused: Vec<crate::Prefab>,
    /// Each layer's commands queued for the world as edited's next tick, by its name, bottom up.
    pub(super) queued: Vec<(&'static str, Vec<crate::reflect::Value>)>,
    /// Whether the simulation was paused. If so, the restored run is paused too.
    pub(super) paused: bool,
    pub(super) ticks: u64,
    /// The last accepted edit when the world was copied, even if others land during the write.
    pub(super) through: u64,
    pub(super) path: PathBuf,
    /// The scene's unsaved edits, checked only for a snapshot that quits.
    pub(super) unsaved: Option<bool>,
    /// Whether the scenes hold edits that their files lack ([`crate::scene_files::unsaved_edits`]).
    pub(super) unsaved_edits: bool,
    /// Whether the engine named the path (none given). If so, the directory is pruned.
    pub(super) named: bool,
    /// The layers' names, bottom up, which a snapshot records.
    pub(super) layers: Vec<&'static str>,
    /// Where the answer goes. `None` for a restart in place's snapshot, because its `patch`
    /// answers.
    pub(super) reply: Option<Reply>,
    /// For a snapshot the run waits for: told after the answer why the snapshot wasn't written, if
    /// it wasn't.
    pub(super) written: Option<Sender<Option<Failure>>>,
}

/// A capture for the PNG thread. `ticks` and `streaming` are its frame's.
pub(super) struct Png {
    pub(super) shot: Arc<Shot>,
    /// `None` for a pixel-only capture, which writes nothing.
    pub(super) path: Option<PathBuf>,
    /// The pixel of the whole view whose bytes the answer gives.
    pub(super) at: Option<[f64; 2]>,
    /// The part of the view the PNG keeps, and the most pixels of its longer side.
    pub(super) rect: Option<[u32; 4]>,
    pub(super) most_side: Option<u32>,
    /// Whether the engine named the path (none given). If so, the directory is pruned.
    pub(super) named: bool,
    pub(super) ticks: u64,
    pub(super) streaming: bool,
    /// How many paths each pixel had taken, if it showed paths traced.
    pub(super) paths: Option<u32>,
    pub(super) reply: Reply,
}

/// A `spectrogram` for the PNG thread, which reads and decodes the sound's file too.
pub(super) struct Hearing {
    /// The asset root confining the sound files and any `.sound` recordings they name.
    pub(super) root: PathBuf,
    /// The sound's file, and the one to compare it with, resolved from the asset root.
    pub(super) sound: PathBuf,
    pub(super) against: Option<PathBuf>,
    /// What of it to draw: all of it where not given.
    pub(super) seconds: Option<[f64; 2]>,
    pub(super) hz: Option<[f32; 2]>,
    pub(super) files: Files,
    pub(super) path: PathBuf,
    pub(super) size: [u32; 2],
    /// Whether the engine named the path (none given). If so, the directory is pruned.
    pub(super) named: bool,
    pub(super) reply: Reply,
}

/// A `fit_sound` for the PNG thread, which reads, decodes and fits the recording.
pub(super) struct Fitting {
    /// The asset root confining the recording and output sound file.
    pub(super) root: PathBuf,
    /// The recording as given, which the fit's first line names.
    pub(super) source: String,
    /// The recording's file and the sound file's, resolved from the asset root.
    pub(super) sound: PathBuf,
    pub(super) path: PathBuf,
    pub(super) tones: u32,
    pub(super) bands: u32,
    pub(super) files: Files,
    pub(super) reply: Reply,
}

/// A `refine_sound` for the PNG thread, which reads the sound file and recording, and refines it.
pub(super) struct Refining {
    /// The asset root confining the sound file, its recordings, the target, and the output.
    pub(super) root: PathBuf,
    /// The sound file's, the recording's and the refined file's, resolved from the asset root.
    pub(super) sound: PathBuf,
    pub(super) against: PathBuf,
    pub(super) path: PathBuf,
    pub(super) tries: u32,
    pub(super) files: Files,
    pub(super) reply: Reply,
}

/// A capture, a `frames`' frames into its directory, a sound's spectrogram, or a recording's fit or
/// a sound file's refining.
///
/// The frames are numbered from 1 and answered once all are written.
pub(super) enum Writing {
    Capture(Png),
    /// A view's light, for a PFM at `captured`'s path, and the answer once it's written.
    Light {
        light: Arc<gg_api::pfm::Image>,
        captured: Captured,
        reply: Reply,
    },
    Spectrogram(Hearing),
    Fit(Fitting),
    Refine(Refining),
    Frames {
        dir: PathBuf,
        shots: Vec<FilmShot>,
        reply: Reply,
    },
}

/// Writes `pngs`' captures and frames as PNGs, frames numbered from 1 (`frame-0001.png` on).
/// Answers each once written, or at its first failure, until the API drops.
pub(super) fn write_pngs(pngs: &Receiver<Writing>) {
    for writing in pngs {
        let png = match writing {
            Writing::Capture(png) => png,
            Writing::Light {
                light,
                captured,
                reply,
            } => {
                let path = captured.path.as_deref().expect("a light's file");
                let written = crate::dirs::write_whole(path, &gg_api::pfm::encode(&light));
                match written {
                    Ok(()) => reply.result(&captured),
                    Err(error) => {
                        reply.send(Err(failure(&unwritten(path, error.into()))));
                    }
                }
                continue;
            }
            Writing::Spectrogram(hearing) => {
                match heard(&hearing) {
                    Ok(heard) => hearing.reply.result(&heard),
                    Err(error) => hearing.reply.send(Err(failure(&error))),
                }
                continue;
            }
            Writing::Fit(fitting) => {
                match fitted(&fitting) {
                    Ok(fitted) => fitting.reply.result(&fitted),
                    Err(error) => fitting.reply.send(Err(failure(&error))),
                }
                continue;
            }
            Writing::Refine(refining) => {
                match refined(&refining) {
                    Ok(refined) => refining.reply.result(&refined),
                    Err(error) => refining.reply.send(Err(failure(&error))),
                }
                continue;
            }
            Writing::Frames { dir, shots, reply } => {
                let framed = (shots.into_iter().enumerate())
                    .map(|(at, back)| {
                        let path = dir.join(format!("frame-{:04}.png", at + 1));
                        write_png(&path, &back.shot, false)?;
                        let [width, height] = back.shot.size;
                        Ok(FrameShot {
                            path,
                            width,
                            height,
                            ticks: back.ticks,
                            streaming: back.streaming,
                            viewpoint: api_viewpoint(&back.viewpoint),
                        })
                    })
                    .collect::<Result<Vec<_>>>();
                match framed {
                    Ok(frames) => reply.result(&Framed { frames }),
                    Err(error) => reply.send(Err(failure(&error))),
                }
                continue;
            }
        };
        // `at` is a pixel of the whole view.
        let pixel = png.at.and_then(|at| pixel_at(&png.shot, at));
        let Some(shot) = crop(&png.shot, png.rect) else {
            let [width, height] = png.shot.size;
            let message = format!(
                "the view, of {width}x{height} pixels, has none of the rect {:?}",
                png.rect.unwrap_or_default()
            );
            png.reply
                .send(Err(Failure::new(codes::API_NO_VIEW, message)));
            continue;
        };
        let shot = match png.most_side {
            Some(most) => scaled(&shot, most),
            None => shot,
        };
        let [width, height] = shot.size;
        let written = (png.path.as_deref())
            .map_or(Ok(()), |path| write_png(path, &shot, png.named))
            .map(|()| Captured {
                path: png.path,
                width,
                height,
                pixel,
                ticks: png.ticks,
                streaming: png.streaming,
                paths: png.paths,
            });
        match written {
            Ok(captured) => png.reply.result(&captured),
            Err(error) => png.reply.send(Err(failure(&error))),
        }
    }
}

/// Reads, decodes and draws `hearing`'s sound, or compares it with its `against`, and writes its
/// PNG.
///
/// Fails with `asset.bad_sound` for a file that can't be read or decoded, and `api.capture_file`
/// for a PNG that can't be written.
fn heard(hearing: &Hearing) -> Result<Heard> {
    let sound = decoded(&hearing.files, &hearing.root, &hearing.sound)?;
    let against = (hearing.against.as_deref())
        .map(|against| decoded(&hearing.files, &hearing.root, against))
        .transpose()?;
    let whole = match &against {
        Some(against) => sound.shared(against),
        None => sound.whole(),
    };
    let span = crate::SoundSpan {
        seconds: hearing.seconds.unwrap_or(whole.seconds),
        hz: hearing.hz.unwrap_or(whole.hz),
    };
    let (shot, facts, compared) = match &against {
        Some(against) => {
            let comparison = sound.compare(against, hearing.size, span);
            let [ours, _] = comparison.images;
            let shot = Shot {
                size: ours.size,
                pixels: comparison.pixels,
            };
            (shot, ours.facts, Some(comparison.compared))
        }
        None => {
            let image = sound.draw(hearing.size, span);
            let shot = Shot {
                size: image.size,
                pixels: image.pixels,
            };
            (shot, image.facts, None)
        }
    };
    write_png(&hearing.path, &shot, hearing.named)?;
    let [width, height] = shot.size;
    Ok(Heard {
        path: hearing.path.clone(),
        width,
        height,
        facts,
        compared,
    })
}

/// Reads, decodes and fits `fitting`'s recording, writes the fit, and compares it with the
/// recording.
///
/// Fails with `asset.bad_sound` for a recording that can't be read, decoded or fitted, and like
/// [`write_sound`].
fn fitted(fitting: &Fitting) -> Result<Fitted> {
    let was = held(&fitting.path);
    let recording = decoded(&fitting.files, &fitting.root, &fitting.sound)?;
    let fit = recording.fit(fitting.tones, fitting.bands, &fitting.source)?;
    write_sound(&fitting.path, was, &fit.text)?;
    let sound = crate::DecodedSound::decode_within(
        &fitting.path,
        fit.text.into_bytes(),
        &fitting.files,
        &fitting.root,
    )?;
    // As `spectrogram` compares at its size.
    let comparison = sound.compare(&recording, [512, 256], sound.shared(&recording));
    Ok(Fitted {
        path: fitting.path.clone(),
        tones: fit.tones as u32,
        bands: fit.bands as u32,
        compared: comparison.compared,
    })
}

/// Reads `refining`'s sound file and recording, refines the file, writes it, and compares it with
/// the recording.
///
/// Fails with `asset.bad_sound` for a file that can't be read, decoded or rendered, and like
/// [`write_sound`].
fn refined(refining: &Refining) -> Result<Refined> {
    // Before the sound file is read, so a change right after counts too.
    let was = held(&refining.path);
    let recording = decoded(&refining.files, &refining.root, &refining.against)?;
    let most = crate::audio::MAX_MUSIC;
    let unread = |problem: &str| {
        let message = format!("the sound file {} {problem}", refining.sound.display());
        Error::new(codes::ASSET_BAD_SOUND, message)
    };
    // One byte past the most, so a longer file is refused.
    let bytes = (refining.files.read(&refining.sound, most + 1))
        .map_err(|error| unread("can't be read").with_source(error))?;
    if bytes.len() as u64 > most {
        return Err(unread(&format!("is past {most} bytes")));
    }
    let text = String::from_utf8(bytes).map_err(|_| unread("isn't UTF-8 text"))?;
    // Confine any `Layer::Recording` references inside the asset root before refining.
    crate::DecodedSound::decode_within(
        &refining.sound,
        text.as_bytes().to_vec(),
        &refining.files,
        &refining.root,
    )?;
    let refined = crate::refine_sound(&refining.sound, &text, &recording, refining.tries)?;
    let sound = crate::DecodedSound::decode_within(
        &refining.path,
        refined.text.as_bytes().to_vec(),
        &refining.files,
        &refining.root,
    )?;
    write_sound(&refining.path, was, &refined.text)?;
    // As `spectrogram` compares at its size.
    let comparison = sound.compare(&recording, [512, 256], sound.shared(&recording));
    Ok(Refined {
        path: refining.path.clone(),
        before_db: refined.before_db,
        numbers: refined.numbers as u32,
        changed: refined.changed as u32,
        tries: refined.tries,
        compared: comparison.compared,
    })
}

/// What the file at `path` holds, or `None` if it can't be read.
pub(super) fn held(path: &Path) -> Option<Vec<u8>> {
    fs::read(path).ok()
}

/// Writes `text`, which a fit or a search made, to the sound file at `path`, whole or not at all.
///
/// Fails with `api.sound_file` if it can't be written, or if the file no longer holds `was`, what
/// [`held`] gave as the work began: an edit saved meanwhile stays.
pub(super) fn write_sound(path: &Path, was: Option<Vec<u8>>, text: &str) -> Result<()> {
    let failed = |message: String| {
        Error::new(codes::API_SOUND_FILE, message).with_about(crate::assets::about_file(None, path))
    };
    if held(path) != was {
        return Err(failed(format!(
            "the sound file {} changed while this worked on it, so it keeps the change and takes \
             nothing of this: ask again, or give another `path`",
            path.display()
        )));
    }
    crate::dirs::write_whole(path, text.as_bytes()).map_err(|error| {
        failed(format!("can't write the sound file {}", path.display())).with_source(error)
    })
}

/// Reads and decodes the sound's file at `path`, confining any `.sound` recordings to `root`.
///
/// Fails with `asset.bad_sound` for a file that can't be read, is past the most music's file may
/// hold, or doesn't decode, and `asset.outside_root` if a recording escapes `root`.
fn decoded(files: &Files, root: &Path, path: &Path) -> Result<crate::DecodedSound> {
    let most = crate::audio::MAX_MUSIC;
    // One byte past the most, so a longer file is refused.
    let bytes = files.read(path, most + 1).map_err(|error| {
        let message = format!("the sound {} can't be read", path.display());
        Error::new(codes::ASSET_BAD_SOUND, message).with_source(error)
    })?;
    if bytes.len() as u64 > most {
        let message = format!(
            "the sound {} is more than {} MiB",
            path.display(),
            most >> 20
        );
        return Err(Error::new(codes::ASSET_BAD_SOUND, message));
    }
    crate::DecodedSound::decode_within(path, bytes, files, root)
}

/// The PNG's RGBA bytes of the pixel `at` falls in (`[x, y]` from the view's top left). `None`
/// outside the view.
pub(super) fn pixel_at(shot: &Shot, at: [f64; 2]) -> Option<[u8; 4]> {
    let [width, height] = shot.size;
    let [x, y] = at.map(f64::floor);
    // This keeps the index valid. Negative and non-finite positions were refused with the request.
    if !(0.0..f64::from(width)).contains(&x) || !(0.0..f64::from(height)).contains(&y) {
        return None;
    }
    let index = y as usize * width as usize + x as usize;
    shot.pixels.as_chunks::<4>().0.get(index).copied()
}

/// Writes `taken`'s snapshots of app `app` ([`snapshot::write`]), whole or not at all.
///
/// It makes the `snapshots` directory if needed. It answers each snapshot, until the API drops.
pub(super) fn write_snapshots(taken: &Receiver<Taken>, app: &str) {
    let mut logged = None;
    for Taken {
        world,
        scenes,
        cached,
        open,
        scripts,
        mods,
        took,
        exposure,
        run,
        history,
        kept,
        edited_cached,
        refused,
        queued,
        paused,
        ticks,
        through,
        path,
        unsaved,
        unsaved_edits,
        named,
        layers,
        reply,
        written: told,
    } in taken
    {
        let of = snapshot::Of {
            world: &world,
            scenes: &scenes,
            cached: &cached,
            open: &open,
            scripts: &scripts,
            mods: &mods,
            seen: None,
            took,
            sent: false,
            exposure,
        };
        let playback = snapshot::Playback {
            paused,
            queued: &queued,
            unsaved: Some(unsaved_edits),
            history: history.as_ref(),
            kept: &kept,
            edited_cached: &edited_cached,
            refused: &refused,
        };
        let written = snapshot::write_paused(&of, &run, playback, app, &layers, ticks);
        let written = written.and_then(|text| {
            if path.parent() == Some(crate::beside_exe("snapshots").as_path()) {
                fs::create_dir_all(crate::beside_exe("snapshots")).map_err(|error| {
                    let message = format!("can't make the directory of {}", path.display());
                    Error::new(codes::SNAPSHOT_FILE, message).with_source(error)
                })?;
            }
            snapshot::save(&path, &text)?;
            // A failed write leaves the previous boundary in effect. A periodic snapshot of
            // an unchanged edit log needs no new line.
            if through > 0
                && logged
                    .as_ref()
                    .is_none_or(|(file, edit)| file != &path || *edit != through)
            {
                tracing::info!(
                    target: gg_core::log::EDIT_RECEIPTS,
                    code = gg_api::events::API_SNAPSHOTTED,
                    path = %path.display(),
                    through,
                    "Saved a snapshot with edits"
                );
                logged = Some((path.clone(), through));
            }
            if named && let Some(dir) = path.parent() {
                prune(dir, "snapshot", KEPT_SNAPSHOTS);
            }
            Ok(text.len() as u64)
        });
        let failed = written.as_ref().err().map(failure);
        match (written, reply) {
            (Ok(bytes), Some(reply)) => reply.result(&Snapshotted {
                path,
                ticks,
                entities: world.entities(None).map_or(0, |entities| entities.len()),
                bytes,
                unsaved,
            }),
            (Err(error), Some(reply)) => reply.send(Err(failure(&error))),
            (_, None) => {}
        }
        if let Some(told) = told {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the waiter may have stopped waiting"
            )]
            let _ = told.send(failed);
        }
    }
}

/// Why the capture at `path` wasn't written.
fn unwritten(path: &Path, error: Box<dyn std::error::Error + Send + Sync>) -> Error {
    let message = format!("can't write the capture {}", path.display());
    Error::new(codes::API_CAPTURE_FILE, message)
        .with_about(crate::assets::about_file(None, path))
        .with_source(error)
}

/// Writes `shot` as an 8-bit RGB PNG at `path`, quickly compressed, whole or not at all.
///
/// It makes the `captures` directory if needed. The pixels are sRGB, which readers assume for a
/// PNG without a chunk saying otherwise. Alpha is dropped, because the view shows opaque.
///
/// Fails with `api.capture_file`.
fn write_png(path: &Path, shot: &Shot, named: bool) -> Result<()> {
    let failed = |error| unwritten(path, error);
    let [width, height] = shot.size;
    let (pixels, _) = shot.pixels.as_chunks::<4>();
    let rgb: Vec<u8> = (pixels.iter())
        .flat_map(|&[r, g, b, _]| [r, g, b])
        .collect();
    let mut data = Vec::new();
    let mut encoder = png::Encoder::new(&mut data, width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    // Fast compression writes a 1280 by 720 view in 0.05 s rather than 0.17, with a file some 30%
    // larger. Agents ask often.
    encoder.set_compression(png::Compression::Fast);
    let encoded = encoder.write_header().and_then(|mut writer| {
        writer.write_image_data(&rgb)?;
        writer.finish()
    });
    encoded.map_err(|error| failed(error.into()))?;
    let captures = crate::beside_exe("captures");
    if path.parent() == Some(captures.as_path()) {
        fs::create_dir_all(&captures).map_err(|error| failed(error.into()))?;
    }
    crate::dirs::write_whole(path, &data).map_err(|error| failed(error.into()))?;
    if named && let Some(dir) = path.parent() {
        prune(dir, "png", KEPT_CAPTURES);
    }
    Ok(())
}

/// Removes `dir`'s engine-named files ([`engine_named`]) with `extension`, except the newest `keep`
/// by last write.
///
/// Client-named files and subdirectories stay. A file that can't be removed, such as one a client
/// reads on Windows, waits for the next prune.
pub(super) fn prune(dir: &Path, extension: &str, keep: usize) {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter(|entry| engine_named(&entry.file_name().to_string_lossy(), extension))
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    // Newest first; names break ties.
    files.sort_by(|a, b| b.cmp(a));
    for (_, path) in files.into_iter().skip(keep) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: a file left behind harms nothing"
        )]
        let _ = fs::remove_file(path);
    }
}

/// Whether `name`, with `extension`, is a name the engine gives a capture or snapshot without a
/// path.
///
/// Such a name is the session file's stem (app and process), then the number, as in
/// `sandbox-4242-7.png`.
pub(super) fn engine_named(name: &str, extension: &str) -> bool {
    let Some(stem) = name
        .strip_suffix(extension)
        .and_then(|stem| stem.strip_suffix('.'))
    else {
        return false;
    };
    let mut parts = stem.rsplitn(3, '-');
    let numbered = |part: Option<&str>| {
        part.is_some_and(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    };
    numbered(parts.next())
        && numbered(parts.next())
        && parts.next().is_some_and(|app| !app.is_empty())
}
