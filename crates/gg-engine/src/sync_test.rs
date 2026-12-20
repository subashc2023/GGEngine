//! The SyncTest (`--sync-test`) runs each tick again on a copy of the world, then checks the copy
//! against the world.
//!
//! The copy is taken as the tick started, and the rerun applies the commands the layers' ticks
//! applied. Rollback needs ticks to rerun like that, because it reruns ticks from a snapshot.
//!
//! A tick may depend on more than the world, its commands and what its layer set up: layer state
//! kept between ticks, something a world copy doesn't hold. Such a tick is named where the copy and
//! the world part. The stack runs the SyncTest at each tick, replayed ticks included. A tick's logs
//! repeat on the second run.

use gg_core::{Error, Result};

use crate::codes;
use crate::layer::Commands;
use crate::recording::text;
use crate::reflect::Value;
use crate::{Tick, World};

/// What a SyncTest keeps of a tick between its run and its rerun.
#[derive(Default)]
pub(crate) struct SyncTest {
    /// The world as the tick started, in the previous copy's memory. The tick reruns on it.
    world: World,
    /// The commands each layer's tick applied, as values, with the layer's index from the bottom.
    commands: Vec<(usize, Value)>,
    /// The first applied command that its queue wouldn't queue again, such as one holding
    /// something opaque. It stops the rerun.
    refused: Option<Error>,
    /// How many reruns left the copy as the world.
    matched: u64,
}

impl SyncTest {
    pub(crate) fn take(&mut self, world: &World) {
        self.world.clone_from(world);
        self.commands.clear();
    }

    /// Keeps the commands that `queue` holds as its tick is about to apply them in `world`.
    ///
    /// `queue` is layer `layer` from the bottom, of type `name`. The first command that its
    /// [`check`](Commands::check) rejects stops the rerun ([`refused`](Self::refused)).
    pub(crate) fn queued(&mut self, layer: usize, name: &str, queue: &dyn Commands, world: &World) {
        for i in 0..queue.len() {
            let value = queue.value(i);
            if self.refused.is_none()
                && let Err(error) = queue.check(&value)
            {
                let mut command = String::new();
                text::write(&mut command, &value, world);
                let message = format!(
                    "layer {layer}, {name}, queued `{command}`, which it wouldn't queue again, so \
                     that its tick can't run again, as rollback would run it: {error}"
                );
                self.refused = Some(Error::new(codes::SYNC_TEST_BAD_COMMAND, message));
            }
            self.commands.push((layer, value));
        }
    }

    /// Fails with `sync_test.bad_command` if [`queued`](Self::queued) met a command that its queue
    /// wouldn't requeue. The error names the layer, the command and why.
    pub(crate) fn refused(&mut self) -> Result<()> {
        self.refused.take().map_or(Ok(()), Err)
    }

    /// Empties `queue` (layer `layer` from the bottom) and requeues its tick's applied commands.
    ///
    /// # Panics
    ///
    /// If the queue refuses a command its [`check`](Commands::check) took.
    pub(crate) fn give_back(&self, layer: usize, queue: &mut dyn Commands) {
        queue.clear();
        let commands = self.commands.iter().filter(|(at, _)| *at == layer);
        for (_, value) in commands {
            let pushed = queue.push(value);
            pushed.expect("a queue queues a command its check takes");
        }
    }

    pub(crate) fn world_mut(&mut self) -> &mut World {
        &mut self.world
    }

    /// Checks by hash that `tick`, rerun on the copy, left the copy as it left `world`.
    ///
    /// Fails with `sync_test.diverged` if not. The error names the first differing entity and
    /// field ([`World::difference`]) with each value. If the two hold the same, it says their
    /// layouts part.
    pub(crate) fn compare(&mut self, tick: Tick, world: &World) -> Result<()> {
        if world.hash() == self.world.hash() {
            crate::rewind::release(&mut self.world);
            self.matched += 1;
            return Ok(());
        }
        let tick = tick.number;
        let parted = match world.difference(&self.world) {
            Some(difference) => {
                let written = difference.written(world, &self.world);
                let (at, ours, theirs) = (&written.at, &written.ours, &written.theirs);
                format!("first differ at {at}: the world's {ours}, the copy's {theirs}")
            }
            None => "hold the same, so their layouts part, where they hold their entities or \
                     their streams of IDs"
                .to_owned(),
        };
        let message = format!(
            "after tick {tick}, the world and a copy of it taken as the tick started, the tick run \
             again on it, {parted}: so the tick goes by something a copy of the world doesn't \
             hold, as what a layer keeps from one tick to the next"
        );
        Err(Error::new(codes::SYNC_TEST_DIVERGED, message))
    }

    pub(crate) fn matched(&self) -> u64 {
        self.matched
    }

    /// Drops the world copy and queued commands kept from the last tick, for a restart in place.
    ///
    /// Any component or resource of the old code goes before the patch loads, while the SyncTest
    /// stays for the restarted run.
    #[cfg(feature = "dev")]
    pub(crate) fn tear_down(&mut self) {
        self.world = World::default();
        self.commands.clear();
        self.refused = None;
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, mem};

    use super::*;
    use crate::dirs::tests::Scratch;
    use crate::layer::{Context, Layer, Stack};
    use crate::reflect::Reflect;
    use crate::reflect::fixtures::Handle;
    use crate::testing::logged;
    use crate::{Component, Entity, Place, Sound, Transform, WorldAudio, WorldInput, audio};
    use crate::{Ticker, Ticks};

    /// Moves the entity along x by this far.
    #[derive(Reflect)]
    struct Push(Entity, f32);

    /// Applies its pushes each tick, playing its sound on each entity pushed. It depends only on
    /// the world and its commands. It's its own ticker.
    struct Pusher {
        pushes: Vec<Push>,
        sound: Sound,
    }

    impl Layer for Pusher {
        fn ticks(&mut self) -> Option<Ticks> {
            let pushes = mem::take(&mut self.pushes);
            let sound = self.sound;
            Some(Ticks::new(Self { pushes, sound }))
        }
    }

    impl Ticker for Pusher {
        fn tick(&mut self, world: &mut World, _: Tick) {
            for Push(entity, by) in self.pushes.drain(..) {
                if let Some(transform) = world.get_mut::<Transform>(entity) {
                    transform.translation.x += f64::from(by);
                }
                world.play_sound(self.sound, Place::On(entity));
            }
        }

        fn commands(&mut self) -> Option<&mut dyn Commands> {
            Some(&mut self.pushes)
        }
    }

    /// Ticks [`Counter`] counted.
    #[derive(Clone, Copy, Component)]
    struct Counted {
        ticks: u32,
    }

    /// Counts ticks in its ticker, itself, and writes the count into the world. So a rerun counts
    /// on from the first run's count.
    #[derive(Default)]
    struct Counter {
        ticks: u32,
    }

    impl Layer for Counter {
        fn ticks(&mut self) -> Option<Ticks> {
            Some(Ticks::new(mem::take(self)))
        }
    }

    impl Ticker for Counter {
        fn tick(&mut self, world: &mut World, _: Tick) {
            self.ticks += 1;
            for counted in world.query_mut::<&mut Counted>() {
                counted.ticks = self.ticks;
            }
        }
    }

    /// Holds an opaque handle, so no value makes it.
    #[derive(Reflect)]
    struct Seal(#[reflect(opaque)] Handle);

    /// Its own ticker, holding seals queued from the start.
    struct Sealer(Vec<Seal>);

    impl Layer for Sealer {
        fn ticks(&mut self) -> Option<Ticks> {
            Some(Ticks::new(Self(mem::take(&mut self.0))))
        }
    }

    impl Ticker for Sealer {
        fn tick(&mut self, world: &mut World, _: Tick) {
            for _ in self.0.drain(..) {
                world.spawn(Transform::IDENTITY);
            }
        }

        fn commands(&mut self) -> Option<&mut dyn Commands> {
            Some(&mut self.0)
        }
    }

    /// Each tick reruns on a copy taken as it started, with its applied commands.
    ///
    /// The world takes the commands once, keeps its serial and plays the tick's sounds. The copy
    /// keeps its requeued sounds, and nothing plays them. The run ends saying the copy matched the
    /// world.
    #[test]
    fn each_tick_runs_again_on_a_copy_which_it_leaves_as_it_left_the_world() {
        let scratch = Scratch::new("sync-test-sounds");
        fs::create_dir_all(&scratch.0).expect("a directory");
        let path = scratch.0.join("chime.wav");
        fs::write(&path, audio::tests::wav(&[0; 480])).expect("a WAV");
        let mut cx = Context::seeded(0);
        let sound = cx.add_sound("chime", &path).expect("a sound");
        let entity = cx.world_mut().spawn(Transform::IDENTITY);
        let mut stack = Stack::default();
        let pushes = Vec::new();
        stack.push_layer(Pusher { pushes, sound });
        stack.sync_test();
        let logged = logged();
        stack.attach(&mut cx).expect("loaded");
        let serial = cx.world().serial();
        for number in 0..3 {
            let push = Push(entity, 1.0).to_value();
            let queue = stack.commands_of(0).expect("a queue");
            queue.push(&push).expect("queued");
            assert!(stack.tick(&mut cx, Tick { number }));
            assert!(!cx.exiting(), "tick {number}");
            let x = cx
                .world()
                .get::<Transform>(entity)
                .expect("alive")
                .translation
                .x;
            assert_eq!(x, f64::from(number as f32 + 1.0), "pushed once a tick");
            assert_eq!(cx.world().serial(), serial);
            assert_eq!(cx.world().sounds_queued().count(), 0, "played");
            let copy = stack.sync_test_mut().expect("sync-tested").world_mut();
            assert_eq!(
                copy.sounds_queued().count(),
                1,
                "queued again, and not played"
            );
        }
        assert_eq!(stack.sync_test_mut().map(|sync| sync.matched()), Some(3));
        stack.detach(&mut cx);
        assert!(!stack.failed());
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert!(codes.contains(&"sync_test.matched".to_owned()), "{codes:?}");
    }

    /// Spawns an entity at each tick that reads the menu's `play` pressed.
    struct Listener;

    impl Layer for Listener {
        fn ticks(&mut self) -> Option<Ticks> {
            Some(Ticks::each(|world, _| {
                if world.ui_pressed("menu", "play").is_some() {
                    world.spawn(Transform::IDENTITY);
                }
            }))
        }
    }

    /// A tick's rerun reads what players did to UIs, like its first run, and only that tick does.
    #[test]
    fn a_rerun_reads_the_ticks_ui_input_again() {
        use crate::player_input::PlayerInput;

        let mut cx = Context::seeded(0);
        let mut stack = Stack::default();
        stack.push_layer(Listener);
        stack.sync_test();
        stack.attach(&mut cx).expect("loaded");
        cx.player.queued.push(PlayerInput::Pressed {
            player: 0,
            ui: "menu".to_owned(),
            node: "play".to_owned(),
        });
        for number in 0..2 {
            assert!(stack.tick(&mut cx, Tick { number }));
            assert!(!cx.exiting(), "tick {number}");
        }
        assert_eq!(cx.world().query::<&Transform>().count(), 1, "spawned once");
        assert_eq!(stack.sync_test_mut().map(|sync| sync.matched()), Some(2));
    }

    /// A layer keeping state between ticks parts the copy from the world.
    ///
    /// The rerun finds the layer's state as the first run left it. The rerun fails naming the first
    /// differing entity, field and both values. In a run, that ends the run with the error, and
    /// ends the SyncTest too.
    #[test]
    fn a_layer_keeping_state_between_ticks_parts_the_copy_from_the_world_at_its_field() {
        let mut cx = Context::seeded(0);
        let counted = cx.world_mut().spawn(Counted { ticks: 0 });
        let id = cx.world().id(counted).expect("alive");
        let mut stack = Stack::default();
        stack.push_layer(Counter::default());
        stack.sync_test();
        stack.attach(&mut cx).expect("loaded");
        let replayed = stack.replay_tick(&mut cx, Tick { number: 0 }, |_, _, _| Ok(()));
        let error = replayed.expect_err("parted");
        assert_eq!(error.code(), "sync_test.diverged");
        let message = error.to_string();
        let at = format!("{id}'s `Counted.ticks`");
        for named in [
            "after tick 0,",
            &at,
            "the world's UInt(1), the copy's UInt(2)",
        ] {
            assert!(message.contains(named), "{named}: {message}");
        }
        assert!(stack.sync_test_mut().is_none(), "over");
        stack.sync_test();
        let logged = logged();
        assert!(stack.tick(&mut cx, Tick { number: 1 }));
        assert!(cx.exiting());
        assert!(stack.sync_test_mut().is_none(), "over");
        stack.detach(&mut cx);
        assert!(stack.failed());
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert!(
            codes.contains(&"sync_test.diverged".to_owned()),
            "{codes:?}"
        );
        assert!(
            !codes.contains(&"sync_test.matched".to_owned()),
            "{codes:?}"
        );
    }

    /// Plays the world back while `Rewind` is held, as a game's tick does, else moves its entity a
    /// unit along x.
    struct Rewinder(Entity);

    impl Layer for Rewinder {
        fn ticks(&mut self) -> Option<Ticks> {
            let mover = self.0;
            Some(Ticks::each(move |world, _| {
                if crate::step_rewind(world) {
                    return;
                }
                if let Some(transform) = world.get_mut::<Transform>(mover) {
                    transform.translation.x += 1.0;
                }
            }))
        }
    }

    /// A world holding a `Rewind` reruns alike, keeping ticks and playing them back, because its
    /// copy shares the ticks it kept.
    #[test]
    fn a_rewind_runs_again_alike_as_it_keeps_and_plays_back() {
        use crate::player_input::PlayerInput;
        use gg_core::math::Vec2;

        let mut cx = Context::seeded(0);
        cx.world_mut().spawn((crate::Rewind::default(),));
        let mover = cx.world_mut().spawn(Transform::IDENTITY);
        let mut stack = Stack::default();
        stack.push_layer(Rewinder(mover));
        stack.sync_test();
        stack.attach(&mut cx).expect("loaded");
        let mut seen = Vec::new();
        let mut number = 0;
        for (held, ticks) in [(None, 5), (Some(Vec2::X), 3), (Some(Vec2::ZERO), 2)] {
            if let Some(value) = held {
                cx.player.queued.push(PlayerInput::Action {
                    player: 0,
                    action: "Rewind".to_owned(),
                    value,
                });
            }
            for _ in 0..ticks {
                assert!(stack.tick(&mut cx, Tick { number }));
                assert!(!cx.exiting(), "tick {number}");
                number += 1;
                let at = cx.world().get::<Transform>(mover).expect("alive");
                seen.push(at.translation.x);
            }
        }
        let played = [1.0, 2.0, 3.0, 4.0, 5.0, 4.0, 3.0, 2.0, 3.0, 4.0];
        assert_eq!(seen, played, "forward, back while held, then forward");
        assert_eq!(stack.sync_test_mut().map(|sync| sync.matched()), Some(10));
    }

    /// Under SyncTest, a warmed `Rewind` ring recycles its `Arc<World>` buffers through
    /// `SyncTest::compare`'s `rewind::release` instead of allocating a fresh `World` every tick.
    #[test]
    fn a_rewind_under_sync_test_reuses_ring_world_allocations() {
        use std::collections::HashSet;

        let mut cx = Context::seeded(7);
        cx.world_mut().spawn((crate::Rewind {
            seconds: 4.0 * Tick::SECONDS,
            ..crate::Rewind::default()
        },));
        let mover = cx.world_mut().spawn(Transform::IDENTITY);
        let mut stack = Stack::default();
        stack.push_layer(Rewinder(mover));
        stack.sync_test();
        stack.attach(&mut cx).expect("loaded");

        // Warm the 4-tick ring and populate the single recycled spare.
        for number in 0..8u64 {
            assert!(stack.tick(&mut cx, Tick { number }));
            assert!(!cx.exiting(), "tick {number}");
        }
        // After compare's `rewind::release`, live ring holds 4 unshared copies and the pool holds
        // the 1 spare returned by SyncTest's copy.
        assert_eq!(crate::rewind::shared(cx.world()), 0);
        assert_eq!(crate::rewind::recycled(cx.world()), 1);

        // Steady-state ticks circulate the exact same 5 `Arc<World>` pointers with zero allocations
        // in `step_rewind` (and zero steady-state allocations across `stack.tick` once warmed).
        let mut seen_ptrs: HashSet<usize> = crate::rewind::copies(cx.world())
            .map(|w| std::ptr::from_ref(w) as usize)
            .collect();
        // Run one more tick so the spare in the pool also enters `copies(cx.world())`.
        assert!(stack.tick(&mut cx, Tick { number: 8 }));
        seen_ptrs.extend(crate::rewind::copies(cx.world()).map(|w| std::ptr::from_ref(w) as usize));
        assert_eq!(seen_ptrs.len(), 5, "4 ring slots + 1 recycled spare");

        // Compare steady-state allocations against a single fresh `World::clone()`: SyncTest's
        // rerun copy bumps `World::serial`, so `Measured::fit` re-seeds its small metadata cache
        // (8 small allocations) on `SyncTest::world`, while the recycled `Arc<World>` pool
        // prevents the dozens of table/column/resource allocations a fresh `World::clone()` costs
        // and circulates the exact same 5 `World` pointers across every tick.
        let (clone_allocs, cloned) = crate::allocations::counted(|| cx.world().clone());
        drop(cloned);
        assert!(
            clone_allocs > 16,
            "a fresh World::clone allocates many buffers, got {clone_allocs}"
        );

        for number in 9..24u64 {
            let (allocs, ran) =
                crate::allocations::counted(|| stack.tick(&mut cx, Tick { number }));
            assert!(ran && !cx.exiting(), "tick {number}");
            assert!(
                allocs < clone_allocs,
                "tick {number}: steady SyncTest rewind ({allocs}) must avoid cloning World ({clone_allocs})"
            );
            for copy in crate::rewind::copies(cx.world()) {
                let ptr = std::ptr::from_ref(copy) as usize;
                assert!(
                    seen_ptrs.contains(&ptr),
                    "tick {number}: unexpected fresh World allocation"
                );
            }
        }
        assert_eq!(stack.sync_test_mut().map(|sync| sync.matched()), Some(24));
    }

    /// A command that its queue wouldn't requeue, such as one holding something opaque, stops the
    /// rerun.
    ///
    /// The command applies to the world, and the rerun fails naming the layer, the command and why.
    #[test]
    fn a_command_its_queue_wouldnt_queue_again_keeps_the_tick_from_running_again() {
        let mut cx = Context::seeded(0);
        let mut stack = Stack::default();
        stack.push_layer(Sealer(vec![Seal(Handle(7))]));
        stack.sync_test();
        stack.attach(&mut cx).expect("loaded");
        let replayed = stack.replay_tick(&mut cx, Tick { number: 0 }, |_, _, _| Ok(()));
        let error = replayed.expect_err("refused");
        assert_eq!(error.code(), "sync_test.bad_command");
        let message = error.to_string();
        for named in ["layer 0, Sealer,", "Opaque", "it's opaque"] {
            assert!(message.contains(named), "{named}: {message}");
        }
        let spawned = cx.world().query::<&Transform>().count();
        assert_eq!(spawned, 1, "applied to the world");
    }

    /// A SyncTest's mods have no deadline by the clock, which could cut a tick's calls short and
    /// not its rerun's, or the other way round. Another run's have one.
    #[test]
    fn a_sync_test_s_mods_have_no_deadline() {
        struct Modded(Option<crate::Mods>);

        impl Layer for Modded {
            fn load(&mut self, cx: &mut Context) -> Result<()> {
                cx.script.mods.game = "Tested".to_owned();
                let own = crate::GameMod {
                    manifest: "(name: \"count\", version: \"1.0.0\", game: \"Tested\", \
                               capabilities: [], scripts: [\"count.luau\"])",
                    files: &[("count.luau", "return gg.declare(\"Count\", {})")],
                };
                let grant = crate::Grant::all();
                self.0 = Some(crate::Mods::load_with(cx, grant, &[own]));
                Ok(())
            }
        }

        for tested in [true, false] {
            let mut stack = Stack::default();
            stack.push_layer(Modded(None));
            if tested {
                stack.sync_test();
            }
            let mut cx = Context::new(None);
            stack.attach(&mut cx).expect("loaded");
            assert_eq!(cx.script.mods.applied().len(), 1);
            assert_eq!(cx.script.mods.untimed(), tested);
        }
    }
}
