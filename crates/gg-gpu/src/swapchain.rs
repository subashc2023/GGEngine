//! The swapchain: the images a window shows, rebuilt when the window changes size.

use std::sync::Arc;
use std::time::{Duration, Instant};

use ash::vk;
use gg_core::{Error, Result};
use tracing::{debug, info, trace, warn};

use crate::wait::{self, Watch};
use crate::{COLOR_RANGE, Device, Surface, vk_error, vk_failed};

/// The images a window presents, in turn.
pub struct Swapchain {
    device: Arc<Device>,
    surface: Surface,
    raw: vk::SwapchainKHR,
    format: vk::SurfaceFormatKHR,
    present_mode: vk::PresentModeKHR,
    /// The surface's present modes, which [`Swapchain::set_vsync`] chooses from.
    present_modes: Vec<vk::PresentModeKHR>,
    /// Signaled by each paced acquire once the display has let go of the image. Reset after the
    /// wait on it.
    available: vk::Fence,
    /// Whether a paced acquire's wait on `available`, or its reset, failed.
    ///
    /// If so, the next paced acquire waits and resets first. So no acquire signals the fence while
    /// it may be signaled.
    available_owed: bool,
    extent: vk::Extent2D,
    /// The window's size, for surfaces that take their size from the swapchain.
    window_extent: vk::Extent2D,
    images: Vec<vk::Image>,
    views: Vec<vk::ImageView>,
    /// Per image: signaled when the frame rendering into it finishes, waited on by its present.
    ///
    /// They are per image, not per frame in flight, because a present may still wait on its
    /// semaphore when the next frame starts. Acquiring the image again shows the wait is over
    /// (<https://docs.vulkan.org/guide/latest/swapchain_semaphore_reuse.html>).
    rendered: Vec<vk::Semaphore>,
    /// By image index: the fence its last present signals once done with its semaphore, and
    /// whether that present may be pending. Empty on a device without present fences
    /// ([`Device::present_fences`]). The semaphores are destroyed only once every present is done.
    presents: Vec<(vk::Fence, bool)>,
    /// Set when the swapchain no longer matches the window and must be rebuilt.
    stale: bool,
    /// Set when the window's surface was lost. The next acquire makes another surface, and the
    /// swapchain again.
    surface_lost: bool,
    /// Set once a failure is for good, as [`Swapchain::lost`] says.
    ///
    /// The swapchain presents nothing again, and frames leave it out. The exception is a frame
    /// it's the first target of: [`Swapchain::acquire`] fails for that frame.
    lost: bool,
}

impl Swapchain {
    /// A swapchain for `surface`.
    ///
    /// It is sized to the window's `width` and `height` where the surface doesn't set its own
    /// size. The device's graphics queue must be able to present to the surface. With `vsync`, it
    /// presents at the display's refresh rate. Otherwise it presents as fast as frames render,
    /// where the device can without tearing. Its objects are named after the surface's window, as
    /// [`Surface::new`] says.
    ///
    /// # Panics
    ///
    /// If the surface was made by another instance than the device's.
    pub fn new(
        device: &Arc<Device>,
        surface: Surface,
        width: u32,
        height: u32,
        vsync: bool,
    ) -> Result<Self> {
        let _zone = gg_core::zone!();
        surface.check_instance(device.instance());
        let gpu = device.name();
        if device.swapchain_fn().is_none() {
            return Err(Error::new(
                "gpu.no_swapchain",
                format!("device {gpu:?} was opened without a surface, so it can't present"),
            ));
        }
        let name = surface.name();
        let (formats, present_modes) = support(device, &surface)?;
        let format = choose_format(&formats).ok_or_else(|| {
            Error::new(
                "gpu.no_surface_format",
                format!("{} offers no formats for the window", device.name()),
            )
        })?;
        debug!(modes = ?present_modes, "Present modes");
        let present_mode = choose_present_mode(&present_modes, vsync);
        // SAFETY: the device is live.
        let available = unsafe {
            device
                .raw()
                .create_fence(&vk::FenceCreateInfo::default(), None)
        }
        .map_err(vk_failed(
            "vkCreateFence",
            format_args!("fence \"{name} swapchain image available\""),
        ))?;
        // SAFETY: the fence is live, and the surface is of the device's instance.
        unsafe {
            device.set_name(available, &format!("{name} swapchain image available"));
            device.set_name(surface.raw(), &format!("{name} surface"));
        }
        // From here on, dropping `swapchain` destroys the fence.
        let mut swapchain = Self {
            device: device.clone(),
            surface,
            raw: vk::SwapchainKHR::null(),
            format,
            present_mode,
            present_modes,
            available,
            available_owed: false,
            extent: vk::Extent2D::default(),
            window_extent: vk::Extent2D { width, height },
            images: Vec::new(),
            views: Vec::new(),
            rendered: Vec::new(),
            presents: Vec::new(),
            stale: true,
            surface_lost: false,
            lost: false,
        };
        swapchain.rebuild()?;
        Ok(swapchain)
    }

    /// The format of the images it presents. Pipelines drawing into them are made for it.
    pub fn format(&self) -> crate::Format {
        crate::Format::new(self.format.format)
    }

    /// Whether the swapchain is lost for good and presents nothing again.
    ///
    /// It is lost in either case:
    ///
    /// - Acquiring, rebuilding or presenting failed. Running out of memory doesn't count, because
    ///   the swapchain is then rebuilt. Nor does the device's loss, which fails every frame.
    /// - Its window's surface was lost and another couldn't be made, as when the window is gone.
    ///
    /// Frames go on without it, into their other targets. A frame it's the first target of fails
    /// to begin, with `gpu.swapchain_lost`. Only another swapchain, with another surface, presents
    /// to the window.
    pub fn lost(&self) -> bool {
        self.lost
    }

    /// Tells the swapchain the window is now `width` by `height`.
    ///
    /// The swapchain is rebuilt before the next frame if its size no longer matches.
    pub fn resize(&mut self, width: u32, height: u32) {
        self.window_extent = vk::Extent2D { width, height };
        if self.window_extent != self.extent {
            self.stale = true;
        }
    }

    /// Sets whether the swapchain presents at the display's refresh rate, from the next frame.
    ///
    /// With `vsync`, it presents at the refresh rate. Without, it presents as fast as frames
    /// render, as [`Swapchain::new`] says. A change rebuilds the swapchain.
    pub fn set_vsync(&mut self, vsync: bool) {
        let mode = choose_present_mode(&self.present_modes, vsync);
        if mode != self.present_mode {
            self.present_mode = mode;
            self.stale = true;
            info!(window = self.surface.name(), present_mode = ?mode, "Present mode changed");
        }
    }

    /// Acquires the next image and signals `acquired` for the GPU to wait on.
    ///
    /// With `pace`, it waits until the display has let go of the image. Without, it takes an image
    /// only if one is free at once. With `pace`, it adds the display wait to `waited`, excluding a
    /// rebuild first. Returns `None` when there's nothing to present to:
    ///
    /// - The window has no area.
    /// - The swapchain went out of date and is rebuilt for the next frame.
    /// - Without `pace`, no image is free yet.
    ///
    /// A failure leaves `acquired` unsignaled:
    ///
    /// - A lost surface is made again, with the swapchain, then acquired from once more.
    /// - Running out of memory leaves the swapchain to rebuild at the next acquire.
    /// - The device's loss fails every frame.
    /// - Any other failure, or a surface that can't be made again, leaves the swapchain lost
    ///   ([`Swapchain::lost`]), and every acquire after fails with `gpu.swapchain_lost`.
    ///
    /// An image acquired is given at any outcome that follows, so it's presented and its semaphore
    /// waited on. A failed wait for the display only leaves the frame unpaced, and the next paced
    /// acquire waits first.
    ///
    /// # Safety
    ///
    /// `acquired` must be unsignaled, with no wait on it pending.
    pub(crate) unsafe fn acquire(
        &mut self,
        acquired: vk::Semaphore,
        pace: bool,
        waited: &mut Duration,
    ) -> Result<Option<u32>> {
        if self.lost {
            let name = self.surface.name();
            return Err(Error::new(
                "gpu.swapchain_lost",
                format!(
                    "swapchain \"{name} swapchain\" was lost, as a failure before said, and \
                     presents nothing again; drop it and make another for the window"
                ),
            ));
        }
        let mut remade = false;
        loop {
            if self.surface_lost {
                remade = true;
                if let Err(error) = self.remake_surface() {
                    // The swapchain is lost for good unless the device was lost or memory ran out.
                    // After either, the next acquire tries again. A gone window has no surface to
                    // make.
                    let again = matches!(failure(&error), Failure::Device | Failure::Memory);
                    self.lost |= !again;
                    return Err(error);
                }
            }
            // SAFETY: the caller guarantees the semaphore, and a failure leaves it unsignaled.
            let tried = unsafe { self.try_acquire(acquired, pace, waited) };
            if let Err(error) = &tried {
                self.note(error);
                // A surface lost again, just after it was made, is lost for good.
                if self.surface_lost && !remade {
                    continue;
                }
                self.lost |= self.surface_lost;
            }
            return tried;
        }
    }

    /// Notes what `error` leaves the swapchain to do, as [`failure`] sorts it.
    fn note(&mut self, error: &Error) {
        match failure(error) {
            Failure::Device => {}
            Failure::Surface => self.surface_lost = true,
            Failure::Memory => self.stale = true,
            Failure::Lost => self.lost = true,
        }
    }

    /// Replaces a lost surface.
    ///
    /// It does so once the device is idle and the lost surface's swapchain and objects are
    /// destroyed. The next acquire rebuilds the swapchain on the new surface, in the format and
    /// present mode chosen before. Fails if the window is gone, or if the new surface can't take
    /// that format or present from the graphics queue.
    fn remake_surface(&mut self) -> Result<()> {
        let _zone = gg_core::zone!();
        self.device.wait_idle()?;
        // SAFETY: the device is idle, so nothing uses the swapchain or its objects. The surface
        // goes after the swapchain, because it's replaced below.
        unsafe {
            self.destroy_views_and_semaphores();
            self.swapchain_fn().destroy_swapchain(self.raw, None);
        }
        self.raw = vk::SwapchainKHR::null();
        self.images.clear();
        self.stale = true;
        let surface = self.surface.remake()?;
        // SAFETY: the surface is live, and of the device's instance.
        unsafe { (self.device).set_name(surface.raw(), &format!("{} surface", surface.name())) };
        let (formats, modes) = support(&self.device, &surface)?;
        if !formats.contains(&self.format) {
            let name = surface.name();
            return Err(Error::new(
                "gpu.no_surface_format",
                format!(
                    "surface \"{name} surface\", made again, offers no {:?} for the swapchain",
                    self.format.format
                ),
            ));
        }
        if !modes.contains(&self.present_mode) {
            self.present_mode = vk::PresentModeKHR::FIFO;
        }
        self.present_modes = modes;
        // The lost surface goes here, after the swapchain made on it.
        self.surface = surface;
        self.surface_lost = false;
        info!(window = self.surface.name(), "Surface made again");
        Ok(())
    }

    /// Waits for the fence a paced acquire signaled and resets it.
    ///
    /// A failure is noted, so that the next paced acquire waits again.
    fn wait_available(&mut self) -> Result<()> {
        let fences = [self.available];
        let raw = self.device.raw();
        let name = self.surface.name();
        let fence = format_args!("fence \"{name} swapchain image available\"");
        let waited = self
            .device
            .wait(Watch::DISPLAY, "vkWaitForFences", fence, |timeout| {
                // SAFETY: an acquire signaled the fence, or will, and nothing else uses it.
                wait::timed_out(unsafe { raw.wait_for_fences(&fences, true, timeout) })
            })
            .and_then(|()| {
                // SAFETY: the fence is signaled, and nothing else uses it.
                unsafe { raw.reset_fences(&fences) }.map_err(vk_failed("vkResetFences", fence))
            });
        self.available_owed = waited.is_err();
        waited
    }

    /// Does what [`Swapchain::acquire`] does, except what a failure leaves the swapchain to do.
    ///
    /// # Safety
    ///
    /// As for [`Swapchain::acquire`].
    unsafe fn try_acquire(
        &mut self,
        acquired: vk::Semaphore,
        pace: bool,
        waited: &mut Duration,
    ) -> Result<Option<u32>> {
        if self.stale && !self.rebuild()? {
            return Ok(None);
        }
        if pace && self.available_owed {
            // Nothing is acquired yet, so a failure here leaves nothing behind.
            self.wait_available()?;
        }
        let swapchain_fn = self.swapchain_fn();
        let fence = if pace {
            self.available
        } else {
            vk::Fence::null()
        };
        let start = Instant::now();
        let _zone = pace.then(|| gg_core::zone!("wait for the display"));
        let acquire = |timeout| {
            // SAFETY: the swapchain is live, and the caller guarantees the semaphore. The fence is
            // unsignaled, since it's reset after each wait on it. An acquire that times out
            // acquires nothing, and signals neither.
            unsafe { swapchain_fn.acquire_next_image(self.raw, timeout, acquired, fence) }
        };
        // Paced, it waits for the display in slices, warning while the display holds every image.
        let acquired = if pace {
            let mut outcome = None;
            let name = self.surface.name();
            let subject = format_args!("an image of swapchain \"{name} swapchain\"");
            let call = "vkAcquireNextImageKHR";
            self.device.wait(Watch::DISPLAY, call, subject, |timeout| {
                match acquire(timeout) {
                    Err(vk::Result::TIMEOUT | vk::Result::NOT_READY) => Ok(false),
                    acquired => {
                        outcome = Some(acquired);
                        Ok(true)
                    }
                }
            })?;
            outcome.expect("a finished wait kept the acquire's outcome")
        } else {
            acquire(0)
        };
        let image = match acquired {
            // A suboptimal image is still presented. The swapchain is rebuilt after it.
            Ok((image, suboptimal)) => {
                self.stale |= suboptimal;
                // Waits until the display has let go of the image. Under FIFO that is at a
                // vertical sync, so frames start once per refresh. Waiting only for the GPU to
                // finish the frame before last let frames start in pairs at 240 Hz: 1 ms apart,
                // then 7 ms. The display still showed one per refresh. The image is acquired and
                // its semaphore signaled whether or not the wait succeeds. A failure leaves the
                // wait to the next paced acquire, and the image is still given, to present.
                if pace && let Err(error) = self.wait_available() {
                    warn!(
                        code = error.code(),
                        swapchain = self.surface.name(),
                        "{error:#}; the frame goes unpaced"
                    );
                }
                Some(image)
            }
            // Nothing was acquired, so the semaphore stays unsignaled.
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                self.stale = true;
                None
            }
            Err(vk::Result::NOT_READY | vk::Result::TIMEOUT) if !pace => None,
            Err(e) => {
                let (name, vk::Extent2D { width, height }) = (self.surface.name(), self.extent);
                let subject =
                    format_args!("swapchain \"{name} swapchain\" of {width}x{height} pixels");
                return Err(vk_error("vkAcquireNextImageKHR", subject, e));
            }
        };
        if pace {
            *waited += start.elapsed();
        }
        Ok(image)
    }

    /// The fence the present of image `image` signals once done with the image's semaphore, made
    /// unsignaled. `None` on a device without present fences, or if the image's last present
    /// isn't done within a second.
    ///
    /// The last present is done in practice: acquiring the image again shows its semaphore wait
    /// is over. A fence is made for each image the first time it presents.
    pub(crate) fn present_fence(&mut self, image: u32) -> Option<vk::Fence> {
        if !self.device.present_fences() {
            return None;
        }
        let image = image as usize;
        let raw = self.device.raw();
        let name = self.surface.name();
        while self.presents.len() <= image {
            let i = self.presents.len();
            // SAFETY: the device is live.
            let fence = unsafe { raw.create_fence(&vk::FenceCreateInfo::default(), None) };
            let fence = (fence.map_err(vk_failed(
                "vkCreateFence",
                format_args!("fence \"{name} swapchain present {i}\""),
            )))
            .inspect_err(|error| debug!(code = error.code(), "{error:#}"))
            .ok()?;
            // SAFETY: the fence is live.
            unsafe { (self.device).set_name(fence, &format!("{name} swapchain present {i}")) };
            self.presents.push((fence, false));
        }
        let (fence, pending) = self.presents[image];
        if pending {
            // SAFETY: the fence is live, and only presents signal it.
            let done = unsafe { raw.wait_for_fences(&[fence], true, 1_000_000_000) };
            if let Err(e) = done {
                let subject = format_args!("fence \"{name} swapchain present {image}\"");
                let error = vk_error("vkWaitForFences", subject, e);
                debug!(code = error.code(), "{error:#}");
                return None;
            }
        }
        // SAFETY: the fence is live, and signaled or never submitted, so nothing waits to signal
        // it.
        let reset = unsafe { raw.reset_fences(&[fence]) };
        self.presents[image].1 = false;
        reset.ok().map(|()| fence)
    }

    /// Notes how presenting image `image` went, and whether its present fence (`fenced`) is
    /// pending.
    ///
    /// - Suboptimal, out of date, or out of memory: the swapchain is rebuilt, with its semaphores,
    ///   before the next frame. Out of memory left its image acquired and its semaphore signaled.
    /// - A lost surface: the surface is made again at the next acquire.
    /// - Any other failure except the device's loss: the swapchain is lost ([`Swapchain::lost`]).
    ///
    /// A present enqueued signals its fence. One is enqueued unless it failed for want of memory
    /// or the device's loss.
    pub(crate) fn presented(&mut self, image: u32, fenced: bool, result: vk::Result) -> Result<()> {
        let enqueued = !matches!(
            result,
            vk::Result::ERROR_OUT_OF_HOST_MEMORY
                | vk::Result::ERROR_OUT_OF_DEVICE_MEMORY
                | vk::Result::ERROR_DEVICE_LOST
        );
        if fenced && let Some(present) = self.presents.get_mut(image as usize) {
            present.1 = enqueued;
        }
        let presented = self.present_result(result);
        if let Err(error) = &presented {
            self.note(error);
        }
        presented
    }

    fn present_result(&mut self, result: vk::Result) -> Result<()> {
        match result {
            vk::Result::SUCCESS => Ok(()),
            // An out-of-date present's semaphore wait still happens, so the frame's resources
            // are freed as usual.
            vk::Result::SUBOPTIMAL_KHR | vk::Result::ERROR_OUT_OF_DATE_KHR => {
                self.stale = true;
                Ok(())
            }
            e => {
                let (name, vk::Extent2D { width, height }) = (self.surface.name(), self.extent);
                let subject =
                    format_args!("swapchain \"{name} swapchain\" of {width}x{height} pixels");
                Err(vk_error("vkQueuePresentKHR", subject, e))
            }
        }
    }

    pub(crate) fn raw(&self) -> vk::SwapchainKHR {
        self.raw
    }

    /// The handle of the device that made it.
    pub(crate) fn device(&self) -> vk::Device {
        self.device.handle()
    }

    /// The `image`th image, its view and the swapchain's size.
    pub(crate) fn image(&self, image: u32) -> (vk::Image, vk::ImageView, vk::Extent2D) {
        let image = image as usize;
        (self.images[image], self.views[image], self.extent)
    }

    /// The semaphore the `image`th image's frame signals for its present.
    pub(crate) fn rendered(&self, image: u32) -> vk::Semaphore {
        self.rendered[image as usize]
    }

    fn swapchain_fn(&self) -> &ash::khr::swapchain::Device {
        self.device
            .swapchain_fn()
            .expect("a swapchain's device was opened for a surface")
    }

    /// Rebuilds the swapchain at the surface's current size.
    ///
    /// Returns `false` and leaves the swapchain stale if the window has no area, as when
    /// minimized.
    fn rebuild(&mut self) -> Result<bool> {
        let _zone = gg_core::zone!();
        let device = self.device.clone();
        let name = self.surface.name().to_owned();
        // SAFETY: the physical device and the surface are live.
        let capabilities = unsafe {
            self.surface
                .surface_fn()
                .get_physical_device_surface_capabilities(device.physical(), self.surface.raw())
        }
        .map_err(|e| {
            let gpu = device.name();
            let subject = format_args!("surface \"{name} surface\" on device {gpu:?}");
            vk_error("vkGetPhysicalDeviceSurfaceCapabilitiesKHR", subject, e)
        })?;
        // The window can resize between this query and the swapchain's creation below. The
        // creation then uses a size the surface just left. No query closes that race. Validation
        // passes it, because it checks the size against this query. The next acquire or present
        // reports out of date, and the swapchain is rebuilt again.
        // A current width of u32::MAX means the surface takes its size from the swapchain.
        let extent = if capabilities.current_extent.width == u32::MAX {
            let (min, max) = (capabilities.min_image_extent, capabilities.max_image_extent);
            vk::Extent2D {
                width: self.window_extent.width.clamp(min.width, max.width),
                height: self.window_extent.height.clamp(min.height, max.height),
            }
        } else {
            capabilities.current_extent
        };
        if extent.width == 0 || extent.height == 0 {
            return Ok(false);
        }
        // Frames in flight may still use the old swapchain's images and semaphores. Waiting for
        // the device doesn't cover presents, whose semaphore waits may still be pending. Their
        // fences do, where the device has them: destroying the semaphores waits for those.
        device.wait_idle()?;

        let max_images = match capabilities.max_image_count {
            0 => u32::MAX,
            max => max,
        };
        let composite_alpha = [
            vk::CompositeAlphaFlagsKHR::OPAQUE,
            vk::CompositeAlphaFlagsKHR::INHERIT,
            vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED,
            vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED,
        ]
        .into_iter()
        .find(|&alpha| capabilities.supported_composite_alpha.contains(alpha))
        .unwrap_or(vk::CompositeAlphaFlagsKHR::OPAQUE);
        let info = vk::SwapchainCreateInfoKHR::default()
            .surface(self.surface.raw())
            .min_image_count((capabilities.min_image_count + 1).min(max_images))
            .image_format(self.format.format)
            .image_color_space(self.format.color_space)
            .image_extent(extent)
            .image_array_layers(1)
            .image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT)
            .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
            .pre_transform(capabilities.current_transform)
            .composite_alpha(composite_alpha)
            .present_mode(self.present_mode)
            .clipped(true)
            .old_swapchain(self.raw);
        let swapchain_fn = device
            .swapchain_fn()
            .expect("a swapchain's device was opened for a surface");
        let first = self.raw == vk::SwapchainKHR::null();
        // SAFETY: the surface is live, and the device is idle, so nothing uses the old swapchain,
        // its views or its semaphores. Creating the new swapchain retires the old one. The new
        // one's objects are live as they're named.
        unsafe {
            let created = swapchain_fn.create_swapchain(&info, None);
            if created.is_err() {
                // The old swapchain is destroyed here, and the next rebuild starts afresh. The old
                // swapchain is retired whether or not the new one is made, and a create may name
                // only one that isn't retired (VUID-VkSwapchainCreateInfoKHR-oldSwapchain-01933).
                self.destroy_views_and_semaphores();
                swapchain_fn.destroy_swapchain(self.raw, None);
                self.raw = vk::SwapchainKHR::null();
                self.images.clear();
            }
            let raw = created.map_err(vk_failed(
                "vkCreateSwapchainKHR",
                format_args!(
                    "swapchain \"{name} swapchain\" of {}x{} {:?} pixels, presenting by {:?}",
                    extent.width, extent.height, self.format.format, self.present_mode
                ),
            ))?;
            self.destroy_views_and_semaphores();
            swapchain_fn.destroy_swapchain(self.raw, None);
            self.raw = raw;
            device.set_name(raw, &format!("{name} swapchain"));
            self.extent = extent;
            self.images = swapchain_fn.get_swapchain_images(raw).map_err(vk_failed(
                "vkGetSwapchainImagesKHR",
                format_args!("swapchain \"{name} swapchain\"'s images"),
            ))?;
            for (i, &image) in self.images.iter().enumerate() {
                let view_info = vk::ImageViewCreateInfo::default()
                    .image(image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(self.format.format)
                    .subresource_range(COLOR_RANGE);
                let view = device
                    .raw()
                    .create_image_view(&view_info, None)
                    .map_err(vk_failed(
                        "vkCreateImageView",
                        format_args!("image \"{name} swapchain image {i}\"'s view"),
                    ))?;
                self.views.push(view);
                let rendered = device
                    .raw()
                    .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
                    .map_err(vk_failed(
                        "vkCreateSemaphore",
                        format_args!("semaphore \"{name} swapchain image {i} rendered\""),
                    ))?;
                self.rendered.push(rendered);
                let image_name = format!("{name} swapchain image {i}");
                device.set_name(image, &image_name);
                device.set_name(view, &image_name);
                device.set_name(rendered, &format!("{image_name} rendered"));
            }
        }
        self.stale = false;
        // Dragging a window's edge rebuilds the swapchain every frame, so rebuilds log at trace.
        if first {
            info!(
                width = extent.width,
                height = extent.height,
                images = self.images.len(),
                format = ?self.format.format,
                color_space = ?self.format.color_space,
                present_mode = ?self.present_mode,
                "Swapchain created"
            );
        } else {
            trace!(
                width = extent.width,
                height = extent.height,
                "Swapchain rebuilt"
            );
        }
        Ok(true)
    }

    /// Waits for each present that may be pending, a second at most for all. Returns whether
    /// every one is done. Without present fences, it knows of none.
    fn wait_presents(&mut self) -> bool {
        let raw = self.device.raw();
        let deadline = Instant::now() + Duration::from_secs(1);
        for (fence, pending) in &mut self.presents {
            if !*pending {
                continue;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let timeout = u64::try_from(left.as_nanos()).unwrap_or(u64::MAX);
            // SAFETY: the fence is live, and only presents signal it.
            if unsafe { raw.wait_for_fences(&[*fence], true, timeout) }.is_err() {
                return false;
            }
            *pending = false;
        }
        true
    }

    /// Destroys the views, and the semaphores once every present is done with them.
    ///
    /// A present not done within a second, or one that never signals its fence, leaves the
    /// semaphores undestroyed: a leak beats destroying a semaphore a present waits on.
    ///
    /// # Safety
    ///
    /// The device must be idle.
    unsafe fn destroy_views_and_semaphores(&mut self) {
        let presented = self.wait_presents();
        let raw = self.device.raw();
        // SAFETY: the caller guarantees the GPU is done with the views, and the presents are done
        // with the semaphores.
        unsafe {
            for view in self.views.drain(..) {
                raw.destroy_image_view(view, None);
            }
            if presented {
                for semaphore in self.rendered.drain(..) {
                    raw.destroy_semaphore(semaphore, None);
                }
            } else if !self.rendered.is_empty() {
                warn!(
                    code = "gpu.semaphores_leaked",
                    swapchain = self.surface.name(),
                    "A present never finished, so the swapchain's semaphores are left undestroyed"
                );
                self.rendered.clear();
            }
        }
    }
}

impl Drop for Swapchain {
    fn drop(&mut self) {
        // Frames in flight may still use the images and semaphores. A hung GPU may use them for
        // good, so they are leaked.
        let _ = self.device.wait_idle();
        if self.device.hung() {
            return;
        }
        // An acquire whose fence wait failed may still signal the fence. So wait again, for a
        // second at most, else leave the fence undestroyed. A fence's leak beats a signal into a
        // destroyed fence.
        let fence_done = !self.available_owed || {
            let fences = [self.available];
            // SAFETY: the fence is live, and nothing else uses it.
            unsafe { (self.device.raw()).wait_for_fences(&fences, true, 1_000_000_000) }.is_ok()
        };
        if !fence_done {
            warn!(
                code = "gpu.fence_leaked",
                swapchain = self.surface.name(),
                "The swapchain's acquire fence never signaled, so it's left undestroyed"
            );
        }
        // SAFETY: the device is idle, so nothing uses the swapchain or its objects. The fence is
        // destroyed only once every acquire that signaled it was waited on. The surface is a
        // field, so it is destroyed after the swapchain.
        unsafe {
            self.destroy_views_and_semaphores();
            self.swapchain_fn().destroy_swapchain(self.raw, None);
            if fence_done {
                self.device.raw().destroy_fence(self.available, None);
            }
            // A pending present's fence is left undestroyed, like its semaphore.
            for &(fence, pending) in &self.presents {
                if !pending {
                    self.device.raw().destroy_fence(fence, None);
                }
            }
        }
    }
}

/// What a swapchain's failure leaves it to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The device was lost, which fails every frame.
    Device,
    /// The window's surface was lost. The next acquire makes another, and the swapchain on it.
    Surface,
    /// Memory ran out. The next acquire rebuilds the swapchain.
    Memory,
    /// Lost for good ([`Swapchain::lost`]).
    Lost,
}

/// What a swapchain's `error` leaves the swapchain to do, by the error's code.
pub(crate) fn failure(error: &Error) -> Failure {
    match error.code() {
        "gpu.device_lost" => Failure::Device,
        "gpu.surface_lost" => Failure::Surface,
        "gpu.out_of_memory" => Failure::Memory,
        _ => Failure::Lost,
    }
}

/// The formats and present modes `surface` offers `device`.
///
/// It first checks that the graphics queue presents to the surface.
fn support(
    device: &Device,
    surface: &Surface,
) -> Result<(Vec<vk::SurfaceFormatKHR>, Vec<vk::PresentModeKHR>)> {
    let (name, gpu) = (surface.name(), device.name());
    let surface_named = format_args!("surface \"{name} surface\" on device {gpu:?}");
    let (surface_fn, physical) = (surface.surface_fn(), device.physical());
    // SAFETY: the physical device and the surface are live, and the family is the device's.
    let presents = unsafe {
        surface_fn.get_physical_device_surface_support(
            physical,
            device.graphics_family(),
            surface.raw(),
        )
    }
    .map_err(vk_failed(
        "vkGetPhysicalDeviceSurfaceSupportKHR",
        surface_named,
    ))?;
    if !presents {
        return Err(Error::new(
            "gpu.no_present",
            format!("{gpu}'s graphics queue can't present to the window"),
        ));
    }
    // SAFETY: the physical device and the surface are live.
    let formats =
        unsafe { surface_fn.get_physical_device_surface_formats(physical, surface.raw()) }
            .map_err(vk_failed(
                "vkGetPhysicalDeviceSurfaceFormatsKHR",
                surface_named,
            ))?;
    // SAFETY: the physical device and the surface are live.
    let modes =
        unsafe { surface_fn.get_physical_device_surface_present_modes(physical, surface.raw()) }
            .map_err(vk_failed(
                "vkGetPhysicalDeviceSurfacePresentModesKHR",
                surface_named,
            ))?;
    Ok((formats, modes))
}

/// Chooses FIFO with `vsync`, else mailbox where available.
///
/// Mailbox renders as fast as the GPU can and shows the newest finished frame at each vertical
/// sync, without tearing. Every device supports FIFO. FIFO waits for vertical sync, so the frame
/// rate is the display's.
fn choose_present_mode(modes: &[vk::PresentModeKHR], vsync: bool) -> vk::PresentModeKHR {
    if !vsync && modes.contains(&vk::PresentModeKHR::MAILBOX) {
        vk::PresentModeKHR::MAILBOX
    } else {
        vk::PresentModeKHR::FIFO
    }
}

/// Prefers 8-bit BGRA or RGBA in sRGB, which desktop drivers offer for windows.
fn choose_format(formats: &[vk::SurfaceFormatKHR]) -> Option<vk::SurfaceFormatKHR> {
    formats
        .iter()
        .find(|format| {
            format.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR
                && matches!(
                    format.format,
                    vk::Format::B8G8R8A8_SRGB | vk::Format::R8G8B8A8_SRGB
                )
        })
        .or(formats.first())
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each failure maps to what it leaves the swapchain to do.
    ///
    /// A lost surface is made again, and out of memory rebuilds. The device's loss fails every
    /// frame. The rest lose the swapchain for good.
    #[test]
    fn a_swapchains_failures_remake_its_surface_rebuild_it_or_lose_it() {
        let failed = |result| failure(&vk_error("vkAcquireNextImageKHR", "a swapchain", result));
        assert_eq!(failed(vk::Result::ERROR_SURFACE_LOST_KHR), Failure::Surface);
        assert_eq!(
            failed(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY),
            Failure::Memory
        );
        assert_eq!(
            failed(vk::Result::ERROR_OUT_OF_HOST_MEMORY),
            Failure::Memory
        );
        assert_eq!(failed(vk::Result::ERROR_DEVICE_LOST), Failure::Device);
        let in_use = failed(vk::Result::ERROR_NATIVE_WINDOW_IN_USE_KHR);
        assert_eq!(in_use, Failure::Lost);
    }
}
