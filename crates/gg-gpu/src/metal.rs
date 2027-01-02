//! Rays by a Mac's own hardware, inside Vulkan's shaders, where the driver has no ray queries.
//!
//! KosmicKrisp turns each shader into Metal's language and has Metal compile that. A shader that
//! traces marks each step of a ray with a volatile load or store of an address that is no memory's.
//! metal.mm stands between the driver and Metal's compiler, and writes each marked step as Metal's
//! own: beginning an `intersection_query`, asking for its next candidate, and so on. So a ray is
//! traced where a shader needs it, in Vulkan's own command buffers, and shades its hit there.
//!
//! - Metal builds what rays hit on a queue of its own. A residency set of the driver's own queue
//!   keeps it where shaders reach it.
//! - A device traces so only once a small shader's marks were seen and rewritten ([`rewrites`]). A
//!   driver that writes or compiles its shaders otherwise walks hierarchies instead.

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use ash::vk;
use gg_core::gpu_end::GpuEnd;
use gg_core::{Error, Result};
use tracing::{debug, warn};

use crate::device::Retired;
use crate::wait::Watch;
use crate::{ComputePipeline, Device, Frame, codes, vk_failed};

#[repr(C)]
struct Placement {
    triangles: usize,
    columns: [[f32; 3]; 4],
    flags: u32,
    id: u32,
}

/// An instance's options in Metal: rays test what they find of it, or don't, and find its back
/// faces too.
const DISABLE_CULLING: u32 = 1 << 0;
const OPAQUE: u32 = 1 << 2;
const NON_OPAQUE: u32 = 1 << 3;

type Handle = *mut c_void;

unsafe extern "C" {
    fn gg_metal_rewritten() -> u32;
    fn gg_metal_drop(handle: Handle);
    fn gg_metal_watch() -> Handle;
    fn gg_metal_watched(queues: Handle);
    fn gg_metal_gone(queues: Handle, seconds: f64) -> bool;
    fn gg_metal_trace() -> bool;
    fn gg_metal_open(queues: Handle) -> Handle;
    fn gg_metal_triangles(
        tracer: Handle,
        xyz: *const [u16; 3],
        vertices: usize,
        indices: *const u32,
        count: usize,
    ) -> Handle;
    fn gg_metal_instances(tracer: Handle, most: usize) -> Handle;
    fn gg_metal_id(instances: Handle) -> u64;
    fn gg_metal_settle(tracer: Handle, timeout_ns: u64, error: &mut i32) -> bool;
    fn gg_metal_build_triangles(
        tracer: Handle,
        placements: *const Placement,
        count: usize,
        built: unsafe extern "C" fn(*const c_void, bool) -> i32,
        context: *const c_void,
    ) -> i32;
    fn gg_metal_build(
        tracer: Handle,
        instances: Handle,
        placements: *const Placement,
        count: usize,
        built: unsafe extern "C" fn(*const c_void, bool) -> i32,
        context: *const c_void,
    ) -> bool;
}

fn failed(what: &str) -> Error {
    Error::new(codes::GPU_METAL, format!("Metal can't {what}"))
}

/// One retained object from metal.mm. The caller of each function fixes the handle's type.
pub(crate) struct Object(NonNull<c_void>);

// SAFETY: Metal objects can be used and released on any thread. Only `MetalRays::build` changes
// them, under an exclusive borrow.
unsafe impl Send for Object {}
// SAFETY: shared references only read immutable handles.
unsafe impl Sync for Object {}

impl Object {
    fn new(raw: Handle, what: &str) -> Result<Self> {
        NonNull::new(raw).map(Self).ok_or_else(|| failed(what))
    }

    fn raw(&self) -> Handle {
        self.0.as_ptr()
    }
}

impl Drop for Object {
    fn drop(&mut self) {
        // SAFETY: every non-null handle returned by the bridge transfers one retain.
        unsafe { gg_metal_drop(self.raw()) };
    }
}

/// Metal beside a device: the queue that builds what rays hit, and what keeps that where the
/// driver's shaders reach it.
pub(crate) struct Tracer(Object);

impl Device {
    /// Waits for the Metal callbacks to finish signaling, without waiting for rendering.
    pub(crate) fn wait_metal_builds(&self) -> Result<()> {
        let _zone = gg_core::zone!("wait for Metal build signals");
        let tracer = self.metal.as_ref().expect("opened with the device");
        self.wait(
            Watch::WORK,
            "vkSignalSemaphore",
            "Metal's builds",
            |timeout| {
                let mut error = 0;
                // SAFETY: the device keeps the tracer. The call writes the result before returning.
                let done = unsafe { gg_metal_settle(tracer.0.raw(), timeout, &mut error) };
                if error == 0 {
                    Ok(done)
                } else {
                    Err(vk::Result::from_raw(error))
                }
            },
        )
    }
}

/// The queues of Metal's that a device's driver makes. Dropping this waits until they're gone, so
/// drop it once the device is destroyed, and forget it if the device is left whole.
///
/// The driver lets its queues go while Metal still works on them, on a thread of its own. A process
/// that ended meanwhile has crashed macOS's kernel, which takes the whole Mac down.
pub(crate) struct Queues {
    handle: Handle,
    /// While the device is being destroyed, and until the queues are gone.
    ending: Option<GpuEnd>,
}

// SAFETY: the handle is an object that any thread may use and release.
unsafe impl Send for Queues {}
// SAFETY: nothing uses it through a shared reference.
unsafe impl Sync for Queues {}

impl Queues {
    /// How long the queues' end is waited for, in seconds.
    const LONGEST: f64 = 5.0;

    /// Says that the device is ending. Call it before the device is destroyed.
    pub(crate) fn end(&mut self) {
        self.ending = Some(GpuEnd::begin());
    }

    /// Watches for the queues of the device that `create` makes. If `rays`, has the driver's shaders
    /// trace rays too, and opens Metal beside the device, where the GPU has hardware for rays and
    /// the driver makes its queues as KosmicKrisp does.
    pub(crate) fn of<T>(
        rays: bool,
        create: impl FnOnce() -> T,
    ) -> (T, Option<Self>, Option<Tracer>) {
        // SAFETY: the calls bracket the device's making, on one thread, and only this has the
        // handle, which isn't null where it's passed on.
        unsafe {
            let queues = gg_metal_watch();
            if queues.is_null() {
                return (create(), None, None);
            }
            let traces = rays && gg_metal_trace();
            let made = create();
            let opened = if traces {
                gg_metal_open(queues)
            } else {
                ptr::null_mut()
            };
            gg_metal_watched(queues);
            let tracer = NonNull::new(opened).map(|raw| Tracer(Object(raw)));
            let queues = Self {
                handle: queues,
                ending: None,
            };
            (made, Some(queues), tracer)
        }
    }
}

impl Drop for Queues {
    fn drop(&mut self) {
        let start = Instant::now();
        // SAFETY: the handle is this one's own, and it goes here.
        let gone = unsafe { gg_metal_gone(self.handle, Self::LONGEST) };
        if gone {
            let ms = start.elapsed().as_secs_f64() * 1e3;
            debug!(ms, "The driver's queues are gone");
        } else {
            warn!(
                code = codes::GPU_QUEUES_LEFT.as_str(),
                waited_s = Self::LONGEST,
                "The driver's queues outlive their device, so the process's end may crash the Mac"
            );
        }
    }
}

/// An object of Metal's that frames trace. It goes once no frame may use it.
struct Structure {
    object: ManuallyDrop<Object>,
    device: Arc<Device>,
}

impl Structure {
    fn new(device: &Arc<Device>, object: Object) -> Self {
        Self {
            object: ManuallyDrop::new(object),
            device: device.clone(),
        }
    }
}

impl Drop for Structure {
    fn drop(&mut self) {
        // SAFETY: the drop runs once, and nothing uses the object after it.
        let object = unsafe { ManuallyDrop::take(&mut self.object) };
        self.device.retire(Retired::MetalStructure(object));
    }
}

/// An instance that Metal's rays find.
#[derive(Clone, Copy, Debug)]
pub struct MetalInstance {
    /// What shaders know a hit's instance by.
    pub id: u32,
    /// Its triangles, by their index in [`MetalRays::triangles`].
    pub triangles: u32,
    /// From its triangles' space to the world: a 3x4's columns.
    pub columns: [[f32; 3]; 4],
    /// Whether rays find its back faces too, though they cull others'.
    pub both_faces: bool,
    /// Whether shaders test each hit on it, rather than take the hits as found.
    pub tested: bool,
}

/// What a build's end tells: that a timeline has come to `value`, for what waits for it.
struct Build {
    signal: vk::PFN_vkSignalSemaphore,
    device: vk::Device,
    timeline: vk::Semaphore,
    value: u64,
    failed: Arc<AtomicBool>,
}

impl Build {
    fn new(timeline: &Timeline, failed: &Arc<AtomicBool>) -> Box<Self> {
        let raw = timeline.device.raw();
        Box::new(Self {
            signal: raw.fp_v1_2().signal_semaphore,
            device: raw.handle(),
            timeline: timeline.raw,
            value: 0,
            failed: failed.clone(),
        })
    }

    /// Itself as [`built`] takes it, to signal `value`.
    fn at(&mut self, value: u64) -> *const c_void {
        self.value = value;
        (&raw const *self).cast()
    }
}

/// # Safety
///
/// - `context` is a [`Build`] that lives, unchanged, until the timeline comes to its value and the
///   tracer settles, and so do its timeline and device.
unsafe extern "C" fn built(context: *const c_void, well: bool) -> i32 {
    // SAFETY: the caller keeps it.
    let build = unsafe { &*context.cast::<Build>() };
    if !well {
        build.failed.store(true, Ordering::Relaxed);
    }
    let info = vk::SemaphoreSignalInfo::default()
        .semaphore(build.timeline)
        .value(build.value);
    // SAFETY: the timeline is live, and its values are signaled in order, as Metal's queue runs its
    // builds in order.
    let signaled = unsafe { (build.signal)(build.device, &info) };
    if signaled != vk::Result::SUCCESS {
        build.failed.store(true, Ordering::Relaxed);
    }
    signaled.as_raw()
}

/// The instances as one frame, or those after it, find them.
struct Instances {
    structure: Structure,
    build: Box<Build>,
    /// How many it has room for.
    most: usize,
    /// The last frame that may use it, once others are built in its place.
    used: u64,
}

/// What Metal's rays hit: triangles by index, and instances of them.
pub struct MetalRays {
    device: Arc<Device>,
    triangles: Vec<Option<Structure>>,
    placements: Vec<Placement>,
    /// A few, so that a frame builds its own while the GPU still traces the last one's.
    instances: Vec<Instances>,
    /// The instances last built, among `instances`.
    current: Option<usize>,
    /// The last build of triangles.
    build: Box<Build>,
    /// What each build signals as it ends, the last value a build signals, and whether one failed.
    timeline: Timeline,
    value: u64,
    failed: Arc<AtomicBool>,
}

impl MetalRays {
    /// Nothing yet, for a device whose shaders trace by Metal's rays.
    ///
    /// # Errors
    ///
    /// - The device gives no timeline.
    ///
    /// # Panics
    ///
    /// If they don't ([`Device::metal_rays`]).
    pub fn new(device: &Arc<Device>) -> Result<Self> {
        assert!(device.metal_rays(), "a device without Metal's rays");
        let (timeline, failed) = (Timeline::new(device)?, Arc::default());
        Ok(Self {
            device: device.clone(),
            triangles: Vec::new(),
            placements: Vec::new(),
            instances: Vec::new(),
            current: None,
            build: Build::new(&timeline, &failed),
            timeline,
            value: 0,
            failed,
        })
    }

    fn tracer(&self) -> Handle {
        let tracer = self.device.metal.as_ref();
        tracer.expect("opened with the device").0.raw()
    }

    /// Takes the triangles that `indices` make of `xyz`, as `index`, to be built with the next
    /// instances. Hits number them in order.
    ///
    /// # Errors
    ///
    /// - The indices are invalid, or Metal gives no memory.
    pub fn triangles(&mut self, index: u32, xyz: &[[u16; 3]], indices: &[u32]) -> Result<()> {
        let _zone = gg_core::zone!("stage Metal triangles");
        if indices.is_empty()
            || !indices.len().is_multiple_of(3)
            || indices.iter().any(|&i| i as usize >= xyz.len())
        {
            return Err(Error::new(codes::GPU_METAL, "invalid triangles for rays"));
        }
        // SAFETY: both slices cover the counts given and are copied before the call returns.
        let raw = unsafe {
            gg_metal_triangles(
                self.tracer(),
                xyz.as_ptr(),
                xyz.len(),
                indices.as_ptr(),
                indices.len(),
            )
        };
        let object = Object::new(raw, "take triangles")?;
        let at = index as usize;
        if at >= self.triangles.len() {
            self.triangles.resize_with(at + 1, || None);
        }
        self.triangles[at] = Some(Structure::new(&self.device, object));
        Ok(())
    }

    /// Forgets the triangles `index`. Frames that hit them keep them until they finish.
    pub fn remove(&mut self, index: u32) {
        if let Some(slot) = self.triangles.get_mut(index as usize) {
            *slot = None;
        }
    }

    /// Builds `instances` for `frame` and those after it, and with them the triangles that no build
    /// has built yet. The GPU waits for the build. Presenting also waits for its signal on the host.
    ///
    /// # Errors
    ///
    /// - An instance has no triangles, or Metal gives no memory.
    /// - The GPU couldn't build what an earlier call asked for.
    ///
    /// # Panics
    ///
    /// - The frame uses another device.
    pub fn build(
        &mut self,
        frame: &mut Frame<'_>,
        instances: impl Iterator<Item = MetalInstance>,
    ) -> Result<()> {
        let _zone = gg_core::zone!("build Metal instances");
        frame
            .device()
            .check_made("Metal's build timeline", self.device.handle());
        if let Some(at) = self.current.take() {
            self.instances[at].used = frame.number();
        }
        if self.failed.swap(false, Ordering::Relaxed) {
            return Err(failed("build what rays hit"));
        }
        self.placements.clear();
        for instance in instances {
            let slot = self.triangles.get(instance.triangles as usize);
            let Some(Some(triangles)) = slot else {
                return Err(Error::new(codes::GPU_METAL, "an instance has no triangles"));
            };
            let raw = triangles.object.raw();
            let culling = if instance.both_faces {
                DISABLE_CULLING
            } else {
                0
            };
            let opacity = if instance.tested { NON_OPAQUE } else { OPAQUE };
            self.placements.push(Placement {
                triangles: raw.expose_provenance(),
                columns: instance.columns,
                flags: culling | opacity,
                id: instance.id,
            });
        }
        if self.placements.is_empty() {
            return Ok(());
        }
        self.build_triangles()?;
        let at = self.free(frame.finished(), self.placements.len())?;
        let tracer = self.tracer();
        let instances = &mut self.instances[at];
        // SAFETY: each placement's triangles are live. The instances have room for them all, and no
        // frame still uses them, so neither does a build. The call copies the placements. Dropping
        // `self` waits until each build has called `built`.
        let builds = unsafe {
            gg_metal_build(
                tracer,
                instances.structure.object.raw(),
                self.placements.as_ptr(),
                self.placements.len(),
                built,
                instances.build.at(self.value + 1),
            )
        };
        if !builds {
            return Err(failed("make room for what rays hit"));
        }
        self.value += 1;
        frame.wait_for(self.timeline.raw, self.value);
        self.current = Some(at);
        Ok(())
    }

    /// Whether the GPU couldn't build what the last [`build`](Self::build) asked for. The next call
    /// then fails, and the one after it builds anew.
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }

    /// Builds the placements' triangles that aren't built yet, and waits, to know how small their
    /// copies can be: half as large, in Bistro.
    fn build_triangles(&mut self) -> Result<()> {
        // SAFETY: as for the instances' build. The last build of triangles was waited for.
        let builds = unsafe {
            gg_metal_build_triangles(
                self.tracer(),
                self.placements.as_ptr(),
                self.placements.len(),
                built,
                self.build.at(self.value + 1),
            )
        };
        match builds {
            0 => return Ok(()),
            1 => self.value += 1,
            _ => return Err(failed("make room for triangles")),
        }
        self.wait()?;
        if self.failed.swap(false, Ordering::Relaxed) {
            return Err(failed("build triangles"));
        }
        Ok(())
    }

    /// Waits for the builds so far.
    fn wait(&self) -> Result<()> {
        let what = "what Metal's rays hit to be built";
        (self.device).wait_semaphores(&[self.timeline.raw], &[self.value], what)
    }

    /// Instances that no frame past `finished` uses, with room for `count`, made if need be.
    fn free(&mut self, finished: u64, count: usize) -> Result<usize> {
        let most = count.next_power_of_two().max(64);
        let free = |held: &Instances| held.used <= finished;
        let fits = |held: &Instances| free(held) && (most..=4 * most).contains(&held.most);
        if let Some(at) = self.instances.iter().position(fits) {
            return Ok(at);
        }
        // SAFETY: the tracer is live.
        let raw = unsafe { gg_metal_instances(self.tracer(), most) };
        let made = Instances {
            structure: Structure::new(&self.device, Object::new(raw, "make room for instances")?),
            build: Build::new(&self.timeline, &self.failed),
            most,
            used: 0,
        };
        if let Some(at) = self.instances.iter().position(free) {
            self.instances[at] = made;
            return Ok(at);
        }
        self.instances.push(made);
        Ok(self.instances.len() - 1)
    }

    /// The resource ID that shaders reach the instances last built by, or 0 without any.
    pub fn id(&self) -> u64 {
        // SAFETY: the instances are live.
        (self.current).map_or(0, |at| unsafe {
            gg_metal_id(self.instances[at].structure.object.raw())
        })
    }
}

impl Drop for MetalRays {
    fn drop(&mut self) {
        // A signal error comes back after the callbacks finish. Only a hang can leave one
        // using these contexts, on a device that is then left whole.
        if self.device.wait_metal_builds().is_err() && self.device.hung() {
            let mut build = Build::new(&self.timeline, &self.failed);
            std::mem::swap(&mut build, &mut self.build);
            std::mem::forget((build, std::mem::take(&mut self.instances)));
        }
    }
}

/// A timeline that a host's thread signals.
struct Timeline {
    device: Arc<Device>,
    raw: vk::Semaphore,
}

impl Timeline {
    fn new(device: &Arc<Device>) -> Result<Self> {
        let mut timeline =
            vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE);
        let info = vk::SemaphoreCreateInfo::default().push_next(&mut timeline);
        // SAFETY: the device is live.
        let raw = unsafe { device.raw().create_semaphore(&info, None) }
            .map_err(vk_failed("vkCreateSemaphore", "Metal's builds"))?;
        // SAFETY: the semaphore is live.
        unsafe { device.set_name(raw, "Metal's builds") };
        Ok(Self {
            device: device.clone(),
            raw,
        })
    }
}

impl Drop for Timeline {
    fn drop(&mut self) {
        self.device.retire(Retired::Semaphore(self.raw));
    }
}

/// A compute shader, `main`, that begins a ray, asks for its next candidate and commits it, as
/// SPIR-V:
///
/// ```text
/// *(uint*)0x6767000000000024 = 36;                               // volatile, as each access is
/// *(uint*)0x676700000000003c = *(uint*)0x6767000000000028;
/// ```
#[rustfmt::skip]
const TRIAL: [u32; 108] = [
    0x7230203, 0x10600, 0x70000, 0x13, 0, 0x20011, 1, 0x20011,
    0x14e3, 0x3000e, 0x14e4, 1, 0x5000f, 5, 1, 0x6e69616d,
    0, 0x60010, 1, 0x11, 1, 1, 1, 0x20013,
    2, 0x30021, 3, 2, 0x40015, 4, 0x20, 0,
    0x40017, 5, 4, 2, 0x40020, 6, 0x14e5, 4,
    0x4002b, 4, 7, 0x67670000, 0x4002b, 4, 8, 0x24,
    0x4002b, 4, 9, 0x28, 0x4002b, 4, 0xa, 0x3c,
    0x5002c, 5, 0xb, 0xa, 7, 0x5002c, 5, 0xc,
    8, 7, 0x5002c, 5, 0xd, 9, 7, 0x50036,
    2, 1, 0, 3, 0x200f8, 0xe, 0x4007c, 6,
    0xf, 0xc, 0x5003e, 0xf, 8, 3, 4, 0x4007c,
    6, 0x10, 0xd, 0x6003d, 4, 0x11, 0x10, 3,
    4, 0x4007c, 6, 0x12, 0xb, 0x5003e, 0x12, 0x11,
    3, 4, 0x100fd, 0x10038,
];

/// Whether the driver's shaders on `device` trace by Metal's rays: a small one's marks are seen and
/// rewritten as it compiles.
pub(crate) fn rewrites(device: &Arc<Device>) -> bool {
    if device.metal.is_none() {
        return false;
    }
    let _zone = gg_core::zone!("try Metal's rays");
    // SAFETY: it reads a count.
    let before = unsafe { gg_metal_rewritten() };
    let spirv: Vec<u8> = TRIAL.iter().flat_map(|word| word.to_le_bytes()).collect();
    let tried = ComputePipeline::new(device, "Metal's rays, tried", &spirv, c"main");
    // SAFETY: as above.
    let after = unsafe { gg_metal_rewritten() };
    let error = match tried {
        Ok(_) if after != before => return true,
        Ok(_) => failed("find a ray's marks in the driver's shaders"),
        Err(error) => error,
    };
    warn!(code = codes::GPU_METAL.as_str(), %error, gpu = device.name(),
        "The GPU's hardware for rays goes unused, so rays walk hierarchies");
    false
}
