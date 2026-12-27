//! Where a tick runs: on the main thread with the run's context, or on the tick thread, which
//! hands the main thread the steps only the context does.
//!
//! The tick's code is the same either way ([`Ticking`](super::stack::Ticking)'s), so hashes and
//! recordings hold for both. On the tick thread, each step that needs the context checks the world
//! first and goes to the main thread only when it has something to do: a scene asked for, cells
//! coming or streaming, sounds, rumbles, asks or UI sets queued, a scene change to confirm, or a
//! SyncTest that failed. So a tick that does none of these runs on the tick thread alone.

use std::mem;

use crate::World;
use crate::asks::Asks;
use crate::audio;
use crate::cells::{CellState, WorldCellsInternal};
use crate::game_ui;
use crate::interpolation::Past;
use crate::luau::Deadlines;
use crate::player_input::PlayerInput;
use crate::recording::Recorder;
use crate::rumble;
use gg_world::WorldInternal;

use super::Context;

/// Where a tick runs, and so where its steps that need the context go.
pub(crate) enum Here<'a> {
    /// On the main thread, with the run's context.
    Main(&'a mut Context),
    /// On the tick thread: the world and what the tick takes of the context, lent for a batch of
    /// ticks, and the way to the main thread for the rest.
    Away(&'a mut Away, &'a mut dyn Hop),
}

/// What a batch of ticks on the tick thread takes of the context.
///
/// The main thread lends it as the batch starts and takes it back as the batch ends, with what the
/// ticks left: the world, what drawing keeps of the last tick, and what players did meanwhile.
#[derive(Default)]
pub(crate) struct Away {
    /// The world. `None` only while a step has it on the main thread.
    world: Option<World>,
    /// What players did before the batch started. The batch's first tick takes it, as the first
    /// tick of a frame does.
    pub(crate) input: Vec<PlayerInput>,
    /// Where the world's entities were as the batch's last tick started, for frames to draw from
    /// ([`Context::capture`]).
    pub(crate) past: Past,
    /// The world's change tick as the batch's last tick started.
    pub(crate) tick_started: u64,
    /// Whether the main thread was preparing cells, so the tick asks whether they're ready.
    preparing: bool,
    /// The scene changes and refused scene changes the context had confirmed, as of the last step
    /// on the main thread ([`Context::confirm_scene`]).
    seen: (u64, u64),
    /// The run's mods, whose deadlines a tick's end reads.
    pub(crate) deadlines: Deadlines,
    /// Queued sounds, music and volumes drained at each tick's end, replayed on the main thread.
    audio: Drained<audio::Queue>,
    /// Queued run asks drained at each tick's end, replayed on the main thread.
    asks: Drained<Asks>,
    /// Queued rumbles drained at each tick's end, replayed on the main thread.
    rumbles: Drained<rumble::Queue>,
    /// Queued UI sets and reads drained at each tick's end, replayed on the main thread.
    ui: Drained<game_ui::Sets>,
}

/// Side-effect queues drained from the world at each tick of a batch on the tick thread.
///
/// Reuses its slots' memory across frames so steady batches allocate nothing.
struct Drained<T> {
    slots: Vec<T>,
    len: usize,
}

impl<T> Default for Drained<T> {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            len: 0,
        }
    }
}

impl<T: Default + Clone + Send + Sync + 'static> Drained<T> {
    /// Swaps `world`'s resource `T` into the next slot, leaving an empty `T` in `world`.
    fn drain(&mut self, world: &mut World) {
        let Some(resource) = world.resource_mut::<T>() else {
            return;
        };
        if self.len == self.slots.len() {
            self.slots.push(T::default());
        }
        mem::swap(resource, &mut self.slots[self.len]);
        self.len += 1;
    }

    /// Replays each drained slot through `cx`, keeping every slot's memory for later batches.
    fn flush(&mut self, cx: &mut Context, mut flush: impl FnMut(&mut Context)) {
        let count = mem::take(&mut self.len);
        for slot in &mut self.slots[..count] {
            if cx.world.resource::<T>().is_none() {
                cx.world.insert_resource(T::default());
            }
            let resource = cx.world.resource_mut::<T>().expect("inserted");
            mem::swap(resource, slot);
            flush(cx);
        }
    }
}

/// A step of a tick that only the run's context does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// [`Context::cells_ready`].
    CellsReady,
    /// [`Context::confirm_scene`].
    ConfirmScene,
    /// [`Context::enter_coming`].
    EnterComing,
    /// [`Context::resync_cell_assets`].
    ResyncCellAssets,
    /// [`Context::stream_cells`].
    StreamCells,
    /// [`Context::change_asked_scene`].
    ChangeAskedScene,
    /// Ends the run with an error already logged, like [`Context::fail`].
    Fail,
}

/// What a step on the main thread tells the tick thread back.
#[derive(Debug, Default)]
pub(crate) struct Hopped {
    /// [`Step::CellsReady`]'s answer.
    pub(crate) ready: bool,
    /// The cells whose files came in at [`Step::EnterComing`], with their digests, for the
    /// recording.
    pub(crate) came: Vec<(crate::Cell, u64)>,
    /// Whether the main thread is preparing cells.
    pub(crate) preparing: bool,
    /// The scene changes and refused scene changes the context has confirmed.
    pub(crate) seen: (u64, u64),
}

/// The way from the tick thread to the main thread, for the steps only the context does.
pub(crate) trait Hop {
    /// Has the main thread run `step` with `world` as the context's world, and gives the world
    /// back with what the step tells.
    fn hop(&mut self, world: World, step: Step, hopped: &mut Hopped) -> World;

    /// Whether the main thread aborted the batch, so no further ticks should run.
    fn aborted(&self) -> bool {
        false
    }
}

impl Away {
    /// Takes `cx`'s world for a batch of ticks on the tick thread, leaving `shown` in its place,
    /// with what the batch takes of the context.
    pub(crate) fn lend(&mut self, cx: &mut Context, shown: World) {
        let world = mem::replace(&mut cx.world, shown);
        self.world = Some(world);
        cx.run.lent = true;
        mem::swap(&mut self.input, &mut cx.player.queued);
        self.preparing = !cx.scene.cells.preparing.idle();
        self.seen = (cx.scene.changes_seen, cx.scene.refused_seen);
        cx.script.mods.lend_deadlines(&mut self.deadlines);
    }

    /// The world, as lent.
    pub(crate) fn world(&self) -> &World {
        self.world
            .as_ref()
            .expect("the world is back from the main thread")
    }

    fn world_mut(&mut self) -> &mut World {
        self.world
            .as_mut()
            .expect("the world is back from the main thread")
    }

    /// Takes back the world lent, giving `cx` the world, with what the batch left for frames.
    /// Returns what was in the world's place.
    pub(crate) fn give_back(&mut self, cx: &mut Context) -> World {
        let world = self.world.take().expect("a world is lent");
        let shown = mem::replace(&mut cx.world, world);
        cx.run.lent = false;
        // What players did while the batch ran stays queued after what the batch didn't take.
        self.input.append(&mut cx.player.queued);
        mem::swap(&mut self.input, &mut cx.player.queued);
        mem::swap(&mut self.past, &mut cx.drawing.past);
        cx.drawing.tick_started = self.tick_started;
        cx.share_assets();
        // What the batch's ticks queued for the main thread, drained at each tick's end so a
        // later tick's `step_rewind` neither drops nor snapshots them.
        self.audio
            .flush(cx, |cx| cx.output.audio.play_queued(&mut cx.world));
        self.asks.flush(cx, Context::follow_asks);
        self.rumbles.flush(cx, Context::rumble_queued);
        self.ui.flush(cx, Context::set_queued_ui);
        // Follow the world's time scale and flush anything left in `world` when no tick drained it.
        cx.play_queued();
        cx.rumble_queued();
        cx.set_queued_ui();
        shown
    }

    /// Drains the tick's queued sounds, asks and rumbles out of the lent world into the batch.
    fn drain_queued(&mut self) {
        let world = self
            .world
            .as_mut()
            .expect("the world is back from the main thread");
        self.audio.drain(world);
        self.asks.drain(world);
        self.rumbles.drain(world);
    }

    /// Drains the tick's queued UI sets and reads out of the lent world into the batch.
    fn drain_ui(&mut self) {
        let world = self
            .world
            .as_mut()
            .expect("the world is back from the main thread");
        self.ui.drain(world);
    }

    /// Hands `step` to the main thread through `hop`.
    fn hop(&mut self, hop: &mut dyn Hop, step: Step) -> Hopped {
        let mut hopped = Hopped::default();
        let world = self
            .world
            .take()
            .expect("the world is back from the main thread");
        self.world = Some(hop.hop(world, step, &mut hopped));
        self.preparing = hopped.preparing;
        self.seen = hopped.seen;
        hopped
    }
}

impl Here<'_> {
    /// The world the tick changes.
    pub(crate) fn world(&mut self) -> &mut World {
        match self {
            Here::Main(cx) => &mut cx.world,
            Here::Away(away, _) => away.world_mut(),
        }
    }

    /// The run's context, for what only a session's ticks do.
    ///
    /// # Panics
    ///
    /// - On the tick thread, where no session's tick runs.
    pub(crate) fn cx(&mut self) -> &mut Context {
        match self {
            Here::Main(cx) => cx,
            Here::Away(..) => unreachable!("a session's ticks run on the main thread"),
        }
    }

    /// Takes what players did since the last tick.
    pub(crate) fn take_input(&mut self) -> Vec<PlayerInput> {
        match self {
            Here::Main(cx) => mem::take(&mut cx.player.queued),
            Here::Away(away, _) => mem::take(&mut away.input),
        }
    }

    /// Gives back the list [`take_input`](Self::take_input) took, emptied, for its memory.
    pub(crate) fn put_input(&mut self, input: Vec<PlayerInput>) {
        match self {
            Here::Main(cx) => cx.player.queued = input,
            Here::Away(away, _) => away.input = input,
        }
    }

    /// Copies where the world's entities are as a tick starts ([`Context::capture`]).
    pub(crate) fn capture(&mut self, between: bool) {
        match self {
            Here::Main(cx) => cx.capture(between),
            Here::Away(away, _) => {
                let world = away.world.as_mut().expect("the world is back");
                if between {
                    away.past.capture(world);
                } else {
                    away.past.pass(world);
                }
                away.tick_started = world.change_tick();
            }
        }
    }

    /// Whether the cells the tick brings in are prepared ([`Context::cells_ready`]).
    pub(crate) fn cells_ready(&mut self) -> bool {
        match self {
            Here::Main(cx) => cx.cells_ready(),
            Here::Away(away, hop) => {
                if away.preparing || coming(away.world()) {
                    away.hop(*hop, Step::CellsReady).ready
                } else {
                    true
                }
            }
        }
    }

    /// Drops what a layer asked of the world outside a tick
    /// ([`Context::drop_untimely_scene`]).
    pub(crate) fn drop_untimely_scene(&mut self) {
        super::world::drop_untimely_scene(self.world());
    }

    /// Takes the world's scene changes as final ([`Context::confirm_scene`]).
    pub(crate) fn confirm_scene(&mut self) {
        match self {
            Here::Main(cx) => cx.confirm_scene(),
            Here::Away(away, hop) => {
                let world = away.world();
                if (world.scene_changes(), world.scenes_refused()) != away.seen {
                    away.hop(*hop, Step::ConfirmScene);
                }
            }
        }
    }

    /// Applies what ended sessions' ticks asked ([`Context::settle_asks`]).
    pub(crate) fn settle_asks(&mut self) {
        match self {
            Here::Main(cx) => cx.settle_asks(|_| true, None),
            // Only a session's ticks leave asks unsettled, and they run on the main thread.
            Here::Away(..) => {}
        }
    }

    /// Brings in the cells coming ([`Context::enter_coming`]), and has `recorder` note them.
    pub(crate) fn enter_coming(&mut self, recorder: &mut Option<Recorder>) {
        let hopped;
        let came = match self {
            Here::Main(cx) => {
                cx.enter_coming();
                &cx.scene.cells.came
            }
            Here::Away(away, hop) => {
                if !coming(away.world()) {
                    return;
                }
                hopped = away.hop(*hop, Step::EnterComing);
                &hopped.came
            }
        };
        if let Some(recorder) = recorder.as_mut() {
            for &(cell, digest) in came {
                recorder.cell_came(cell, digest);
            }
        }
    }

    /// Rebuilds live cell asset refcounts after [`step_rewind`](crate::step_rewind) restored a
    /// past world ([`Context::resync_cell_assets`]).
    pub(crate) fn resync_cell_assets(&mut self) {
        match self {
            Here::Main(cx) => cx.resync_cell_assets(),
            Here::Away(away, hop) => {
                away.hop(*hop, Step::ResyncCellAssets);
            }
        }
    }

    /// Has the world's cells come and go ([`Context::stream_cells`]).
    pub(crate) fn stream_cells(&mut self) {
        match self {
            Here::Main(cx) => cx.stream_cells(),
            Here::Away(away, hop) => {
                if away.world().world_cells().is_some() {
                    away.hop(*hop, Step::StreamCells);
                }
            }
        }
    }

    /// Applies the world's deferred edits, then the scene a layer's tick asked for
    /// ([`Context::change_asked_scene`]).
    pub(crate) fn change_asked_scene(&mut self) {
        match self {
            Here::Main(cx) => cx.change_asked_scene(),
            Here::Away(away, hop) => {
                away.world_mut().apply_deferred();
                if away.world().asks_scene() {
                    away.hop(*hop, Step::ChangeAskedScene);
                }
            }
        }
    }

    /// Has the world share the context's assets again ([`Context::share_assets`]).
    pub(crate) fn share_assets(&mut self) {
        match self {
            Here::Main(cx) => cx.share_assets(),
            // Only the main thread adds assets. A step there shares them as it ends, and so does
            // the batch's end.
            Here::Away(..) => {}
        }
    }

    /// Plays the sounds and starts the rumbles the tick queued, and follows what it asked
    /// ([`Context::play_queued`], [`Context::rumble_queued`]).
    pub(crate) fn play_queued(&mut self) {
        match self {
            Here::Main(cx) => {
                cx.play_queued();
                cx.rumble_queued();
            }
            // Drained at each tick's end so a later tick's `step_rewind` neither drops nor
            // snapshots them; `Away::give_back` plays them on the main thread.
            Here::Away(away, _) => away.drain_queued(),
        }
    }

    /// Applies what the tick set of UIs ([`Context::set_queued_ui`]).
    pub(crate) fn set_queued_ui(&mut self) {
        match self {
            Here::Main(cx) => cx.set_queued_ui(),
            // Drained at each tick's end so a later tick's `step_rewind` neither drops nor
            // snapshots them; `Away::give_back` applies them on the main thread.
            Here::Away(away, _) => away.drain_ui(),
        }
    }

    /// Ends the run with an error already logged, like [`Context::fail`].
    pub(crate) fn fail_run(&mut self) {
        match self {
            Here::Main(cx) => cx.end_failed(),
            Here::Away(away, hop) => {
                away.hop(*hop, Step::Fail);
            }
        }
    }

    /// The names of the mods the tick turned off ([`RunMods::take_off`]).
    ///
    /// [`RunMods::take_off`]: crate::luau::RunMods::take_off
    pub(crate) fn take_off(&mut self) -> Vec<String> {
        match self {
            Here::Main(cx) => cx.script.mods.take_off(),
            Here::Away(away, _) => away.deadlines.take_off(),
        }
    }

    /// Whether a mod of the run is off ([`RunMods::any_off`]).
    ///
    /// [`RunMods::any_off`]: crate::luau::RunMods::any_off
    pub(crate) fn any_off(&mut self) -> bool {
        match self {
            Here::Main(cx) => cx.script.mods.any_off(),
            Here::Away(away, _) => away.deadlines.any_off(),
        }
    }
}

/// Runs `step` on the main thread, in `cx`, telling `hopped` what the tick thread needs back.
pub(crate) fn run_step(cx: &mut Context, step: Step, hopped: &mut Hopped) {
    match step {
        Step::CellsReady => hopped.ready = cx.cells_ready(),
        Step::ConfirmScene => cx.confirm_scene(),
        Step::EnterComing => {
            cx.enter_coming();
            hopped.came.clone_from(&cx.scene.cells.came);
        }
        Step::ResyncCellAssets => cx.resync_cell_assets(),
        Step::StreamCells => cx.stream_cells(),
        Step::ChangeAskedScene => cx.change_asked_scene(),
        Step::Fail => cx.end_failed(),
    }
    cx.share_assets();
    hopped.preparing = !cx.scene.cells.preparing.idle();
    hopped.seen = (cx.scene.changes_seen, cx.scene.refused_seen);
}

/// Whether cells are coming into `world` as the next tick starts.
fn coming(world: &World) -> bool {
    (world.resource::<CellState>()).is_some_and(|state| !state.coming.is_empty())
}
