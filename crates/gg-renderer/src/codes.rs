gg_diag::codes! {
    /// The renderer can't start a thread, to load Vulkan or to make pipelines.
    RENDERER_THREADS = "renderer.threads";
    /// A frame is to be captured, but RenderDoc's layer isn't active on the device.
    RENDERER_NO_RENDERDOC = "renderer.no_renderdoc";
    /// A frame failed before, so the renderer can only be dropped.
    RENDERER_FAILED = "renderer.failed";
    /// A frame doesn't fit in GPU memory, so it's skipped and the window keeps its last image.
    RENDERER_FRAME_SKIPPED = "renderer.frame_skipped";
    /// The world doesn't fit in GPU memory, so the frame draws the canvas and UI without it.
    RENDERER_WORLD_SKIPPED = "renderer.world_skipped";
    /// Mid-frame streaming or ray-tracing work paused on GPU memory pressure; stand-ins stay until room frees.
    RENDERER_STREAMING_PAUSED = "renderer.streaming_paused";
    /// The view shows an image that the frame doesn't make, so it shows black.
    RENDERER_NO_IMAGE = "renderer.no_image";
    /// The view shows paths traced, but the renderer traces nothing, so it shows black.
    RENDERER_NO_TRACING = "renderer.no_tracing";
    /// A frame asks for bounce light, but the renderer doesn't keep what its rays trace.
    RENDERER_NO_BOUNCE_LIGHT = "renderer.no_bounce_light";
    /// A frame asks for ray-traced reflections, but the renderer doesn't keep what its rays trace.
    RENDERER_NO_RT_REFLECTIONS = "renderer.no_rt_reflections";
    /// A frame asked for more of a kind, such as draws or skin joints, than the renderer keeps.
    RENDERER_TOO_MANY_DRAWS = "renderer.too_many_draws";
    /// A draw's mesh, shader, parameters or material don't fit together, so it draws nothing.
    RENDERER_BAD_DRAW = "renderer.bad_draw";
    /// A mesh's vertices, indices, meshlets or levels of detail fail their checks.
    RENDERER_BAD_MESH = "renderer.bad_mesh";
    /// A texture's size or texels are wrong, an egui texture's or patch's among them.
    RENDERER_BAD_TEXTURE = "renderer.bad_texture";
    /// A texture is one more than the renderer's bindless slots hold.
    RENDERER_TOO_MANY_TEXTURES = "renderer.too_many_textures";
    /// A mesh reached the GPU: its bytes there, and the time since it was queued.
    RENDERER_MESH_STREAMED = "renderer.mesh_streamed";
    /// A mesh's hierarchy was built to trace paths by: its triangles, its bytes, and the time taken.
    RENDERER_MESH_HIERARCHY = "renderer.mesh_hierarchy";
    /// A texture reached the GPU: its size, its bytes there, and the time since it was queued.
    RENDERER_TEXTURE_STREAMED = "renderer.texture_streamed";
    /// An asset would take the GPU's memory past its budget, so it waits or goes ahead alone.
    RENDERER_OVER_BUDGET = "renderer.over_budget";
    /// An asset doesn't fit the GPU's memory, so it waits and is tried again as room comes.
    RENDERER_OUT_OF_MEMORY = "renderer.out_of_memory";
    /// A mesh's buffer would pass the device's limit, so the mesh never draws.
    RENDERER_MESH_TOO_LARGE = "renderer.mesh_too_large";
    /// Emitters lack room in the particle pool this frame, the first of them named.
    RENDERER_PARTICLES_FULL = "renderer.particles_full";
    /// A game's shader doesn't compile.
    RENDERER_BAD_SHADER = "renderer.bad_shader";
    /// A shader breaks the contract that `Shaders::add` describes.
    RENDERER_SHADER_MISMATCH = "renderer.shader_mismatch";
    /// A shader's struct has fields in another order or of other types than the Rust type it reads.
    RENDERER_SHADER_FIELDS = "renderer.shader_fields";
    /// slangc warned as it compiled a game's shader.
    RENDERER_SHADER_WARNING = "renderer.shader_warning";
    /// The files that slangc compiles a shader through can't be made or read.
    RENDERER_SHADER_FILES = "renderer.shader_files";
    /// slangc can't be run to compile a game's shader.
    RENDERER_NO_SLANGC = "renderer.no_slangc";
    /// An image sky's sun, which lights as a light, or that the sky has none.
    RENDERER_SKY_SUN = "renderer.sky_sun";
    /// Disagreeing or extra directional lights give way to an image sky's sun.
    RENDERER_SKY_SUN_REPLACES = "renderer.sky_sun_replaces";
}
