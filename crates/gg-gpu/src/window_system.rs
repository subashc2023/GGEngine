//! Vulkan surfaces for the window systems the engine runs on: Win32, Xlib, XCB, Wayland and AppKit.
//!
//! Only AppKit's code needs its own OS to build. Every OS's build checks the rest.

#[cfg(target_os = "macos")]
mod appkit;

use std::ffi::CStr;
use std::fmt;

use ash::{ext, khr, vk};
use gg_core::{Error, Result};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};

use crate::codes;
use crate::{Instance, vk_failed};

/// A Vulkan surface, and what has to live as long as it.
pub(crate) struct RawSurface {
    pub(crate) raw: vk::SurfaceKHR,
    /// An AppKit window's layer, which the driver points to without a reference of its own.
    #[cfg(target_os = "macos")]
    _layer: Option<appkit::Layer>,
}

/// The instance extensions that make the window systems' surfaces, one for each. A loader offers
/// those of its OS and its drivers.
pub(crate) const EXTENSIONS: [&CStr; 5] = [
    khr::win32_surface::NAME,
    khr::xlib_surface::NAME,
    khr::xcb_surface::NAME,
    khr::wayland_surface::NAME,
    ext::metal_surface::NAME,
];

/// The one of [`EXTENSIONS`] that makes surfaces of `display`'s windows.
///
/// # Errors
///
/// - `gpu.window_system`: the engine doesn't run on the display's window system.
fn extension(display: RawDisplayHandle) -> Result<&'static CStr> {
    Ok(match display {
        RawDisplayHandle::Windows(_) => khr::win32_surface::NAME,
        RawDisplayHandle::Xlib(_) => khr::xlib_surface::NAME,
        RawDisplayHandle::Xcb(_) => khr::xcb_surface::NAME,
        RawDisplayHandle::Wayland(_) => khr::wayland_surface::NAME,
        RawDisplayHandle::AppKit(_) => ext::metal_surface::NAME,
        _ => return Err(unsupported(format_args!("{display:?}"))),
    })
}

/// Makes a surface for `window`, on `display`. `name` is the window's in errors.
///
/// # Errors
///
/// - `gpu.window_system`: the engine doesn't run on the window system, neither the loader nor a
///   driver offers its surfaces, or `window` isn't of `display`'s.
/// - `gpu.window`: a handle lacks what a surface needs of it, or, for an AppKit window, this isn't
///   the main thread.
/// - The Vulkan call failed.
///
/// # Safety
///
/// - `window` and `display` must be live, and stay so until the surface is destroyed.
/// - The surface must be destroyed before `instance` and before the [`RawSurface`] is dropped.
pub(crate) unsafe fn create_surface(
    instance: &Instance,
    display: RawDisplayHandle,
    window: RawWindowHandle,
    name: &str,
) -> Result<RawSurface> {
    let (entry, vk_instance) = (instance.entry(), instance.raw());
    let subject = format_args!("surface \"{name} surface\"");
    let missing = |what: &str| {
        Error::new(
            codes::GPU_WINDOW,
            format!("the window's handles have no {what}, which {subject} needs"),
        )
    };
    // Without the extension, the loader has no function to make the surface with.
    let extension = extension(display)?;
    if !instance.has_window_system(extension) {
        let extension = extension.to_string_lossy();
        let message = format!(
            "can't make {subject}: no GPU driver offers {extension}, which windows of this window \
             system need; install a GPU driver that presents to them"
        );
        return Err(Error::new(codes::GPU_WINDOW_SYSTEM, message));
    }
    let raw = match (display, window) {
        (RawDisplayHandle::Windows(_), RawWindowHandle::Win32(window)) => {
            let hinstance = window.hinstance.ok_or_else(|| missing("HINSTANCE"))?;
            let info = vk::Win32SurfaceCreateInfoKHR::default()
                .hinstance(hinstance.get())
                .hwnd(window.hwnd.get());
            // SAFETY: the instance has the extension. The caller guarantees the window, whose
            // module made it.
            unsafe {
                khr::win32_surface::Instance::new(entry, vk_instance)
                    .create_win32_surface(&info, None)
            }
            .map_err(vk_failed("vkCreateWin32SurfaceKHR", subject))?
        }
        (RawDisplayHandle::Xlib(display), RawWindowHandle::Xlib(window)) => {
            let connection = display.display.ok_or_else(|| missing("Xlib Display"))?;
            let info = vk::XlibSurfaceCreateInfoKHR::default()
                .dpy(connection.as_ptr())
                .window(window.window);
            // SAFETY: the instance has the extension. The caller guarantees the connection and the
            // window.
            unsafe {
                khr::xlib_surface::Instance::new(entry, vk_instance)
                    .create_xlib_surface(&info, None)
            }
            .map_err(vk_failed("vkCreateXlibSurfaceKHR", subject))?
        }
        (RawDisplayHandle::Xcb(display), RawWindowHandle::Xcb(window)) => {
            let connection = (display.connection).ok_or_else(|| missing("XCB connection"))?;
            let info = vk::XcbSurfaceCreateInfoKHR::default()
                .connection(connection.as_ptr())
                .window(window.window.get());
            // SAFETY: the instance has the extension. The caller guarantees the connection and the
            // window.
            unsafe {
                khr::xcb_surface::Instance::new(entry, vk_instance).create_xcb_surface(&info, None)
            }
            .map_err(vk_failed("vkCreateXcbSurfaceKHR", subject))?
        }
        (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(window)) => {
            let info = vk::WaylandSurfaceCreateInfoKHR::default()
                .display(display.display.as_ptr())
                .surface(window.surface.as_ptr());
            // SAFETY: the instance has the extension. The caller guarantees the connection and the
            // window's surface.
            unsafe {
                khr::wayland_surface::Instance::new(entry, vk_instance)
                    .create_wayland_surface(&info, None)
            }
            .map_err(vk_failed("vkCreateWaylandSurfaceKHR", subject))?
        }
        #[cfg(target_os = "macos")]
        (RawDisplayHandle::AppKit(_), RawWindowHandle::AppKit(window)) => {
            let main = objc2::MainThreadMarker::new().ok_or_else(|| {
                Error::new(
                    codes::GPU_WINDOW,
                    format!("{subject} can only be made on the main thread, where AppKit is used"),
                )
            })?;
            // SAFETY: the caller guarantees the window, whose handle is its NSView.
            let layer = unsafe { appkit::Layer::of(window.ns_view.cast().as_ref(), main) };
            let info = vk::MetalSurfaceCreateInfoEXT {
                p_layer: layer.as_ptr(),
                ..Default::default()
            };
            // SAFETY: the instance has the extension. The layer is a CAMetalLayer, which is
            // returned with the surface, so the caller keeps it as long.
            let raw = unsafe {
                ext::metal_surface::Instance::new(entry, vk_instance)
                    .create_metal_surface(&info, None)
            }
            .map_err(vk_failed("vkCreateMetalSurfaceEXT", subject))?;
            return Ok(RawSurface {
                raw,
                _layer: Some(layer),
            });
        }
        _ => return Err(unsupported(format_args!("{window:?} on {display:?}"))),
    };
    Ok(RawSurface {
        raw,
        #[cfg(target_os = "macos")]
        _layer: None,
    })
}

fn unsupported(handles: fmt::Arguments<'_>) -> Error {
    Error::new(
        codes::GPU_WINDOW_SYSTEM,
        format!(
            "can't present to {handles}: the engine presents to windows of Win32, Xlib, XCB, \
             Wayland and, on macOS, AppKit"
        ),
    )
}

#[cfg(test)]
mod tests {
    use std::ptr::NonNull;

    use raw_window_handle::{
        AndroidDisplayHandle, AppKitDisplayHandle, UiKitDisplayHandle, WaylandDisplayHandle,
        WebDisplayHandle, WindowsDisplayHandle, XcbDisplayHandle, XlibDisplayHandle,
    };

    use super::*;

    /// Each window system has its own extension, whatever the OS, and an instance asks for it.
    #[test]
    fn each_window_system_has_its_extension() {
        let wayland = WaylandDisplayHandle::new(NonNull::dangling());
        for (display, system) in [
            (WindowsDisplayHandle::new().into(), c"VK_KHR_win32_surface"),
            (
                XlibDisplayHandle::new(None, 0).into(),
                c"VK_KHR_xlib_surface",
            ),
            (XcbDisplayHandle::new(None, 0).into(), c"VK_KHR_xcb_surface"),
            (wayland.into(), c"VK_KHR_wayland_surface"),
            (AppKitDisplayHandle::new().into(), c"VK_EXT_metal_surface"),
        ] {
            let extension = extension(display).expect("the engine runs on it");
            assert_eq!(extension, system, "{display:?}");
            assert!(EXTENSIONS.contains(&extension), "{display:?}");
        }
    }

    /// A window system the engine doesn't run on is refused by name.
    #[test]
    fn other_window_systems_are_refused() {
        for (display, name) in [
            (RawDisplayHandle::from(UiKitDisplayHandle::new()), "UiKit"),
            (AndroidDisplayHandle::new().into(), "Android"),
            (WebDisplayHandle::new().into(), "Web"),
        ] {
            let error = extension(display).expect_err("the engine doesn't run on it");
            assert_eq!(error.code(), codes::GPU_WINDOW_SYSTEM);
            assert!(error.to_string().contains(name), "{error}");
        }
    }
}
