//! Sounds and music: adding them, playing them, and the buses' volumes.

use std::path::{Path, PathBuf};
#[cfg(feature = "dev")]
use std::time::SystemTime;
use std::time::{Duration, Instant};

use gg_core::Result;
use gg_world::WorldInternal;
use tracing::{debug, info};

use super::Context;
use crate::World;
use crate::asks::Asks;
use crate::assets;
use crate::audio::own::Own;
use crate::audio::{self, Bus, Decoded, Music, Place, Sound, SoundOptions};
use crate::codes;
use crate::luau::saves;
use crate::package::Files;
use crate::{jobs, perf, rumble};

pub(super) struct Pending {
    tick: u64,
    asked: Asks,
    mix: audio::Mix,
}

/// A sound's file, read and decoded.
struct ReadSound {
    decoded: Decoded,
    /// How long that took.
    ms: f64,
    /// When it was read, for [`Context::watch_sound`].
    #[cfg(feature = "dev")]
    at: SystemTime,
}

impl ReadSound {
    fn new(name: &str, path: &Path, files: &Files) -> Result<Self> {
        let started = Instant::now();
        #[cfg(feature = "dev")]
        let at = SystemTime::now();
        let decoded = audio::decode(name, path, files)?;
        Ok(Self {
            decoded,
            ms: perf::millis(started.elapsed()),
            #[cfg(feature = "dev")]
            at,
        })
    }
}

impl Context {
    /// Loads the audio file at `path` (WAV, Ogg Vorbis, FLAC or MP3) as a sound, decoded whole
    /// into memory, or renders the sound file there (a `.sound` file: tones, noise and recordings
    /// as text, which gg-engine's `audio/synth.rs` describes).
    ///
    /// Ticks queue it with [`World::play_sound`](crate::WorldAudio::play_sound). Layers play it
    /// with [`play_sound`](Self::play_sound).
    ///
    /// A relative `path` is from the asset root ([`resolve_path`](Self::resolve_path)). `name`
    /// names it in errors and the log, and to scripts, whose `gg.play_sound` plays it by name. The
    /// add logs `asset.sound_loaded` at the debug level, with its time. A file added again, by any
    /// form of its path, gives the first sound. In a development run serving the tool API, the
    /// sound decodes again as its file changes, and its next play plays the new file. A change
    /// that doesn't decode warns and keeps the old sound.
    ///
    /// Windowed and embedded runs play sound (ARCHITECTURE.md's Audio). The first sound loaded
    /// opens the default output device, off the main thread, so a game without sounds opens none.
    /// A run without a device warns `audio.no_output` and plays unheard, trying again every 2 s.
    /// One whose device goes warns `audio.output_failed` and moves to the next. Headless runs,
    /// replays and tests play none. The tool API's `pause` holds what plays, and `stop` stops it.
    ///
    /// Fails with `asset.bad_sound` if the file can't be read, isn't a regular file, is over
    /// 16 MiB, doesn't decode, or decodes past 2²⁴ frames (some 6 minutes at 48 kHz). A sound past
    /// that limit is refused as it passes it. Longer audio is music, which
    /// [`add_music`](Self::add_music) streams.
    pub fn add_sound(&mut self, name: &str, path: impl AsRef<Path>) -> Result<Sound> {
        // `ping` reports the load, so `gg run` gives the load longer than a hang.
        #[cfg(feature = "dev")]
        let _loading = crate::api::loading();
        let path = self.resolve_path(path);
        if let Some(sound) = self.sound_at(&path) {
            return Ok(sound);
        }
        let read = ReadSound::new(name, &path, &self.project.files)?;
        Ok(self.add_read_sound(name, &path, read))
    }

    /// Adds the sound of each name and absolute path in `files`, in their order, like
    /// [`add_sound`](Self::add_sound) does. They decode at once, on the job system's threads.
    pub(super) fn add_sound_files(&mut self, files: Vec<(String, PathBuf)>) -> Result<Vec<Sound>> {
        #[cfg(feature = "dev")]
        let _loading = crate::api::loading();
        let _zone = gg_core::zone!();
        let known = files.into_iter().map(|(name, path)| {
            let known = self.sound_at(&path);
            (name, path, known)
        });
        let known: Vec<_> = known.collect();
        let from = &self.project.files;
        let read = jobs::in_order(known, &|(name, path, known)| {
            let read = (known.is_none()).then(|| ReadSound::new(&name, &path, from));
            (name, path, known, read)
        });
        let added = read.into_iter().map(|(name, path, known, read)| {
            // Two of the paths may name one file, which the first has added.
            match known.or_else(|| self.sound_at(&path)) {
                Some(sound) => Ok(sound),
                None => {
                    let read = read.expect("a sound that wasn't known is read")?;
                    Ok(self.add_read_sound(&name, &path, read))
                }
            }
        });
        added.collect()
    }

    /// The sound added from the file at `path`, if any, by any form of its path.
    fn sound_at(&self, path: &Path) -> Option<Sound> {
        let file = self.project.files.file_of(path)?;
        self.project.loaded.sounds.get(&file).copied()
    }

    /// Adds `read`, of the file at `path`, as `name`.
    fn add_read_sound(&mut self, name: &str, path: &Path, read: ReadSound) -> Sound {
        let decoded = read.decoded;
        self.output.audio.open();
        let sound = (self.output.audio).add_takes(name, decoded.data, decoded.takes);
        #[cfg(feature = "dev")]
        self.watch_sound(sound, name, path, decoded.files, read.at);
        if let Some(file) = self.project.files.file_of(path) {
            self.project.loaded.sounds.insert(file, sound);
        }
        // Log at the debug level, because a game may add many.
        debug!(
            code = codes::ASSET_SOUND_LOADED.as_str(),
            sound = &*assets::name_of(self.project.root.as_deref(), path),
            ms = read.ms,
            "Sound loaded"
        );
        sound
    }

    /// Plays `sound` now from `place` ([`Place`]), in a run that plays sound
    /// ([`add_sound`](Self::add_sound)).
    ///
    /// It plays in the world, at its time scale. Ticks queue their sounds with
    /// [`World::play_sound`](crate::WorldAudio::play_sound), and a layer's UI plays its own with
    /// [`play_interface_sound`](Self::play_interface_sound). Past 128 sounds at once, it's dropped,
    /// warning `audio.full`. A paused or stopped run doesn't play it, nor does one whose world
    /// holds ([`hold_world`](Self::hold_world)).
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
        self.output.audio.play(sound, place, options, &self.world);
    }

    /// Plays `sound` now on the interface's bus ([`Bus::Interface`]), at the volume and pitch
    /// `options` give, in a run that plays sound ([`add_sound`](Self::add_sound)).
    ///
    /// It's for menus and what else a layer draws over the world. It plays from no place and at its
    /// own rate, whatever the world's time scale. It plays while the world holds
    /// ([`hold_world`](Self::hold_world)), and nothing muffles it. Past 128 at once, it's dropped,
    /// warning `audio.full`. A run the tool API paused or stopped doesn't play it.
    ///
    /// # Panics
    ///
    /// - If `sound` is another context's.
    /// - If `options`' volume isn't finite, or its pitch isn't a finite number above 0.
    pub fn play_interface_sound(&mut self, sound: Sound, options: SoundOptions) {
        if let Some(refused) = options.refused() {
            panic!("{refused}");
        }
        (self.output.audio).play_interface(sound, options, &self.world);
    }

    /// How far into the interface's sound last started the player has heard, in seconds, for a
    /// picture that goes with it. `None` once that has ended, and in a run that plays no sound.
    pub(crate) fn interface_sound_at(&self) -> Option<f32> {
        self.output.audio.interface_at().map(|at| at as f32)
    }

    /// Ends the interface's sounds over `fade`, as what they go with is skipped.
    pub(crate) fn stop_interface_sounds(&mut self, fade: Duration) {
        self.output.audio.stop_interface(fade);
    }

    /// Plays `sound` as loud as the player has `bus`, so that a volume's slider is heard at its new
    /// place.
    ///
    /// It plays while the world holds, and as muffled as the bus is. The music's bus plays none
    /// while there's music, which the slider is heard by.
    ///
    /// # Panics
    ///
    /// - If `sound` is another context's.
    pub(crate) fn sample_sound(&mut self, sound: Sound, bus: Bus) {
        self.output.audio.sample(sound, bus);
    }

    /// Adds `own`, one of the engine's sounds, for
    /// [`play_interface_sound`](Self::play_interface_sound).
    ///
    /// No script can name it, so it never takes the place of a game's sound. It renders now unless
    /// this process has rendered it. It opens the output as [`add_sound`](Self::add_sound) does.
    pub(crate) fn add_own_sound(&mut self, own: &Own) -> Sound {
        let started = Instant::now();
        let rendered = own.rendered();
        let ms = perf::millis(started.elapsed());
        self.output.audio.open();
        let (data, takes) = (rendered.data.clone(), rendered.takes.clone());
        let sound = self.output.audio.add_engines(own.name, data, takes);
        debug!(
            code = codes::ASSET_SOUND_LOADED.as_str(),
            sound = own.name,
            ms,
            "Sound loaded"
        );
        sound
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
    /// Fails with `asset.bad_music` if the file can't be read, isn't a regular file or is over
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
        let file = self.project.files.file_of(path);
        if let Some(&music) = file
            .as_ref()
            .and_then(|file| self.project.loaded.music.get(file))
        {
            return Ok(music);
        }
        let started = Instant::now();
        #[cfg(feature = "dev")]
        let read_at = SystemTime::now();
        let encoded = audio::read_music(name, path, &self.project.files)?;
        // Time the load before the output opens, like for a sound.
        let ms = perf::millis(started.elapsed());
        self.output.audio.open();
        let music = self.output.audio.add_music(name, encoded);
        #[cfg(feature = "dev")]
        self.watch_music(music, name, path, read_at);
        if let Some(file) = file {
            self.project.loaded.music.insert(file, music);
        }
        info!(
            code = codes::ASSET_MUSIC_LOADED.as_str(),
            music = &*assets::name_of(self.project.root.as_deref(), path),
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
    /// [`World::play_music`](crate::WorldAudio::play_music), which plays like this once the tick
    /// has run. While the run is stopped (`--stopped`, the tool API's `stop`), nothing plays. Once
    /// the run plays, the layers' last music starts from its start, fading in over its fade. While
    /// an interlude plays ([`set_interlude`](Self::set_interlude)), `music` waits for its end.
    ///
    /// # Panics
    ///
    /// If `music` is another context's.
    pub fn play_music(&mut self, music: Option<Music>, fade: Duration) {
        self.output.audio.play_music(music, fade);
    }

    /// The music the game last asked for, with [`play_music`](Self::play_music) or from a tick,
    /// even in a run without sound and while an interlude plays in its place
    /// ([`set_interlude`](Self::set_interlude)).
    pub fn music_playing(&self) -> Option<Music> {
        self.output.audio.music_playing()
    }

    /// Plays `music` looping in place of the game's own, as behind the title and menus, until
    /// `None` gives way to the music the game last asked for, or to silence if it asked for none.
    ///
    /// Each fades in over `fade` from its start, as what played fades out. While an interlude
    /// plays, [`play_music`](Self::play_music) and the music ticks queue only say what the game
    /// wants after it. So the two never fight, however often the game asks. Setting the interlude
    /// that plays changes nothing, so a layer can call it each frame.
    ///
    /// It plays on the music's bus, so its volumes and muffling apply, and the tool API pauses and
    /// stops it like other music.
    ///
    /// # Panics
    ///
    /// If `music` is another context's.
    pub fn set_interlude(&mut self, music: Option<Music>, fade: Duration) {
        self.output.audio.set_interlude(music, fade);
    }

    /// Fades the game's volume of `bus` to `volume` over `fade`, like
    /// [`play_music`](Self::play_music)'s fades.
    ///
    /// 1 is full, 0.5 half (about -6 dB), 0 or less silent. Each bus starts at 1 and keeps its
    /// volume for the run, even without sound. Setting the volume the bus is heading to changes
    /// nothing. So a layer can set it each frame, like a menu ducking the music does. Ticks queue
    /// volumes with [`World::set_volume`](crate::WorldAudio::set_volume). The bus is heard at this
    /// volume and the player's ([`player_volume`](Self::player_volume)).
    ///
    /// # Panics
    ///
    /// If `volume` isn't a finite number.
    pub fn set_volume(&mut self, bus: Bus, volume: f32, fade: Duration) {
        self.output.audio.set_volume(bus, volume, fade);
    }

    /// The game's volume of `bus`, as last set with [`set_volume`](Self::set_volume).
    pub fn volume(&self, bus: Bus) -> f32 {
        self.output.audio.volume(bus)
    }

    /// Fades the player's volume of `bus` to `volume` over `fade`. Only the player's settings and
    /// the front end's fades set it, because the settings would write over a game's.
    ///
    /// It's like the game's in starting at 1 and in setting it again, but it isn't an amplitude
    /// ([`player_volume`](Self::player_volume)). It fades while the bus is paused or held, so a
    /// slider in a pause menu works at once.
    ///
    /// # Panics
    ///
    /// If `volume` isn't a finite number.
    pub(crate) fn set_player_volume(&mut self, bus: Bus, volume: f32, fade: Duration) {
        self.output.audio.set_player_volume(bus, volume, fade);
    }

    /// The player's volume of `bus`, by their settings
    /// ([`set_player_settings`](Self::set_player_settings)).
    ///
    /// It's where their slider is, 0 to 1, and is heard so: at 0.5 the bus is about half as loud,
    /// 10 dB down. It's apart from the game's volume ([`set_volume`](Self::set_volume)), which a
    /// game may set each frame. The bus is heard at both, and each fades on its own.
    pub fn player_volume(&self, bus: Bus) -> f32 {
        self.output.audio.player_volume(bus)
    }

    /// Muffles the music and the world's sounds by `amount` over `fade`, as behind a pause menu: 0,
    /// as a run starts, not at all, and 1 fully.
    ///
    /// Fully muffled, they lose what's above 600 Hz, at 12 dB an octave, and 3 dB of level. At 0
    /// they play exactly as they are. Other amounts are kept within 0 and 1. Muffling by the amount
    /// they're heading to changes nothing, so a layer can ask each frame. The interface's sounds
    /// are never muffled.
    ///
    /// # Panics
    ///
    /// If `amount` isn't a finite number.
    pub fn set_muffled(&mut self, amount: f32, fade: Duration) {
        self.output.audio.set_muffled(amount, fade);
    }

    /// Plays both sides of everything alike, as the player's settings have it, or as it's mixed.
    pub(crate) fn set_mono(&mut self, mono: bool) {
        self.output.audio.set_mono(mono);
    }

    /// Plays the run's sound on the output device the player chose, else on the system's default
    /// ([`PlayerSettings::speakers`](crate::PlayerSettings::speakers)).
    pub(crate) fn follow_speakers(&mut self) {
        let chosen = self.ui.front.settings.speakers.as_deref();
        self.output.audio.set_speakers(chosen);
    }

    /// Has the output devices listed again, on the sound's own thread
    /// ([`speakers`](Self::speakers)).
    pub(crate) fn list_speakers(&mut self) {
        self.output.audio.list_speakers();
    }

    /// The output devices, as last listed. None in a run that plays no sound.
    pub(crate) fn speakers(&self) -> crate::audio::Listed {
        self.output.audio.speakers()
    }

    /// The ID of the output device the run plays on, as [`follow_speakers`](Self::follow_speakers)
    /// last said.
    #[cfg(test)]
    pub(crate) fn chosen_speakers(&self) -> Option<&str> {
        self.output.audio.chosen_speakers()
    }

    /// How many times the output devices have been listed, without allocating.
    pub(crate) fn speakers_listed(&self) -> u64 {
        self.output.audio.speakers_listed()
    }

    /// What [`set_mono`](Self::set_mono) last said.
    #[cfg(test)]
    pub(crate) fn mono(&self) -> bool {
        self.output.audio.mono()
    }

    /// Holds the world's sounds where they are while the world holds
    /// ([`hold_world`](Self::hold_world)), else lets them go on. Rumbles end instead. Called each
    /// frame, before its ticks queue sounds.
    pub(crate) fn hold_sounds(&mut self) {
        let held = self.world_held();
        self.output.audio.hold_sounds(held);
        self.player.rumbles.hold(held);
    }

    /// Ends the world's sounds that play or are held, as its scene gives way to another. The
    /// music and the interface's sounds play on.
    pub(crate) fn stop_sounds(&mut self) {
        self.output.audio.stop_sounds();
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
        self.output.audio.open();
        self.output.audio.listen(sound, seconds, looping);
    }

    /// Where the sound [`listen`](Self::listen) plays is, in seconds from its start. `None` once
    /// it ended or stopped, or when nothing plays.
    #[cfg(feature = "dev")]
    pub fn listening(&self) -> Option<f64> {
        self.output.audio.listening()
    }

    /// Stops the sound [`listen`](Self::listen) plays, if any.
    #[cfg(feature = "dev")]
    pub fn stop_listening(&mut self) {
        self.output.audio.stop_listening();
    }

    /// Plays and empties what the world's ticks queued, once each tick has run.
    ///
    /// That is the sounds ([`World::play_sound`](crate::WorldAudio::play_sound)), the music
    /// ([`World::play_music`](crate::WorldAudio::play_music)) and the volumes
    /// ([`World::set_volume`](crate::WorldAudio::set_volume)). Then it applies what the tick asked
    /// of the run ([`Asks`]).
    pub(crate) fn play_queued(&mut self) {
        self.output.audio.play_queued(&mut self.world);
        self.follow_asks();
    }

    /// Like [`play_queued`](Self::play_queued), but skips the sounds in `played` and adds what it
    /// plays to them. [`follow_asks_of`](Self::follow_asks_of) takes a predicted tick's mix first.
    ///
    /// `played` holds the sounds that earlier runs of a tick played, when rollback reruns it.
    pub(crate) fn play_queued_again(&mut self, played: &mut Vec<Sound>) {
        self.output.audio.play_queued_again(&mut self.world, played);
    }

    /// The rumbles the world's ticks queued ([`World::rumble`](crate::WorldRumble::rumble)), which
    /// [`rumble_queued`](Self::rumble_queued) starts.
    pub(crate) fn queued_rumbles(&mut self) -> Option<&mut rumble::Queue> {
        self.world.resource_mut()
    }

    /// Has what plays follow `stopped` and `paused` ([`Playback`](audio::Playback)), rumbles end at
    /// either, and fog draw while the game isn't stopped.
    #[cfg(feature = "dev")]
    pub(crate) fn follow_playback(&mut self, stopped: bool, paused: bool) {
        self.run.stopped = stopped;
        let playback = if stopped {
            audio::Playback::Stopped
        } else if paused {
            audio::Playback::Paused
        } else {
            audio::Playback::Playing
        };
        self.output.audio.follow(playback);
        self.player.rumbles.pause(stopped || paused);
    }

    /// Does nothing, because a build without `dev` neither pauses nor stops.
    #[cfg(not(feature = "dev"))]
    pub(crate) fn follow_playback(&mut self, _stopped: bool, _paused: bool) {}
}

impl Context {
    /// Applies what the tick asked of the run, taking it: writes the scripts' saves to the player's
    /// data folder, ends the run like [`exit`](Self::exit), and tells the front end the rest.
    ///
    /// A run that keeps no state writes nothing. Nor does a run that took a lockstep host's or a
    /// server's world (`took_world`), whose saves are that run's: the player's own file stays as it
    /// was. Such a run that keeps state logs `script.unsaved` at its first save. A write that fails
    /// warns `script.bad_saves`, and the run goes on.
    pub(crate) fn follow_asks(&mut self) {
        let asked = self.world.take_asks();
        self.follow(asked, None);
    }

    /// Applies what tick `tick` asked, like [`follow_asks`](Self::follow_asks), if it's `sure`.
    /// Else it waits for [`settle_asks`](Self::settle_asks), because rollback or server correction
    /// may take the tick back. A rerun's asks take the place of the run's before it.
    pub(crate) fn follow_asks_of(&mut self, tick: u64, sure: bool) {
        self.run.unsure.retain(|pending| pending.tick != tick);
        let mut asked = self.world.take_asks();
        if sure {
            self.follow(asked, None);
        } else {
            // A client with scripts differing from its server's may never match a state hash, yet
            // still runs `gg.save` locally and never writes the player's own saves file; log the
            // one-time `script.unsaved` notice immediately while deferring real side effects.
            if asked.save && self.session.client && self.session.took_world {
                self.note_unsaved_scripts();
                asked.save = false;
            }
            let mix = self
                .world
                .resource_mut::<audio::Queue>()
                .map(audio::Queue::take_mix)
                .unwrap_or_default();
            if asked != Asks::default() || mix != audio::Mix::default() {
                self.run.unsure.push(Pending { tick, asked, mix });
            }
        }
    }

    /// Applies what ticks asked that are final by now, as `settled` says of each, though they
    /// didn't run again. Read saves from the last final world if prediction has run past it.
    pub(crate) fn settle_asks(
        &mut self,
        settled: impl Fn(u64) -> bool,
        final_world: Option<&World>,
    ) {
        while (self.run.unsure.first()).is_some_and(|pending| settled(pending.tick)) {
            let Pending { asked, mix, .. } = self.run.unsure.remove(0);
            self.output.audio.follow_queued(mix);
            self.follow(asked, final_world);
        }
    }

    /// Drops queued asks whose ticks satisfy `drop`, as when a client's world is replaced or
    /// corrected past unconfirmed predicted ticks.
    pub(crate) fn drop_asks(&mut self, drop: impl Fn(u64) -> bool) {
        self.run.unsure.retain(|pending| !drop(pending.tick));
    }

    fn note_unsaved_scripts(&mut self) {
        if self.run.state.is_some() && !std::mem::replace(&mut self.run.told_unsaved, true) {
            info!(
                code = codes::SCRIPT_UNSAVED.as_str(),
                file = saves::FILE,
                "The scripts saved, but this run writes no saves file: its world, saves \
                 included, came from a lockstep host or a server. The player's own file stays \
                 as it was"
            );
        }
    }

    fn follow(&mut self, asked: Asks, final_world: Option<&World>) {
        if asked.save && self.session.took_world {
            self.note_unsaved_scripts();
        } else if asked.save
            && let Some(line) = saves::line(final_world.unwrap_or(&self.world))
        {
            self.keep_text(saves::FILE, line);
        }
        if asked.quit {
            self.exit();
        }
        if let Some(unsaved) = asked.unsaved {
            self.set_unsaved(unsaved);
        }
        self.unlock_levels(&asked.unlocks);
        // A client's ticks are never final, and its world follows its server's.
        if asked.goes.is_some() && !self.session.client {
            self.ui.front.goes = asked.goes;
        }
    }

    /// The world's scripts' saves, in a run that writes their file ([`follow_asks`]). They are
    /// what the file holds.
    ///
    /// [`follow_asks`]: Self::follow_asks
    #[cfg(feature = "dev")]
    pub(crate) fn scripts_saves(&self) -> Option<&saves::Saves> {
        let writes = self.run.state.is_some() && !self.session.took_world;
        self.world.resource::<saves::Saves>().filter(|_| writes)
    }

    /// Puts the scripts' saves that the player's data folder holds into the world, as a run
    /// starts. A run that keeps no state (headless, tests) has none.
    pub(crate) fn read_script_saves(&mut self) {
        let read = |bytes: &[u8]| saves::read(bytes, &self.world);
        let loaded = self.load_file(saves::FILE, read).expect("a file's name");
        let saves = self.taken(loaded, Some("Your saves"), saves::unread);
        if let Some(saves) = saves {
            self.world.insert_resource(saves);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::Context;
    use crate::audio;
    use crate::dirs::tests::Scratch;

    /// A stop keeps what the copy's scripts saved, and so does a restart from a snapshot older than
    /// a save. So the next save's file still holds it.
    #[cfg(feature = "dev")]
    #[test]
    fn saves_outlast_the_playing_copy_and_an_older_snapshot() {
        use crate::layer::Stack;
        use crate::luau::saves::{self, Saves};
        use crate::reflect::Value;
        use crate::snapshot::{self, Run, Snapshot};

        let scratch = Scratch::new("stopped-save");
        let mut cx = Context::seeded(0);
        cx.keep_state_in(scratch.0.clone());
        let save = |cx: &mut Context, saved: Saves| {
            cx.world_mut().insert_resource(saved);
            cx.world_mut().asks().save = true;
            cx.follow_asks();
        };
        let progress = |level| {
            let level = ("level".into(), Value::F64(level));
            Saves::of("progress", Value::Struct(vec![level]))
        };
        let mut stack = Stack::default();
        stack.play(&mut cx, 0);
        let line = |cx: &Context| saves::line(cx.world());
        save(&mut cx, progress(1.0));
        let saved = line(&cx).expect("saved");
        stack.stop(&mut cx);
        assert_eq!(line(&cx).as_ref(), Some(&saved));
        stack.play(&mut cx, 0);
        assert_eq!(line(&cx).as_ref(), Some(&saved));

        let open = crate::scene_files::Open::default();
        let of = snapshot::Of {
            world: cx.world(),
            scenes: &[],
            cached: &[],
            open: &open,
            scripts: &[],
            mods: &[],
            seen: None,
            took: false,
            sent: false,
            exposure: None,
        };
        let run = Run::Held {
            world: Box::new(cx.world().clone()),
            scenes: Vec::new(),
            open: open.clone(),
            ticks: 0,
        };
        let older = snapshot::write(&of, &run, "Tested", &[], 1).expect("written");
        let older = Snapshot::parse(older, "older".to_owned(), "Tested").expect("read");
        save(&mut cx, progress(2.0));
        let saved = line(&cx).expect("saved");
        let mut cx = Context::seeded(0);
        cx.keep_state_in(scratch.0.clone());
        cx.read_script_saves();
        let mut stack = Stack::default();
        stack.restore(&mut cx, &older, true).expect("restored");
        assert_eq!(line(&cx).as_ref(), Some(&saved));
        stack.stop(&mut cx).expect("it played");
        assert_eq!(line(&cx).as_ref(), Some(&saved));
    }

    /// The second predicted save is taken back after the first one reached disk.
    #[test]
    fn a_settled_save_writes_only_the_final_world() {
        use crate::luau::saves::{self, Saves};
        use crate::reflect::Value;

        let scratch = Scratch::new("settled-save");
        let mut cx = Context::seeded(0);
        cx.keep_state_in(scratch.0.clone());
        let save = |cx: &mut Context, tick| {
            cx.world_mut()
                .insert_resource(Saves::of("score", Value::F64(tick as f64)));
            cx.world_mut().asks().save = true;
            cx.follow_asks_of(tick, false);
        };
        save(&mut cx, 1);
        let first = cx.world().clone();
        save(&mut cx, 2);
        let file = scratch.0.join(saves::FILE);
        assert!(!file.exists());
        cx.settle_asks(|tick| tick == 1, Some(&first));
        cx.world_mut().rewind(&first);
        cx.follow_asks_of(2, true);
        assert_eq!(
            std::fs::read_to_string(file).expect("saved"),
            saves::line(&first).expect("score")
        );
    }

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
