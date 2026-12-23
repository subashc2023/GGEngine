//! Needs: levels that fall by the tick and send a worker to the jobs that fill them.

use crate::ecs::Writable;
use crate::{Component, Reflect};

/// A need, such as hunger or rest: a level that falls `decay` a tick from `level` at tick
/// `since`, and that a done job of kind `job` fills by `fill`, up to `full`.
///
/// Its level is worked out when read ([`Need::level_at`]), so a need costs nothing a tick: an
/// idle worker sleeps until its first need falls low.
#[derive(Debug, PartialEq, Reflect)]
pub struct Need {
    /// What it's called, for people and scripts.
    pub name: String,
    /// The level at tick `since`.
    pub level: u32,
    /// The tick `level` was set at, as a [`Tick::number`](crate::Tick::number). `None` as a scene or
    /// a prefab places it: the tick its worker first looks for a job, so that one spawned late in a
    /// game isn't starved.
    pub since: Option<u64>,
    /// The highest level.
    #[reflect(default = 1000)]
    pub full: u32,
    /// How much the level falls a tick.
    #[reflect(default = 1)]
    pub decay: u32,
    /// Below it, the need is low: the worker picks a job of kind `job` before any other.
    pub low: u32,
    /// The kind of [`Job`](crate::Job) that fills it.
    pub job: u32,
    /// How much a done job of kind `job` fills it.
    #[reflect(default = 1000)]
    pub fill: u32,
}

impl Clone for Need {
    fn clone(&self) -> Self {
        Self {
            name: self.name.clone(),
            ..*self
        }
    }

    /// Copies into its own name's memory, so a snapshot into a kept world doesn't allocate.
    fn clone_from(&mut self, source: &Self) {
        // Every field by name, so a field added can't be missed.
        let Self {
            name,
            level,
            since,
            full,
            decay,
            low,
            job,
            fill,
        } = source;
        self.name.clone_from(name);
        self.level = *level;
        self.since = *since;
        self.full = *full;
        self.decay = *decay;
        self.low = *low;
        self.job = *job;
        self.fill = *fill;
    }
}

impl Default for Need {
    fn default() -> Self {
        Self {
            name: String::new(),
            level: 1000,
            since: None,
            full: 1000,
            decay: 1,
            low: 0,
            job: 0,
            fill: 1000,
        }
    }
}

impl Need {
    /// Its level at tick `now`: `level`, less `decay` for each tick since `since`, at least 0.
    pub fn level_at(&self, now: u64) -> u32 {
        let ticks = now.saturating_sub(self.since.unwrap_or(now));
        let fallen = ticks.saturating_mul(u64::from(self.decay));
        u64::from(self.level).saturating_sub(fallen) as u32
    }

    /// Whether it's low at tick `now`.
    pub fn is_low(&self, now: u64) -> bool {
        self.level_at(now) < self.low
    }

    /// The first tick from `now` on at which it's low, if it ever falls so.
    pub fn low_from(&self, now: u64) -> Option<u64> {
        if self.is_low(now) {
            return Some(now);
        }
        if self.decay == 0 || self.low == 0 {
            return None;
        }
        // The least tick past `since` whose fall takes the level below `low`.
        let over = u64::from(self.level) + 1 - u64::from(self.low);
        Some(
            self.since
                .unwrap_or(now)
                .saturating_add(over.div_ceil(u64::from(self.decay))),
        )
    }

    /// Fills it by `fill` at tick `now`.
    pub fn fill_at(&mut self, now: u64) {
        let level = u64::from(self.level_at(now)) + u64::from(self.fill);
        self.level = level.min(u64::from(self.full)) as u32;
        self.since = Some(now);
    }
}

/// A worker's [`Need`]s, in the order it sees to them: of two low, it looks for the first's job
/// first.
#[derive(Debug, Default, PartialEq, Reflect)]
pub struct Needs {
    /// Its needs, the first seen to first.
    pub needs: Vec<Need>,
}

impl Clone for Needs {
    fn clone(&self) -> Self {
        Self {
            needs: self.needs.clone(),
        }
    }

    /// Copies into its own needs' memory, so a snapshot into a kept world doesn't allocate.
    fn clone_from(&mut self, source: &Self) {
        self.needs.clone_from(&source.needs);
    }
}

impl Component for Needs {
    fn heap_bytes(&self) -> usize {
        let names = self.needs.iter().map(|need| need.name.capacity());
        self.needs.capacity() * size_of::<Need>() + names.sum::<usize>()
    }
}

impl Writable for Needs {}

impl Needs {
    /// The first tick from `now` on at which a need is low, if any falls so.
    pub fn low_from(&self, now: u64) -> Option<u64> {
        self.needs
            .iter()
            .filter_map(|need| need.low_from(now))
            .min()
    }

    /// Whether a need's level hasn't begun to fall.
    pub(crate) fn unbegun(&self) -> bool {
        self.needs.iter().any(|need| need.since.is_none())
    }

    /// Has the levels that haven't begun to fall do so from tick `now`.
    pub(crate) fn begin(&mut self, now: u64) {
        for need in &mut self.needs {
            need.since.get_or_insert(now);
        }
    }

    /// Fills each need that a job of kind `kind` fills, at tick `now`.
    pub fn met(&mut self, kind: u32, now: u64) {
        for need in self.needs.iter_mut().filter(|need| need.job == kind) {
            need.fill_at(now);
        }
    }
}
