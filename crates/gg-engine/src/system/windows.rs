//! Windows' readings, from kernel32, and NVML's for an NVIDIA GPU.
//!
//! Windows has no load average, and no temperature or thermal state without admin or a driver.

use std::mem;

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, GetSystemTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

use super::Reading;
use super::nvml::Nvml;

/// A process's executable's name, as Toolhelp lists it: UTF-16, NUL-terminated.
type Exe = [u16; 260];

/// What Windows' readings keep between them.
pub(super) struct Os {
    nvml: Option<Nvml>,
    /// The processes listed last, by PID, with their executables' names.
    names: Vec<(u32, Exe)>,
}

impl Os {
    pub(super) fn new() -> Self {
        Self {
            nvml: Nvml::load(),
            names: Vec::new(),
        }
    }

    /// The CPUs' busy and whole time since the machine started, in 100 ns.
    pub(super) fn cpu(&self) -> Option<(u64, u64)> {
        let (mut idle, mut kernel, mut user) = (FILETIME_ZERO, FILETIME_ZERO, FILETIME_ZERO);
        // SAFETY: each pointer is a `FILETIME` the function fills.
        let read = unsafe { GetSystemTimes(&raw mut idle, &raw mut kernel, &raw mut user) };
        if read == 0 {
            return None;
        }
        // Kernel time counts the idle time.
        let whole = ticks(kernel) + ticks(user);
        Some((whole.saturating_sub(ticks(idle)), whole))
    }

    /// Lists each process this user may query, with its CPU time in nanoseconds.
    pub(super) fn processes(&mut self, listed: &mut Vec<(u32, u64)>) {
        self.names.clear();
        // SAFETY: a snapshot of the processes, closed below.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return;
        }
        // SAFETY: an all-zero entry is valid, and `dwSize` says which struct it is.
        let mut entry: PROCESSENTRY32W = unsafe { mem::zeroed() };
        entry.dwSize = mem::size_of::<PROCESSENTRY32W>() as u32;
        // SAFETY: `snapshot` is open, and `entry` the struct its size says.
        let mut more = unsafe { Process32FirstW(snapshot, &raw mut entry) } != 0;
        while more {
            let pid = entry.th32ProcessID;
            // The idle process, which isn't one.
            if pid != 0
                && let Some(nanos) = cpu_time(pid)
            {
                listed.push((pid, nanos));
                self.names.push((pid, entry.szExeFile));
            }
            // SAFETY: as for the first.
            more = unsafe { Process32NextW(snapshot, &raw mut entry) } != 0;
        }
        // SAFETY: the snapshot is open, and closed once.
        unsafe { CloseHandle(snapshot) };
    }

    /// Process `pid`'s executable's name, as the last list had it.
    pub(super) fn name(&self, pid: u32) -> Option<String> {
        let (_, exe) = self.names.iter().find(|&&(listed, _)| listed == pid)?;
        let length = exe.iter().position(|&unit| unit == 0).unwrap_or(exe.len());
        Some(String::from_utf16_lossy(&exe[..length]))
    }

    /// Reads what the CPU figures don't need: memory, power and the GPU.
    pub(super) fn read(&self, reading: &mut Reading) {
        // SAFETY: an all-zero status is valid, and `dwLength` says which struct it is.
        let mut memory: MEMORYSTATUSEX = unsafe { mem::zeroed() };
        memory.dwLength = mem::size_of::<MEMORYSTATUSEX>() as u32;
        // SAFETY: `memory` is the struct its length says.
        if unsafe { GlobalMemoryStatusEx(&raw mut memory) } != 0 {
            reading.memory_used = Some(memory.ullTotalPhys.saturating_sub(memory.ullAvailPhys));
            reading.memory_free = Some(memory.ullAvailPhys);
        }
        // SAFETY: an all-zero status is valid.
        let mut power: SYSTEM_POWER_STATUS = unsafe { mem::zeroed() };
        // SAFETY: `power` is the struct the function fills.
        if unsafe { GetSystemPowerStatus(&raw mut power) } != 0 {
            (reading.on_battery, reading.battery, reading.low_power) = self::power(&power);
        }
        reading.gpu = self.nvml.as_ref().map(Nvml::read);
    }
}

const FILETIME_ZERO: FILETIME = FILETIME {
    dwLowDateTime: 0,
    dwHighDateTime: 0,
};

/// A `FILETIME`'s count of 100 ns.
fn ticks(time: FILETIME) -> u64 {
    u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)
}

/// Process `pid`'s CPU time in nanoseconds. `None` if this user may not query it.
fn cpu_time(pid: u32) -> Option<u64> {
    // SAFETY: a handle to query the process, closed below.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process == 0 {
        return None;
    }
    let mut times = [FILETIME_ZERO; 4];
    let [created, exited, kernel, user] = &mut times;
    // SAFETY: the handle is open, and each pointer a `FILETIME` the function fills.
    let read = unsafe { GetProcessTimes(process, created, exited, kernel, user) } != 0;
    // SAFETY: the handle is open, and closed once.
    unsafe { CloseHandle(process) };
    let [_, _, kernel, user] = times;
    read.then(|| (ticks(kernel) + ticks(user)).saturating_mul(100))
}

/// Whether the machine runs on its battery, the battery's charge and whether battery saver is on.
fn power(status: &SYSTEM_POWER_STATUS) -> (Option<bool>, Option<f32>, Option<bool>) {
    // 255 is unknown, for each.
    let on_battery = match status.ACLineStatus {
        0 => Some(true),
        1 => Some(false),
        _ => None,
    };
    // Flag 128 is no system battery.
    let has_battery = status.BatteryFlag != 128 && status.BatteryFlag != 255;
    let charge = (has_battery && status.BatteryLifePercent <= 100)
        .then(|| f32::from(status.BatteryLifePercent) / 100.0);
    (on_battery, charge, Some(status.SystemStatusFlag == 1))
}
