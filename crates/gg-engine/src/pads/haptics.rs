//! Rumble on GameController's pads, through Core Haptics.
//!
//! A thread of its own, `gg-rumble`, plays it, because opening a pad's haptics blocks until the
//! system answers. It starts at the run's first rumble. The main thread leaves what each motor is
//! to do in [`Wanted`], where the latest wins. So telling it allocates nothing, and never waits for
//! the system.
//!
//! Each play has its own end, so a motor stops even if nothing more is said.

use std::mem;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2::{AnyThread, msg_send};
use objc2_core_haptics::{
    CHHapticDynamicParameter, CHHapticEngine, CHHapticEvent, CHHapticEventParameter,
    CHHapticEventParameterIDHapticIntensity, CHHapticEventTypeHapticContinuous, CHHapticPattern,
    CHHapticPatternPlayer,
};
use objc2_foundation::{NSArray, NSError};
use objc2_game_controller::{
    GCDeviceHaptics, GCHapticsLocality, GCHapticsLocalityDefault, GCHapticsLocalityLeftHandle,
    GCHapticsLocalityRightHandle,
};
use tracing::{debug, warn};

use crate::codes;
use crate::rumble::Motor;

/// How long a pad's haptics stay open after its last rumble, which drains its battery. Opening them
/// again delays the next rumble, so they don't close between two hits of a fight.
const IDLE: Duration = Duration::from_secs(120);

/// The longest the run's end waits for the motors to have stopped. The system stops them anyway as
/// the process ends.
const END: Duration = Duration::from_secs(1);

/// What a pad shakes with: Core Haptics' actuators ([`Actuators`]), or a test's.
pub(super) trait Haptics: Send + Sync {
    /// Opens them, which may block. Fails with why it can't.
    fn open(&self) -> Result<Engines, String>;
}

/// A pad's haptics, opened. They stop and close as they drop.
pub(super) enum Engines {
    /// One for each motor, in [`Motor::ALL`]'s order.
    Each([Box<dyn Engine>; 2]),
    /// One for the whole pad. It runs at the stronger motor's strength.
    One(Box<dyn Engine>),
}

/// What shakes a pad, or a part of it.
pub(super) trait Engine {
    /// Shakes at `strength` for `lasts`, in place of what it plays. Fails with why it can't.
    fn play(&mut self, strength: f32, lasts: Duration) -> Result<(), String>;

    fn stop(&mut self);
}

/// What a motor was last told to do.
#[derive(Clone, Copy, Debug, Default)]
struct Told {
    /// Its strength, how long it's to run, and until when. `None` at rest.
    runs: Option<(f32, Duration, Instant)>,
    /// Whether it was stopped before its play's end. A play that ends needs no stop.
    cut: bool,
    /// Whether it was told since the thread last looked.
    new: bool,
}

impl Engines {
    /// Has the motors newly told do as they were. If the haptics were just `opened`, each play runs
    /// its full length, late, rather than only what's left of it.
    fn follow(&mut self, motors: [Told; 2], opened: bool) -> Result<(), String> {
        let now = Instant::now();
        let left = |told: Told| {
            let (strength, lasts, until) = told.runs?;
            let left = if opened {
                lasts
            } else {
                until.saturating_duration_since(now)
            };
            (!left.is_zero()).then_some((strength, left))
        };
        match self {
            Self::Each(engines) => {
                for (engine, told) in engines.iter_mut().zip(motors) {
                    match left(told) {
                        Some((strength, lasts)) if told.new => engine.play(strength, lasts)?,
                        None if told.new && told.cut => engine.stop(),
                        _ => {}
                    }
                }
            }
            Self::One(engine) => {
                let runs = motors.into_iter().filter_map(left);
                match runs.max_by(|(a, _), (b, _)| a.total_cmp(b)) {
                    Some((strength, lasts)) => engine.play(strength, lasts)?,
                    None if motors.iter().any(|told| told.cut) => engine.stop(),
                    None => {}
                }
            }
        }
        Ok(())
    }
}

/// What the thread is to do. The main thread writes it, and the thread takes it.
#[derive(Default)]
struct Wanted {
    /// The pad that shakes, or last did. `None` once it's gone.
    pad: Option<(u64, Arc<dyn Haptics>)>,
    /// Whether the pad changed since the thread last looked.
    swapped: bool,
    /// In [`Motor::ALL`]'s order.
    motors: [Told; 2],
    /// The run is over.
    ends: bool,
    /// The thread is over, and the motors are still.
    ended: bool,
}

impl Wanted {
    fn is_new(&self) -> bool {
        self.swapped || self.ends || self.motors.iter().any(|told| told.new)
    }
}

/// [`Wanted`], and what wakes whoever waits for it to change.
#[derive(Default)]
struct Shared {
    wanted: Mutex<Wanted>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Wanted> {
        self.wanted.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The thread that shakes pads. As this drops, the motors stop and the thread ends.
pub(super) struct Shaker {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Shaker {
    /// Starts the thread. `None`, warning `engine.rumble`, if the system gives none.
    pub(super) fn start() -> Option<Self> {
        let shared = Arc::new(Shared::default());
        let theirs = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("gg-rumble".to_owned())
            .spawn(move || follow(&theirs));
        match thread {
            Ok(thread) => Some(Self {
                shared,
                thread: Some(thread),
            }),
            Err(error) => {
                warn!(
                    code = codes::ENGINE_RUMBLE.as_str(),
                    "Gamepads don't shake, because no thread could start to shake them: {error}"
                );
                None
            }
        }
    }

    /// Runs `motor` of pad `key` at `strength` for `lasts`, or stops it at 0. Another pad that
    /// shook stops.
    pub(super) fn run(
        &self,
        key: u64,
        haptics: &Arc<dyn Haptics>,
        motor: Motor,
        strength: f32,
        lasts: Duration,
    ) {
        let now = Instant::now();
        let mut wanted = self.shared.lock();
        if wanted.pad.as_ref().is_none_or(|(pad, _)| *pad != key) {
            if strength == 0.0 {
                return;
            }
            wanted.pad = Some((key, Arc::clone(haptics)));
            wanted.motors = Default::default();
            wanted.swapped = true;
        }
        let told = &mut wanted.motors[motor as usize];
        let running = told.runs.is_some_and(|(.., until)| until > now);
        *told = Told {
            runs: (strength > 0.0).then(|| (strength, lasts, now + lasts)),
            // Stopped before the thread took it up, it was cut too.
            cut: strength == 0.0 && (running || told.cut),
            new: true,
        };
        self.shared.changed.notify_one();
    }

    /// Lets go of pad `key`, which disconnected.
    pub(super) fn forget(&self, key: u64) {
        let mut wanted = self.shared.lock();
        if wanted.pad.as_ref().is_some_and(|(pad, _)| *pad == key) {
            wanted.pad = None;
            wanted.motors = Default::default();
            wanted.swapped = true;
            self.shared.changed.notify_one();
        }
    }
}

impl Drop for Shaker {
    fn drop(&mut self) {
        self.shared.lock().ends = true;
        self.shared.changed.notify_one();
        let wait = |wanted: &mut Wanted| !wanted.ended;
        let waited = (self.shared.changed).wait_timeout_while(self.shared.lock(), END, wait);
        let ended = waited.is_ok_and(|(wanted, _)| wanted.ended);
        if ended && let Some(thread) = self.thread.take() {
            // It's over, so this doesn't wait. If it panicked, that logged.
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a panic of the thread was logged"
            )]
            let _ = thread.join();
        }
    }
}

/// Says the thread is over as it drops, after the haptics closed, and by a panic too.
struct Ends<'a>(&'a Shared);

impl Drop for Ends<'_> {
    fn drop(&mut self) {
        self.0.lock().ended = true;
        self.0.changed.notify_one();
    }
}

/// The thread: follows what's wanted until the run ends.
fn follow(shared: &Shared) {
    let _ends = Ends(shared);
    let mut open: Option<Engines> = None;
    let mut warned = false;
    while let Some((pad, swapped, motors)) = next(shared, &mut open) {
        if swapped {
            open = None;
        }
        let Some((pad, haptics)) = pad else { continue };
        if let Err(problem) = shake(&*haptics, &mut open, motors) {
            if !mem::replace(&mut warned, true) {
                warn!(
                    code = codes::ENGINE_RUMBLE.as_str(),
                    pad, "A gamepad doesn't shake: {problem}"
                );
            } else {
                debug!(pad, "A gamepad doesn't shake: {problem}");
            }
        }
    }
}

/// Has `open`, or `haptics` opened, do as `motors` says.
///
/// Open haptics stop by themselves at times, as when the system's service restarts. So where they
/// refuse a play, they're opened again, once.
fn shake(
    haptics: &dyn Haptics,
    open: &mut Option<Engines>,
    mut motors: [Told; 2],
) -> Result<(), String> {
    if let Some(engines) = open {
        match engines.follow(motors, false) {
            Ok(()) => return Ok(()),
            Err(problem) => debug!("A gamepad's haptics open again, as they failed: {problem}"),
        }
        *open = None;
    }
    if motors.iter().all(|told| told.runs.is_none()) {
        return Ok(());
    }
    for told in &mut motors {
        told.new = true;
    }
    let followed = open.insert(haptics.open()?).follow(motors, true);
    if followed.is_err() {
        *open = None;
    }
    followed
}

/// What the thread is to do next: the pad's ID and haptics, whether the pad changed, and its
/// motors.
type Next = (Option<(u64, Arc<dyn Haptics>)>, bool, [Told; 2]);

/// Waits for something to do, closing `open` once it's [`IDLE`]. `None` as the run ends.
fn next(shared: &Shared, open: &mut Option<Engines>) -> Option<Next> {
    let mut wanted = shared.lock();
    while !wanted.is_new() {
        if open.is_none() {
            let woke = shared.changed.wait(wanted);
            wanted = woke.unwrap_or_else(PoisonError::into_inner);
            continue;
        }
        let woke = shared.changed.wait_timeout(wanted, IDLE);
        let (kept, waited) = woke.unwrap_or_else(PoisonError::into_inner);
        wanted = kept;
        if waited.timed_out() && !wanted.is_new() {
            // Closing may block, so not under the lock the main thread takes.
            drop(wanted);
            *open = None;
            wanted = shared.lock();
        }
    }
    if wanted.ends {
        return None;
    }
    let pad = wanted
        .pad
        .as_ref()
        .map(|(pad, haptics)| (*pad, Arc::clone(haptics)));
    let motors = wanted.motors;
    for told in &mut wanted.motors {
        (told.new, told.cut) = (false, false);
    }
    Some((pad, mem::take(&mut wanted.swapped), motors))
}

/// A pad's actuators, as GameController gives them.
pub(super) struct Actuators(pub(super) Retained<GCDeviceHaptics>);

// SAFETY: GameController's objects belong to no thread: it calls an app back on any queue the app
// names. This one is only asked for its localities and to make engines, which changes nothing the
// app sees of it.
unsafe impl Send for Actuators {}
// SAFETY: as for `Send`.
unsafe impl Sync for Actuators {}

impl Haptics for Actuators {
    /// The left handle's actuator is the low motor and the right one's the high, as pads have them
    /// and SDL takes them. A pad without both shakes whole.
    fn open(&self) -> Result<Engines, String> {
        autoreleasepool(|_| {
            // SAFETY: the statics are GameController's constants, set as it loads. The set's
            // strings are asked for equality alone.
            let (handles, whole, supported) = unsafe {
                (
                    [GCHapticsLocalityLeftHandle, GCHapticsLocalityRightHandle],
                    GCHapticsLocalityDefault,
                    self.0.supportedLocalities(),
                )
            };
            if handles
                .iter()
                .all(|handle| supported.containsObject(handle))
            {
                let [low, high] = handles.map(|handle| Core::open(&self.0, handle));
                Ok(Engines::Each([Box::new(low?), Box::new(high?)]))
            } else {
                Ok(Engines::One(Box::new(Core::open(&self.0, whole)?)))
            }
        })
    }
}

/// Core Haptics' engine for one of a pad's actuators, started.
struct Core {
    engine: Retained<CHHapticEngine>,
    /// What plays, or last did.
    player: Option<Retained<ProtocolObject<dyn CHHapticPatternPlayer>>>,
}

impl Core {
    fn open(haptics: &GCDeviceHaptics, locality: &GCHapticsLocality) -> Result<Self, String> {
        // SAFETY: `createEngineWithLocality:` takes a locality's string and returns an engine or
        // nil. The binding leaves the method out on macOS, which has it since 11.0.
        let engine: Option<Retained<CHHapticEngine>> =
            unsafe { msg_send![haptics, createEngineWithLocality: locality] };
        let engine = engine.ok_or_else(|| format!("it has no haptics at {locality}"))?;
        // SAFETY: it starts the engine, blocking until it has. Nothing else uses it yet.
        unsafe { engine.startAndReturnError() }
            .map_err(|error| said("its haptics didn't start", &error))?;
        Ok(Self {
            engine,
            player: None,
        })
    }
}

impl Engine for Core {
    fn play(&mut self, strength: f32, lasts: Duration) -> Result<(), String> {
        autoreleasepool(|_| {
            let pattern = pattern(strength, lasts)?;
            let failed = |error: Retained<NSError>| said("its haptics refused a rumble", &error);
            // SAFETY: the engine makes a player of a whole pattern, and the player starts at once
            // (time 0). Both fail with an error if the engine stopped.
            let player = unsafe {
                let player = self.engine.createPlayerWithPattern_error(&pattern);
                let player = player.map_err(failed)?;
                player.startAtTime_error(0.0).map_err(failed)?;
                player
            };
            // After the new one starts, so the motor doesn't rest between.
            if let Some(before) = self.player.replace(player) {
                halt(&before);
            }
            Ok(())
        })
    }

    fn stop(&mut self) {
        if let Some(player) = self.player.take() {
            autoreleasepool(|_| halt(&player));
        }
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        self.stop();
        // SAFETY: a null handler is none. The engine stops what it plays, and may already have
        // stopped.
        unsafe { self.engine.stopWithCompletionHandler(std::ptr::null_mut()) };
    }
}

/// Stops `player` now. One that has played to its end, or whose engine stopped, refuses, and is
/// still all the same.
fn halt(player: &ProtocolObject<dyn CHHapticPatternPlayer>) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a player that has stopped refuses, and is stopped all the same"
    )]
    // SAFETY: time 0 is now. The player may have stopped already.
    let _ = unsafe { player.stopAtTime_error(0.0) };
}

/// A pattern of one steady shake at `strength` for `lasts`.
fn pattern(strength: f32, lasts: Duration) -> Result<Retained<CHHapticPattern>, String> {
    // SAFETY: the statics are Core Haptics' constants, set as it loads. A continuous event takes an
    // intensity from 0 to 1 and a length in seconds, and a pattern takes events and no parameters.
    let pattern = unsafe {
        let intensity = CHHapticEventParameter::initWithParameterID_value(
            CHHapticEventParameter::alloc(),
            CHHapticEventParameterIDHapticIntensity,
            strength,
        );
        let event = CHHapticEvent::initWithEventType_parameters_relativeTime_duration(
            CHHapticEvent::alloc(),
            CHHapticEventTypeHapticContinuous,
            &NSArray::from_retained_slice(&[intensity]),
            0.0,
            lasts.as_secs_f64(),
        );
        CHHapticPattern::initWithEvents_parameters_error(
            CHHapticPattern::alloc(),
            &NSArray::from_retained_slice(&[event]),
            &NSArray::<CHHapticDynamicParameter>::new(),
        )
    };
    pattern.map_err(|error| said("no haptic pattern could be made", &error))
}

fn said(what: &str, error: &NSError) -> String {
    format!("{what}: {}", error.localizedDescription())
}

#[cfg(test)]
pub(super) mod tests {
    use std::sync::mpsc::{Receiver, Sender, channel};

    use super::*;

    /// What a [`Fake`]'s engines did. An engine is named by the motor it's for, or is the whole
    /// pad's.
    #[derive(Debug, PartialEq)]
    pub(in crate::pads) enum Did {
        Opened,
        Played(Option<Motor>, f32, Duration),
        Stopped(Option<Motor>),
        Closed(Option<Motor>),
    }

    /// Haptics without a pad, which tell what they're told.
    pub(in crate::pads) struct Fake {
        /// Whether it has an engine for each motor.
        pub(in crate::pads) each: bool,
        told: Mutex<Sender<Did>>,
        /// How many plays to refuse from now on.
        refuses: Arc<Mutex<u32>>,
    }

    struct FakeEngine {
        motor: Option<Motor>,
        told: Sender<Did>,
        refuses: Arc<Mutex<u32>>,
    }

    impl Fake {
        pub(in crate::pads) fn new(each: bool) -> (Arc<Self>, Receiver<Did>) {
            let (told, did) = channel();
            let fake = Self {
                each,
                told: Mutex::new(told),
                refuses: Arc::default(),
            };
            (Arc::new(fake), did)
        }
    }

    impl Haptics for Fake {
        fn open(&self) -> Result<Engines, String> {
            let told = self.told.lock().expect("no test panicked").clone();
            told.send(Did::Opened).expect("the test listens");
            let engine = |motor| -> Box<dyn Engine> {
                Box::new(FakeEngine {
                    motor,
                    told: told.clone(),
                    refuses: Arc::clone(&self.refuses),
                })
            };
            Ok(if self.each {
                Engines::Each(Motor::ALL.map(|motor| engine(Some(motor))))
            } else {
                Engines::One(engine(None))
            })
        }
    }

    impl Engine for FakeEngine {
        fn play(&mut self, strength: f32, lasts: Duration) -> Result<(), String> {
            let mut refuses = self.refuses.lock().expect("no test panicked");
            if *refuses > 0 {
                *refuses -= 1;
                return Err("refused".to_owned());
            }
            let _ = self.told.send(Did::Played(self.motor, strength, lasts));
            Ok(())
        }

        fn stop(&mut self) {
            let _ = self.told.send(Did::Stopped(self.motor));
        }
    }

    impl Drop for FakeEngine {
        fn drop(&mut self) {
            let _ = self.told.send(Did::Closed(self.motor));
        }
    }

    /// The next thing done, which must come.
    pub(in crate::pads) fn next_did(did: &Receiver<Did>) -> Did {
        did.recv_timeout(Duration::from_secs(20))
            .expect("it's told")
    }

    const LONG: Duration = Duration::from_secs(60);

    fn start(fake: Arc<Fake>, did: &Receiver<Did>) -> (Shaker, Arc<dyn Haptics>) {
        let motor = fake.each.then_some(Motor::Low);
        let haptics: Arc<dyn Haptics> = fake;
        let shaker = Shaker::start().expect("a thread");
        shaker.run(1, &haptics, Motor::Low, 0.5, LONG);
        assert_eq!(next_did(did), Did::Opened);
        assert_eq!(next_did(did), Did::Played(motor, 0.5, LONG));
        (shaker, haptics)
    }

    /// An open pad plays only the time left on the winning motor's command.
    fn playing(
        did: &Receiver<Did>,
        motor: Option<Motor>,
        strength: f32,
        since: Instant,
        lasts: Duration,
    ) {
        let event = next_did(did);
        let Did::Played(on, at, left) = event else {
            panic!("{event:?}")
        };
        assert_eq!((on, at), (motor, strength));
        let range = lasts.saturating_sub(since.elapsed())..=lasts;
        assert!(range.contains(&left), "{left:?} outside {range:?}");
    }

    /// Each motor has its own engine, opened once. A stop before its end stops it, and the run's
    /// end closes both.
    #[test]
    fn each_motor_plays_on_its_engine_until_it_s_stopped_or_the_run_ends() {
        let (fake, did) = Fake::new(true);
        let (shaker, haptics) = start(fake, &did);
        let since = Instant::now();
        shaker.run(1, &haptics, Motor::High, 1.0, LONG);
        playing(&did, Some(Motor::High), 1.0, since, LONG);
        shaker.run(1, &haptics, Motor::Low, 0.0, Duration::ZERO);
        assert_eq!(next_did(&did), Did::Stopped(Some(Motor::Low)));
        drop(shaker);
        assert_eq!(next_did(&did), Did::Closed(Some(Motor::Low)));
        assert_eq!(next_did(&did), Did::Closed(Some(Motor::High)));
        assert!(did.try_recv().is_err(), "nothing more");
    }

    /// A pad with one engine runs it at the stronger motor's strength, and goes on with the other
    /// as that one stops.
    #[test]
    fn a_pad_of_one_engine_runs_at_the_stronger_motor() {
        let (fake, did) = Fake::new(false);
        let (shaker, haptics) = start(fake, &did);
        let high = Instant::now();
        shaker.run(1, &haptics, Motor::High, 1.0, LONG / 2);
        playing(&did, None, 1.0, high, LONG / 2);
        // The newest command is weaker. The stronger motor keeps its own deadline.
        let low = Instant::now();
        shaker.run(1, &haptics, Motor::Low, 0.75, LONG);
        playing(&did, None, 1.0, high, LONG / 2);
        shaker.run(1, &haptics, Motor::High, 0.0, Duration::ZERO);
        playing(&did, None, 0.75, low, LONG);
        let high = Instant::now();
        shaker.run(1, &haptics, Motor::High, 0.25, LONG / 2);
        playing(&did, None, 0.75, low, LONG);
        shaker.run(1, &haptics, Motor::Low, 0.0, Duration::ZERO);
        playing(&did, None, 0.25, high, LONG / 2);
        shaker.run(1, &haptics, Motor::High, 0.0, Duration::ZERO);
        assert_eq!(next_did(&did), Did::Stopped(None));
    }

    /// Another pad's rumble, or the pad's disconnecting, closes its engines. Stopping a pad that
    /// doesn't shake opens nothing.
    #[test]
    fn a_pad_that_gives_way_or_goes_closes_its_haptics() {
        let (first, was) = Fake::new(true);
        let (shaker, first) = start(first, &was);
        let (second, is) = Fake::new(true);
        let second: Arc<dyn Haptics> = second;
        shaker.run(2, &second, Motor::High, 0.75, LONG);
        assert_eq!(next_did(&was), Did::Closed(Some(Motor::Low)));
        assert_eq!(next_did(&was), Did::Closed(Some(Motor::High)));
        assert_eq!(next_did(&is), Did::Opened);
        assert_eq!(next_did(&is), Did::Played(Some(Motor::High), 0.75, LONG));
        shaker.run(1, &first, Motor::Low, 0.0, Duration::ZERO);
        shaker.forget(1);
        let since = Instant::now();
        shaker.run(2, &second, Motor::High, 0.25, LONG);
        playing(&is, Some(Motor::High), 0.25, since, LONG);
        shaker.forget(2);
        assert_eq!(next_did(&is), Did::Closed(Some(Motor::Low)));
        assert_eq!(next_did(&is), Did::Closed(Some(Motor::High)));
        assert!(was.try_recv().is_err(), "it stayed closed");
    }

    /// Haptics that refuse a play are opened again for it, once.
    #[test]
    fn haptics_that_fail_open_again() {
        let (fake, did) = Fake::new(false);
        let refuses = Arc::clone(&fake.refuses);
        let (shaker, haptics) = start(fake, &did);
        *refuses.lock().expect("no test panicked") = 1;
        shaker.run(1, &haptics, Motor::Low, 1.0, LONG);
        assert_eq!(next_did(&did), Did::Closed(None));
        assert_eq!(next_did(&did), Did::Opened);
        assert_eq!(next_did(&did), Did::Played(None, 1.0, LONG));
    }

    /// Haptics that open late play a rumble's whole length, even once it was to have ended.
    #[test]
    fn a_rumble_that_waited_for_its_haptics_plays_in_full() {
        let (fake, did) = Fake::new(true);
        let runs = Some((0.5, Duration::from_millis(80), Instant::now()));
        let told = Told {
            runs,
            cut: false,
            new: true,
        };
        let mut engines = fake.open().expect("opened");
        assert_eq!(next_did(&did), Did::Opened);
        engines
            .follow([told, Told::default()], false)
            .expect("told");
        assert!(did.try_recv().is_err(), "open in time, it would be over");
        engines.follow([told, Told::default()], true).expect("told");
        let low = Some(Motor::Low);
        let played = Did::Played(low, 0.5, Duration::from_millis(80));
        assert_eq!(next_did(&did), played);
    }

    /// Core Haptics takes the pattern a rumble makes, as long as asked.
    #[test]
    fn core_haptics_takes_a_rumble_s_pattern() {
        let pattern = pattern(0.5, Duration::from_millis(250)).expect("a pattern");
        // SAFETY: it reads the pattern's length.
        let seconds = unsafe { pattern.duration() };
        assert!((seconds - 0.25).abs() < 1e-6, "{seconds}");
    }
}
