//! The watchdog: it ends a run that hangs with a stranger in play, and starts a player's game
//! again.
//!
//! A stranger is a mod a player installed, a world or mods another run sent, or a server's clients
//! (ARCHITECTURE.md's Trust). Budgets hold what a stranger costs. What they miss can hold the main
//! thread for good, and only another thread can end that.
//!
//! The main thread and the tick thread mark the [`Region`]s a stranger can hang, and a thread,
//! `gg-hang`, counts how long each stays in one. Nothing else counts, so a file dialog, the OS's window menu, a minimized
//! window, a pause and the game's own start never do.
//!
//! - The thread starts as the first stranger comes into play ([`stranger`]), and watches until the
//!   run ends. A run without one is never ended.
//! - It counts its own wakeups, a second apart, not the clock. So neither the machine's sleep nor a
//!   native debugger's stop counts. It doesn't count while a script waits at a debugger's stop.
//! - At a region's limit, it logs `engine.hung`, starts the game again where the run has an
//!   [`Again`], and ends the process with status 1.
//! - Ticks, frames and loads that each stay under their limit can hold a run too. So it also ends
//!   a run that's [slow](State::slow) for minutes.
//!
//! The thread needs nothing that a hung main or tick thread may hold, except the locks of the log, the
//! allocator and the environment. A main thread that hangs holding one of those hangs the watchdog
//! too. It holds the state's lock only to set plain fields, and what the thread logs and starts is
//! gathered before the hang.

use std::cell::RefCell;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use std::{io, thread};

use tracing::{error, info, warn};

use crate::codes;
use crate::{api, args, interrupt, reflect, tile_gen};

/// How long the thread sleeps between two looks.
const WAKE: Duration = Duration::from_secs(1);

/// The most a run's [`slow`](State::slow) count may reach. It's above every region's limit, the
/// 148 s of the largest world's among them, so one fair load never reaches it.
///
/// Ticks of 14 s each reach it in about 3.5 minutes, and ticks of 3 s in about 9.
const SLOW: u32 = scaled(180);

/// `seconds`, or 5 times as many in a build with debug assertions, which runs that much slower or
/// more.
const fn scaled(seconds: u32) -> u32 {
    match cfg!(debug_assertions) {
        true => seconds.saturating_mul(5),
        false => seconds,
    }
}

/// What the main thread or the tick thread does that a stranger can hang.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Region {
    /// One tick. Each tick that runs again, as in a rollback, is one of its own.
    Tick,
    /// The engine's drawing of the world, which makes what it draws of it where no tick has, as a
    /// generator's sites. The layers' `update` and `dev_ui`, which may open a dialog, aren't in it.
    Draw,
    /// Content that a tick, a frame or another run's world has the run load or make: the game's
    /// scene, cells and assets, and a generator's whole map. A slow disk or CPU may take long over
    /// the game's own, so it gets the time `gg run` gives a load.
    Content,
    /// Another run's world, of this many bytes of text: its unpacking, or its parsing and restore.
    World(usize),
    /// Mods, installed or another run's: their data stage and their scripts' chunks.
    Mods,
}

impl Region {
    /// The most seconds the main thread may stay in the region.
    ///
    /// - A tick's is above the 10 s after which `gg run` samples a hung game's stacks and ends it.
    /// - Content's holds the largest map a generator makes, 8,192 by 8,192 tiles: 26 s on a fast
    ///   machine in release.
    /// - A fair world takes up to 30 s a GiB to load, a fifth of its limit, or less.
    /// - Builds with debug assertions get more ([`scaled`]).
    fn limit(self) -> u32 {
        scaled(match self {
            Self::Tick | Self::Draw => 15,
            Self::Content => 120,
            Self::World(bytes) => {
                let per_8_mib = u32::try_from(bytes >> 23).unwrap_or(u32::MAX);
                per_8_mib.saturating_add(20)
            }
            Self::Mods => 30,
        })
    }

    /// Its name in the log's `region`.
    fn name(self) -> &'static str {
        match self {
            Self::Tick => "tick",
            Self::Draw => "draw",
            Self::Content => "content",
            Self::World(_) => "world",
            Self::Mods => "mods",
        }
    }

    /// What it is, in a sentence.
    fn what(self) -> &'static str {
        match self {
            Self::Tick => "one tick",
            Self::Draw => "one frame's drawing of the world",
            Self::Content => "a load of a scene, cells or assets, or the making of a map",
            Self::World(_) => "a load of another run's world",
            Self::Mods => "a load of mods",
        }
    }
}

/// What the main thread and the watchdog's share.
struct Shared {
    state: Mutex<State>,
    /// Every region's limit in seconds, in place of its own, for a test.
    limit: Option<u32>,
    again: Option<Again>,
}

/// A thread whose regions are watched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Thread {
    Main,
    Ticks,
}

#[derive(Default)]
struct State {
    /// The region the main thread is in, and the wakeups counted in it.
    at: Option<(Region, u32)>,
    /// The region the tick thread is in, and the wakeups counted in it.
    ticking: Option<(Region, u32)>,
    /// How slow the run has been of late. It goes up at each wakeup that finds the main thread in a
    /// region already counted for a second ([`scaled`]), and down at any other.
    ///
    /// So it grows only while most of the run's time goes to regions of over 2 s each, or 10 s in a
    /// build with debug assertions. Loads count too, because a server can send its client a world
    /// again and again, over a new link each time.
    slow: u32,
    /// The mods in play that aren't the game's own, as the log lists them.
    mods: String,
    /// Whether a stranger is in play, so the thread has started.
    watched: bool,
    /// Whether the run has ended, so the thread ends.
    over: bool,
}

impl State {
    /// Counts a wakeup of the thread's, unless `held`, as while a script waits at a debugger's
    /// stop. Returns how the run hangs, as [`hung`](Self::hung) does.
    fn woke(&mut self, held: bool, limit: Option<u32>) -> Option<Hung> {
        if held {
            return None;
        }
        let mut long = false;
        for (_, counted) in self.at.iter_mut().chain(&mut self.ticking) {
            *counted += 1;
            long |= *counted > scaled(1);
        }
        self.slow = match long {
            true => self.slow + 1,
            false => self.slow.saturating_sub(1),
        };
        self.hung(limit)
    }

    /// How the run hangs, if the main or tick thread is past its region's limit, or `limit` if
    /// given, or if the run is past [`SLOW`].
    ///
    /// The first wakeup may come just after a thread entered, so the region is past its limit at
    /// one wakeup more.
    fn hung(&self, limit: Option<u32>) -> Option<Hung> {
        let slow = self.slow > SLOW;
        let threads = [(Thread::Main, self.at), (Thread::Ticks, self.ticking)];
        let hung = |(thread, at): (Thread, Option<(Region, u32)>)| {
            let (region, counted) = at?;
            let limit = limit.unwrap_or_else(|| region.limit());
            (counted > limit).then_some(Hung {
                thread,
                region,
                limit,
                slow: false,
            })
        };
        let slowly = |(thread, at): (Thread, Option<(Region, u32)>)| {
            let (region, _) = at?;
            let limit = limit.unwrap_or_else(|| region.limit());
            slow.then_some(Hung {
                thread,
                region,
                limit,
                slow: true,
            })
        };
        (threads.into_iter().find_map(hung)).or_else(|| threads.into_iter().find_map(slowly))
    }

    /// The region `thread` is in.
    fn at(&mut self, thread: Thread) -> &mut Option<(Region, u32)> {
        match thread {
            Thread::Main => &mut self.at,
            Thread::Ticks => &mut self.ticking,
        }
    }
}

/// How a run hangs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Hung {
    /// The thread that hangs.
    thread: Thread,
    /// Where it is.
    region: Region,
    /// The seconds it may stay there.
    limit: u32,
    /// Whether it's within them, in a run that has been [slow](State::slow) for minutes.
    slow: bool,
}

impl Shared {
    /// The state. A panic can't leave it broken, because each change sets whole fields.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The thread's loop, until the run ends or is ended.
    fn watch(&self) {
        loop {
            thread::sleep(WAKE);
            let (hung, mods) = {
                let mut state = self.lock();
                if state.over {
                    return;
                }
                let hung = state.woke(api::script_waits(), self.limit);
                (hung, hung.map(|_| state.mods.clone()).unwrap_or_default())
            };
            if let Some(hung) = hung {
                self.end(hung, &mods);
            }
        }
    }

    /// Logs how the run is `hung`, with `mods` in play, starts the game again where it can, and ends
    /// the process.
    ///
    /// The main thread may only have waited for the log, as for a console whose output the user
    /// holds by selecting text in it. This thread's line waits as long, so once it's written, the
    /// main thread has a second to go on, and then the run does too.
    fn end(&self, hung: Hung, mods: &str) {
        let Hung {
            thread,
            region,
            limit,
            slow,
        } = hung;
        let thread = match thread {
            Thread::Main => "main",
            Thread::Ticks => "tick",
        };
        let strangers = if mods.is_empty() { "none" } else { mods };
        let what = match slow {
            true => format!("has been slow for minutes, and is in {}", region.what()),
            false => format!("has been in {} for more than {limit} s", region.what()),
        };
        let next = match self.again {
            Some(_) => "the process ends, and the game starts again",
            None => "the process ends",
        };
        error!(
            code = codes::ENGINE_HUNG.as_str(),
            region = region.name(),
            limit_s = limit,
            slow,
            mods,
            "The run hung: its {thread} thread {what}, with a mod, another run's world or a server's \
             clients in play (mods: {strangers}); {next}"
        );
        thread::sleep(WAKE);
        if self.lock().hung(self.limit).is_none() {
            info!("The run goes on after all, as its threads do");
            return;
        }
        if let Some(again) = &self.again
            && let Err(error) = again.start()
        {
            warn!(
                code = codes::ENGINE_RESTART.as_str(),
                exe = %again.exe.display(),
                "Can't start the game again: {error}"
            );
        }
        // The JSON log writes each line as it comes, so the lines are kept.
        interrupt::end_now(1);
    }
}

/// How the game starts again, after a hang or as the player's settings ask: its executable and
/// arguments.
///
/// Both are gathered as the run starts, because the main thread may hang holding what finding them
/// takes.
#[derive(Clone, Debug)]
pub(crate) struct Again {
    exe: PathBuf,
    args: Vec<OsString>,
}

impl Again {
    /// How to start this process's executable again, as it was given `args` after its name, except
    /// those [`args::again`] leaves out. `None` if its path is unknown.
    pub(crate) fn new(args: Vec<OsString>) -> Option<Self> {
        let exe = std::env::current_exe().ok()?;
        let args = args::again(args);
        Some(Self { exe, args })
    }

    /// Starts the game in a process of its own, which outlives this one: without this one's
    /// console, pipes or process group.
    pub(crate) fn start(&self) -> io::Result<()> {
        let mut command = Command::new(&self.exe);
        command
            .args(&self.args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        #[cfg(target_os = "windows")]
        {
            use windows_sys::Win32::System::Threading::{
                CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS,
            };

            let flags = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
            std::os::windows::process::CommandExt::creation_flags(&mut command, flags);
        }
        command.spawn().map(drop)
    }
}

thread_local! {
    /// The watch of the run on this thread. Regions on other threads, and in tests that call the
    /// engine without a run, aren't watched.
    static WATCH: RefCell<Option<(Arc<Shared>, Thread)>> = const { RefCell::new(None) };
}

/// Has the regions of the run this thread starts watched until the result drops.
///
/// Each region has the limit `limit` in seconds, if given. The game starts again as `again` says,
/// if given. Maps that generators make on this thread are content ([`tile_gen::mark_making`]).
pub(crate) fn watch(limit: Option<u32>, again: Option<Again>) -> Watching {
    let shared = Arc::new(Shared {
        state: Mutex::default(),
        limit,
        again,
    });
    WATCH.set(Some((Arc::clone(&shared), Thread::Main)));
    tile_gen::mark_making(|make| {
        let _region = region(Region::Content);
        make();
    });
    Watching(shared)
}

/// The watch of the run on this thread, for another thread of the run to share ([`share`]).
#[derive(Clone)]
pub(crate) struct Watch(Arc<Shared>);

/// The watch of the run on this thread, if any.
pub(crate) fn current() -> Option<Watch> {
    WATCH.with_borrow(|watch| watch.as_ref().map(|(shared, _)| Watch(Arc::clone(shared))))
}

/// Has the regions this thread, the tick thread, enters watched beside the main thread's, until the
/// result drops.
///
/// Maps that generators make on this thread are content, as on the main thread.
pub(crate) fn share(watch: Watch) -> Sharing {
    WATCH.set(Some((watch.0, Thread::Ticks)));
    tile_gen::mark_making(|make| {
        let _region = region(Region::Content);
        make();
    });
    Sharing
}

/// [`share`]'s guard.
pub(crate) struct Sharing;

impl Drop for Sharing {
    fn drop(&mut self) {
        WATCH.set(None);
    }
}

/// [`watch`]'s guard.
pub(crate) struct Watching(Arc<Shared>);

impl Drop for Watching {
    fn drop(&mut self) {
        self.0.lock().over = true;
        WATCH.set(None);
    }
}

/// Says a stranger is in play, for the rest of the run. The first one starts the thread.
///
/// Warns `engine.unwatched` if the thread can't start.
pub(crate) fn stranger() {
    let Some(Watch(shared)) = current() else {
        return;
    };
    if std::mem::replace(&mut shared.lock().watched, true) {
        return;
    }
    let started = thread::Builder::new()
        .name("gg-hang".to_owned())
        .spawn(move || shared.watch());
    if let Err(error) = started {
        warn!(
            code = codes::ENGINE_UNWATCHED.as_str(),
            "Can't watch for hangs, so a run that mods or another run hang stays hung: {error}"
        );
    }
}

/// Says that the mods called `names`, which aren't the game's own, are in play in place of those
/// before: [strangers](stranger), unless there are none.
pub(crate) fn mods(names: &[String]) {
    let listed = match names {
        [] => String::new(),
        names => reflect::list(names),
    };
    if let Some(Watch(shared)) = current() {
        shared.lock().mods = listed;
    }
    if !names.is_empty() {
        stranger();
    }
}

/// Says the main thread is in `region` until the result drops.
///
/// A region in another counts on its own. The outer one goes on after it, from where it was.
pub(crate) fn region(region: Region) -> Entered {
    let watch = WATCH.with_borrow(Clone::clone);
    let outer = (watch.as_ref())
        .and_then(|(shared, thread)| shared.lock().at(*thread).replace((region, 0)));
    Entered { watch, outer }
}

/// Like [`region`], for `bytes` of another run's world, which makes that run a [`stranger`].
pub(crate) fn world(bytes: usize) -> Entered {
    stranger();
    region(Region::World(bytes))
}

/// [`region`]'s guard.
pub(crate) struct Entered {
    watch: Option<(Arc<Shared>, Thread)>,
    outer: Option<(Region, u32)>,
}

impl Drop for Entered {
    fn drop(&mut self) {
        if let Some((shared, thread)) = &self.watch {
            *shared.lock().at(*thread) = self.outer;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wakeups until `state` is past its region's limit, at most `most`.
    fn wakeups(state: &mut State, most: u32) -> Option<u32> {
        (1..=most).find(|_| state.woke(false, None).is_some())
    }

    /// Each region has its own limit, and a build with debug assertions gives 5 times as long.
    #[test]
    fn a_region_is_past_its_limit_a_wakeup_after_it() {
        let slower = if cfg!(debug_assertions) { 5 } else { 1 };
        for (region, limit) in [
            (Region::Tick, 15),
            (Region::Draw, 15),
            (Region::Content, 120),
            (Region::World(0), 20),
            // A MiB of text, and a GiB.
            (Region::World(1 << 20), 20),
            (Region::World(1 << 30), 148),
            (Region::Mods, 30),
        ] {
            let mut state = State {
                at: Some((region, 0)),
                ..State::default()
            };
            let limit = limit * slower;
            assert_eq!(wakeups(&mut state, 1000), Some(limit + 1), "{region:?}");
        }
        // Past any text's bytes, the limit stays a number.
        assert_eq!(Region::World(usize::MAX).limit(), u32::MAX);
    }

    /// Nothing counts outside a region or while a script waits at a debugger's stop, and each
    /// entry starts from 0.
    #[test]
    fn only_wakeups_in_one_region_count() {
        let watching = watch(Some(3), None);
        let woke = |held: bool| watching.0.lock().woke(held, Some(3));
        assert!((0..100).all(|_| woke(false).is_none()), "outside a region");
        for _ in 0..100 {
            let _tick = region(Region::Tick);
            assert!((0..2).all(|_| woke(false).is_none()), "one tick of many");
        }
        let tick = region(Region::Tick);
        assert!((0..100).all(|_| woke(true).is_none()), "at a stop");
        assert!((0..3).all(|_| woke(false).is_none()), "after the stop");
        let hung = Hung {
            thread: Thread::Main,
            region: Region::Tick,
            limit: 3,
            slow: false,
        };
        assert_eq!(woke(false), Some(hung));
        drop(tick);
        assert_eq!(watching.0.lock().at, None);
    }

    /// The tick thread's regions count beside the main thread's, so neither's entry or exit
    /// changes what's counted of the other.
    #[test]
    fn the_tick_threads_regions_count_beside_the_main_threads() {
        let watching = watch(Some(3), None);
        let woke = || watching.0.lock().woke(false, Some(3));
        let shared = current().expect("a watch");
        let (entered, leave) = (std::sync::mpsc::channel(), std::sync::mpsc::channel::<()>());
        let ticks = thread::spawn(move || {
            let _sharing = share(shared);
            let _tick = region(Region::Tick);
            entered.0.send(()).expect("sent");
            leave.1.recv().expect("told to leave");
        });
        entered.1.recv().expect("entered");
        for _ in 0..3 {
            let _draw = region(Region::Draw);
            assert!(woke().is_none(), "a frame, during a long tick");
        }
        let hung = Hung {
            thread: Thread::Ticks,
            region: Region::Tick,
            limit: 3,
            slow: false,
        };
        assert_eq!(
            woke(),
            Some(hung),
            "counted through the main thread's frames"
        );
        leave.0.send(()).expect("sent");
        ticks.join().expect("left");
        let state = watching.0.lock();
        assert_eq!((state.at, state.ticking), (None, None));
    }

    /// The wakeups until a run hangs, at most 10,000, where each region `at` lasts `each` wakeups,
    /// or 5 times as many in a build with debug assertions.
    fn wakeups_of_many(at: Region, each: u32) -> Option<u32> {
        let each = scaled(each);
        let mut state = State::default();
        (0..10_000).find(|wakeup| {
            if wakeup % each == 0 {
                state.at = Some((at, 0));
            }
            let hung = state.woke(false, None);
            assert!(hung.is_none_or(|hung| hung.slow), "within its limit");
            hung.is_some()
        })
    }

    /// A run whose ticks, frames or loads each stay under their limit ends too, once those of over
    /// 2 s take most of its time for minutes. Quicker ones never end it.
    #[test]
    fn a_run_slow_for_minutes_is_hung() {
        for region in [
            Region::Tick,
            Region::Draw,
            Region::Content,
            Region::World(0),
            Region::Mods,
        ] {
            assert_eq!(wakeups_of_many(region, 1), None, "{region:?}");
            assert_eq!(wakeups_of_many(region, 2), None, "{region:?}");
            for (each, minutes) in [(3, 9.0), (14, 3.5)] {
                let wakeups = wakeups_of_many(region, each).expect("hung");
                let took = f64::from(wakeups) / f64::from(scaled(60));
                assert!(
                    (took - minutes).abs() < 0.2,
                    "{region:?} of {each} s: {took}"
                );
            }
        }
        // The largest world a run takes loads within its own limit, below a slow run's.
        assert!(Region::World(1 << 30).limit() < SLOW);
        // A slow run that's quick again for as long isn't slow.
        let mut state = State {
            slow: SLOW,
            ..State::default()
        };
        assert!((0..SLOW).all(|_| state.woke(false, None).is_none()));
        assert_eq!(state.slow, 0);
    }

    /// A region in another counts on its own, and the outer one goes on after it from where it was.
    #[test]
    fn an_outer_region_goes_on_after_the_one_in_it() {
        let watching = watch(None, None);
        let at = || watching.0.lock().at;
        let woke = |times: u32| {
            for _ in 0..times {
                assert_eq!(watching.0.lock().woke(false, None), None);
            }
        };
        let world = world(5);
        woke(2);
        let mods = region(Region::Mods);
        assert_eq!(at(), Some((Region::Mods, 0)));
        woke(4);
        drop(mods);
        assert_eq!(at(), Some((Region::World(5), 2)));
        woke(1);
        assert_eq!(at(), Some((Region::World(5), 3)));
        drop(world);
        assert_eq!(at(), None);
        // The world made its run a stranger, for the rest of the run.
        assert!(watching.0.lock().watched);
    }

    /// Only a stranger has the run watched: no region does, nor a load of no mods.
    #[test]
    fn a_run_without_a_stranger_is_not_watched() {
        let watching = watch(None, None);
        let watched = || watching.0.lock().watched;
        for region in [Region::Tick, Region::Draw, Region::Content, Region::Mods] {
            drop(self::region(region));
        }
        mods(&[]);
        assert!(!watched());
        mods(&["busy".to_owned(), "idle".to_owned()]);
        assert!(watched());
        assert_eq!(watching.0.lock().mods, "`busy` and `idle`");
        // A later load's mods take their place, and a stranger stays in play.
        mods(&[]);
        assert!(watched() && watching.0.lock().mods.is_empty());
    }

    /// The game's own mod is no stranger where a restart loads it as its snapshot held it, its data
    /// or its manifest broken.
    #[test]
    fn a_game_s_own_mod_loaded_as_held_is_no_stranger() {
        use crate::{Context, GameMod, Grant, Mods};

        let manifest = "(name: \"own\", version: \"1.0.0\", game: \"Modded\", \
                        capabilities: [], data: [\"data.luau\"])";
        let load = |manifest, text, kept| {
            let watching = watch(None, None);
            let files = &[("data.luau", text)];
            let mut cx = Context::seeded(1).mods("Modded", "/nowhere");
            cx.script.mods.kept = kept;
            let _mods = Mods::load_with(&mut cx, Grant::all(), &[GameMod { manifest, files }]);
            assert!(!watching.0.lock().watched);
            cx.script.mods.applied()
        };
        let data = "local own = 1";
        let held = load(manifest, data, Vec::new());
        assert_eq!(held.len(), 1);
        for (manifest, data) in [(manifest, "error(1)"), ("(name: \"own\"", data)] {
            assert_eq!(
                load(manifest, data, held.clone()),
                held,
                "{manifest} {data}"
            );
        }
    }

    /// A main thread that goes on once the hang is logged, as after a wait for the log, keeps its
    /// run. Were the run ended, the tests' process would be.
    #[test]
    fn a_run_that_goes_on_is_not_ended() {
        let logged = crate::testing::logged();
        let watching = watch(Some(1), None);
        let _next = region(Region::Tick);
        let hung = Hung {
            thread: Thread::Main,
            region: Region::Tick,
            limit: 1,
            slow: false,
        };
        watching.0.end(hung, "");
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert_eq!(codes, ["engine.hung", ""]);
    }

    /// A thread without a run, as tests' are and the engine's other threads, watches nothing.
    #[test]
    fn a_region_without_a_run_is_nothing() {
        stranger();
        mods(&["busy".to_owned()]);
        let entered = region(Region::Tick);
        assert!(entered.watch.is_none() && entered.outer.is_none());
        // Nor does a thread beside a run's.
        let _watching = watch(None, None);
        let beside = thread::spawn(|| region(Region::Tick).watch.is_none());
        assert!(beside.join().expect("joined"));
    }

    /// The argument that starts [`started_again`]'s file's path.
    const FILE: &str = "started-again:";

    /// A hung game's process starts the game in another, which goes on by itself.
    ///
    /// The process started is this test's executable, running [`started_again`].
    #[test]
    fn the_game_starts_again_in_a_process_of_its_own() {
        let dir = crate::dirs::tests::Scratch::new("started-again");
        std::fs::create_dir_all(&dir.0).expect("a directory");
        let file = dir.0.join("done");
        let mut marked = OsString::from(FILE);
        marked.push(&file);
        let again = Again {
            exe: std::env::current_exe().expect("the test's path"),
            // Filters of tests, which the harness takes as they are: the last names no test.
            args: ["--exact", "hang::tests::started_again"]
                .map(OsString::from)
                .into_iter()
                .chain([marked])
                .collect(),
        };
        again.start().expect("started");
        let started = std::time::Instant::now();
        while !file.exists() {
            assert!(started.elapsed() < Duration::from_secs(60), "never started");
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// The process [`the_game_starts_again_in_a_process_of_its_own`] starts: it makes the file it's
    /// given. In the tests' own process it does nothing.
    #[test]
    fn started_again() {
        let file = std::env::args_os().find_map(|arg| {
            let path = arg.to_str()?.strip_prefix(FILE)?.to_owned();
            Some(PathBuf::from(path))
        });
        if let Some(file) = file {
            std::fs::write(file, []).expect("written");
        }
    }
}
