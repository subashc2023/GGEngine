//! A frame's batches: the runs of commands a queue records between waits.
//!
//! A batch runs from a wait for the other queue to a point the other queue waits for. Passes run on
//! the graphics queue. On a device that has a compute queue, passes added to run on it run there.
//!
//! Each queue has a timeline of its own, and each of its batches signals that timeline as it ends.
//! A batch waits on the other queue's timeline before it begins if its first pass uses a buffer
//! the other queue used last:
//!
//! - A queue reads what the other queue wrote only once the write is done.
//! - A queue writes what the other queue read or wrote only once that use is done.
//!
//! A frame plans its batches as it begins, so recording fails nothing. The plan comes from the
//! graph's passes and from what earlier frames left of each buffer. The frame submits its batches
//! in planning order, and that order puts each batch after the batches it waits for.
//!
//! A batch waits only where it hasn't already waited for as much. A semaphore's wait covers all the
//! other queue did before the signal, and all its own queue does after the wait. What a frame
//! records outside its passes goes in the graphics queue's first batch. That batch ends before the
//! first compute-queue pass, so it may be waited for alone. The frame's timeline is signaled after
//! the graphics queue's last batch. That batch follows all the compute queue ran, so a frame that
//! is done is done on both queues.

use super::graph::{Graph, PassId, Queue};

/// How far each queue's timeline is planned, and how far each queue has waited for the other's.
///
/// Both are indexed by [`Queue::index`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Timelines {
    /// The value of each queue's last batch.
    pub(crate) made: [u64; 2],
    /// The highest value of the other queue's timeline each has waited for.
    pub(crate) waited: [u64; 2],
}

/// What a buffer's next use waits for.
///
/// It holds the queue and batch of the buffer's last write, and each queue's last batch that read
/// the buffer since.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Crossing {
    written: Option<(Queue, u64)>,
    read: [u64; 2],
}

impl Crossing {
    /// The value of the other queue's timeline that a use on `queue` waits for, 0 for none.
    ///
    /// A use waits for the buffer's last write if the other queue made it. A write also waits for
    /// the other queue's reads since.
    fn wait(&self, queue: Queue, writes: bool) -> u64 {
        let other = queue.other();
        let written = match self.written {
            Some((by, value)) if by == other => value,
            _ => 0,
        };
        let read = if writes { self.read[other.index()] } else { 0 };
        written.max(read)
    }

    /// Notes a use on `queue`, in its batch of value `value`.
    fn record(&mut self, queue: Queue, writes: bool, value: u64) {
        if writes {
            *self = Self {
                written: Some((queue, value)),
                read: [0; 2],
            };
        } else {
            self.read[queue.index()] = value;
        }
    }
}

/// What frames wrote outside their passes, kept across frames for the compute queue to wait for.
///
/// A frame's buffer writes and the buffers it takes over from the transfer queue reach its first
/// graphics batch. Only that frame's first compute-queue batch would wait for them. A later frame's
/// compute-queue pass may read them too, such as a mesh table written by a frame without one. So
/// the first compute-queue batch of each frame waits for what no compute-queue batch waited for
/// yet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Written {
    /// The graphics timeline's value of the latest first batch that wrote buffers, 0 for none.
    graphics: u64,
    /// The latest transfer submission a frame took buffers or textures over from, 0 for none.
    transfers: u64,
    /// The latest transfer submission a compute-queue batch waited for.
    transfers_waited: u64,
}

impl Written {
    /// Notes a frame whose first batch (or a graphics build batch), of value `first`, wrote
    /// buffers or acceleration structures if `wrote`, and that takes over from transfer submission
    /// `transfer` (0 for none).
    pub(crate) fn frame(&mut self, wrote: bool, first: u64, transfer: u64) {
        if wrote {
            self.graphics = self.graphics.max(first);
        }
        self.transfers = self.transfers.max(transfer);
    }

    /// What a frame's first compute-queue batch waits for beyond its plan: the graphics timeline's
    /// value and the transfer timeline's, each 0 for none.
    ///
    /// `waited_before` is how far the compute queue had waited on the graphics timeline before the
    /// frame began, and `first_waits` is what the first compute-queue batch already waits for in
    /// its plan. Updates `timelines` so later frames know the compute queue waited at least as far
    /// as the returned graphics wait.
    pub(crate) fn compute_waits(
        &mut self,
        waited_before: u64,
        first_waits: u64,
        timelines: &mut Timelines,
    ) -> (u64, u64) {
        let already = waited_before.max(first_waits);
        let graphics = if self.graphics > already {
            let waited = &mut timelines.waited[Queue::Compute.index()];
            *waited = (*waited).max(self.graphics);
            self.graphics
        } else {
            0
        };
        let transfers = if self.transfers > self.transfers_waited {
            self.transfers_waited = self.transfers;
            self.transfers
        } else {
            0
        };
        (graphics, transfers)
    }
}

/// A planned batch.
///
/// It holds its queue, its value on that queue's timeline, and the value of the other queue's
/// timeline it waits for first, 0 for none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Batch {
    pub(crate) queue: Queue,
    pub(crate) value: u64,
    pub(crate) waits: u64,
}

/// A frame's plan: its batches, each pass's batch, and what the frame leaves of each buffer and the
/// timelines.
///
/// The batches are in planning order, and the first is the graphics queue's. A plan is kept between
/// frames, so a frame that plans no more than the last allocates nothing.
#[derive(Default)]
pub(crate) struct Plan {
    pub(crate) batches: Vec<Batch>,
    /// Each pass's index in `batches`.
    pub(crate) of_pass: Vec<usize>,
    /// Each of the graph's buffers' crossing, as the frame leaves it.
    pub(crate) crossings: Vec<Crossing>,
    /// The timelines, as the frame leaves them.
    pub(crate) timelines: Timelines,
    /// How far the compute queue had waited on the graphics timeline before this frame began.
    pub(crate) compute_waited_before: u64,
    /// The latest graphics timeline value that ran a [`super::graph::PassKind::Build`] pass in
    /// this frame, or 0.
    pub(crate) last_build: u64,
}

impl Plan {
    /// Plans the batches of a frame of `graph`'s passes.
    ///
    /// `timelines` is how earlier frames left the timelines. `crossing` gives how they left each
    /// buffer, by index. Uses the compute queue if `computes`, else only the graphics queue.
    pub(crate) fn make(
        &mut self,
        graph: &Graph,
        computes: bool,
        crossing: impl Fn(usize) -> Crossing,
        timelines: Timelines,
    ) {
        self.batches.clear();
        self.of_pass.clear();
        self.crossings.clear();
        (self.crossings).extend((0..graph.buffers.len()).map(crossing));
        self.compute_waited_before = timelines.waited[Queue::Compute.index()];
        self.last_build = 0;
        self.timelines = timelines;
        let queue_of = |queue| if computes { queue } else { Queue::Graphics };
        let mut open = [Some(self.begin(Queue::Graphics, 0)), None];
        if (graph.passes.iter()).any(|pass| queue_of(pass.queue) == Queue::Compute) {
            open[Queue::Graphics.index()] = None;
        }
        for (i, pass) in graph.passes.iter().enumerate() {
            let queue = queue_of(pass.queue);
            let (own, other) = (queue.index(), queue.other().index());
            #[cfg(target_os = "macos")]
            if graph.after_metal == Some(i) {
                assert_eq!(queue, Queue::Graphics);
                open[own] = None;
            }
            let uses = graph.buffer_uses(PassId(i as u32));
            let mut wait = (uses.iter())
                .map(|&(buffer, use_)| self.crossings[buffer.0 as usize].wait(queue, use_.writes()))
                .max()
                .unwrap_or(0);
            if queue == Queue::Compute {
                wait = wait.max(self.last_build);
            }
            if wait > self.timelines.waited[own] {
                // The other queue's open batch ends here if this wait is for that batch.
                if open[other].is_some_and(|batch| self.batches[batch].value == wait) {
                    open[other] = None;
                }
                open[own] = Some(self.begin(queue, wait));
            }
            let batch = *open[own].get_or_insert_with(|| self.begin(queue, 0));
            let value = self.batches[batch].value;
            for &(buffer, use_) in uses {
                self.crossings[buffer.0 as usize].record(queue, use_.writes(), value);
            }
            if matches!(pass.kind, super::graph::PassKind::Build) {
                self.last_build = value;
            }
            self.of_pass.push(batch);
        }
        let computed = self.timelines.made[Queue::Compute.index()];
        if computed > self.timelines.waited[Queue::Graphics.index()] {
            self.begin(Queue::Graphics, computed);
        }
    }

    /// Plans a batch on `queue` and returns its index.
    ///
    /// The batch first waits for `waits` of the other queue's timeline.
    fn begin(&mut self, queue: Queue, waits: u64) -> usize {
        let own = queue.index();
        self.timelines.made[own] += 1;
        let waited = &mut self.timelines.waited[own];
        *waited = (*waited).max(waits);
        self.batches.push(Batch {
            queue,
            value: self.timelines.made[own],
            waits,
        });
        self.batches.len() - 1
    }

    /// The last of the graphics queue's batches, which the frame's timeline is signaled after.
    pub(crate) fn last_graphics(&self) -> usize {
        (self.batches.iter())
            .rposition(|batch| batch.queue == Queue::Graphics)
            .expect("a frame's first batch is the graphics queue's")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::graph::BufferId;
    use gg_core::label;

    const G: Queue = Queue::Graphics;
    const C: Queue = Queue::Compute;

    /// A frame that writes buffers outside its passes, or takes copies over, with no compute-queue
    /// pass has the next frame's first compute-queue batch wait for that write and those copies.
    /// Once waited for, they're waited for no more.
    #[test]
    fn a_later_frames_compute_queue_waits_for_writes_no_compute_batch_waited_for() {
        let mut written = Written::default();
        let mut timelines = Timelines::default();
        // Frame 1 writes the mesh table in its batch 1 and takes copies 3; it plans no compute.
        written.frame(true, 1, 3);
        // Frame 2 writes nothing and computes.
        written.frame(false, 2, 0);
        assert_eq!(written.compute_waits(0, 0, &mut timelines), (1, 3));
        assert_eq!(timelines.waited[C.index()], 1);
        // Frame 3 writes nothing new.
        written.frame(false, 4, 0);
        let waited = timelines.waited[C.index()];
        assert_eq!(written.compute_waits(waited, 0, &mut timelines), (0, 0));
        // A compute batch that waited for more already covers a later write.
        written.frame(true, 5, 0);
        timelines.waited[C.index()] = 6;
        assert_eq!(written.compute_waits(1, 6, &mut timelines), (0, 0));
        written.frame(true, 7, 4);
        let waited = timelines.waited[C.index()];
        assert_eq!(written.compute_waits(waited, 0, &mut timelines), (7, 4));
        assert_eq!(timelines.waited[C.index()], 7);
    }

    /// A frame's first compute-queue batch still waits for batch 0's writes when a later compute
    /// batch in the same frame waits on a later graphics batch.
    #[test]
    fn first_compute_batch_waits_for_writes_even_when_a_later_compute_batch_waits_on_graphics() {
        let mut graph = Graph::default();
        let kept = graph.buffer("kept", 64);
        let data = graph.buffer("data", 64);
        // Pass 0: first compute batch. Pass 1: graphics writes `data`. Pass 2: later compute batch
        // waits on pass 1's graphics batch. Pass 3: graphics reads `kept`, giving frame 2's first
        // compute batch a non-zero planned wait still below frame 2's batch 0.
        (graph.compute(label!("first")).on_compute_queue())
            .write_buffer(kept)
            .add();
        graph.compute(label!("write")).write_buffer(data).add();
        (graph.compute(label!("second")).on_compute_queue())
            .read_buffer(data)
            .add();
        graph.compute(label!("read")).read_buffer(kept).add();

        let mut timelines = Timelines::default();
        let mut written = Written::default();

        // Frame 1: batch 0 (G, 1) writes buffers, batch 1 (C, 1) has waits = 0 < 1, batch 2 is
        // (G, 2), and batch 3 (C, 2) waits on G1 = 2 > 1.
        let first = plan(&graph, true, &[], timelines);
        assert_eq!(
            first.batches,
            [
                batch(G, 1, 0),
                batch(C, 1, 0),
                batch(G, 2, 0),
                batch(C, 2, 2),
                batch(G, 3, 1),
                batch(G, 4, 2),
            ]
        );
        assert_eq!(first.compute_waited_before, 0);
        // `Frames::begin` advances `timelines` to `plan.timelines` before recording.
        timelines = first.timelines;
        assert_eq!(timelines.waited[C.index()], 2);
        written.frame(true, first.batches[0].value, 0);
        let first_compute = (first.batches.iter())
            .position(|batch| batch.queue == C)
            .expect("a compute batch");
        assert_eq!(first_compute, 1);
        let (graphics, copies) = written.compute_waits(
            first.compute_waited_before,
            first.batches[first_compute].waits,
            &mut timelines,
        );
        assert_eq!((graphics, copies), (1, 0));
        assert_eq!(first.batches[first_compute].waits.max(graphics), 1);
        // Preserves the frame's highest compute wait (2) for later frames.
        assert_eq!(timelines.waited[C.index()], 2);

        // Frame 2: batch 0 (G, 5) writes buffers, first compute batch has non-zero waits = 3 < 5,
        // and later compute batch waits on G1 = 6 > 5.
        let second = plan(&graph, true, &first.crossings, timelines);
        assert_eq!(
            second.batches,
            [
                batch(G, 5, 0),
                batch(C, 3, 3),
                batch(G, 6, 0),
                batch(C, 4, 6),
                batch(G, 7, 3),
                batch(G, 8, 4),
            ]
        );
        assert_eq!(second.compute_waited_before, 2);
        timelines = second.timelines;
        assert_eq!(timelines.waited[C.index()], 6);
        written.frame(true, second.batches[0].value, 0);
        let second_first = (second.batches.iter())
            .position(|batch| batch.queue == C)
            .expect("a compute batch");
        let (graphics, copies) = written.compute_waits(
            second.compute_waited_before,
            second.batches[second_first].waits,
            &mut timelines,
        );
        assert_eq!((graphics, copies), (5, 0));
        assert_eq!(second.batches[second_first].waits.max(graphics), 5);
        assert_eq!(timelines.waited[C.index()], 6);

        // Frame 3: writes nothing outside passes; `compute_waited_before` (6) covers G0 = 5.
        let third = plan(&graph, true, &second.crossings, timelines);
        assert_eq!(third.compute_waited_before, 6);
        timelines = third.timelines;
        written.frame(false, third.batches[0].value, 0);
        let third_first = (third.batches.iter())
            .position(|batch| batch.queue == C)
            .expect("a compute batch");
        assert_eq!(
            written.compute_waits(
                third.compute_waited_before,
                third.batches[third_first].waits,
                &mut timelines,
            ),
            (0, 0)
        );
    }

    fn batch(queue: Queue, value: u64, waits: u64) -> Batch {
        Batch {
            queue,
            value,
            waits,
        }
    }

    /// Builds a frame like the renderer's.
    ///
    /// A compute-queue pass writes a buffer beside graphics passes. Then a graphics pass reads the
    /// buffer, and one more pass follows.
    fn frame(graph: &mut Graph) -> BufferId {
        graph.clear();
        let shadows = graph.buffer("shadows", 64);
        let clusters = graph.buffer("clusters", 64);
        graph.compute(label!("cull")).write_buffer(shadows).add();
        let target = graph.target(0);
        (graph.render(label!("shadow")).clear(target, [0.0; 4]))
            .read_buffer(shadows)
            .add();
        (graph.compute(label!("clusters")).on_compute_queue())
            .write_buffer(clusters)
            .add();
        (graph.render(label!("view")).keep(target))
            .read_buffer(clusters)
            .add();
        graph.render(label!("ui")).keep(target).add();
        clusters
    }

    fn plan(graph: &Graph, computes: bool, crossings: &[Crossing], timelines: Timelines) -> Plan {
        let mut plan = Plan::default();
        let crossing = |i: usize| crossings.get(i).copied().unwrap_or_default();
        plan.make(graph, computes, crossing, timelines);
        plan
    }

    #[test]
    fn a_frame_without_a_compute_queue_is_one_batch() {
        let mut graph = Graph::default();
        frame(&mut graph);
        let plan = plan(&graph, false, &[], Timelines::default());
        assert_eq!(plan.batches, [batch(G, 1, 0)]);
        assert_eq!(plan.of_pass, [0; 5]);
        assert_eq!(plan.last_graphics(), 0);
    }

    /// The graphics queue's first batch ends before the passes. The compute pass's batch begins
    /// without waiting for the graphics passes before it. The graphics pass that reads what the
    /// compute pass wrote begins the frame's last batch, and that batch waits for the compute pass.
    #[test]
    fn a_compute_pass_runs_beside_the_graphics_passes_before_what_takes_its_buffer() {
        let mut graph = Graph::default();
        let clusters = frame(&mut graph);
        let first = plan(&graph, true, &[], Timelines::default());
        assert_eq!(
            first.batches,
            [
                batch(G, 1, 0),
                batch(G, 2, 0),
                batch(C, 1, 0),
                batch(G, 3, 1)
            ]
        );
        assert_eq!(first.of_pass, [1, 1, 2, 3, 3]);
        assert_eq!(first.last_graphics(), 3);
        assert_eq!(
            first.timelines,
            Timelines {
                made: [3, 1],
                waited: [1, 0],
            }
        );
        // The next frame's compute pass writes what the last frame's view read. So it waits for
        // the graphics queue's last batch, and all the next frame's own batches follow that batch.
        let crossings = first.crossings.clone();
        let next = plan(&graph, true, &crossings, first.timelines);
        assert_eq!(
            next.batches,
            [
                batch(G, 4, 0),
                batch(G, 5, 0),
                batch(C, 2, 3),
                batch(G, 6, 2)
            ]
        );
        assert_eq!(
            next.crossings[clusters.0 as usize],
            Crossing {
                written: Some((C, 2)),
                read: [6, 0],
            }
        );
    }

    /// A graphics batch at the frame's end waits for the compute work nothing else waited for.
    ///
    /// So the frame's timeline follows all the frame ran. A compute-queue pass that reads what a
    /// graphics pass wrote waits for that pass, and the graphics batch ends there.
    #[test]
    fn the_frame_ends_after_all_the_compute_queue_ran() {
        let mut graph = Graph::default();
        let data = graph.buffer("data", 64);
        let target = graph.target(0);
        graph.compute(label!("write")).write_buffer(data).add();
        graph.render(label!("draw")).clear(target, [0.0; 4]).add();
        (graph.compute(label!("read")).on_compute_queue())
            .read_buffer(data)
            .add();
        graph.render(label!("more")).keep(target).add();
        let plan = plan(&graph, true, &[], Timelines::default());
        assert_eq!(
            plan.batches,
            [
                batch(G, 1, 0),
                batch(G, 2, 0),
                batch(C, 1, 2),
                batch(G, 3, 0),
                batch(G, 4, 1)
            ]
        );
        assert_eq!(plan.of_pass, [1, 1, 2, 3]);
        assert_eq!(plan.last_graphics(), 4);
    }

    /// A write waits for the other queue's reads since the last write, not only for the write.
    ///
    /// A queue doesn't wait again for what it has already waited for.
    #[test]
    fn a_write_waits_for_the_reads_on_the_other_queue_and_waits_arent_repeated() {
        let mut crossing = Crossing::default();
        crossing.record(C, true, 4);
        assert_eq!(crossing.wait(G, false), 4, "a read after the other's write");
        assert_eq!(crossing.wait(C, true), 0, "its own queue's write");
        crossing.record(G, false, 7);
        assert_eq!(crossing.wait(C, false), 0, "reads don't wait for reads");
        assert_eq!(crossing.wait(C, true), 7, "a write after the other's read");

        let mut graph = Graph::default();
        let (a, b) = (graph.buffer("a", 4), graph.buffer("b", 4));
        graph
            .compute(label!("both"))
            .write_buffer(a)
            .write_buffer(b)
            .add();
        for buffer in [a, b] {
            (graph.compute(label!("read")).on_compute_queue())
                .read_buffer(buffer)
                .add();
        }
        let plan = plan(&graph, true, &[], Timelines::default());
        // The second read waits for no more than the first.
        assert_eq!(
            plan.batches,
            [
                batch(G, 1, 0),
                batch(G, 2, 0),
                batch(C, 1, 2),
                batch(G, 3, 1)
            ]
        );
        assert_eq!(plan.of_pass, [1, 2, 2]);
    }

    /// A compute-queue pass after a build pass waits for the build pass's graphics batch, and the
    /// plan records that batch's timeline value for later frames' compute-queue waits.
    #[test]
    fn compute_queue_pass_waits_for_a_build_pass() {
        let mut graph = Graph::default();
        graph.build(label!("build accel")).add();
        graph.compute(label!("trace")).on_compute_queue().add();
        let plan = plan(&graph, true, &[], Timelines::default());
        assert_eq!(
            plan.batches,
            [
                batch(G, 1, 0),
                batch(G, 2, 0),
                batch(C, 1, 2),
                batch(G, 3, 1),
            ]
        );
        assert_eq!(plan.of_pass, [1, 2]);
        assert_eq!(plan.last_build, 2);
    }

    /// A compute-queue pass planned before a graphics pass that waits on it and runs a build pass
    /// must not be made to wait on that later build batch, while the next frame's compute-queue
    /// batch waits for the build batch.
    #[test]
    fn compute_before_build_does_not_cycle_first_compute() {
        let mut graph = Graph::default();
        let buf = graph.buffer("culled", 64);
        graph
            .compute(label!("cull"))
            .on_compute_queue()
            .write_buffer(buf)
            .add();
        graph.compute(label!("draw ids")).read_buffer(buf).add();
        graph.build(label!("build accel")).add();
        let mut written = Written::default();
        let mut timelines = Timelines::default();
        let frame1 = plan(&graph, true, &[], timelines);
        assert_eq!(
            frame1.batches,
            [batch(G, 1, 0), batch(C, 1, 0), batch(G, 2, 1)]
        );
        assert_eq!(frame1.last_build, 2);
        // First compute batch in frame 1 sees only frame 1's batch 0 writes (not batch 2's build).
        written.frame(true, frame1.batches[0].value, 0);
        timelines = frame1.timelines;
        assert_eq!(
            written.compute_waits(
                frame1.compute_waited_before,
                frame1.batches[1].waits,
                &mut timelines
            ),
            (1, 0)
        );
        // Recording `last_build` after the frame makes frame 2's first compute batch wait for 2.
        written.frame(true, frame1.last_build, 0);
        let frame2 = plan(&graph, true, &[], timelines);
        timelines = frame2.timelines;
        assert_eq!(
            written.compute_waits(
                frame2.compute_waited_before,
                frame2.batches[1].waits,
                &mut timelines
            ),
            (2, 0)
        );
    }
}
