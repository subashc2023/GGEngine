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
//! stages, and takes the batch back as the frame ends.
//!
//! Messages go through channels of one slot each, which allocate nothing per message. The batch
//! goes in a box that comes back, and so do its lists, so steady batches allocate nothing.

use std::any::Any;
use std::mem;
use std::panic::{self, AssertUnwindSafe};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::Instant;

use gg_core::Result;

use crate::World;
use crate::hang;
use crate::jobs;

use super::here::{self, Away, Here, Hop, Hopped, Step};
use super::stack::Ticking;
use super::{Context, Tick};

/// The main thread's end of the tick thread. Dropped, it ends the thread.
pub(crate) struct TickThread {
    to_tick: SyncSender<ToTick>,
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
    /// Whether frames draw a copy of the world while a batch runs.
    draws: bool,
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
    /// If `draws`, frames draw a copy of the world while a batch runs ([`launch`](Self::launch)).
    /// Else the main thread waits for each batch.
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
            to_tick,
            from_tick,
            batch: Some(Box::default()),
            back: None,
            stand_in: Some(World::default()),
            drawn: None,
            draws,
        })
    }

    /// Whether frames draw a copy of the world while a batch runs.
    pub(crate) fn draws(&self) -> bool {
        self.draws
    }

    /// Whether a batch is away.
    pub(crate) fn away(&self) -> bool {
        self.batch.is_none()
    }

    /// Has the tick thread run up to `most` ticks numbered from `first`, with `ticking` and
    /// `cx`'s world, until [`collect`](Self::collect) takes them back.
    ///
    /// Each tick first copies where the world's entities are ([`Context::capture`]). The ticks
    /// stop once they've taken longer than they simulate, past `started` at time scale `scale`.
    ///
    /// Meanwhile `cx`'s world is a copy of the world to draw ([`World::copy_to_draw`]) if frames
    /// draw while ticks run, and an empty world if not.
    #[expect(
        clippy::too_many_arguments,
        reason = "a batch's ticks, each from its own owner"
    )]
    pub(crate) fn launch(
        &mut self,
        ticking: &mut Ticking,
        cx: &mut Context,
        first: u64,
        most: u64,
        between: bool,
        started: Instant,
        scale: f64,
    ) {
        let _zone = gg_core::zone!("launch ticks");
        let mut batch = self.batch.take().expect("one batch is away at a time");
        mem::swap(&mut batch.ticking, ticking);
        let mut stand_in = self.stand_in.take().expect("the stand-in is back");
        if self.draws {
            self.drawn = Some(stand_in.copy_to_draw(&mut cx.world, self.drawn));
        }
        batch.away.lend(cx, stand_in);
        batch.first = first;
        batch.most = most;
        batch.between = between;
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
        let sent = self.to_tick.send(message);
        sent.unwrap_or_else(|_| {
            unreachable!("the tick thread runs while the main thread holds it")
        });
    }
}

/// The tick thread's loop: it runs each batch sent, until the main thread lets go.
fn run(from_main: &Receiver<ToTick>, to_main: &SyncSender<ToMain>, watch: Option<hang::Watch>) {
    let _sharing = watch.map(hang::share);
    let mut hop = Channel { from_main, to_main };
    if to_main.send(ToMain::Started).is_err() {
        return;
    }
    while let Ok(ToTick::Batch(mut batch)) = from_main.recv() {
        let dispatch = batch.dispatch.take().expect("a batch says where to log");
        let ran = panic::catch_unwind(AssertUnwindSafe(|| {
            tracing::dispatcher::with_default(&dispatch, || batch.run(&mut hop));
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
        while self.ran < self.most {
            let tick = Tick {
                number: self.first + self.ran,
            };
            Here::Away(&mut self.away, hop).capture(self.between);
            if !self.ticking.tick_away(&mut self.away, hop, tick) {
                self.waiting = true;
                return;
            }
            self.ran += 1;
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
}

impl Hop for Channel<'_> {
    fn hop(&mut self, world: World, step: Step, hopped: &mut Hopped) -> World {
        let sent = self.to_main.send(ToMain::Hop(world, step));
        sent.unwrap_or_else(|_| unreachable!("the main thread waits for the batch"));
        match self.from_main.recv() {
            Ok(ToTick::Hopped(world, back)) => {
                *hopped = back;
                world
            }
            _ => unreachable!("the main thread answers each step"),
        }
    }
}
