//! Sounds and music that layers load from audio files, and sounds from sound files.
//!
//! Sounds decode whole on load, and sound files ([`synth`]) render whole. Ticks queue them and
//! layers play them, each at its own volume and pitch if asked. Music decodes as it plays, one
//! piece at a time, looping. Ticks queue music and the buses' volumes too, and layers set them. What plays follows the run: the tool API pauses and
//! stops it. Both mix through volume buses in kira, whose mixer runs on cpal's audio thread
//! (ARCHITECTURE.md's Audio).
//!
//! The engine pans and fades each play itself, each frame ([`Place`]). It doesn't give each place a
//! kira spatial track, so a sound starts and follows its entity without a track made or dropped.
//!
//! Sounds follow the world's time scale ([`World::set_time_scale`]): at 0.25 each plays a quarter
//! as fast, and two octaves down. Music plays at its own rate, because a score that slowed at each
//! hit-stop would drag.

mod decode;
#[cfg(feature = "dev")]
mod fit;
#[cfg(feature = "dev")]
mod lines;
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
pub(crate) use decode::Decoded;
#[cfg(feature = "dev")]
pub(crate) use decode::MAX_MUSIC;
pub(crate) use decode::{Encoded, decode, is_sound_file, read_music};
#[cfg(feature = "dev")]
pub use fit::SoundFit;
#[cfg(feature = "dev")]
pub use lines::{NoiseBand, PitchLine, PitchPoint, SoundLines, SoundNumber};
#[cfg(feature = "dev")]
pub use paint::{SoundBrush, SoundStroke};
#[cfg(feature = "dev")]
pub use record::SoundRecorder;
#[cfg(feature = "dev")]
pub use refine::{SoundRefined, refine_sound};
#[cfg(feature = "dev")]
pub use spectrogram::{Comparison, DecodedSound, SoundImage, SoundSpan, spectrogram};

use std::mem;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gg_core::math::libm::log10f;
use gg_core::math::{DVec3, Mat4};
use gg_renderer::{Projection, Viewpoint};
use kira::backend::Backend;
use kira::backend::cpal::CpalBackend;
use kira::modulator::tweener::{TweenerBuilder, TweenerHandle};
use kira::sound::static_sound::{StaticSoundData, StaticSoundHandle};
use kira::sound::streaming::{StreamingSoundData, StreamingSoundHandle};
use kira::sound::{FromFileError, PlaybackState};
use kira::track::{MainTrackBuilder, TrackBuilder, TrackHandle};
use kira::{
    AudioManager, AudioManagerSettings, Decibels, Easing, Mapping, Panning, PlaybackRate, Tween,
    Value,
};
use tracing::{debug, info, warn};

use crate::{Entity, MAX_TIME_SCALE, World};

use decode::Stream;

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

/// How long music crossfades to its file's new content when the file changes, from where it was.
#[cfg(feature = "dev")]
const RELOAD_FADE: Duration = Duration::from_millis(100);

/// A sound loaded with [`Context::add_sound`], whole in memory.
///
/// Ticks queue it with [`World::play_sound`], and layers play it with [`Context::play_sound`], many
/// at once, each from its start. It's a handle of the context that loaded it.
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

/// A bus that what plays mixes through, with a volume layers set ([`Context::set_volume`]) and
/// ticks queue ([`World::set_volume`]).
///
/// [`Context::set_volume`]: crate::Context::set_volume
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Bus {
    /// The music's bus and the sounds'.
    Main,
    /// The music.
    Music,
    /// The sounds ticks queue and layers play.
    Sounds,
}

impl Bus {
    /// Each, in the order of [`Audio`]'s volumes.
    const ALL: [Self; 3] = [Self::Main, Self::Music, Self::Sounds];

    /// The bus scripts name `name`: `main`, `music` or `sounds`.
    pub(crate) fn named(name: &str) -> Option<Self> {
        match name {
            "main" => Some(Self::Main),
            "music" => Some(Self::Music),
            "sounds" => Some(Self::Sounds),
            _ => None,
        }
    }
}

/// How loud and how high one play of a sound is ([`World::play_sound_with`]).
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
            Self::Nowhere => None,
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
            Self::Nowhere => Place::Nowhere,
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
/// Sounds and music are queued by handle ([`World::play_sound`]), or by the name a layer added
/// them as, like scripts do. It's a resource, empty between ticks, so no snapshot holds one. No
/// hash, recording or scene reads it.
#[derive(Clone, Default)]
pub(crate) struct Queue {
    sounds: Vec<(Sound, Spot, SoundOptions)>,
    /// Each name shared with the VM that queued it, so a queue allocates nothing for it.
    named: Vec<(Arc<str>, Spot, SoundOptions)>,
    /// What `named` measures: [`QUEUED_BYTES`] and the name's bytes for each.
    named_bytes: u64,
    /// The music the tick asked for last, with its fade.
    music: Option<(Asked, Duration)>,
    /// The volumes the tick set last, with their fades, in [`Bus`]'s order.
    volumes: [Option<(f32, Duration)>; 3],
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
    /// What the sounds and the music queued by name measure, as a mod's room counts them
    /// (docs/LUAU.md's sandbox): [`QUEUED_BYTES`] and its name's bytes a sound, and the music's
    /// name.
    ///
    /// It's alike on every peer: each tick's runs queue the same, and the queue empties as the
    /// tick ends.
    pub(crate) fn bytes(&self) -> u64 {
        let music = match &self.music {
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
        self.music.as_ref()
    }

    /// The volume queued last for `bus`, with its fade.
    #[cfg(test)]
    pub(crate) fn volume(&self, bus: Bus) -> Option<(f32, Duration)> {
        self.volumes[bus as usize]
    }
}

impl World {
    /// Queues `sound` to play from `place` once the tick has run, in a run that plays sound
    /// ([`Context::add_sound`](crate::Context::add_sound)).
    ///
    /// What plays never feeds the world. Its hash, a recording and a replay know nothing of it, and
    /// each lockstep peer plays what its own ticks queue. Outside its ticks, a layer plays with
    /// [`Context::play_sound`](crate::Context::play_sound). Once the queue has held as many sounds,
    /// it allocates nothing.
    pub fn play_sound(&mut self, sound: Sound, place: Place) {
        self.play_sound_with(sound, place, SoundOptions::default());
    }

    /// Like [`play_sound`](Self::play_sound), at the volume and pitch `options` give.
    ///
    /// Varying the pitch a little each play keeps a sound heard often from sounding mechanical.
    ///
    /// # Panics
    ///
    /// - If `options`' volume isn't finite, or its pitch isn't a finite number above 0.
    pub fn play_sound_with(&mut self, sound: Sound, place: Place, options: SoundOptions) {
        if let Some(refused) = options.refused() {
            panic!("{refused}");
        }
        let spot = Spot::new(place, self);
        self.queue().sounds.push((sound, spot, options));
    }

    /// Queues `music` to play once the tick has run, like a layer's
    /// [`Context::play_music`](crate::Context::play_music): looping in place of what plays, or
    /// silence for `None`, fading over `fade`.
    ///
    /// Like sounds, what plays never feeds the world. The tick's last call wins. Asking for what
    /// already plays changes nothing, so a tick can ask each time it runs.
    pub fn play_music(&mut self, music: Option<Music>, fade: Duration) {
        self.queue().music = Some((Asked::Handle(music), fade));
    }

    /// Queues the music a layer added as `name`, or silence for `None`, like
    /// [`play_music`](Self::play_music), for scripts. A name no music has plays nothing, warning
    /// `audio.no_music` once per name as the queue plays, for the first [`MOST_UNKNOWN`] such
    /// names.
    pub(crate) fn play_music_named(&mut self, name: Option<Arc<str>>, fade: Duration) {
        self.queue().music = Some((Asked::Named(name), fade));
    }

    /// Queues `bus`'s volume to fade to `volume` over `fade` once the tick has run, like a layer's
    /// [`Context::set_volume`](crate::Context::set_volume). The tick's last call for a bus wins.
    ///
    /// # Panics
    ///
    /// - If `volume` isn't a finite number.
    pub fn set_volume(&mut self, bus: Bus, volume: f32, fade: Duration) {
        assert!(
            volume.is_finite(),
            "a bus's volume is {volume}, not a number"
        );
        self.queue().volumes[bus as usize] = Some((volume, fade));
    }

    /// Queues the sound a layer added as `name` ([`Context::add_sound`](crate::Context::add_sound))
    /// to play from `place`, like [`play_sound`](Self::play_sound), for scripts.
    ///
    /// A name no sound has plays nothing. It warns `audio.no_sound` once per name as the queue
    /// plays, for the first [`MOST_UNKNOWN`] such names. So the tick, which never reads what
    /// plays, runs alike in runs with and without the sound.
    pub(crate) fn play_named(&mut self, name: Arc<str>, place: Place, options: SoundOptions) {
        let spot = Spot::new(place, self);
        let queue = self.queue();
        let bytes = QUEUED_BYTES.saturating_add(name.len() as u64);
        queue.named_bytes = queue.named_bytes.saturating_add(bytes);
        queue.named.push((name, spot, options));
    }

    /// Gives the world a queue if it has none.
    fn queue(&mut self) -> &mut Queue {
        if self.resource::<Queue>().is_none() {
            self.insert_resource(Queue::default());
        }
        self.resource_mut::<Queue>().expect("inserted")
    }

    /// The sounds queued by handle and not yet played. It's for tests that call a game's ticks
    /// directly.
    #[doc(hidden)]
    pub fn sounds_queued(&self) -> impl Iterator<Item = (Sound, Place)> + '_ {
        let queued = self
            .resource::<Queue>()
            .map_or(&[][..], |queue| &queue.sounds);
        queued.iter().map(|&(sound, spot, _)| (sound, spot.place()))
    }
}

type MusicHandle = StreamingSoundHandle<FromFileError>;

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
    data: StaticSoundData,
    /// Where each take ends, in frames ([`decode::Decoded::takes`]).
    takes: Box<[usize]>,
    /// The take the next play plays: plays go round them.
    next: usize,
}

/// The run's sounds and music, kira's output (cpal's backend, except in tests) and what plays.
pub(crate) struct Audio<B: Backend = CpalBackend> {
    output: Output<B>,
    /// By index. Each play shares the data.
    sounds: Vec<Held>,
    /// By index: name and file as read. Each play decodes the file.
    music: Vec<(Box<str>, Encoded)>,
    /// Each with where it plays from and its own volume, so a stop stops them all.
    playing: Vec<(StaticSoundHandle, Spot, Decibels)>,
    /// The music layers last had play, with its fade and its play. The play is `None` while the
    /// output isn't open or the run is stopped.
    now_playing: Option<(Music, Duration, Option<MusicHandle>)>,
    /// The volumes as layers last set them, in [`Bus`]'s order. The output takes them as it opens.
    volumes: [f32; 3],
    /// The world's time scale as the sounds last followed it. The output takes it as it opens.
    scale: f32,
    /// The latest handed-off view that projects. `None` before any.
    listener: Option<Listener>,
    /// Swapped with a world's queue as the queue is played, so both keep their memory.
    queued: Vec<(Sound, Spot, SoundOptions)>,
    /// Whether the mixer was full as the last sound started, so it warns once as it fills.
    full: bool,
    /// The digests of names queued that no sound has, each warned of once ([`unwarned`]).
    unknown: Vec<u64>,
    /// The digests of names queued that no music has, each warned of once.
    unknown_music: Vec<u64>,
    playback: Playback,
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
            now_playing: None,
            volumes: [1.0; 3],
            scale: 1.0,
            listener: None,
            queued: Vec::new(),
            full: false,
            unknown: Vec::new(),
            unknown_music: Vec::new(),
            playback: Playback::default(),
            #[cfg(feature = "dev")]
            listening: None,
        }
    }
}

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
    /// It couldn't open, and a frame tries again from this time, [`RETRY`] after the last try.
    ///
    /// So headphones plugged in, or a monitor's speakers woken, after the run started still play.
    Failed(Instant),
    /// Open, its mixer on the backend's audio thread.
    Open(Box<Mixer<B>>),
}

/// An open output: its manager and the music and sounds tracks. Those tracks and the main track
/// are the buses.
///
/// kira's tracks have no rate, so `scale` is the sounds bus's: each sound's playback rate is its
/// pitch times this modulator's value, the world's time scale ([`Audio::follow_scale`]).
struct Mixer<B: Backend> {
    manager: AudioManager<B>,
    music: TrackHandle,
    sounds: TrackHandle,
    scale: TweenerHandle,
}

impl<B: Backend> Mixer<B> {
    fn settings(volumes: [f32; 3]) -> AudioManagerSettings<B>
    where
        B::Settings: Default,
    {
        AudioManagerSettings {
            main_track_builder: MainTrackBuilder::new().volume(decibels(volumes[0])),
            ..AudioManagerSettings::default()
        }
    }

    /// `manager` (made with [`settings`](Self::settings)) with the music and sounds tracks added,
    /// and the sounds at time scale `scale`. `volumes` are in [`Bus`]'s order.
    fn new(mut manager: AudioManager<B>, volumes: [f32; 3], scale: f32) -> Self {
        let [_, music, sounds] = volumes.map(decibels);
        let mut track = |volume: Decibels| {
            let track = manager.add_sub_track(TrackBuilder::new().volume(volume));
            track.expect("two of the 128 tracks kira's mixer takes")
        };
        let (music, sounds) = (track(music), track(sounds));
        let scale = manager.add_modulator(TweenerBuilder {
            initial_value: f64::from(scale),
        });
        let scale = scale.expect("one of the 16 modulators kira's mixer takes");
        Self {
            manager,
            music,
            sounds,
            scale,
        }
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

    /// Opens the output ([`open`]) if it isn't yet, as the first sound or music is added.
    pub(crate) fn open(&mut self) {
        if matches!(self.output, Output::Unopened) {
            let made = open(self.volumes, self.scale);
            self.opened(made, Instant::now());
        }
    }

    /// Pans and fades the sounds playing from a place, as the frame being handed off hears them.
    ///
    /// The frame is seen from `viewpoint`, at `size` pixels. Follows entities in `world`. Forgets
    /// sounds that ended.
    ///
    /// Warns `audio.output_failed` for output errors since, and kira reopens the default device.
    /// Warns `audio.music_failed` for music decoding errors, which stop the music. Allocates
    /// nothing unless something went wrong.
    ///
    /// Tries again to open an output that failed to, once [`RETRY`] has passed. A try that fails
    /// returns at once, because the system has no device to give.
    pub(crate) fn hear_from(&mut self, viewpoint: &Viewpoint, size: [u32; 2], world: &World) {
        self.follow_scale(world);
        if let Output::Failed(due) = self.output {
            let now = Instant::now();
            if now >= due {
                let made = open(self.volumes, self.scale);
                self.opened(made, now);
            }
        }
        let Output::Open(mixer) = &mut self.output else {
            return;
        };
        while let Some(error) = mixer.manager.backend_mut().pop_error() {
            warn!(
                code = "audio.output_failed",
                "The sound's output failed: {error}; it opens again on the default output device"
            );
        }
        if let Some((music, _, Some(handle))) = &mut self.now_playing {
            while let Some(error) = handle.pop_error() {
                let name = &*self.music[music.0 as usize].0;
                warn!(
                    code = "audio.music_failed",
                    music = name,
                    "Music {name:?} failed as it played: {error}; it stops"
                );
            }
        }
        if let Some(listener) = Listener::new(viewpoint, size) {
            self.listener = Some(listener);
        }
        let listener = self.listener.as_ref();
        self.playing.retain_mut(|(handle, spot, own)| {
            if handle.state() == PlaybackState::Stopped {
                return false;
            }
            if !matches!(spot, Spot::Nowhere) {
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
    /// Gives `each` where each sound playing from a place in the world is, and its entity if it
    /// plays from one.
    ///
    /// An entity's sound is where the latest tick left the entity while it lives, else where it was
    /// last. Sounds from nowhere are left out.
    #[cfg(feature = "dev")]
    pub(crate) fn places(&self, world: &World, each: &mut impl FnMut(Option<Entity>, DVec3)) {
        for (_, spot, _) in &self.playing {
            match *spot {
                Spot::Nowhere => {}
                Spot::At(at) => each(None, at),
                Spot::On(entity, last) => {
                    each(Some(entity), position(world, entity).unwrap_or(last))
                }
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
            data,
            takes,
            next: 0,
        });
        Sound(index)
    }

    pub(crate) fn add_music(&mut self, name: &str, encoded: Encoded) -> Music {
        let index = u32::try_from(self.music.len()).expect("fewer than 2³² pieces of music");
        self.music.push((name.into(), encoded));
        Music(index)
    }

    /// Replaces what `sound` holds. Later plays take the new data. Those playing play on unchanged.
    #[cfg(feature = "dev")]
    pub(crate) fn replace(&mut self, sound: Sound, data: StaticSoundData, takes: Box<[usize]>) {
        let held = &mut self.sounds[sound.0 as usize];
        (held.data, held.takes, held.next) = (data, takes, 0);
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
        let playing = self.now_playing.as_mut();
        let Some((_, fade, handle)) = playing.filter(|(playing, ..)| *playing == music && !stopped)
        else {
            return;
        };
        let fade = *fade;
        let at = handle.take().map_or(0.0, |mut handle| {
            let at = handle.position();
            handle.stop(tween(RELOAD_FADE));
            at
        });
        let handle = self.start_music(music, at, RELOAD_FADE);
        self.now_playing = Some((music, fade, handle));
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
        let Output::Open(mixer) = &mut self.output else {
            return;
        };
        let quickest = tween(Duration::ZERO);
        if playback == Playback::Stopped {
            for (mut handle, ..) in self.playing.drain(..) {
                handle.stop(quickest);
            }
            if let Some((_, _, handle)) = &mut self.now_playing
                && let Some(mut handle) = handle.take()
            {
                handle.stop(quickest);
            }
        }
        // Paused tracks hold what's on them, and what starts on them, until they resume.
        if playback == Playback::Paused {
            mixer.music.pause(quickest);
            mixer.sounds.pause(quickest);
        } else if was == Playback::Paused {
            mixer.music.resume(quickest);
            mixer.sounds.resume(quickest);
        }
        if was == Playback::Stopped
            && let Some((music, fade, None)) = self.now_playing
        {
            let handle = self.start_music(music, 0.0, fade);
            self.now_playing = Some((music, fade, handle));
        }
    }

    /// Plays `sound` from `seconds[0]` to `seconds[1]`, looping if `looping`, in place of any it
    /// played before ([`Context::listen`]).
    ///
    /// It plays on the main bus, outside the run: neither pausing, stopping nor the time scale
    /// touch it. Plays nothing while the output isn't open, and warns `audio.not_heard` if the
    /// mixer is full.
    ///
    /// [`Context::listen`]: crate::Context::listen
    #[cfg(feature = "dev")]
    pub(crate) fn listen(&mut self, sound: &DecodedSound, seconds: [f64; 2], looping: bool) {
        self.stop_listening();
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
                code = "audio.not_heard",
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
        let (music, volumes) = (queue.music.take(), mem::take(&mut queue.volumes));
        mem::swap(&mut queue.sounds, &mut self.queued);
        let mut queued = mem::take(&mut self.queued);
        for (sound, spot, options) in queued.drain(..) {
            self.start(sound, spot, options, world);
        }
        self.queued = queued;
        self.follow_queued(music, volumes);
    }

    /// Plays the music and sets the volumes a queue held.
    ///
    /// Music by a name no music has plays nothing, warning `audio.no_music` once per name.
    fn follow_queued(
        &mut self,
        music: Option<(Asked, Duration)>,
        volumes: [Option<(f32, Duration)>; 3],
    ) {
        if let Some((asked, fade)) = music {
            let music = match asked {
                Asked::Handle(music) => Some(music),
                Asked::Named(None) => Some(None),
                Asked::Named(Some(name)) => self.music_named(name).map(Some),
            };
            if let Some(music) = music {
                self.play_music(music, fade);
            }
        }
        for (bus, volume) in Bus::ALL.into_iter().zip(volumes) {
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
                code = "audio.no_music",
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
    /// The music and volumes it queued apply again. Asking for what plays, or for a volume a bus
    /// has, changes nothing.
    pub(crate) fn play_queued_again(&mut self, world: &mut World, played: &mut Vec<Sound>) {
        self.follow_scale(world);
        let Some(queue) = world.resource_mut::<Queue>() else {
            return;
        };
        self.resolve(queue);
        let (music, volumes) = (queue.music.take(), mem::take(&mut queue.volumes));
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
        self.follow_queued(music, volumes);
    }

    /// Moves the sounds `queue` holds by name among those it holds by handle.
    ///
    /// Leaves out names no sound has. Each such name warns `audio.no_sound` the first time, up to
    /// [`MOST_UNKNOWN`] names.
    fn resolve(&mut self, queue: &mut Queue) {
        queue.named_bytes = 0;
        for (name, spot, options) in queue.named.drain(..) {
            match self.sounds.iter().position(|held| *held.name == *name) {
                Some(at) => {
                    let index = u32::try_from(at).expect("fewer than 2³² sounds");
                    queue.sounds.push((Sound(index), spot, options));
                }
                None if unwarned(&mut self.unknown, &name) => {
                    let names: Vec<&str> = self.sounds.iter().map(|held| &*held.name).collect();
                    let name = crate::cut(&name, NAME_SHOWN);
                    warn!(
                        code = "audio.no_sound",
                        sound = &*name,
                        "No sound was added as {name:?}, so it plays nothing: the sounds are \
                         {names:?}"
                    );
                }
                None => {}
            }
        }
    }

    /// Starts `sound` from `spot` at `options`' volume and pitch, if the output's open and the run
    /// is playing.
    ///
    /// Past the 128 sounds kira's mixer plays at once, the sound is left out, and `audio.full`
    /// warns as the mixer fills. Without an output, such as headless, it's logged as started all
    /// the same, with `silent`, so an agent sees what a game plays.
    fn start(&mut self, sound: Sound, mut spot: Spot, options: SoundOptions, world: &World) {
        let loaded = self.sounds.len();
        let Some(held) = self.sounds.get_mut(sound.0 as usize) else {
            panic!(
                "sound {} is another context's, of the {loaded} loaded here",
                sound.0
            );
        };
        if self.playback != Playback::Playing {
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
        let data = data.playback_rate(mixer.rate(options.pitch));
        match mixer.sounds.play(data) {
            Ok(handle) => {
                self.full = false;
                debug!(sound = &**name, take, "Sound started");
                self.playing.push((handle, spot, own));
            }
            // A static sound always makes one: the mixer is full.
            Err(_) => {
                if !mem::replace(&mut self.full, true) {
                    warn!(
                        code = "audio.full",
                        sound = &**name,
                        "The mixer plays 128 sounds at once, the most it takes: {name:?} is left \
                         out, and those after it until one ends"
                    );
                }
            }
        }
    }

    /// Plays `music`, or none, in place of the music playing, fading over `fade`
    /// ([`Context::play_music`]). While the run's stopped, the music starts at the next play.
    ///
    /// # Panics
    ///
    /// If `music` is another context's, past those loaded here.
    ///
    /// [`Context::play_music`]: crate::Context::play_music
    pub(crate) fn play_music(&mut self, music: Option<Music>, fade: Duration) {
        if let Some(Music(index)) = music {
            let loaded = self.music.len();
            let here = (index as usize) < loaded;
            assert!(
                here,
                "music {index} is another context's, of the {loaded} loaded here"
            );
        }
        if self.music_playing() == music {
            return;
        }
        if let Some((_, _, Some(mut handle))) = self.now_playing.take() {
            handle.stop(tween(fade));
        }
        let stopped = self.playback == Playback::Stopped;
        let started = music.map(|music| {
            let handle = if stopped {
                None
            } else {
                self.start_music(music, 0.0, fade)
            };
            (music, fade, handle)
        });
        self.now_playing = started;
    }

    pub(crate) fn music_playing(&self) -> Option<Music> {
        self.now_playing.as_ref().map(|&(music, ..)| music)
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
        match mixer.music.play(data) {
            Ok(handle) => {
                // `at` in seconds: a reload starts from where it was.
                debug!(music = &**name, at, "Music started");
                Some(handle)
            }
            // A seek to where it starts failed, or the track is full.
            Err(error) => {
                warn!(
                    code = "audio.music_failed",
                    music = &**name,
                    "Music {name:?} can't start: {error}"
                );
                None
            }
        }
    }

    /// Sets `bus`'s volume to `volume` over `fade` ([`Context::set_volume`]).
    ///
    /// # Panics
    ///
    /// If `volume` isn't a finite number.
    ///
    /// [`Context::set_volume`]: crate::Context::set_volume
    pub(crate) fn set_volume(&mut self, bus: Bus, volume: f32, fade: Duration) {
        assert!(
            volume.is_finite(),
            "a bus's volume is {volume}, not a number"
        );
        let volume = volume.max(0.0);
        if mem::replace(&mut self.volumes[bus as usize], volume) == volume {
            return;
        }
        let Output::Open(mixer) = &mut self.output else {
            return;
        };
        let (volume, fade) = (decibels(volume), tween(fade));
        match bus {
            Bus::Main => mixer.manager.main_track().set_volume(volume, fade),
            Bus::Music => mixer.music.set_volume(volume, fade),
            Bus::Sounds => mixer.sounds.set_volume(volume, fade),
        }
    }

    pub(crate) fn volume(&self, bus: Bus) -> f32 {
        self.volumes[bus as usize]
    }

    /// Has the sounds, those playing included, play at `world`'s time scale, within kira's
    /// 10 ms. Music plays at its own rate.
    ///
    /// It runs once each tick has run, before the tick's sounds start, and as each frame hears, so
    /// a restore's scale reaches the sounds too.
    fn follow_scale(&mut self, world: &World) {
        let scale = world.time_scale();
        if mem::replace(&mut self.scale, scale) == scale {
            return;
        }
        if let Output::Open(mixer) = &mut self.output {
            mixer.scale.set(f64::from(scale), tween(Duration::ZERO));
        }
    }

    /// Takes the output `made` at `now`, or why it couldn't open.
    ///
    /// An output that opens plays what the layers' music is, paused if the run is. One that can't
    /// is tried again [`RETRY`] after `now`. The first failure warns `audio.no_output`, and later
    /// ones log at debug level.
    fn opened(&mut self, made: Result<Mixer<B>, String>, now: Instant) {
        let again = matches!(self.output, Output::Failed(_));
        match made {
            Ok(mixer) => {
                if again {
                    info!("The sound's output opened at last");
                }
                self.output = Output::Open(Box::new(mixer));
                if let Output::Open(mixer) = &mut self.output
                    && self.playback == Playback::Paused
                {
                    let quickest = tween(Duration::ZERO);
                    mixer.music.pause(quickest);
                    mixer.sounds.pause(quickest);
                }
                if self.playback != Playback::Stopped
                    && let Some((music, fade, None)) = self.now_playing
                {
                    let handle = self.start_music(music, 0.0, fade);
                    self.now_playing = Some((music, fade, handle));
                }
            }
            Err(error) if again => debug!("The sound's output still can't be opened: {error}"),
            Err(error) => warn!(
                code = "audio.no_output",
                "The sound's output can't be opened: {error}; the run plays no sound until it \
                 can, trying again every {} s",
                RETRY.as_secs()
            ),
        }
        if !matches!(self.output, Output::Open(_)) {
            self.output = Output::Failed(now + RETRY);
        }
    }
}

/// How long after an output fails to open a frame tries again.
const RETRY: Duration = Duration::from_secs(5);

/// Opens kira's output on the default device, with its mixer on cpal's audio thread.
///
/// Each bus is at its volume in `volumes` ([`Bus`]'s order), and the sounds at time scale
/// `scale`. Logs `audio.opened` (with its duration) at debug level. Fails with kira's reason if it
/// can't open.
fn open(volumes: [f32; 3], scale: f32) -> Result<Mixer<CpalBackend>, String> {
    let _zone = gg_core::zone!("open the sound's output");
    let started = Instant::now();
    let manager = AudioManager::<CpalBackend>::new(Mixer::settings(volumes));
    let mixer = Mixer::new(manager.map_err(|error| error.to_string())?, volumes, scale);
    debug!(
        code = "audio.opened",
        ms = crate::perf::millis(started.elapsed()),
        "The sound's output opened"
    );
    Ok(mixer)
}

/// A tween over `fade`, at least [`QUICKEST`].
fn tween(fade: Duration) -> Tween {
    Tween {
        duration: fade.max(QUICKEST),
        ..Tween::default()
    }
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
