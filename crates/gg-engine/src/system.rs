//! What the machine does as a run goes: CPU, the busiest other processes, memory, power, heat and
//! the GPU.
//!
//! A run reads it on a thread of its own, `gg-system` ([`Watch`]): a quarter second after it
//! starts, every second after, and as it ends. It logs `engine.system` at the start and the end,
//! the end's with every reading summed up. The tool API's `system` answers the readings.
//!
//! Each OS gives what it gives without root or admin, and a reading leaves out the rest:
//!
//! | Reading | macOS | Linux | Windows |
//! |---|---|---|---|
//! | CPU, the run's and the others' | Mach's processor info, `proc_pidinfo` | `/proc` | `GetSystemTimes`, Toolhelp, `GetProcessTimes` |
//! | Load average | `getloadavg` | `/proc/loadavg` | none |
//! | Memory | Mach's VM statistics, as Activity Monitor counts; `kern.memorystatus_vm_pressure_level` | `/proc/meminfo` | `GlobalMemoryStatusEx` |
//! | Power | IOKit's power sources; `NSProcessInfo`'s Low Power Mode | `/sys/class/power_supply`; the ACPI platform profile | `GetSystemPowerStatus` |
//! | Heat | the thermal pressure level, through `notify_get_state` | `/sys/class/thermal` and hwmon, in °C | none |
//! | GPU | IOAccelerator's `PerformanceStatistics`: how busy | NVML, if its library loads | NVML, if its library loads |
//!
//! - macOS and Windows give no temperature without root or a private API, such as the SMC's. So
//!   their readings have none, the GPU's on macOS included.
//! - macOS lets a user read only their own processes' CPU, so the busiest others are theirs.
//!   `unlisted_cpu` is what the rest took: root's and other users' processes', and the kernel's.
//! - A source that's missing or fails leaves its fields out. Nothing it does fails the run.
//! - A reading enumerates every process, some 5 ms of the thread's time.

// The parsers of Linux's files build everywhere, for their tests. Its clock's ticks come from C,
// which only unsafe code reaches.
#[cfg(any(target_os = "linux", test))]
#[allow(unsafe_code)]
mod linux;
// macOS's C APIs, which only unsafe code reaches.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos;
// NVIDIA's library, loaded at run time, which only unsafe code reaches.
#[cfg(any(target_os = "linux", target_os = "windows"))]
#[allow(unsafe_code)]
mod nvml;
// Windows' C APIs, which only unsafe code reaches.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod windows;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tracing::{info, warn};

#[cfg(target_os = "linux")]
use linux::Os;
#[cfg(target_os = "macos")]
use macos::Os;
#[cfg(target_os = "windows")]
use windows::Os;

/// The wait for the first reading, whose CPU figures cover it.
const FIRST: Duration = Duration::from_millis(250);

/// The wait between readings after the first.
const EVERY: Duration = Duration::from_secs(1);

/// The most readings kept for the tool API: the last five minutes'.
const KEPT: usize = 300;

/// The busiest other processes a reading names.
const OTHERS: usize = 3;

/// The hottest sensors a reading names.
const SENSORS: usize = 8;

/// One reading of the machine. A field is `None`, and a list empty, where the OS doesn't say.
///
/// CPU figures are fractions of all logical CPUs, 0 to 1, over `over_ms`. Temperatures are in °C.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Reading {
    /// Since the run started.
    pub(crate) at_ms: u64,
    /// Since the reading before, which the CPU figures cover.
    pub(crate) over_ms: u64,
    pub(crate) cpu_busy: Option<f32>,
    /// Over 1, 5 and 15 minutes.
    pub(crate) load: Option<[f32; 3]>,
    pub(crate) process_cpu: Option<f32>,
    /// Busiest first, at most [`OTHERS`].
    pub(crate) others: Vec<Process>,
    /// What no process listed took: the kernel's, and other users' where the OS hides theirs.
    pub(crate) unlisted_cpu: Option<f32>,
    /// In bytes.
    pub(crate) memory_used: Option<u64>,
    /// What the OS can give at once, in bytes: free, or holding caches it drops.
    pub(crate) memory_free: Option<u64>,
    pub(crate) memory_pressure: Option<Pressure>,
    pub(crate) on_battery: Option<bool>,
    /// The charge, 0 to 1.
    pub(crate) battery: Option<f32>,
    pub(crate) low_power: Option<bool>,
    pub(crate) thermal: Option<Thermal>,
    /// The hottest CPU sensor.
    pub(crate) cpu_c: Option<f32>,
    /// Hottest first, at most [`SENSORS`].
    pub(crate) temperatures: Vec<Temperature>,
    pub(crate) gpu: Option<Gpu>,
}

/// Another process and the CPU it took.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Process {
    pub(crate) pid: u32,
    pub(crate) name: String,
    pub(crate) cpu: f32,
}

/// A sensor by its driver's name for it, in °C.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Temperature {
    pub(crate) name: String,
    pub(crate) celsius: f32,
}

/// The GPU, as far as its driver says.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Gpu {
    pub(crate) name: Option<String>,
    /// The fraction of the time it was busy.
    pub(crate) busy: Option<f32>,
    pub(crate) celsius: Option<f32>,
    pub(crate) sm_mhz: Option<u32>,
    pub(crate) watts: Option<f32>,
}

/// macOS's thermal pressure, as `OSThermalNotification.h` numbers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "only macOS reads it")
)]
pub(crate) enum Thermal {
    Nominal,
    Moderate,
    Heavy,
    Trapping,
    Sleeping,
}

impl Thermal {
    /// The level `notify_get_state` gives, if it's one of these.
    #[cfg(any(target_os = "macos", test))]
    fn of(level: u64) -> Option<Self> {
        Some(match level {
            0 => Self::Nominal,
            1 => Self::Moderate,
            2 => Self::Heavy,
            3 => Self::Trapping,
            4 => Self::Sleeping,
            _ => return None,
        })
    }

    /// As a log names it.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Nominal => "nominal",
            Self::Moderate => "moderate",
            Self::Heavy => "heavy",
            Self::Trapping => "trapping",
            Self::Sleeping => "sleeping",
        }
    }
}

/// macOS's memory pressure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "only macOS reads it")
)]
pub(crate) enum Pressure {
    Normal,
    Warn,
    Critical,
}

impl Pressure {
    /// The level `kern.memorystatus_vm_pressure_level` gives, if it's one of these.
    #[cfg(any(target_os = "macos", test))]
    fn of(level: i32) -> Option<Self> {
        Some(match level {
            1 => Self::Normal,
            2 => Self::Warn,
            4 => Self::Critical,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Warn => "warn",
            Self::Critical => "critical",
        }
    }
}

/// The least, mean and most of a figure over the readings that have it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Spread {
    pub(crate) min: Option<f32>,
    pub(crate) max: Option<f32>,
    sum: f64,
    count: u32,
}

impl Spread {
    fn add(&mut self, value: Option<f32>) {
        let Some(value) = value else {
            return;
        };
        self.min = Some(self.min.map_or(value, |min| min.min(value)));
        self.max = Some(self.max.map_or(value, |max| max.max(value)));
        self.sum += f64::from(value);
        self.count += 1;
    }

    pub(crate) fn mean(&self) -> Option<f32> {
        (self.count > 0).then(|| rounded((self.sum / f64::from(self.count)) as f32))
    }
}

/// A run's readings summed up.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Summary {
    pub(crate) readings: u32,
    pub(crate) cpu_busy: Spread,
    pub(crate) process_cpu: Spread,
    pub(crate) gpu_busy: Spread,
    pub(crate) unlisted_cpu: Spread,
    /// The most CPU another process took in one reading.
    pub(crate) other_cpu_max: Option<Process>,
    pub(crate) thermal_worst: Option<Thermal>,
    pub(crate) cpu_c_max: Option<f32>,
    pub(crate) gpu_c_max: Option<f32>,
    /// The hottest any sensor was.
    pub(crate) hottest: Option<Temperature>,
    /// Whether any reading ran on the battery, `None` if none could tell.
    pub(crate) on_battery: Option<bool>,
    /// Whether any reading saved power, `None` if none could tell.
    pub(crate) low_power: Option<bool>,
    pub(crate) memory_free_min: Option<u64>,
    pub(crate) memory_pressure_worst: Option<Pressure>,
}

impl Summary {
    fn add(&mut self, reading: &Reading) {
        let max = |was: Option<f32>, now: Option<f32>| match (was, now) {
            (Some(was), Some(now)) => Some(was.max(now)),
            (was, now) => was.or(now),
        };
        self.readings += 1;
        self.cpu_busy.add(reading.cpu_busy);
        self.process_cpu.add(reading.process_cpu);
        let gpu = reading.gpu.as_ref();
        self.gpu_busy.add(gpu.and_then(|gpu| gpu.busy));
        self.unlisted_cpu.add(reading.unlisted_cpu);
        if let Some(busiest) = reading.others.first()
            && self
                .other_cpu_max
                .as_ref()
                .is_none_or(|most| busiest.cpu > most.cpu)
        {
            self.other_cpu_max = Some(busiest.clone());
        }
        self.thermal_worst = self.thermal_worst.max(reading.thermal);
        self.cpu_c_max = max(self.cpu_c_max, reading.cpu_c);
        self.gpu_c_max = max(self.gpu_c_max, gpu.and_then(|gpu| gpu.celsius));
        if let Some(hottest) = reading.temperatures.first()
            && self
                .hottest
                .as_ref()
                .is_none_or(|most| hottest.celsius > most.celsius)
        {
            self.hottest = Some(hottest.clone());
        }
        let any = |was: Option<bool>, now: Option<bool>| match (was, now) {
            (Some(was), Some(now)) => Some(was || now),
            (was, now) => was.or(now),
        };
        self.on_battery = any(self.on_battery, reading.on_battery);
        self.low_power = any(self.low_power, reading.low_power);
        self.memory_free_min = match (self.memory_free_min, reading.memory_free) {
            (Some(was), Some(now)) => Some(was.min(now)),
            (was, now) => was.or(now),
        };
        self.memory_pressure_worst = self.memory_pressure_worst.max(reading.memory_pressure);
    }
}

/// `value` to the thousandth, which is finer than any reading tells.
fn rounded(value: f32) -> f32 {
    (value * 1000.0).round() / 1000.0
}

/// The thread that reads the machine, and what it shares.
///
/// [`finish`](Self::finish) takes the last reading and ends the thread. Dropping it unfinished
/// does the same.
pub(crate) struct Watch {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

/// What the watching thread shares with the run and the tool API's connections.
pub(crate) struct Shared {
    state: Mutex<State>,
    /// Told as the run asks the thread to end.
    ending: Condvar,
}

#[derive(Default)]
struct State {
    ending: bool,
    start: Option<Reading>,
    /// The latest readings, at most [`KEPT`], oldest first. The start's is first until it's
    /// pushed out.
    kept: VecDeque<Reading>,
    summary: Summary,
    /// The reading as the run ended.
    end: Option<Reading>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        // A reading that panicked leaves the readings before it whole.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Readings for a test, as a run's thread would have kept them.
    #[cfg(all(test, feature = "dev"))]
    pub(crate) fn of(readings: &[Reading]) -> Arc<Self> {
        let shared = Arc::new(Self {
            state: Mutex::default(),
            ending: Condvar::new(),
        });
        let mut state = shared.lock();
        state.start = readings.first().cloned();
        for reading in readings {
            state.summary.add(reading);
            state.kept.push_back(reading.clone());
        }
        drop(state);
        shared
    }

    /// What the tool API's `system` answers: the start's reading, the latest `last` and the
    /// summary.
    #[cfg(feature = "dev")]
    pub(crate) fn readings(&self, last: usize) -> gg_api::system::Readings {
        let state = self.lock();
        let recent = state
            .kept
            .iter()
            .skip(state.kept.len().saturating_sub(last));
        gg_api::system::Readings {
            start: state.start.as_ref().map(Reading::api),
            now: state.kept.back().map(Reading::api),
            recent: recent.map(Reading::api).collect(),
            kept: state.kept.len(),
            run: state.summary.api(),
        }
    }
}

impl Watch {
    /// Starts the thread, for a run that started at `started`. `None`, after a warning, if the
    /// thread can't start.
    pub(crate) fn start(started: Instant) -> Option<Self> {
        let shared = Arc::new(Shared {
            state: Mutex::default(),
            ending: Condvar::new(),
        });
        let watching = shared.clone();
        let thread = thread::Builder::new()
            .name("gg-system".to_owned())
            .spawn(move || watch(&watching, started));
        match thread {
            Ok(thread) => Some(Self {
                shared,
                thread: Some(thread),
            }),
            Err(error) => {
                warn!(
                    code = gg_core::codes::ENGINE_SYSTEM.as_str(),
                    "Can't start the thread that reads the machine: {error}"
                );
                None
            }
        }
    }

    /// What the tool API reads.
    pub(crate) fn shared(&self) -> Arc<Shared> {
        self.shared.clone()
    }

    /// Takes the last reading and ends the thread, then logs `engine.system` with the summary.
    /// Returns the summary, the last reading's included.
    pub(crate) fn finish(mut self) -> Summary {
        self.end()
    }

    fn end(&mut self) -> Summary {
        let Some(thread) = self.thread.take() else {
            return self.shared.lock().summary.clone();
        };
        self.shared.lock().ending = true;
        self.shared.ending.notify_all();
        // A reading that panicked logged `log.panic`.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a thread that panicked leaves the readings it took"
        )]
        let _ = thread.join();
        let state = self.shared.lock();
        if let Some(end) = &state.end {
            log("end", end, Some(&state.summary));
        }
        state.summary.clone()
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.end();
    }
}

/// The watching thread: reads the machine until the run ends, then once more.
fn watch(shared: &Shared, started: Instant) {
    let mut reader = Reader::new();
    let mut wait = FIRST;
    loop {
        let state = shared.lock();
        let (state, _) = (shared.ending)
            .wait_timeout_while(state, wait, |state| !state.ending)
            .unwrap_or_else(PoisonError::into_inner);
        let ending = state.ending;
        drop(state);
        let reading = reader.read(started.elapsed());
        let mut state = shared.lock();
        if state.start.is_none() {
            log("start", &reading, None);
            state.start = Some(reading.clone());
        }
        state.summary.add(&reading);
        if ending {
            state.end = Some(reading);
            return;
        }
        if state.kept.len() == KEPT {
            state.kept.pop_front();
        }
        state.kept.push_back(reading);
        wait = EVERY;
    }
}

/// Reads the machine, keeping what the next reading's CPU figures start from.
struct Reader {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    os: Os,
    /// The machine's logical CPUs.
    cpus: f64,
    /// The CPUs' busy and whole time at the last reading, in the OS's units.
    cpu: Option<(u64, u64)>,
    /// Each process's CPU time at the last reading, in nanoseconds.
    times: HashMap<u32, u64>,
    /// The processes the OS listed last, with their CPU times.
    listed: Vec<(u32, u64)>,
    last: Instant,
}

impl Reader {
    /// Starts reading: what the first reading's CPU figures start from.
    fn new() -> Self {
        let cpus = thread::available_parallelism().map_or(1, |cpus| cpus.get());
        let mut reader = Self {
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
            os: Os::new(),
            cpus: cpus as f64,
            cpu: None,
            times: HashMap::new(),
            listed: Vec::new(),
            last: Instant::now(),
        };
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
        {
            reader.cpu = reader.os.cpu();
            reader.os.processes(&mut reader.listed);
            reader.times.extend(reader.listed.iter().copied());
        }
        reader
    }

    /// Reads the machine `at` into the run.
    fn read(&mut self, at: Duration) -> Reading {
        let now = Instant::now();
        let over = now.saturating_duration_since(self.last);
        self.last = now;
        let mut reading = Reading {
            at_ms: millis(at),
            over_ms: millis(over),
            ..Reading::default()
        };
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
        {
            let cpu = self.os.cpu();
            reading.cpu_busy = busy(self.cpu, cpu);
            self.cpu = cpu;
            self.listed.clear();
            self.os.processes(&mut self.listed);
            self.processes(&mut reading, over);
            self.os.read(&mut reading);
        }
        reading
            .temperatures
            .sort_by(|a, b| b.celsius.total_cmp(&a.celsius));
        reading.temperatures.truncate(SENSORS);
        reading
    }

    /// Reads the run's CPU, the busiest others' and what none of them took, from the processes
    /// just listed, over `over` since the last list.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    fn processes(&mut self, reading: &mut Reading, over: Duration) {
        let whole = over.as_nanos() as f64 * self.cpus;
        let own = std::process::id();
        let mut busiest: Vec<(u64, u32)> = Vec::new();
        let mut listed = 0u64;
        for &(pid, time) in &self.listed {
            // A process new since, or a PID taken again, took all its time since.
            let since = match self.times.get(&pid) {
                Some(&before) if before <= time => time - before,
                _ => time,
            };
            listed = listed.saturating_add(since);
            if pid == own {
                reading.process_cpu = fraction(since, whole);
            } else if since > 0 {
                busiest.push((since, pid));
            }
        }
        self.times.clear();
        self.times.extend(self.listed.iter().copied());
        if whole <= 0.0 {
            return;
        }
        reading.unlisted_cpu = (reading.cpu_busy.zip(fraction(listed, whole)))
            .map(|(busy, listed)| rounded((busy - listed).max(0.0)));
        busiest.sort_unstable_by(|a, b| b.cmp(a));
        for &(since, pid) in busiest.iter().take(OTHERS) {
            let (Some(name), Some(cpu)) = (self.os.name(pid), fraction(since, whole)) else {
                continue;
            };
            reading.others.push(Process { pid, name, cpu });
        }
    }
}

/// The fraction busy between two readings of the CPUs' busy and whole time.
fn busy(before: Option<(u64, u64)>, now: Option<(u64, u64)>) -> Option<f32> {
    let ((busy, whole), (busy_now, whole_now)) = (before?, now?);
    let whole = whole_now.checked_sub(whole).filter(|&whole| whole > 0)?;
    let busy = busy_now.saturating_sub(busy);
    fraction(busy, whole as f64)
}

/// `part` of `whole`, to the thousandth and at most 1. `None` for no whole.
fn fraction(part: u64, whole: f64) -> Option<f32> {
    (whole > 0.0).then(|| rounded((part as f64 / whole).min(1.0) as f32))
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Logs `engine.system` for a reading `at` the run's `start` or `end`, the end's with the run's
/// `summary`.
fn log(at: &'static str, reading: &Reading, summary: Option<&Summary>) {
    let other = |at: usize| reading.others.get(at);
    let hottest = reading.temperatures.first();
    let gpu = reading.gpu.as_ref();
    let load = |at: usize| shown(reading.load.map(|load| load[at]));
    // Of the summary, `None` for the start.
    let run = |of: fn(&Summary) -> Option<f32>| shown(summary.and_then(of));
    let busiest = summary.and_then(|summary| summary.other_cpu_max.as_ref());
    let message = match at {
        "start" => "The machine as the run started",
        _ => "The machine as the run ended",
    };
    info!(
        code = gg_core::codes::ENGINE_SYSTEM.as_str(),
        at,
        over_ms = reading.over_ms,
        cpu_busy = shown(reading.cpu_busy),
        load_1 = load(0),
        load_5 = load(1),
        load_15 = load(2),
        process_cpu = shown(reading.process_cpu),
        other_1 = other(0).map(|other| other.name.as_str()),
        other_1_cpu = shown(other(0).map(|other| other.cpu)),
        other_2 = other(1).map(|other| other.name.as_str()),
        other_2_cpu = shown(other(1).map(|other| other.cpu)),
        other_3 = other(2).map(|other| other.name.as_str()),
        other_3_cpu = shown(other(2).map(|other| other.cpu)),
        unlisted_cpu = shown(reading.unlisted_cpu),
        memory_used_bytes = reading.memory_used,
        memory_free_bytes = reading.memory_free,
        memory_pressure = reading.memory_pressure.map(Pressure::name),
        on_battery = reading.on_battery,
        battery = shown(reading.battery),
        low_power = reading.low_power,
        thermal = reading.thermal.map(Thermal::name),
        cpu_c = shown(reading.cpu_c),
        hottest = hottest.map(|hottest| hottest.name.as_str()),
        hottest_c = shown(hottest.map(|hottest| hottest.celsius)),
        gpu = gpu.and_then(|gpu| gpu.name.as_deref()),
        gpu_busy = shown(gpu.and_then(|gpu| gpu.busy)),
        gpu_c = shown(gpu.and_then(|gpu| gpu.celsius)),
        gpu_sm_mhz = gpu.and_then(|gpu| gpu.sm_mhz),
        gpu_watts = shown(gpu.and_then(|gpu| gpu.watts)),
        readings = summary.map(|summary| summary.readings),
        cpu_busy_min = run(|summary| summary.cpu_busy.min),
        cpu_busy_mean = run(|summary| summary.cpu_busy.mean()),
        cpu_busy_max = run(|summary| summary.cpu_busy.max),
        process_cpu_mean = run(|summary| summary.process_cpu.mean()),
        process_cpu_max = run(|summary| summary.process_cpu.max),
        unlisted_cpu_mean = run(|summary| summary.unlisted_cpu.mean()),
        unlisted_cpu_max = run(|summary| summary.unlisted_cpu.max),
        gpu_busy_mean = run(|summary| summary.gpu_busy.mean()),
        gpu_busy_max = run(|summary| summary.gpu_busy.max),
        other_cpu_max = shown(busiest.map(|busiest| busiest.cpu)),
        other_cpu_max_name = busiest.map(|busiest| busiest.name.as_str()),
        thermal_worst = summary.and_then(|summary| summary.thermal_worst.map(Thermal::name)),
        cpu_c_max = run(|summary| summary.cpu_c_max),
        gpu_c_max = run(|summary| summary.gpu_c_max),
        hottest_c_max = run(|summary| Some(summary.hottest.as_ref()?.celsius)),
        ran_on_battery = summary.and_then(|summary| summary.on_battery),
        ran_low_power = summary.and_then(|summary| summary.low_power),
        memory_free_min_bytes = summary.and_then(|summary| summary.memory_free_min),
        memory_pressure_worst =
            summary.and_then(|summary| summary.memory_pressure_worst.map(Pressure::name)),
        "{message}"
    );
}

/// `value` as a log shows it: an `f64` to the thousandth, which an `f32` doesn't print as.
pub(crate) fn shown(value: Option<f32>) -> Option<f64> {
    value.map(|value| (f64::from(value) * 1000.0).round() / 1000.0)
}

#[cfg(feature = "dev")]
impl Reading {
    /// As the tool API answers it.
    fn api(&self) -> gg_api::system::Reading {
        let gpu = self.gpu.as_ref().map(|gpu| gg_api::system::Gpu {
            name: gpu.name.clone(),
            busy: gpu.busy,
            celsius: gpu.celsius,
            sm_mhz: gpu.sm_mhz,
            watts: gpu.watts,
        });
        gg_api::system::Reading {
            at_ms: self.at_ms,
            over_ms: self.over_ms,
            cpu_busy: self.cpu_busy,
            load: self.load,
            process_cpu: self.process_cpu,
            others: self.others.iter().map(Process::api).collect(),
            unlisted_cpu: self.unlisted_cpu,
            memory_used: self.memory_used,
            memory_free: self.memory_free,
            memory_pressure: self.memory_pressure.map(Pressure::api),
            on_battery: self.on_battery,
            battery: self.battery,
            low_power: self.low_power,
            thermal: self.thermal.map(Thermal::api),
            cpu_c: self.cpu_c,
            temperatures: self.temperatures.iter().map(Temperature::api).collect(),
            gpu,
        }
    }
}

#[cfg(feature = "dev")]
impl Process {
    fn api(&self) -> gg_api::system::Process {
        gg_api::system::Process {
            pid: self.pid,
            name: self.name.clone(),
            cpu: self.cpu,
        }
    }
}

#[cfg(feature = "dev")]
impl Temperature {
    fn api(&self) -> gg_api::system::Temperature {
        gg_api::system::Temperature {
            name: self.name.clone(),
            celsius: self.celsius,
        }
    }
}

#[cfg(feature = "dev")]
impl Thermal {
    fn api(self) -> gg_api::system::Thermal {
        use gg_api::system::Thermal as Api;
        match self {
            Self::Nominal => Api::Nominal,
            Self::Moderate => Api::Moderate,
            Self::Heavy => Api::Heavy,
            Self::Trapping => Api::Trapping,
            Self::Sleeping => Api::Sleeping,
        }
    }
}

#[cfg(feature = "dev")]
impl Pressure {
    fn api(self) -> gg_api::system::Pressure {
        use gg_api::system::Pressure as Api;
        match self {
            Self::Normal => Api::Normal,
            Self::Warn => Api::Warn,
            Self::Critical => Api::Critical,
        }
    }
}

#[cfg(feature = "dev")]
impl Spread {
    fn api(&self) -> gg_api::system::Spread {
        gg_api::system::Spread {
            min: self.min,
            mean: self.mean(),
            max: self.max,
        }
    }
}

#[cfg(feature = "dev")]
impl Summary {
    fn api(&self) -> gg_api::system::Summary {
        gg_api::system::Summary {
            readings: self.readings,
            cpu_busy: self.cpu_busy.api(),
            process_cpu: self.process_cpu.api(),
            gpu_busy: self.gpu_busy.api(),
            unlisted_cpu: self.unlisted_cpu.api(),
            other_cpu_max: self.other_cpu_max.as_ref().map(Process::api),
            thermal_worst: self.thermal_worst.map(Thermal::api),
            cpu_c_max: self.cpu_c_max,
            gpu_c_max: self.gpu_c_max,
            hottest: self.hottest.as_ref().map(Temperature::api),
            on_battery: self.on_battery,
            low_power: self.low_power,
            memory_free_min: self.memory_free_min,
            memory_pressure_worst: self.memory_pressure_worst.map(Pressure::api),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A summary keeps each figure's least, mean and most, the worst heat and pressure, the
    /// hottest sensor and the busiest other process, and whether any reading ran on the battery.
    #[test]
    fn a_summary_keeps_the_worst_and_the_spread_of_its_readings() {
        let reading = |busy, other: f32, thermal, celsius, on_battery| Reading {
            cpu_busy: Some(busy),
            others: vec![Process {
                pid: 7,
                name: format!("other {other}"),
                cpu: other,
            }],
            thermal,
            temperatures: vec![Temperature {
                name: format!("sensor {celsius}"),
                celsius,
            }],
            on_battery,
            memory_free: Some((busy * 100.0) as u64),
            ..Reading::default()
        };
        let mut summary = Summary::default();
        for reading in [
            reading(0.25, 0.1, Some(Thermal::Nominal), 60.0, Some(false)),
            reading(0.75, 0.4, Some(Thermal::Heavy), 80.0, None),
            reading(0.5, 0.2, Some(Thermal::Moderate), 70.0, Some(true)),
        ] {
            summary.add(&reading);
        }
        assert_eq!(summary.readings, 3);
        let busy = summary.cpu_busy;
        assert_eq!(
            (busy.min, busy.mean(), busy.max),
            (Some(0.25), Some(0.5), Some(0.75))
        );
        assert_eq!(summary.thermal_worst, Some(Thermal::Heavy));
        let busiest = summary.other_cpu_max.expect("another process");
        assert_eq!((busiest.name.as_str(), busiest.cpu), ("other 0.4", 0.4));
        let hottest = summary.hottest.expect("a sensor");
        assert_eq!(
            (hottest.name.as_str(), hottest.celsius),
            ("sensor 80", 80.0)
        );
        assert_eq!(summary.on_battery, Some(true));
        assert_eq!(summary.memory_free_min, Some(25));
        // What no reading says stays unsaid.
        assert_eq!((summary.low_power, summary.gpu_busy.mean()), (None, None));
    }

    /// The CPUs' busy fraction comes from what their busy and whole times grew by. A whole that
    /// didn't grow gives none.
    #[test]
    fn the_busy_fraction_is_what_busy_time_grew_by_of_what_the_whole_grew_by() {
        assert_eq!(busy(Some((100, 1000)), Some((350, 2000))), Some(0.25));
        assert_eq!(busy(Some((100, 1000)), Some((100, 1000))), None);
        assert_eq!(busy(None, Some((100, 1000))), None);
        assert_eq!(fraction(3, 2.0), Some(1.0));
        assert_eq!(fraction(1, 3.0), Some(0.333));
        assert_eq!(Thermal::of(3), Some(Thermal::Trapping));
        assert_eq!(Thermal::of(9), None);
        assert_eq!(Pressure::of(4), Some(Pressure::Critical));
        assert_eq!(Pressure::of(3), None);
    }

    /// The thread reads the machine as the run starts and as it ends, and the summary counts both.
    /// It changes nothing, so it runs on any machine; what each reading says isn't checked.
    #[test]
    fn the_thread_reads_as_the_run_starts_and_ends() {
        let watch = Watch::start(Instant::now()).expect("the thread");
        let summary = watch.finish();
        assert!(summary.readings >= 1, "{summary:?}");
        #[cfg(feature = "dev")]
        assert_eq!(KEPT, gg_api::system::KEPT_READINGS);
    }
}
