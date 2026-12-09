//! Rumble: what ticks and layers have the player's gamepad do, mixed into one strength a motor.
//!
//! It's shaped like sound. Ticks queue rumbles in the world, and the run plays them once the tick
//! has run. So no hash, recording or snapshot knows of one. [`Rumbles`] mixes them by the run's
//! real time, and the window's loop hands the mix to the pads each frame ([`Told`]).

use std::mem;
use std::time::{Duration, Instant};

use crate::sealed::Sealed;
use crate::{Context, Pad, World};

/// The most rumbles mixed at once. Past it, the one that ends first gives way.
const MOST: usize = 32;

/// The most rumbles a tick queues. The rest are left out, so a mod's can't fill the run's memory.
const MOST_QUEUED: usize = 256;

/// The longest a rumble lasts, a day, so its end is a time the clock has.
const LONGEST: Duration = Duration::from_secs(24 * 60 * 60);

/// The longest a motor is told to run without hearing again. So a game that hangs leaves no pad
/// shaking for longer.
const LEASE: Duration = Duration::from_secs(1);

/// How long the menus' own rumble lasts ([`Context::sample_rumble`]).
const SAMPLE: Duration = Duration::from_millis(250);

/// How long before its lease ends a motor that shakes on is told again: more than a frame.
const RENEW: Duration = Duration::from_millis(50);

/// How hard a gamepad shakes, and for how long: [`World::rumble`](WorldRumble::rumble) and
/// [`Context::rumble`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rumble {
    /// The low motor's strength from 0 to 1: the heavy, slow shake of a landing or an explosion.
    pub low: f32,
    /// The high motor's strength from 0 to 1: the light, quick buzz of a shot or a scrape.
    pub high: f32,
    /// In real time, whatever the world's time scale.
    pub duration: Duration,
}

impl Rumble {
    /// Why it can't be felt, if it can't: a strength that isn't a finite number.
    pub(crate) fn refused(self) -> Option<String> {
        let bad = [("low", self.low), ("high", self.high)]
            .into_iter()
            .find(|(_, strength)| !strength.is_finite())?;
        Some(format!(
            "a rumble's {} strength is {}, not a finite number",
            bad.0, bad.1
        ))
    }
}

/// The rumbles a world's ticks queued, each with the player it's for.
///
/// It's a resource, empty between ticks, so no snapshot holds one. No hash, recording or scene
/// reads it.
#[derive(Clone, Default)]
pub(crate) struct Queue(Vec<(u8, Rumble)>);

impl Queue {
    #[cfg(test)]
    pub(crate) fn queued(&self) -> &[(u8, Rumble)] {
        &self.0
    }
}

/// What rumble adds to [`World`]: a tick's rumbles of players' gamepads.
///
/// It's implemented only for `World`. The [prelude](crate::prelude) brings it in scope.
pub trait WorldRumble: Sealed {
    /// Queues `rumble` for `player`'s gamepad, to start once the tick has run.
    ///
    /// Only that player's run feels it. A run outside a session is player 0's, and a server is no
    /// player's. It goes to the pad the player last used, and to none while they're on the keyboard
    /// and mouse. [`Context::rumble`] says how rumbles mix and when they stop.
    ///
    /// Like sound, it never feeds the world: its hash, a recording and a replay know nothing of it.
    /// A tick queues at most 256, and the rest are left out. Once the queue has held as many, it
    /// allocates nothing.
    ///
    /// # Panics
    ///
    /// - If a strength isn't a finite number. Others are kept within 0 and 1.
    fn rumble(&mut self, player: u8, rumble: Rumble);
}

impl WorldRumble for World {
    fn rumble(&mut self, player: u8, rumble: Rumble) {
        if let Some(refused) = rumble.refused() {
            panic!("{refused}");
        }
        if self.resource::<Queue>().is_none() {
            self.insert_resource(Queue::default());
        }
        let queue = self.resource_mut::<Queue>().expect("inserted");
        if queue.0.len() < MOST_QUEUED {
            queue.0.push((player, rumble));
        }
    }
}

impl Context {
    /// Shakes the player's gamepad now, for a layer. Ticks queue theirs with
    /// [`World::rumble`](WorldRumble::rumble).
    ///
    /// - It goes to the pad the player last used, and to none while they're on the keyboard and
    ///   mouse ([`input_device`](Self::input_device)).
    /// - Where rumbles overlap, each motor runs at the strongest of them, not their sum.
    /// - The player's `vibration` setting scales every one
    ///   ([`PlayerSettings`](crate::PlayerSettings)).
    /// - All stop, for good, when the world holds ([`hold_world`](Self::hold_world)), the run
    ///   pauses, the window loses focus, or the pad disconnects. None starts meanwhile.
    ///
    /// Headless runs, replays and tests shake nothing.
    ///
    /// # Panics
    ///
    /// - If a strength isn't a finite number. Others are kept within 0 and 1.
    pub fn rumble(&mut self, rumble: Rumble) {
        if let Some(refused) = rumble.refused() {
            panic!("{refused}");
        }
        if self.player.devices.on_pad() {
            self.player.rumbles.start(rumble, Instant::now());
        }
    }

    /// Shakes the player's gamepad like [`rumble`](Self::rumble), though the world holds: for a
    /// settings' slider to be felt at its new place.
    pub(crate) fn sample_rumble(&mut self) {
        if self.player.devices.on_pad() {
            self.player.rumbles.sample(Instant::now());
        }
    }

    /// Starts and empties what the world's tick queued for this run's player, once it has run.
    pub(crate) fn rumble_queued(&mut self) {
        self.take_rumbles(None);
    }

    /// Like [`rumble_queued`](Self::rumble_queued), for a tick that rollback reruns.
    ///
    /// It skips one rumble for each alike in `felt`, which the tick's earlier runs started, and
    /// adds to `felt` what it starts.
    pub(crate) fn rumble_queued_again(&mut self, felt: &mut Vec<Rumble>) {
        self.take_rumbles(Some(felt));
    }

    fn take_rumbles(&mut self, mut felt: Option<&mut Vec<Rumble>>) {
        // A server is no player's, where any other run without a player is player 0's.
        let own = self.player().or((!self.networked()).then_some(0));
        let Some(queue) = self.queued_rumbles() else {
            return;
        };
        if queue.0.is_empty() {
            return;
        }
        let mut queued = mem::take(&mut queue.0);
        // The first `left` of `felt` are those no rumble of this run was alike to yet.
        let mut left = felt.as_ref().map_or(0, |felt| felt.len());
        for (player, rumble) in queued.drain(..) {
            if own != Some(player) {
                continue;
            }
            if let Some(felt) = &mut felt {
                if let Some(at) = felt[..left].iter().position(|was| *was == rumble) {
                    left -= 1;
                    felt.swap(at, left);
                    continue;
                }
                felt.push(rumble);
            }
            self.rumble(rumble);
        }
        // Kept for its memory.
        if let Some(queue) = self.queued_rumbles() {
            queue.0 = queued;
        }
    }

    /// The strength and end of each motor at `now`, under the player's setting. With `felt` unset,
    /// as no pad can shake, every rumble stops.
    pub(crate) fn mix_rumbles(&mut self, felt: bool, now: Instant) -> Mix {
        if !felt {
            self.player.rumbles.stop();
        }
        let vibration = self.ui.front.settings.vibration;
        self.player.rumbles.mix(vibration, now)
    }
}

/// One of a pad's two motors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Motor {
    Low,
    High,
}

impl Motor {
    /// Each, in the order of a [`Mix`].
    pub(crate) const ALL: [Self; 2] = [Self::Low, Self::High];
}

/// How hard a motor shakes, over 0 and at most 1, until when. `None` for one at rest.
pub(crate) type Shake = Option<(f32, Instant)>;

/// What each motor does, in [`Motor::ALL`]'s order.
pub(crate) type Mix = [Shake; 2];

/// The rumbles the run's player feels, and whether any may start.
#[derive(Debug, Default)]
pub(crate) struct Rumbles {
    /// Each one's strengths, low then high, and its end. At most [`MOST`], so it allocates once.
    playing: Vec<([f32; 2], Instant)>,
    /// When the menus' own ends. It's at full strength, and no hold of the world ends it.
    sample: Option<Instant>,
    /// Whether the world holds ([`Context::hold_world`]).
    held: bool,
    /// Whether the run is paused or stopped.
    paused: bool,
}

impl Rumbles {
    fn start(&mut self, rumble: Rumble, now: Instant) {
        let strengths = [rumble.low, rumble.high].map(|strength| strength.clamp(0.0, 1.0));
        let ends = now + rumble.duration.min(LONGEST);
        if self.held || self.paused || strengths == [0.0; 2] || ends == now {
            return;
        }
        if self.playing.capacity() < MOST {
            self.playing.reserve_exact(MOST);
        }
        if self.playing.len() == MOST {
            let first = (0..MOST).min_by_key(|&at| self.playing[at].1);
            let first = first.expect("it's full");
            if self.playing[first].1 >= ends {
                return;
            }
            self.playing.swap_remove(first);
        }
        self.playing.push((strengths, ends));
    }

    fn sample(&mut self, now: Instant) {
        if !self.paused {
            self.sample = Some(now + SAMPLE);
        }
    }

    /// Ends every rumble.
    pub(crate) fn stop(&mut self) {
        self.playing.clear();
        self.sample = None;
    }

    /// Holds while the world holds. What was felt ends, and none starts meanwhile.
    pub(crate) fn hold(&mut self, held: bool) {
        self.held = held;
        if held {
            self.playing.clear();
        }
    }

    /// Like [`hold`](Self::hold), while the run is paused or stopped.
    #[cfg(any(test, feature = "dev"))]
    pub(crate) fn pause(&mut self, paused: bool) {
        self.paused = paused;
        if paused {
            self.stop();
        }
    }

    /// Whether none is felt, so there's nothing to mix.
    pub(crate) fn is_idle(&self) -> bool {
        self.playing.is_empty() && self.sample.is_none()
    }

    #[cfg(test)]
    pub(crate) fn count(&self) -> usize {
        self.playing.len()
    }

    /// Each motor at `now`: the strongest rumble's strength times `vibration`, until the last
    /// rumble of that strength ends. Forgets the rumbles that ended.
    fn mix(&mut self, vibration: f32, now: Instant) -> Mix {
        self.playing.retain(|&(_, ends)| ends > now);
        self.sample = self.sample.filter(|&ends| ends > now);
        let mut mix = [None; 2];
        for (motor, shake) in mix.iter_mut().enumerate() {
            let each = (self.playing.iter()).map(|&(strengths, ends)| (strengths[motor], ends));
            let each = each.chain(self.sample.map(|ends| (1.0, ends)));
            *shake = each
                .max_by(|(a, a_ends), (b, b_ends)| a.total_cmp(b).then(a_ends.cmp(b_ends)))
                .map(|(strength, ends)| (strength * vibration, ends))
                .filter(|&(strength, _)| strength > 0.0);
        }
        mix
    }
}

/// What the pads' motors were last told, so each is told only of a change.
///
/// Each is told a strength and how long to run at it, at most [`LEASE`]. It stops by itself then,
/// so a stalled or hung frame leaves none running. One that shakes on is told again before.
#[derive(Debug, Default)]
pub(crate) struct Told {
    /// The pad that shakes, or last did.
    pad: Option<Pad>,
    /// Each motor's strength, and when it stops by itself.
    motors: Mix,
}

impl Told {
    /// Whether a motor runs, as far as it was told.
    pub(crate) fn any(&self) -> bool {
        self.motors != [None; 2]
    }

    /// Has `pad`'s motors do as `mix` says at `now`, and stops any other pad's.
    ///
    /// `tell` gets a pad's motor, its strength and how long it runs at most. A strength of 0 stops
    /// it.
    pub(crate) fn follow(
        &mut self,
        pad: Option<Pad>,
        mix: Mix,
        now: Instant,
        mut tell: impl FnMut(Pad, Motor, f32, Duration),
    ) {
        if self.pad != pad {
            self.still(&mut tell);
            self.pad = pad;
        }
        let Some(pad) = pad else { return };
        for ((motor, told), shake) in Motor::ALL.into_iter().zip(&mut self.motors).zip(mix) {
            let Some((strength, ends)) = shake else {
                if told.take().is_some() {
                    tell(pad, motor, 0.0, Duration::ZERO);
                }
                continue;
            };
            let runs = told.is_some_and(|(was, until)| {
                was == strength && (until >= ends || until > now + RENEW)
            });
            if !runs {
                let until = ends.min(now + LEASE);
                tell(pad, motor, strength, until - now);
                *told = Some((strength, until));
            }
        }
    }

    /// Stops the motors that run.
    pub(crate) fn still(&mut self, mut tell: impl FnMut(Pad, Motor, f32, Duration)) {
        let Some(pad) = self.pad else { return };
        for (motor, told) in Motor::ALL.into_iter().zip(&mut self.motors) {
            if told.take().is_some() {
                tell(pad, motor, 0.0, Duration::ZERO);
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{Event, Key, PadButton};

    const MS: Duration = Duration::from_millis(1);

    fn rumble(low: f32, high: f32, ms: u32) -> Rumble {
        Rumble {
            low,
            high,
            duration: MS * ms,
        }
    }

    /// A context whose player last pressed pad `pad`'s button.
    fn on_pad(pad: usize) -> Context {
        let mut cx = Context::seeded(1);
        use_pad(&mut cx, pad);
        cx
    }

    /// Has `cx`'s player last press pad `pad`'s button.
    pub(crate) fn use_pad(cx: &mut Context, pad: usize) {
        let pressed = Event::PadButton {
            pad: Pad(pad),
            button: PadButton::South,
            pressed: true,
        };
        cx.player.devices.record(&pressed, 1.0);
    }

    /// Each motor runs at the strongest rumble, until the next takes over as that one ends.
    #[test]
    fn overlapping_rumbles_run_each_motor_at_the_strongest() {
        let t = Instant::now();
        let mut rumbles = Rumbles::default();
        assert!(rumbles.is_idle());
        rumbles.start(rumble(0.5, 0.0, 100), t);
        rumbles.start(rumble(0.25, 1.0, 200), t);
        rumbles.start(rumble(0.5, 0.25, 50), t);
        let at = |ms: u32| t + MS * ms;
        let first = [Some((0.5, at(100))), Some((1.0, at(200)))];
        assert_eq!(rumbles.mix(1.0, t), first, "of two alike, the later end");
        assert_eq!(rumbles.mix(1.0, at(99)), first);
        let second = [Some((0.25, at(200))), Some((1.0, at(200)))];
        assert_eq!(rumbles.mix(1.0, at(100)), second);
        assert!(!rumbles.is_idle());
        assert_eq!(rumbles.mix(1.0, at(200)), [None; 2]);
        assert!(rumbles.is_idle(), "nothing's left to mix");
    }

    /// Strengths are kept within 0 and 1, and the player's setting scales them, as it changes.
    #[test]
    fn the_player_s_setting_scales_every_rumble() {
        let t = Instant::now();
        let mut rumbles = Rumbles::default();
        rumbles.start(rumble(7.0, -1.0, 100), t);
        let ends = t + MS * 100;
        assert_eq!(rumbles.mix(0.5, t), [Some((0.5, ends)), None]);
        assert_eq!(rumbles.mix(0.0, t), [None; 2], "off");
        assert_eq!(rumbles.mix(1.0, t), [Some((1.0, ends)), None], "on again");

        let mut cx = on_pad(0);
        let mut settings = cx.player_settings().clone();
        assert_eq!(settings.vibration, 1.0, "full by default");
        settings.vibration = 0.25;
        cx.set_player_settings(settings);
        cx.rumble(rumble(1.0, 0.5, 60_000));
        let mix = cx.mix_rumbles(true, Instant::now());
        assert_eq!(
            mix.map(|shake| shake.map(|(strength, _)| strength)),
            [Some(0.25), Some(0.125)]
        );
    }

    /// The menus' own rumble shows the player's setting though the world holds, and ends with the
    /// rest as the run pauses.
    #[test]
    fn a_sample_is_felt_while_the_world_holds() {
        let t = Instant::now();
        let mut rumbles = Rumbles::default();
        rumbles.hold(true);
        rumbles.sample(t);
        rumbles.hold(true);
        assert!(!rumbles.is_idle());
        assert_eq!(rumbles.mix(0.5, t), [Some((0.5, t + SAMPLE)); 2]);
        assert_eq!(rumbles.mix(1.0, t + SAMPLE), [None; 2]);
        rumbles.sample(t);
        rumbles.pause(true);
        assert!(rumbles.is_idle());
    }

    /// Nothing shakes for no time, for no strength, or past the most at once.
    #[test]
    fn rumbles_past_the_most_give_way_by_their_ends_and_allocate_nothing() {
        let t = Instant::now();
        let mut rumbles = Rumbles::default();
        rumbles.start(rumble(1.0, 1.0, 0), t);
        rumbles.start(rumble(0.0, 0.0, 10), t);
        assert!(rumbles.is_idle());
        for ms in 1..=MOST as u32 {
            rumbles.start(rumble(0.5, 0.5, ms * 10), t);
        }
        let room = rumbles.playing.capacity();
        rumbles.start(rumble(1.0, 0.0, 5), t);
        assert_eq!(
            rumbles.mix(1.0, t)[0].map(|(at, _)| at),
            Some(0.5),
            "left out"
        );
        rumbles.start(rumble(1.0, 0.0, 15), t);
        assert_eq!(rumbles.mix(1.0, t)[0], Some((1.0, t + MS * 15)));
        assert_eq!((rumbles.count(), rumbles.playing.capacity()), (MOST, room));
        let long = Rumble {
            duration: Duration::MAX,
            ..rumble(1.0, 1.0, 0)
        };
        rumbles.start(long, t);
        assert!(rumbles.mix(1.0, t)[0].is_some_and(|(_, ends)| ends > t));
    }

    /// The world's hold, the run's pause and a pad that can't be felt each end every rumble, and
    /// none starts meanwhile.
    #[test]
    fn a_hold_a_pause_and_a_pad_not_felt_end_rumbles_for_good() {
        let felt = rumble(1.0, 1.0, 60_000);
        let mut cx = on_pad(0);
        cx.rumble(felt);
        assert_eq!(cx.player.rumbles.count(), 1);
        cx.hold_world(true);
        cx.hold_sounds();
        assert!(cx.player.rumbles.is_idle());
        cx.rumble(felt);
        assert!(cx.player.rumbles.is_idle(), "none starts while held");
        cx.hold_world(false);
        cx.hold_sounds();
        assert!(cx.player.rumbles.is_idle(), "it doesn't go on");
        cx.rumble(felt);

        cx.player.rumbles.pause(true);
        cx.rumble(felt);
        assert!(cx.player.rumbles.is_idle());
        cx.player.rumbles.pause(false);
        cx.rumble(felt);
        assert_eq!(cx.player.rumbles.count(), 1);

        // Out of focus, or with its pad gone.
        assert_eq!(cx.mix_rumbles(false, Instant::now()), [None; 2]);
        assert!(cx.player.rumbles.is_idle());
    }

    /// The tool API's pause and stop reach rumbles through the main loop's frame, as sounds.
    #[cfg(feature = "dev")]
    #[test]
    fn a_paused_or_stopped_run_shakes_nothing() {
        let mut cx = on_pad(0);
        for (stopped, paused) in [(false, true), (true, false)] {
            cx.follow_playback(false, false);
            cx.rumble(rumble(1.0, 1.0, 60_000));
            assert_eq!(cx.player.rumbles.count(), 1);
            cx.follow_playback(stopped, paused);
            assert!(
                cx.player.rumbles.is_idle(),
                "stopped {stopped}, paused {paused}"
            );
        }
    }

    /// A player on the keyboard and mouse feels nothing.
    #[test]
    fn a_player_on_keys_feels_nothing() {
        let mut cx = Context::seeded(1);
        cx.rumble(rumble(1.0, 1.0, 60_000));
        cx.world_mut().rumble(0, rumble(1.0, 1.0, 60_000));
        cx.rumble_queued();
        assert!(cx.player.rumbles.is_idle(), "on keys at first");
        use_pad(&mut cx, 3);
        assert_eq!(cx.player.devices.pad(), Some(Pad(3)));
        (cx.player.devices).record(&Event::key(Key::KeyW, true, false), 1.0);
        assert_eq!(
            cx.player.devices.pad(),
            None,
            "so the window's loop stops it"
        );
    }

    /// A tick's rumbles start once, for this run's player alone, and the queue keeps its memory.
    #[test]
    fn a_tick_s_rumbles_start_for_their_player() {
        let mut cx = on_pad(0);
        for player in [0, 1, 0] {
            cx.world_mut().rumble(player, rumble(0.5, 0.5, 60_000));
        }
        cx.rumble_queued();
        assert_eq!(
            cx.player.rumbles.count(),
            2,
            "player 0's, outside a session"
        );
        let queue = cx.world_mut().resource::<Queue>().expect("a queue");
        assert!(queue.0.is_empty() && queue.0.capacity() >= 3);
        cx.rumble_queued();
        assert_eq!(cx.player.rumbles.count(), 2, "once");
        for _ in 0..MOST_QUEUED + 9 {
            cx.world_mut().rumble(1, rumble(0.5, 0.5, 1));
        }
        let queue = cx.world_mut().resource::<Queue>().expect("a queue");
        assert_eq!(queue.0.len(), MOST_QUEUED);
    }

    /// A tick run again starts only what its earlier runs didn't: as many of each as it queues.
    #[test]
    fn a_tick_run_again_starts_each_rumble_once() {
        let mut cx = on_pad(0);
        let (hit, shot) = (rumble(1.0, 0.0, 60_000), rumble(0.0, 1.0, 60_000));
        let mut felt = Vec::new();
        let mut run = |cx: &mut Context, queued: &[Rumble]| {
            for &rumble in queued {
                cx.world_mut().rumble(0, rumble);
            }
            cx.rumble_queued_again(&mut felt);
            cx.player.rumbles.count()
        };
        assert_eq!(run(&mut cx, &[hit, shot]), 2);
        assert_eq!(run(&mut cx, &[shot, hit]), 2, "the same again");
        assert_eq!(run(&mut cx, &[hit, hit, shot]), 3, "one more hit");
        assert_eq!(run(&mut cx, &[]), 3, "what was felt was felt");
        assert_eq!(run(&mut cx, &[hit, hit, shot, shot]), 4);
    }

    #[test]
    #[should_panic(expected = "a rumble's high strength is NaN, not a finite number")]
    fn a_strength_that_isn_t_a_number_panics() {
        World::default().rumble(0, rumble(0.0, f32::NAN, 1));
    }

    /// A motor hears of its start, its changes and its end. One that shakes on is told again before
    /// its lease ends, and one whose rumble is refreshed at the same strength only now and then.
    #[test]
    fn a_motor_is_told_only_of_changes_and_never_to_run_past_its_lease() {
        let t = Instant::now();
        let mut told = Told::default();
        let mut follow = |pad: Option<usize>, mix: Mix, at: Instant| {
            let mut heard = Vec::new();
            told.follow(pad.map(Pad), mix, at, |pad, motor, strength, lasts| {
                heard.push((pad.0, motor, strength, lasts));
            });
            (heard, told.any())
        };
        let at = |ms: u32| t + MS * ms;
        let hit = [Some((0.5, at(200))), None];
        let started = vec![(0, Motor::Low, 0.5, MS * 200)];
        assert_eq!(follow(Some(0), hit, t), (started, true));
        assert_eq!(follow(Some(0), hit, at(199)), (Vec::new(), true));
        let ended = vec![(0, Motor::Low, 0.0, Duration::ZERO)];
        assert_eq!(follow(Some(0), [None; 2], at(200)), (ended, false));
        assert_eq!(follow(Some(0), [None; 2], at(201)), (Vec::new(), false));

        // Longer than a lease: told again just before it ends.
        let long = [None, Some((1.0, at(5_000)))];
        let lease = vec![(0, Motor::High, 1.0, LEASE)];
        assert_eq!(follow(Some(0), long, at(1_000)).0, lease);
        assert_eq!(follow(Some(0), long, at(1_900)).0, []);
        assert_eq!(follow(Some(0), long, at(1_960)).0, lease);

        // Refreshed each frame at the same strength.
        let mut tells = 0;
        for ms in 0..60 {
            let now = at(10_000 + ms * 16);
            let mix = [None, Some((0.75, now + MS * 100))];
            tells += follow(Some(0), mix, now).0.len();
        }
        assert!((2..=20).contains(&tells), "{tells} of 60 frames");

        // Another pad takes over, and then the keyboard.
        let now = at(20_000);
        let mix = [Some((0.5, now + MS * 100)), None];
        follow(Some(0), [None; 2], now);
        follow(Some(0), mix, now);
        let moved = vec![
            (0, Motor::Low, 0.0, Duration::ZERO),
            (1, Motor::Low, 0.5, MS * 100),
        ];
        assert_eq!(follow(Some(1), mix, now), (moved, true));
        let stopped = vec![(1, Motor::Low, 0.0, Duration::ZERO)];
        assert_eq!(follow(None, [None; 2], now), (stopped, false));
    }
}
