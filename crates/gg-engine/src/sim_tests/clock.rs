//! The clock's tests that need the main loop: the clock follows the time scale through frames.

use crate::clock::*;
use crate::layer::{Context, Stack};
use crate::main_loop::{Stepper, run_frame};
use crate::{Layer, Tick, Ticks, step_animation};

/// Spawns a clock, then steps the world's animation, and so its clocks, each tick, at the time
/// scale it holds.
struct Steps(f32);

impl Layer for Steps {
    fn attach(&mut self, cx: &mut Context) {
        cx.world_mut().spawn(Clock::default());
    }

    fn ticks(&mut self) -> Option<Ticks> {
        let scale = self.0;
        Some(Ticks::each(move |world, _| {
            world.set_time_scale(scale);
            step_animation(world);
        }))
    }
}

/// A time scale of 2 runs twice the game's minutes in a second of frames, and of a quarter, a
/// quarter of them: the clock follows the ticks.
///
/// The ticks a busy machine drops count with those run. A frame's ticks stop once they take longer
/// than they simulate: at a scale of 2, a debug build's first tick past 7.8 ms drops the second.
#[test]
fn the_clock_follows_the_time_scale() {
    let ticks = |scale: f32| {
        let mut stack = Stack::default();
        stack.push_layer(Steps(scale));
        let mut cx = Context::new(None);
        stack.attach(&mut cx).expect("loaded");
        let mut stepper = Stepper::default();
        // Two seconds of frames: the first tick runs at real time and sets the scale.
        for _ in 0..128 {
            assert!(run_frame(&mut stack, &mut cx, Tick::DT, &mut stepper, None).is_none());
        }
        // A minute a second, so a tick is a 64th of one.
        let minute = cx.world().clock().expect("a clock").minute;
        assert_eq!(
            minute * 64.0,
            stepper.ticks as f64,
            "a 64th of a minute a tick run"
        );
        stepper.ticks + stepper.dropped()
    };
    assert_eq!(ticks(1.0), 128, "a tick a frame");
    assert_eq!(ticks(2.0), 1 + 127 * 2, "two ticks a frame");
    assert_eq!(ticks(0.25), 1 + 31, "a tick every four frames");
}
