//! Surfaces, through which Vulkan presents to a window.

use std::ptr;
use std::sync::Arc;

use ash::{khr, vk};
use gg_core::{Error, Result};
use raw_window_handle::{HandleError, HasDisplayHandle, HasWindowHandle};

use crate::Instance;
use crate::codes;
use crate::window_system::{self, RawSurface};

/// A window the engine can present to: any type with raw window handles, such as winit's.
pub trait Window: HasWindowHandle + HasDisplayHandle + Send + Sync {}

impl<T: HasWindowHandle + HasDisplayHandle + Send + Sync + ?Sized> Window for T {}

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

    /// Whether the display the window is on can show light past SDR's white, where the surface's
    /// formats don't tell.
    ///
    /// Only macOS needs it, because KosmicKrisp offers every color space for any display. `None`
    /// on other platforms, off the main thread, and while the window is on no display.
    pub(crate) fn shows_past_white(&self) -> Option<bool> {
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
            // `screen` return objects or nil, and the NSScreen's property is a CGFloat.
            let most: f64 = unsafe {
                let window: Option<Retained<AnyObject>> = msg_send![view, window];
                let screen: Option<Retained<AnyObject>> = msg_send![&*window?, screen];
                msg_send![
                    &*screen?,
                    maximumPotentialExtendedDynamicRangeColorComponentValue
                ]
            };
            Some(most > 1.0)
        }
        #[cfg(not(target_os = "macos"))]
        None
    }

    /// Has the window show what a swapchain just made on this thread set of it, such as its color
    /// space.
    ///
    /// Only macOS needs it. The driver sets the window's layer as it makes a swapchain, and Core
    /// Animation keeps a thread's changes to layers until its run loop commits them. The render
    /// thread has no run loop. Uncommitted, the layer would clip HDR at SDR's white.
    pub(crate) fn commit(&self) {
        #[cfg(target_os = "macos")]
        if let Some(transaction) = objc2::runtime::AnyClass::get(c"CATransaction") {
            // SAFETY: CATransaction's `flush` takes and returns nothing. It commits this thread's
            // own transaction, so any thread may send it.
            let () = unsafe { objc2::msg_send![transaction, flush] };
        }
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
        // SAFETY: the swapchain that owns a surface is destroyed before it.
        unsafe { self.surface_fn().destroy_surface(self.raw(), None) };
    }
}
