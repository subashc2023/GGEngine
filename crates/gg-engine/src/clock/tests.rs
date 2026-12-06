//! The clock's tests: days, weekdays and seasons rolling over, the tick, the time scale, setting it
//! and its daylight.

use gg_core::math::Vec4;

use super::*;
use crate::layer::{Context, Stack};
use crate::main_loop::{Stepper, run_frame};
use crate::{Layer, step_animation};

/// A clock of 10-minute days, 2-day seasons, three weekdays and two seasons, from day 1's start.
fn short() -> Clock {
    Clock {
        minutes_per_day: 10,
        days_per_season: 2,
        weekdays: names(&["Ash", "Birch", "Cedar"]),
        seasons: names(&["Wet", "Dry"]),
        ..Clock::default()
    }
}

/// Days roll over at the day's length, weekdays wrap after the last, and seasons change every
/// `days_per_season` days and wrap after the last.
#[test]
fn the_clock_rolls_over_days_weekdays_and_seasons() {
    let mut clock = short();
    assert_eq!(
        (clock.day, clock.weekday(), clock.season()),
        (1, "Ash", "Wet")
    );
    clock.advance(9.5);
    assert_eq!((clock.day, clock.minute), (1, 9.5), "not yet over");
    clock.advance(0.5);
    assert_eq!(
        (clock.day, clock.minute),
        (2, 0.0),
        "a new day at its length"
    );
    assert_eq!(
        (clock.weekday(), clock.season(), clock.day_of_season()),
        ("Birch", "Wet", 2)
    );
    clock.advance(10.0);
    assert_eq!(
        (clock.day, clock.weekday(), clock.season()),
        (3, "Cedar", "Dry")
    );
    assert_eq!(clock.day_of_season(), 1);
    clock.advance(10.0);
    assert_eq!(
        (clock.day, clock.weekday(), clock.season()),
        (4, "Ash", "Dry"),
        "the weekdays wrap"
    );
    clock.advance(25.0);
    assert_eq!((clock.day, clock.minute), (6, 5.0), "several days at once");
    assert_eq!(
        (clock.weekday(), clock.season()),
        ("Cedar", "Wet"),
        "the seasons wrap"
    );
    clock.advance(10.0);
    assert_eq!(
        (clock.day, clock.weekday(), clock.season()),
        (7, "Ash", "Dry")
    );
    assert_eq!(clock.yesterday(), ("Cedar", "Wet"));
    clock.advance(f64::NAN);
    clock.advance(-3.0);
    assert_eq!(
        (clock.day, clock.minute),
        (7, 5.0),
        "nothing for a step that isn't one"
    );

    let mut first = short();
    assert_eq!(
        first.yesterday(),
        ("Cedar", "Dry"),
        "before day 1, the last of each"
    );
    first.weekdays.clear();
    first.seasons.clear();
    assert_eq!(
        (first.weekday(), first.season(), first.yesterday()),
        ("", "", ("", ""))
    );
    assert_eq!((first.weekday_index(), first.season_index()), (None, None));

    let mut hours = Clock::default();
    hours.advance(13.0 * 60.0 + 45.5);
    assert_eq!(
        (hours.hour(), hours.minute_of_hour(), hours.hours()),
        (13, 45, 13.758333333333333)
    );
}

/// Each tick moves every clock on a tick of the game, `seconds_per_minute` a minute, except a
/// paused clock or one whose minutes last no time. The world's clock is the least ID's.
#[test]
fn the_clock_steps_in_the_tick() {
    let mut world = World::default();
    let quick = Clock {
        seconds_per_minute: 0.25,
        ..Clock::default()
    };
    let first = world.spawn(quick.clone());
    let paused = world.spawn(Clock {
        paused: true,
        ..quick.clone()
    });
    let still = world.spawn(Clock {
        seconds_per_minute: 0.0,
        ..quick
    });
    for _ in 0..64 * 60 {
        step_animation(&mut world);
    }
    // A minute every 16 ticks, 240 a minute of play: 4 hours.
    let clock = world.get::<Clock>(first).expect("a clock");
    assert_eq!((clock.day, clock.minute), (1, 240.0));
    assert_eq!(world.get::<Clock>(paused).expect("a clock").minute, 0.0);
    assert_eq!(world.get::<Clock>(still).expect("a clock").minute, 0.0);
    let least = [first, paused, still]
        .into_iter()
        .min_by_key(|&entity| world.id(entity))
        .expect("three");
    assert_eq!(world.clock(), world.get::<Clock>(least));
    world.clock_mut().expect("a clock").skip_to(23.0);
    assert_eq!(
        world.get::<Clock>(least).expect("a clock").minute,
        23.0 * 60.0
    );
}

/// Spawns a clock, then steps the world's animation, and so its clocks, each tick, at the time
/// scale it holds.
struct Steps(f32);

impl Layer for Steps {
    fn attach(&mut self, cx: &mut Context) {
        cx.world_mut().spawn(Clock::default());
    }

    fn tick(&mut self, world: &mut World, _: Tick) {
        world.set_time_scale(self.0);
        step_animation(world);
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

/// Setting the clock clamps it into the day and to day 1, and skipping goes on to the next such
/// hour, today's or tomorrow's.
#[test]
fn the_clock_is_set_and_skipped() {
    let mut clock = Clock::default();
    clock.set(0, 25.0);
    assert_eq!(clock.day, 1);
    assert!(clock.minute < 1440.0 && clock.minute > 1439.0);
    clock.set(3, 22.5);
    assert_eq!((clock.day, clock.minute), (3, 1350.0));
    clock.skip_to(6.0);
    assert_eq!((clock.day, clock.minute), (4, 360.0), "the next morning");
    clock.skip_to(7.0);
    assert_eq!((clock.day, clock.minute), (4, 420.0), "later today");
    clock.set(2, f64::NAN);
    assert_eq!((clock.day, clock.minute), (2, 0.0));
}

/// Daylight goes straight between the curve's colors and round midnight, in any order of keys;
/// one color holds all day, and none is white.
#[test]
fn daylight_follows_its_curve_round_the_day() {
    let night = Vec4::new(0.2, 0.2, 0.4, 1.0);
    let day = Vec4::ONE;
    let mut clock = Clock {
        daylight: vec![
            Daylight {
                hour: 18.0,
                color: night,
            },
            Daylight {
                hour: 6.0,
                color: day,
            },
        ],
        ..Clock::default()
    };
    let at = |clock: &mut Clock, hour: f64| {
        clock.set(1, hour);
        clock.daylight()
    };
    assert_eq!(at(&mut clock, 6.0), day);
    assert_eq!(at(&mut clock, 12.0), day.lerp(night, 0.5));
    assert_eq!(at(&mut clock, 18.0), night);
    assert_eq!(at(&mut clock, 0.0), night.lerp(day, 0.5), "round midnight");
    assert_eq!(at(&mut clock, 3.0), night.lerp(day, 0.75));
    clock.daylight.truncate(1);
    assert_eq!(at(&mut clock, 3.0), night, "one color all day");
    clock.daylight.clear();
    assert_eq!(at(&mut clock, 3.0), Vec4::ONE, "none is white");
}

/// The world's hash reads the clock, and a copy of the world steps its clock alike.
#[test]
fn the_clock_is_hashed_and_copied_with_the_world() {
    let mut world = World::default();
    world.spawn(Clock::default());
    let before = world.hash();
    step_animation(&mut world);
    assert_ne!(world.hash(), before, "a minute's step changes the hash");
    let mut copy = world.clone();
    for _ in 0..100 {
        step_animation(&mut world);
        step_animation(&mut copy);
    }
    assert_eq!(copy.hash(), world.hash());
    assert_eq!(copy.clock(), world.clock());
}
