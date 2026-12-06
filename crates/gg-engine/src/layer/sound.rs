//! Sounds and music: adding them, playing them, and the buses' volumes.

use std::path::Path;
#[cfg(feature = "dev")]
use std::time::SystemTime;
use std::time::{Duration, Instant};

use gg_core::Result;
use tracing::{debug, info};

use super::Context;
#[cfg(doc)]
use crate::World;
use crate::assets;
use crate::audio::{self, Bus, Music, Place, Sound, SoundOptions};
use crate::luau::saves;
use crate::perf;

impl Context {
    /// Loads the audio file at `path` (WAV, Ogg Vorbis, FLAC or MP3) as a sound, decoded whole
    /// into memory, or renders the sound file there (a `.sound` file: tones, noise and recordings
    /// as text, which gg-engine's `audio/synth.rs` describes).
    ///
    /// Ticks queue it with [`World::play_sound`]. Layers play it with
    /// [`play_sound`](Self::play_sound).
    ///
    /// A relative `path` is from the asset root ([`resolve_path`](Self::resolve_path)). `name`
    /// names it in errors and the log, and to scripts, whose `gg.play_sound` plays it by name. The
    /// add logs `asset.sound_loaded` at the debug level, with its time. A file added again, by any
    /// form of its path, gives the first sound. In a development run serving the tool API, the
    /// sound decodes again as its file changes, and its next play plays the new file. A change
    /// that doesn't decode warns and keeps the old sound.
    ///
    /// Windowed and embedded runs play sound (ARCHITECTURE.md's Audio). The first sound loaded
    /// opens the default output device, so a game without sounds opens none. A run that can't
    /// open one plays none, warning `audio.no_output`, and tries again every 5 s. Headless runs,
    /// replays and tests play none.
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
        let path = self.resolve_path(path);
        let path = path.as_path();
        let file = self.files.file_of(path);
        if let Some(&sound) = file.as_ref().and_then(|file| self.loaded.sounds.get(file)) {
            return Ok(sound);
        }
        let started = Instant::now();
        #[cfg(feature = "dev")]
        let read_at = SystemTime::now();
        let decoded = audio::decode(name, path, &self.files)?;
        // Time the load before the output opens for the first sound, which logs `audio.opened`.
        let ms = perf::millis(started.elapsed());
        self.audio.open();
        let sound = self.audio.add_takes(name, decoded.data, decoded.takes);
        #[cfg(feature = "dev")]
        self.watch_sound(sound, name, path, decoded.files, read_at);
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
        self.play_sound_with(sound, place, SoundOptions::default());
    }

    /// Like [`play_sound`](Self::play_sound), at the volume and pitch `options` give.
    ///
    /// # Panics
    ///
    /// - If `sound` is another context's.
    /// - If `options`' volume isn't finite, or its pitch isn't a finite number above 0.
    pub fn play_sound_with(&mut self, sound: Sound, place: Place, options: SoundOptions) {
        if let Some(refused) = options.refused() {
            panic!("{refused}");
        }
        self.audio.play(sound, place, options, &self.world);
    }

    /// Loads the audio file at `path` (WAV, Ogg Vorbis, FLAC or MP3) as music for
    /// [`play_music`](Self::play_music).
    ///
    /// It's read whole, still compressed, and decoded as it plays on a kira thread, so a long
    /// piece takes little memory.
    ///
    /// It's like [`add_sound`](Self::add_sound) in its path, naming, adding again, reloading and
    /// output. It logs `asset.music_loaded` instead, and a play crossfades to a changed file from
    /// where it was.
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
        let path = self.resolve_path(path);
        let path = path.as_path();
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
    /// so a layer can call it each frame. Ticks queue music with
    /// [`World::play_music`](crate::World::play_music), which plays like this once the tick has
    /// run. While the run is stopped (`--stopped`, the tool API's `stop`), nothing plays. Once the
    /// run plays, the layers' last music starts from its start, fading in over its fade.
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
    /// nothing. So a layer can set it each frame, like a menu ducking the music does. Ticks queue
    /// volumes with [`World::set_volume`](crate::World::set_volume).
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

    /// Plays `sound` from `seconds[0]` to `seconds[1]` of it, looping if `looping`, to listen to
    /// it: the editor's spectrogram window does. Development builds only.
    ///
    /// It replaces any sound listened to before. It plays on the main bus, outside the run, so
    /// neither pausing, stopping nor the time scale touch it. `seconds` is kept within the sound,
    /// at least a frame long. Opens the output if it isn't yet; a run without sound plays nothing.
    /// Warns `audio.not_heard` if the mixer is full.
    #[cfg(feature = "dev")]
    pub fn listen(&mut self, sound: &audio::DecodedSound, seconds: [f64; 2], looping: bool) {
        self.audio.open();
        self.audio.listen(sound, seconds, looping);
    }

    /// Where the sound [`listen`](Self::listen) plays is, in seconds from its start. `None` once
    /// it ended or stopped, or when nothing plays.
    #[cfg(feature = "dev")]
    pub fn listening(&self) -> Option<f64> {
        self.audio.listening()
    }

    /// Stops the sound [`listen`](Self::listen) plays, if any.
    #[cfg(feature = "dev")]
    pub fn stop_listening(&mut self) {
        self.audio.stop_listening();
    }

    /// Plays and empties what the world's ticks queued, once each tick has run.
    ///
    /// That is the sounds ([`World::play_sound`]), the music ([`World::play_music`]) and the
    /// volumes ([`World::set_volume`]). Then it applies what the scripts asked of the run: to save
    /// what they saved, and to quit.
    pub(crate) fn play_queued(&mut self) {
        self.audio.play_queued(&mut self.world);
        self.follow_scripts();
    }

    /// Like [`play_queued`](Self::play_queued), but skips the sounds in `played` and adds what it
    /// plays to them.
    ///
    /// `played` holds the sounds that earlier runs of a tick played, when rollback reruns it.
    pub(crate) fn play_queued_again(&mut self, played: &mut Vec<Sound>) {
        self.audio.play_queued_again(&mut self.world, played);
        self.follow_scripts();
    }

    /// Has what plays follow `stopped` and `paused` ([`Playback`](audio::Playback)), and fog
    /// draw while the game isn't stopped.
    #[cfg(feature = "dev")]
    pub(crate) fn follow_playback(&mut self, stopped: bool, paused: bool) {
        self.stopped = stopped;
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

impl Context {
    /// Applies what the scripts asked of the run in the tick, taking it: writes their saves to
    /// the player's data folder, and ends the run like [`exit`](Self::exit).
    ///
    /// A run that keeps no state writes nothing. Nor does a run that took a lockstep host's or a
    /// server's world (`took_world`), whose saves are that run's: the player's own file stays as it
    /// was. Such a run that keeps state logs `script.unsaved` at its first save. A write that fails
    /// warns `script.bad_saves`, and the run goes on.
    fn follow_scripts(&mut self) {
        let asked = saves::take_asked(&mut self.world);
        if asked.save && self.took_world {
            if self.state.is_some() && !std::mem::replace(&mut self.told_unsaved, true) {
                info!(
                    code = "script.unsaved",
                    file = saves::FILE,
                    "The scripts saved, but this run writes no saves file: its world, saves \
                     included, came from a lockstep host or a server. The player's own file stays \
                     as it was"
                );
            }
        } else if asked.save
            && let Some(line) = saves::line(&self.world)
            && let Err(error) = self.save_state(saves::FILE, line.as_bytes())
        {
            saves::unsaved(&error);
        }
        if asked.quit {
            self.exit();
        }
    }

    /// Puts the scripts' saves that the player's data folder holds into the world, as a run
    /// starts. A run that keeps no state (headless, tests) has none.
    pub(crate) fn read_script_saves(&mut self) {
        let read = self.read_state(saves::FILE);
        saves::read(&mut self.world, read);
    }
}

#[cfg(test)]
mod tests {
    use crate::Context;
    use crate::audio;
    use crate::dirs::tests::Scratch;

    /// A sound's, music's or music folder's relative path is from the asset root, not the working
    /// directory. So it names the file its absolute path names.
    #[test]
    fn a_sound_s_and_music_s_relative_paths_are_from_the_asset_root() {
        let scratch = Scratch::new("sound-relative");
        let root = scratch.0.clone();
        std::fs::create_dir_all(root.join("sounds")).expect("a directory");
        std::fs::create_dir_all(root.join("music")).expect("a directory");
        let wav = audio::tests::wav(&[0; 480]);
        std::fs::write(root.join("sounds/chime.wav"), &wav).expect("a WAV");
        std::fs::write(root.join("music/theme.wav"), &wav).expect("a WAV");
        let mut cx = Context::seeded(0).root(root.clone());
        let chime = cx.add_sound("chime", "sounds/chime.wav").expect("a sound");
        let absolute = root.join("sounds/chime.wav");
        assert_eq!(cx.add_sound("again", &absolute).expect("it again"), chime);
        let theme = cx.add_music("theme", "music/theme.wav").expect("music");
        let folder = cx.add_music_folder("music").expect("the folder");
        assert_eq!(folder, [theme], "the root's music, once");
    }
}
