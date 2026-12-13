//! What `system` takes and answers: what the machine was doing as the game ran.
//!
//! A run reads the machine on a thread of its own: as it starts, every second after, and as it
//! ends (gg-engine's `system` module says what each OS gives). A field is `None`, and a list empty,
//! where the game's OS doesn't give it without root or admin.
//!
//! CPU figures are fractions of all the machine's logical CPUs, 0 to 1, over the time since the
//! reading before. Temperatures are in °C.

use serde::{Deserialize, Serialize};

/// The most readings a run keeps for `system`: the last five minutes'.
pub const KEPT_READINGS: usize = 300;

/// How many of the latest readings `system` answers without `last`.
pub const RECENT_READINGS: usize = 5;

/// What `system` takes.
///
/// - `last`: how many of the latest readings to answer in [`Readings::recent`], at most
///   [`KEPT_READINGS`]. [`RECENT_READINGS`] without it.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ask {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<usize>,
}

/// What `system` answers: the run's first reading, its latest, the latest few, and all of them
/// summed up.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Readings {
    /// The reading as the run started. Its CPU figures cover the run's first quarter second.
    pub start: Option<Reading>,
    /// The latest reading, at most about a second old. `None` before the first.
    pub now: Option<Reading>,
    /// The latest readings, oldest first, `now` last.
    pub recent: Vec<Reading>,
    /// How many readings the run keeps, of which `recent` are the last.
    pub kept: usize,
    /// Every reading of the run so far, the start's included.
    pub run: Summary,
}

/// One reading of the machine.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    /// When it was taken, in milliseconds since the run started.
    pub at_ms: u64,
    /// The milliseconds its CPU figures cover, since the reading before.
    pub over_ms: u64,
    /// The fraction of all CPUs busy.
    pub cpu_busy: Option<f32>,
    /// The load averages over 1, 5 and 15 minutes. Windows has none.
    pub load: Option<[f32; 3]>,
    /// The game's own process's CPU.
    pub process_cpu: Option<f32>,
    /// The other processes that took the most CPU, busiest first, at most three. Only the user's
    /// own on macOS, where others' need root.
    pub others: Vec<Process>,
    /// The CPU no process listed took: the kernel's, and other users' processes' where the OS
    /// hides them, as macOS does.
    pub unlisted_cpu: Option<f32>,
    /// Physical memory in use, in bytes.
    pub memory_used: Option<u64>,
    /// Physical memory the OS can give at once, in bytes: free, or holding caches it drops.
    pub memory_free: Option<u64>,
    /// How hard the OS works to keep memory free. Only macOS says.
    pub memory_pressure: Option<Pressure>,
    /// Whether the machine runs on its battery. `None` where it can't tell.
    pub on_battery: Option<bool>,
    /// The battery's charge, 0 to 1. `None` without a battery.
    pub battery: Option<f32>,
    /// Whether the OS saves power at speed's cost: macOS's Low Power Mode, Windows' battery
    /// saver, Linux's `low-power` platform profile.
    pub low_power: Option<bool>,
    /// How hard the OS throttles to keep the machine cool. Only macOS says.
    pub thermal: Option<Thermal>,
    /// The hottest CPU sensor. Only Linux says.
    pub cpu_c: Option<f32>,
    /// The hottest sensors, hottest first, at most eight. Only Linux says.
    pub temperatures: Vec<Temperature>,
    /// The GPU: NVIDIA's first on Windows and Linux, through NVML, and Apple's on macOS.
    pub gpu: Option<Gpu>,
}

/// A process and the CPU it took.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Process {
    pub pid: u32,
    /// Its name as the OS gives it, which may be cut short, such as Linux's 15 bytes.
    pub name: String,
    pub cpu: f32,
}

/// A temperature sensor, by the name its driver gives it, such as `coretemp Package id 0`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Temperature {
    pub name: String,
    pub celsius: f32,
}

/// The GPU's state, as far as its driver says.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Gpu {
    pub name: Option<String>,
    /// The fraction of the time it was busy.
    pub busy: Option<f32>,
    pub celsius: Option<f32>,
    /// Its shader clock, in MHz.
    pub sm_mhz: Option<u32>,
    /// Its power draw, in watts.
    pub watts: Option<f32>,
}

/// macOS's thermal pressure, from none to the worst.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Thermal {
    Nominal,
    Moderate,
    Heavy,
    Trapping,
    Sleeping,
}

/// macOS's memory pressure, from none to the worst.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Pressure {
    Normal,
    Warn,
    Critical,
}

/// A run's readings summed up.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub readings: u32,
    pub cpu_busy: Spread,
    pub process_cpu: Spread,
    pub gpu_busy: Spread,
    pub unlisted_cpu: Spread,
    /// The most CPU another process took in one reading.
    pub other_cpu_max: Option<Process>,
    pub thermal_worst: Option<Thermal>,
    pub cpu_c_max: Option<f32>,
    pub gpu_c_max: Option<f32>,
    /// The hottest any sensor was.
    pub hottest: Option<Temperature>,
    /// Whether any reading ran on the battery.
    pub on_battery: Option<bool>,
    /// Whether any reading saved power.
    pub low_power: Option<bool>,
    pub memory_free_min: Option<u64>,
    pub memory_pressure_worst: Option<Pressure>,
}

/// The least, mean and most of a figure over the readings that have it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Spread {
    pub min: Option<f32>,
    pub mean: Option<f32>,
    pub max: Option<f32>,
}
