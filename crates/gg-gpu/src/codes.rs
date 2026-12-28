gg_diag::codes! {
    /// The Vulkan loader can't be loaded, so no driver supports Vulkan 1.4.
    GPU_NO_LOADER = "gpu.no_loader";
    /// Validation is on, but its layer isn't installed, so nothing is validated.
    GPU_NO_VALIDATION_LAYER = "gpu.no_validation_layer";
    /// Validation is on, but its layer can't validate synchronization, saying why.
    GPU_NO_SYNC_VALIDATION = "gpu.no_sync_validation";
    /// A validation layer's message, with its VUID and the objects' debug names.
    GPU_VALIDATION = "gpu.validation";
    /// A performance message of a layer or the driver.
    GPU_PERFORMANCE = "gpu.performance";
    /// A message of the loader or a layer besides validation, under its own target.
    GPU_GENERAL = "gpu.general";
    /// No GPU can run the engine, each one's problem named.
    GPU_NO_DEVICE = "gpu.no_device";
    /// The GPU the player chose isn't there or can't run the engine, so the engine picks another.
    GPU_MISSING = "gpu.missing";
    /// Mesh shaders were asked for, but the device has none.
    GPU_NO_MESH_SHADERS = "gpu.no_mesh_shaders";
    /// Ray queries were asked for, but the device hasn't what they need.
    GPU_NO_RAY_QUERY = "gpu.no_ray_query";
    /// A Mac's hardware for rays couldn't be opened, or build what rays hit.
    GPU_METAL = "gpu.metal";
    /// The driver's queues outlived their device, so the process's end can crash a Mac's kernel.
    GPU_QUEUES_LEFT = "gpu.queues_left";
    /// Opacity micromaps were asked for, but the device hasn't them or traces no rays.
    GPU_NO_MICROMAPS = "gpu.no_micromaps";
    /// Uploads by a path the device lacks were asked for.
    GPU_NO_UPLOAD_PATH = "gpu.no_upload_path";
    /// A Vulkan call failed because the device was lost.
    GPU_DEVICE_LOST = "gpu.device_lost";
    /// A Vulkan call failed because host or device memory ran out.
    GPU_OUT_OF_MEMORY = "gpu.out_of_memory";
    /// A Vulkan call failed because the window's surface was lost.
    GPU_SURFACE_LOST = "gpu.surface_lost";
    /// A Vulkan call failed with a result that has no code of its own.
    GPU_VULKAN = "gpu.vulkan";
    /// A wait passed its deadline because the device hung, or a call wasn't tried because it had.
    GPU_HANG = "gpu.hang";
    /// A wait for a shown window's display passed its deadline, without hanging the device.
    GPU_DISPLAY_TIMEOUT = "gpu.display_timeout";
    /// A wait for the device has taken long, with how long so far.
    GPU_SLOW_WAIT = "gpu.slow_wait";
    /// The device hung, so it and its instance are left undestroyed.
    GPU_HANG_LEAKED = "gpu.hang_leaked";
    /// The device's pipeline cache file is damaged or can't be loaded, so pipelines are made anew.
    GPU_PIPELINE_CACHE = "gpu.pipeline_cache";
    /// VMA's assertion failed, ending the process.
    GPU_VMA_ASSERT = "gpu.vma_assert";
    /// A buffer would be larger than the device makes.
    GPU_BUFFER_TOO_LARGE = "gpu.buffer_too_large";
    /// An image would be larger than the device renders into.
    GPU_IMAGE_TOO_LARGE = "gpu.image_too_large";
    /// The bindless set has no slot left for a texture.
    GPU_TOO_MANY_TEXTURES = "gpu.too_many_textures";
    /// The bindless set has no slot left for a storage image's level.
    GPU_TOO_MANY_STORAGE_IMAGES = "gpu.too_many_storage_images";
    /// A pipeline's shaders aren't SPIR-V.
    GPU_BAD_SHADER = "gpu.bad_shader";
    /// The window's handles can't be had or lack a part, or AppKit's isn't on the main thread.
    GPU_WINDOW = "gpu.window";
    /// The window's window system isn't one the engine presents to, or no driver presents to it.
    GPU_WINDOW_SYSTEM = "gpu.window_system";
    /// The Vulkan instance was made to render offscreen, so it can't present to a window.
    GPU_NO_SURFACE = "gpu.no_surface";
    /// The device was opened without a surface, so it can't present.
    GPU_NO_SWAPCHAIN = "gpu.no_swapchain";
    /// The device's graphics queue can't present to the window.
    GPU_NO_PRESENT = "gpu.no_present";
    /// The window's surface offers no formats the swapchain can use.
    GPU_NO_SURFACE_FORMAT = "gpu.no_surface_format";
    /// The swapchain was lost for good, so it presents nothing again.
    GPU_SWAPCHAIN_LOST = "gpu.swapchain_lost";
    /// A present never finished, so the swapchain's semaphores are left undestroyed.
    GPU_SEMAPHORES_LEAKED = "gpu.semaphores_leaked";
    /// The swapchain's acquire fence never signaled, so it's left undestroyed.
    GPU_FENCE_LEAKED = "gpu.fence_leaked";
    /// An earlier frame failed, so no frame begins after it.
    GPU_FRAME_FAILED = "gpu.frame_failed";
    /// A frame was forgotten rather than submitted or dropped, so its images went unpresented.
    GPU_FRAME_FORGOTTEN = "gpu.frame_forgotten";
    /// A pass was forgotten rather than dropped, so its frame can't be submitted.
    GPU_PASS_FORGOTTEN = "gpu.pass_forgotten";
    /// A capture was asked of a device without RenderDoc's layer.
    GPU_NO_RENDERDOC = "gpu.no_renderdoc";
    /// A capture was asked for while another was under way.
    GPU_CAPTURE_BUSY = "gpu.capture_busy";
    /// RenderDoc made no capture of the device's work.
    GPU_CAPTURE_FAILED = "gpu.capture_failed";
}
