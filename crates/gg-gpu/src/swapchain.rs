//! The swapchain: the images a window shows, rebuilt when the window changes size.
//!
//! Where the display can stretch its images over the window, a resize doesn't rebuild it at once.
//! Frames draw at the window's size into a stand-in image, which each present stretches into the
//! swapchain's image, until the size settles. A rebuild costs milliseconds of the driver's time
//! (`vkCreateSwapchainKHR`), so rebuilding at every size of a drag stutters.

use std::mem::ManuallyDrop;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ash::vk;
use gg_core::{Error, Result};
use tracing::{debug, info, trace, warn};

use crate::codes;
use crate::color_space::{self, hdr_format, sdr_format};
use crate::device::Retired;
use crate::frame::graph::Hazard;
use crate::image::{image_info, image_view, most_size};
use crate::surface::Headroom;
use crate::vma::{Allocation, Memory};
use crate::wait::{self, Watch};
use crate::{
    COLOR_RANGE, ColorSpace, Device, DisplayLight, HdrLight, Surface, loader, vk_error, vk_failed,
};

/// The images a window presents, in turn.
pub struct Swapchain {
    device: Arc<Device>,
    /// Dropped manually after `raw`, or leaked with `raw` if `device` hung.
    surface: ManuallyDrop<Surface>,
    raw: vk::SwapchainKHR,
    format: vk::SurfaceFormatKHR,
    /// Whether `format` or the surface changed since the swapchain was last made.
    reformatted: bool,
    /// The surface's formats as last asked, which `format` is chosen from.
    formats: Vec<vk::SurfaceFormatKHR>,
    /// Whether the window's display shows light past white, where the formats don't tell
    /// ([`Surface::headroom`]).
    shows_past_white: bool,
    /// How far past SDR's white the display shows now, where the OS says ([`Headroom::shown`]).
    headroom: Option<f32>,
    /// As of the last [`Swapchain::check_display`].
    light: DisplayLight,
    /// What the frames hold while HDR is asked for, whether or not the display takes it.
    hdr: Option<HdrLight>,
    /// As last asked ([`Swapchain::set_vsync`]).
    vsync: bool,
    /// Whether the swapchain's window is currently shown on screen ([`Swapchain::set_visible`]).
    ///
    /// Shared atomically so the window event thread can clear it on minimize or occlusion while
    /// the render thread is blocked inside a paced acquire wait.
    visible: Arc<AtomicBool>,
    present_mode: vk::PresentModeKHR,
    /// The surface's present modes, which `present_mode` is chosen from.
    present_modes: Vec<vk::PresentModeKHR>,
    /// Signaled by each paced acquire once the display has let go of the image. Reset after the
    /// wait on it.
    available: vk::Fence,
    /// Whether a paced acquire's wait on `available`, or its reset, failed.
    ///
    /// If so, the next paced acquire waits and resets first. So no acquire signals the fence while
    /// it may be signaled.
    available_owed: bool,
    /// The image acquired ahead of the frame that draws into it ([`Swapchain::acquire_ahead`]).
    ahead: Option<u32>,
    /// What the acquire of `ahead` signals. Unsignaled with nothing pending while there's no such
    /// image, and null before the first. A frame that takes the image trades its own semaphore for
    /// it.
    ahead_acquired: vk::Semaphore,
    extent: vk::Extent2D,
    /// The window's size, as last told ([`Swapchain::resize`]).
    window_extent: vk::Extent2D,
    /// Set when the swapchain may no longer match the window: the window's size changed, or an
    /// acquire or a present said suboptimal. Where the swapchain stretches, it lags before it's
    /// rebuilt; elsewhere it's rebuilt before the next frame.
    ///
    /// A suboptimal present can say a resize before [`Swapchain::resize`] does. During a drag,
    /// every rebuilt frame presented suboptimal, and rebuilding at once for that kept the lag from
    /// beginning.
    mismatched: bool,
    /// Whether the swapchain was made to be stretched over a window of another size
    /// ([`stretches`]).
    stretches: bool,
    /// Set while the swapchain lags; `None` while the sizes match, or before a rebuild.
    ///
    /// It's boxed because it's large and rare. Inline, it made gg-renderer's `Output`, which holds
    /// a swapchain, trip clippy's `large_enum_variant`.
    lag: Option<Box<Lag>>,
    images: Vec<vk::Image>,
    views: Vec<vk::ImageView>,
    /// Per image: signaled when the frame rendering into it finishes, waited on by its present.
    ///
    /// They are per image, not per frame in flight, because a present may still wait on its
    /// semaphore when the next frame starts. Acquiring the image again shows the wait is over
    /// (<https://docs.vulkan.org/guide/latest/swapchain_semaphore_reuse.html>).
    rendered: Vec<vk::Semaphore>,
    /// Parallel to `rendered`: whether the image's last enqueued present had no present fence, so
    /// its semaphore cannot be proven idle by [`Swapchain::wait_presents`] alone.
    unfenced_presents: Vec<bool>,
    /// By image index: the fence its last present signals once done with its semaphore, and
    /// whether that present may be pending. Empty on a device without present fences
    /// ([`Device::present_fences`]). The semaphores are destroyed only once every present is done.
    presents: Vec<(vk::Fence, bool)>,
    /// Set when the swapchain must be rebuilt before the next frame, whether or not it stretches:
    /// its format or present mode changed, an acquire or a present said out of date, or memory
    /// ran out.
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
    /// presents at the display's refresh rate. Otherwise it presents as fast as frames render, if
    /// the driver can ([`Swapchain::vsync_forced`]), and tears only if the driver has no way
    /// around it. Its objects are named after the surface's window, as [`Surface::new`] says.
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
                codes::GPU_NO_SWAPCHAIN,
                format!("device {gpu:?} was opened without a surface, so it can't present"),
            ));
        }
        let name = surface.name();
        let (formats, present_modes) = support(device, &surface)?;
        let format = sdr_format(&formats).ok_or_else(|| {
            Error::new(
                codes::GPU_NO_SURFACE_FORMAT,
                format!("{} offers no formats for the window", device.name()),
            )
        })?;
        debug!(modes = ?present_modes, "Present modes");
        let headroom = surface.headroom();
        let shows_past_white = headroom.is_none_or(|headroom| headroom.most > 1.0);
        let headroom = headroom.map(Headroom::shown);
        debug!(
            hdr = ?hdr_format(&formats),
            shows_past_white,
            ?headroom,
            offered = formats.len(),
            "Surface formats"
        );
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
            surface: ManuallyDrop::new(surface),
            raw: vk::SwapchainKHR::null(),
            format,
            reformatted: false,
            formats,
            shows_past_white,
            headroom,
            light: DisplayLight::default(),
            hdr: None,
            vsync,
            visible: Arc::new(AtomicBool::new(false)),
            present_mode,
            present_modes,
            available,
            available_owed: false,
            ahead: None,
            ahead_acquired: vk::Semaphore::null(),
            extent: vk::Extent2D::default(),
            window_extent: vk::Extent2D { width, height },
            mismatched: false,
            stretches: false,
            lag: None,
            images: Vec::new(),
            views: Vec::new(),
            rendered: Vec::new(),
            unfenced_presents: Vec::new(),
            presents: Vec::new(),
            stale: true,
            surface_lost: false,
            lost: false,
        };
        swapchain.read_light();
        swapchain.rebuild()?;
        Ok(swapchain)
    }

    /// The format of the images it presents. Pipelines drawing into them are made for it.
    ///
    /// It changes only in a call to [`Swapchain::set_hdr`] or [`Swapchain::check_display`], or in a
    /// frame that begins without an image of the swapchain.
    pub fn format(&self) -> crate::Format {
        crate::Format::new(self.format.format)
    }

    /// How the pixels it presents stand for light. It changes with [`Swapchain::format`].
    pub fn color_space(&self) -> ColorSpace {
        color_space::color_space(self.format)
    }

    /// Whether the window's display takes HDR, as of the last [`Swapchain::check_display`].
    pub fn hdr_supported(&self) -> bool {
        self.shows_past_white && hdr_format(&self.formats).is_some()
    }

    /// Presents HDR from the next frame, or SDR for `None`.
    ///
    /// While the window's display takes no HDR, it presents SDR. It goes to HDR once the display
    /// takes it. A change between the two rebuilds the swapchain in another format
    /// ([`Swapchain::format`]).
    pub fn set_hdr(&mut self, hdr: Option<HdrLight>) {
        if hdr != self.hdr {
            self.hdr = hdr;
            if !self.choose_format() {
                self.send_hdr_metadata();
            }
        }
    }

    /// Asks again what the window's display takes, as when the window moved or the player changed
    /// the display's settings.
    ///
    /// On macOS, only the main thread can ask, so call it there. A failure to ask changes nothing:
    /// the next acquire finds what's wrong.
    pub fn check_display(&mut self) {
        if let Some(headroom) = self.surface.headroom() {
            self.shows_past_white = headroom.most > 1.0;
            self.headroom = Some(headroom.shown());
        }
        self.read_light();
        match formats(&self.device, &self.surface) {
            Ok(formats) => self.formats = formats,
            Err(error) => gg_core::log_debug!(error),
        }
        self.choose_format();
    }

    /// What the OS says of the light of the window's display, as of the last
    /// [`check_display`](Self::check_display). Only Windows says.
    pub fn display_light(&self) -> DisplayLight {
        self.light
    }

    /// Asks the OS again what light the window's display shows, and logs it as it changes.
    fn read_light(&mut self) {
        let light = self.surface.display_light();
        if light != self.light {
            self.light = light;
            info!(
                window = self.surface.name(),
                peak = ?light.peak,
                sdr_white = ?light.sdr_white,
                "Display light"
            );
        }
    }

    /// Reads how far past SDR's white the display shows now, where the OS says
    /// ([`headroom`](Self::headroom)). It asks all of [`check_display`](Self::check_display) once
    /// that says the display began or stopped showing HDR.
    ///
    /// It's for every frame: it allocates nothing, and asks nothing where the OS says nothing. On
    /// macOS, only the main thread can ask, so call it there.
    pub fn watch_display(&mut self) {
        let Some(headroom) = self.surface.headroom() else {
            return;
        };
        self.headroom = Some(headroom.shown());
        if (headroom.most > 1.0) != self.shows_past_white {
            self.check_display();
        }
    }

    /// The brightest light the window's display shows now, as multiples of SDR's white, as of the
    /// last [`watch_display`](Self::watch_display). `None` where the OS doesn't say.
    ///
    /// Only macOS says. It changes with the screen's brightness, and brighter frames clip.
    pub fn headroom(&self) -> Option<f32> {
        self.headroom
    }

    /// Chooses the format again from what the surface offers. Returns whether it changed, which
    /// leaves the swapchain to rebuild.
    fn choose_format(&mut self) -> bool {
        let hdr = self.hdr.is_some() && self.hdr_supported();
        let hdr = hdr.then(|| hdr_format(&self.formats)).flatten();
        let Some(format) = hdr.or_else(|| sdr_format(&self.formats)) else {
            return false;
        };
        let changed = format != self.format;
        if changed {
            self.format = format;
            self.reformatted = true;
            self.stale = true;
            info!(
                window = self.surface.name(),
                format = ?format.format,
                color_space = ?format.color_space,
                "Swapchain format changed"
            );
        }
        changed
    }

    /// Tells the display what HDR frames hold, if the swapchain presents them and the device can.
    fn send_hdr_metadata(&mut self) {
        if let Some(hdr) = self.hdr
            && let Some(hdr_metadata_fn) = self.device.hdr_metadata_fn()
            && self.raw != vk::SwapchainKHR::null()
            && self.color_space() != ColorSpace::Srgb
        {
            // SAFETY: the swapchain is live, and nothing else uses it meanwhile, because `self` is
            // borrowed mutably.
            unsafe { hdr_metadata_fn.set_hdr_metadata(&[self.raw], &[hdr.metadata()]) };
            debug!(
                window = self.surface.name(),
                told = hdr.told,
                peak = hdr.peak,
                paper_white = hdr.paper_white,
                "HDR metadata sent"
            );
        }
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
    /// If its size no longer matches, it's rebuilt before the next frame, except where the surface
    /// stretches its images (swapchain maintenance's present scaling). There frames draw at the
    /// window's size into a stand-in image, which presents stretch over the swapchain's images. The
    /// swapchain is rebuilt once the window's size has held 100 ms, or after 500 ms.
    pub fn resize(&mut self, width: u32, height: u32) {
        let size = vk::Extent2D { width, height };
        if size != self.window_extent
            && let Some(lag) = &mut self.lag
        {
            lag.changed = Instant::now();
        }
        self.window_extent = size;
        self.mismatched |= size != self.extent;
    }

    /// Sets whether the swapchain presents at the display's refresh rate, from the next frame.
    ///
    /// With `vsync`, it presents at the refresh rate. Without, it presents as fast as frames
    /// render, as [`Swapchain::new`] says. A change rebuilds the swapchain.
    pub fn set_vsync(&mut self, vsync: bool) {
        self.vsync = vsync;
        let mode = choose_present_mode(&self.present_modes, vsync);
        if mode != self.present_mode {
            self.present_mode = mode;
            self.stale = true;
            info!(window = self.surface.name(), present_mode = ?mode, "Present mode changed");
        }
    }

    /// Whether it presents at the display's refresh rate whatever's asked, because the driver
    /// offers nothing else.
    pub fn vsync_forced(&self) -> bool {
        choose_present_mode(&self.present_modes, false) == vk::PresentModeKHR::FIFO
    }

    /// Shared atomic flag controlling whether paced acquires enforce the shown-window deadline.
    ///
    /// Storing `false` from the window event thread immediately pauses and resets any in-flight
    /// display wait on the render thread.
    pub fn visibility(&self) -> Arc<AtomicBool> {
        self.visible.clone()
    }

    /// Sets whether the swapchain's window is currently shown on screen.
    ///
    /// Paced acquires bound their display waits by a deadline only while the window is shown.
    /// Hidden, covered or minimized windows wait without a deadline so FIFO compositors do not
    /// trigger false timeouts. A frame whose first target is another leaves a window not shown out
    /// ([`Frames::begin`](crate::Frames::begin)). A new swapchain's window isn't shown until this
    /// says so.
    pub fn set_visible(&mut self, visible: bool) {
        self.visible.store(visible, Ordering::Relaxed);
    }

    /// Whether the swapchain's window is currently marked shown ([`Swapchain::set_visible`]).
    pub fn visible(&self) -> bool {
        self.visible.load(Ordering::Relaxed)
    }

    /// Acquires the next image and signals `acquired` for the GPU to wait on.
    ///
    /// With `pace`, it waits until the display has let go of the image. Without, it takes an image
    /// only if one is free at once. With `pace`, it adds the display wait to `waited`, excluding a
    /// rebuild first. Returns `None` when there's nothing to present to:
    ///
    /// - The window has no area.
    /// - The swapchain went out of date and is rebuilt for the next frame.
    /// - The surface no longer offers the swapchain's format, so the next frame draws in another.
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
    /// With `pace`, it gives the image acquired ahead, if there is one
    /// ([`acquire_ahead`](Self::acquire_ahead)). `acquired` is then the semaphore that acquire
    /// signals, and the swapchain keeps the one it was.
    ///
    /// # Safety
    ///
    /// `acquired` must be unsignaled, with no wait on it pending.
    pub(crate) unsafe fn acquire(
        &mut self,
        acquired: &mut vk::Semaphore,
        pace: bool,
        waited: &mut Duration,
    ) -> Result<Option<u32>> {
        if self.lost {
            let name = self.surface.name();
            return Err(Error::new(
                codes::GPU_SWAPCHAIN_LOST,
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
                let format = self.format;
                if let Err(error) = self.remake_surface() {
                    // The swapchain is lost for good unless the device was lost or memory ran out.
                    // After either, the next acquire tries again. A gone window has no surface to
                    // make.
                    let again = matches!(failure(&error), Failure::Device | Failure::Memory);
                    self.lost |= !again;
                    return Err(error);
                }
                if self.format != format {
                    return Ok(None);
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

    /// Acquires the next image, waiting until the display lets go of one, and keeps it for the next
    /// paced [`acquire`](Self::acquire). Does nothing if it keeps one already, or is lost.
    ///
    /// An image kept goes unpresented if the swapchain is rebuilt before a frame takes it.
    ///
    /// Fails as `acquire` does. Then, and where there's nothing to present to, it keeps none.
    pub(crate) fn acquire_ahead(&mut self) -> Result<()> {
        if self.ahead.is_some() || self.lost {
            return Ok(());
        }
        if self.ahead_acquired == vk::Semaphore::null() {
            let name = format!("{} swapchain image acquired ahead", self.surface.name());
            // SAFETY: the device is live.
            let made = unsafe {
                (self.device.raw()).create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
            };
            self.ahead_acquired = made.map_err(vk_failed(
                "vkCreateSemaphore",
                format_args!("semaphore {name:?}"),
            ))?;
            // SAFETY: the semaphore is live.
            unsafe { self.device.set_name(self.ahead_acquired, &name) };
        }
        let mut acquired = self.ahead_acquired;
        // SAFETY: with no image kept, the semaphore is unsignaled with nothing pending. It's new,
        // or the one a frame traded, which that frame was given so.
        self.ahead = unsafe { self.acquire(&mut acquired, true, &mut Duration::default()) }?;
        Ok(())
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
    /// destroyed. The next acquire rebuilds the swapchain on the new surface, in the present mode
    /// and format chosen before, if the new surface offers them. Fails if the window is gone, or
    /// if the new surface offers no format or can't present from the graphics queue.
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
        if formats.is_empty() {
            let name = surface.name();
            return Err(Error::new(
                codes::GPU_NO_SURFACE_FORMAT,
                format!("surface \"{name} surface\", made again, offers no formats"),
            ));
        }
        self.formats = formats;
        self.present_mode = choose_present_mode(&modes, self.vsync);
        self.present_modes = modes;
        // The lost surface goes here, after the swapchain made on it.
        *self.surface = surface;
        self.surface_lost = false;
        self.reformatted = true;
        self.choose_format();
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
            .wait(
                Watch::display(&self.visible),
                "vkWaitForFences",
                fence,
                |timeout| {
                    // SAFETY: an acquire signaled the fence, or will, and nothing else uses it.
                    wait::timed_out(unsafe { raw.wait_for_fences(&fences, true, timeout) })
                },
            )
            .and_then(|()| {
                // SAFETY: the fence is signaled, and nothing else uses it.
                unsafe { raw.reset_fences(&fences) }.map_err(vk_failed("vkResetFences", fence))
            });
        self.available_owed = waited.is_err();
        waited
    }

    /// Readies the swapchain for an acquire. It rebuilds the swapchain if it must, or lags behind
    /// the window's size where the swapchain stretches and [`rebuild_due`] says it may.
    ///
    /// Returns `false`, as [`Swapchain::rebuild`] does, if there's nothing to present to. Fails if
    /// the rebuild or the stand-in fails, before anything is acquired.
    fn ready(&mut self) -> Result<bool> {
        let most = most_size(self.device.limits(), StandIn::USAGE);
        if self.mismatched
            && self.stretches
            && !self.stale
            && let Some(size) = stand_in_size(self.window_extent, most)
        {
            let now = Instant::now();
            let (since, changed) =
                (self.lag.as_ref()).map_or((now, now), |lag| (lag.since, lag.changed));
            if !rebuild_due(now - since, now - changed) {
                self.lag(size, since, changed)?;
                return Ok(true);
            }
        }
        // The stand-in retires until the frames that drew into it have finished.
        self.lag = None;
        if self.stale || self.mismatched {
            return self.rebuild();
        }
        Ok(true)
    }

    /// Lags behind the window's size: keeps the stand-in if it holds the window's size, else
    /// makes one of `size`. `since` and `changed` are as [`Lag`] says.
    fn lag(&mut self, size: vk::Extent2D, since: Instant, changed: Instant) -> Result<()> {
        let window = self.window_extent;
        if let Some(lag) = &self.lag
            && lag.stand_in.size.width >= window.width
            && lag.stand_in.size.height >= window.height
        {
            return Ok(());
        }
        // A stand-in replaced retires until the frames that drew into it finish.
        self.lag = None;
        let name = format!("{} swapchain stand-in", self.surface.name());
        trace!(
            width = size.width,
            height = size.height,
            "Swapchain stand-in made"
        );
        let stand_in = StandIn::new(&self.device, self.format.format, size, &name)?;
        self.lag = Some(Box::new(Lag {
            since,
            changed,
            stand_in,
        }));
        Ok(())
    }

    /// Does what [`Swapchain::acquire`] does, except what a failure leaves the swapchain to do.
    ///
    /// # Safety
    ///
    /// As for [`Swapchain::acquire`].
    unsafe fn try_acquire(
        &mut self,
        acquired: &mut vk::Semaphore,
        pace: bool,
        waited: &mut Duration,
    ) -> Result<Option<u32>> {
        if !self.ready()? {
            return Ok(None);
        }
        if pace && let Some(image) = self.ahead.take() {
            std::mem::swap(acquired, &mut self.ahead_acquired);
            return Ok(Some(image));
        }
        let acquired = *acquired;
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
        // Paced, it waits for the display in slices, warning while the display holds every image,
        // and failing past the deadline while the window is shown.
        let acquired = if pace {
            let mut outcome = None;
            let name = self.surface.name();
            let subject = format_args!("an image of swapchain \"{name} swapchain\"");
            let call = "vkAcquireNextImageKHR";
            self.device.wait(
                Watch::display(&self.visible),
                call,
                subject,
                |timeout| match acquire(timeout) {
                    Err(vk::Result::TIMEOUT | vk::Result::NOT_READY) => Ok(false),
                    acquired => {
                        outcome = Some(acquired);
                        Ok(true)
                    }
                },
            )?;
            outcome.expect("a finished wait kept the acquire's outcome")
        } else {
            acquire(0)
        };
        let image = match acquired {
            // A suboptimal image is still presented. The swapchain is rebuilt after it, as after a
            // resize: where it stretches, once the window's size settles.
            Ok((image, suboptimal)) => {
                self.mismatched |= suboptimal;
                // Waits until the display has let go of the image. Under FIFO that is at a
                // vertical sync, so frames start once per refresh. Waiting only for the GPU to
                // finish the frame before last let frames start in pairs at 240 Hz: 1 ms apart,
                // then 7 ms. The display still showed one per refresh. The image is acquired and
                // its semaphore signaled whether or not the wait succeeds. A failure leaves the
                // wait to the next paced acquire, and the image is still given, to present.
                if pace {
                    match self.wait_available() {
                        Ok(()) => {
                            // Once the acquire fence signals, the display has released this image,
                            // so any earlier unfenced present's wait on its render semaphore ended.
                            if let Some(unfenced) = self.unfenced_presents.get_mut(image as usize) {
                                *unfenced = false;
                            }
                        }
                        Err(error) => {
                            gg_core::log_warn!(
                                error,
                                swapchain = self.surface.name(),
                                "{error:#}; the frame goes unpaced"
                            );
                        }
                    }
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
    /// unsignaled. `None` on a device without present fences, if the image has none
    /// ([`Swapchain::make_present_fences`]), or if the image's last present isn't done within a
    /// second.
    ///
    /// The last present is done in practice: acquiring the image again shows its semaphore wait
    /// is over.
    pub(crate) fn present_fence(&mut self, image: u32) -> Option<vk::Fence> {
        let image = image as usize;
        let raw = self.device.raw();
        let name = self.surface.name();
        let &(fence, pending) = self.presents.get(image)?;
        if pending {
            // SAFETY: the fence is live, and only presents signal it.
            let done = unsafe { raw.wait_for_fences(&[fence], true, 1_000_000_000) };
            if let Err(e) = done {
                let subject = format_args!("fence \"{name} swapchain present {image}\"");
                let error = vk_error("vkWaitForFences", subject, e);
                gg_core::log_debug!(error);
                return None;
            }
        }
        // SAFETY: the fence is live, and signaled or never submitted, so nothing waits to signal
        // it.
        let reset = unsafe { raw.reset_fences(&[fence]) };
        self.presents[image].1 = false;
        reset.ok().map(|()| fence)
    }

    /// Makes a present fence for each image that has none, on a device with present fences.
    ///
    /// Rebuilds make them, so a present never does: a frame mustn't allocate, and a driver can
    /// hand out an image for the first time long after the swapchain is made. NVIDIA's handed out
    /// only two of three images for hundreds of frames, to a swapchain made with present scaling.
    /// A fence that can't be made leaves its image's presents unfenced.
    fn make_present_fences(&mut self) {
        if !self.device.present_fences() {
            return;
        }
        let raw = self.device.raw();
        let name = self.surface.name();
        while self.presents.len() < self.images.len() {
            let i = self.presents.len();
            // SAFETY: the device is live.
            let fence = unsafe { raw.create_fence(&vk::FenceCreateInfo::default(), None) };
            let made = fence.map_err(vk_failed(
                "vkCreateFence",
                format_args!("fence \"{name} swapchain present {i}\""),
            ));
            let Ok(fence) = made.inspect_err(|error| gg_core::log_debug!(error)) else {
                return;
            };
            // SAFETY: the fence is live.
            unsafe { (self.device).set_name(fence, &format!("{name} swapchain present {i}")) };
            self.presents.push((fence, false));
        }
    }

    /// Notes how presenting image `image` went, and whether its present fence (`fenced`) is
    /// pending.
    ///
    /// - Out of date or out of memory: the swapchain is rebuilt, with its semaphores, before the
    ///   next frame. Out of memory left its image acquired and its semaphore signaled.
    /// - Suboptimal: the swapchain is rebuilt as after a resize ([`Swapchain::resize`]).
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
        let index = image as usize;
        if enqueued {
            if fenced && let Some(present) = self.presents.get_mut(index) {
                present.1 = true;
                if let Some(unfenced) = self.unfenced_presents.get_mut(index) {
                    *unfenced = false;
                }
            } else if let Some(unfenced) = self.unfenced_presents.get_mut(index) {
                *unfenced = true;
            }
        } else if fenced && let Some(present) = self.presents.get_mut(index) {
            present.1 = false;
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
            vk::Result::SUBOPTIMAL_KHR => {
                self.mismatched = true;
                Ok(())
            }
            // An out-of-date present's semaphore wait still happens, so the frame's resources
            // are freed as usual.
            vk::Result::ERROR_OUT_OF_DATE_KHR => {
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

    /// The image frames draw into for the `image`th image, its view and their size: the image and
    /// the swapchain's size, or while the swapchain lags, the stand-in and the window's size.
    pub(crate) fn image(&self, image: u32) -> (vk::Image, vk::ImageView, vk::Extent2D) {
        match &self.lag {
            Some(lag) => (lag.stand_in.raw, lag.stand_in.view, self.window_extent),
            None => {
                let image = image as usize;
                (self.images[image], self.views[image], self.extent)
            }
        }
    }

    /// The blit that presenting the `image`th image needs first, while the swapchain lags.
    pub(crate) fn stretch(&self, image: u32) -> Option<Stretch> {
        let lag = self.lag.as_ref()?;
        Some(Stretch {
            stand_in: lag.stand_in.raw,
            drawn: self.window_extent,
            image: self.images[image as usize],
            size: self.extent,
        })
    }

    /// What the first use of the image frames draw into waits for. That's the acquire's semaphore
    /// wait, or while the swapchain lags, the stand-in's uses in the frame before.
    pub(crate) fn first_hazard(&self) -> Hazard {
        (self.lag.as_ref()).map_or(Hazard::ACQUIRED, |lag| lag.stand_in.hazard)
    }

    /// Keeps what a frame's uses of the stand-in left, for the next frame's first use.
    pub(crate) fn keep_stand_in(&mut self, hazard: Hazard) {
        if let Some(lag) = &mut self.lag {
            lag.stand_in.hazard = hazard;
        }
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
    /// Returns `false` and leaves the swapchain stale in either case:
    ///
    /// - The window has no area, as when minimized.
    /// - It presented HDR, which the surface no longer offers, as after a move to another display.
    ///   The frame being begun draws in the format before, so the next one rebuilds.
    fn rebuild(&mut self) -> Result<bool> {
        let _zone = gg_core::zone!();
        if self.color_space() != ColorSpace::Srgb {
            self.formats = formats(&self.device, &self.surface)?;
            if self.choose_format() {
                return Ok(false);
            }
        }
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
        let stretches = stretches(
            &device,
            &self.surface,
            (self.present_mode, self.format.format),
            capabilities.supported_usage_flags,
            extent,
        )?;
        let usage = if stretches {
            vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_DST
        } else {
            vk::ImageUsageFlags::COLOR_ATTACHMENT
        };
        let mut scaling = vk::SwapchainPresentScalingCreateInfoEXT::default()
            .scaling_behavior(vk::PresentScalingFlagsEXT::STRETCH)
            .present_gravity_x(vk::PresentGravityFlagsEXT::MIN)
            .present_gravity_y(vk::PresentGravityFlagsEXT::MIN);
        let mut info = vk::SwapchainCreateInfoKHR::default()
            .surface(self.surface.raw())
            .min_image_count((capabilities.min_image_count + 1).min(max_images))
            .image_format(self.format.format)
            .image_color_space(self.format.color_space)
            .image_extent(extent)
            .image_array_layers(1)
            .image_usage(usage)
            .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
            .pre_transform(capabilities.current_transform)
            .composite_alpha(composite_alpha)
            .present_mode(self.present_mode)
            .clipped(true)
            .old_swapchain(self.raw);
        if stretches {
            info = info.push_next(&mut scaling);
        }
        let swapchain_fn = device
            .swapchain_fn()
            .expect("a swapchain's device was opened for a surface");
        let first = self.raw == vk::SwapchainKHR::null();
        // SAFETY: the surface is live, and the device is idle, so nothing uses the old swapchain,
        // its views or its semaphores. Creating the new swapchain retires the old one. The new
        // one's objects are live as they're named.
        unsafe {
            let created = loader::walking(|| swapchain_fn.create_swapchain(&info, None));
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
            self.stretches = stretches;
            self.images = swapchain_fn.get_swapchain_images(raw).map_err(vk_failed(
                "vkGetSwapchainImagesKHR",
                format_args!("swapchain \"{name} swapchain\"'s images"),
            ))?;
            for (i, &image) in self.images.iter().enumerate() {
                let image_name = format!("{name} swapchain image {i}");
                let shape = vk::ImageViewType::TYPE_2D;
                let format = self.format.format;
                let view = image_view(&device, image, shape, format, COLOR_RANGE, &image_name)?;
                self.views.push(view);
                let rendered = device
                    .raw()
                    .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
                    .map_err(vk_failed(
                        "vkCreateSemaphore",
                        format_args!("semaphore \"{name} swapchain image {i} rendered\""),
                    ))?;
                self.rendered.push(rendered);
                self.unfenced_presents.push(false);
                device.set_name(image, &image_name);
                device.set_name(rendered, &format!("{image_name} rendered"));
            }
        }
        self.make_present_fences();
        self.stale = false;
        self.mismatched = false;
        if std::mem::take(&mut self.reformatted) {
            self.surface.commit();
        }
        self.send_hdr_metadata();
        // Dragging a window's edge rebuilds the swapchain every frame where it doesn't stretch, so
        // rebuilds log at trace.
        if first {
            info!(
                width = extent.width,
                height = extent.height,
                images = self.images.len(),
                format = ?self.format.format,
                color_space = ?self.format.color_space,
                present_mode = ?self.present_mode,
                stretches,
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

    /// Destroys the views, and destroys or retires the semaphores once every present is accounted
    /// for.
    ///
    /// An image kept ahead goes with its swapchain, and the semaphore its acquire signaled too,
    /// because no frame waits on it. An acquire whose wait failed may yet signal it, so it's then
    /// left undestroyed.
    ///
    /// A fenced present not done within a second leaves the semaphores undestroyed: a leak beats
    /// destroying a semaphore a present waits on. Semaphores whose last present had no fence retire
    /// to the device until later frames finish and the graphics queue idles.
    ///
    /// # Safety
    ///
    /// The device must be idle.
    unsafe fn destroy_views_and_semaphores(&mut self) {
        let presented = self.wait_presents();
        let raw = self.device.raw();
        // SAFETY: the caller guarantees the GPU is done with the views, and every fenced present is
        // done with its semaphore when `presented` is true. Any semaphore marked unfenced retires
        // to the device instead of being destroyed immediately.
        unsafe {
            for view in self.views.drain(..) {
                raw.destroy_image_view(view, None);
            }
            if presented {
                for (i, semaphore) in self.rendered.drain(..).enumerate() {
                    if self.unfenced_presents.get(i).copied().unwrap_or(true) {
                        self.device.retire_present_semaphore(semaphore);
                    } else {
                        raw.destroy_semaphore(semaphore, None);
                    }
                }
            } else if !self.rendered.is_empty() {
                warn!(
                    code = codes::GPU_SEMAPHORES_LEAKED.as_str(),
                    swapchain = self.surface.name(),
                    "A present never finished, so the swapchain's semaphores are left undestroyed"
                );
                self.rendered.clear();
            }
            self.unfenced_presents.clear();
            if self.ahead.take().is_some() {
                let acquired = std::mem::take(&mut self.ahead_acquired);
                if !self.available_owed {
                    raw.destroy_semaphore(acquired, None);
                }
            }
        }
    }
}

impl Drop for Swapchain {
    fn drop(&mut self) {
        // Frames in flight may still use the images and semaphores. A hung GPU may use them for
        // good, so they, the swapchain and its surface are leaked: destroying the surface while
        // the swapchain lives breaks VUID-vkDestroySurfaceKHR-surface-01266.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a hang is logged and marks the device hung, which is checked next"
        )]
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
                code = codes::GPU_FENCE_LEAKED.as_str(),
                swapchain = self.surface.name(),
                "The swapchain's acquire fence never signaled, so it's left undestroyed"
            );
        }
        // SAFETY: the device is idle, so nothing uses the swapchain or its objects. The fence is
        // destroyed only once every acquire that signaled it was waited on. The surface is dropped
        // after the swapchain made on it (VUID-vkDestroySurfaceKHR-surface-01266), and only once.
        unsafe {
            self.destroy_views_and_semaphores();
            self.swapchain_fn().destroy_swapchain(self.raw, None);
            self.device
                .raw()
                .destroy_semaphore(self.ahead_acquired, None);
            if fence_done {
                self.device.raw().destroy_fence(self.available, None);
            }
            // A pending present's fence is left undestroyed, like its semaphore.
            for &(fence, pending) in &self.presents {
                if !pending {
                    self.device.raw().destroy_fence(fence, None);
                }
            }
            ManuallyDrop::drop(&mut self.surface);
        }
    }
}

/// A swapchain lagging behind its window's size. Frames draw into `stand_in` at the window's size,
/// and presents stretch it into the swapchain's images.
struct Lag {
    /// When the sizes began to differ.
    since: Instant,
    /// When the window's size last changed.
    changed: Instant,
    stand_in: StandIn,
}

/// An image of a lagging swapchain's format, which frames draw into at the window's size, in its
/// top left. Dropping it retires it until the GPU is done with it.
struct StandIn {
    device: Arc<Device>,
    raw: vk::Image,
    view: vk::ImageView,
    /// Taken when it's dropped.
    allocation: Option<Allocation>,
    size: vk::Extent2D,
    /// What the last frame's uses left for the next frame's first use to wait for.
    /// [`Hazard::ANYTHING`] before any frame. A frame draws over it whole first, so it needs no
    /// layout kept.
    hazard: Hazard,
}

impl StandIn {
    const USAGE: vk::ImageUsageFlags = vk::ImageUsageFlags::from_raw(
        vk::ImageUsageFlags::COLOR_ATTACHMENT.as_raw() | vk::ImageUsageFlags::TRANSFER_SRC.as_raw(),
    );

    /// A stand-in `name` of `format` and `size`, which [`stand_in_size`] keeps within the
    /// device's limits.
    fn new(
        device: &Arc<Device>,
        format: vk::Format,
        size: vk::Extent2D,
        name: &str,
    ) -> Result<Self> {
        let _zone = gg_core::zone!();
        let info = image_info([size.width, size.height], format, Self::USAGE);
        let (raw, allocation) = device.allocator().create_image(&info, Memory::Gpu, name)?;
        // SAFETY: the image is live.
        unsafe { device.set_name(raw, name) };
        let shape = vk::ImageViewType::TYPE_2D;
        let view = match image_view(device, raw, shape, format, COLOR_RANGE, name) {
            Ok(view) => view,
            Err(error) => {
                device.retire(Retired::Image(raw, vk::ImageView::null(), allocation));
                return Err(error);
            }
        };
        Ok(Self {
            device: device.clone(),
            raw,
            view,
            allocation: Some(allocation),
            size,
            hazard: Hazard::ANYTHING,
        })
    }
}

impl Drop for StandIn {
    fn drop(&mut self) {
        if let Some(allocation) = self.allocation.take() {
            (self.device).retire(Retired::Image(self.raw, self.view, allocation));
        }
    }
}

/// The blit a lagging swapchain's present needs first: from `stand_in`'s top left, `drawn` pixels,
/// over the whole of `image`, the swapchain's image, of `size`. The display stretches `image` back
/// over the window.
pub(crate) struct Stretch {
    pub(crate) stand_in: vk::Image,
    pub(crate) drawn: vk::Extent2D,
    pub(crate) image: vk::Image,
    pub(crate) size: vk::Extent2D,
}

/// How long the window's size holds before a lagging swapchain is rebuilt.
const SETTLED: Duration = Duration::from_millis(100);

/// The longest a swapchain lags, so a long drag's frames sharpen a few times a second. Each rebuild
/// costs milliseconds (the module's doc).
const MOST_LAG: Duration = Duration::from_millis(500);

/// Whether a swapchain that has lagged for `lagged`, behind a window whose size has held for
/// `held`, is rebuilt.
fn rebuild_due(lagged: Duration, held: Duration) -> bool {
    lagged >= MOST_LAG || held >= SETTLED
}

/// The size of a stand-in for a window of `size`, at most `most` pixels across and down
/// ([`most_size`]). Each side rounds up to a multiple of 256, so a drag makes few. `None` if a side
/// is 0 or past `most`.
fn stand_in_size(size: vk::Extent2D, most: [u32; 2]) -> Option<vk::Extent2D> {
    let side = |side: u32, most: u32| {
        (1..=most).contains(&side).then(|| {
            let rounded = side.checked_next_multiple_of(256).unwrap_or(most);
            rounded.min(most)
        })
    };
    Some(vk::Extent2D {
        width: side(size.width, most[0])?,
        height: side(size.height, most[1])?,
    })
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
        code if code == codes::GPU_DEVICE_LOST => Failure::Device,
        code if code == codes::GPU_SURFACE_LOST => Failure::Surface,
        code if code == codes::GPU_OUT_OF_MEMORY => Failure::Memory,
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
            codes::GPU_NO_PRESENT,
            format!("{gpu}'s graphics queue can't present to the window"),
        ));
    }
    let formats = formats(device, surface)?;
    // SAFETY: the physical device and the surface are live.
    let modes =
        unsafe { surface_fn.get_physical_device_surface_present_modes(physical, surface.raw()) }
            .map_err(vk_failed(
                "vkGetPhysicalDeviceSurfacePresentModesKHR",
                surface_named,
            ))?;
    Ok((formats, modes))
}

/// The formats `surface` offers `device`, which depend on the display its window is on.
fn formats(device: &Device, surface: &Surface) -> Result<Vec<vk::SurfaceFormatKHR>> {
    // SAFETY: the physical device and the surface are live.
    unsafe {
        (surface.surface_fn()).get_physical_device_surface_formats(device.physical(), surface.raw())
    }
    .map_err(|e| {
        let (name, gpu) = (surface.name(), device.name());
        let subject = format_args!("surface \"{name} surface\" on device {gpu:?}");
        vk_error("vkGetPhysicalDeviceSurfaceFormatsKHR", subject, e)
    })
}

/// Whether a swapchain of `extent` on `surface` can be stretched over a window of another size, so
/// it needn't be rebuilt at each of the window's sizes. It presents in `mode` and `format`.
///
/// - The device presents with fences, which turns on swapchain and surface maintenance. Present
///   scaling is theirs.
/// - The surface stretches images in `mode` from the top left, `extent` among them.
/// - Its images take `TRANSFER_DST`, among `usage`, to be blitted into.
/// - `format` can be drawn into, and blitted between images with a linear filter.
fn stretches(
    device: &Device,
    surface: &Surface,
    (mode, format): (vk::PresentModeKHR, vk::Format),
    usage: vk::ImageUsageFlags,
    extent: vk::Extent2D,
) -> Result<bool> {
    let instance = device.instance();
    let Some(capabilities2_fn) = (instance.surface_capabilities2_fn())
        .filter(|_| device.present_fences() && usage.contains(vk::ImageUsageFlags::TRANSFER_DST))
    else {
        return Ok(false);
    };
    let physical = device.physical();
    // SAFETY: the physical device came from this instance.
    let features =
        unsafe { (instance.raw()).get_physical_device_format_properties(physical, format) };
    let needed = vk::FormatFeatureFlags::COLOR_ATTACHMENT
        | vk::FormatFeatureFlags::BLIT_SRC
        | vk::FormatFeatureFlags::BLIT_DST
        | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR;
    if !features.optimal_tiling_features.contains(needed) {
        return Ok(false);
    }
    let mut present_mode = vk::SurfacePresentModeEXT::default().present_mode(mode);
    let info = vk::PhysicalDeviceSurfaceInfo2KHR::default()
        .surface(surface.raw())
        .push_next(&mut present_mode);
    let mut scaling = vk::SurfacePresentScalingCapabilitiesEXT::default();
    let mut capabilities = vk::SurfaceCapabilities2KHR::default().push_next(&mut scaling);
    // SAFETY: the physical device and the surface are live, and of this instance. Surface
    // maintenance is on, whose structures extend the query.
    unsafe {
        capabilities2_fn.get_physical_device_surface_capabilities2(
            physical,
            &info,
            &mut capabilities,
        )
    }
    .map_err(|e| {
        let (name, gpu) = (surface.name(), device.name());
        let subject = format_args!("surface \"{name} surface\" on device {gpu:?}, in {mode:?}");
        vk_error("vkGetPhysicalDeviceSurfaceCapabilities2KHR", subject, e)
    })?;
    let top_left = vk::PresentGravityFlagsEXT::MIN;
    let (min, max) = (
        scaling.min_scaled_image_extent,
        scaling.max_scaled_image_extent,
    );
    Ok(
        (scaling.supported_present_scaling).contains(vk::PresentScalingFlagsEXT::STRETCH)
            && scaling.supported_present_gravity_x.contains(top_left)
            && scaling.supported_present_gravity_y.contains(top_left)
            && (min.width..=max.width).contains(&extent.width)
            && (min.height..=max.height).contains(&extent.height),
    )
}

/// Chooses FIFO with `vsync`, else mailbox, else immediate, where available.
///
/// - FIFO waits for vertical sync, so the frame rate is the display's. Every device supports it.
/// - Mailbox renders as fast as the GPU can and shows the newest finished frame at each vertical
///   sync, without tearing. Some drivers lack it, such as AMD's on Windows.
/// - Immediate shows each frame as it finishes, and can tear.
fn choose_present_mode(modes: &[vk::PresentModeKHR], vsync: bool) -> vk::PresentModeKHR {
    let free = [vk::PresentModeKHR::MAILBOX, vk::PresentModeKHR::IMMEDIATE];
    (free.into_iter())
        .find(|mode| !vsync && modes.contains(mode))
        .unwrap_or(vk::PresentModeKHR::FIFO)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without vsync, frames don't wait for the display wherever the driver has a way, and don't
    /// tear where it has one for that. With vsync they always wait.
    #[test]
    fn frames_wait_for_the_display_only_with_vsync_or_no_other_way() {
        use vk::PresentModeKHR as Mode;
        for (modes, free) in [
            (
                &[Mode::IMMEDIATE, Mode::MAILBOX, Mode::FIFO][..],
                Mode::MAILBOX,
            ),
            (&[Mode::FIFO, Mode::IMMEDIATE], Mode::IMMEDIATE),
            (&[Mode::FIFO, Mode::FIFO_RELAXED], Mode::FIFO),
        ] {
            assert_eq!(choose_present_mode(modes, false), free, "{modes:?}");
            assert_eq!(choose_present_mode(modes, true), Mode::FIFO, "{modes:?}");
        }
    }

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
        let timeout = failure(&Error::new(
            codes::GPU_DISPLAY_TIMEOUT,
            "display timed out while shown",
        ));
        assert_eq!(timeout, Failure::Lost);
    }

    /// A lagging swapchain is rebuilt once the window's size has held 100 ms, or after 500 ms. Its
    /// stand-in grows by 256 pixels a side, within the device's most.
    #[test]
    fn a_swapchain_lags_until_the_size_holds_or_half_a_second_passes() {
        let ms = Duration::from_millis;
        assert!(!rebuild_due(ms(0), ms(0)));
        assert!(!rebuild_due(ms(499), ms(99)));
        assert!(rebuild_due(ms(499), ms(100)));
        assert!(rebuild_due(ms(500), ms(0)));
        let size = |width, height| vk::Extent2D { width, height };
        let most = [16384, 1000];
        assert_eq!(stand_in_size(size(1, 256), most), Some(size(256, 256)));
        assert_eq!(stand_in_size(size(257, 999), most), Some(size(512, 1000)));
        assert_eq!(
            stand_in_size(size(4097, 1000), most),
            Some(size(4352, 1000))
        );
        assert_eq!(stand_in_size(size(16384, 1), most), Some(size(16384, 256)));
        assert_eq!(stand_in_size(size(16385, 1), most), None);
        assert_eq!(stand_in_size(size(1, 1001), most), None);
        assert_eq!(stand_in_size(size(0, 1), most), None);
        let wide = stand_in_size(size(u32::MAX, 1), [u32::MAX; 2]);
        assert_eq!(wide, Some(size(u32::MAX, 256)), "saturated");
    }
}
