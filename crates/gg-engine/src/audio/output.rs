//! The way out for the run's sound: kira's mixer, played on the output device the player chose, else
//! on the system's default.
//!
//! It takes the place of kira's own cpal backend, which stays silent for good once the only device
//! goes, and panics if the next one doesn't open (kira's issue 169). A thread of its own opens the
//! device and watches it, so a frame never waits for one.
//!
//! - A device that goes, or stops asking for sound, is replaced at once, and [`RETRY`] after each
//!   try that fails. A chosen device that's gone is replaced by the default one, until a listing
//!   finds it back.
//! - While no device plays, the mix goes on unheard, at its pace. So sounds still end, music is
//!   where it would have been, and nothing played meanwhile bursts out as a device comes back.
//! - Before the first device opens the mix waits, so a sound played at once is heard from its
//!   start.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use kira::backend::cpal::cpal;
use kira::backend::{Backend, Renderer};
use tracing::{debug, info, warn};

use crate::codes;
use cpal::ErrorKind;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

/// How long after a try to open a device fails the next one is.
const RETRY: Duration = Duration::from_secs(2);

/// How long a device plays before it counts as working. One that fails sooner is tried again after
/// [`RETRY`], not at once, so a broken one isn't opened in a loop.
const STEADY: Duration = Duration::from_secs(1);

/// How long a device may ask for no sound before it counts as gone. Bluetooth takes a few seconds
/// to start.
const STALLED: Duration = Duration::from_secs(6);

/// How often the thread looks at a device that plays.
const WATCH: Duration = Duration::from_secs(1);

/// How often the thread mixes unheard.
const UNHEARD: Duration = Duration::from_millis(50);

/// The most the thread mixes unheard at once. Past it, as after the system slept, time is skipped.
const MOST_UNHEARD: Duration = Duration::from_millis(500);

/// The rate the mix starts at, until a device gives its own.
const FIRST_RATE: u32 = 48_000;

/// An output device the system has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Speaker {
    /// cpal's ID of it, which stays across runs
    /// ([`PlayerSettings::speakers`](crate::PlayerSettings::speakers)).
    pub(crate) id: String,
    pub(crate) name: String,
}

/// The output devices as last listed ([`DeviceOutput::list`]), and how many times they were.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Listed {
    pub(crate) devices: Vec<Speaker>,
    pub(crate) times: u64,
}

/// kira's backend on the output device of ID `speakers`, else on the system's default.
#[derive(Default)]
pub(crate) struct DeviceOutput {
    /// To its thread, once started.
    tell: Option<Sender<Told>>,
    /// The device to start on, until the thread takes it.
    speakers: Option<String>,
    listed: Arc<Mutex<Listed>>,
}

impl Backend for DeviceOutput {
    /// The ID of the device to play on. `None` for the system's default.
    type Settings = Option<String>;
    /// The thread couldn't start. A device that can't open is no error: it's tried again.
    type Error = std::io::Error;

    fn setup(speakers: Option<String>, _: usize) -> Result<(Self, u32), Self::Error> {
        let output = Self {
            tell: None,
            speakers,
            listed: Arc::default(),
        };
        Ok((output, FIRST_RATE))
    }

    fn start(&mut self, renderer: Renderer) -> Result<(), Self::Error> {
        let (tell, told) = mpsc::channel();
        let mut player = Player::new(System, renderer, tell.clone(), Instant::now());
        player.speakers = self.speakers.take();
        player.listed = Arc::clone(&self.listed);
        std::thread::Builder::new()
            .name("gg-sound-out".to_owned())
            .spawn(move || player.run(&told))?;
        self.tell = Some(tell);
        Ok(())
    }
}

impl DeviceOutput {
    /// Plays on the device of ID `speakers` from now on, or on the system's default.
    pub(crate) fn set_speakers(&self, speakers: Option<String>) {
        self.tell(Told::Speakers(speakers));
    }

    /// Has the thread list the output devices again, into [`listed`](Self::listed).
    pub(crate) fn list(&self) {
        self.tell(Told::List);
    }

    /// The output devices, as last listed.
    pub(crate) fn listed(&self) -> Arc<Mutex<Listed>> {
        Arc::clone(&self.listed)
    }

    fn tell(&self, told: Told) {
        if let Some(tell) = &self.tell {
            // Fails only once the thread has ended.
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the output's thread has ended, and nothing is left to tell"
            )]
            let _ = tell.send(told);
        }
    }
}

impl Drop for DeviceOutput {
    fn drop(&mut self) {
        self.tell(Told::End);
    }
}

/// What the output's thread is told.
enum Told {
    /// The device stream of this number gave an error, which ended it if `ends`.
    Error {
        stream: u64,
        ends: bool,
        error: String,
    },
    /// Play on the device of this ID, or on the system's default.
    Speakers(Option<String>),
    /// List the output devices.
    List,
    /// The run's sound is over.
    End,
}

/// kira's mixer, and the rate it mixes at.
struct Mix {
    renderer: Renderer,
    rate: u32,
}

impl Mix {
    fn set_rate(&mut self, rate: u32) {
        if self.rate != rate {
            self.renderer.on_change_sample_rate(rate);
            self.rate = rate;
        }
    }

    /// Mixes on into `out`, of `channels` samples a frame.
    fn fill(&mut self, out: &mut [f32], channels: u16) {
        self.renderer.on_start_processing();
        self.renderer.process(out, channels);
    }
}

/// What the output's thread shares with its device's.
struct Shared {
    /// Held by whichever of the two mixes now. Only one does: the device's while one plays.
    mix: Mutex<Mix>,
    /// How many times a device has asked for sound. Apart from the lock, so that looking at it
    /// never has the device's thread find the mixer taken.
    asks: AtomicU64,
}

impl Shared {
    /// The mixer, for the output's own thread.
    ///
    /// A panic on the device's thread leaves it as it was between two blocks of sound, at worst
    /// with a block unfinished.
    fn with_mix<T>(&self, with: impl FnOnce(&mut Mix) -> T) -> T {
        with(&mut self.mix.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Fills `out` for a device, on its thread, which must never wait.
    fn play(&self, out: &mut [f32], channels: u16) {
        self.asks.fetch_add(1, Ordering::Relaxed);
        match self.mix.try_lock() {
            Ok(mut mix) => mix.fill(out, channels),
            Err(TryLockError::Poisoned(mix)) => mix.into_inner().fill(out, channels),
            // Only as a device that was given up on asks once more.
            Err(TryLockError::WouldBlock) => out.fill(0.0),
        }
    }
}

/// Gives the thread of an output an error of its device's stream, and whether it ended it.
type Failed = Box<dyn FnMut(bool, String) + Send>;

/// Where devices come from: the system, or a test.
trait Devices {
    /// A device playing. It stops as this drops.
    type Stream;

    /// Plays `shared`'s mix on the device of ID `speakers`, else on the default device, at the
    /// device's rate. Returns whether the device of that ID was there. Fails with why it can't.
    fn open(
        &mut self,
        speakers: Option<&str>,
        shared: &Arc<Shared>,
        failed: Failed,
    ) -> Result<(Self::Stream, bool), String>;

    /// The output devices there are.
    fn list(&mut self) -> Vec<Speaker>;
}

/// The system's devices, through cpal.
struct System;

impl Devices for System {
    type Stream = cpal::Stream;

    fn open(
        &mut self,
        speakers: Option<&str>,
        shared: &Arc<Shared>,
        mut failed: Failed,
    ) -> Result<(Self::Stream, bool), String> {
        let host = cpal::default_host();
        let chosen = speakers.and_then(|id| match id.parse::<cpal::DeviceId>() {
            Ok(id) => host.device_by_id(&id),
            Err(error) => {
                debug!("The chosen output device's ID {id:?} doesn't read: {error}");
                None
            }
        });
        let found = speakers.is_none() || chosen.is_some();
        let device = (chosen.or_else(|| host.default_output_device()))
            .ok_or_else(|| "there's no output device".to_owned())?;
        let config = device
            .default_output_config()
            .map_err(|error| error.to_string())?
            .config();
        shared.with_mix(|mix| mix.set_rate(config.sample_rate));
        let channels = config.channels;
        let playing = Arc::clone(shared);
        let stream = device.build_output_stream(
            config,
            move |out: &mut [f32], _: &cpal::OutputCallbackInfo| playing.play(out, channels),
            move |error: cpal::Error| {
                if let Some(ends) = ends(error.kind()) {
                    failed(ends, error.to_string());
                }
            },
            None,
        );
        let stream = stream.map_err(|error| error.to_string())?;
        stream.play().map_err(|error| error.to_string())?;
        Ok((stream, found))
    }

    fn list(&mut self) -> Vec<Speaker> {
        let _zone = gg_core::zone!("list the sound's outputs");
        let devices = match cpal::default_host().output_devices() {
            Ok(devices) => devices,
            Err(error) => {
                debug!("The output devices can't be listed: {error}");
                return Vec::new();
            }
        };
        let speaker = |device: cpal::Device| {
            let id = device.id().map_err(|error| error.to_string())?.to_string();
            let name = device
                .description()
                .map_err(|error| error.to_string())?
                .name()
                .to_owned();
            Ok::<_, String>(Speaker { id, name })
        };
        let listed = devices.map(speaker);
        let listed = listed.inspect(|speaker| {
            if let Err(error) = speaker {
                debug!("An output device is left out of the list: {error}");
            }
        });
        listed.filter_map(Result::ok).collect()
    }
}

/// Whether an error of this kind ends its stream. `None` if it's no failure at all.
///
/// Others may have ended it or not, by system. The thread finds out by whether the device goes on
/// asking for sound.
fn ends(kind: ErrorKind) -> Option<bool> {
    match kind {
        // Reported on the device's own thread, which mustn't log: a block came late, the system
        // moved the stream to another device itself, or it wouldn't raise the thread's priority.
        ErrorKind::Xrun | ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied => None,
        ErrorKind::DeviceNotAvailable | ErrorKind::StreamInvalidated => Some(true),
        _ => Some(false),
    }
}

/// A device that plays.
struct Open<S> {
    /// Held to play: the device stops as it drops.
    _stream: S,
    since: Instant,
    /// How many times devices had asked for sound as it was last seen to ask, and when that was.
    asks: (u64, Instant),
}

/// The output's thread: it keeps a device playing the mix.
struct Player<D: Devices> {
    devices: D,
    shared: Arc<Shared>,
    /// For devices' errors.
    tell: Sender<Told>,
    open: Option<Open<D::Stream>>,
    /// How many devices were tried. The last one's errors carry it, so a late error of an earlier
    /// device doesn't end this one.
    tries: u64,
    /// When to try a device next, while none plays.
    due: Instant,
    /// How far the mix has gone unheard, while no device plays. `None` before the first try.
    mixed_to: Option<Instant>,
    /// Whether a failure was warned of and no device has been [`STEADY`] since. Until then, more
    /// failures log at the debug level.
    troubled: bool,
    /// What's mixed unheard.
    unheard: Vec<f32>,
    /// The ID of the device to play on. `None` for the system's default.
    speakers: Option<String>,
    /// Whether that device was missing as one last opened, and warned of.
    missing: bool,
    listed: Arc<Mutex<Listed>>,
}

impl<D: Devices> Player<D> {
    fn new(devices: D, renderer: Renderer, tell: Sender<Told>, now: Instant) -> Self {
        let rate = FIRST_RATE;
        Self {
            devices,
            shared: Arc::new(Shared {
                mix: Mutex::new(Mix { renderer, rate }),
                asks: AtomicU64::new(0),
            }),
            tell,
            open: None,
            tries: 0,
            due: now,
            mixed_to: None,
            troubled: false,
            unheard: Vec::new(),
            speakers: None,
            missing: false,
            listed: Arc::default(),
        }
    }

    /// Goes on until `told` to end.
    fn run(mut self, told: &Receiver<Told>) {
        loop {
            let wait = self.step(Instant::now());
            match told.recv_timeout(wait) {
                Ok(Told::Error {
                    stream,
                    ends,
                    error,
                }) => self.hear(stream, ends, &error, Instant::now()),
                Ok(Told::Speakers(speakers)) => self.switch(speakers, Instant::now()),
                Ok(Told::List) => self.list(Instant::now()),
                Ok(Told::End) | Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    /// Watches the device that plays. Without one, tries the default device if it's due, or mixes
    /// on unheard. Returns how long to wait for news before the next step.
    fn step(&mut self, now: Instant) -> Duration {
        if self.open.is_none() && now >= self.due {
            self.open(now);
        }
        let Some(open) = &mut self.open else {
            self.mix_unheard(now);
            return UNHEARD;
        };
        let asks = self.shared.asks.load(Ordering::Relaxed);
        if asks != open.asks.0 {
            open.asks = (asks, now);
        } else if now.duration_since(open.asks.1) >= STALLED {
            self.lose("the device stopped asking for sound", now);
            return Duration::ZERO;
        }
        if self.troubled && now.duration_since(open.since) >= STEADY {
            self.troubled = false;
            info!("The sound's output plays again");
        }
        WATCH
    }

    /// Takes an error of the stream of this number.
    fn hear(&mut self, stream: u64, ends: bool, error: &str, now: Instant) {
        if stream != self.tries || self.open.is_none() {
            return;
        }
        if ends {
            self.lose(error, now);
        } else {
            debug!("The sound's output gave an error: {error}");
        }
    }

    /// Lets the device that plays go, and has the next one tried.
    fn lose(&mut self, error: &str, now: Instant) {
        let Some(open) = self.open.take() else {
            return;
        };
        let steady = now.duration_since(open.since) >= STEADY;
        // Some systems wait for the device's thread here.
        drop(open);
        self.mixed_to = Some(now);
        self.due = if steady { now } else { now + RETRY };
        if self.troubled {
            debug!("The sound's output failed again: {error}");
        } else {
            self.troubled = true;
            warn!(
                code = codes::AUDIO_OUTPUT_FAILED.as_str(),
                "The sound's output failed: {error}; it goes on with the default output device, \
                 or unheard until there is one"
            );
        }
    }

    /// Plays on the device of ID `speakers` from now on, or on the default one.
    fn switch(&mut self, speakers: Option<String>, now: Instant) {
        if self.speakers != speakers {
            self.speakers = speakers;
            self.reopen(now);
        }
    }

    /// Lists the output devices. If the chosen one was missing and is back, plays on it.
    fn list(&mut self, now: Instant) {
        let devices = self.devices.list();
        let chosen = self.speakers.as_deref();
        let back = self.missing && devices.iter().any(|device| Some(&*device.id) == chosen);
        let mut listed = self.listed.lock().unwrap_or_else(PoisonError::into_inner);
        listed.devices = devices;
        listed.times += 1;
        drop(listed);
        if back {
            self.reopen(now);
        }
    }

    /// Lets the device that plays go, which didn't fail, and has the chosen one opened at once.
    fn reopen(&mut self, now: Instant) {
        self.missing = false;
        // Some systems wait for the device's thread here.
        if self.open.take().is_some() {
            self.mixed_to = Some(now);
        }
        self.due = now;
    }

    /// Tries the chosen device, else the default one.
    fn open(&mut self, now: Instant) {
        let _zone = gg_core::zone!("open the sound's output");
        let started = Instant::now();
        self.tries += 1;
        let (tell, stream) = (self.tell.clone(), self.tries);
        let failed = Box::new(move |ends, error| {
            // Fails only once the output's thread has ended.
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the output's thread has ended, and nothing is left to tell"
            )]
            let _ = tell.send(Told::Error {
                stream,
                ends,
                error,
            });
        });
        match self
            .devices
            .open(self.speakers.as_deref(), &self.shared, failed)
        {
            Ok((stream, found)) => {
                debug!(
                    code = codes::AUDIO_OPENED.as_str(),
                    ms = crate::perf::millis(started.elapsed()),
                    "The sound's output opened"
                );
                let was = std::mem::replace(&mut self.missing, !found);
                if !found && !was {
                    warn!(
                        code = codes::AUDIO_SPEAKERS_MISSING.as_str(),
                        speakers = self.speakers.as_deref(),
                        "The chosen output device isn't there; the sound plays on the default \
                         device until it's back"
                    );
                }
                self.open = Some(Open {
                    _stream: stream,
                    since: now,
                    asks: (self.shared.asks.load(Ordering::Relaxed), now),
                });
            }
            Err(error) => {
                self.mixed_to.get_or_insert(now);
                self.due = now + RETRY;
                if self.troubled {
                    debug!("The sound's output still can't be opened: {error}");
                } else {
                    self.troubled = true;
                    warn!(
                        code = codes::AUDIO_NO_OUTPUT.as_str(),
                        "The sound's output can't be opened: {error}; the run plays unheard \
                         until it can, trying again every {} s",
                        RETRY.as_secs()
                    );
                }
            }
        }
    }

    /// Mixes what would have been heard up to `now`.
    fn mix_unheard(&mut self, now: Instant) {
        let Some(from) = self.mixed_to.replace(now) else {
            return;
        };
        let seconds = now.duration_since(from).min(MOST_UNHEARD).as_secs_f64();
        let unheard = &mut self.unheard;
        self.shared.with_mix(|mix| {
            let frames = (seconds * f64::from(mix.rate)) as usize;
            unheard.resize(frames * 2, 0.0);
            mix.fill(unheard, 2);
        });
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use kira::sound::PlaybackState;
    use kira::sound::static_sound::{StaticSoundData, StaticSoundHandle, StaticSoundSettings};
    use kira::{AudioManager, AudioManagerSettings, Frame};

    use super::*;

    /// A backend that only keeps the renderer it's given, for a [`Player`] to take.
    #[derive(Default)]
    struct Caught(Option<Renderer>);

    impl Backend for Caught {
        type Settings = ();
        type Error = ();

        fn setup((): (), _: usize) -> Result<(Self, u32), ()> {
            Ok((Self::default(), FIRST_RATE))
        }

        fn start(&mut self, renderer: Renderer) -> Result<(), ()> {
            self.0 = Some(renderer);
            Ok(())
        }
    }

    /// The test's one output device, as its system has it now.
    #[derive(Default)]
    struct World {
        /// The device's rate, or `None` with none plugged in.
        rate: Option<u32>,
        /// Each try, and whether it opened.
        tries: Vec<bool>,
        /// The device that plays: its mixer and its way to say it failed.
        playing: Option<(Arc<Shared>, Failed)>,
        /// The last device let go, whose errors may still come.
        gone: Option<Failed>,
        /// The devices to choose from, besides the default one, and those listed.
        devices: Vec<Speaker>,
        /// The device each open played on, by its ID: `None` for the default.
        on: Vec<Option<String>>,
    }

    struct Fake(Rc<RefCell<World>>);

    struct FakeStream(Rc<RefCell<World>>);

    impl Drop for FakeStream {
        fn drop(&mut self) {
            let mut world = self.0.borrow_mut();
            world.gone = world.playing.take().map(|(_, failed)| failed);
        }
    }

    impl Devices for Fake {
        type Stream = FakeStream;

        fn open(
            &mut self,
            speakers: Option<&str>,
            shared: &Arc<Shared>,
            failed: Failed,
        ) -> Result<(FakeStream, bool), String> {
            let mut world = self.0.borrow_mut();
            assert!(world.playing.is_none(), "one device plays at a time");
            let rate = world.rate;
            world.tries.push(rate.is_some());
            let rate = rate.ok_or("none plugged in")?;
            shared.with_mix(|mix| mix.set_rate(rate));
            world.playing = Some((Arc::clone(shared), failed));
            let there = |id: &str| world.devices.iter().any(|device| device.id == id);
            let found = speakers.is_none_or(there);
            let on = speakers.filter(|_| found).map(str::to_owned);
            world.on.push(on);
            Ok((FakeStream(Rc::clone(&self.0)), found))
        }

        fn list(&mut self) -> Vec<Speaker> {
            self.0.borrow().devices.clone()
        }
    }

    /// An output on a fake device and a clock of its own, with kira's manager to play through.
    struct Rig {
        manager: AudioManager<Caught>,
        player: Player<Fake>,
        told: Receiver<Told>,
        world: Rc<RefCell<World>>,
        now: Instant,
    }

    impl Rig {
        fn new(rate: Option<u32>) -> Self {
            let settings = AudioManagerSettings::<Caught>::default();
            let mut manager = AudioManager::new(settings).expect("a manager");
            let renderer = manager.backend_mut().0.take().expect("a renderer");
            let world = Rc::new(RefCell::new(World {
                rate,
                ..World::default()
            }));
            let (tell, told) = mpsc::channel();
            let now = Instant::now();
            Self {
                manager,
                player: Player::new(Fake(Rc::clone(&world)), renderer, tell, now),
                told,
                world,
                now,
            }
        }

        /// Goes on for `time`, as the output's thread and its device's would.
        fn go(&mut self, time: Duration) {
            let end = self.now + time;
            loop {
                while let Ok(told) = self.told.try_recv() {
                    match told {
                        Told::Error {
                            stream,
                            ends,
                            error,
                        } => self.player.hear(stream, ends, &error, self.now),
                        Told::Speakers(speakers) => self.player.switch(speakers, self.now),
                        Told::List => self.player.list(self.now),
                        Told::End => {}
                    }
                }
                let wait = self.player.step(self.now);
                if self.now >= end {
                    return;
                }
                // The device asks for sound in the meantime.
                let wait = wait.min(Duration::from_millis(50)).min(end - self.now);
                self.now += wait;
                if let Some((shared, _)) = &self.world.borrow().playing {
                    let rate = shared.with_mix(|mix| mix.rate);
                    let frames = (wait.as_secs_f64() * f64::from(rate)) as usize;
                    shared.play(&mut vec![0.0; frames * 2], 2);
                }
            }
        }

        fn go_ms(&mut self, ms: u64) {
            self.go(Duration::from_millis(ms));
        }

        /// Has the device that plays give an error, as it goes or not.
        fn fail(&mut self, ends: bool) {
            let mut world = self.world.borrow_mut();
            let (_, failed) = world.playing.as_mut().expect("a device that plays");
            failed(ends, "unplugged".to_owned());
        }

        fn tries(&self) -> Vec<bool> {
            self.world.borrow().tries.clone()
        }

        fn plays(&self) -> bool {
            self.world.borrow().playing.is_some()
        }

        /// Whether the device each open played on was, by its ID, each of `ids`.
        fn on(&self, ids: &[Option<&str>]) -> bool {
            let on = self.world.borrow();
            on.on.iter().map(Option::as_deref).eq(ids.iter().copied())
        }

        fn tell(&self, told: Told) {
            self.player.tell.send(told).expect("told");
        }

        /// Plays a sound of `seconds`.
        fn sound(&mut self, seconds: f64) -> StaticSoundHandle {
            let frames = (seconds * f64::from(FIRST_RATE)) as usize;
            let data = StaticSoundData {
                sample_rate: FIRST_RATE,
                frames: vec![Frame::ZERO; frames].into(),
                settings: StaticSoundSettings::default(),
                slice: None,
            };
            self.manager.play(data).expect("room for a sound")
        }
    }

    /// The last device going isn't the end: the run goes on unheard, tries again at its pace, and
    /// plays on the device that comes, whatever its rate.
    #[test]
    fn a_device_that_goes_and_comes_back_plays_on() {
        let mut rig = Rig::new(Some(48_000));
        rig.go_ms(1_500);
        let long = rig.sound(60.0);
        rig.go_ms(500);
        rig.world.borrow_mut().rate = None;
        rig.fail(true);
        rig.go_ms(5_000);
        assert!(!rig.plays());
        assert_eq!(
            rig.tries(),
            [true, false, false, false],
            "at once, 2 s, 4 s"
        );
        rig.world.borrow_mut().rate = Some(44_100);
        rig.go_ms(1_500);
        assert!(rig.plays(), "back");
        assert_eq!(rig.tries().len(), 5);
        rig.go_ms(3_000);
        assert_eq!(long.state(), PlaybackState::Playing);
        let position = long.position();
        assert!((position - 10.0).abs() < 0.3, "as if heard: {position} s");
    }

    /// With another device to go to, sound moves there at once.
    #[test]
    fn another_device_takes_over_at_once() {
        let mut rig = Rig::new(Some(48_000));
        rig.go_ms(1_500);
        rig.world.borrow_mut().rate = Some(96_000);
        rig.fail(true);
        rig.go_ms(50);
        assert!(rig.plays());
        assert_eq!(rig.tries(), [true, true]);
        let rate = rig.player.shared.with_mix(|mix| mix.rate);
        assert_eq!(rate, 96_000);
    }

    /// Sounds played with no device end as they would have, so none pile up for when one comes.
    #[test]
    fn sounds_end_unheard_without_a_device() {
        let mut rig = Rig::new(None);
        rig.go_ms(100);
        let short = rig.sound(0.2);
        rig.go_ms(100);
        assert_eq!(short.state(), PlaybackState::Playing);
        rig.go_ms(300);
        assert_eq!(short.state(), PlaybackState::Stopped);
    }

    /// A sound played before the first device opens is heard from its start.
    #[test]
    fn the_mix_waits_for_the_first_device() {
        let mut rig = Rig::new(Some(48_000));
        let sound = rig.sound(10.0);
        rig.now += Duration::from_secs(3);
        rig.player.step(rig.now);
        rig.go_ms(100);
        let position = sound.position();
        assert!(position < 0.2, "from its start: {position} s");
    }

    /// A device that fails as soon as it opens is tried at the pace of one that can't open.
    #[test]
    fn a_broken_device_is_not_opened_in_a_loop() {
        let mut rig = Rig::new(Some(48_000));
        rig.go_ms(50);
        for tries in 1..5 {
            assert_eq!(rig.tries().len(), tries);
            rig.fail(true);
            rig.go_ms(1_900);
            assert!(!rig.plays());
            rig.go_ms(150);
        }
    }

    /// An error that came late, of a device already replaced, doesn't end the one that plays. Nor
    /// does one that may not have ended its device, while that asks for sound.
    #[test]
    fn only_the_playing_devices_own_end_ends_it() {
        let mut rig = Rig::new(Some(48_000));
        rig.go_ms(1_500);
        rig.fail(true);
        rig.go_ms(50);
        let mut gone = rig.world.borrow_mut().gone.take().expect("the first");
        gone(true, "unplugged, again".to_owned());
        rig.fail(false);
        rig.go_ms(10_000);
        assert!(rig.plays());
        assert_eq!(rig.tries(), [true, true]);
    }

    /// A device that stops asking for sound without a word is replaced.
    #[test]
    fn a_device_that_stalls_is_replaced() {
        let mut rig = Rig::new(Some(48_000));
        rig.go_ms(2_000);
        for _ in 0..5 {
            rig.now += WATCH;
            rig.player.step(rig.now);
        }
        assert_eq!(rig.tries().len(), 1, "a device may be slow");
        for _ in 0..2 {
            rig.now += WATCH;
            rig.player.step(rig.now);
        }
        rig.player.step(rig.now);
        assert!(rig.plays());
        assert_eq!(rig.tries(), [true, true]);
    }

    /// The thread ends with the run's sound, and lets go of its device.
    #[test]
    fn the_thread_ends_with_its_output() {
        let Rig {
            player,
            told,
            world,
            ..
        } = Rig::new(Some(48_000));
        player.tell.send(Told::End).expect("told");
        player.run(&told);
        let world = world.borrow();
        assert!(world.playing.is_none() && world.gone.is_some());
    }

    /// A chosen device plays at once. Once it's gone, the default one does until a listing finds
    /// it back, and the player is warned once. The listing is shared, and counted.
    #[test]
    fn a_chosen_device_plays_and_one_gone_comes_back_by_a_listing() {
        let speaker = |id: &str| Speaker {
            id: id.to_owned(),
            name: format!("Speakers {id}"),
        };
        let mut rig = Rig::new(Some(48_000));
        rig.world.borrow_mut().devices = vec![speaker("a"), speaker("b")];
        rig.go_ms(1_500);
        rig.tell(Told::Speakers(Some("b".to_owned())));
        rig.go_ms(50);
        assert!(rig.on(&[None, Some("b")]), "at once");
        rig.world.borrow_mut().devices.pop();
        rig.fail(true);
        rig.go_ms(2_500);
        assert!(rig.on(&[None, Some("b"), None]));
        assert!(rig.player.missing);
        rig.tell(Told::List);
        rig.go_ms(50);
        assert!(rig.on(&[None, Some("b"), None]), "still gone");
        let listed = rig.player.listed.lock().expect("listed").clone();
        assert_eq!((listed.devices, listed.times), (vec![speaker("a")], 1));
        rig.world.borrow_mut().devices.push(speaker("b"));
        rig.tell(Told::List);
        rig.go_ms(50);
        assert!(rig.on(&[None, Some("b"), None, Some("b")]), "back");
        assert!(!rig.player.missing);
        rig.tell(Told::Speakers(None));
        rig.go_ms(50);
        assert!(rig.on(&[None, Some("b"), None, Some("b"), None]));
        assert_eq!(rig.tries(), [true; 5], "none failed");
        // Found again as the default one fails, it's no longer missing: a listing leaves it.
        rig.tell(Told::Speakers(Some("b".to_owned())));
        rig.world.borrow_mut().devices.pop();
        rig.go_ms(50);
        assert!(rig.player.missing);
        rig.world.borrow_mut().devices.push(speaker("b"));
        rig.fail(true);
        rig.go_ms(2_500);
        assert!(!rig.player.missing);
        rig.tell(Told::List);
        rig.go_ms(50);
        let on = [None, Some("b"), None, Some("b"), None, None, Some("b")];
        assert!(rig.on(&on), "{:?}", rig.world.borrow().on);
    }

    /// Errors that end no stream are told apart from those that do, and from those that may.
    #[test]
    fn errors_that_end_nothing_are_passed_over() {
        assert_eq!(ends(ErrorKind::Xrun), None);
        assert_eq!(ends(ErrorKind::DeviceChanged), None);
        assert_eq!(ends(ErrorKind::DeviceNotAvailable), Some(true));
        assert_eq!(ends(ErrorKind::StreamInvalidated), Some(true));
        assert_eq!(ends(ErrorKind::BackendError), Some(false));
    }
}
