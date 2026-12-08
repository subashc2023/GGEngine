//! The simulation's step.

use std::time::Duration;

/// A step of the simulation, 64 a second at any frame rate: what `Layer::tick` gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tick {
    /// The ticks before it.
    pub number: u64,
}

impl Tick {
    /// How long a tick simulates: a 64th of a second, exact in `f32`, `f64` and nanoseconds.
    pub const DT: Duration = Duration::from_nanos(15_625_000);

    /// [`DT`](Self::DT) in seconds, as an `f32`: exactly 1/64.
    pub const SECONDS: f32 = 1.0 / 64.0;

    /// The simulation's time once this tick has run: `DT` for the first.
    pub fn time(self) -> Duration {
        Duration::from_nanos(Self::DT.as_nanos() as u64 * (self.number + 1))
    }
}
