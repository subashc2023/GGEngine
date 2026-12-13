//! Surfaces, through which Vulkan presents to a window.

use std::ptr;
use std::sync::Arc;

use ash::{khr, vk};
use gg_core::{Error, Result};
use raw_window_handle::{HandleError, HasDisplayHandle, HasWindowHandle};

use crate::codes;
use crate::window_system::{self, RawSurface};
use crate::{DisplayLight, Instance};

/// A window the engine can present to: any type with raw window handles, such as winit's.
pub trait Window: HasWindowHandle + HasDisplayHandle + Send + Sync {}

impl<T: HasWindowHandle + HasDisplayHandle + Send + Sync + ?Sized> Window for T {}

/// The brightest light a display shows, as multiples of SDR's white ([`Surface::headroom`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Headroom {
    /// At the screen's brightness now. It's 1 while nothing on the screen is HDR, and the OS eases
    /// it up once something is.
    pub(crate) now: f32,
    /// At any brightness: above 1 on a display that shows HDR.
    pub(crate) most: f32,
}

impl Headroom {
    /// What frames can show now: the most while the OS still says 1, because it raises that only
    /// once HDR frames show.
    pub(crate) fn shown(self) -> f32 {
        let shown = if self.now > 1.0 { self.now } else { self.most };
        if shown.is_finite() {
            shown.max(1.0)
        } else {
            1.0
        }
    }
}

/// A window's Vulkan surface. It holds the window, which must outlive it.
pub struct Surface {
    instance: Arc<Instance>,
    raw: RawSurface,
    /// The window's name in the debug names and errors of the surface and its swapchain.
    name: String,
    /// Held so that the window outlives the surface, and a lost surface can be remade for it.
    window: Arc<dyn Window>,
}

impl Surface {
    /// A surface for `window`, of an `instance` made for windows.
    ///
    /// `name` tells the window apart in debug names and errors. These are the surface's,
    /// `{name} surface`, and its swapchain's, such as `{name} swapchain image 0`.
    pub fn new(instance: &Arc<Instance>, window: Arc<dyn Window>, name: &str) -> Result<Self> {
        if instance.surface_fn().is_none() {
            return Err(Error::new(
                codes::GPU_NO_SURFACE,
                "the Vulkan instance was made to render offscreen, so it can't present to a window",
            ));
        }
        let handle_error = |error: HandleError| {
            Error::new(codes::GPU_WINDOW, "can't get the window's handles").with_source(error)
        };
        let display = window.display_handle().map_err(handle_error)?.as_raw();
        let handle = window.window_handle().map_err(handle_error)?.as_raw();
        // SAFETY: the surface holds the window, the instance and the raw surface, and its drop
        // destroys the Vulkan surface before them.
        let raw = unsafe { window_system::create_surface(instance, display, handle, name) }?;
        Ok(Self {
            instance: instance.clone(),
            raw,
            name: name.to_owned(),
            window,
        })
    }

    /// A surface for the same window and name, replacing this one when lost.
    ///
    /// Fails if the window's handles are gone, as a closed window's are.
    pub(crate) fn remake(&self) -> Result<Self> {
        Self::new(&self.instance, self.window.clone(), &self.name)
    }

    /// How far past SDR's white the display the window is on shows, where the OS says.
    ///
    /// Only macOS says, as its EDR headroom. KosmicKrisp offers every color space for any display,
    /// so the surface's formats don't tell whether the display shows HDR. `None` on other
    /// platforms, off the main thread, and while the window is on no display.
    pub(crate) fn headroom(&self) -> Option<Headroom> {
        #[cfg(target_os = "macos")]
        {
            use objc2::rc::Retained;
            use objc2::runtime::AnyObject;
            use objc2::{MainThreadMarker, msg_send};
            use raw_window_handle::RawWindowHandle;

            MainThreadMarker::new()?;
            let RawWindowHandle::AppKit(handle) = self.window.window_handle().ok()?.as_raw() else {
                return None;
            };
            let view = handle.ns_view.as_ptr().cast::<AnyObject>();
            // SAFETY: the view is the window's NSView, live while the surface holds the window.
            // AppKit is used on the main thread, as checked. NSView's `window` and NSWindow's
            // `screen` return objects or nil, and the NSScreen's properties are CGFloats.
            let (now, most): (f64, f64) = unsafe {
                let window: Option<Retained<AnyObject>> = msg_send![view, window];
                let screen: Option<Retained<AnyObject>> = msg_send![&*window?, screen];
                let screen = screen?;
                (
                    msg_send![&*screen, maximumExtendedDynamicRangeColorComponentValue],
                    msg_send![
                        &*screen,
                        maximumPotentialExtendedDynamicRangeColorComponentValue
                    ],
                )
            };
            Some(Headroom {
                now: now as f32,
                most: most as f32,
            })
        }
        #[cfg(not(target_os = "macos"))]
        None
    }

    /// What the OS says of the light of the display the window is on. Only Windows says.
    ///
    /// It asks DXGI and the display configuration: about 0.3 ms, and 18 ms the first time, as DXGI
    /// loads. So it's for when the window may have moved.
    pub(crate) fn display_light(&self) -> DisplayLight {
        #[cfg(target_os = "windows")]
        if let Ok(handle) = self.window.window_handle()
            && let raw_window_handle::RawWindowHandle::Win32(handle) = handle.as_raw()
        {
            return crate::display_light::read(handle.hwnd);
        }
        DisplayLight::default()
    }

    /// Has the window show what a swapchain just made on this thread set of it, such as its color
    /// space.
    ///
    /// Only macOS needs it. The driver sets the window's layer as it makes a swapchain, and Core
    /// Animation keeps a thread's changes to layers until its run loop commits them. The render
    /// thread has no run loop, nor an autorelease pool of its own. Uncommitted, the layer would
    /// clip HDR at SDR's white.
    pub(crate) fn commit(&self) {
        #[cfg(target_os = "macos")]
        objc2::rc::autoreleasepool(|_| {
            if let Some(transaction) = objc2::runtime::AnyClass::get(c"CATransaction") {
                // SAFETY: CATransaction's `flush` takes and returns nothing. It commits this
                // thread's own transaction, so any thread may send it.
                let () = unsafe { objc2::msg_send![transaction, flush] };
            }
        });
    }

    pub(crate) fn raw(&self) -> vk::SurfaceKHR {
        self.raw.raw
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// Checks that `instance` made the surface.
    ///
    /// A surface works only with devices of the instance that made it.
    ///
    /// # Panics
    ///
    /// If another instance made it.
    pub(crate) fn check_instance(&self, instance: &Instance) {
        assert!(
            ptr::eq(Arc::as_ptr(&self.instance), instance),
            "the surface was made by another Vulkan instance than the device's; a surface is used \
             only with the devices of the instance that made it"
        );
    }

    pub(crate) fn surface_fn(&self) -> &khr::surface::Instance {
        self.instance
            .surface_fn()
            .expect("a surface's instance was made for a window")
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: a swapchain that owns a surface destroys the swapchain before dropping the
        // surface, or leaves both undestroyed if the device hung
        // (VUID-vkDestroySurfaceKHR-surface-01266).
        unsafe { self.surface_fn().destroy_surface(self.raw(), None) };
    }
}

#[cfg(test)]
mod tests {
    use super::Headroom;

    /// Frames show up to what the OS says now, and up to the most while it still says none. What
    /// isn't a headroom is none.
    #[test]
    fn frames_show_up_to_the_headroom_there_is_now() {
        let shown = |now, most| Headroom { now, most }.shown();
        assert_eq!(shown(4.0, 16.0), 4.0);
        assert_eq!(shown(1.0, 16.0), 16.0);
        assert_eq!(shown(1.0, 1.0), 1.0);
        assert_eq!(shown(0.0, 0.5), 1.0);
        assert_eq!(shown(f32::NAN, f32::INFINITY), 1.0);
    }
}
