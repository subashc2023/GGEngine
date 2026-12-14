//! macOS's readings: Mach's host statistics, libproc, IOKit's power sources and accelerator, and
//! the thermal pressure that `notify(3)` posts.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::{self, MaybeUninit};
use std::ptr;

use objc2_foundation::NSProcessInfo;

use super::{Gpu, Pressure, Reading, Thermal, rounded};

type CFTypeRef = *const c_void;
type CFIndex = isize;
type IoObject = libc::mach_port_t;

/// `kCFStringEncodingUTF8`.
const UTF8: u32 = 0x0800_0100;

/// `kCFNumberDoubleType`.
const DOUBLE: CFIndex = 13;

/// `kOSThermalNotificationPressureLevelName`, from `OSThermalNotification.h`.
const THERMAL_PRESSURE: &CStr = c"com.apple.system.thermalpressurelevel";

/// `mach_timebase_info_data_t`.
#[repr(C)]
#[derive(Default)]
struct Timebase {
    numer: u32,
    denom: u32,
}

// libc's own declarations of these three are deprecated in favor of the mach2 crate.
unsafe extern "C" {
    static mach_task_self_: libc::mach_port_t;
    fn mach_host_self() -> libc::mach_port_t;
    fn mach_timebase_info(info: *mut Timebase) -> libc::kern_return_t;
    fn notify_register_check(name: *const c_char, token: *mut c_int) -> u32;
    fn notify_get_state(token: c_int, state: *mut u64) -> u32;
    fn notify_cancel(token: c_int) -> u32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringCreateWithCString(
        allocator: CFTypeRef,
        text: *const c_char,
        encoding: u32,
    ) -> CFTypeRef;
    fn CFStringGetCString(
        string: CFTypeRef,
        buffer: *mut c_char,
        size: CFIndex,
        encoding: u32,
    ) -> u8;
    fn CFRelease(object: CFTypeRef);
    fn CFEqual(a: CFTypeRef, b: CFTypeRef) -> u8;
    fn CFGetTypeID(object: CFTypeRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFDictionaryGetTypeID() -> usize;
    fn CFDictionaryGetValue(dictionary: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
    fn CFNumberGetValue(number: CFTypeRef, kind: CFIndex, value: *mut c_void) -> u8;
    fn CFArrayGetCount(array: CFTypeRef) -> CFIndex;
    fn CFArrayGetValueAtIndex(array: CFTypeRef, at: CFIndex) -> CFTypeRef;
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPSCopyPowerSourcesInfo() -> CFTypeRef;
    fn IOPSCopyPowerSourcesList(blob: CFTypeRef) -> CFTypeRef;
    fn IOPSGetPowerSourceDescription(blob: CFTypeRef, source: CFTypeRef) -> CFTypeRef;
    fn IOPSGetProvidingPowerSourceType(blob: CFTypeRef) -> CFTypeRef;
    fn IOServiceMatching(name: *const c_char) -> *mut c_void;
    fn IOServiceGetMatchingServices(
        main: libc::mach_port_t,
        matching: *mut c_void,
        iterator: *mut IoObject,
    ) -> libc::kern_return_t;
    fn IOIteratorNext(iterator: IoObject) -> IoObject;
    fn IORegistryEntryCreateCFProperty(
        entry: IoObject,
        key: CFTypeRef,
        allocator: CFTypeRef,
        options: u32,
    ) -> CFTypeRef;
    fn IOObjectRelease(object: IoObject) -> libc::kern_return_t;
}

/// A Core Foundation object this module holds a reference to, which it releases as it drops.
struct Owned(CFTypeRef);

impl Owned {
    /// Takes `object`, which a function named Create or Copy returned. `None` for null.
    fn of(object: CFTypeRef) -> Option<Self> {
        // Not `then_some`, which would make and drop an `Owned` of null: `CFRelease` crashes on
        // null.
        (!object.is_null()).then(|| Self(object))
    }

    /// A string of `text`.
    fn text(text: &CStr) -> Option<Self> {
        // SAFETY: `text` is NUL-terminated UTF-8; a null allocator is the default one.
        Self::of(unsafe { CFStringCreateWithCString(ptr::null(), text.as_ptr(), UTF8) })
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: `self` holds a reference, from a Create or Copy, that nothing else releases.
        unsafe { CFRelease(self.0) }
    }
}

/// The keys of the dictionaries IOKit answers, made once.
struct Keys {
    kind: Owned,
    internal_battery: Owned,
    battery_power: Owned,
    current: Owned,
    most: Owned,
    statistics: Owned,
    utilization: Owned,
    model: Owned,
}

impl Keys {
    fn new() -> Option<Self> {
        Some(Self {
            kind: Owned::text(c"Type")?,
            internal_battery: Owned::text(c"InternalBattery")?,
            battery_power: Owned::text(c"Battery Power")?,
            current: Owned::text(c"Current Capacity")?,
            most: Owned::text(c"Max Capacity")?,
            statistics: Owned::text(c"PerformanceStatistics")?,
            utilization: Owned::text(c"Device Utilization %")?,
            model: Owned::text(c"model")?,
        })
    }
}

/// What macOS's readings keep between them.
pub(super) struct Os {
    host: libc::mach_port_t,
    timebase: Timebase,
    /// Physical memory, in bytes.
    memory: Option<u64>,
    page: u64,
    /// The thermal pressure's notification, if it registered.
    thermal: Option<c_int>,
    keys: Option<Keys>,
    /// The GPU's registry entry, if one has performance statistics.
    accelerator: Option<IoObject>,
    gpu_name: Option<String>,
    pids: Vec<c_int>,
}

impl Os {
    pub(super) fn new() -> Self {
        // SAFETY: `mach_host_self` takes nothing and returns a send right to the host's port.
        let host = unsafe { mach_host_self() };
        let mut timebase = Timebase::default();
        // SAFETY: `timebase` is the struct the function fills.
        let timed = unsafe { mach_timebase_info(&raw mut timebase) } == 0;
        if !timed || timebase.denom == 0 {
            timebase = Timebase { numer: 1, denom: 1 };
        }
        let mut token: c_int = 0;
        // SAFETY: the name is NUL-terminated, and `token` is where the function writes.
        let registered =
            unsafe { notify_register_check(THERMAL_PRESSURE.as_ptr(), &raw mut token) };
        // SAFETY: `sysconf` takes any name.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let keys = Keys::new();
        let accelerator = keys.as_ref().and_then(accelerator);
        let gpu_name = keys.as_ref().zip(accelerator).and_then(|(keys, entry)| {
            // SAFETY: `entry` is a registry entry this module holds, and the key a string.
            let model =
                unsafe { IORegistryEntryCreateCFProperty(entry, keys.model.0, ptr::null(), 0) };
            // SAFETY: an `Owned` is a valid object.
            unsafe { string(Owned::of(model)?.0) }
        });
        Self {
            host,
            timebase,
            memory: sysctl::<u64>(c"hw.memsize"),
            page: u64::try_from(page).unwrap_or(4096),
            thermal: (registered == 0).then_some(token),
            keys,
            accelerator,
            gpu_name,
            pids: Vec::new(),
        }
    }

    /// The CPUs' busy and whole ticks since the machine started.
    ///
    /// Each CPU's own ticks, summed. The host's sum (`HOST_CPU_LOAD_INFO`) lags by up to a second
    /// while CPUs idle.
    pub(super) fn cpu(&self) -> Option<(u64, u64)> {
        let mut cpus: libc::natural_t = 0;
        let mut info: libc::processor_info_array_t = ptr::null_mut();
        let mut length: libc::mach_msg_type_number_t = 0;
        // SAFETY: each pointer is where the function writes. The kernel maps `info`, of `length`
        // integers, into this task, and it's deallocated below.
        let status = unsafe {
            libc::host_processor_info(
                self.host,
                libc::PROCESSOR_CPU_LOAD_INFO,
                &raw mut cpus,
                &raw mut info,
                &raw mut length,
            )
        };
        if status != 0 || info.is_null() {
            return None;
        }
        // SAFETY: `info` holds `length` integers.
        let ticks = unsafe { std::slice::from_raw_parts(info, length as usize) };
        let (mut busy, mut whole) = (0, 0);
        // `CPU_STATE_USER`, `SYSTEM`, `IDLE` and `NICE`, which count up and wrap.
        for cpu in ticks.as_chunks::<4>().0 {
            let [user, system, idle, nice] = cpu.map(|tick| u64::from(tick as u32));
            busy += user + system + nice;
            whole += user + system + nice + idle;
        }
        let bytes = length as usize * mem::size_of::<libc::integer_t>();
        // SAFETY: `info` is the kernel's mapping of `bytes`, deallocated once, and `ticks`, which
        // borrows it, isn't read after.
        unsafe { libc::vm_deallocate(mach_task_self_, info as libc::vm_address_t, bytes) };
        Some((busy, whole))
    }

    /// Lists each process this user may read, with its CPU time in nanoseconds.
    pub(super) fn processes(&mut self, listed: &mut Vec<(u32, u64)>) {
        // SAFETY: a null buffer asks only how many processes there are.
        let count = unsafe { libc::proc_listallpids(ptr::null_mut(), 0) };
        let Ok(count) = usize::try_from(count) else {
            return;
        };
        // Room for processes that start between the calls.
        self.pids.resize(count + 64, 0);
        let bytes = c_int::try_from(self.pids.len() * mem::size_of::<c_int>()).unwrap_or(0);
        // SAFETY: the buffer holds `bytes` bytes of PIDs.
        let count = unsafe { libc::proc_listallpids(self.pids.as_mut_ptr().cast(), bytes) };
        let count = usize::try_from(count).unwrap_or(0).min(self.pids.len());
        let size = mem::size_of::<libc::proc_taskinfo>() as c_int;
        for &pid in &self.pids[..count] {
            let mut info = MaybeUninit::<libc::proc_taskinfo>::zeroed();
            // SAFETY: `info` is the flavor's struct, of `size` bytes.
            let read = unsafe {
                libc::proc_pidinfo(
                    pid,
                    libc::PROC_PIDTASKINFO,
                    0,
                    info.as_mut_ptr().cast(),
                    size,
                )
            };
            if read != size {
                continue;
            }
            // SAFETY: the call filled all `size` bytes.
            let info = unsafe { info.assume_init() };
            let ticks = u128::from(info.pti_total_user + info.pti_total_system);
            let timebase = &self.timebase;
            let nanos = ticks * u128::from(timebase.numer) / u128::from(timebase.denom);
            listed.push((pid as u32, u64::try_from(nanos).unwrap_or(u64::MAX)));
        }
    }

    /// Process `pid`'s name, which macOS cuts at 32 bytes.
    pub(super) fn name(&self, pid: u32) -> Option<String> {
        let mut name = [0u8; 64];
        let pid = c_int::try_from(pid).ok()?;
        // SAFETY: the buffer holds `name.len()` bytes.
        let length = unsafe { libc::proc_name(pid, name.as_mut_ptr().cast(), name.len() as u32) };
        let name = name.get(..usize::try_from(length).ok().filter(|&length| length > 0)?)?;
        Some(String::from_utf8_lossy(name).into_owned())
    }

    /// Reads what the CPU figures don't need: load, memory, power, heat and the GPU.
    pub(super) fn read(&self, reading: &mut Reading) {
        let mut load = [0f64; 3];
        // SAFETY: `load` holds the 3 averages asked for.
        if unsafe { libc::getloadavg(load.as_mut_ptr(), 3) } == 3 {
            reading.load = Some(load.map(|load| rounded(load as f32)));
        }
        self.memory(reading);
        reading.memory_pressure =
            sysctl::<i32>(c"kern.memorystatus_vm_pressure_level").and_then(Pressure::of);
        self.power(reading);
        reading.low_power = Some(objc2::rc::autoreleasepool(|_| {
            NSProcessInfo::processInfo().isLowPowerModeEnabled()
        }));
        if let Some(token) = self.thermal {
            let mut level = 0;
            // SAFETY: `token` is a registration this module holds, and `level` where it writes.
            if unsafe { notify_get_state(token, &raw mut level) } == 0 {
                reading.thermal = Thermal::of(level);
            }
        }
        self.gpu(reading);
    }

    /// Memory used as Activity Monitor counts it: apps', wired and compressed.
    fn memory(&self, reading: &mut Reading) {
        let mut stats = MaybeUninit::<libc::vm_statistics64>::zeroed();
        let mut count = libc::HOST_VM_INFO64_COUNT;
        // SAFETY: `stats` is the flavor's struct, of `count` integers.
        let status = unsafe {
            libc::host_statistics64(
                self.host,
                libc::HOST_VM_INFO64,
                stats.as_mut_ptr().cast(),
                &raw mut count,
            )
        };
        if status != 0 {
            return;
        }
        // SAFETY: the call filled what the kernel has, and the rest started zeroed.
        let stats = unsafe { stats.assume_init() };
        let apps = stats
            .internal_page_count
            .saturating_sub(stats.purgeable_count);
        let pages = u64::from(apps) + u64::from(stats.wire_count);
        let used = (pages + u64::from(stats.compressor_page_count)) * self.page;
        reading.memory_used = Some(used);
        reading.memory_free = self.memory.map(|memory| memory.saturating_sub(used));
    }

    fn power(&self, reading: &mut Reading) {
        let Some(keys) = &self.keys else {
            return;
        };
        // SAFETY: the function takes nothing and returns a blob to release.
        let Some(blob) = Owned::of(unsafe { IOPSCopyPowerSourcesInfo() }) else {
            return;
        };
        // SAFETY: `blob` is the power sources' blob. The type it returns is the blob's.
        let providing = unsafe { IOPSGetProvidingPowerSourceType(blob.0) };
        if !providing.is_null() {
            // SAFETY: both are strings.
            reading.on_battery = Some(unsafe { CFEqual(providing, keys.battery_power.0) } != 0);
        }
        // SAFETY: `blob` is the power sources' blob.
        let Some(list) = Owned::of(unsafe { IOPSCopyPowerSourcesList(blob.0) }) else {
            return;
        };
        // SAFETY: `list` is an array.
        let count = unsafe { CFArrayGetCount(list.0) };
        for at in 0..count {
            // SAFETY: `at` is within the array, whose values are power sources of `blob`. The
            // description is the blob's, and its values keys' strings and numbers.
            unsafe {
                let source = CFArrayGetValueAtIndex(list.0, at);
                let description = IOPSGetPowerSourceDescription(blob.0, source);
                if description.is_null() || CFGetTypeID(description) != CFDictionaryGetTypeID() {
                    continue;
                }
                let kind = CFDictionaryGetValue(description, keys.kind.0);
                if kind.is_null() || CFEqual(kind, keys.internal_battery.0) == 0 {
                    continue;
                }
                let current = number(CFDictionaryGetValue(description, keys.current.0));
                let most = number(CFDictionaryGetValue(description, keys.most.0));
                if let (Some(current), Some(most)) = (current, most)
                    && most > 0.0
                {
                    reading.battery = Some(rounded((current / most).clamp(0.0, 1.0) as f32));
                }
            }
            break;
        }
    }

    fn gpu(&self, reading: &mut Reading) {
        let (Some(keys), Some(entry)) = (&self.keys, self.accelerator) else {
            return;
        };
        // SAFETY: `entry` is a registry entry this module holds, and the key a string.
        let statistics =
            unsafe { IORegistryEntryCreateCFProperty(entry, keys.statistics.0, ptr::null(), 0) };
        let busy = Owned::of(statistics).and_then(|statistics| {
            // SAFETY: `statistics` is a valid object, and a dictionary once its type says so.
            unsafe {
                if CFGetTypeID(statistics.0) != CFDictionaryGetTypeID() {
                    return None;
                }
                number(CFDictionaryGetValue(statistics.0, keys.utilization.0))
            }
        });
        reading.gpu = Some(Gpu {
            name: self.gpu_name.clone(),
            busy: busy.map(|busy| rounded((busy / 100.0).clamp(0.0, 1.0) as f32)),
            ..Gpu::default()
        });
    }
}

impl Drop for Os {
    fn drop(&mut self) {
        // SAFETY: each is this module's own, released once.
        unsafe {
            if let Some(entry) = self.accelerator {
                IOObjectRelease(entry);
            }
            if let Some(token) = self.thermal {
                notify_cancel(token);
            }
        }
    }
}

/// The first IOAccelerator with performance statistics, which this module then holds.
fn accelerator(keys: &Keys) -> Option<IoObject> {
    // SAFETY: the name is NUL-terminated. `IOServiceGetMatchingServices` takes the dictionary's
    // reference, whether it succeeds or not, and the iterator and its entries are released once.
    unsafe {
        let matching = IOServiceMatching(c"IOAccelerator".as_ptr());
        if matching.is_null() {
            return None;
        }
        let mut iterator = 0;
        if IOServiceGetMatchingServices(0, matching, &raw mut iterator) != 0 {
            return None;
        }
        let mut found = None;
        loop {
            let entry = IOIteratorNext(iterator);
            if entry == 0 {
                break;
            }
            let statistics =
                IORegistryEntryCreateCFProperty(entry, keys.statistics.0, ptr::null(), 0);
            if found.is_none() && Owned::of(statistics).is_some() {
                found = Some(entry);
            } else {
                IOObjectRelease(entry);
            }
        }
        IOObjectRelease(iterator);
        found
    }
}

/// `value` as a number, if it's one.
///
/// # Safety
///
/// - `value` is null or a valid Core Foundation object.
unsafe fn number(value: CFTypeRef) -> Option<f64> {
    // SAFETY: the caller's; a number's value converts to the double the call writes.
    unsafe {
        if value.is_null() || CFGetTypeID(value) != CFNumberGetTypeID() {
            return None;
        }
        let mut number = f64::NAN;
        CFNumberGetValue(value, DOUBLE, (&raw mut number).cast());
        number.is_finite().then_some(number)
    }
}

/// `value` as a string, if it's one, of at most 255 bytes.
///
/// # Safety
///
/// - `value` is a valid Core Foundation object.
unsafe fn string(value: CFTypeRef) -> Option<String> {
    let mut text = [0 as c_char; 256];
    // SAFETY: the caller's; a string once its type says so, and the buffer holds `text.len()`
    // bytes, which the call ends with a NUL.
    let copied = unsafe {
        CFGetTypeID(value) == CFStringGetTypeID()
            && CFStringGetCString(value, text.as_mut_ptr(), text.len() as CFIndex, UTF8) != 0
    };
    // SAFETY: the call wrote a NUL-terminated string.
    let text = copied.then(|| unsafe { CStr::from_ptr(text.as_ptr()) })?;
    Some(text.to_string_lossy().into_owned())
}

/// An integer that any bytes make, as sysctls answer.
trait Integer: Copy + Default {}

impl Integer for i32 {}
impl Integer for u64 {}

/// The value of sysctl `name`.
fn sysctl<T: Integer>(name: &CStr) -> Option<T> {
    let mut value = T::default();
    let mut size = mem::size_of::<T>();
    // SAFETY: the name is NUL-terminated, and `value` holds `size` bytes of an integer.
    let status = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&raw mut value).cast(),
            &raw mut size,
            ptr::null_mut(),
            0,
        )
    };
    (status == 0 && size == mem::size_of::<T>()).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A null object, which a Create or Copy function returns for what the machine lacks, is never
    /// owned, so nothing releases it.
    #[test]
    fn a_null_object_is_never_owned() {
        assert!(Owned::of(ptr::null()).is_none());
    }
}
