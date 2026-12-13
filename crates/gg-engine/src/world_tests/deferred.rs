//! A world's deferred edits as layers' ticks queue them.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::layer::Stack;
use crate::{Component, Context, Layer, Tick, Ticks};

#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Shot(u32);

/// A layer's tick's edits apply as its tick returns, so the next layer's tick sees them.
///
/// Edits queued in `attach` are dropped as the first tick starts, warning
/// `ecs.deferred_not_in_tick`.
#[test]
fn a_tick_s_edits_apply_as_it_returns() {
    struct Spawner;

    impl Layer for Spawner {
        fn attach(&mut self, cx: &mut Context) {
            cx.world_mut().deferred().spawn(Shot(0));
        }

        fn ticks(&mut self) -> Option<Ticks> {
            Some(Ticks::each(|world, tick| {
                world.deferred().spawn(Shot(tick.number as u32 + 1));
            }))
        }
    }

    /// Counts the shots its tick finds.
    struct Counter(Arc<AtomicUsize>);

    impl Layer for Counter {
        fn ticks(&mut self) -> Option<Ticks> {
            let seen = Arc::clone(&self.0);
            Some(Ticks::each(move |world, _| {
                let shots = world.query::<&Shot>().count();
                seen.store(shots, Ordering::Relaxed);
            }))
        }
    }

    let logged = crate::testing::logged();
    let seen = Arc::new(AtomicUsize::new(usize::MAX));
    let mut stack = Stack::default();
    stack.push_layer(Spawner);
    stack.push_layer(Counter(Arc::clone(&seen)));
    let mut cx = Context::seeded(1);
    stack.attach(&mut cx).expect("attached");
    for number in 0..3 {
        assert!(stack.tick(&mut cx, Tick { number }));
        assert_eq!(seen.load(Ordering::Relaxed), number as usize + 1);
    }
    let shots: Vec<u32> = cx.world().query::<&Shot>().map(|shot| shot.0).collect();
    assert_eq!(shots, [1, 2, 3], "the shot queued in attach is dropped");
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(
        codes.iter().any(|code| code == "ecs.deferred_not_in_tick"),
        "{codes:?}"
    );
    stack.detach(&mut cx);
}
