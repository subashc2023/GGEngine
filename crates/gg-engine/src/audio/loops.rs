//! Sounds that play over and over from their entities ([`SoundLoop`]).
//!
//! They follow from the world: each frame starts, moves and ends them by the components it finds.
//! So a scene, a restore, a joined session or a tick run again leaves the right ones playing, and
//! nothing has to stop them.

use std::mem;
use std::time::Duration;

use kira::backend::Backend;
use kira::sound::PlaybackState;
use kira::sound::static_sound::StaticSoundHandle;
use kira::{Decibels, Panning, Tween};
use tracing::debug;

use super::{Audio, Output, Playback, Sound, decibels, heard, position, quieter, tween};
use crate::{Component, Entity, Transform, World};

/// The most loops that play at once: the loudest where the view hears them. A crowd of torches past
/// so many sounds no fuller, and each costs the audio thread.
const MOST: usize = 32;

/// The most loops on their track: those that play, and as many that fade out.
pub(super) const ROOM: usize = 2 * MOST;

/// How long a loop fades in and out, as it comes, goes, or gives way to a louder one.
const FADE: Duration = Duration::from_millis(150);

/// How much louder another loop must be to take the place of one that plays, in decibels. Otherwise
/// two as loud would change places each frame.
const KEEPS: f32 = 3.0;

/// Plays a sound over and over from its entity, such as a fire's crackle, an engine's hum or a
/// river, for as long as the entity has it.
///
/// - The game's view pans and fades it like a sound from a [`Place`](crate::Place). An entity
///   without a [`Transform`] plays it from nowhere, as loud wherever the view looks, such as wind.
/// - It starts, changes and ends as the component does, and fades, so it never clicks. Scenes hold
///   it, and scripts set it like any component.
/// - It starts partway into the sound, elsewhere for each entity, so that a row of torches doesn't
///   sound as one.
/// - It plays on the sounds' bus, at the world's time scale, and holds as the world does. The
///   loudest 32 play at once, apart from the 128 other sounds.
///
/// The sound's end should meet its start, because nothing hides the seam. Of a sound file's takes,
/// the first plays.
#[derive(Clone, Debug, PartialEq, Component)]
pub struct SoundLoop {
    /// The name the sound was added as ([`Context::add_sounds`](crate::Context::add_sounds)). Empty
    /// plays none. A name no sound has plays nothing, and warns `audio.no_sound` once.
    pub sound: String,
    /// An amplitude, like [`SoundOptions::volume`](crate::SoundOptions::volume): 1 as the file
    /// holds it, 0.5 about -6 dB, 0 silent.
    #[reflect(min = 0.0, default = 1.0)]
    pub volume: f32,
    /// Pitch and speed together, as a rate: 2 is an octave up at twice the speed.
    #[reflect(min = 0.01, max = 100.0, default = 1.0)]
    pub pitch: f32,
}

impl Default for SoundLoop {
    fn default() -> Self {
        Self {
            sound: String::new(),
            volume: 1.0,
            pitch: 1.0,
        }
    }
}

impl SoundLoop {
    /// A loop of the sound added as `sound`, as its file holds it.
    pub fn of(sound: impl Into<String>) -> Self {
        Self {
            sound: sound.into(),
            ..Self::default()
        }
    }
}

/// A loop that plays.
pub(super) struct Looping {
    pub(super) entity: Entity,
    pub(super) sound: Sound,
    /// `None` in a run that plays no sound.
    pub(super) handle: Option<StaticSoundHandle>,
    pitch: f32,
    /// Whether the frame being handed off has it.
    stays: bool,
}

impl Looping {
    fn stop(mut self, fade: Duration) {
        if let Some(handle) = &mut self.handle {
            handle.stop(tween(fade));
        }
    }
}

/// A loop as the view hears it.
pub(super) struct Audible {
    entity: Entity,
    sound: Sound,
    panning: Panning,
    volume: Decibels,
    pitch: f32,
    /// Which of those playing it is.
    playing: Option<usize>,
}

impl Audible {
    /// How it ranks among the others.
    fn rank(&self) -> f32 {
        let keeps = if self.playing.is_some() { KEEPS } else { 0.0 };
        self.volume.0 + keeps
    }
}

impl<B: Backend> Audio<B> {
    /// Has the loops of `world` play that the view hears best, and ends the others.
    ///
    /// While the run or the world holds, so do the loops, and changes wait. Once it has followed as
    /// many loops, it allocates nothing but as one starts.
    pub(super) fn follow_loops(&mut self, world: &World) {
        if self.playback != Playback::Playing || self.held {
            return;
        }
        let _zone = gg_core::zone!();
        let mut audible = mem::take(&mut self.audible);
        // Loops of a crowd name the same sound, so it's looked for where the last was found.
        let mut last = None;
        for (entity, looped) in world.query::<(Entity, &SoundLoop)>() {
            audible.extend(self.audible(world, entity, looped, &mut last));
        }
        if audible.len() > MOST {
            audible.select_nth_unstable_by(MOST, |a, b| b.rank().total_cmp(&a.rank()));
            audible.truncate(MOST);
        }
        for looping in &mut self.loops {
            looping.stays = false;
        }
        for heard in audible.drain(..) {
            match heard.playing {
                Some(at) => self.keep_loop(at, &heard),
                None => self.start_loop(&heard),
            }
        }
        self.audible = audible;
        self.end_loops(FADE, |looping| !looping.stays);
    }

    /// Ends the loops that `ends` says over `fade`. The next frame starts those the world still
    /// has.
    pub(super) fn end_loops(&mut self, fade: Duration, ends: impl Fn(&Looping) -> bool) {
        for at in (0..self.loops.len()).rev() {
            if ends(&self.loops[at]) {
                self.loops.swap_remove(at).stop(fade);
            }
        }
    }

    /// `looped`, `entity`'s, as the view hears it. `None` if it doesn't, or no sound has its name.
    fn audible(
        &mut self,
        world: &World,
        entity: Entity,
        looped: &SoundLoop,
        last: &mut Option<Sound>,
    ) -> Option<Audible> {
        if looped.sound.is_empty() || !looped.volume.is_finite() {
            return None;
        }
        // One in the world waits for a view to hear it from.
        let at = match world.get::<Transform>(entity) {
            Some(_) => Some(position(world, entity).filter(|_| self.listener.is_some())?),
            None => None,
        };
        let (panning, volume) = heard(self.listener.as_ref(), at);
        let volume = quieter(volume, decibels(looped.volume));
        if volume == Decibels::SILENCE {
            return None;
        }
        let named = |sound: &Sound| {
            let held = &self.sounds[sound.0 as usize];
            !held.engines && *held.name == *looped.sound
        };
        let sound = match last.filter(named) {
            Some(sound) => sound,
            None => self.sound_named(&looped.sound)?,
        };
        *last = Some(sound);
        let playing = (self.loops.iter())
            .position(|looping| looping.entity == entity && looping.sound == sound);
        let pitch = if looped.pitch.is_finite() {
            looped.pitch.clamp(0.01, 100.0)
        } else {
            1.0
        };
        Some(Audible {
            entity,
            sound,
            panning,
            volume,
            pitch,
            playing,
        })
    }

    /// Moves the loop at `at` to where it's `heard` now.
    fn keep_loop(&mut self, at: usize, heard: &Audible) {
        let looping = &mut self.loops[at];
        looping.stays = true;
        let (Output::Open(mixer), Some(handle)) = (&mut self.output, &mut looping.handle) else {
            return;
        };
        // Over kira's default 10 ms, because a change at once would click.
        handle.set_panning(heard.panning, Tween::default());
        handle.set_volume(heard.volume, Tween::default());
        if mem::replace(&mut looping.pitch, heard.pitch) != heard.pitch {
            handle.set_playback_rate(mixer.rate(heard.pitch), Tween::default());
        }
        // Only a fault of the mixer ends one. The next frame starts it again.
        looping.stays = handle.state() != PlaybackState::Stopped;
    }

    fn start_loop(&mut self, heard: &Audible) {
        let held = &self.sounds[heard.sound.0 as usize];
        let frames = held.takes[0];
        if frames == 0 {
            return;
        }
        let silent = !matches!(self.output, Output::Open(_));
        let mut handle = None;
        if let Output::Open(mixer) = &mut self.output {
            let mut data = held.data.clone();
            data.slice = Some((0, frames));
            // A share of the sound by the entity, whose near numbers give far shares.
            let share = heard.entity.to_bits().wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32;
            let from = data.duration().as_secs_f64() * (share as f64 / (1_u64 << 32) as f64);
            let data = data
                .loop_region(..)
                .start_position(from)
                .panning(heard.panning)
                .volume(heard.volume)
                .playback_rate(mixer.rate(heard.pitch))
                .fade_in_tween(tween(FADE));
            // Full only while as many as play fade out. It starts once they have.
            let Ok(started) = mixer.loops.play(data) else {
                return;
            };
            handle = Some(started);
        }
        debug!(sound = &*held.name, entity = %heard.entity, silent, "Sound loop started");
        self.loops.push(Looping {
            entity: heard.entity,
            sound: heard.sound,
            handle,
            pitch: heard.pitch,
            stays: true,
        });
    }
}
