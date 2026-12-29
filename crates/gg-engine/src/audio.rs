//! Sounds and music that layers load from audio files, and sounds from sound files.
//!
//! Sounds decode whole on load, and sound files ([`synth`]) render whole. Ticks queue them and
//! layers play them, each at its own volume and pitch if asked. Music decodes as it plays, one
//! piece at a time, looping. Ticks queue music and the buses' volumes too, and layers set them.
//! What plays follows the run: the tool API pauses and stops it. Both mix through volume buses in
//! kira, whose mixer runs on cpal's audio thread, through an output of the engine's own
//! ([`output`], and ARCHITECTURE.md's Audio). A [`limiter`] comes last, so a loud moment doesn't
//! clip.
//!
//! An entity's [`SoundLoop`] plays for as long as the entity has it ([`loops`]).
//!
//! The engine pans and fades each play itself, each frame ([`Place`]). It doesn't give each place a
//! kira spatial track, so a sound starts and follows its entity without a track made or dropped.
//!
//! Sounds follow the world's time scale ([`World::set_time_scale`]): at 0.25 each plays a quarter
//! as fast, and two octaves down. Music plays at its own rate, because a score that slowed at each
//! hit-stop would drag.
//!
//! The interface's sounds ([`Context::play_interface_sound`](crate::Context::play_interface_sound))
//! are apart from the world: neither its time scale, its hold nor its muffling touches them.

mod decode;
#[cfg(feature = "dev")]
mod fit;
mod limiter;
#[cfg(feature = "dev")]
mod lines;
mod loops;
mod mono;
mod muffle;
mod output;
pub(crate) mod own;
#[cfg(feature = "dev")]
mod paint;
#[cfg(feature = "dev")]
mod record;
#[cfg(feature = "dev")]
mod refine;
#[cfg(feature = "dev")]
mod spectrogram;
mod synth;

#[cfg(feature = "dev")]
pub(crate) use decode::MAX_MUSIC;
pub(crate) use decode::{Decoded, Encoded, decode, is_sound_file, read_music};
#[cfg(feature = "dev")]
pub use fit::SoundFit;
#[cfg(feature = "dev")]
pub use lines::{NoiseBand, PitchLine, PitchPoint, SoundLines, SoundNumber};
pub use loops::SoundLoop;
#[cfg(feature = "dev")]
pub use paint::{SoundBrush, SoundStroke};
#[cfg(feature = "dev")]
pub use record::SoundRecorder;
#[cfg(feature = "dev")]
pub use refine::{SoundRefined, refine_sound};
#[cfg(feature = "dev")]
pub use spectrogram::{Comparison, DecodedSound, SoundImage, SoundSpan, spectrogram};

use std::mem;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gg_core::math::libm::{log2f, log10f};
use gg_core::math::{DVec3, Mat4};
use gg_renderer::{Projection, Viewpoint};
use kira::backend::Backend;
use kira::effect::volume_control::{VolumeControlBuilder, VolumeControlHandle};
use kira::modulator::tweener::{TweenerBuilder, TweenerHandle};
use kira::sound::static_sound::{StaticSoundData, StaticSoundHandle};
use kira::sound::streaming::{StreamingSoundData, StreamingSoundHandle};
use kira::sound::{FromFileError, PlaybackState};
use kira::track::{MainTrackBuilder, TrackBuilder, TrackHandle, TrackPlaybackState};
use kira::{
    AudioManager, AudioManagerSettings, Decibels, Easing, Mapping, Panning, PlaybackRate, Tween,
    Value,
};
use tracing::{debug, warn};

use crate::codes;
use crate::sealed::Sealed;
use crate::{Entity, MAX_TIME_SCALE, World};

use decode::Stream;
use limiter::Limiter;
use loops::{Audible, Looping};
use mono::Mono;
use muffle::Muffle;
use output::DeviceOutput;
pub(crate) use output::{Listed, Speaker};

/// Panning of a sound at a side edge of the view.
///
/// It's halfway, so the other ear still hears the sound. kira pans at constant power, all in one
/// ear at a side.
const PAN: f32 = 0.5;

/// How far beyond the view's edges a sound falls silent, in views' widths or heights.
const FADE: f32 = 1.0;

/// Distances in world units from a camera with perspective: full volume within the first, silence
/// from the second.
///
/// The volume is linear in decibels between them. These are kira's spatial tracks' defaults
/// (`SpatialTrackDistances`).
pub(crate) const HEARD: [f32; 2] = [1.0, 100.0];

/// Panning of a sound straight out to a side of a camera with perspective.
///
/// It's kira's spatial tracks' default spatialization strength, so the other ear still hears the
/// sound.
const SIDE_PAN: f32 = 0.75;

/// The quickest fade: kira's default tween, because a quicker volume change clicks.
const QUICKEST: Duration = Duration::from_millis(10);

/// How long the world's sounds fade as they're held, and as they go on. A low sound cut in
/// [`QUICKEST`] thumps.
const HOLD_FADE: Duration = Duration::from_millis(80);

/// How long music crossfades to its file's new content when the file changes, from where it was.
#[cfg(feature = "dev")]
const RELOAD_FADE: Duration = Duration::from_millis(100);

/// A sound loaded with [`Context::add_sound`], whole in memory.
///
/// Ticks queue it with [`World::play_sound`](WorldAudio::play_sound), and layers play it with
/// [`Context::play_sound`], many at once, each from its start. It's a handle of the context that
/// loaded it.
///
/// [`Context::add_sound`]: crate::Context::add_sound
/// [`Context::play_sound`]: crate::Context::play_sound
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Sound(u32);

/// Music loaded with [`Context::add_music`]: its file's bytes, kept compressed, decoded as it
/// plays.
///
/// It loops. Layers play one at a time ([`Context::play_music`]). It's a handle of the context
/// that loaded it.
///
/// [`Context::add_music`]: crate::Context::add_music
/// [`Context::play_music`]: crate::Context::play_music
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Music(u32);

/// A bus that what plays mixes through, heard at two volumes, each with its own fade.
///
/// - The game's, an amplitude: layers set it ([`Context::set_volume`]) and ticks queue it
///   ([`World::set_volume`](WorldAudio::set_volume)).
/// - The player's, as loud as their slider looks: their settings set it
///   ([`Context::set_player_settings`]).
///
/// [`Context::set_volume`]: crate::Context::set_volume
/// [`Context::set_player_settings`]: crate::Context::set_player_settings
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Bus {
    /// Every other bus.
    Main,
    /// The music.
    Music,
    /// The world's sounds: those ticks queue, and those layers play with [`Context::play_sound`].
    ///
    /// [`Context::play_sound`]: crate::Context::play_sound
    Sounds,
    /// The interface's sounds ([`Context::play_interface_sound`]).
    ///
    /// [`Context::play_interface_sound`]: crate::Context::play_interface_sound
    Interface,
}

impl Bus {
    /// Each, in the order of [`Volumes`].
    const ALL: [Self; 4] = [Self::Main, Self::Music, Self::Sounds, Self::Interface];

    /// The bus scripts name `name`: `main`, `music`, `sounds` or `interface`.
    pub(crate) fn named(name: &str) -> Option<Self> {
        match name {
            "main" => Some(Self::Main),
            "music" => Some(Self::Music),
            "sounds" => Some(Self::Sounds),
            "interface" => Some(Self::Interface),
            _ => None,
        }
    }
}

/// One for each bus, in [`Bus::ALL`]'s order.
type Volumes<T = f32> = [T; Bus::ALL.len()];

/// What the buses are set to. An output takes it as it opens.
#[derive(Clone, Copy, Debug)]
struct Levels {
    /// The volumes as layers and ticks last set them.
    game: Volumes,
    /// The volumes as the player's settings last set them.
    player: Volumes,
    /// The world's time scale as the sounds last followed it.
    scale: f32,
    /// How muffled the music and the world's sounds are, 0 to 1.
    muffled: f32,
    /// Whether both sides play alike ([`Mono`]).
    mono: bool,
}

impl Default for Levels {
    fn default() -> Self {
        Self {
            game: [1.0; Bus::ALL.len()],
            player: [1.0; Bus::ALL.len()],
            scale: 1.0,
            muffled: 0.0,
            mono: false,
        }
    }
}

/// How loud and how high one play of a sound is
/// ([`World::play_sound_with`](WorldAudio::play_sound_with)).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SoundOptions {
    /// An amplitude, like a bus's volume: 1 as the file holds it, 0.5 about -6 dB, 0 or less
    /// silent. It scales the volume its place gives it.
    pub volume: f32,
    /// Pitch and speed together, as a rate: 1 as the file holds it, 2 an octave up at twice the
    /// speed. More than 0.
    pub pitch: f32,
}

impl Default for SoundOptions {
    fn default() -> Self {
        Self {
            volume: 1.0,
            pitch: 1.0,
        }
    }
}

impl SoundOptions {
    /// Why the options can't play, if they can't: a volume that isn't finite, or a pitch that
    /// isn't a finite number above 0.
    pub(crate) fn refused(self) -> Option<String> {
        if !self.volume.is_finite() {
            return Some(format!("a sound's volume is {}, not a number", self.volume));
        }
        if !(self.pitch.is_finite() && self.pitch > 0.0) {
            return Some(format!(
                "a sound's pitch is {}, not a rate above 0",
                self.pitch
            ));
        }
        None
    }
}

/// Where a sound plays from. The game's view, the listener, pans and fades it.
///
/// - A view without perspective (a 2D game's) hears where the sound shows in it. The sound is
///   panned toward its side, halfway at the view's edge. It's at full volume inside the view,
///   fading to silence a view's width or height past its edges.
/// - A camera with perspective hears direction and distance, like kira's spatial tracks. The sound
///   is panned toward its side, three quarters of the way when straight out to the side, before or
///   behind. It's at full volume within a unit, fading linearly in decibels to silence 100 units
///   away.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Place {
    /// Nowhere in the world: centered, full volume wherever the view looks, like a game's UI
    /// sounds.
    Nowhere,
    /// A point in the world.
    At(DVec3),
    /// An entity, followed as it moves.
    ///
    /// The sound plays from where the latest tick left the entity as each frame is handed off.
    /// That's up to a tick ahead of where the entity draws, too little to hear. Once the entity is
    /// despawned, the sound plays from where it was last, until the sound ends. An entity already
    /// gone when the sound is queued or played means nowhere.
    On(Entity),
}

/// A [`Place`] as followed: an entity's with where it was last.
#[derive(Clone, Copy, Debug)]
enum Spot {
    /// Nowhere, on the interface's bus. The others play on the sounds' bus.
    Interface,
    Nowhere,
    At(DVec3),
    On(Entity, DVec3),
}

impl Spot {
    /// `place` in `world`. Nowhere if its entity is gone.
    fn new(place: Place, world: &World) -> Self {
        match place {
            Place::Nowhere => Self::Nowhere,
            Place::At(at) => Self::At(at),
            Place::On(entity) => {
                position(world, entity).map_or(Self::Nowhere, |at| Self::On(entity, at))
            }
        }
    }

    /// Where it plays from now, `None` for nowhere. It follows its entity while the entity is
    /// alive, then stays.
    fn follow(&mut self, world: &World) -> Option<DVec3> {
        match *self {
            Self::Interface | Self::Nowhere => None,
            Self::At(at) => Some(at),
            Self::On(entity, last) => match position(world, entity) {
                Some(at) => {
                    *self = Self::On(entity, at);
                    Some(at)
                }
                None => {
                    *self = Self::At(last);
                    Some(last)
                }
            },
        }
    }

    fn place(self) -> Place {
        match self {
            Self::Interface | Self::Nowhere => Place::Nowhere,
            Self::At(at) => Place::At(at),
            Self::On(entity, _) => Place::On(entity),
        }
    }
}

/// Where `entity` is in `world`, as the latest tick left it, if alive.
fn position(world: &World, entity: Entity) -> Option<DVec3> {
    // Checked first, because the global transform of a gone entity is an error, and the error
    // allocates.
    let global = world
        .contains(entity)
        .then(|| world.global_transform(entity).ok())??;
    Some(global.matrix.translation)
}

/// The sounds, music and volumes a world's ticks queued.
///
/// Sounds and music are queued by handle ([`World::play_sound`](WorldAudio::play_sound)), or by the
/// name a layer added them as, like scripts do. It's a resource, empty between ticks, so no
/// snapshot holds one. No hash, recording or scene reads it.
#[derive(Clone, Default)]
pub(crate) struct Queue {
    sounds: Vec<(Sound, Spot, SoundOptions)>,
    /// Each name shared with the VM that queued it, so a queue allocates nothing for it.
    named: Vec<(Arc<str>, Spot, SoundOptions)>,
    /// What `named` measures: [`QUEUED_BYTES`] and the name's bytes for each.
    named_bytes: u64,
    mix: Mix,
}

/// Persistent changes wait for a predicted tick to settle. Sounds play immediately.
#[derive(Clone, Default, PartialEq)]
pub(crate) struct Mix {
    /// The music the tick asked for last, with its fade.
    music: Option<(Asked, Duration)>,
    /// The volumes the tick set last, with their fades.
    volumes: Volumes<Option<(f32, Duration)>>,
}

/// Bytes a sound queued by name measures beside its name's: its entry in the queue, and its name's
/// count of references. A mod's room counts them ([`Queue::bytes`]).
pub(crate) const QUEUED_BYTES: u64 = 96;

/// Music a tick asked for: by handle or by name, or none for silence.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Asked {
    Handle(Option<Music>),
    Named(Option<Arc<str>>),
}

impl Queue {
    pub(crate) fn take_mix(&mut self) -> Mix {
        mem::take(&mut self.mix)
    }

    /// What the sounds and the music queued by name measure, as a mod's room counts them
    /// (docs/LUAU.md's sandbox): [`QUEUED_BYTES`] and its name's bytes a sound, and the music's
    /// name.
    ///
    /// It's alike on every peer: each tick's runs queue the same, and the queue empties as the
    /// tick ends.
    pub(crate) fn bytes(&self) -> u64 {
        let music = match &self.mix.music {
            Some((Asked::Named(Some(name)), _)) => name.len() as u64,
            _ => 0,
        };
        self.named_bytes.saturating_add(music)
    }

    /// The sounds queued by name, with where from.
    #[cfg(test)]
    pub(crate) fn named(&self) -> impl Iterator<Item = (&str, Place)> {
        self.named
            .iter()
            .map(|(name, spot, _)| (&**name, spot.place()))
    }

    /// The sounds queued by name, with their options.
    #[cfg(test)]
    pub(crate) fn named_options(&self) -> impl Iterator<Item = (&str, SoundOptions)> {
        self.named
            .iter()
            .map(|(name, _, options)| (&**name, *options))
    }

    /// The music queued last, with its fade.
    #[cfg(test)]
    pub(crate) fn music(&self) -> Option<&(Asked, Duration)> {
        self.mix.music.as_ref()
    }

    /// The volume queued last for `bus`, with its fade.
    #[cfg(test)]
    pub(crate) fn volume(&self, bus: Bus) -> Option<(f32, Duration)> {
        self.mix.volumes[bus as usize]
    }
}

/// What audio adds to [`World`]: sounds, music and volumes a tick queues to play once it has run.
///
/// It's implemented only for `World`. The [prelude](crate::prelude) brings it in scope.
pub trait WorldAudio: Sealed {
    /// Queues `sound` to play from `place` once the tick has run, in a run that plays sound
    /// ([`Context::add_sound`](crate::Context::add_sound)).
    ///
    /// What plays never feeds the world. Its hash, a recording and a replay know nothing of it, and
    /// each lockstep peer plays what its own ticks queue. Outside its ticks, a layer plays with
    /// [`Context::play_sound`](crate::Context::play_sound). Once the queue has held as many sounds,
    /// it allocates nothing.
    fn play_sound(&mut self, sound: Sound, place: Place);

    /// Like [`play_sound`](Self::play_sound), at the volume and pitch `options` give.
    ///
    /// Varying the pitch a little each play keeps a sound heard often from sounding mechanical.
    ///
    /// # Panics
    ///
    /// - If `options`' volume isn't finite, or its pitch isn't a finite number above 0.
    fn play_sound_with(&mut self, sound: Sound, place: Place, options: SoundOptions);

    /// Queues `music` to play once the tick has run, like a layer's
    /// [`Context::play_music`](crate::Context::play_music): looping in place of what plays, or
    /// silence for `None`, fading over `fade`.
    ///
    /// Like sounds, what plays never feeds the world. The tick's last call wins. Asking for what
    /// already plays changes nothing, so a tick can ask each time it runs.
    fn play_music(&mut self, music: Option<Music>, fade: Duration);

    /// Queues `bus`'s volume to fade to `volume` over `fade` once the tick has run, like a layer's
    /// [`Context::set_volume`](crate::Context::set_volume). The tick's last call for a bus wins.
    ///
    /// # Panics
    ///
    /// - If `volume` isn't a finite number.
    fn set_volume(&mut self, bus: Bus, volume: f32, fade: Duration);

    /// The sounds queued by handle and not yet played. It's for tests that call a game's ticks
    /// directly.
    #[doc(hidden)]
    fn sounds_queued(&self) -> impl Iterator<Item = (Sound, Place)> + '_;
}

impl WorldAudio for World {
    fn play_sound(&mut self, sound: Sound, place: Place) {
        self.play_sound_with(sound, place, SoundOptions::default());
    }

    fn play_sound_with(&mut self, sound: Sound, place: Place, options: SoundOptions) {
        if let Some(refused) = options.refused() {
            panic!("{refused}");
        }
        let spot = Spot::new(place, self);
        queue(self).sounds.push((sound, spot, options));
    }

    fn play_music(&mut self, music: Option<Music>, fade: Duration) {
        queue(self).mix.music = Some((Asked::Handle(music), fade));
    }

    fn set_volume(&mut self, bus: Bus, volume: f32, fade: Duration) {
        assert!(
            volume.is_finite(),
            "a bus's volume is {volume}, not a number"
        );
        queue(self).mix.volumes[bus as usize] = Some((volume, fade));
    }

    fn sounds_queued(&self) -> impl Iterator<Item = (Sound, Place)> + '_ {
        let queued = self
            .resource::<Queue>()
            .map_or(&[][..], |queue| &queue.sounds);
        queued.iter().map(|&(sound, spot, _)| (sound, spot.place()))
    }
}

/// What scripts queue in [`World`] to play: sounds and music by the names layers added them as.
pub(crate) trait WorldAudioInternal {
    /// Queues the music a layer added as `name`, or silence for `None`, like
    /// [`play_music`](WorldAudio::play_music), for scripts. A name no music has plays nothing,
    /// warning `audio.no_music` once per name as the queue plays, for the first [`MOST_UNKNOWN`]
    /// such names.
    fn play_music_named(&mut self, name: Option<Arc<str>>, fade: Duration);

    /// Queues the sound a layer added as `name` ([`Context::add_sound`](crate::Context::add_sound))
    /// to play from `place`, like [`play_sound`](WorldAudio::play_sound), for scripts.
    ///
    /// A name no sound has plays nothing. It warns `audio.no_sound` once per name as the queue
    /// plays, for the first [`MOST_UNKNOWN`] such names. So the tick, which never reads what
    /// plays, runs alike in runs with and without the sound.
    fn play_named(&mut self, name: Arc<str>, place: Place, options: SoundOptions);
}

impl WorldAudioInternal for World {
    fn play_music_named(&mut self, name: Option<Arc<str>>, fade: Duration) {
        queue(self).mix.music = Some((Asked::Named(name), fade));
    }

    fn play_named(&mut self, name: Arc<str>, place: Place, options: SoundOptions) {
        let spot = Spot::new(place, self);
        let queue = queue(self);
        let bytes = QUEUED_BYTES.saturating_add(name.len() as u64);
        queue.named_bytes = queue.named_bytes.saturating_add(bytes);
        queue.named.push((name, spot, options));
    }
}

/// Gives `world` a queue if it has none.
fn queue(world: &mut World) -> &mut Queue {
    if world.resource::<Queue>().is_none() {
        world.insert_resource(Queue::default());
    }
    world.resource_mut::<Queue>().expect("inserted")
}

type MusicHandle = StreamingSoundHandle<FromFileError>;

/// Music asked for, with its fade and its play. The play is `None` while the output isn't open, the
/// run is stopped, or an interlude plays in its place.
type Wanted = (Music, Duration, Option<MusicHandle>);

/// How the run plays. What plays follows it.
///
/// - Playing.
/// - Paused: holds what plays where it is and starts no sound.
/// - Stopped: stops what plays and starts nothing. The music the layers last had play restarts
///   from its start when the run plays again.
///
/// Only development builds pause or stop it, because their tool API pauses and stops runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(
    not(feature = "dev"),
    allow(dead_code, reason = "only development builds pause and stop")
)]
pub(crate) enum Playback {
    #[default]
    Playing,
    Paused,
    Stopped,
}

/// A sound as added.
struct Held {
    name: Box<str>,
    /// Whether it's the engine's own, which no script can name. So a game's sound of the same name
    /// is the one its scripts play.
    engines: bool,
    data: StaticSoundData,
    /// Where each take ends, in frames ([`decode::Decoded::takes`]).
    takes: Box<[usize]>,
    /// The take the next play plays: plays go round them.
    next: usize,
}

/// The run's sounds and music, kira's output ([`DeviceOutput`], except in tests) and what plays.
pub(crate) struct Audio<B: Backend = DeviceOutput> {
    output: Output<B>,
    /// By index. Each play shares the data.
    sounds: Vec<Held>,
    /// By index: name and file as read. Each play decodes the file.
    music: Vec<(Box<str>, Encoded)>,
    /// Each with where it plays from and its own volume, so a stop stops them all.
    playing: Vec<(StaticSoundHandle, Spot, Decibels)>,
    /// The world's loops that play ([`Audio::follow_loops`]).
    loops: Vec<Looping>,
    /// Kept for its memory. Empty between frames.
    audible: Vec<Audible>,
    /// The music the game last asked for.
    now_playing: Option<Wanted>,
    /// The music that plays in place of the game's ([`Audio::set_interlude`]).
    interlude: Option<Wanted>,
    levels: Levels,
    /// Whether the world's sounds hold where they are ([`Audio::hold_sounds`]).
    held: bool,
    /// The latest handed-off view that projects. `None` before any.
    listener: Option<Listener>,
    /// Swapped with a world's queue as the queue is played, so both keep their memory.
    queued: Vec<(Sound, Spot, SoundOptions)>,
    /// Whether the sounds' bus and the interface's were full as the last sound started on each, so
    /// each warns once as it fills.
    full: [bool; 2],
    /// The digests of names queued that no sound has, each warned of once ([`unwarned`]).
    unknown: Vec<u64>,
    /// The digests of names queued that no music has, each warned of once.
    unknown_music: Vec<u64>,
    playback: Playback,
    /// The ID of the output device to play on ([`Audio::set_speakers`]). `None` for the default.
    speakers: Option<String>,
    /// The output devices as the output's thread lists them, once it's open.
    listed: Option<Arc<Mutex<Listed>>>,
    /// The sound a tool plays to listen to it ([`Audio::listen`]), and the second of the sound its
    /// play starts at.
    #[cfg(feature = "dev")]
    listening: Option<(StaticSoundHandle, f64)>,
}

impl<B: Backend> Default for Audio<B> {
    fn default() -> Self {
        Self {
            output: Output::Silent,
            sounds: Vec::new(),
            music: Vec::new(),
            playing: Vec::new(),
            loops: Vec::new(),
            audible: Vec::new(),
            now_playing: None,
            interlude: None,
            levels: Levels::default(),
            held: false,
            listener: None,
            queued: Vec::new(),
            full: [false; 2],
            unknown: Vec::new(),
            unknown_music: Vec::new(),
            playback: Playback::default(),
            speakers: None,
            listed: None,
            #[cfg(feature = "dev")]
            listening: None,
        }
    }
}

/// The most samples that play at once on a bus ([`Audio::sample`]).
const SAMPLES: usize = 4;

/// The most names no sound has, and the most no music has, that a run warns of. Past them, such
/// names play nothing unwarned. Each warning quotes at most [`NAME_SHOWN`] bytes of its name. So
/// names a mod makes up, long or many, which need no grant, can't fill the run's memory or its log.
const MOST_UNKNOWN: usize = 64;

/// The most bytes of a name no sound or music has that its warning quotes ([`crate::cut`]).
const NAME_SHOWN: usize = 64;

/// Whether `name`, which no sound or music has, is to be warned of: the first time, while
/// `warned`, the digests of those warned of, holds fewer than [`MOST_UNKNOWN`]. Keeps its digest
/// if so.
fn unwarned(warned: &mut Vec<u64>, name: &str) -> bool {
    if warned.len() >= MOST_UNKNOWN {
        return false;
    }
    let digest = name_digest(name);
    let new = !warned.contains(&digest);
    if new {
        warned.push(digest);
    }
    new
}

/// The digest [`unwarned`] keeps of `name`: of its length and its first [`NAME_SHOWN`] bytes,
/// which its warning quotes.
///
/// So a play of a name of any length digests at most 72 bytes. Names alike in those bytes and
/// their length warn as one, as their warnings would read alike.
fn name_digest(name: &str) -> u64 {
    let shown = &name.as_bytes()[..name.len().min(NAME_SHOWN)];
    let mut key = [0; 8 + NAME_SHOWN];
    key[..8].copy_from_slice(&(name.len() as u64).to_le_bytes());
    key[8..8 + shown.len()].copy_from_slice(shown);
    let key = &key[..8 + shown.len()];
    #[cfg(test)]
    DIGESTED.set(DIGESTED.get() + key.len());
    crate::ecs::bytes_digest(key)
}

#[cfg(test)]
thread_local! {
    /// The bytes [`name_digest`] has digested on this thread, for tests of what a play costs.
    static DIGESTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What hears the sounds ([`Place`]).
///
/// It sits at an `f64` position that places are taken relative to, so what's near is as precise
/// far from the origin as at it. `View` holds the matrix to clip space. `Ears` holds the matrix to
/// the camera's own space, looking along -Z, with right +X.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Listener {
    View(Mat4, DVec3),
    Ears(Mat4, DVec3),
}

impl Listener {
    /// `None` if `size` has no area or `viewpoint` can't project.
    fn new(viewpoint: &Viewpoint, size: [u32; 2]) -> Option<Self> {
        let [width, height] = size.map(|side| side as f32);
        if !(width > 0.0 && height > 0.0 && viewpoint.projection.projects()) {
            return None;
        }
        Some(match viewpoint.projection {
            Projection::Orthographic { .. } => {
                let near = viewpoint.relative_to(viewpoint.position);
                Self::View(near.view_projection(width / height), viewpoint.position)
            }
            Projection::Perspective { .. } => {
                let turned = Mat4::from_quat(viewpoint.rotation);
                Self::Ears(turned.inverse(), viewpoint.position)
            }
        })
    }
}

/// kira's output.
enum Output<B: Backend> {
    /// The run plays no sound: headless runs, replays and tests.
    Silent,
    /// Not opened yet. The first sound or music loaded opens it.
    Unopened,
    /// Open, its mixer on the backend's audio thread, whether or not a device plays it yet.
    Open(Box<Mixer<B>>),
}

/// An open output: its manager, whose main track is the main bus, and the other buses.
///
/// kira's tracks have no rate, so `scale` is the sounds bus's: each sound's playback rate is its
/// pitch times this modulator's value, the world's time scale ([`Audio::follow_scale`]).
struct Mixer<B: Backend> {
    manager: AudioManager<B>,
    /// The main bus at the game's volume and the player's. They're effects on the main track, which
    /// never pauses, because the track's own volume comes after its [`Limiter`].
    main: [VolumeControlHandle; 2],
    music: Channel,
    sounds: Channel,
    /// The world's loops, on the sounds' bus ([`loops`]). Apart, so sounds never fill their room.
    loops: TrackHandle,
    interface: Channel,
    scale: TweenerHandle,
    /// How muffled the music's and the sounds' channels are ([`Muffle`]).
    muffled: TweenerHandle,
    /// Whether the main bus plays both sides alike ([`Mono`]).
    mono: Arc<AtomicBool>,
}

/// A bus under the main one: two of kira's tracks, one in the other.
///
/// The outer never pauses, so what it holds fades as the inner is paused. On one track, the
/// player's volume would be an effect, and a paused track's effects don't run: a volume set in a
/// pause menu would only start to fade as the world's sounds go on.
struct Channel {
    /// At the player's volume, and muffled if the bus is.
    player: TrackHandle,
    /// At the game's volume. What plays on the bus is on it, and it pauses.
    game: TrackHandle,
    /// Whether `game` was last told to pause, and the fade it was told with.
    paused: (bool, Duration),
}

impl Channel {
    /// Pauses or resumes the bus over `fade`, if it wasn't told to yet. Tells it again, over the
    /// same fade, while it doesn't do as told.
    ///
    /// kira's audio thread takes a pause before a resume where both came since it last looked, so a
    /// resume and then a pause plays on. Each frame's call puts that right ([`Audio::hear_from`]).
    fn pause(&mut self, paused: bool, fade: Duration) {
        use TrackPlaybackState::{Paused, Pausing};
        if self.paused.0 != paused {
            self.paused = (paused, fade);
        } else if matches!(self.game.state(), Pausing | Paused) == paused {
            return;
        }
        let fade = self.paused.1;
        if paused {
            self.game.pause(tween(fade));
        } else {
            self.game.resume(tween(fade));
        }
    }
}

impl<B: Backend> Mixer<B> {
    /// A mixer at `levels`, on the backend `settings` make. Fails with the backend's error if it
    /// can't open.
    fn new(settings: B::Settings, levels: &Levels) -> Result<Self, B::Error>
    where
        B::Settings: Default,
    {
        let (game, player) = (levels.game.map(decibels), levels.player.map(slid));
        let mut main_track = MainTrackBuilder::new();
        let main = [game, player].map(|volumes| {
            main_track.add_effect(VolumeControlBuilder::new(volumes[Bus::Main as usize]))
        });
        let mono = Arc::new(AtomicBool::new(levels.mono));
        main_track.add_built_effect(Box::new(Mono::new(mono.clone())));
        main_track.add_built_effect(Box::new(Limiter::new()));
        let mut manager = AudioManager::<B>::new(AudioManagerSettings {
            main_track_builder: main_track,
            backend_settings: settings,
            ..AudioManagerSettings::default()
        })?;
        let mut modulator = |value: f32| {
            let modulator = manager.add_modulator(TweenerBuilder {
                initial_value: f64::from(value),
            });
            modulator.expect("two of the 16 modulators kira's mixer takes")
        };
        let (scale, muffled) = (modulator(levels.scale), modulator(levels.muffled));
        let mut channel = |bus: Bus, muffles: bool| {
            let mut outer = TrackBuilder::new().volume(player[bus as usize]);
            if muffles {
                outer.add_built_effect(Box::new(Muffle::new(&muffled, levels.muffled)));
            }
            let outer = outer.sound_capacity(SAMPLES).sub_track_capacity(1);
            let outer = manager.add_sub_track(outer);
            let mut outer = outer.expect("three of the 128 tracks kira's mixer takes");
            let inner = TrackBuilder::new().volume(game[bus as usize]);
            let inner = outer.add_sub_track(inner.sub_track_capacity(1));
            Channel {
                player: outer,
                game: inner.expect("the one track it takes"),
                paused: (false, QUICKEST),
            }
        };
        let music = channel(Bus::Music, true);
        let mut sounds = channel(Bus::Sounds, true);
        let interface = channel(Bus::Interface, false);
        let loops = TrackBuilder::new().sound_capacity(loops::ROOM);
        let loops = sounds.game.add_sub_track(loops);
        Ok(Self {
            manager,
            main,
            music,
            sounds,
            loops: loops.expect("the one track it takes"),
            interface,
            scale,
            muffled,
            mono,
        })
    }

    /// Has each bus pause or play as `playback` and the world's hold (`held`) say, over `fade`.
    ///
    /// A hold doesn't pause a stopped run's sounds: they've stopped, and kira ends a stopped sound
    /// only on a track that plays.
    fn settle(&mut self, playback: Playback, held: bool, fade: Duration) {
        let paused = playback == Playback::Paused;
        self.music.pause(paused, fade);
        self.interface.pause(paused, fade);
        let held = held && playback != Playback::Stopped;
        self.sounds.pause(paused || held, fade);
    }

    /// A sound's playback rate at `pitch`, times the time scale: `pitch` itself at a scale of 1.
    ///
    /// kira maps a modulator's value linearly within an input range, clamped to it. The time
    /// scale's own bounds are within this one.
    fn rate(&self, pitch: f32) -> Value<PlaybackRate> {
        let most = f64::from(MAX_TIME_SCALE);
        Value::from_modulator(
            &self.scale,
            Mapping {
                input_range: (0.0, most),
                output_range: (PlaybackRate(0.0), PlaybackRate(f64::from(pitch) * most)),
                easing: Easing::Linear,
            },
        )
    }
}

impl Audio {
    /// For a windowed or embedded run, which plays aloud.
    pub(crate) fn aloud() -> Self {
        Self {
            output: Output::Unopened,
            ..Self::default()
        }
    }

    /// Opens the output if it isn't yet, as the first sound or music is added. Its device opens on
    /// a thread of its own ([`DeviceOutput`]).
    pub(crate) fn open(&mut self) {
        if matches!(self.output, Output::Unopened) {
            let made = Mixer::<DeviceOutput>::new(self.speakers.clone(), &self.levels);
            let mut made = made.map_err(|error| error.to_string());
            if let Ok(mixer) = &mut made {
                self.listed = Some(mixer.manager.backend_mut().listed());
            }
            self.opened(made);
        }
    }

    /// Plays on the output device of ID `speakers` from now on, or on the system's default.
    pub(crate) fn set_speakers(&mut self, speakers: Option<&str>) {
        if self.speakers.as_deref() == speakers {
            return;
        }
        self.speakers = speakers.map(str::to_owned);
        if let Output::Open(mixer) = &mut self.output {
            mixer
                .manager
                .backend_mut()
                .set_speakers(self.speakers.clone());
        }
    }

    #[cfg(test)]
    pub(crate) fn chosen_speakers(&self) -> Option<&str> {
        self.speakers.as_deref()
    }

    /// Has the output's thread list the output devices again ([`speakers`](Self::speakers)).
    pub(crate) fn list_speakers(&mut self) {
        if let Output::Open(mixer) = &mut self.output {
            mixer.manager.backend_mut().list();
        }
    }

    /// The output devices, as last listed. None while no output is open.
    pub(crate) fn speakers(&self) -> Listed {
        let listed = self.listed.as_ref().map(|listed| listed.lock());
        listed.map_or_else(Listed::default, |listed| {
            listed.unwrap_or_else(PoisonError::into_inner).clone()
        })
    }

    /// How many times the output devices have been listed, which changes as they're listed again.
    pub(crate) fn speakers_listed(&self) -> u64 {
        let listed = self.listed.as_ref().map(|listed| listed.lock());
        listed.map_or(0, |listed| {
            listed.unwrap_or_else(PoisonError::into_inner).times
        })
    }

    /// Pans and fades the sounds playing from a place, as the frame being handed off hears them.
    ///
    /// The frame is seen from `viewpoint`, at `size` pixels. Follows entities in `world`, and
    /// starts and ends their loops. Forgets sounds that ended.
    ///
    /// Warns `audio.music_failed` for music decoding errors, which stop the music. Allocates
    /// nothing unless a loop starts or something went wrong.
    pub(crate) fn hear_from(&mut self, viewpoint: &Viewpoint, size: [u32; 2], world: &World) {
        self.follow_scale(world);
        if let Some(listener) = Listener::new(viewpoint, size) {
            self.listener = Some(listener);
        }
        self.follow_loops(world);
        let Output::Open(mixer) = &mut self.output else {
            return;
        };
        mixer.settle(self.playback, self.held, QUICKEST);
        if let Some((music, _, Some(handle))) =
            self.interlude.as_mut().or(self.now_playing.as_mut())
        {
            while let Some(error) = handle.pop_error() {
                let name = &*self.music[music.0 as usize].0;
                warn!(
                    code = codes::AUDIO_MUSIC_FAILED.as_str(),
                    music = name,
                    "Music {name:?} failed as it played: {error}; it stops"
                );
            }
        }
        let listener = self.listener.as_ref();
        self.playing.retain_mut(|(handle, spot, own)| {
            if handle.state() == PlaybackState::Stopped {
                return false;
            }
            if !matches!(spot, Spot::Interface | Spot::Nowhere) {
                let (panning, volume) = heard(listener, spot.follow(world));
                let volume = quieter(volume, *own);
                // Over kira's default 10 ms, because a change at once would click.
                handle.set_panning(panning, Tween::default());
                handle.set_volume(volume, Tween::default());
            }
            true
        });
    }
}

impl<B: Backend> Audio<B> {
    /// Gives `each` where each sound and loop playing from a place in the world is, and its entity
    /// if it plays from one.
    ///
    /// An entity's sound is where the latest tick left the entity while it lives, else where it was
    /// last. Sounds from nowhere are left out.
    #[cfg(feature = "dev")]
    pub(crate) fn places(&self, world: &World, each: &mut impl FnMut(Option<Entity>, DVec3)) {
        for (_, spot, _) in &self.playing {
            match *spot {
                Spot::Interface | Spot::Nowhere => {}
                Spot::At(at) => each(None, at),
                Spot::On(entity, last) => {
                    each(Some(entity), position(world, entity).unwrap_or(last))
                }
            }
        }
        for looping in &self.loops {
            let placed = world.get::<crate::Transform>(looping.entity);
            if let Some(at) = placed.and_then(|_| position(world, looping.entity)) {
                each(Some(looping.entity), at);
            }
        }
    }

    /// Adds `data` of one take as `name`.
    #[cfg(test)]
    pub(crate) fn add(&mut self, name: &str, data: StaticSoundData) -> Sound {
        let takes = Box::new([data.frames.len()]);
        self.add_takes(name, data, takes)
    }

    /// Adds `data`, whose takes end at `takes` ([`decode::Decoded::takes`]), as `name`.
    pub(crate) fn add_takes(
        &mut self,
        name: &str,
        data: StaticSoundData,
        takes: Box<[usize]>,
    ) -> Sound {
        let index = u32::try_from(self.sounds.len()).expect("fewer than 2³² sounds");
        self.sounds.push(Held {
            name: name.into(),
            engines: false,
            data,
            takes,
            next: 0,
        });
        Sound(index)
    }

    /// Like [`add_takes`](Self::add_takes), for a sound of the engine's own, which no script can
    /// name.
    pub(crate) fn add_engines(
        &mut self,
        name: &str,
        data: StaticSoundData,
        takes: Box<[usize]>,
    ) -> Sound {
        let sound = self.add_takes(name, data, takes);
        self.sounds[sound.0 as usize].engines = true;
        sound
    }

    pub(crate) fn add_music(&mut self, name: &str, encoded: Encoded) -> Music {
        let index = u32::try_from(self.music.len()).expect("fewer than 2³² pieces of music");
        self.music.push((name.into(), encoded));
        Music(index)
    }

    /// Replaces what `sound` holds. Later plays take the new data. Those playing play on unchanged,
    /// but its loops start again with it.
    #[cfg(feature = "dev")]
    pub(crate) fn replace(&mut self, sound: Sound, data: StaticSoundData, takes: Box<[usize]>) {
        let held = &mut self.sounds[sound.0 as usize];
        (held.data, held.takes, held.next) = (data, takes, 0);
        self.end_loops(RELOAD_FADE, |looping| looping.sound == sound);
    }

    /// Replaces what `music` holds.
    ///
    /// Later plays take the new content. One playing crossfades to it over [`RELOAD_FADE`], from
    /// where it was or as far into its loop. While the run's stopped, none plays, and the next play
    /// starts it from its start.
    #[cfg(feature = "dev")]
    pub(crate) fn replace_music(&mut self, music: Music, encoded: Encoded) {
        self.music[music.0 as usize].1 = encoded;
        let stopped = self.playback == Playback::Stopped;
        let playing = self.heard_music();
        let Some((_, _, handle)) = playing.filter(|(playing, ..)| *playing == music && !stopped)
        else {
            return;
        };
        let at = handle.take().map_or(0.0, |mut handle| {
            let at = handle.position();
            handle.stop(tween(RELOAD_FADE));
            at
        });
        self.start_heard(at, Some(RELOAD_FADE));
    }

    /// The music that's heard: the interlude's if there's one, else the game's.
    fn heard_music(&mut self) -> Option<&mut Wanted> {
        self.interlude.as_mut().or(self.now_playing.as_mut())
    }

    /// Starts the music that's to be heard from `at` seconds in, if it doesn't play and the run
    /// isn't stopped. It fades in over `fade`, or over its own for `None`.
    fn start_heard(&mut self, at: f64, fade: Option<Duration>) {
        if self.playback == Playback::Stopped {
            return;
        }
        let Some(&mut (music, own, None)) = self.heard_music() else {
            return;
        };
        let started = self.start_music(music, at, fade.unwrap_or(own));
        if let Some((_, _, handle)) = self.heard_music() {
            *handle = started;
        }
    }

    /// Stops the music that's heard, fading out over `fade`. It's still what was asked for.
    fn stop_heard(&mut self, fade: Duration) {
        if let Some((_, _, handle)) = self.heard_music()
            && let Some(mut handle) = handle.take()
        {
            handle.stop(tween(fade));
        }
    }

    /// Has what plays follow `playback` ([`Playback`]), within kira's 10 ms. Playing after a stop
    /// restarts the layers' music from its start, with the fade it had.
    #[cfg_attr(
        not(feature = "dev"),
        allow(dead_code, reason = "only development builds pause and stop")
    )]
    pub(crate) fn follow(&mut self, playback: Playback) {
        let was = mem::replace(&mut self.playback, playback);
        if was == playback {
            return;
        }
        if playback == Playback::Stopped {
            self.end_loops(Duration::ZERO, |_| true);
        }
        let Output::Open(mixer) = &mut self.output else {
            return;
        };
        let quickest = tween(Duration::ZERO);
        if playback == Playback::Stopped {
            for (mut handle, ..) in self.playing.drain(..) {
                handle.stop(quickest);
            }
        }
        // Paused tracks hold what's on them, and what starts on them, until they resume.
        mixer.settle(playback, self.held, QUICKEST);
        if playback == Playback::Stopped {
            self.stop_heard(Duration::ZERO);
        } else if was == Playback::Stopped {
            self.start_heard(0.0, None);
        }
    }

    /// Plays `sound` from `seconds[0]` to `seconds[1]`, looping if `looping`, in place of any it
    /// played before ([`Context::listen`]).
    ///
    /// It plays on the main bus, outside the run: neither pausing, stopping nor the time scale
    /// touch it. Plays nothing while the output isn't open or if `sound` holds no frames, and warns
    /// `audio.not_heard` if the mixer is full.
    ///
    /// [`Context::listen`]: crate::Context::listen
    #[cfg(feature = "dev")]
    pub(crate) fn listen(&mut self, sound: &DecodedSound, seconds: [f64; 2], looping: bool) {
        self.stop_listening();
        // `within` gives a span of a frame at least, and kira panics on a slice past the frames.
        if sound.data.frames.is_empty() {
            return;
        }
        let Output::Open(mixer) = &mut self.output else {
            return;
        };
        let span = sound.within(SoundSpan {
            seconds,
            hz: sound.whole().hz,
        });
        let [from, to] = span.seconds;
        let mut data = sound.data.slice(from..to);
        if looping {
            data = data.loop_region(0.0..);
        }
        match mixer.manager.play(data) {
            Ok(handle) => self.listening = Some((handle, from)),
            Err(error) => warn!(
                code = codes::AUDIO_NOT_HEARD.as_str(),
                "The sound listened to can't play: {error}"
            ),
        }
    }

    /// Where the sound listened to is playing, in seconds from its start. `None` once it ended or
    /// stopped, or when nothing was.
    #[cfg(feature = "dev")]
    pub(crate) fn listening(&self) -> Option<f64> {
        let (handle, from) = self.listening.as_ref()?;
        (handle.state() != PlaybackState::Stopped).then(|| from + handle.position())
    }

    /// Stops the sound listened to, if any, within kira's quickest fade.
    #[cfg(feature = "dev")]
    pub(crate) fn stop_listening(&mut self) {
        if let Some((mut handle, _)) = self.listening.take() {
            handle.stop(tween(Duration::ZERO));
        }
    }

    #[cfg(test)]
    pub(crate) fn frames(&self, sound: Sound) -> usize {
        self.sounds[sound.0 as usize].data.num_frames()
    }

    /// The loudest sample of `sound`'s frames, either side.
    #[cfg(all(test, feature = "dev"))]
    pub(crate) fn peak(&self, sound: Sound) -> f32 {
        let frames = self.sounds[sound.0 as usize].data.frames.iter();
        frames.fold(0.0, |peak, frame| {
            peak.max(frame.left.abs()).max(frame.right.abs())
        })
    }

    #[cfg(test)]
    pub(crate) fn music_frames(&self, music: Music) -> usize {
        self.music[music.0 as usize].1.frames
    }

    /// Plays `sound` from `place` in `world` now ([`Context::play_sound`]).
    ///
    /// # Panics
    ///
    /// If `sound` is another context's, past those loaded here.
    ///
    /// [`Context::play_sound`]: crate::Context::play_sound
    pub(crate) fn play(
        &mut self,
        sound: Sound,
        place: Place,
        options: SoundOptions,
        world: &World,
    ) {
        self.start(sound, Spot::new(place, world), options, world);
    }

    /// Plays `sound` on the interface's bus now ([`Context::play_interface_sound`]).
    ///
    /// # Panics
    ///
    /// If `sound` is another context's, past those loaded here.
    ///
    /// [`Context::play_interface_sound`]: crate::Context::play_interface_sound
    pub(crate) fn play_interface(&mut self, sound: Sound, options: SoundOptions, world: &World) {
        self.start(sound, Spot::Interface, options, world);
    }

    /// How far into the interface's sound last started the mix is, in seconds. It's 0 until the
    /// output's device opens, so it says when a sound played at once is first heard.
    ///
    /// `None` once that has ended, and in a run that plays no sound.
    pub(crate) fn interface_at(&self) -> Option<f64> {
        let mut playing = self.playing.iter().rev();
        let (handle, ..) = playing.find(|(_, spot, _)| matches!(spot, Spot::Interface))?;
        (handle.state() != PlaybackState::Stopped).then(|| handle.position())
    }

    /// Ends the interface's sounds over `fade`.
    pub(crate) fn stop_interface(&mut self, fade: Duration) {
        for (handle, spot, _) in &mut self.playing {
            if matches!(spot, Spot::Interface) {
                handle.stop(tween(fade));
            }
        }
    }

    /// Plays `sound` as loud as the player has `bus` ([`Context::sample_sound`]).
    ///
    /// It goes round the bus's own track, so neither the game's volume nor a hold touches it.
    ///
    /// # Panics
    ///
    /// If `sound` is another context's, past those loaded here.
    ///
    /// [`Context::sample_sound`]: crate::Context::sample_sound
    pub(crate) fn sample(&mut self, sound: Sound, bus: Bus) {
        let music = self.now_playing.is_some() || self.interlude.is_some();
        if self.playback != Playback::Playing || (bus == Bus::Music && music) {
            return;
        }
        let held = &self.sounds[sound.0 as usize];
        let Output::Open(mixer) = &mut self.output else {
            debug!(sound = &*held.name, ?bus, silent = true, "Sound sampled");
            return;
        };
        let data = held.data.clone();
        // One that finds its track full is left out: another is heard there.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a full track leaves the sound out, and another is heard there"
        )]
        let _ = match bus {
            Bus::Main => mixer.manager.play(data),
            Bus::Music => mixer.music.player.play(data),
            Bus::Sounds => mixer.sounds.player.play(data),
            Bus::Interface => mixer.interface.player.play(data),
        };
        debug!(sound = &*held.name, ?bus, "Sound sampled");
    }

    /// Holds the world's sounds where they are, or lets them go on ([`Context::hold_world`]).
    ///
    /// They fade over [`HOLD_FADE`] either way. None starts while they're held: one a tick queued
    /// or a layer plays is dropped. It's apart from the run's [`Playback`]: they play once the run
    /// plays and nothing holds them, whichever ends first.
    ///
    /// [`Context::hold_world`]: crate::Context::hold_world
    pub(crate) fn hold_sounds(&mut self, held: bool) {
        self.held = held;
        if let Output::Open(mixer) = &mut self.output {
            mixer.settle(self.playback, held, HOLD_FADE);
        }
    }

    /// Ends the world's sounds, over [`QUICKEST`]. Those held end as they're let go, within it.
    ///
    /// Loops that play go on until the world they're in goes.
    pub(crate) fn stop_sounds(&mut self) {
        if self.held {
            self.end_loops(Duration::ZERO, |_| true);
        }
        self.playing.retain_mut(|(handle, spot, _)| {
            let interface = matches!(spot, Spot::Interface);
            if !interface {
                handle.stop(tween(Duration::ZERO));
            }
            interface
        });
    }

    /// Plays what `world`'s ticks queued, emptying its queue: sounds, then the music, then the
    /// volumes. In a run that plays no sound, it only empties the queue and keeps the music and
    /// volumes asked for.
    ///
    /// # Panics
    ///
    /// If a sound or music queued is another context's.
    pub(crate) fn play_queued(&mut self, world: &mut World) {
        self.follow_scale(world);
        let Some(queue) = world.resource_mut::<Queue>() else {
            return;
        };
        self.resolve(queue);
        let mix = queue.take_mix();
        mem::swap(&mut queue.sounds, &mut self.queued);
        let mut queued = mem::take(&mut self.queued);
        for (sound, spot, options) in queued.drain(..) {
            self.start(sound, spot, options, world);
        }
        self.queued = queued;
        self.follow_queued(mix);
    }

    /// Plays the music and sets the volumes a queue held.
    ///
    /// Music by a name no music has plays nothing, warning `audio.no_music` once per name.
    pub(crate) fn follow_queued(&mut self, mix: Mix) {
        if let Some((asked, fade)) = mix.music {
            let music = match asked {
                Asked::Handle(music) => Some(music),
                Asked::Named(None) => Some(None),
                Asked::Named(Some(name)) => self.music_named(name).map(Some),
            };
            if let Some(music) = music {
                self.play_music(music, fade);
            }
        }
        for (bus, volume) in Bus::ALL.into_iter().zip(mix.volumes) {
            if let Some((volume, fade)) = volume {
                self.set_volume(bus, volume, fade);
            }
        }
    }

    /// The music added as `name`. `None` if there's none, warning `audio.no_music` the first time
    /// ([`unwarned`]).
    fn music_named(&mut self, name: Arc<str>) -> Option<Music> {
        if let Some(at) = self.music.iter().position(|(held, _)| **held == *name) {
            return Some(Music(
                u32::try_from(at).expect("fewer than 2³² pieces of music"),
            ));
        }
        if unwarned(&mut self.unknown_music, &name) {
            let names: Vec<&str> = self.music.iter().map(|(held, _)| &**held).collect();
            let name = crate::cut(&name, NAME_SHOWN);
            warn!(
                code = codes::AUDIO_NO_MUSIC.as_str(),
                music = &*name,
                "No music was added as {name:?}, so it plays nothing: the music is {names:?}"
            );
        }
        None
    }

    /// Like [`play_queued`](Self::play_queued), for a tick that rollback reruns.
    ///
    /// Skips one play per sound in `played`, which the tick's earlier runs played, and adds what it
    /// plays to `played`. Sounds an earlier run played that this run doesn't queue have played all
    /// the same.
    ///
    /// For a tick still predicted, the caller has already set aside its music and volumes.
    pub(crate) fn play_queued_again(&mut self, world: &mut World, played: &mut Vec<Sound>) {
        self.follow_scale(world);
        let Some(queue) = world.resource_mut::<Queue>() else {
            return;
        };
        self.resolve(queue);
        let mix = queue.take_mix();
        let mut queued = mem::take(&mut queue.sounds);
        let mut before = played.clone();
        for &(sound, spot, options) in &queued {
            match before.iter().position(|&was| was == sound) {
                Some(at) => {
                    before.swap_remove(at);
                }
                None => {
                    self.start(sound, spot, options, world);
                    played.push(sound);
                }
            }
        }
        queued.clear();
        // Kept for its memory.
        if let Some(queue) = world.resource_mut::<Queue>() {
            queue.sounds = queued;
        }
        self.follow_queued(mix);
    }

    /// Moves the sounds `queue` holds by name among those it holds by handle.
    ///
    /// Leaves out names no sound has. Each such name warns `audio.no_sound` the first time, up to
    /// [`MOST_UNKNOWN`] names.
    fn resolve(&mut self, queue: &mut Queue) {
        queue.named_bytes = 0;
        for (name, spot, options) in queue.named.drain(..) {
            if let Some(sound) = self.sound_named(&name) {
                queue.sounds.push((sound, spot, options));
            }
        }
    }

    /// The game's sound added as `name`. `None` if there's none, warning `audio.no_sound` the first
    /// time ([`unwarned`]).
    fn sound_named(&mut self, name: &str) -> Option<Sound> {
        let named = |held: &Held| !held.engines && *held.name == *name;
        if let Some(at) = self.sounds.iter().position(named) {
            return Some(Sound(u32::try_from(at).expect("fewer than 2³² sounds")));
        }
        if unwarned(&mut self.unknown, name) {
            let games = self.sounds.iter().filter(|held| !held.engines);
            let names: Vec<&str> = games.map(|held| &*held.name).collect();
            let name = crate::cut(name, NAME_SHOWN);
            warn!(
                code = codes::AUDIO_NO_SOUND.as_str(),
                sound = &*name,
                "No sound was added as {name:?}, so it plays nothing: the sounds are {names:?}"
            );
        }
        None
    }

    /// Starts `sound` from `spot` at `options`' volume and pitch, if the output's open and the run
    /// is playing. The world's sounds don't start while they're held.
    ///
    /// Past the 128 sounds a bus plays at once, the sound is left out, and `audio.full` warns as
    /// the bus fills. Without an output, such as headless, it's logged as started all
    /// the same, with `silent`, so an agent sees what a game plays.
    fn start(&mut self, sound: Sound, mut spot: Spot, options: SoundOptions, world: &World) {
        let loaded = self.sounds.len();
        let Some(held) = self.sounds.get_mut(sound.0 as usize) else {
            panic!(
                "sound {} is another context's, of the {loaded} loaded here",
                sound.0
            );
        };
        let interface = matches!(spot, Spot::Interface);
        if self.playback != Playback::Playing || (self.held && !interface) {
            return;
        }
        let name = &held.name;
        let take = held.next;
        held.next = (take + 1) % held.takes.len();
        let Output::Open(mixer) = &mut self.output else {
            debug!(sound = &**name, take, silent = true, "Sound started");
            return;
        };
        let (panning, volume) = heard(self.listener.as_ref(), spot.follow(world));
        let own = decibels(options.volume);
        let mut data = held.data.clone();
        if held.takes.len() > 1 {
            let start = take.checked_sub(1).map_or(0, |last| held.takes[last]);
            data.slice = Some((start, held.takes[take]));
        }
        let data = data.panning(panning).volume(quieter(volume, own));
        let (channel, rate) = if interface {
            let pitch = PlaybackRate(f64::from(options.pitch));
            (&mut mixer.interface, Value::Fixed(pitch))
        } else {
            let scaled = mixer.rate(options.pitch);
            (&mut mixer.sounds, scaled)
        };
        let full = &mut self.full[usize::from(interface)];
        match channel.game.play(data.playback_rate(rate)) {
            Ok(handle) => {
                *full = false;
                debug!(sound = &**name, take, "Sound started");
                self.playing.push((handle, spot, own));
            }
            // A static sound always makes one: the bus is full.
            Err(_) => {
                if !mem::replace(full, true) {
                    warn!(
                        code = codes::AUDIO_FULL.as_str(),
                        sound = &**name,
                        "The bus plays 128 sounds at once, the most it takes: {name:?} is left \
                         out, and those after it until one ends"
                    );
                }
            }
        }
    }

    /// Plays `music`, or none, in place of the music playing, fading over `fade`
    /// ([`Context::play_music`]). While the run's stopped, the music starts at the next play, and
    /// while an interlude plays, as it ends.
    ///
    /// # Panics
    ///
    /// If `music` is another context's, past those loaded here.
    ///
    /// [`Context::play_music`]: crate::Context::play_music
    pub(crate) fn play_music(&mut self, music: Option<Music>, fade: Duration) {
        self.check_music(music);
        if self.music_playing() == music {
            return;
        }
        let wanted = music.map(|music| (music, fade, None));
        if self.interlude.is_some() {
            self.now_playing = wanted;
            return;
        }
        self.stop_heard(fade);
        self.now_playing = wanted;
        self.start_heard(0.0, None);
    }

    /// The music the game last asked for, whether or not an interlude plays in its place.
    pub(crate) fn music_playing(&self) -> Option<Music> {
        self.now_playing.as_ref().map(|&(music, ..)| music)
    }

    /// Plays `music` in place of the game's own, until `None` gives way to the game's, each fading
    /// over `fade` ([`Context::set_interlude`]).
    ///
    /// # Panics
    ///
    /// If `music` is another context's, past those loaded here.
    ///
    /// [`Context::set_interlude`]: crate::Context::set_interlude
    pub(crate) fn set_interlude(&mut self, music: Option<Music>, fade: Duration) {
        self.check_music(music);
        if self.interlude.as_ref().map(|&(music, ..)| music) == music {
            return;
        }
        self.stop_heard(fade);
        self.interlude = music.map(|music| (music, fade, None));
        self.start_heard(0.0, Some(fade));
    }

    /// Panics if `music` is another context's, past those loaded here.
    fn check_music(&self, music: Option<Music>) {
        if let Some(Music(index)) = music {
            let loaded = self.music.len();
            assert!(
                (index as usize) < loaded,
                "music {index} is another context's, of the {loaded} loaded here"
            );
        }
    }

    /// Starts `music` looping on the music's bus, if the output's open.
    ///
    /// It starts from `at` seconds in, or as far into its loop, fading in over `fade`. Without an
    /// output, it's logged as started all the same, with `silent`, like a sound. Warns
    /// `audio.music_failed` if it can't start.
    fn start_music(&mut self, music: Music, at: f64, fade: Duration) -> Option<MusicHandle> {
        let (name, encoded) = &self.music[music.0 as usize];
        let Output::Open(mixer) = &mut self.output else {
            debug!(music = &**name, at, silent = true, "Music started");
            return None;
        };
        let stream = Stream::new(encoded.bytes.clone(), name);
        let stream = stream.expect("a music's bytes probe as they did as they were read");
        let at = at % (encoded.frames as f64 / f64::from(stream.decoding.rate));
        let data = StreamingSoundData::from_decoder(stream)
            .loop_region(..)
            .start_position(at)
            .fade_in_tween(tween(fade));
        match mixer.music.game.play(data) {
            Ok(handle) => {
                // `at` in seconds: a reload starts from where it was.
                debug!(music = &**name, at, "Music started");
                Some(handle)
            }
            // A seek to where it starts failed, or the track is full.
            Err(error) => {
                warn!(
                    code = codes::AUDIO_MUSIC_FAILED.as_str(),
                    music = &**name,
                    "Music {name:?} can't start: {error}"
                );
                None
            }
        }
    }

    /// Sets the game's volume of `bus` to `volume` over `fade` ([`Context::set_volume`]).
    ///
    /// # Panics
    ///
    /// If `volume` isn't a finite number.
    ///
    /// [`Context::set_volume`]: crate::Context::set_volume
    pub(crate) fn set_volume(&mut self, bus: Bus, volume: f32, fade: Duration) {
        let Some(volume) = changed(&mut self.levels.game[bus as usize], volume).map(decibels)
        else {
            return;
        };
        let Output::Open(mixer) = &mut self.output else {
            return;
        };
        let fade = tween(fade);
        match bus {
            Bus::Main => mixer.main[0].set_volume(volume, fade),
            Bus::Music => mixer.music.game.set_volume(volume, fade),
            Bus::Sounds => mixer.sounds.game.set_volume(volume, fade),
            Bus::Interface => mixer.interface.game.set_volume(volume, fade),
        }
    }

    pub(crate) fn volume(&self, bus: Bus) -> f32 {
        self.levels.game[bus as usize]
    }

    /// Sets the player's volume of `bus` to `volume` over `fade` ([`Context::set_player_volume`]).
    ///
    /// # Panics
    ///
    /// If `volume` isn't a finite number.
    ///
    /// [`Context::set_player_volume`]: crate::Context::set_player_volume
    pub(crate) fn set_player_volume(&mut self, bus: Bus, volume: f32, fade: Duration) {
        let Some(volume) = changed(&mut self.levels.player[bus as usize], volume).map(slid) else {
            return;
        };
        let Output::Open(mixer) = &mut self.output else {
            return;
        };
        let fade = tween(fade);
        match bus {
            Bus::Main => mixer.main[1].set_volume(volume, fade),
            Bus::Music => mixer.music.player.set_volume(volume, fade),
            Bus::Sounds => mixer.sounds.player.set_volume(volume, fade),
            Bus::Interface => mixer.interface.player.set_volume(volume, fade),
        }
    }

    pub(crate) fn player_volume(&self, bus: Bus) -> f32 {
        self.levels.player[bus as usize]
    }

    /// Plays both sides of everything alike, or as it's mixed.
    pub(crate) fn set_mono(&mut self, mono: bool) {
        self.levels.mono = mono;
        if let Output::Open(mixer) = &self.output {
            mixer.mono.store(mono, Ordering::Relaxed);
        }
    }

    #[cfg(test)]
    pub(crate) fn mono(&self) -> bool {
        self.levels.mono
    }

    /// Muffles the music and the world's sounds by `amount` over `fade` ([`Context::set_muffled`]).
    ///
    /// # Panics
    ///
    /// If `amount` isn't a finite number.
    ///
    /// [`Context::set_muffled`]: crate::Context::set_muffled
    pub(crate) fn set_muffled(&mut self, amount: f32, fade: Duration) {
        assert!(
            amount.is_finite(),
            "what plays is muffled by {amount}, not a number"
        );
        let amount = amount.clamp(0.0, 1.0);
        if mem::replace(&mut self.levels.muffled, amount) == amount {
            return;
        }
        if let Output::Open(mixer) = &mut self.output {
            let eased = Tween {
                easing: Easing::InOutPowi(2),
                ..tween(fade)
            };
            mixer.muffled.set(f64::from(amount), eased);
        }
    }

    /// Has the sounds, those playing included, play at `world`'s time scale, within kira's
    /// 10 ms. Music plays at its own rate.
    ///
    /// It runs once each tick has run, before the tick's sounds start, and as each frame hears, so
    /// a restore's scale reaches the sounds too.
    fn follow_scale(&mut self, world: &World) {
        let scale = world.time_scale();
        if mem::replace(&mut self.levels.scale, scale) == scale {
            return;
        }
        if let Output::Open(mixer) = &mut self.output {
            mixer.scale.set(f64::from(scale), tween(Duration::ZERO));
        }
    }

    /// Takes the output `made`, or why it couldn't be.
    ///
    /// It plays what the layers' music is, paused if the run is. Warns `audio.no_output` if it
    /// couldn't be made, and the run plays no sound.
    fn opened(&mut self, made: Result<Mixer<B>, String>) {
        match made {
            Ok(mixer) => {
                let mut mixer = Box::new(mixer);
                mixer.settle(self.playback, self.held, QUICKEST);
                self.output = Output::Open(mixer);
                // Those that started unheard start again.
                self.loops.clear();
                self.start_heard(0.0, None);
            }
            Err(error) => {
                warn!(
                    code = codes::AUDIO_NO_OUTPUT.as_str(),
                    "The sound's output can't start: {error}; the run plays no sound"
                );
                self.output = Output::Silent;
            }
        }
    }
}

/// A tween over `fade`, at least [`QUICKEST`].
fn tween(fade: Duration) -> Tween {
    Tween {
        duration: fade.max(QUICKEST),
        ..Tween::default()
    }
}

/// Sets `held`, a bus's volume, to `volume`, below 0 being silence. Gives it if it changed.
///
/// # Panics
///
/// If `volume` isn't a finite number.
fn changed(held: &mut f32, volume: f32) -> Option<f32> {
    assert!(
        volume.is_finite(),
        "a bus's volume is {volume}, not a number"
    );
    let volume = volume.max(0.0);
    (mem::replace(held, volume) != volume).then_some(volume)
}

/// `amplitude` in decibels: 1 is 0 dB, and 0.5 is about -6 dB.
///
/// It's floored at kira's silence, -60 dB. An amplitude of 0 or below is silence.
fn decibels(amplitude: f32) -> Decibels {
    if amplitude > 0.0 {
        Decibels((20.0 * log10f(amplitude)).max(Decibels::SILENCE.0))
    } else {
        Decibels::SILENCE
    }
}

/// A player's volume in decibels, from where its slider is: 1 is 0 dB, and 0 silence.
///
/// It loses 10 dB each time the slider halves, heard as about half as loud. By amplitude, half the
/// slider's way would barely be quieter, and nearly all it does would be at its end.
fn slid(position: f32) -> Decibels {
    if position > 0.0 {
        Decibels((10.0 * log2f(position)).max(Decibels::SILENCE.0))
    } else {
        Decibels::SILENCE
    }
}

/// `heard`, a place's volume, lowered by `own`, a play's: their sum, floored at kira's silence.
fn quieter(heard: Decibels, own: Decibels) -> Decibels {
    if heard.0 <= Decibels::SILENCE.0 || own.0 <= Decibels::SILENCE.0 {
        return Decibels::SILENCE;
    }
    Decibels((heard.0 + own.0).max(Decibels::SILENCE.0))
}

/// How `listener` hears a sound at `at`, by [`Place`]'s rules with [`PAN`], [`FADE`], [`SIDE_PAN`]
/// and [`HEARD`]. From nowhere, or without a listener: centered, full volume. At a point that
/// isn't a number: silent.
fn heard(listener: Option<&Listener>, at: Option<DVec3>) -> (Panning, Decibels) {
    let (Some(listener), Some(at)) = (listener, at) else {
        return (Panning::CENTER, Decibels::IDENTITY);
    };
    let silent = (Panning::CENTER, Decibels::SILENCE);
    match *listener {
        Listener::View(listener, from) => {
            let clip = listener * (at - from).as_vec3().extend(1.0);
            let [x, y] = [clip.x / clip.w, clip.y / clip.w];
            if !(clip.w > 0.0 && x.is_finite() && y.is_finite()) {
                return silent;
            }
            // Clip space spans the view from -1 to 1.
            let beyond = (x.abs().max(y.abs()) - 1.0).max(0.0);
            let volume = decibels(1.0 - beyond / (2.0 * FADE));
            (Panning(x.clamp(-1.0, 1.0) * PAN), volume)
        }
        Listener::Ears(listener, from) => {
            let own = listener.transform_point3((at - from).as_vec3());
            let distance = own.length();
            if !distance.is_finite() {
                return silent;
            }
            let side = if distance > 0.0 {
                own.x / distance
            } else {
                0.0
            };
            let [near, far] = HEARD;
            let fading = ((distance - near) / (far - near)).clamp(0.0, 1.0);
            (
                Panning(side * SIDE_PAN),
                Decibels(Decibels::SILENCE.0 * fading),
            )
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
