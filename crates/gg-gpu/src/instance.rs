//! The Vulkan instance: the loader, validation, and the messenger that logs what Vulkan reports.

use std::borrow::Cow;
use std::ffi::{CStr, CString, OsStr, c_char, c_void};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Once};

use ash::prelude::VkResult;
use ash::{ext, khr, vk};
use gg_core::{Error, Result};
use tracing::{debug, info, trace, warn};

use crate::codes;
use crate::{Device, Version, capture, loader, vk_error, vk_failed, window_system};

const VALIDATION_LAYER: &CStr = c"VK_LAYER_KHRONOS_validation";

/// What an [`Instance`] is created with.
pub struct InstanceDesc<'a> {
    /// Shown by GPU tools such as RenderDoc.
    pub app_name: &'a str,
    /// Run under the Khronos validation layer, with synchronization validation.
    pub validation: bool,
    /// Present to windows too, of any window system the engine runs on here, rather than only
    /// render offscreen.
    pub windows: bool,
}

/// `VK_KHR_surface_maintenance1`'s name, which ash 0.38's headers predate.
const KHR_SURFACE_MAINTENANCE1_NAME: &CStr = c"VK_KHR_surface_maintenance1";

/// The connection to the Vulkan loader, which devices and surfaces are made from.
pub struct Instance {
    entry: ash::Entry,
    raw: ash::Instance,
    surface_fn: Option<khr::surface::Instance>,
    /// The window systems' extensions it has, of [`window_system::EXTENSIONS`].
    window_systems: Vec<&'static CStr>,
    debug_utils: Option<ext::debug_utils::Instance>,
    messenger: vk::DebugUtilsMessengerEXT,
    validation: Validation,
    /// Done once a device has named the instance and its GPU.
    named: Once,
    /// The functions that ask surfaces more, once surfaces can say more of presents
    /// (`VK_KHR_surface_maintenance1`, or its EXT twin), which a device's present fences need.
    surface_maintenance: Option<khr::get_surface_capabilities2::Instance>,
}

/// Counts the validation warnings and errors an instance reports.
///
/// It outlives the instance. So reports made while the instance is destroyed, such as objects
/// left undestroyed, count too.
#[derive(Clone)]
pub struct Validation {
    messages: Arc<AtomicU32>,
    enabled: bool,
    synchronization: bool,
}

impl Validation {
    /// How many validation warnings and errors were reported.
    pub fn messages(&self) -> u32 {
        self.messages.load(Ordering::Relaxed)
    }

    /// Whether the instance ran under the validation layer. It didn't if the layer isn't installed.
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Whether the layer validated synchronization too.
    ///
    /// It didn't in these cases:
    ///
    /// - The layer is too old to take settings (`VK_EXT_layer_settings`).
    /// - RenderDoc's layer hides the settings.
    /// - Validation is off.
    pub fn synchronization(&self) -> bool {
        self.synchronization
    }

    /// Counts from 0 again.
    ///
    /// The GPU tests' harness uses it so that tests that share an instance each count their own
    /// reports.
    pub(crate) fn reset(&self) {
        self.messages.store(0, Ordering::Relaxed);
    }
}

impl Instance {
    /// Loads the Vulkan loader and its drivers, and makes an instance.
    ///
    /// Any thread may make it, before there's a window. So for windows, it presents to those of
    /// every window system the loader offers, which on Linux can be three. A window of any other
    /// system fails as its [`Surface`](crate::Surface) is made.
    ///
    /// The instance runs under the validation layer if `desc.validation` is set and the layer is
    /// installed. [`Instance::validation`] tells whether it does.
    ///
    /// The loader is the one the OS finds by name, with two exceptions:
    ///
    /// - A macOS app's bundle loads its own, `Contents/Frameworks/libvulkan.1.dylib`, by path.
    /// - On macOS without a loader found by name, it's the Vulkan SDK's or Homebrew's, by path: in
    ///   `VULKAN_SDK`'s lib, `/usr/local/lib` or `/opt/homebrew/lib`.
    ///
    /// Fails with:
    /// - `gpu.no_loader` without a loader.
    /// - `gpu.vulkan` or `gpu.out_of_memory` if a Vulkan call fails.
    pub fn new(desc: &InstanceDesc<'_>) -> Result<Arc<Self>> {
        let _zone = gg_core::zone!();
        let bundled = (std::env::current_exe().ok())
            .and_then(|exe| bundled_loader(&exe, std::env::consts::OS))
            .filter(|loader| loader.is_file());
        let entry = match &bundled {
            Some(loader) => {
                debug!(path = %loader.display(), "Loading the Vulkan loader the app's bundle holds");
                // SAFETY: the library is the Khronos loader that `gg ship` put in the app's bundle.
                // Its exports have the signatures ash expects.
                unsafe { ash::Entry::load_from(loader) }
            }
            None => load_installed(),
        };
        let entry = entry.map_err(|error| {
            let message = match &bundled {
                Some(loader) => format!(
                    "can't load the Vulkan loader the app's bundle holds, {}",
                    loader.display()
                ),
                None if cfg!(target_os = "macos") => {
                    "can't load the Vulkan loader, by name, from `VULKAN_SDK`'s lib, \
                     /usr/local/lib or /opt/homebrew/lib; `gg setup` (`cargo gg setup` in the \
                     engine's workspace) installs it"
                        .to_owned()
                }
                None => {
                    "can't load the Vulkan loader; install a GPU driver that supports Vulkan 1.4"
                        .to_owned()
                }
            };
            Error::new(codes::GPU_NO_LOADER, message).with_source(error)
        })?;
        // SAFETY: these queries take no handles, and the entry is loaded.
        let (loader, layers, extensions) = unsafe {
            (
                entry
                    .try_enumerate_instance_version()
                    .map_err(vk_failed("vkEnumerateInstanceVersion", "the Vulkan loader"))?,
                complete(|| entry.enumerate_instance_layer_properties()).map_err(vk_failed(
                    "vkEnumerateInstanceLayerProperties",
                    "the loader's layers",
                ))?,
                complete(|| entry.enumerate_instance_extension_properties(None)).map_err(
                    vk_failed(
                        "vkEnumerateInstanceExtensionProperties",
                        "the loader's extensions",
                    ),
                )?,
            )
        };
        trace!(
            layers = %names(layers.iter().filter_map(|layer| layer.layer_name_as_c_str().ok())),
            "Vulkan layers installed"
        );

        let has_layer = layers
            .iter()
            .any(|layer| layer.layer_name_as_c_str() == Ok(VALIDATION_LAYER));
        if desc.validation && !has_layer {
            warn!(
                code = codes::GPU_NO_VALIDATION_LAYER.as_str(),
                layer = "VK_LAYER_KHRONOS_validation",
                "Validation is on, but its layer isn't installed, so nothing is validated; install the Vulkan SDK (on macOS, `gg setup`, or `cargo gg setup` in the engine's workspace)"
            );
        }
        let validating = desc.validation && has_layer;
        let has = |name: &CStr| {
            extensions
                .iter()
                .any(|extension| extension.extension_name_as_c_str() == Ok(name))
        };
        let debug_utils = has(vk::EXT_DEBUG_UTILS_NAME);
        // SAFETY: as above, and the layer's name is a valid string.
        let layers_extensions =
            || unsafe { entry.enumerate_instance_extension_properties(Some(VALIDATION_LAYER)) };
        let layer_settings = validating
            && complete(layers_extensions).is_ok_and(|extensions| {
                extensions.iter().any(|extension| {
                    extension.extension_name_as_c_str() == Ok(vk::EXT_LAYER_SETTINGS_NAME)
                })
            });

        // VK_KHR_portability_enumeration stays off, though ash's examples enable it on macOS.
        // KosmicKrisp needs no portability extensions, and leaving it off keeps MoltenVK out of
        // the devices the loader lists.
        let mut enabled: Vec<&CStr> = Vec::new();
        if debug_utils {
            enabled.push(vk::EXT_DEBUG_UTILS_NAME);
        }
        if layer_settings {
            enabled.push(vk::EXT_LAYER_SETTINGS_NAME);
        }
        let window_systems: Vec<_> = (window_system::EXTENSIONS.into_iter())
            .filter(|name| desc.windows && has(khr::surface::NAME) && has(name))
            .collect();
        let presents = !window_systems.is_empty();
        if presents {
            enabled.push(khr::surface::NAME);
            enabled.extend(&window_systems);
        }
        // Present fences (swapchain maintenance) need surface maintenance, which needs surface
        // capabilities 2. The KHR extensions alias the EXT ones' structures.
        let surface_maintenance = presents
            && has(vk::KHR_GET_SURFACE_CAPABILITIES2_NAME)
            && [
                KHR_SURFACE_MAINTENANCE1_NAME,
                vk::EXT_SURFACE_MAINTENANCE1_NAME,
            ]
            .into_iter()
            .find(|&name| has(name))
            .inspect(|&name| enabled.extend([vk::KHR_GET_SURFACE_CAPABILITIES2_NAME, name]))
            .is_some();
        // Without it, surfaces offer only sRGB. With it, they also offer HDR's color spaces.
        if presents && has(vk::EXT_SWAPCHAIN_COLORSPACE_NAME) {
            enabled.push(vk::EXT_SWAPCHAIN_COLORSPACE_NAME);
        }
        let extension_pointers: Vec<*const c_char> =
            enabled.iter().map(|name| name.as_ptr()).collect();

        let app_name = CString::new(desc.app_name).unwrap_or_default();
        let app_info = vk::ApplicationInfo::default()
            .application_name(&app_name)
            .engine_name(c"GGEngine")
            .engine_version(engine_version())
            // ash 0.38 has Vulkan 1.3 headers, so the engine asks for 1.3 and reaches what 1.4
            // added through the extensions it was promoted from. Devices must still support 1.4.
            .api_version(vk::API_VERSION_1_3);
        let validation_layers = [VALIDATION_LAYER.as_ptr()];
        // The setting is filled in by hand, because ash's `LayerSettingEXT::values` sets the count
        // in bytes, not values (ash #985). ash's next release fixes it and has 1.4's headers. Then
        // the setting goes through `values`, and the instance and VMA ask for 1.4. A frame then
        // waits for its uploads' ownership transfers in fewer stages, through maintenance8
        // (`Frame::send`).
        let on = vk::TRUE;
        let settings = [vk::LayerSettingEXT {
            p_layer_name: VALIDATION_LAYER.as_ptr(),
            p_setting_name: c"validate_sync".as_ptr(),
            ty: vk::LayerSettingTypeEXT::BOOL32,
            value_count: 1,
            p_values: (&raw const on).cast(),
            ..Default::default()
        }];
        let mut settings_info = vk::LayerSettingsCreateInfoEXT::default().settings(&settings);
        let validation = Validation {
            messages: Arc::default(),
            enabled: validating,
            synchronization: layer_settings,
        };
        // Reports what goes wrong while the instance is created and destroyed.
        let mut startup_messenger = messenger_info(&validation);
        let mut create_info = vk::InstanceCreateInfo::default()
            .application_info(&app_info)
            .enabled_extension_names(&extension_pointers);
        if validating {
            create_info = create_info.enabled_layer_names(&validation_layers);
            if debug_utils {
                create_info = create_info.push_next(&mut startup_messenger);
            }
            if layer_settings {
                create_info = create_info.push_next(&mut settings_info);
            }
        }
        // SAFETY: every pointer in the create info refers to locals that outlive the call.
        let made = loader::changing(|| unsafe { entry.create_instance(&create_info, None) });
        let raw = made.map_err(|e| {
            let layers = if validating {
                "the validation layer"
            } else {
                "no layers"
            };
            let subject = format_args!(
                "app {:?}'s instance, with extensions {} and {layers}",
                desc.app_name,
                names(enabled.iter().copied())
            );
            vk_error("vkCreateInstance", subject, e)
        })?;
        // Checked after creation, because by then RenderDoc's library is loaded if its layer is
        // active. That layer's pre-instance hooks hide the extension.
        if validating && !layer_settings {
            let why = if capture::renderdoc().is_some() {
                "RenderDoc's layer hides the validation layer's settings, so synchronization isn't validated"
            } else {
                "its layer takes no settings, so synchronization isn't validated; install a newer Vulkan SDK"
            };
            warn!(
                code = codes::GPU_NO_SYNC_VALIDATION.as_str(),
                layer = "VK_LAYER_KHRONOS_validation",
                extension = "VK_EXT_layer_settings",
                "Validation is on, but {why}"
            );
        }

        let mut instance = Self {
            surface_fn: (desc.windows).then(|| khr::surface::Instance::new(&entry, &raw)),
            window_systems,
            debug_utils: debug_utils.then(|| ext::debug_utils::Instance::new(&entry, &raw)),
            messenger: vk::DebugUtilsMessengerEXT::null(),
            validation,
            named: Once::new(),
            surface_maintenance: surface_maintenance
                .then(|| khr::get_surface_capabilities2::Instance::new(&entry, &raw)),
            entry,
            raw,
        };
        if validating && let Some(debug_utils) = &instance.debug_utils {
            // SAFETY: the instance is live. The messenger's user data is the instance's message
            // count, which lives as long as the instance.
            instance.messenger = unsafe {
                debug_utils
                    .create_debug_utils_messenger(&messenger_info(&instance.validation), None)
            }
            .map_err(vk_failed(
                "vkCreateDebugUtilsMessengerEXT",
                "the validation messenger",
            ))?;
        }
        info!(
            loader = %Version(loader.unwrap_or(vk::API_VERSION_1_0)),
            api = "1.3",
            validation = validating,
            sync_validation = layer_settings,
            "Vulkan instance created"
        );
        debug!(extensions = %names(enabled), "Instance extensions enabled");
        Ok(Arc::new(instance))
    }

    /// What validation reports; see [`Validation`].
    pub fn validation(&self) -> Validation {
        self.validation.clone()
    }

    pub(crate) fn entry(&self) -> &ash::Entry {
        &self.entry
    }

    pub(crate) fn raw(&self) -> &ash::Instance {
        &self.raw
    }

    /// The surface functions, which an instance made for windows has.
    pub(crate) fn surface_fn(&self) -> Option<&khr::surface::Instance> {
        self.surface_fn.as_ref()
    }

    /// Whether it has `extension`, a window system's, so it makes that system's surfaces.
    pub(crate) fn has_window_system(&self, extension: &CStr) -> bool {
        self.window_systems.contains(&extension)
    }

    /// Whether surface maintenance is on, which devices' present fences need.
    pub(crate) fn surface_maintenance(&self) -> bool {
        self.surface_maintenance.is_some()
    }

    /// The functions that ask surfaces more, which surface maintenance brings.
    pub(crate) fn surface_capabilities2_fn(
        &self,
    ) -> Option<&khr::get_surface_capabilities2::Instance> {
        self.surface_maintenance.as_ref()
    }

    /// Whether `VK_EXT_debug_utils` is on, for naming objects and labeling commands.
    pub(crate) fn has_debug_utils(&self) -> bool {
        self.debug_utils.is_some()
    }

    /// Through `device`, names the instance `instance` and names `device`'s GPU by its name.
    ///
    /// Only the first device to call it names them, because naming must be externally
    /// synchronized and devices may be made on several threads. A device names only its own GPU.
    /// So a GPU that only later devices use keeps no name. The loader-owned validation messenger
    /// is left unnamed because passing its handle into ICD `vkSetDebugUtilsObjectNameEXT`
    /// crashes drivers that cast handles to driver objects.
    pub(crate) fn name_through(&self, device: &Device) {
        // SAFETY: the instance is live, and the device was made from it and from its GPU. That GPU
        // is the one physical device the device may name
        // (VUID-vkSetDebugUtilsObjectNameEXT-pNameInfo-07873).
        self.named.call_once(|| unsafe {
            device.set_name(self.raw.handle(), "instance");
            device.set_name(device.physical(), device.name());
        });
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: devices and surfaces hold an Arc to their instance, so none is left. A null
        // messenger is allowed.
        loader::changing(|| unsafe {
            if let Some(debug_utils) = &self.debug_utils {
                debug_utils.destroy_debug_utils_messenger(self.messenger, None);
            }
            self.raw.destroy_instance(None);
        });
    }
}

/// The Vulkan loader in the bundle of the app whose executable is at `exe`.
///
/// `os` is as [`std::env::consts::OS`] gives it. Only macOS has a bundled loader, because it has
/// no loader of its own. For an executable in `Contents/MacOS`, the loader is the bundle's
/// `Contents/Frameworks/libvulkan.1.dylib`, as `gg ship` lays it out. `None` elsewhere. The loader
/// finds the bundle's driver in `Contents/Resources/vulkan/icd.d`.
fn bundled_loader(exe: &Path, os: &str) -> Option<PathBuf> {
    let macos = exe
        .parent()
        .filter(|dir| os == "macos" && dir.ends_with("MacOS"))?;
    let contents = macos.parent().filter(|dir| dir.ends_with("Contents"))?;
    Some(contents.join("Frameworks").join("libvulkan.1.dylib"))
}

/// Loads the Vulkan loader the OS finds by name, else the first of [`installed_loaders`] there is.
///
/// When none is there, fails with the error of the load by name.
fn load_installed() -> std::result::Result<ash::Entry, ash::LoadingError> {
    // SAFETY: the library ash loads, vulkan-1.dll or libvulkan, is the Khronos loader. Its exports
    // have the signatures ash expects.
    let by_name = match unsafe { ash::Entry::load() } {
        Ok(entry) => return Ok(entry),
        Err(error) => error,
    };
    let sdk = std::env::var_os("VULKAN_SDK");
    let installed = installed_loaders(std::env::consts::OS, sdk.as_deref());
    let Some(loader) = installed.into_iter().find(|loader| loader.is_file()) else {
        return Err(by_name);
    };
    debug!(path = %loader.display(), "Loading the Vulkan loader the OS didn't find by name");
    // SAFETY: the library is the Khronos loader the Vulkan SDK or Homebrew installed. Its exports
    // have the signatures ash expects.
    unsafe { ash::Entry::load_from(&loader) }
}

/// Where the Vulkan SDK and Homebrew install the loader on `os`, as [`std::env::consts::OS`] gives
/// it.
///
/// The order is `sdk` (`VULKAN_SDK`'s value) first, then the SDK's system-wide install, then
/// Homebrew's. Only macOS has any. Its dyld finds a library named only by its name in `/usr/lib`.
/// It finds one in `/usr/local/lib` only through `DYLD_FALLBACK_LIBRARY_PATH`. Cargo sets that for
/// what it runs. A game that an installed `gg run` starts goes without it, and so does anything a
/// system binary such as `nohup` starts, because SIP drops it. The loader finds drivers and layers
/// by their manifests' relative paths.
fn installed_loaders(os: &str, sdk: Option<&OsStr>) -> Vec<PathBuf> {
    if os != "macos" {
        return Vec::new();
    }
    let sdk = sdk.map(|sdk| Path::new(sdk).join("lib"));
    sdk.into_iter()
        .chain(["/usr/local/lib", "/opt/homebrew/lib"].map(PathBuf::from))
        .map(|lib| lib.join("libvulkan.1.dylib"))
        .collect()
}

/// How many times [`complete`] asks.
const ASKS: u32 = 4;

/// `query`'s list, asked for again while the answer is `VK_INCOMPLETE`, [`ASKS`] times at most.
///
/// `VK_INCOMPLETE` says the list grew between its count and its fill, and to ask again. ash asks
/// again only where the fill says it, not the count. The count of the loader's extensions has said
/// it on Windows under load, out of spec: an implicit layer's or a driver's answer, not found which.
fn complete<T>(mut query: impl FnMut() -> VkResult<T>) -> VkResult<T> {
    let mut asked = 1;
    loop {
        match query() {
            Err(vk::Result::INCOMPLETE) if asked < ASKS => asked += 1,
            answer => return answer,
        }
    }
}

fn engine_version() -> u32 {
    let part = |number: &str| number.parse().unwrap_or(0);
    vk::make_api_version(
        0,
        part(env!("CARGO_PKG_VERSION_MAJOR")),
        part(env!("CARGO_PKG_VERSION_MINOR")),
        part(env!("CARGO_PKG_VERSION_PATCH")),
    )
}

fn names<'a>(names: impl IntoIterator<Item = &'a CStr>) -> String {
    let names: Vec<Cow<'_, str>> = names.into_iter().map(CStr::to_string_lossy).collect();
    names.join(", ")
}

/// The messenger's create info: it reports warnings and errors.
///
/// It also reports the loader's and layers' informational messages when trace logging is on for
/// either of [`on_message`]'s targets.
fn messenger_info(validation: &Validation) -> vk::DebugUtilsMessengerCreateInfoEXT<'static> {
    use vk::DebugUtilsMessageSeverityFlagsEXT as Severity;
    use vk::DebugUtilsMessageTypeFlagsEXT as Type;

    let mut severity = Severity::WARNING | Severity::ERROR;
    if tracing::enabled!(target: "gg_gpu::vulkan", tracing::Level::TRACE)
        || tracing::enabled!(target: "gg_gpu::vulkan::general", tracing::Level::TRACE)
    {
        severity |= Severity::INFO | Severity::VERBOSE;
    }
    vk::DebugUtilsMessengerCreateInfoEXT::default()
        .message_severity(severity)
        .message_type(Type::GENERAL | Type::VALIDATION | Type::PERFORMANCE)
        .pfn_user_callback(Some(on_message))
        .user_data(Arc::as_ptr(&validation.messages).cast_mut().cast())
}

/// Logs a message from the loader, a layer or a driver, and counts validation's warnings and
/// errors.
unsafe extern "system" fn on_message(
    severity: vk::DebugUtilsMessageSeverityFlagsEXT,
    types: vk::DebugUtilsMessageTypeFlagsEXT,
    data: *const vk::DebugUtilsMessengerCallbackDataEXT<'_>,
    user_data: *mut c_void,
) -> vk::Bool32 {
    use vk::DebugUtilsMessageSeverityFlagsEXT as Severity;
    use vk::DebugUtilsMessageTypeFlagsEXT as Type;

    // SAFETY: the loader passes callback data that is valid during the call, or null.
    let Some(data) = (unsafe { data.as_ref() }) else {
        return vk::FALSE;
    };
    // Only validation's messages count against a run. The loader and third-party layers, such as
    // a broken overlay, report problems of the machine rather than of the engine.
    let validation = types.contains(Type::VALIDATION);
    if validation && severity.intersects(Severity::WARNING | Severity::ERROR) {
        // SAFETY: the user data is the instance's message count, which lives until
        // vkDestroyInstance returns.
        unsafe { &*user_data.cast::<AtomicU32>() }.fetch_add(1, Ordering::Relaxed);
    }
    // SAFETY: the callback data's strings and arrays are valid during the call.
    let (message, id, objects, labels) = unsafe {
        (
            data.message_as_c_str()
                .map(CStr::to_string_lossy)
                .unwrap_or_default(),
            data.message_id_name_as_c_str().map(CStr::to_string_lossy),
            Objects(slice(data.p_objects, data.object_count)),
            Labels(slice(data.p_cmd_buf_labels, data.cmd_buf_label_count)),
        )
    };
    let code = if validation {
        codes::GPU_VALIDATION
    } else if types.contains(Type::PERFORMANCE) {
        codes::GPU_PERFORMANCE
    } else {
        codes::GPU_GENERAL
    };
    // Validation's message IDs are VUIDs. The loader calls all of its messages "Loader Message".
    let vuid = id.as_deref().filter(|_| validation);
    let objects = (!objects.0.is_empty()).then(|| tracing::field::display(&objects));
    let labels = (!labels.0.is_empty()).then(|| tracing::field::display(&labels));
    macro_rules! log {
        ($target:literal) => {
            if severity.contains(Severity::ERROR) {
                tracing::error!(target: $target, code = code.as_str(), vuid, objects, labels, "{message}");
            } else if severity.contains(Severity::WARNING) {
                tracing::warn!(target: $target, code = code.as_str(), vuid, objects, labels, "{message}");
            } else {
                tracing::trace!(target: $target, code = code.as_str(), vuid, objects, labels, "{message}");
            }
        };
    }
    // The loader's and other layers' messages have a target of their own. So a filter can quiet
    // them without quieting validation. The GPU tests use this to quiet the loader's warning per
    // skipped implicit layer.
    if code == codes::GPU_GENERAL {
        log!("gg_gpu::vulkan::general");
    } else {
        log!("gg_gpu::vulkan");
    }
    vk::FALSE
}

/// # Safety
///
/// `pointer` must be null or point to `len` values that live for `'a`.
unsafe fn slice<'a, T>(pointer: *const T, len: u32) -> &'a [T] {
    if pointer.is_null() || len == 0 {
        &[]
    } else {
        // SAFETY: the caller guarantees it.
        unsafe { std::slice::from_raw_parts(pointer, len as usize) }
    }
}

/// The objects a message is about, as `IMAGE 0x2a0b "offscreen color"`. Valid only inside the
/// callback.
struct Objects<'a>(&'a [vk::DebugUtilsObjectNameInfoEXT<'a>]);

impl fmt::Display for Objects<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, object) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{:?} {:#x}", object.object_type, object.object_handle)?;
            // SAFETY: inside the callback, a name is null or a valid string.
            if let Some(name) = unsafe { object.object_name_as_c_str() } {
                write!(f, " {:?}", name.to_string_lossy())?;
            }
        }
        Ok(())
    }
}

/// The debug labels open in the command buffer a message is about. Valid only inside the
/// callback.
struct Labels<'a>(&'a [vk::DebugUtilsLabelEXT<'a>]);

impl fmt::Display for Labels<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, label) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            // SAFETY: inside the callback, a label's name is null or a valid string.
            if let Some(name) = unsafe { label.label_name_as_c_str() } {
                f.write_str(&name.to_string_lossy())?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On macOS, an executable in an app's bundle loads the bundle's loader. Any other executable
    /// loads the one the OS finds.
    #[test]
    fn a_macos_bundle_has_its_own_loader() {
        let exe = Path::new("/Applications/Shards.app/Contents/MacOS/gg-shards");
        assert_eq!(
            bundled_loader(exe, "macos"),
            Some(PathBuf::from(
                "/Applications/Shards.app/Contents/Frameworks/libvulkan.1.dylib"
            ))
        );
        for (exe, os) in [
            (exe, "linux"),
            (Path::new("/Users/ada/shards/gg-shards"), "macos"),
            (Path::new("/Users/ada/MacOS/gg-shards"), "macos"),
            (Path::new("gg-shards"), "macos"),
        ] {
            assert_eq!(bundled_loader(exe, os), None, "{} on {os}", exe.display());
        }
    }

    /// A list whose answer is `VK_INCOMPLETE` is asked for again, up to [`ASKS`] times, and any
    /// other answer is kept.
    #[test]
    fn an_incomplete_list_is_asked_for_again() {
        for (incomplete, answer) in [
            (0, Ok(7)),
            (ASKS - 1, Ok(7)),
            (ASKS, Err(vk::Result::INCOMPLETE)),
        ] {
            let mut asked = 0;
            let completed = complete(|| {
                asked += 1;
                if asked > incomplete {
                    Ok(7)
                } else {
                    Err(vk::Result::INCOMPLETE)
                }
            });
            assert_eq!(completed, answer, "{incomplete} incomplete");
            assert_eq!(asked, ASKS.min(incomplete + 1), "{incomplete} incomplete");
        }
        let mut asked = 0;
        let failed = complete(|| -> VkResult<u32> {
            asked += 1;
            Err(vk::Result::ERROR_INITIALIZATION_FAILED)
        });
        assert_eq!(
            (failed, asked),
            (Err(vk::Result::ERROR_INITIALIZATION_FAILED), 1)
        );
    }

    /// On macOS, a loader the OS doesn't find by name is looked for where `VULKAN_SDK` says.
    ///
    /// Then it is looked for where the SDK and Homebrew install it. On other OSes, it is looked
    /// for nowhere.
    #[test]
    fn macos_looks_for_the_sdks_loader() {
        let sdk = OsStr::new("/Users/ada/VulkanSDK/1.4.363.1/macOS");
        let installed = [
            "/usr/local/lib/libvulkan.1.dylib",
            "/opt/homebrew/lib/libvulkan.1.dylib",
        ]
        .map(PathBuf::from);
        let with_sdk = installed_loaders("macos", Some(sdk));
        assert_eq!(
            with_sdk[0],
            Path::new("/Users/ada/VulkanSDK/1.4.363.1/macOS/lib/libvulkan.1.dylib")
        );
        assert_eq!(with_sdk[1..], installed);
        assert_eq!(installed_loaders("macos", None), installed);
        assert!(installed_loaders("linux", Some(sdk)).is_empty());
        assert!(installed_loaders("windows", None).is_empty());
    }
}
