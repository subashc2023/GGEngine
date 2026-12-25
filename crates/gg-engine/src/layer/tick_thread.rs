//! The tick thread: it runs batches of ticks, with the stack's ticking half and the world lent to
//! it.
//!
//! The main thread lends a batch the world, the ticking half ([`Ticking`]) and what players did.
//! It serves the steps the ticks hand it ([`Step`]) until the batch comes back. A tick that does
//! none of those steps runs on the tick thread alone. The ticks are the same code as on the main
//! thread ([`Here`]), so recordings and hashes hold either way.
//!
//! The main thread either waits for each batch, or draws a copy of the world while the batch
//! runs, a frame behind it ([`TickThread::start`]). Then it serves steps between the frame's
//! stages, and takes the batch back as the frame ends. It waits too while batches are short
//! ([`Waits`]), because a frame then gains more by drawing its own ticks.
//!
//! Messages go through channels of one slot each, which allocate nothing per message. The batch
//! goes in a box that comes back, and so do its lists, so steady batches allocate nothing.

use std::any::Any;
use std::mem;
use std::panic::{self, AssertUnwindSafe};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::{Duration, Instant};

use gg_core::Result;

use crate::World;
use crate::hang;
use crate::jobs;

use super::here::{self, Away, Here, Hop, Hopped, Step};
use super::stack::Ticking;
use super::{Context, Share, Tick};

/// The main thread's end of the tick thread. Dropped, it ends the thread.
pub(crate) struct TickThread {
    to_tick: Option<SyncSender<ToTick>>,
    from_tick: Receiver<ToMain>,
    /// The batch between batches, kept for its memory. `None` while it's away.
    batch: Option<Box<Batch>>,
    /// The batch back from the tick thread while the main thread served steps, until it's taken.
    back: Option<Box<Batch>>,
    /// What's in the context's world's place while a batch has the world: a copy to draw if
    /// `draws`, else an empty world. `None` meanwhile.
    stand_in: Option<World>,
    /// The change tick the stand-in is a copy of the world as of, once it's one: what the next
    /// copy into it copies since ([`World::copy_to_draw`]).
    drawn: Option<u64>,
    /// Whether frames draw a copy of the world while a batch runs, where batches are long.
    draws: bool,
    waits: Waits,
}

/// Whether frames that could draw while a batch runs wait for it instead, because batches are
/// short.
///
/// Each change shows what moves a frame further on, or holds it for a frame. So the two are kept
/// far apart.
#[derive(Debug, Default)]
struct Waits {
    waits: bool,
    /// How many batches more said to do the other thing than not, one that didn't counting for 16.
    against: u32,
}

impl Waits {
    /// Frames wait once this many batches took less than this.
    const SHORT: (u32, Duration) = (128, Duration::from_millis(1));
    /// Frames draw meanwhile once this many batches took more than this.
    const LONG: (u32, Duration) = (8, Duration::from_millis(2));

    /// Notes that a batch took `took`.
    fn note(&mut self, took: Duration) {
        let (against, enough) = match self.waits {
            true => (took > Self::LONG.1, Self::LONG.0),
            false => (took < Self::SHORT.1, Self::SHORT.0),
        };
        self.against = match against {
            true => self.against + 1,
            false => self.against.saturating_sub(16),
        };
        if self.against >= enough {
            *self = Self {
                waits: !self.waits,
                against: 0,
            };
        }
    }
}

/// A batch of ticks, with what they run on.
#[derive(Default)]
struct Batch {
    ticking: Ticking,
    away: Away,
    /// The number of the batch's first tick.
    first: u64,
    /// The most ticks the batch runs.
    most: u64,
    /// Whether the ticks copy where entities are, for frames to draw between them.
    between: bool,
    /// How the ticks share the motion the layers look by, or `None` if the first takes it all.
    share: Option<Share>,
    /// When the frame started, and the world's time scale: the batch stops once its ticks have
    /// taken longer than they simulate, as [`Stepper::step`](crate::main_loop::Stepper::step)
    /// says.
    started: Option<Instant>,
    scale: f64,
    /// Where the main thread logs, which may be its own: a test's is.
    dispatch: Option<tracing::Dispatch>,
    /// How many ticks ran.
    ran: u64,
    /// Whether the tick after them waits for its cells.
    waiting: bool,
    /// How long the batch ran.
    took: Duration,
}

/// What the main thread sends the tick thread.
#[expect(
    clippy::large_enum_variant,
    reason = "the world moves by value: a box would allocate at each step, as a cells world's ticks take"
)]
enum ToTick {
    Batch(Box<Batch>),
    /// The world back from a step, with what the step tells.
    Hopped(World, Hopped),
}

/// What the tick thread sends the main thread.
#[expect(
    clippy::large_enum_variant,
    reason = "the world moves by value: a box would allocate at each step, as a cells world's ticks take"
)]
enum ToMain {
    /// The thread has started.
    Started,
    /// A step for the main thread, with the world it runs on.
    Hop(World, Step),
    /// The batch has run.
    Done(Box<Batch>),
    /// A tick panicked, with the panic's payload. The batch is gone.
    Panicked(Box<dyn Any + Send>),
}

impl TickThread {
    /// Starts the tick thread, which shares the run's watch ([`hang::share`]).
    ///
    /// If `draws`, frames draw a copy of the world while a batch runs ([`launch`](Self::launch)),
    /// unless batches are short. Else the main thread waits for each batch.
    ///
    /// Fails with `jobs.no_threads` if the thread can't start.
    pub(crate) fn start(draws: bool) -> Result<Self> {
        let (to_tick, from_main) = mpsc::sync_channel(1);
        let (to_main, from_tick) = mpsc::sync_channel(1);
        let watch = hang::current();
        jobs::spawn_long("gg-tick", move || run(&from_main, &to_main, watch))?;
        // Before the main thread runs a job, which could take up the thread's own task.
        match from_tick.recv() {
            Ok(ToMain::Started) => {}
            _ => unreachable!("the tick thread starts by saying so"),
        }
        Ok(Self {
            to_tick: Some(to_tick),
            from_tick,
            batch: Some(Box::default()),
            back: None,
            stand_in: Some(World::default()),
            drawn: None,
            draws,
            waits: Waits::default(),
        })
    }

    /// Drops the stand-in world and cached batch state kept between batches, for a restart in
    /// place.
    ///
    /// Any component or resource of the old code goes before the patch loads, while the tick
    /// thread stays running for the restarted run.
    #[cfg(feature = "dev")]
    pub(crate) fn tear_down(&mut self) {
        debug_assert!(!self.away(), "the batch is back before restart tears down");
        self.stand_in = Some(World::default());
        self.drawn = None;
        if let Some(batch) = &mut self.batch {
            **batch = Batch::default();
        }
    }

    /// Whether frames draw a copy of the world while a batch runs. It changes only as a batch
    /// comes back.
    pub(crate) fn draws(&self) -> bool {
        self.draws && !self.waits.waits
    }

    /// Whether a batch is away.
    pub(crate) fn away(&self) -> bool {
        self.batch.is_none()
    }

    /// Has the tick thread run up to `most` ticks numbered from `first`, which share the motion the
    /// layers look by as `share` says, with `ticking` and
    /// `cx`'s world, until [`collect`](Self::collect) takes them back.
    ///
    /// Each tick first copies where the world's entities are ([`Context::capture`]). The ticks
    /// stop once they've taken longer than they simulate, past `started` at time scale `scale`.
    ///
    /// Meanwhile `cx`'s world is a copy of the world to draw ([`World::copy_to_draw`]) if frames
    /// draw while ticks run. If not, it's an empty world or an old copy, which nothing reads.
    pub(crate) fn launch(
        &mut self,
        ticking: &mut Ticking,
        cx: &mut Context,
        (first, most, between, share): (u64, u64, bool, Option<Share>),
        started: Instant,
        scale: f64,
    ) {
        let _zone = gg_core::zone!("launch ticks");
        let mut batch = self.batch.take().expect("one batch is away at a time");
        mem::swap(&mut batch.ticking, ticking);
        let mut stand_in = self.stand_in.take().expect("the stand-in is back");
        if self.draws() {
            self.drawn = Some(crate::rewind::copy_without_ring(
                &mut stand_in,
                &mut cx.world,
                self.drawn,
            ));
        }
        batch.away.lend(cx, stand_in);
        batch.first = first;
        batch.most = most;
        batch.between = between;
        batch.share = share;
        batch.started = Some(started);
        batch.scale = scale;
        batch.dispatch = Some(tracing::dispatcher::get_default(Clone::clone));
        self.send(ToTick::Batch(batch));
    }

    /// Serves the steps the batch away has handed the main thread, without waiting for more.
    ///
    /// # Panics
    ///
    /// - A tick panicked: this resumes the panic. The world and the ticking half are gone.
    pub(crate) fn serve(&mut self, cx: &mut Context) {
        if !self.away() || self.back.is_some() {
            return;
        }
        loop {
            match self.from_tick.try_recv() {
                Ok(message) => {
                    if let Some(batch) = self.take(cx, message) {
                        self.back = Some(batch);
                        return;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    unreachable!("the tick thread runs while the main thread holds it")
                }
            }
        }
    }

    /// Takes back the batch away, with `ticking` and `cx`'s world, serving its steps until it's
    /// done. Returns how many ticks ran, and whether the tick after them waits for its cells.
    ///
    /// # Panics
    ///
    /// - A tick panicked: this resumes the panic. The world and the ticking half are gone.
    pub(crate) fn collect(&mut self, ticking: &mut Ticking, cx: &mut Context) -> (u64, bool) {
        let _zone = gg_core::zone!("collect ticks");
        let mut batch = match self.back.take() {
            Some(batch) => batch,
            None => loop {
                let message = self.from_tick.recv();
                let message = message.unwrap_or_else(|_| {
                    unreachable!("the tick thread runs while the main thread holds it")
                });
                if let Some(batch) = self.take(cx, message) {
                    break batch;
                }
            },
        };
        self.stand_in = Some(batch.away.give_back(cx));
        mem::swap(&mut batch.ticking, ticking);
        let done = (batch.ran, batch.waiting);
        self.waits.note(batch.took);
        self.batch = Some(batch);
        done
    }

    /// Serves `message` from the tick thread: runs a step, or returns the batch done.
    fn take(&mut self, cx: &mut Context, message: ToMain) -> Option<Box<Batch>> {
        match message {
            ToMain::Hop(world, step) => {
                let _zone = gg_core::zone!("tick step");
                let mut hopped = Hopped::default();
                let stand_in = mem::replace(&mut cx.world, world);
                cx.run.lent = false;
                here::run_step(cx, step, &mut hopped);
                cx.run.lent = true;
                let world = mem::replace(&mut cx.world, stand_in);
                self.send(ToTick::Hopped(world, hopped));
                None
            }
            ToMain::Done(batch) => Some(batch),
            ToMain::Panicked(panic) => panic::resume_unwind(panic),
            ToMain::Started => unreachable!("the tick thread says it started once"),
        }
    }

    fn send(&self, message: ToTick) {
        let to_tick = self
            .to_tick
            .as_ref()
            .expect("the tick thread runs until it drops");
        let sent = to_tick.send(message);
        sent.unwrap_or_else(|_| {
            unreachable!("the tick thread runs while the main thread holds it")
        });
    }
}

impl Drop for TickThread {
    fn drop(&mut self) {
        // Close the command channel first so `gg-tick` unblocks whether it's waiting for the
        // next batch or for a `Hop` reply (including if `here::run_step` panicked mid-hop), then
        // drain `from_tick` until `gg-tick` leaves its loop and drops `to_main`.
        self.to_tick = None;
        while self.from_tick.recv().is_ok() {}
    }
}

/// The tick thread's loop: it runs each batch sent, until the main thread lets go.
fn run(from_main: &Receiver<ToTick>, to_main: &SyncSender<ToMain>, watch: Option<hang::Watch>) {
    let _sharing = watch.map(hang::share);
    let mut hop = Channel {
        from_main,
        to_main,
        aborted: false,
    };
    if to_main.send(ToMain::Started).is_err() {
        return;
    }
    while let Ok(ToTick::Batch(mut batch)) = from_main.recv() {
        hop.aborted = false;
        let dispatch = batch.dispatch.take().expect("a batch says where to log");
        let ran = panic::catch_unwind(AssertUnwindSafe(|| {
            let started = Instant::now();
            tracing::dispatcher::with_default(&dispatch, || batch.run(&mut hop));
            batch.took = started.elapsed();
        }));
        drop(dispatch);
        let sent = match ran {
            Ok(()) => to_main.send(ToMain::Done(batch)),
            // gg-core's panic hook logged it.
            Err(panic) => {
                // The main thread takes it up, so a panic in a tick unwinds the run as ever.
                drop(to_main.send(ToMain::Panicked(panic)));
                return;
            }
        };
        if sent.is_err() {
            return;
        }
    }
}

impl Batch {
    /// Runs the batch's ticks, like [`Stepper::step`](crate::main_loop::Stepper::step) runs a
    /// frame's on the main thread.
    fn run(&mut self, hop: &mut dyn Hop) {
        let started = self.started.expect("a batch is given its frame's start");
        self.ran = 0;
        self.waiting = false;
        while self.ran < self.most && !hop.aborted() {
            let tick = Tick {
                number: self.first + self.ran,
            };
            Here::Away(&mut self.away, hop).capture(self.between);
            let left = self.most - self.ran - 1;
            let part = self.share.map_or(1.0, |share| share.part(left));
            if !self.ticking.tick_away(&mut self.away, hop, tick, part) {
                self.waiting = true;
                return;
            }
            self.ran += 1;
            if hop.aborted() {
                return;
            }
            #[cfg(feature = "dev")]
            if let Some(trial) = &mut self.ticking.trial
                && trial.sample(self.away.world(), self.first + self.ran)
            {
                return;
            }
            // Slower than real time: the ticks left would only fall further behind.
            let took = started.elapsed().mul_f64(self.scale);
            if took > Tick::DT * self.ran as u32 {
                return;
            }
        }
    }
}

/// The tick thread's way to the main thread, through the channels.
struct Channel<'a> {
    from_main: &'a Receiver<ToTick>,
    to_main: &'a SyncSender<ToMain>,
    /// Set once the main thread aborts the batch or drops its channel, so remaining steps of the
    /// tick return without blocking and the batch stops.
    aborted: bool,
}

impl Hop for Channel<'_> {
    fn hop(&mut self, world: World, step: Step, hopped: &mut Hopped) -> World {
        if self.aborted {
            return world;
        }
        if self.to_main.send(ToMain::Hop(world, step)).is_err() {
            self.aborted = true;
            return World::default();
        }
        match self.from_main.recv() {
            Ok(ToTick::Hopped(world, back)) => {
                *hopped = back;
                world
            }
            Ok(ToTick::Batch(_)) => unreachable!("the main thread answers each step"),
            Err(_) => {
                self.aborted = true;
                World::default()
            }
        }
    }

    fn aborted(&self) -> bool {
        self.aborted
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::layer::{Layer, Stack, Ticker, Ticks};

    const DEADLINE: Duration = Duration::from_secs(5);

    /// Frames wait for batches that stay short, but not for ones that are long now and then more
    /// often than one in 17, and draw while they run again once they stay long.
    #[test]
    fn frames_wait_for_batches_only_while_they_stay_short() {
        let [short, middling, long] = [100, 1500, 3000].map(Duration::from_micros);
        let mut waits = Waits::default();
        let mut run = |batches: u32, each: u32, took, else_took| {
            for batch in 0..batches {
                waits.note(if batch % each == 0 { took } else { else_took });
            }
            waits.waits
        };
        assert!(!run(2000, 8, long, short), "one in 8 is long");
        assert!(run(300, 50, long, short), "one in 50 is long");
        assert!(run(2000, 1, middling, middling), "none is long enough");
        assert!(run(2000, 3, short, long), "one in 3 is short");
        assert!(!run(8, 1, long, long));
        assert!(!run(2000, 1, middling, middling), "none is short enough");
    }

    /// Dropping a `TickThread` while a batch is blocked in a `Hop` (such as during a main-thread
    /// panic unwind) aborts the hop cleanly, skips remaining ticks, and waits for `gg-tick` to
    /// exit without deadlocking or double-panicking.
    #[test]
    fn drop_while_batch_hops_aborts_and_joins_without_deadlock() {
        struct Hopping {
            ran: Arc<AtomicUsize>,
            alive: Arc<()>,
        }

        impl Layer for Hopping {
            fn ticks(&mut self) -> Option<Ticks> {
                Some(Ticks::new(Self {
                    ran: Arc::clone(&self.ran),
                    alive: Arc::clone(&self.alive),
                }))
            }
        }

        impl Ticker for Hopping {
            fn tick(&mut self, world: &mut World, _: Tick) {
                self.ran.fetch_add(1, Ordering::SeqCst);
                // Triggers `Step::ChangeAskedScene` right after this tick, blocking in `Hop`.
                world.change_scene("other.ron");
            }
        }

        let (done, finished) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let ran = Arc::new(AtomicUsize::new(0));
            let alive = Arc::new(());
            let mut stack = Stack::default();
            stack.push_layer(Hopping {
                ran: Arc::clone(&ran),
                alive: Arc::clone(&alive),
            });
            let mut cx = Context::seeded(1);
            stack.attach(&mut cx).expect("attached");
            stack.tick_away(true).expect("tick thread started");
            let ran_now = stack.run_ticks(&mut cx, 0, 2, false, None, Instant::now(), 1.0);
            assert!(ran_now.is_none(), "batch runs away");
            let panic = panic::catch_unwind(AssertUnwindSafe(move || {
                let _held = stack;
                panic!("main panicked");
            }))
            .expect_err("main panic resumes");
            assert_eq!(panic.downcast_ref::<&str>(), Some(&"main panicked"));
            // `Drop` waited for `gg-tick` to finish and drop the batch and ticker.
            assert_eq!(Arc::strong_count(&alive), 1, "ticker dropped");
            assert_eq!(
                ran.load(Ordering::SeqCst),
                1,
                "remaining ticks in the batch did not run after abort"
            );
            done.send(()).expect("sent");
        });
        assert_eq!(
            finished.recv_timeout(DEADLINE),
            Ok(()),
            "dropping TickThread mid-hop deadlocked"
        );
    }

    /// Dropping a `TickThread` after the main thread already popped `ToMain::Hop` (as when
    /// `here::run_step` panics before sending `ToTick::Hopped`) must close `to_tick` first so
    /// `gg-tick` unblocks from `from_main.recv()` without AB-BA deadlock.
    #[test]
    fn drop_after_popping_hop_unblocks_and_joins_without_deadlock() {
        let (done, finished) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut thread = TickThread::start(true).expect("tick thread started");
            let mut ticking = Ticking::default();
            let mut cx = Context::seeded(1);
            // Presence of `Cells` triggers `Step::StreamCells` at tick 0's end.
            cx.world_mut().spawn(crate::Cells {
                folder: String::from("cells"),
                size: 256.0,
            });
            thread.launch(
                &mut ticking,
                &mut cx,
                (0, 2, false, None),
                Instant::now(),
                1.0,
            );
            // Pop `ToMain::Hop` as `TickThread::take` does before `here::run_step` runs, leaving
            // `gg-tick` blocked in `from_main.recv()` awaiting `Hopped`.
            let hop = thread.from_tick.recv().expect("hop received");
            assert!(matches!(hop, ToMain::Hop(..)), "expected hop");
            let panic = panic::catch_unwind(AssertUnwindSafe(move || {
                let _held = thread;
                panic!("run_step panicked");
            }))
            .expect_err("panic resumes");
            assert_eq!(panic.downcast_ref::<&str>(), Some(&"run_step panicked"));
            done.send(()).expect("sent");
        });
        assert_eq!(
            finished.recv_timeout(DEADLINE),
            Ok(()),
            "dropping TickThread after popping Hop deadlocked"
        );
    }

    /// Dropping a `TickThread` while a tick is still running waits for the tick to finish and the
    /// thread to exit before returning.
    #[test]
    fn drop_while_tick_runs_waits_for_thread_to_exit() {
        struct Blocking {
            started: Option<SyncSender<()>>,
            release: Option<Receiver<()>>,
            finished: Arc<AtomicBool>,
            alive: Arc<()>,
        }

        impl Layer for Blocking {
            fn ticks(&mut self) -> Option<Ticks> {
                Some(Ticks::new(Self {
                    started: self.started.take(),
                    release: self.release.take(),
                    finished: Arc::clone(&self.finished),
                    alive: Arc::clone(&self.alive),
                }))
            }
        }

        impl Ticker for Blocking {
            fn tick(&mut self, _: &mut World, _: Tick) {
                if let Some(started) = &self.started {
                    let _ = started.send(());
                }
                if let Some(release) = &self.release {
                    let _ = release.recv();
                }
                self.finished.store(true, Ordering::SeqCst);
            }
        }

        let (done, joined) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let (started_tx, started_rx) = mpsc::sync_channel(1);
            let (release_tx, release_rx) = mpsc::sync_channel(1);
            let finished = Arc::new(AtomicBool::new(false));
            let alive = Arc::new(());
            let mut stack = Stack::default();
            stack.push_layer(Blocking {
                started: Some(started_tx),
                release: Some(release_rx),
                finished: Arc::clone(&finished),
                alive: Arc::clone(&alive),
            });
            let mut cx = Context::seeded(1);
            stack.attach(&mut cx).expect("attached");
            stack.tick_away(true).expect("tick thread started");
            let ran_now = stack.run_ticks(&mut cx, 0, 1, false, None, Instant::now(), 1.0);
            assert!(ran_now.is_none(), "batch runs away");
            assert_eq!(started_rx.recv_timeout(DEADLINE), Ok(()));
            // Release the tick after drop begins waiting.
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(20));
                let _ = release_tx.send(());
            });
            drop(stack);
            assert!(
                finished.load(Ordering::SeqCst),
                "drop returned before the in-flight tick finished"
            );
            assert_eq!(Arc::strong_count(&alive), 1, "ticker dropped");
            done.send(()).expect("sent");
        });
        assert_eq!(
            joined.recv_timeout(DEADLINE),
            Ok(()),
            "dropping TickThread while tick ran deadlocked"
        );
    }

    /// A windowed tick thread's drawn stand-in releases its rewind ring copies so the tick thread
    /// sees `Arc::strong_count == 1` and reuses ring slots instead of allocating afresh every tick.
    #[test]
    fn stand_in_does_not_block_rewind_ring_slot_reuse() {
        struct Rewinder;

        impl Layer for Rewinder {
            fn ticks(&mut self) -> Option<Ticks> {
                Some(Ticks::each(|world, _| {
                    if !crate::rewind::step_rewind(world) {
                        for transform in world.query_mut::<&mut crate::Transform>() {
                            transform.translation.x += 1.0;
                        }
                    }
                }))
            }
        }

        let mut stack = Stack::default();
        stack.push_layer(Rewinder);
        let mut cx = Context::seeded(1);
        cx.world_mut().spawn((crate::Rewind {
            seconds: 4.0 * Tick::SECONDS,
            ..crate::Rewind::default()
        },));
        cx.world_mut().spawn((crate::Transform::IDENTITY,));
        stack.attach(&mut cx).expect("attached");
        stack.tick_away(true).expect("tick thread started");

        let mut stepper = crate::main_loop::Stepper::default();
        let mut run_one = |stack: &mut Stack, cx: &mut Context| {
            stepper.step_batch(Tick::DT, |first, most, _| {
                stack.run_ticks(cx, first, most, false, None, Instant::now(), 1.0)
            });
            // While the batch runs away, `cx.world()` is the drawn stand-in, which holds no ring.
            assert_eq!(
                crate::rewind::copies(cx.world()).count(),
                0,
                "stand-in must not retain rewind ring Arc clones"
            );
            stack.collect(cx, &mut stepper);
        };

        // Fill the 4-tick ring.
        for _ in 0..4 {
            run_one(&mut stack, &mut cx);
        }
        assert_eq!(crate::rewind::shared(cx.world()), 0);
        let slots: Vec<*const World> = crate::rewind::copies(cx.world())
            .map(std::ptr::from_ref)
            .collect();
        assert_eq!(slots.len(), 4);

        // Next 4 ticks wrap around and must reuse every slot's `World` allocation in place.
        for _ in 0..4 {
            run_one(&mut stack, &mut cx);
            assert_eq!(crate::rewind::shared(cx.world()), 0);
        }
        let after: Vec<*const World> = crate::rewind::copies(cx.world())
            .map(std::ptr::from_ref)
            .collect();
        assert_eq!(
            after, slots,
            "ring slots must be reused in place across windowed frames"
        );
    }
}
