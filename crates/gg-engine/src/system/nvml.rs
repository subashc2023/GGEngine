//! NVIDIA's management library, NVML, loaded as the run starts if the driver installed it.
//!
//! The engine links nothing of NVIDIA's: without the library, readings have no NVIDIA GPU. It
//! reads the first GPU, which is the one a machine with one NVIDIA GPU renders on.

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::mem;
use std::ptr;

use super::{Gpu, rounded};

/// `NVML_SUCCESS`.
const SUCCESS: c_int = 0;

/// `NVML_TEMPERATURE_GPU`.
const TEMPERATURE_GPU: c_int = 0;

/// `NVML_CLOCK_SM`.
const CLOCK_SM: c_int = 1;

type Device = *mut c_void;

/// `nvmlUtilization_t`: the percent of the time the GPU and its memory were busy.
#[repr(C)]
#[derive(Default)]
struct Utilization {
    gpu: c_uint,
    memory: c_uint,
}

/// The library's functions this module calls.
struct Functions {
    shutdown: unsafe extern "C" fn() -> c_int,
    utilization: unsafe extern "C" fn(Device, *mut Utilization) -> c_int,
    temperature: unsafe extern "C" fn(Device, c_int, *mut c_uint) -> c_int,
    clock: unsafe extern "C" fn(Device, c_int, *mut c_uint) -> c_int,
    power: unsafe extern "C" fn(Device, *mut c_uint) -> c_int,
}

/// NVML, initialized, and the first GPU's handle.
pub(super) struct Nvml {
    functions: Functions,
    device: Device,
    name: Option<String>,
    /// Closes after [`Drop`] shuts NVML down, as the last field.
    _library: Library,
}

impl Nvml {
    /// Loads and initializes NVML. `None` if there's no library or no GPU.
    pub(super) fn load() -> Option<Self> {
        let library = Library::open()?;
        // SAFETY: each name is NVML's, and each type its function's, as `nvml.h` declares it.
        unsafe {
            let init: unsafe extern "C" fn() -> c_int = library.function(c"nvmlInit_v2")?;
            let handle: unsafe extern "C" fn(c_uint, *mut Device) -> c_int =
                library.function(c"nvmlDeviceGetHandleByIndex_v2")?;
            let name: unsafe extern "C" fn(Device, *mut c_char, c_uint) -> c_int =
                library.function(c"nvmlDeviceGetName")?;
            let functions = Functions {
                shutdown: library.function(c"nvmlShutdown")?,
                utilization: library.function(c"nvmlDeviceGetUtilizationRates")?,
                temperature: library.function(c"nvmlDeviceGetTemperature")?,
                clock: library.function(c"nvmlDeviceGetClockInfo")?,
                power: library.function(c"nvmlDeviceGetPowerUsage")?,
            };
            if init() != SUCCESS {
                return None;
            }
            let mut device = ptr::null_mut();
            if handle(0, &raw mut device) != SUCCESS {
                (functions.shutdown)();
                return None;
            }
            // `NVML_DEVICE_NAME_V2_BUFFER_SIZE`.
            let mut text = [0 as c_char; 96];
            let named = name(device, text.as_mut_ptr(), text.len() as c_uint) == SUCCESS;
            let name = named.then(|| CStr::from_ptr(text.as_ptr()).to_string_lossy().into_owned());
            Some(Self {
                functions,
                device,
                name,
                _library: library,
            })
        }
    }

    /// The GPU's state. A figure the driver refuses, such as a laptop GPU's power, is left out.
    pub(super) fn read(&self) -> Gpu {
        let functions = &self.functions;
        let mut utilization = Utilization::default();
        let (mut celsius, mut mhz, mut milliwatts) = (0, 0, 0);
        // SAFETY: NVML is initialized, `device` is its handle, and each pointer is where the
        // function writes.
        unsafe {
            Gpu {
                name: self.name.clone(),
                busy: ((functions.utilization)(self.device, &raw mut utilization) == SUCCESS)
                    .then(|| rounded(utilization.gpu.min(100) as f32 / 100.0)),
                celsius: ((functions.temperature)(self.device, TEMPERATURE_GPU, &raw mut celsius)
                    == SUCCESS)
                    .then_some(celsius as f32),
                sm_mhz: ((functions.clock)(self.device, CLOCK_SM, &raw mut mhz) == SUCCESS)
                    .then_some(mhz),
                watts: ((functions.power)(self.device, &raw mut milliwatts) == SUCCESS)
                    .then(|| rounded(milliwatts as f32 / 1000.0)),
            }
        }
    }
}

impl Drop for Nvml {
    fn drop(&mut self) {
        // SAFETY: NVML is initialized once, here shut down once, before its library closes.
        unsafe { (self.functions.shutdown)() };
    }
}

/// NVML's shared library, closed as it drops.
struct Library(*mut c_void);

impl Library {
    #[cfg(target_os = "linux")]
    fn open() -> Option<Self> {
        // SAFETY: the name is NUL-terminated. Loading runs the library's initializers, which are
        // NVIDIA's driver's.
        let handle = unsafe { libc::dlopen(c"libnvidia-ml.so.1".as_ptr(), libc::RTLD_NOW) };
        // Not `then_some`, which would make and drop a `Library` of a null handle: glibc's
        // `dlclose` crashes on null.
        (!handle.is_null()).then(|| Self(handle))
    }

    #[cfg(target_os = "windows")]
    fn open() -> Option<Self> {
        use windows_sys::Win32::System::LibraryLoader::{
            LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
        };
        let name: Vec<u16> = "nvml.dll".encode_utf16().chain([0]).collect();
        // SAFETY: the name is NUL-terminated UTF-16, and only System32, where NVIDIA's driver
        // installs it, is searched. Loading runs the library's initializers, which are the
        // driver's.
        let module = unsafe { LoadLibraryExW(name.as_ptr(), 0, LOAD_LIBRARY_SEARCH_SYSTEM32) };
        // Not `then_some`, which would make and drop a `Library` of a null module, freeing what
        // never loaded.
        (module != 0).then(|| Self(module as *mut c_void))
    }

    /// Function `name` of the library.
    ///
    /// # Safety
    ///
    /// - `F` is a function pointer of the type `name` has.
    unsafe fn function<F: Copy>(&self, name: &CStr) -> Option<F> {
        #[cfg(target_os = "linux")]
        // SAFETY: the handle is open, and the name NUL-terminated.
        let address = unsafe { libc::dlsym(self.0, name.as_ptr()) };
        #[cfg(target_os = "windows")]
        // SAFETY: the module is loaded, and the name NUL-terminated.
        let address = unsafe {
            windows_sys::Win32::System::LibraryLoader::GetProcAddress(
                self.0 as isize,
                name.as_ptr().cast(),
            )
        }
        .map_or(ptr::null_mut(), |address| address as *mut c_void);
        if address.is_null() {
            return None;
        }
        debug_assert_eq!(mem::size_of::<F>(), mem::size_of::<*mut c_void>());
        // SAFETY: the caller's: `F` is the function's pointer, of a pointer's size.
        Some(unsafe { mem::transmute_copy::<*mut c_void, F>(&address) })
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: the library opened once, and nothing of it is called after.
        #[cfg(target_os = "linux")]
        unsafe {
            libc::dlclose(self.0);
        }
        // SAFETY: the library loaded once, and nothing of it is called after.
        #[cfg(target_os = "windows")]
        unsafe {
            windows_sys::Win32::Foundation::FreeLibrary(self.0 as isize);
        }
    }
}
