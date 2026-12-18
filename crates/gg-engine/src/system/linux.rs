//! Linux's readings, from `/proc` and `/sys`, and NVML's for an NVIDIA GPU.
//!
//! The parsers build everywhere, so their tests run on every OS.

#[cfg(target_os = "linux")]
use std::fs;
#[cfg(target_os = "linux")]
use std::path::Path;

use super::Temperature;
#[cfg(target_os = "linux")]
use super::nvml::Nvml;
#[cfg(target_os = "linux")]
use super::{Gpu, Reading, rounded};

/// The drivers and thermal zones whose sensors are the CPU's.
const CPU_SENSORS: [&str; 7] = [
    "coretemp",
    "cpu-thermal",
    "cpu_thermal",
    "k10temp",
    "soc_thermal",
    "x86_pkg_temp",
    "zenpower",
];

/// What Linux's readings keep between them.
#[cfg(target_os = "linux")]
pub(super) struct Os {
    /// Clock ticks per second, which `/proc`'s CPU times count.
    ticks: u64,
    nvml: Option<Nvml>,
    text: String,
}

/// The system's clock ticks per second (`_SC_CLK_TCK`).
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn clock_ticks() -> libc::c_long {
    // SAFETY: `sysconf(_SC_CLK_TCK)` reads a process-wide kernel constant with no pointer
    // arguments.
    unsafe { libc::sysconf(libc::_SC_CLK_TCK) }
}

#[cfg(target_os = "linux")]
impl Os {
    pub(super) fn new() -> Self {
        Self {
            ticks: u64::try_from(clock_ticks())
                .ok()
                .filter(|&ticks| ticks > 0)
                .unwrap_or(100),
            nvml: Nvml::load(),
            text: String::new(),
        }
    }

    /// The CPUs' busy and whole ticks since the machine started.
    pub(super) fn cpu(&mut self) -> Option<(u64, u64)> {
        self.read_to("/proc/stat").then(|| cpu(&self.text))?
    }

    /// Lists each process with its CPU time in nanoseconds.
    pub(super) fn processes(&mut self, listed: &mut Vec<(u32, u64)>) {
        let Ok(entries) = fs::read_dir("/proc") else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(pid) = name.to_str().and_then(|name| name.parse::<u32>().ok()) else {
                continue;
            };
            if !self.read_to(&format!("/proc/{pid}/stat")) {
                continue;
            }
            if let Some(ticks) = process_ticks(&self.text) {
                let nanos = u128::from(ticks) * 1_000_000_000 / u128::from(self.ticks);
                listed.push((pid, u64::try_from(nanos).unwrap_or(u64::MAX)));
            }
        }
    }

    /// Process `pid`'s name, which Linux cuts at 15 bytes.
    pub(super) fn name(&self, pid: u32) -> Option<String> {
        let name = fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
        Some(name.trim_end().to_owned())
    }

    /// Reads what the CPU figures don't need: load, memory, power, heat and the GPU.
    pub(super) fn read(&mut self, reading: &mut Reading) {
        if self.read_to("/proc/loadavg") {
            reading.load = load(&self.text).map(|load| load.map(rounded));
        }
        if self.read_to("/proc/meminfo")
            && let Some((total, available)) = memory(&self.text)
        {
            reading.memory_used = Some(total.saturating_sub(available));
            reading.memory_free = Some(available);
        }
        let supplies = supplies();
        (reading.on_battery, reading.battery) = power(&supplies);
        if self.read_to("/sys/firmware/acpi/platform_profile") {
            reading.low_power = Some(low_power(&self.text));
        }
        (reading.temperatures, reading.cpu_c) = temperatures();
        reading.gpu = match &self.nvml {
            Some(nvml) => Some(nvml.read()),
            None => amd_busy().map(|busy| Gpu {
                busy: Some(busy),
                ..Gpu::default()
            }),
        };
    }

    /// Reads file `path` into `self.text`. False if it can't.
    fn read_to(&mut self, path: &str) -> bool {
        use std::io::Read;
        self.text.clear();
        fs::File::open(path).is_ok_and(|mut file| file.read_to_string(&mut self.text).is_ok())
    }
}

/// The power supplies the machine runs on, not its devices' such as a mouse's battery.
#[cfg(target_os = "linux")]
fn supplies() -> Vec<Supply> {
    let Ok(entries) = fs::read_dir("/sys/class/power_supply") else {
        return Vec::new();
    };
    let read = |dir: &Path, file: &str| {
        let text = fs::read_to_string(dir.join(file)).ok()?;
        Some(text.trim().to_owned())
    };
    let mut supplies = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if read(&dir, "scope").as_deref() == Some("Device") {
            continue;
        }
        let Some(kind) = read(&dir, "type") else {
            continue;
        };
        supplies.push(Supply {
            battery: kind == "Battery",
            online: read(&dir, "online").map(|online| online == "1"),
            capacity: read(&dir, "capacity").and_then(|capacity| capacity.parse().ok()),
            discharging: read(&dir, "status").as_deref() == Some("Discharging"),
        });
    }
    supplies
}

/// hwmon's sensors, or the thermal zones' without them, and the hottest of the CPU's.
#[cfg(target_os = "linux")]
fn temperatures() -> (Vec<Temperature>, Option<f32>) {
    let mut sensors = Vec::new();
    let read = |path: &Path| fs::read_to_string(path).ok();
    for entry in fs::read_dir("/sys/class/hwmon")
        .into_iter()
        .flatten()
        .flatten()
    {
        let dir = entry.path();
        let Some(driver) = read(&dir.join("name")) else {
            continue;
        };
        let driver = driver.trim();
        for file in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let file = file.file_name();
            let Some(input) = file.to_str().and_then(|file| file.strip_suffix("_input")) else {
                continue;
            };
            if !input.starts_with("temp") {
                continue;
            }
            let Some(celsius) = read(&dir.join(&file)).and_then(|text| celsius(&text)) else {
                continue;
            };
            let label = read(&dir.join(format!("{input}_label")));
            let label = label.as_deref().map_or(input, str::trim);
            sensors.push((driver.to_owned(), format!("{driver} {label}"), celsius));
        }
    }
    if sensors.is_empty() {
        for entry in fs::read_dir("/sys/class/thermal")
            .into_iter()
            .flatten()
            .flatten()
        {
            let dir = entry.path();
            let zone = entry.file_name();
            if !zone
                .to_str()
                .is_some_and(|zone| zone.starts_with("thermal_zone"))
            {
                continue;
            }
            let (Some(kind), Some(celsius)) = (
                read(&dir.join("type")),
                read(&dir.join("temp")).and_then(|text| celsius(&text)),
            ) else {
                continue;
            };
            let kind = kind.trim().to_owned();
            sensors.push((kind.clone(), kind, celsius));
        }
    }
    hottest(sensors)
}

/// How busy an AMD GPU is, which its driver says in sysfs.
#[cfg(target_os = "linux")]
fn amd_busy() -> Option<f32> {
    for entry in fs::read_dir("/sys/class/drm").ok()?.flatten() {
        let busy = fs::read_to_string(entry.path().join("device/gpu_busy_percent"));
        if let Some(busy) = busy.ok().and_then(|busy| busy.trim().parse::<f32>().ok()) {
            return Some(rounded((busy / 100.0).clamp(0.0, 1.0)));
        }
    }
    None
}

/// A power supply, as `/sys/class/power_supply` has it.
#[derive(Debug, Default)]
pub(super) struct Supply {
    battery: bool,
    /// Whether mains, USB or another source powers the machine. A battery has none.
    online: Option<bool>,
    /// A battery's charge, in percent.
    capacity: Option<f32>,
    discharging: bool,
}

/// Whether the machine runs on its battery, and the battery's charge, 0 to 1.
///
/// Without a supply that says it's online, a discharging battery says the machine runs on it.
pub(super) fn power(supplies: &[Supply]) -> (Option<bool>, Option<f32>) {
    let battery = supplies.iter().find(|supply| supply.battery);
    let charge = battery.and_then(|battery| battery.capacity);
    let charge = charge.map(|charge| (charge / 100.0).clamp(0.0, 1.0));
    let mut sources = supplies.iter().filter_map(|supply| supply.online);
    let on_battery = match sources.next() {
        Some(online) => Some(!online && !sources.any(|online| online)),
        None => battery.map(|battery| battery.discharging),
    };
    (on_battery, charge)
}

/// The busy and whole ticks of `/proc/stat`'s `cpu` line, over all CPUs.
///
/// Whole counts user, nice, system, idle, iowait, irq, softirq and steal. Busy is whole less
/// idle and iowait. Guests' time is already in user and nice.
pub(super) fn cpu(stat: &str) -> Option<(u64, u64)> {
    let line = stat.lines().find(|line| line.starts_with("cpu "))?;
    let mut ticks = [0u64; 8];
    let mut fields = line.split_whitespace().skip(1);
    for tick in &mut ticks {
        *tick = fields.next()?.parse().ok()?;
    }
    let whole: u64 = ticks.iter().sum();
    let idle = ticks[3] + ticks[4];
    Some((whole - idle, whole))
}

/// The user and system ticks of `/proc/<pid>/stat`, summed.
///
/// The process's name, in parentheses, may hold spaces and parentheses, so the fields count
/// from its last `)`.
pub(super) fn process_ticks(stat: &str) -> Option<u64> {
    let (_, fields) = stat.rsplit_once(')')?;
    let mut fields = fields.split_whitespace().skip(11);
    let user: u64 = fields.next()?.parse().ok()?;
    let system: u64 = fields.next()?.parse().ok()?;
    Some(user + system)
}

/// `/proc/loadavg`'s averages over 1, 5 and 15 minutes.
pub(super) fn load(text: &str) -> Option<[f32; 3]> {
    let mut fields = text.split_whitespace();
    let mut load = [0.0; 3];
    for average in &mut load {
        *average = fields.next()?.parse().ok()?;
    }
    Some(load)
}

/// `/proc/meminfo`'s total and available memory, in bytes.
pub(super) fn memory(text: &str) -> Option<(u64, u64)> {
    let field = |name: &str| {
        let line = text.lines().find_map(|line| line.strip_prefix(name))?;
        let kib: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
        Some(kib * 1024)
    };
    Some((field("MemTotal:")?, field("MemAvailable:")?))
}

/// Whether the ACPI platform profile saves power.
pub(super) fn low_power(profile: &str) -> bool {
    matches!(profile.trim(), "low-power" | "quiet" | "cool")
}

/// A sensor's file, in thousandths of a °C, as °C. `None` for what no sensor reads, which some
/// drivers give for a sensor that's absent.
pub(super) fn celsius(text: &str) -> Option<f32> {
    let millis: i64 = text.trim().parse().ok()?;
    let celsius = millis as f32 / 1000.0;
    (-50.0..150.0).contains(&celsius).then_some(celsius)
}

/// The sensors, each its driver's, its name and °C, hottest first, and the hottest of the CPU's.
pub(super) fn hottest(sensors: Vec<(String, String, f32)>) -> (Vec<Temperature>, Option<f32>) {
    let cpu = sensors
        .iter()
        .filter(|(driver, _, _)| CPU_SENSORS.contains(&driver.as_str()))
        .map(|&(_, _, celsius)| celsius)
        .reduce(f32::max);
    let mut sensors: Vec<Temperature> = sensors
        .into_iter()
        .map(|(_, name, celsius)| Temperature { name, celsius })
        .collect();
    sensors.sort_by(|a, b| b.celsius.total_cmp(&a.celsius));
    (sensors, cpu)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_stat_gives_the_cpus_busy_and_whole_ticks() {
        let stat = "cpu  4705 150 1120 16250 520 0 30 5 0 0\n\
                    cpu0 2000 70 500 8000 260 0 15 2 0 0\n\
                    intr 114930548 113199788 3 0 5 263 0 4\n";
        let whole = 4705 + 150 + 1120 + 16250 + 520 + 30 + 5;
        assert_eq!(cpu(stat), Some((whole - 16250 - 520, whole)));
        assert_eq!(cpu("cpu0 1 2 3\n"), None);
    }

    /// A name with spaces and parentheses doesn't shift the fields.
    #[test]
    fn a_process_stat_gives_its_user_and_system_ticks() {
        let stat = "1234 (Web (Content) 2) S 1 1234 1234 0 -1 4194560 1500 0 0 0 \
                    730 215 0 0 20 0 12 0 4321 123456789 2048 18446744073709551615";
        assert_eq!(process_ticks(stat), Some(945));
        assert_eq!(process_ticks("1234 (cut short) S 1"), None);
    }

    #[test]
    fn loadavg_and_meminfo_parse() {
        assert_eq!(
            load("0.52 1.07 1.20 2/1032 44567\n"),
            Some([0.52, 1.07, 1.2])
        );
        let meminfo = "MemTotal:       16303428 kB\n\
                       MemFree:         1209836 kB\n\
                       MemAvailable:    9137220 kB\n\
                       Buffers:          408696 kB\n";
        assert_eq!(memory(meminfo), Some((16_303_428 * 1024, 9_137_220 * 1024)));
        assert_eq!(memory("MemTotal: 1 kB\n"), None);
    }

    /// A source online means mains, even beside a discharging battery's word. Without a source,
    /// the battery's status says; without either, nothing does.
    #[test]
    fn power_supplies_say_whether_the_machine_runs_on_its_battery() {
        let battery = |discharging| Supply {
            battery: true,
            capacity: Some(80.0),
            discharging,
            ..Supply::default()
        };
        let mains = |online| Supply {
            online: Some(online),
            ..Supply::default()
        };
        assert_eq!(
            power(&[mains(false), battery(true)]),
            (Some(true), Some(0.8))
        );
        assert_eq!(
            power(&[mains(true), mains(false), battery(true)]),
            (Some(false), Some(0.8))
        );
        assert_eq!(power(&[battery(false)]), (Some(false), Some(0.8)));
        assert_eq!(power(&[mains(true)]), (Some(false), None));
        assert_eq!(power(&[]), (None, None));
        assert!(low_power("low-power\n") && !low_power("balanced\n"));
    }

    #[test]
    fn sensors_read_in_celsius_and_the_cpus_are_known_by_driver() {
        assert_eq!(celsius("45250\n"), Some(45.25));
        assert_eq!(celsius("-273150\n"), None);
        assert_eq!(celsius("n/a"), None);
        let sensor =
            |driver: &str, name: &str, celsius| (driver.to_owned(), name.to_owned(), celsius);
        let (sensors, cpu) = hottest(vec![
            sensor("coretemp", "coretemp Package id 0", 61.0),
            sensor("nvme", "nvme Composite", 44.0),
            sensor("amdgpu", "amdgpu edge", 72.0),
            sensor("coretemp", "coretemp Core 3", 64.0),
        ]);
        assert_eq!(cpu, Some(64.0));
        let names: Vec<&str> = sensors.iter().map(|sensor| sensor.name.as_str()).collect();
        let hottest_first = [
            "amdgpu edge",
            "coretemp Core 3",
            "coretemp Package id 0",
            "nvme Composite",
        ];
        assert_eq!(names, hottest_first);
    }
}
