//! The game clock: the time of day, the day, the weekday and the season, as farming and village
//! games keep them, and the daylight they make.

use gg_core::math::Vec4;

use crate::sealed::Sealed;
use crate::{Component, Entity, Reflect, Tick, World};

#[cfg(test)]
mod tests;

/// [`Clock::weekdays`]' default.
const WEEKDAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

/// [`Clock::seasons`]' default.
const SEASONS: [&str; 4] = ["Spring", "Summer", "Autumn", "Winter"];

/// The game's time: the day, the time of day, and the lengths and names that turn them into a
/// weekday and a season.
///
/// - **The tick.** [`step_animation`](crate::step_animation) moves it on [`Tick::SECONDS`] of the
///   game a tick, so it follows the time scale as ticks do: at a scale of 2, a real second runs
///   twice the game's minutes.
/// - **State.** It's a component, so hashes, snapshots, rewinds, peers and scene files carry it,
///   and a scene sets its lengths and names as data.
/// - **The world's clock.** A world has one, on an entity of its own. Each clock steps, and
///   [`World::clock`](WorldClock::clock) is the one of the least ID, which
///   [`Schedule`](crate::Schedule)s and `gg.clock` read.
/// - **Precision.** `minute` is an `f64`, so ticks' steps don't drift over years of play, as an
///   `f32`'s would within hours.
#[derive(Clone, Debug, PartialEq, Component)]
pub struct Clock {
    /// The day, from 1 for the first.
    #[reflect(min = 1, default = 1)]
    pub day: u32,
    /// Minutes into the day, from 0 up to `minutes_per_day`.
    #[reflect(min = 0.0)]
    pub minute: f64,
    /// Seconds of ticks a game minute lasts, real seconds at a time scale of 1. At 0 the clock
    /// stands.
    #[reflect(min = 0.0, default = 1.0)]
    pub seconds_per_minute: f32,
    /// Minutes in a day. An hour is always 60 of them.
    #[reflect(min = 1, default = 1440)]
    pub minutes_per_day: u32,
    /// Days in a season.
    #[reflect(min = 1, default = 28)]
    pub days_per_season: u32,
    /// The weekdays' names, in order, the first day the first. Empty has no weekdays.
    #[reflect(default = names(&WEEKDAYS))]
    pub weekdays: Vec<String>,
    /// The seasons' names, in order, the first day in the first. Empty has no seasons.
    #[reflect(default = names(&SEASONS))]
    pub seasons: Vec<String>,
    /// The daylight's colors over the day ([`Clock::daylight`]). Empty is white all day.
    pub daylight: Vec<Daylight>,
    /// Whether it stands, as while a game's dialogue shows.
    pub paused: bool,
}

impl Default for Clock {
    /// Day 1 at midnight, a game minute a second, 24 hours a day and 28 days a season, white all
    /// day.
    fn default() -> Self {
        Self {
            day: 1,
            minute: 0.0,
            seconds_per_minute: 1.0,
            minutes_per_day: 1440,
            days_per_season: 28,
            weekdays: names(&WEEKDAYS),
            seasons: names(&SEASONS),
            daylight: Vec::new(),
            paused: false,
        }
    }
}

/// `names` as owned strings.
fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

/// A color of [`Clock::daylight`]'s curve: the daylight at `hour` of the day.
#[derive(Clone, Copy, Debug, PartialEq, Reflect)]
pub struct Daylight {
    /// Hours from midnight: 6.5 is half past six.
    #[reflect(min = 0.0)]
    pub hour: f32,
    /// Linear RGBA, to multiply the world's colors by, such as through a [`Tint`](crate::Tint).
    #[reflect(color, default = Vec4::ONE)]
    pub color: Vec4,
}

impl Default for Daylight {
    fn default() -> Self {
        Self {
            hour: 0.0,
            color: Vec4::ONE,
        }
    }
}

impl Clock {
    /// The minutes in a day, at least 1.
    fn day_length(&self) -> f64 {
        f64::from(self.minutes_per_day.max(1))
    }

    /// The hour of the day, from 0: 13 at 13:45.
    pub fn hour(&self) -> u32 {
        // A saturating cast: NaN is 0.
        (self.minute / 60.0) as u32
    }

    /// The minute of the hour, from 0 to 59: 45 at 13:45.
    pub fn minute_of_hour(&self) -> u32 {
        (self.minute as u32) % 60
    }

    /// Hours into the day, with their fraction: 13.75 at 13:45.
    pub fn hours(&self) -> f64 {
        self.minute / 60.0
    }

    /// The days passed since day 1 ended: 0 on day 1.
    fn days_past(&self) -> u32 {
        self.day.saturating_sub(1)
    }

    /// The weekday's index in `weekdays`, or `None` without weekdays.
    pub fn weekday_index(&self) -> Option<usize> {
        weekday_of(self.days_past(), self.weekdays.len())
    }

    /// The weekday's name, or "" without weekdays.
    pub fn weekday(&self) -> &str {
        self.weekday_index().map_or("", |at| &self.weekdays[at])
    }

    /// The season's index in `seasons`, or `None` without seasons.
    pub fn season_index(&self) -> Option<usize> {
        season_of(self.days_past(), self.days_per_season, self.seasons.len())
    }

    /// The season's name, or "" without seasons.
    pub fn season(&self) -> &str {
        self.season_index().map_or("", |at| &self.seasons[at])
    }

    /// The day of the season, from 1.
    pub fn day_of_season(&self) -> u32 {
        self.days_past() % self.days_per_season.max(1) + 1
    }

    /// The weekday's and the season's names on the day before this one, wrapping before day 1 to
    /// the last weekday and season. "" for none.
    pub(crate) fn yesterday(&self) -> (&str, &str) {
        let past = i64::from(self.days_past()) - 1;
        let weekday = match self.weekdays.len() {
            0 => "",
            count => &self.weekdays[past.rem_euclid(count as i64) as usize],
        };
        let season = match self.seasons.len() {
            0 => "",
            count => {
                let length = i64::from(self.days_per_season.max(1));
                &self.seasons[past.div_euclid(length).rem_euclid(count as i64) as usize]
            }
        };
        (weekday, season)
    }

    /// Moves the clock on `minutes` of the game, through as many days as they reach.
    ///
    /// A negative or non-finite `minutes` changes nothing. A day past `u32::MAX` stays there.
    pub fn advance(&mut self, minutes: f64) {
        if minutes.is_nan() || minutes <= 0.0 || minutes.is_infinite() {
            return;
        }
        let length = self.day_length();
        let minute = self.minute + minutes;
        if minute < length {
            self.minute = minute;
            return;
        }
        let days = (minute / length).floor();
        // At most a day's length less, so it is in the day, rounding aside.
        let left = minute - days * length;
        self.minute = if left < length { left } else { 0.0 };
        self.day = self.day.saturating_add(days as u32);
    }

    /// Sets the clock to `hour` of `day`, hours with their fraction from midnight.
    ///
    /// The time is clamped into the day, and a day of 0 is day 1. A NaN hour is midnight.
    pub fn set(&mut self, day: u32, hour: f64) {
        self.day = day.max(1);
        let minute = hour * 60.0;
        let last = self.day_length();
        self.minute = if minute > 0.0 {
            if minute < last {
                minute
            } else {
                last - 1.0 / 64.0
            }
        } else {
            0.0
        };
    }

    /// Sets the clock on to the next `hour` of a day, as sleeping to the morning does: today's if
    /// it's still to come, else the next day's.
    pub fn skip_to(&mut self, hour: f64) {
        let day = if hour * 60.0 > self.minute {
            self.day
        } else {
            self.day.saturating_add(1)
        };
        self.set(day, hour);
    }

    /// The daylight now: the color [`daylight`](Self::daylight)'s curve gives at this time of day.
    ///
    /// The curve goes straight between its colors, in order of their hours, and round midnight
    /// from the last to the first. One color is that color all day, and none is white.
    pub fn daylight(&self) -> Vec4 {
        daylight_at(
            &self.daylight,
            self.hours() as f32,
            (self.day_length() / 60.0) as f32,
        )
    }
}

/// The weekday's index on the day `past` days after day 1, of `count` weekdays.
fn weekday_of(past: u32, count: usize) -> Option<usize> {
    (count > 0).then(|| past as usize % count)
}

/// The season's index on the day `past` days after day 1, `length` days a season, of `count`.
fn season_of(past: u32, length: u32, count: usize) -> Option<usize> {
    (count > 0).then(|| (past / length.max(1)) as usize % count)
}

/// The color `curve` gives at `hour`, in a day of `hours`.
fn daylight_at(curve: &[Daylight], hour: f32, hours: f32) -> Vec4 {
    // The last color at or before the hour, and the first after, each wrapping round midnight.
    let mut before: Option<Daylight> = None;
    let mut after: Option<Daylight> = None;
    let (mut latest, mut earliest): (Option<Daylight>, Option<Daylight>) = (None, None);
    for &key in curve {
        if key.hour <= hour && before.is_none_or(|was| key.hour > was.hour) {
            before = Some(key);
        }
        if key.hour > hour && after.is_none_or(|was| key.hour < was.hour) {
            after = Some(key);
        }
        if latest.is_none_or(|was| key.hour > was.hour) {
            latest = Some(key);
        }
        if earliest.is_none_or(|was| key.hour < was.hour) {
            earliest = Some(key);
        }
    }
    let (Some(from), Some(to)) = (before.or(latest), after.or(earliest)) else {
        return Vec4::ONE;
    };
    // Hours from `from` to `to` and to now, round midnight where they wrap.
    let span = if to.hour > from.hour {
        to.hour - from.hour
    } else {
        to.hour - from.hour + hours
    };
    let past = if hour >= from.hour {
        hour - from.hour
    } else {
        hour - from.hour + hours
    };
    if span > 0.0 && span.is_finite() {
        from.color.lerp(to.color, (past / span).clamp(0.0, 1.0))
    } else {
        from.color
    }
}

/// What the game clock adds to [`World`]: the world's [`Clock`].
///
/// It's implemented only for `World`. The [prelude](crate::prelude) brings it in scope.
pub trait WorldClock: Sealed {
    /// The world's clock: the [`Clock`] of the least entity ID, if any.
    fn clock(&self) -> Option<&Clock>;

    /// The world's clock, to set, as [`clock`](Self::clock) finds it.
    fn clock_mut(&mut self) -> Option<&mut Clock>;
}

impl WorldClock for World {
    fn clock(&self) -> Option<&Clock> {
        let entity = clock_entity(self)?;
        self.get::<Clock>(entity)
    }

    fn clock_mut(&mut self) -> Option<&mut Clock> {
        let entity = clock_entity(self)?;
        self.get_mut::<Clock>(entity)
    }
}

/// The entity of the world's clock.
fn clock_entity(world: &World) -> Option<Entity> {
    let mut least = None;
    for (entity, _) in world.query::<(Entity, &Clock)>() {
        let id = world.id(entity).expect("a query's entities are alive");
        if least.is_none_or(|(was, _)| id < was) {
            least = Some((id, entity));
        }
    }
    least.map(|(_, entity)| entity)
}

/// Steps every [`Clock`] a tick, except those paused.
pub(crate) fn step(world: &mut World) {
    for clock in world.query_mut::<&mut Clock>() {
        let seconds = clock.seconds_per_minute;
        if clock.paused || seconds.is_nan() || seconds <= 0.0 || seconds.is_infinite() {
            continue;
        }
        clock.advance(f64::from(Tick::SECONDS) / f64::from(seconds));
    }
}
