//! Sounds and music: adding them, playing them, and the buses' volumes.

use std::path::Path;
#[cfg(feature = "dev")]
use std::time::SystemTime;
use std::time::{Duration, Instant};

use gg_core::{Error, Result};
use tracing::{debug, info};

use super::Context;
#[cfg(doc)]
use crate::World;
use crate::assets;
use crate::audio::{self, Bus, Music, Place, Sound};
use crate::perf;

impl Context {
    /// Loads the audio file at `path` (WAV, Ogg Vorbis, FLAC or MP3) as a sound, decoded whole
    /// into memory.
    ///
    /// Ticks queue it with [`World::play_sound`]. Layers play it with
    /// [`play_sound`](Self::play_sound).
    ///
    /// `name` names it in errors and the log, and to scripts, whose `gg.play_sound` plays it by
    /// name. The add logs `asset.sound_loaded` at the debug level, with its time. A file added
    /// again, by any form of its path, gives the first sound. In a development run serving the
    /// tool API, the sound decodes again as its file changes, and its next play plays the new file.
    /// A change that doesn't decode warns and keeps the old sound.
    ///
    /// Windowed and embedded runs play sound (ARCHITECTURE.md's Audio). The first sound loaded
    /// opens the default output device, so a game without sounds opens none. A run that can't
    /// open one plays none, warning `audio.no_output`. Headless runs, replays and tests play none.
    /// The tool API's `pause` holds what plays, and `stop` stops it.
    ///
    /// Fails with `engine.bad_sound` if the file can't be read, isn't a regular file, is over
    /// 16 MiB, doesn't decode, or decodes past 2²⁴ frames (some 6 minutes at 48 kHz). A sound past
    /// that limit is refused as it passes it. Longer audio is music, which
    /// [`add_music`](Self::add_music) streams.
    pub fn add_sound(&mut self, name: &str, path: impl AsRef<Path>) -> Result<Sound> {
        // `ping` reports the load, so `gg run` gives the load longer than a hang.
        #[cfg(feature = "dev")]
        let _loading = crate::api::loading();
        let path = path.as_ref();
        let file = self.files.file_of(path);
        if let Some(&sound) = file.as_ref().and_then(|file| self.loaded.sounds.get(file)) {
            return Ok(sound);
        }
        let started = Instant::now();
        #[cfg(feature = "dev")]
        let read_at = SystemTime::now();
        let data = audio::decode(name, path, &self.files)?;
        // Time the load before the output opens for the first sound, which logs `audio.opened`.
        let ms = perf::millis(started.elapsed());
        self.audio.open();
        let sound = self.audio.add(name, data);
        #[cfg(feature = "dev")]
        self.watch_sound(sound, name, path, read_at);
        if let Some(file) = file {
            self.loaded.sounds.insert(file, sound);
        }
        // Log at the debug level, because a game may add many.
        debug!(
            code = "asset.sound_loaded",
            sound = &*assets::name_of(self.root.as_deref(), path),
            ms,
            "Sound loaded"
        );
        Ok(sound)
    }

    /// Adds each audio file in `folder` and the folders inside it as a sound, and returns them in
    /// the order of their names.
    ///
    /// An audio file is a file whose extension is `wav`, `ogg`, `flac` or `mp3`, in any case. Each
    /// is named by its path within `folder`, without the extension, `/` between parts:
    /// `sounds/coin.wav` is `coin`. Scripts' `gg.play_sound` plays it by that name. Each is added
    /// like [`add_sound`](Self::add_sound) adds it. A folder not there holds none.
    ///
    /// A file added to the folder later loads only as the layer adds the folder again, such as
    /// when `gg run` restarts the game.
    ///
    /// # Errors
    ///
    /// - `engine.bad_sound` if the folder, or a folder inside it, can't be read.
    /// - Any error of [`add_sound`](Self::add_sound), at the first sound that fails.
    pub fn add_sounds(&mut self, folder: impl AsRef<Path>) -> Result<Vec<Sound>> {
        let folder = folder.as_ref();
        let audio = |path: &Path| assets::has_extension(path, &["wav", "ogg", "flac", "mp3"]);
        let paths = self.files_in(folder, audio).map_err(|error| {
            let message = format!("can't read the sounds in {}: {error}", folder.display());
            Error::new("engine.bad_sound", message)
        })?;
        let mut sounds = Vec::with_capacity(paths.len());
        for path in paths {
            let name = super::adds::named_within(folder, &path);
            sounds.push(self.add_sound(&name, &path)?);
        }
        Ok(sounds)
    }

    /// Plays `sound` now from `place` ([`Place`]), in a run that plays sound
    /// ([`add_sound`](Self::add_sound)).
    ///
    /// It's for a layer's UI. Ticks queue their sounds with [`World::play_sound`]. Past 128 sounds
    /// at once, it's dropped, warning `audio.full`. A paused or stopped run doesn't play it.
    ///
    /// # Panics
    ///
    /// If `sound` is another context's.
    pub fn play_sound(&mut self, sound: Sound, place: Place) {
        self.audio.play(sound, place, &self.world);
    }

    /// Loads the audio file at `path` (WAV, Ogg Vorbis, FLAC or MP3) as music for
    /// [`play_music`](Self::play_music).
    ///
    /// It's read whole, still compressed, and decoded as it plays on a kira thread, so a long
    /// piece takes little memory.
    ///
    /// It's like [`add_sound`](Self::add_sound) in naming, adding again, reloading and output. It
    /// logs `asset.music_loaded` instead, and a play crossfades to a changed file from where it
    /// was.
    ///
    /// Fails with `engine.bad_music` if the file can't be read, isn't a regular file or is over
    /// 64 MiB. It also fails unless the file is WAV, Ogg Vorbis, FLAC or MP3 of one or two
    /// channels that states its rate and length and holds a frame whose first packet decodes.
    /// Later packets decode as it plays. A failure there warns `audio.music_failed` and stops it.
    /// A file decoding fewer frames than it states plays silence to its stated end, warning
    /// `audio.music_short` once a play.
    pub fn add_music(&mut self, name: &str, path: impl AsRef<Path>) -> Result<Music> {
        // `ping` reports the load, so `gg run` gives the load longer than a hang.
        #[cfg(feature = "dev")]
        let _loading = crate::api::loading();
        let path = path.as_ref();
        let file = self.files.file_of(path);
        if let Some(&music) = file.as_ref().and_then(|file| self.loaded.music.get(file)) {
            return Ok(music);
        }
        let started = Instant::now();
        #[cfg(feature = "dev")]
        let read_at = SystemTime::now();
        let encoded = audio::read_music(name, path, &self.files)?;
        // Time the load before the output opens, like for a sound.
        let ms = perf::millis(started.elapsed());
        self.audio.open();
        let music = self.audio.add_music(name, encoded);
        #[cfg(feature = "dev")]
        self.watch_music(music, name, path, read_at);
        if let Some(file) = file {
            self.loaded.music.insert(file, music);
        }
        info!(
            code = "asset.music_loaded",
            music = &*assets::name_of(self.root.as_deref(), path),
            ms,
            "Music loaded"
        );
        Ok(music)
    }

    /// Plays `music` looping in place of what plays (`None` for silence), in a run that plays
    /// sound ([`add_music`](Self::add_music)).
    ///
    /// The old music fades out over `fade` as `music` fades in from its start, on the music bus. A
    /// zero fade takes kira's 10 ms, to avoid a click. Playing what already plays changes nothing,
    /// so a layer can call it each frame. Ticks don't play music. A layer reading the world as it
    /// updates does. While the run is stopped (`--stopped`, the tool API's `stop`), nothing plays.
    /// Once the run plays, the layers' last music starts from its start, fading in over its fade.
    ///
    /// # Panics
    ///
    /// If `music` is another context's.
    pub fn play_music(&mut self, music: Option<Music>, fade: Duration) {
        self.audio.play_music(music, fade);
    }

    /// The last music given to [`play_music`](Self::play_music), even in a run without sound.
    pub fn music_playing(&self) -> Option<Music> {
        self.audio.music_playing()
    }

    /// Fades `bus`'s volume to `volume` over `fade`, like [`play_music`](Self::play_music)'s
    /// fades.
    ///
    /// 1 is full, 0.5 half (about -6 dB), 0 or less silent. Each bus starts at 1 and keeps its
    /// volume for the run, even without sound. Setting the volume the bus is heading to changes
    /// nothing. So a layer can set it each frame, like a menu ducking the music does.
    ///
    /// # Panics
    ///
    /// If `volume` isn't a finite number.
    pub fn set_volume(&mut self, bus: Bus, volume: f32, fade: Duration) {
        self.audio.set_volume(bus, volume, fade);
    }

    /// `bus`'s volume as last set with [`set_volume`](Self::set_volume).
    pub fn volume(&self, bus: Bus) -> f32 {
        self.audio.volume(bus)
    }

    /// Plays and empties the sounds the world's ticks queued ([`World::play_sound`]), once each
    /// tick has run.
    pub(crate) fn play_queued(&mut self) {
        self.audio.play_queued(&mut self.world);
    }

    /// Like [`play_queued`](Self::play_queued), but skips the sounds in `played` and adds what it
    /// plays to them.
    ///
    /// `played` holds the sounds that earlier runs of a tick played, when rollback reruns it.
    pub(crate) fn play_queued_again(&mut self, played: &mut Vec<Sound>) {
        self.audio.play_queued_again(&mut self.world, played);
    }

    /// Has what plays follow `stopped` and `paused` ([`Playback`](audio::Playback)).
    #[cfg(feature = "dev")]
    pub(crate) fn follow_playback(&mut self, stopped: bool, paused: bool) {
        let playback = if stopped {
            audio::Playback::Stopped
        } else if paused {
            audio::Playback::Paused
        } else {
            audio::Playback::Playing
        };
        self.audio.follow(playback);
    }

    /// Does nothing, because a build without `dev` neither pauses nor stops.
    #[cfg(not(feature = "dev"))]
    pub(crate) fn follow_playback(&mut self, _stopped: bool, _paused: bool) {}
}
