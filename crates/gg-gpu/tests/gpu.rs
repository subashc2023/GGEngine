//! GPU tests, on whatever GPU the loader offers: lavapipe in Linux CI.
//!
//! They run in one process with a main of their own. The main turns off the Vulkan loader's
//! implicit layers before any thread exists, then runs the tests one after another. An argument
//! that isn't a flag picks the tests whose names contain it, like libtest does.

// For setting the environment, and for breaking a Vulkan rule on purpose: see the SAFETY comments.
#![allow(unsafe_code)]
#![allow(clippy::let_underscore_must_use, reason = "tests discard freely")]

use std::mem;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
use appkit::{
    frames_take_the_images_kept_for_them, hung_devices_leave_swapchains_and_surfaces_undestroyed,
    layers_take_their_windows_size_and_scale, presents_wait_for_metals_instance_builds,
    surfaces_are_refused_off_the_main_thread, windows_free_their_views_and_layers,
};
use ash::vk;
use gg_core::label;
use gg_core::math::srgb_to_linear;
use gg_gpu::codes;
use gg_gpu::harness::{self, Tests, check};
use gg_gpu::{
    Arenas, BUFFER_SHRINK_WINDOW, Blend, BufferId, COMPARISON_SAMPLER, ColorImage, ColorSpace,
    ComputePipeline, CopyRegion, DepthImage, Device, DynamicBlas, Format, Frame, Frames, GpuBuffer,
    GpuChoice, Graph, GraphTriangles, GraphicsDesc, ImageId, Instance, InstanceDesc, MAX_READS,
    Opacity, PLACED_TEXTURES, Pass, PassId, Pipeline, SKIP_EVICT_FRAMES, Sampler, StorageImage,
    Target, Texture, TextureFormat, Tlas, TlasInstance, Triangles, UNDECLARED_FRAMES, UploadPath,
    mip_sizes,
};

/// Runs each test through `tests` by its name, with the arguments written after it, if any.
/// With `on every path`, runs each test once per [`UploadPath`] and names the path in its name.
macro_rules! run {
    ($tests:ident $(, $test:ident $(($($arg:expr),*))?)+ $(,)?) => {
        $($tests.run(stringify!($test), || $test($($($arg),*)?));)+
    };
    ($tests:ident on every path $(, $test:ident)+ $(,)?) => {
        $(for path in UploadPath::ALL {
            $tests.run(&format!("{} on {path}", stringify!($test)), || $test(path));
        })+
    };
}

fn main() -> ExitCode {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("logs");
    // SAFETY: no other thread exists yet.
    let log = unsafe { harness::begin("gpu-tests", &dir) };

    let mut tests = Tests::from_args();
    run!(
        tests,
        clear_reads_back,
        arenas_hold_more_than_a_frame_took,
        sampled_images_keep_their_layout,
        compute_passes_write_cubes_that_passes_sample,
        a_volume_samples_between_its_slices,
        compute_passes_write_buffers_that_draws_take_commands_from,
        graph_buffers_hold_zeros_where_nothing_wrote,
        compute_queue_passes_run_beside_the_graphics_queues,
        rays_find_a_blas_of_packed_vertices,
        compacted_blases_trace_the_same_triangles,
        tlas_updates_refit_moved_instances_and_fall_back_on_count_change,
        dynamic_blases_update_and_rebuild_from_graph_buffers,
        rays_find_what_micromaps_say,
        passes_over_keep_what_their_target_holds,
        images_read_back_once_their_frame_has_finished,
        rgba16f_textures_write_regions_and_hdr_images_read_back,
        dropped_images_free_their_slots,
        depth_clears_in_every_pass,
        shadow_maps_draw_depth_alone_and_sample_by_comparison,
        depth_targets_keep_their_depth_from_frame_to_frame,
        depth_copies_move_their_rectangles_and_leave_the_rest,
        passes_within_some_pixels_clear_and_draw_only_those,
        depth_targets_copy_into_each_other_and_are_drawn_over,
        depth_targets_wait_for_their_last_use_within_and_across_frames,
        depth_targets_and_copies_refuse_misuse,
        comparisons_wrap_round_the_maps_edges,
        ids_read_back_two_frames_later,
        the_graphs_own_images_share_memory_where_their_uses_dont_overlap,
        depth_and_colors_take_turns_in_memory,
        images_left_undeclared_free_their_memory,
        held_images_show_as_an_earlier_frame_left_them,
        images_declared_anew_keep_those_made,
        frames_time_their_passes_on_the_gpu,
        a_slow_pass_is_named_and_its_stage_timed(&log),
    );
    run!(
        tests on every path,
        streamed_textures_can_be_written_over_on_every_path,
        bc7_textures_stream_and_decode_on_every_path,
        textures_refill_between_rgba8_and_bc7_on_every_path,
        textures_and_buffers_stream_by_parts_on_every_path,
    );
    run!(
        tests,
        textures_come_to_show_images_before_the_frames_passes,
        stand_ins_live_while_slots_show_them,
        free_slots_sample_the_stand_in,
        dropped_texture_slots_buffers_revert_to_the_stand_in,
        pipelines_specialize_their_shaders_by_their_constants,
        missed_signals_end_waits_with_a_code(&log),
        images_past_the_devices_most_are_refused,
        buffers_past_the_devices_limit_are_refused,
        a_frame_finds_its_reserve_before_it_begins,
        a_frame_that_doesnt_fit_holds_nothing_it_made,
        an_arena_goes_on_only_with_buffers_that_take_its_reserve,
        an_arena_sizes_its_spare_by_the_largest_upload,
        what_the_gpu_finished_goes_as_the_next_frame_begins,
        skipped_frames_let_go_of_nothing_the_frames_before_had,
        graph_buffers_shrink_after_a_window_half_empty,
        skipped_run_keeps_only_last_begun_and_newest_graph_buffer,
        consecutive_skips_of_the_same_graph_evict_undeclared_transients,
        consecutive_skips_evict_undersized_begun_buffers_of_declared_names,
        retired_present_semaphores_destroy_after_later_frames_and_on_drop,
        forgotten_frames_and_passes_are_caught(&log),
        another_devices_objects_are_refused,
        frames_that_began_none_leave_the_device_to_another,
        refused_texture_slots_leak_nothing,
        passes_refuse_what_the_device_cant_draw,
        pipeline_caches_load_what_this_gpu_saved_whole(&log),
        captures_are_refused_without_renderdoc,
        validation_errors_reach_the_json_log(&log),
    );
    #[cfg(target_os = "macos")]
    run!(
        tests,
        windows_free_their_views_and_layers,
        frames_take_the_images_kept_for_them,
        presents_wait_for_metals_instance_builds,
        hung_devices_leave_swapchains_and_surfaces_undestroyed,
        layers_take_their_windows_size_and_scale,
        surfaces_are_refused_off_the_main_thread,
    );
    tests.finish()
}

/// What `tried` returns, or its panic's message.
///
/// The panic hook is set aside meanwhile, so the panic isn't logged like a failing test's.
fn tries<T>(tried: impl FnOnce() -> T) -> Result<T, String> {
    let hook = panic::take_hook();
    panic::set_hook(Box::new(|_| {}));
    let caught = panic::catch_unwind(AssertUnwindSafe(tried));
    panic::set_hook(hook);
    caught.map_err(|payload| {
        payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| {
                payload
                    .downcast_ref::<&str>()
                    .map(|message| (*message).to_owned())
            })
            .unwrap_or_else(|| "a panic whose payload isn't a string".to_owned())
    })
}

fn panics(broken: impl FnOnce()) -> String {
    tries(broken).expect_err("a panic")
}

/// An instance of a test's own, for a test that breaks a Vulkan rule or hangs its device.
///
/// The shared [`harness::instance`] can't take either: [`Tests::run`] fails a test whose
/// validation reports anything, and a hung device leaks its instance. So the test checks its own
/// validation.
fn own_instance() -> Arc<Instance> {
    let instance = Instance::new(&InstanceDesc {
        app_name: "gpu tests",
        validation: true,
        windows: false,
    })
    .expect("a Vulkan instance");
    harness::assert_validating(&instance.validation());
    instance
}

/// A device of the GPU that draws best, on the shared [`harness::instance`].
fn device() -> Arc<Device> {
    device_on(&harness::instance())
}

/// A device of the GPU that draws best, on `instance`.
fn device_on(instance: &Arc<Instance>) -> Arc<Device> {
    Device::new(instance, GpuChoice::Best, None, None, None, None, None)
        .expect("a GPU that supports Vulkan 1.4")
}

/// A device on the shared [`harness::instance`] uploading by `path`, or `None` after marking the
/// test ignored if this GPU has no such path.
fn device_uploading_by(path: UploadPath) -> Option<Arc<Device>> {
    match Device::new(
        &harness::instance(),
        GpuChoice::Best,
        None,
        Some(path),
        None,
        None,
        None,
    ) {
        Ok(device) => Some(device),
        Err(error) => {
            assert_eq!(error.code(), codes::GPU_NO_UPLOAD_PATH, "{error:#}");
            harness::skip(format!("uploading by {path} unavailable: {error}"));
            None
        }
    }
}

/// A point of a texture, and the color the GPU should read there.
struct Probe {
    level: u32,
    uv: [f32; 2],
    expected: [u8; 4],
}

/// White at each of `probes`, the color a stand-in made with [`stand_in`] reads as.
fn white_probes(probes: &[Probe]) -> Vec<Probe> {
    probes
        .iter()
        .map(|probe| Probe {
            level: probe.level,
            uv: probe.uv,
            expected: [255; 4],
        })
        .collect()
}

/// A color for block or level `n` of a texture, distinct among 128 of them.
///
/// Its channels share a low bit, `n`'s. BC7's mode 6 needs that to hold the color exactly.
fn color_of(n: u32) -> [u8; 4] {
    let low = (n % 2) as u8;
    // Each step is odd, so that its channel takes all 128 values in turn.
    let channel = |step: u32, start: u32| ((((n * step + start) % 128) as u8) << 1) | low;
    [channel(53, 0), channel(91, 17), channel(29, 101), 254 | low]
}

/// A BC7 block of mode 6 that holds `color` in all 16 pixels.
///
/// The mode gives each endpoint's channels 7 bits, and the endpoint one more bit: the low bit of
/// all four channels. So `color`'s channels must share a low bit. Both endpoints are `color`, so
/// every pixel is `color`, at any weight its index picks.
fn bc7_solid(color: [u8; 4]) -> [u8; 16] {
    let low = color[0] & 1;
    assert!(color.iter().all(|&channel| channel & 1 == low), "{color:?}");
    // The 128 bits, least significant first: the mode, six zeros then a one; each channel's two
    // endpoints; the endpoints' low bits, P0 and P1; and the indices.
    let mut bits = 1u128 << 6;
    let mut at = 7;
    for channel in color {
        for _endpoint in 0..2 {
            bits |= u128::from(channel >> 1) << at;
            at += 7;
        }
    }
    bits |= (u128::from(low) << at) | (u128::from(low) << (at + 1));
    bits.to_le_bytes()
}

/// The BC7 pixels of a `size` texture, each block solid in a color of its own, and a probe per
/// block.
///
/// A probe is at its block's middle, or at its level's last row or column if that ends first. A
/// block in the wrong place or level shows.
fn bc7_blocks(size: [u32; 2], mipmapped: bool) -> (Vec<u8>, Vec<Probe>) {
    let mut pixels = Vec::new();
    let mut probes = Vec::new();
    let levels = if mipmapped { usize::MAX } else { 1 };
    for (level, [width, height]) in mip_sizes(size[0], size[1]).take(levels).enumerate() {
        for by in 0..height.div_ceil(4) {
            for bx in 0..width.div_ceil(4) {
                let color = color_of(probes.len() as u32);
                pixels.extend_from_slice(&bc7_solid(color));
                let x = (bx * 4 + 2).min(width - 1);
                let y = (by * 4 + 2).min(height - 1);
                probes.push(Probe {
                    level: level as u32,
                    uv: [
                        (x as f32 + 0.5) / width as f32,
                        (y as f32 + 0.5) / height as f32,
                    ],
                    expected: color,
                });
            }
        }
    }
    (pixels, probes)
}

/// The RGBA8 pixels of a `size` texture, each mip level a color of its own, and a probe per level.
fn rgba8_levels(size: [u32; 2], mipmapped: bool) -> (Vec<u8>, Vec<Probe>) {
    let mut pixels = Vec::new();
    let mut probes = Vec::new();
    let levels = if mipmapped { usize::MAX } else { 1 };
    for (level, [width, height]) in mip_sizes(size[0], size[1]).take(levels).enumerate() {
        let color = color_of(level as u32);
        pixels.extend(color.repeat((width * height) as usize));
        probes.push(Probe {
            level: level as u32,
            uv: [0.5, 0.5],
            expected: color,
        });
    }
    (pixels, probes)
}

/// The SPIR-V of `tests/shaders/sample.slang`, compiled like the renderer's build compiles its
/// shaders.
///
/// The compiler is the slangc that `SLANGC` names, else the Vulkan SDK's, under `VULKAN_SDK`,
/// else the first on the path.
fn sampling_spirv() -> Vec<u8> {
    spirv(
        "sample",
        &[("vertex_main", "vertex"), ("fragment_main", "fragment")],
    )
}

/// The SPIR-V of `tests/shaders/<shader>.slang`'s `entries`, compiled like [`sampling_spirv`]
/// says.
///
/// Each entry is an entry point and its stage.
fn spirv(shader: &str, entries: &[(&str, &str)]) -> Vec<u8> {
    let exe = if cfg!(windows) {
        "slangc.exe"
    } else {
        "slangc"
    };
    // The SDK's tools are in `Bin` on Windows and `bin` elsewhere.
    let in_sdk = |dir| {
        let sdk = std::env::var_os("VULKAN_SDK")?;
        Some(PathBuf::from(sdk).join(dir).join(exe)).filter(|path| path.exists())
    };
    let slangc = std::env::var_os("SLANGC")
        .map(PathBuf::from)
        .or_else(|| in_sdk("Bin"))
        .or_else(|| in_sdk("bin"))
        .unwrap_or_else(|| exe.into());
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/shaders/{shader}.slang"));
    let spirv =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{shader}-{}.spv", std::process::id()));
    let mut command = Command::new(&slangc);
    command
        .arg(&source)
        .args(["-target", "spirv", "-fvk-use-entrypoint-name"])
        .args(["-warnings-as-errors", "38006"]);
    for (entry, stage) in entries {
        command.args(["-entry", entry, "-stage", stage]);
    }
    let output = command
        .arg("-o")
        .arg(&spirv)
        .output()
        .unwrap_or_else(|error| {
            panic!(
                "can't run {}: {error}; run `cargo gg setup`, or set SLANGC to slangc's path",
                slangc.display()
            )
        });
    assert!(
        output.status.success(),
        "slangc failed on {}:\n{}{}",
        source.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::read(&spirv).expect("the SPIR-V slangc wrote")
}

fn sampling_pipeline(device: &Arc<Device>, spirv: &[u8]) -> Pipeline {
    let (format, blend) = (ColorImage::FORMAT, Blend::Opaque);
    let desc = GraphicsDesc::new("sample probes", spirv, c"fragment_main", format, blend);
    Pipeline::graphics(device, &desc).expect("a pipeline")
}

/// Records `pass`, which clears its target and samples `texture` at each probe.
///
/// The target is an image a pixel across per probe. The GPU samples each probe into its own pixel,
/// by three vertices. If `indices` is given, it draws by the first three of `indices`, a buffer
/// frames have taken.
fn draw_probes(
    frame: &mut Frame<'_>,
    pass: PassId,
    pipeline: &Pipeline,
    texture: &Texture,
    probes: &[Probe],
    indices: Option<&GpuBuffer>,
) {
    let mut pass = frame
        .render(pass)
        .expect("an offscreen image is always there");
    pass.set_pipeline(pipeline);
    for (x, probe) in (0..).zip(probes) {
        pass.set_viewport([x, 0], [1, 1]);
        // In the order `sample.slang` takes them.
        let words = [
            texture.index(),
            Sampler::NearestClamp.index(),
            (probe.level as f32).to_bits(),
            probe.uv[0].to_bits(),
            probe.uv[1].to_bits(),
        ];
        pass.push_constants(&words.map(u32::to_ne_bytes).concat());
        match indices {
            Some(indices) => pass.draw_indexed(indices, 0, 3, 0, 1),
            None => pass.draw(3, 1),
        }
    }
}

/// Checks `image`'s pixels against `probes`.
///
/// Each may differ by 1, the most that sRGB's encoding may round by. `what` names the texture.
fn check_probes(image: &mut ColorImage, probes: &[Probe], what: &str) {
    let pixels = image.read_back().expect("the image's pixels");
    // A refill reuses an image wide enough for the step with the most probes.
    assert!(
        !probes.is_empty() && pixels.len() >= probes.len() * 4,
        "{what}"
    );
    for (pixel, probe) in pixels.as_chunks::<4>().0.iter().zip(probes) {
        let close = (pixel.iter().zip(probe.expected)).all(|(&got, want)| got.abs_diff(want) <= 1);
        let Probe {
            level,
            uv,
            expected,
        } = probe;
        assert!(
            close,
            "{what}: level {level} at {uv:?} reads {pixel:?}, expected {expected:?}"
        );
    }
}

/// A texture a pixel across, in a free slot, that placed textures' slots show until they have
/// images of their own.
///
/// It is white once the first frame has written it ([`write_stand_in`]).
fn stand_in(device: &Arc<Device>, name: &str) -> Texture {
    let format = TextureFormat::Rgba8Srgb;
    Texture::new(device, 1, 1, format, false, name).expect("a texture")
}

/// Writes the stand-in white, in the first frame, before any pass samples a slot that shows it.
fn write_stand_in(frame: &mut Frame<'_>, stand_in: &mut Texture) {
    let written = frame.write_texture(stand_in, [0, 0], [1, 1], &[255; 4]);
    written.expect("a write");
}

fn stream_whole(frame: &mut Frame<'_>, texture: &mut Texture, pixels: &[u8]) {
    let copied = frame
        .stream_texture(texture, pixels, u64::MAX)
        .expect("a copy");
    assert_eq!(
        copied,
        pixels.len() as u64,
        "a budget past the pixels copies them at once"
    );
}

/// A graph with a pass for each of the frame's first `targets` targets, in order.
///
/// Each pass clears its target to `color` and draws whatever the frame draws there.
fn clearing(targets: usize, color: [f32; 4]) -> (Graph, Vec<PassId>) {
    let mut graph = Graph::default();
    let passes = (0..targets)
        .map(|target| {
            let image = graph.target(target);
            graph.render(label!("clear")).clear(image, color).add()
        })
        .collect();
    (graph, passes)
}

/// Clears two offscreen images in the same frames, each to a color of its own, then reads the
/// colors back.
///
/// It runs over more frames than are in flight.
fn clear_reads_back() {
    let device = device();
    let mut images = [
        ColorImage::new(&device, 64, 32, "clear test target 0").expect("an image"),
        ColorImage::new(&device, 64, 32, "clear test target 1").expect("an image"),
    ];
    let mut frames = Frames::new(&device).expect("frames");

    let srgb = [[64, 128, 192, 255], [200, 30, 90, 255]];
    let linear = |byte: u8| srgb_to_linear(f32::from(byte) / 255.0);
    let mut graph = Graph::default();
    let passes: Vec<PassId> = (0..)
        .zip(srgb)
        .map(|(target, srgb)| {
            let color = [linear(srgb[0]), linear(srgb[1]), linear(srgb[2]), 1.0];
            let image = graph.target(target);
            graph.render(label!("clear")).clear(image, color).add()
        })
        .collect();
    for _ in 0..3 {
        let mut frame = frames
            .begin(images.iter_mut().map(Target::Image), &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        // In the first two frames, the arena has no buffer yet.
        frame.upload(&[]).expect("an upload of nothing");
        for &pass in &passes {
            // A pass that draws nothing clears its target.
            drop(frame.render(pass));
        }
        frame.submit().expect("the frame's submission");
    }
    for (image, srgb) in images.iter_mut().zip(srgb) {
        let pixels = image.read_back().expect("the image's pixels");
        assert_eq!(pixels.len(), 64 * 32 * 4);
        for pixel in pixels.as_chunks::<4>().0 {
            let close = pixel
                .iter()
                .zip(srgb)
                .all(|(&got, want)| got.abs_diff(want) <= 1);
            assert!(close, "read back {pixel:?}, expected {srgb:?}");
        }
    }
}

/// The arenas' peak is the most a frame's uploads took, each upload from a multiple of 16 bytes.
///
/// A frame taking less leaves the peak as it is. The arenas hold at least the peak, in buffers of
/// at least 1 MiB, and keep them.
fn arenas_hold_more_than_a_frame_took() {
    let device = device();
    let mut image = ColorImage::new(&device, 8, 8, "arena test target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    assert_eq!(frames.arenas(), Arenas::default());
    let (graph, passes) = clearing(1, [0.0; 4]);
    for uploads in [&[100, 7][..], &[20]] {
        let mut frame = frames
            .begin([Target::Image(&mut image)], &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        for &len in uploads {
            frame.upload(&vec![1; len]).expect("an upload");
        }
        drop(frame.render(passes[0]));
        frame.submit().expect("the frame's submission");
    }
    let arenas = frames.arenas();
    assert_eq!(arenas.peak, 112 + 16);
    assert!(arenas.held >= 2 << 20, "{arenas:?}");
}

/// Clears an image, samples it from a pass into another, and reads it back.
///
/// It runs in more frames than are in flight. The read-back's barrier starts from the layout the
/// frames recorded. So validation reports sampling that didn't change the image's layout, or
/// didn't record the change.
fn sampled_images_keep_their_layout() {
    let device = device();
    let mut image = ColorImage::new(&device, 16, 16, "sampled test target").expect("an image");
    let mut drawn = ColorImage::new(&device, 16, 16, "sampling test target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let mut graph = Graph::default();
    let (sampled, into) = (graph.target(0), graph.target(1));
    let red = [1.0, 0.0, 0.0, 1.0];
    let clear = graph.render(label!("clear")).clear(sampled, red).add();
    let sample = (graph.render(label!("sample")))
        .clear(into, [0.0; 4])
        .sample(sampled)
        .add();
    for _ in 0..3 {
        let targets = [Target::Image(&mut image), Target::Image(&mut drawn)];
        let mut frame = frames
            .begin(targets, &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        drop(frame.render(clear));
        let pass = frame
            .render(sample)
            .expect("an offscreen image is always there");
        // The same slot in any frame that samples it.
        assert_eq!(pass.sampled(sampled), pass.sampled(sampled));
        drop(pass);
        frame.submit().expect("the frame's submission");
    }
    let pixels = image.read_back().expect("the image's pixels");
    for pixel in pixels.as_chunks::<4>().0 {
        assert_eq!(*pixel, [255, 0, 0, 255]);
    }
}

/// Compute passes write a cube's two levels, and a render pass samples them by direction.
///
/// - A compute pass writes each face of the cube's first level, and another halves it into the
///   second.
/// - A render pass samples both levels of each face by direction.
/// - The next frame samples them again without declaring the cube. A frame may do that when the
///   cube's last use sampled it.
///
/// Synchronization validation sees the cube's layouts change in turn, but not the writes or the
/// sampling. A storage image's slot to sample through comes only once a frame has left it sampled.
/// An offscreen image written as storage is refused.
fn compute_passes_write_cubes_that_passes_sample() {
    let device = device();
    let spirv = spirv(
        "cube",
        &[
            ("fill_main", "compute"),
            ("halve_main", "compute"),
            ("vertex_main", "vertex"),
            ("fragment_main", "fragment"),
        ],
    );
    let fill = ComputePipeline::new(&device, "fill cube", &spirv, c"fill_main").expect("fill");
    let halve = ComputePipeline::new(&device, "halve cube", &spirv, c"halve_main").expect("halve");
    let (format, blend) = (ColorImage::FORMAT, Blend::Opaque);
    let desc = GraphicsDesc::new("sample cube", &spirv, c"fragment_main", format, blend);
    let draw = Pipeline::graphics(&device, &desc).expect("a pipeline");
    let mut cube = StorageImage::new(&device, [4, 4], 2, true, "test cube").expect("a cube");
    assert_eq!(cube.sampled(), None, "nothing has written it");
    // A pixel for each level of each face, in Vulkan's order of faces.
    let mut image = ColorImage::new(&device, 12, 1, "cube samples").expect("an image");
    let directions: [[f32; 3]; 6] = [
        [1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, -1.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.0, 0.0, -1.0],
    ];
    // In the order `cube.slang` takes them: the cube's slot, the sampler's, the level and the
    // direction.
    let sample = |pass: &mut Pass<'_, '_>, index: u32| {
        pass.set_pipeline(&draw);
        let probes = (0..2u32)
            .flat_map(|level| (directions.iter()).map(move |&direction| (level, direction)));
        for (x, (level, [dx, dy, dz])) in (0..).zip(probes) {
            pass.set_viewport([x, 0], [1, 1]);
            let level = (level as f32).to_bits();
            let words = [
                index,
                Sampler::NearestClamp.index(),
                0,
                level,
                dx.to_bits(),
                dy.to_bits(),
                dz.to_bits(),
                0,
            ];
            pass.push_constants(&words.map(u32::to_ne_bytes).concat());
            pass.draw(3, 1);
        }
    };
    let mut frames = Frames::new(&device).expect("frames");
    let mut graph = Graph::default();
    let (color, written) = (graph.target(0), graph.target(1));
    let filled = graph.compute(label!("fill")).write(written).add();
    let halved = graph.compute(label!("halve")).write(written).add();
    let drawn = (graph.render(label!("draw")))
        .clear(color, [0.0; 4])
        .sample(written)
        .add();
    let targets = [Target::Image(&mut image), Target::Storage(&mut cube)];
    let mut frame = frames
        .begin(targets, &graph)
        .expect("a frame")
        .expect("an offscreen image can always be rendered into");
    // In the order `cube.slang` takes them: the level's slot, the next's when halving, and its
    // side.
    let mut pass = frame.compute(filled);
    pass.set_pipeline(&fill);
    let words = [pass.storage(written, 0), 0, 4, 0, 0, 0, 0, 0];
    pass.push_constants(&words.map(u32::to_ne_bytes).concat());
    pass.dispatch([1, 1, 6]);
    drop(pass);
    let mut pass = frame.compute(halved);
    pass.set_pipeline(&halve);
    let (above, below) = (pass.storage(written, 0), pass.storage(written, 1));
    let words = [above, below, 2, 0, 0, 0, 0, 0];
    pass.push_constants(&words.map(u32::to_ne_bytes).concat());
    pass.dispatch([1, 1, 6]);
    drop(pass);
    let mut pass = frame
        .render(drawn)
        .expect("an offscreen image is always there");
    let index = pass.sampled(written);
    sample(&mut pass, index);
    drop(pass);
    frame.submit().expect("the frame's submission");
    assert_eq!(cube.sampled(), Some(index), "sampled last");
    // Each face's color in its first level, then halved in its second, sRGB-encoded.
    let expected: Vec<[u8; 4]> = (0..2)
        .flat_map(|level| {
            (0..6u32).map(move |face| {
                let on = if level == 0 { 255 } else { 188 };
                let bit = |shift: u32| if face >> shift & 1 == 1 { on } else { 0 };
                [bit(0), bit(1), bit(2), 255]
            })
        })
        .collect();
    let close = |pixels: &[u8]| {
        (pixels.as_chunks::<4>().0.iter().zip(&expected)).all(|(got, want)| {
            got.iter()
                .zip(want)
                .all(|(&got, &want)| got.abs_diff(want) <= 1)
        })
    };
    let pixels = image.read_back().expect("the image's pixels");
    assert!(close(&pixels), "{pixels:?}, not {expected:?}");

    let mut graph = Graph::default();
    let color = graph.target(0);
    let drawn = graph.render(label!("draw")).clear(color, [0.0; 4]).add();
    let mut frame = frames
        .begin([Target::Image(&mut image)], &graph)
        .expect("a frame")
        .expect("an offscreen image can always be rendered into");
    let mut pass = frame
        .render(drawn)
        .expect("an offscreen image is always there");
    sample(&mut pass, index);
    drop(pass);
    frame.submit().expect("the frame's submission");
    let pixels = image.read_back().expect("the image's pixels");
    assert!(close(&pixels), "{pixels:?}, not {expected:?}");

    let mut graph = Graph::default();
    let color = graph.target(0);
    let _ = graph.compute(label!("misused")).write(color).add();
    let refused = panics(|| {
        let _ = frames.begin([Target::Image(&mut image)], &graph);
    });
    assert!(refused.contains("no pass writes as storage"), "{refused}");
}

/// A compute pass writes each slice of a volume its index, and a render pass samples the volume
/// between its slices.
///
/// The samples, by depth: slice 2's middle reads 2; halfway between slices 2 and 3 reads 2.5;
/// past either end reads the end slice, clamped. A volume past the device's most is refused.
fn a_volume_samples_between_its_slices() {
    let device = device();
    let spirv = spirv(
        "volume",
        &[
            ("fill_main", "compute"),
            ("vertex_main", "vertex"),
            ("fragment_main", "fragment"),
        ],
    );
    let fill = ComputePipeline::new(&device, "fill volume", &spirv, c"fill_main").expect("fill");
    let (format, blend) = (ColorImage::FORMAT, Blend::Opaque);
    let desc = GraphicsDesc::new("sample volume", &spirv, c"fragment_main", format, blend);
    let draw = Pipeline::graphics(&device, &desc).expect("a pipeline");
    // `SLICES` in `volume.slang`.
    let slices = 8;
    let mut volume =
        StorageImage::volume(&device, [2, 2, slices], "test volume").expect("a volume");
    assert_eq!((volume.size(), volume.depth()), ([2, 2], slices));
    // Each probe's depth, 0 to 1, and the slice it reads.
    let probes = [(2.5 / 8.0, 2.0), (3.0 / 8.0, 2.5), (0.0, 0.0), (1.0, 7.0)];
    let mut image =
        ColorImage::new(&device, probes.len() as u32, 1, "volume samples").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let mut graph = Graph::default();
    let (color, written) = (graph.target(0), graph.target(1));
    let filled = graph.compute(label!("fill")).overwrite(written).add();
    let drawn = (graph.render(label!("draw")))
        .clear(color, [0.0; 4])
        .sample(written)
        .add();
    let targets = [Target::Image(&mut image), Target::Storage(&mut volume)];
    let mut frame = frames
        .begin(targets, &graph)
        .expect("a frame")
        .expect("an offscreen image can always be rendered into");
    // In the order `volume.slang` takes them: the slot, the sampler's, two unused, then the size or
    // the point.
    let mut pass = frame.compute(filled);
    pass.set_pipeline(&fill);
    let [across, down, deep] = [2.0f32, 2.0, slices as f32].map(f32::to_bits);
    let words = [pass.storage(written, 0), 0, 0, 0, across, down, deep, 0];
    pass.push_constants(&words.map(u32::to_ne_bytes).concat());
    pass.dispatch([1, 1, slices / 4]);
    drop(pass);
    let mut pass = frame
        .render(drawn)
        .expect("an offscreen image is always there");
    pass.set_pipeline(&draw);
    let index = pass.sampled(written);
    for (x, &(depth, _)) in (0..).zip(&probes) {
        pass.set_viewport([x, 0], [1, 1]);
        let [x, y, z] = [0.5f32, 0.5, depth].map(f32::to_bits);
        let words = [index, Sampler::LinearClamp.index(), 0, 0, x, y, z, 0];
        pass.push_constants(&words.map(u32::to_ne_bytes).concat());
        pass.draw(3, 1);
    }
    drop(pass);
    frame.submit().expect("the frame's submission");
    let pixels = image.read_back().expect("the image's pixels");
    let read: Vec<f32> = (pixels.as_chunks::<4>().0.iter())
        .map(|pixel| srgb_to_linear(f32::from(pixel[0]) / 255.0) * slices as f32)
        .collect();
    let expected = probes.map(|(_, slice)| slice);
    let near = (read.iter().zip(&expected)).all(|(read, slice)| (read - slice).abs() < 0.05);
    assert!(near, "slices {read:?}, not {expected:?}");

    let refused = panics(|| {
        let _ = StorageImage::volume(&device, [1, 1, 1 << 20], "too deep");
    });
    assert!(refused.contains("\"too deep\" is 1x1x1048576"), "{refused}");
}

/// A compute pass writes graph buffers that a render pass draws by.
///
/// - The compute pass writes two indirect draw commands into a graph buffer, the instances' colors
///   into another, and two counts into a third. It writes the second count by an atomic add.
/// - The render pass draws by the commands. The first command draws two instances from the second,
///   and the other draws none. Each instance covers its own pixel in the color it reads.
/// - The counts and colors come back by their buffers' names as the frame two later begins.
///
/// It runs three frames, whose writes wait for the frame before's draws and copies.
/// Synchronization validation can't check that, because it doesn't see what shaders write.
fn compute_passes_write_buffers_that_draws_take_commands_from() {
    let device = device();
    let spirv = spirv(
        "indirect",
        &[
            ("write_main", "compute"),
            ("vertex_main", "vertex"),
            ("fragment_main", "fragment"),
        ],
    );
    let write = ComputePipeline::new(&device, "write commands", &spirv, c"write_main").expect("a");
    let (format, blend) = (ColorImage::FORMAT, Blend::Opaque);
    let desc = GraphicsDesc::new("draw by commands", &spirv, c"fragment_main", format, blend);
    let draw = Pipeline::graphics(&device, &desc).expect("a pipeline");
    let mut image = ColorImage::new(&device, 2, 1, "indirect draws").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let mut graph = Graph::default();
    let color = graph.target(0);
    let (commands, colors, counts) = (
        graph.buffer("test commands", 40),
        graph.buffer("test colors", 48),
        graph.buffer("test counts", 8),
    );
    let written = (graph.compute(label!("write")))
        .write_buffer(commands)
        .write_buffer(counts)
        .write_buffer(colors)
        .add();
    let read = graph.read_back(label!("read counts"), counts);
    let read_colors = graph.read_back(label!("read colors"), colors);
    let drawn = (graph.render(label!("draw")))
        .clear(color, [0.0; 4])
        .indirect(commands)
        .read_buffer(colors)
        .add();
    let mut reads = Vec::new();
    for _ in 0..3 {
        let mut frame = frames
            .begin([Target::Image(&mut image)], &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        let (number, counted) = frame.buffer_read("test counts");
        let colored = frame.buffer_read("test colors").1.to_vec();
        assert!(
            frame.buffer_read("test commands").1.is_empty(),
            "never read back"
        );
        reads.push((number, counted.to_vec(), colored));
        let indices = frame
            .upload(&[0u32, 1, 2].map(u32::to_ne_bytes).concat())
            .expect("indices");
        // Red, then green, the colors of the instances drawn.
        let shown = [1.0f32, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0];
        let source = frame
            .upload(&shown.map(f32::to_ne_bytes).concat())
            .expect("colors")
            .address();
        let mut pass = frame.compute(written);
        pass.set_pipeline(&write);
        let [to_commands, to_counts, to_colors] =
            [commands, counts, colors].map(|b| pass.address(b));
        let addresses = [to_commands, to_counts, to_colors, source];
        pass.push_constants(&addresses.map(u64::to_ne_bytes).concat());
        pass.dispatch([1, 1, 1]);
        drop(pass);
        frame.read_back(read).expect("a read back");
        frame.read_back(read_colors).expect("a read back");
        let mut pass = frame
            .render(drawn)
            .expect("an offscreen image is always there");
        pass.set_pipeline(&draw);
        let addresses = [0, 0, pass.address(colors)];
        pass.push_constants(&addresses.map(u64::to_ne_bytes).concat());
        // Both commands, in one call.
        pass.draw_indexed_indirect(indices, commands, 0, 2);
        drop(pass);
        frame.submit().expect("the frame's submission");
    }
    let counted = [2u32, 7].map(u32::to_ne_bytes).concat();
    // Blue, which no command draws, then red and green.
    let colored = [
        0.0f32, 0.0, 1.0, 1.0, 1.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0,
    ]
    .map(f32::to_ne_bytes)
    .concat();
    let none = || (0, Vec::new(), Vec::new());
    assert_eq!(reads, [none(), none(), (1, counted, colored)]);
    let pixels = image.read_back().expect("the image's pixels");
    assert_eq!(pixels, [255, 0, 0, 255, 0, 255, 0, 255], "red, then green");

    // What no pass wrote isn't read or read back. A command past its buffer isn't drawn.
    let refused = panics(|| {
        let mut graph = Graph::default();
        let unwritten = graph.buffer("unwritten", 4);
        let _ = graph.compute(label!("read")).read_buffer(unwritten).add();
    });
    assert!(
        refused.contains("before any pass of the frame writes it"),
        "{refused}"
    );
    let refused = panics(|| {
        let mut graph = Graph::default();
        let large = graph.buffer("large", gg_gpu::MAX_BUFFER_READ + 4);
        let _ = graph.compute(label!("write")).write_buffer(large).add();
        let _ = graph.read_back(label!("read"), large);
    });
    assert!(refused.contains("reads back"), "{refused}");
    let refused = panics(|| {
        let mut graph = Graph::default();
        let small = graph.buffer("small", 4);
        let _ = graph.compute(label!("write")).write_buffer(small).add();
        for _ in 0..=gg_gpu::MAX_BUFFER_READS {
            let _ = graph.read_back(label!("read"), small);
        }
    });
    assert!(refused.contains("at most"), "{refused}");
    let refused = tries(|| {
        let mut frame = frames
            .begin([Target::Image(&mut image)], &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        let indices = frame
            .upload(&[0u32, 1, 2].map(u32::to_ne_bytes).concat())
            .expect("indices");
        drop(frame.compute(written));
        frame.read_back(read).expect("a read back");
        frame.read_back(read_colors).expect("a read back");
        let mut pass = frame
            .render(drawn)
            .expect("an offscreen image is always there");
        pass.set_pipeline(&draw);
        pass.draw_indexed_indirect(indices, commands, 24, 1);
    });
    let refused = refused.expect_err("a command past its buffer's end");
    assert!(refused.contains("within their buffer"), "{refused}");

    // Nor does a pass write a buffer that it was added only reading, which nothing else would tell.
    let mut graph = Graph::default();
    let buffers = [
        ("test commands", 40),
        ("test counts", 8),
        ("test colors", 48),
    ];
    let [commands, counts, colors] = buffers.map(|(name, size)| graph.buffer(name, size));
    let written = graph.compute(label!("write")).write_buffer(counts).add();
    let read = (graph.compute(label!("write past what it says")))
        .write_buffer(commands)
        .write_buffer(colors)
        .read_buffer(counts)
        .add();
    let refused = tries(|| {
        let mut frame = frames
            .begin([Target::Image(&mut image)], &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        drop(frame.compute(written));
        let mut pass = frame.compute(read);
        pass.set_pipeline(&write);
        let [commands, counts, colors] = [commands, counts, colors].map(|b| pass.address(b));
        let addresses = [commands, counts, colors, colors];
        pass.push_constants(&addresses.map(u64::to_ne_bytes).concat());
    });
    let refused = refused.expect_err("a write that no pass declared");
    assert!(
        refused.contains(r#"writes buffer "test counts""#),
        "{refused}"
    );
}

/// A graph buffer holds zeros where no frame has written.
///
/// That holds even in memory that dropped buffers held and wrote over. The frames fill each buffer
/// they make before its first use.
fn graph_buffers_hold_zeros_where_nothing_wrote() {
    let device = device();
    let spirv = spirv("indirect", &[("write_main", "compute")]);
    let write = ComputePipeline::new(&device, "write commands", &spirv, c"write_main").expect("a");
    let mut image = ColorImage::new(&device, 1, 1, "zeros").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    // Each buffer is the size of the buffer read back.
    let mut dirtied = Graph::default();
    let dirt = ["test dirt 0", "test dirt 1", "test dirt 2"].map(|name| dirtied.buffer(name, 48));
    let dirty = (dirtied.compute(label!("dirty")))
        .write_buffer(dirt[0])
        .write_buffer(dirt[1])
        .write_buffer(dirt[2])
        .add();
    let (idle, cleared) = clearing(1, [0.0; 4]);
    let mut fresh = Graph::default();
    let zeros = fresh.buffer("test zeros", 48);
    let unwritten = (fresh.compute(label!("write nothing")))
        .write_buffer(zeros)
        .add();
    let read = fresh.read_back(label!("read zeros"), zeros);
    let mut read_last = Vec::new();
    // Dirt first, then enough frames for its buffers to be freed, then three frames for the read
    // to come back.
    for i in 0..8 {
        let graph = match i {
            0 => &dirtied,
            1..5 => &idle,
            _ => &fresh,
        };
        let mut frame = frames
            .begin([Target::Image(&mut image)], graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        read_last = frame.buffer_read("test zeros").1.to_vec();
        match i {
            0 => {
                let source = frame
                    .upload(&[1.0f32; 8].map(f32::to_ne_bytes).concat())
                    .expect("colors")
                    .address();
                let mut pass = frame.compute(dirty);
                pass.set_pipeline(&write);
                let [commands, counts, colors] = dirt.map(|buffer| pass.address(buffer));
                let addresses = [commands, counts, colors, source];
                pass.push_constants(&addresses.map(u64::to_ne_bytes).concat());
                pass.dispatch([1, 1, 1]);
            }
            1..5 => drop(frame.render(cleared[0])),
            _ => {
                drop(frame.compute(unwritten));
                frame.read_back(read).expect("a read back");
            }
        }
        frame.submit().expect("the frame's submission");
    }
    assert_eq!(read_last, [0; 48]);
}

/// Rays from a compute shader (`tests/shaders/trace.slang`) find a BLAS of a quad through a TLAS.
///
/// The quad is packed like models pack it, and read in place. The TLAS has two instances, one
/// hidden by its mask. The TLAS is rebuilt every frame, and the shown instance moves from the
/// second frame on. Each frame's hits come back two frames later. It runs under synchronization
/// validation.
fn rays_find_a_blas_of_packed_vertices() {
    const RAYS: usize = 8;
    let device = device();
    if !device.ray_query() {
        harness::skip(format!("{} has no ray queries", device.name()));
        return;
    }
    let spirv = spirv("trace", &[("trace_main", "compute")]);
    let trace = ComputePipeline::new(&device, "trace", &spirv, c"trace_main").expect("a pipeline");
    let mut image = ColorImage::new(&device, 1, 1, "trace target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let mut graph = Graph::default();
    let hits = graph.buffer("test hits", RAYS as u64 * 24);
    let traced = graph.compute(label!("trace")).write_buffer(hits).add();
    let read = graph.read_back(label!("read hits"), hits);

    // Vertices of 24 bytes, like models' are: a position's counts, then the bitangent's sign, then
    // bytes builds don't read. Builds ignore the sign too. One vertex before the quad's four isn't
    // the quad's.
    let vertex = |x: u16, y: u16, sign: u16| {
        let mut vertex = [0xff; 24];
        vertex[..8].copy_from_slice(bytemuck::cast_slice(&[x, y, 0, sign]));
        vertex
    };
    let full = u16::MAX;
    let vertices = [
        vertex(7, 7, 7),
        vertex(0, 0, 0),
        vertex(full, 0, full),
        vertex(full, full, 0),
        vertex(0, full, full),
    ]
    .concat();
    // Three indices before the quad's, which aren't the quad's.
    let indices: &[u32] = &[9, 9, 9, 0, 1, 2, 0, 2, 3];
    let indices: &[u8] = bytemuck::cast_slice(indices);
    let buffer =
        |bytes: usize, name| GpuBuffer::new(&device, bytes as u64, name).expect("a buffer");
    let mut vertex_buffer = buffer(vertices.len(), "test quad vertices");
    let mut index_buffer = buffer(indices.len(), "test quad indices");
    let mut instances = buffer(2 * size_of::<TlasInstance>(), "test instances");
    let mut tlas = Tlas::new(&device, "test TLAS").expect("a TLAS");
    assert_eq!(tlas.address(), 0, "no build, no address");
    let mut blas = None;
    // The shown instance, custom index 5, is at `shown`. The hidden one, 6, is at x = 10. Each
    // maps the quad's counts, 0 to 1, to -1 to 1 across and down, at z = 2, then moves the quad to
    // its place.
    let placed = |shown: [f32; 3], blas: u64| {
        let at = |[x, y, z]: [f32; 3], index: u32, mask: u32| TlasInstance {
            transform: [
                [2.0, 0.0, 0.0, x - 1.0],
                [0.0, 2.0, 0.0, y - 1.0],
                [0.0, 0.0, 2.0, z + 2.0],
            ],
            index_and_mask: index | mask << 24,
            offset_and_flags: 0,
            blas,
        };
        [at(shown, 5, 0xff), at([10.0, 0.0, -7.0], 6, 0)]
    };
    let mut found = Vec::new();
    for i in 0..4 {
        let mut frame = frames
            .begin([Target::Image(&mut image)], &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        let (number, bytes) = frame.buffer_read("test hits");
        if number > 0 {
            found.push(bytes.to_vec());
        }
        if i == 0 {
            frame
                .write_buffer(&mut vertex_buffer, 0, &vertices)
                .expect("vertices");
            frame
                .write_buffer(&mut index_buffer, 0, indices)
                .expect("indices");
            let quad = Triangles {
                vertices: &vertex_buffer,
                first_vertex: 24,
                vertex_stride: 24,
                vertex_count: 4,
                indices: &index_buffer,
                first_index: 12,
                triangles: 2,
                opaque: true,
            };
            blas = Some(frame.build_blas(&quad, "test quad").expect("a BLAS"));
        }
        let blas = blas.as_ref().expect("built in the first frame").address();
        // At z = -5, then moved half across and one farther.
        let shown = if i == 0 {
            [0.0, 0.0, -7.0]
        } else {
            [0.5, 0.0, -8.0]
        };
        let placed = placed(shown, blas);
        let placed: &[u8] = bytemuck::cast_slice(&placed);
        frame
            .write_buffer(&mut instances, 0, placed)
            .expect("instances");
        frame
            .build_tlas(&mut tlas, &instances, 0, 2)
            .expect("a TLAS");
        assert_ne!(tlas.address(), 0, "built");
        {
            let mut pass = frame.compute(traced);
            pass.set_pipeline(&trace);
            let addresses = [tlas.address(), pass.address(hits)];
            pass.push_constants(&addresses.map(u64::to_ne_bytes).concat());
            pass.dispatch([1, 1, 1]);
        }
        frame.read_back(read).expect("a read back");
        frame.submit().expect("the frame's submission");
    }

    // Each ray's custom index, triangle, distance and second and third corners' weights; `None`
    // for a miss. Below the diagonal, a point (x, y) of the quad is in its first triangle,
    // (-1, -1), (1, -1), (1, 1), with weights ((x - y) / 2, (y + 1) / 2). Above the diagonal, it
    // is in its second, (-1, -1), (1, 1), (-1, 1), with weights ((x + 1) / 2, (y - x) / 2).
    let hit = |primitive, t, u, v| Some((5, primitive, t, u, v));
    let expected: [[TraceHit; RAYS]; 2] = [
        [
            hit(0, 5.0, 0.5, 0.25),
            hit(1, 5.0, 0.375, 0.375),
            None,
            None,
            None,
            None,
            hit(1, 5.0, 0.05, 0.35),
            hit(1, 5.0, 0.6, 0.35),
        ],
        [
            hit(0, 6.0, 0.25, 0.25),
            hit(1, 6.0, 0.125, 0.625),
            hit(0, 6.0, 0.375, 0.5),
            None,
            None,
            None,
            None,
            hit(1, 6.0, 0.35, 0.6),
        ],
    ];
    assert_eq!(found.len(), 2, "two frames' hits read back");
    for (frame, (bytes, expected)) in found.iter().zip(&expected).enumerate() {
        check_trace_hits(&format!("frame {frame}"), bytes, expected);
    }

    drop((frames, image, trace, tlas, blas, instances, index_buffer));
    drop((vertex_buffer, device));
}

/// A ray's expected hit from `tests/shaders/trace.slang`: custom index, triangle, distance, u, v.
type TraceHit = Option<(u32, u32, f32, f32, f32)>;

/// Checks 8 rays read back from `tests/shaders/trace.slang` against `expected`.
fn check_trace_hits(label: &str, bytes: &[u8], expected: &[TraceHit; 8]) {
    let near = |a: f32, b: f32| (a - b).abs() < 1e-4;
    let hits: &[[u32; 6]] = bytemuck::cast_slice(bytes);
    assert_eq!(hits.len(), expected.len(), "{label}: one result per ray");
    for (ray, (&words, expected)) in hits.iter().zip(expected).enumerate() {
        let [is_hit, index, primitive, t, u, v] = words;
        assert!(is_hit <= 1, "{label}: ray {ray} has hit flag {is_hit}");
        let [t, u, v] = [t, u, v].map(f32::from_bits);
        let found = (is_hit == 1).then_some((index, primitive, t, u, v));
        let matches = match (found, expected) {
            (None, None) => true,
            (Some((i, p, t, u, v)), Some((ei, ep, et, eu, ev))) => {
                i == *ei && p == *ep && near(t, *et) && near(u, *eu) && near(v, *ev)
            }
            _ => false,
        };
        assert!(
            matches,
            "{label}: ray {ray} found {found:?}, not {expected:?}"
        );
    }
}

/// Static BLASes built with `ALLOW_COMPACTION` report compacted sizes two frames later (whether
/// queried before passes or in a build pass) and trace the same triangles once compacted and the
/// uncompacted source is dropped. Under synchronization validation.
fn compacted_blases_trace_the_same_triangles() {
    const RAYS: usize = 8;
    let device = device();
    if !device.ray_query() {
        harness::skip(format!("{} has no ray queries", device.name()));
        return;
    }
    let spirv = spirv("trace", &[("trace_main", "compute")]);
    let trace = ComputePipeline::new(&device, "trace", &spirv, c"trace_main").expect("a pipeline");
    let mut image = ColorImage::new(&device, 1, 1, "compact target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");

    let mut building = Graph::default();
    let build_pass = building.build(label!("compact BLAS")).add();
    let mut tracing = Graph::default();
    let hits = tracing.buffer("test hits", RAYS as u64 * 24);
    let traced = tracing.compute(label!("trace")).write_buffer(hits).add();
    let read = tracing.read_back(label!("read hits"), hits);

    let full = u16::MAX;
    let vertices: Vec<u8> = [[0, 0], [full, 0], [full, full], [0, full]]
        .iter()
        .flat_map(|&[x, y]| {
            let mut vertex = [0xff; 24];
            vertex[..8].copy_from_slice(bytemuck::cast_slice(&[x, y, 0, 0]));
            vertex
        })
        .collect();
    let indices: &[u32] = &[0, 1, 2, 0, 2, 3];
    let indices_bytes: &[u8] = bytemuck::cast_slice(indices);
    let buffer =
        |bytes: usize, name| GpuBuffer::new(&device, bytes as u64, name).expect("a buffer");
    let mut vertex_buffer = buffer(vertices.len(), "compact quad vertices");
    let mut index_buffer = buffer(indices_bytes.len(), "compact quad indices");
    let mut instances = buffer(2 * size_of::<TlasInstance>(), "compact instances");
    let mut tlas = Tlas::new(&device, "compact TLAS").expect("a TLAS");
    let mut blas = None;
    let mut blas2 = None;
    let mut compacted = None;
    let mut found = Vec::new();

    for i in 0..6 {
        let graph = if i < 3 { &building } else { &tracing };
        let mut frame = frames
            .begin([Target::Image(&mut image)], graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        let (_, bytes) = frame.buffer_read("test hits");
        if !bytes.is_empty() {
            found.push(bytes.to_vec());
        }
        match i {
            0 => {
                assert!(frame.compacted_sizes().is_empty());
                frame
                    .write_buffer(&mut vertex_buffer, 0, &vertices)
                    .expect("vertices");
                frame
                    .write_buffer(&mut index_buffer, 0, indices_bytes)
                    .expect("indices");
                let quad = Triangles {
                    vertices: &vertex_buffer,
                    first_vertex: 0,
                    vertex_stride: 24,
                    vertex_count: 4,
                    indices: &index_buffer,
                    first_index: 0,
                    triangles: 2,
                    opaque: true,
                };
                let b0 = frame.build_blas(&quad, "uncompacted quad").expect("a BLAS");
                assert!(b0.size() > 0);
                assert!(
                    frame
                        .query_compacted_size(&b0, 0xCAFE)
                        .expect("frame compaction query")
                );
                let b1 = frame.build_blas(&quad, "second quad").expect("a BLAS");
                assert!(b1.size() > 0);
                let mut build = frame.build(build_pass);
                assert!(
                    build
                        .query_compacted_size(&b1, 0xBEEF)
                        .expect("build compaction query")
                );
                drop(build);
                blas = Some(b0);
                blas2 = Some(b1);
            }
            1 => {
                assert!(frame.compacted_sizes().is_empty());
                drop(frame.build(build_pass));
            }
            2 => {
                let sizes = frame.compacted_sizes().to_vec();
                assert_eq!(sizes.len(), 2, "both queries returned two frames later");
                assert_eq!(sizes[0].0, 0xCAFE);
                assert_eq!(sizes[1].0, 0xBEEF);
                let src = blas.as_ref().expect("built in frame 0");
                let src2 = blas2.as_ref().expect("built in frame 0");
                let compacted_size = sizes[0].1;
                assert!(
                    compacted_size > 0 && compacted_size <= src.size(),
                    "compacted size {compacted_size} within original {}",
                    src.size()
                );
                assert!(
                    sizes[1].1 > 0 && sizes[1].1 <= src2.size(),
                    "second compacted size {} within original {}",
                    sizes[1].1,
                    src2.size()
                );
                let mut build = frame.build(build_pass);
                let c = build
                    .compact_blas(src, compacted_size, "compacted quad")
                    .expect("compacted BLAS");
                assert_eq!(c.size(), compacted_size);
                assert_ne!(c.address(), 0);
                drop(build);
                compacted = Some(c);
                // Drop the uncompacted sources to verify the compacted BLAS stands on its own.
                blas = None;
                blas2 = None;
            }
            _ => {
                assert!(
                    frame.compacted_sizes().is_empty(),
                    "no compaction queries were submitted two frames earlier"
                );
                let addr = compacted.as_ref().expect("compacted in frame 2").address();
                let placed = [
                    TlasInstance {
                        transform: [
                            [2.0, 0.0, 0.0, -1.0],
                            [0.0, 2.0, 0.0, -1.0],
                            [0.0, 0.0, 2.0, -5.0],
                        ],
                        index_and_mask: 5 | 0xff << 24,
                        offset_and_flags: 0,
                        blas: addr,
                    },
                    TlasInstance {
                        transform: [
                            [2.0, 0.0, 0.0, 9.0],
                            [0.0, 2.0, 0.0, -1.0],
                            [0.0, 0.0, 2.0, -5.0],
                        ],
                        index_and_mask: 6,
                        offset_and_flags: 0,
                        blas: addr,
                    },
                ];
                frame
                    .write_buffer(&mut instances, 0, bytemuck::cast_slice(&placed))
                    .expect("instances");
                frame
                    .build_tlas(&mut tlas, &instances, 0, 2)
                    .expect("a TLAS");
                {
                    let mut pass = frame.compute(traced);
                    pass.set_pipeline(&trace);
                    let addresses = [tlas.address(), pass.address(hits)];
                    pass.push_constants(&addresses.map(u64::to_ne_bytes).concat());
                    pass.dispatch([1, 1, 1]);
                }
                frame.read_back(read).expect("a read back");
            }
        }
        frame.submit().expect("the frame's submission");
    }

    assert_eq!(found.len(), 1, "one tracing frame's hits read back");
    let hit = |primitive, t, u, v| Some((5, primitive, t, u, v));
    let expected = [
        hit(0, 5.0, 0.5, 0.25),
        hit(1, 5.0, 0.375, 0.375),
        None,
        None,
        None,
        None,
        hit(1, 5.0, 0.05, 0.35),
        hit(1, 5.0, 0.6, 0.35),
    ];
    check_trace_hits("compacted BLAS", &found[0], &expected);

    // Querying an already-compacted BLAS is refused.
    let empty = Graph::default();
    let refused = tries(|| {
        let mut frame = frames
            .begin([Target::Image(&mut image)], &empty)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        let _ = frame.query_compacted_size(compacted.as_ref().expect("compacted"), 1);
    });
    let refused = refused.expect_err("already compacted");
    assert!(refused.contains("compaction allowed"), "{refused}");

    drop((frames, image, trace, tlas, compacted, instances));
    drop((index_buffer, vertex_buffer, device));
}

/// TLAS updates refit moved instances in place (both before passes and inside build passes) and
/// transparently fall back to a full build on first build or when the instance count changes.
/// Under synchronization validation.
fn tlas_updates_refit_moved_instances_and_fall_back_on_count_change() {
    const RAYS: usize = 8;
    let device = device();
    if !device.ray_query() {
        harness::skip(format!("{} has no ray queries", device.name()));
        return;
    }
    let spirv = spirv("trace", &[("trace_main", "compute")]);
    let trace = ComputePipeline::new(&device, "trace", &spirv, c"trace_main").expect("a pipeline");
    let mut image = ColorImage::new(&device, 1, 1, "tlas update target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");

    let mut graph = Graph::default();
    let hits = graph.buffer("test hits", RAYS as u64 * 24);
    let build_pass = graph.build(label!("update TLAS")).add();
    let traced = graph.compute(label!("trace")).write_buffer(hits).add();
    let read = graph.read_back(label!("read hits"), hits);

    let full = u16::MAX;
    let vertices: Vec<u8> = [[0, 0], [full, 0], [full, full], [0, full]]
        .iter()
        .flat_map(|&[x, y]| {
            let mut vertex = [0xff; 24];
            vertex[..8].copy_from_slice(bytemuck::cast_slice(&[x, y, 0, 0]));
            vertex
        })
        .collect();
    let indices: &[u32] = &[0, 1, 2, 0, 2, 3];
    let indices_bytes: &[u8] = bytemuck::cast_slice(indices);
    let buffer =
        |bytes: usize, name| GpuBuffer::new(&device, bytes as u64, name).expect("a buffer");
    let mut vertex_buffer = buffer(vertices.len(), "tlas update vertices");
    let mut index_buffer = buffer(indices_bytes.len(), "tlas update indices");
    let mut instances = buffer(2 * size_of::<TlasInstance>(), "tlas update instances");
    let mut tlas = Tlas::new(&device, "updated TLAS").expect("a TLAS");
    let mut blas = None;
    let mut addr0 = 0;

    let placed = |[x, y, z]: [f32; 3], blas_addr: u64| {
        let at = |[px, py, pz]: [f32; 3], index: u32, mask: u32| TlasInstance {
            transform: [
                [2.0, 0.0, 0.0, px - 1.0],
                [0.0, 2.0, 0.0, py - 1.0],
                [0.0, 0.0, 2.0, pz + 2.0],
            ],
            index_and_mask: index | mask << 24,
            offset_and_flags: 0,
            blas: blas_addr,
        };
        [at([x, y, z], 5, 0xff), at([10.0, 0.0, -7.0], 6, 0)]
    };

    let pos0 = [0.0, 0.0, -7.0];
    let pos1 = [0.5, 0.0, -8.0];
    let mut found = Vec::new();
    for i in 0..6 {
        let mut frame = frames
            .begin([Target::Image(&mut image)], &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        let (_, bytes) = frame.buffer_read("test hits");
        if !bytes.is_empty() {
            found.push(bytes.to_vec());
        }
        if i == 0 {
            frame
                .write_buffer(&mut vertex_buffer, 0, &vertices)
                .expect("vertices");
            frame
                .write_buffer(&mut index_buffer, 0, indices_bytes)
                .expect("indices");
            let quad = Triangles {
                vertices: &vertex_buffer,
                first_vertex: 0,
                vertex_stride: 24,
                vertex_count: 4,
                indices: &index_buffer,
                first_index: 0,
                triangles: 2,
                opaque: true,
            };
            blas = Some(frame.build_blas(&quad, "tlas update quad").expect("a BLAS"));
        }
        let blas_addr = blas.as_ref().expect("built in frame 0").address();
        let (pos, count) = match i {
            0 | 2 => (pos0, 2),
            1 => (pos1, 2),
            _ => (pos1, 1),
        };
        let rows = placed(pos, blas_addr);
        frame
            .write_buffer(&mut instances, 0, bytemuck::cast_slice(&rows))
            .expect("instances");
        match i {
            0 => {
                // First call falls back from update to full build.
                frame
                    .update_tlas(&mut tlas, &instances, 0, count)
                    .expect("initial fallback TLAS build");
                addr0 = tlas.address();
                assert_ne!(addr0, 0);
                drop(frame.build(build_pass));
            }
            1 => {
                // In-place refit before passes keeps the TLAS address.
                frame
                    .update_tlas(&mut tlas, &instances, 0, count)
                    .expect("frame TLAS update");
                assert_eq!(tlas.address(), addr0);
                drop(frame.build(build_pass));
            }
            2 => {
                // In-place refit inside a build pass keeps the TLAS address.
                let mut build = frame.build(build_pass);
                build
                    .update_tlas(&mut tlas, &instances, 0, count)
                    .expect("build pass TLAS update");
                assert_eq!(tlas.address(), addr0);
            }
            3 => {
                // Count changed (2 -> 1): transparently falls back to a full build.
                let mut build = frame.build(build_pass);
                build
                    .update_tlas(&mut tlas, &instances, 0, count)
                    .expect("count-change fallback TLAS build");
            }
            4 => {
                let mut build = frame.build(build_pass);
                build
                    .build_tlas(&mut tlas, &instances, 0, count)
                    .expect("build pass TLAS build");
            }
            _ => {
                let mut build = frame.build(build_pass);
                build
                    .update_tlas(&mut tlas, &instances, 0, count)
                    .expect("build pass TLAS update at count 1");
            }
        }
        {
            let mut pass = frame.compute(traced);
            pass.set_pipeline(&trace);
            let addresses = [tlas.address(), pass.address(hits)];
            pass.push_constants(&addresses.map(u64::to_ne_bytes).concat());
            pass.dispatch([1, 1, 1]);
        }
        frame.read_back(read).expect("a read back");
        frame.submit().expect("the frame's submission");
    }

    assert_eq!(found.len(), 4, "four frames' hits read back");
    let hit = |primitive, t, u, v| Some((5, primitive, t, u, v));
    let expected_pos0 = [
        hit(0, 5.0, 0.5, 0.25),
        hit(1, 5.0, 0.375, 0.375),
        None,
        None,
        None,
        None,
        hit(1, 5.0, 0.05, 0.35),
        hit(1, 5.0, 0.6, 0.35),
    ];
    let expected_pos1 = [
        hit(0, 6.0, 0.25, 0.25),
        hit(1, 6.0, 0.125, 0.625),
        hit(0, 6.0, 0.375, 0.5),
        None,
        None,
        None,
        None,
        hit(1, 6.0, 0.35, 0.6),
    ];
    check_trace_hits("initial fallback TLAS build", &found[0], &expected_pos0);
    check_trace_hits("Frame::update_tlas refit", &found[1], &expected_pos1);
    check_trace_hits("Build::update_tlas refit", &found[2], &expected_pos0);
    check_trace_hits(
        "Build::update_tlas count-change fallback",
        &found[3],
        &expected_pos1,
    );

    drop((frames, image, trace, tlas, blas, instances, index_buffer));
    drop((vertex_buffer, device));
}

/// A [`DynamicBlas`] built, updated in place, and rebuilt in place from a graph buffer written by
/// a compute pass traces each pose in the same frame with a constant address.
///
/// Later frames also build another, twice in one pass, or update the first after a TLAS over it.
/// Synchronization validation sees a build wait for the last build of the same BLAS. It can't see
/// one wait for the vertices, the rays or the TLAS's reads. No micromaps are needed.
fn dynamic_blases_update_and_rebuild_from_graph_buffers() {
    const RAYS: usize = 8;
    let device = device();
    if !device.ray_query() {
        harness::skip(format!("{} has no ray queries", device.name()));
        return;
    }
    let copy_spirv = spirv("micromap", &[("copy_main", "compute")]);
    let copy = ComputePipeline::new(&device, "copy", &copy_spirv, c"copy_main").expect("copy");
    let trace_spirv = spirv("trace", &[("trace_main", "compute")]);
    let trace = ComputePipeline::new(&device, "trace", &trace_spirv, c"trace_main").expect("trace");
    let mut image = ColorImage::new(&device, 1, 1, "dynamic blas target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");

    let mut graph = Graph::default();
    let verts = graph.buffer("test dynamic vertices", 4 * 24);
    let hits = graph.buffer("test hits", RAYS as u64 * 24);
    let write_verts = graph
        .compute(label!("write dynamic vertices"))
        .write_buffer(verts)
        .add();
    let build_pass = graph
        .build(label!("build dynamic BLAS"))
        .read_buffer(verts)
        .add();
    let traced = graph.compute(label!("trace")).write_buffer(hits).add();
    let read = graph.read_back(label!("read hits"), hits);

    let full = u16::MAX;
    let quad_pose = |x0: u16, x1: u16, z: u16| -> Vec<u8> {
        [[x0, 0], [x1, 0], [x1, full], [x0, full]]
            .iter()
            .flat_map(|&[x, y]| {
                let mut vertex = [0u8; 24];
                vertex[..8].copy_from_slice(bytemuck::cast_slice(&[x, y, z, 0]));
                vertex
            })
            .collect()
    };
    // Transform maps UNORM [0, 1]^3 to world [-1, 1] x [-1, 1] x [-7, -5].
    // Pose A: full quad at z = -7.0 (t = 7.0).
    // Pose B: full quad at z = -5.0 (t = 5.0).
    // Pose C: x in [-0.2, 1.0] (26214 / 65535 = 0.4), z = -5.8 (39321 / 65535 = 0.6, t = 5.8).
    let pose_a = quad_pose(0, full, 0);
    let pose_b = quad_pose(0, full, full);
    let pose_c = quad_pose(26_214, full, 39_321);

    let indices: &[u32] = &[0, 1, 2, 0, 2, 3];
    let indices_bytes: &[u8] = bytemuck::cast_slice(indices);
    let mut index_buffer =
        GpuBuffer::new(&device, indices_bytes.len() as u64, "dynamic quad indices")
            .expect("a buffer");
    let mut instances = GpuBuffer::new(&device, size_of::<TlasInstance>() as u64, "dynamic tlas")
        .expect("a buffer");
    let mut tlas = Tlas::new(&device, "dynamic TLAS").expect("a TLAS");
    let mut dyn_blas: Option<DynamicBlas> = None;
    let mut other: Option<DynamicBlas> = None;
    let mut dyn_addr = 0;
    let mut found = Vec::new();

    for i in 0..6 {
        let mut frame = frames
            .begin([Target::Image(&mut image)], &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        let (_, bytes) = frame.buffer_read("test hits");
        if !bytes.is_empty() {
            found.push(bytes.to_vec());
        }
        if i == 0 {
            frame
                .write_buffer(&mut index_buffer, 0, indices_bytes)
                .expect("indices");
            let dummy = TlasInstance {
                transform: [
                    [2.0, 0.0, 0.0, -1.0],
                    [0.0, 2.0, 0.0, -1.0],
                    [0.0, 0.0, 2.0, -7.0],
                ],
                index_and_mask: 5 | 0xff << 24,
                offset_and_flags: 0,
                blas: 0,
            };
            frame
                .write_buffer(&mut instances, 0, bytemuck::bytes_of(&dummy))
                .expect("dummy instance");
        } else if i == 1 {
            let inst = TlasInstance {
                transform: [
                    [2.0, 0.0, 0.0, -1.0],
                    [0.0, 2.0, 0.0, -1.0],
                    [0.0, 0.0, 2.0, -7.0],
                ],
                index_and_mask: 5 | 0xff << 24,
                offset_and_flags: 0,
                blas: dyn_addr,
            };
            frame
                .write_buffer(&mut instances, 0, bytemuck::bytes_of(&inst))
                .expect("dynamic instance");
        }

        let pose = match i {
            0 | 1 => &pose_a,
            2 => &pose_b,
            _ => &pose_c,
        };
        {
            let mut pass = frame.compute(write_verts);
            pass.set_pipeline(&copy);
            let from = pass.upload(pose).expect("pose upload").address();
            let to = pass.address(verts);
            let words = (pose.len() / 4) as u32;
            let push = [0, from, to, 0, 0].map(u64::to_ne_bytes);
            pass.push_constants(&[&push.concat()[..], &words.to_ne_bytes()].concat());
            pass.dispatch([words.div_ceil(64), 1, 1]);
        }
        {
            let graph_tris = GraphTriangles {
                vertices: verts,
                first_vertex: 0,
                vertex_stride: 24,
                vertex_count: 4,
                indices: &index_buffer,
                first_index: 0,
                triangles: 2,
                opaque: true,
            };
            let mut build = frame.build(build_pass);
            match i {
                0 => {
                    let built = build
                        .build_dynamic_blas(graph_tris, "dynamic quad")
                        .expect("dynamic BLAS");
                    dyn_addr = built.address();
                    assert_ne!(dyn_addr, 0);
                    assert!(built.size() > 0);
                    assert_eq!(
                        (built.vertices(), built.triangles(), built.opaque()),
                        (4, 2, true)
                    );
                    dyn_blas = Some(built);
                    let built = build.build_dynamic_blas(graph_tris, "other dynamic quad");
                    other = Some(built.expect("another dynamic BLAS"));
                    build
                        .build_tlas(&mut tlas, &instances, 0, 0)
                        .expect("empty TLAS");
                }
                1 => {
                    // Trace Pose A as built by `build_dynamic_blas` without updating it first.
                    build
                        .build_tlas(&mut tlas, &instances, 0, 1)
                        .expect("TLAS over dynamic BLAS");
                }
                2 => {
                    let db = dyn_blas.as_mut().expect("built in frame 0");
                    build.update_dynamic_blas(db, graph_tris);
                    assert_eq!(db.address(), dyn_addr, "in-place update keeps address");
                    build
                        .update_tlas(&mut tlas, &instances, 0, 1)
                        .expect("TLAS update");
                }
                3 => {
                    let db = dyn_blas.as_mut().expect("built in frame 0");
                    let other = other.as_mut().expect("built in frame 0");
                    build.update_dynamic_blas(other, graph_tris);
                    build.rebuild_dynamic_blas(db, graph_tris);
                    assert_eq!(db.address(), dyn_addr, "in-place rebuild keeps address");
                    build.update_dynamic_blas(other, graph_tris);
                    build
                        .update_tlas(&mut tlas, &instances, 0, 1)
                        .expect("TLAS update");
                }
                _ => {
                    let db = dyn_blas.as_mut().expect("built in frame 0");
                    let other = other.as_mut().expect("built in frame 0");
                    build.update_dynamic_blas(other, graph_tris);
                    build
                        .update_tlas(&mut tlas, &instances, 0, 1)
                        .expect("TLAS update");
                    build.update_dynamic_blas(db, graph_tris);
                }
            }
        }
        {
            let mut pass = frame.compute(traced);
            pass.set_pipeline(&trace);
            let addresses = [tlas.address(), pass.address(hits)];
            pass.push_constants(&addresses.map(u64::to_ne_bytes).concat());
            pass.dispatch([1, 1, 1]);
        }
        frame.read_back(read).expect("a read back");
        frame.submit().expect("the frame's submission");
    }

    assert_eq!(found.len(), 4, "four frames' hits read back");
    let hit = |primitive, t, u, v| Some((5, primitive, t, u, v));
    let expected_empty = [None; RAYS];
    let expected_a = [
        hit(0, 7.0, 0.5, 0.25),
        hit(1, 7.0, 0.375, 0.375),
        None,
        None,
        None,
        None,
        hit(1, 7.0, 0.05, 0.35),
        hit(1, 7.0, 0.6, 0.35),
    ];
    let expected_b = [
        hit(0, 5.0, 0.5, 0.25),
        hit(1, 5.0, 0.375, 0.375),
        None,
        None,
        None,
        None,
        hit(1, 5.0, 0.05, 0.35),
        hit(1, 5.0, 0.6, 0.35),
    ];
    let expected_c = [
        hit(0, 5.8, 1.0 / 3.0, 0.25),
        None,
        None,
        None,
        None,
        None,
        None,
        hit(1, 5.8, 1.0 / 3.0, 0.95 - 1.0 / 3.0),
    ];
    check_trace_hits("empty TLAS", &found[0], &expected_empty);
    check_trace_hits("build_dynamic_blas Pose A", &found[1], &expected_a);
    check_trace_hits("update_dynamic_blas Pose B", &found[2], &expected_b);
    check_trace_hits("rebuild_dynamic_blas Pose C", &found[3], &expected_c);

    drop((frames, image, copy, trace, tlas, dyn_blas, other, instances));
    drop((index_buffer, device));
}

/// Rays find what opacity micromaps say of a BLAS's two triangles, built over them in a build pass
/// from states a pass wrote, at subdivision levels 1, 2 and 5: nothing on a transparent
/// micro-triangle, an opaque hit on an opaque one, a candidate on an unknown one. A ray aims at
/// each micro-triangle's centroid, and the two triangles' states differ, which pins the spec's
/// order of micro-triangles ([`micro_triangle`]) and each triangle taking its own states. Under
/// synchronization validation.
fn rays_find_what_micromaps_say() {
    const LEVELS: [u32; 3] = [1, 2, 5];
    let device = device();
    if !device.micromaps() {
        harness::skip(format!("{} has no micromaps", device.name()));
        return;
    }
    let spirv = spirv(
        "micromap",
        &[("copy_main", "compute"), ("trace_main", "compute")],
    );
    let copy = ComputePipeline::new(&device, "copy", &spirv, c"copy_main").expect("a pipeline");
    let trace = ComputePipeline::new(&device, "trace", &spirv, c"trace_main").expect("a pipeline");
    let mut image = ColorImage::new(&device, 1, 1, "micromap target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");

    // Each triangle's micro-triangle k's state: all four, neighbors apart, the triangles apart.
    let state = |triangle: u32, k: u32| (k * 5 + triangle * 2 + k / 7) % 4;
    let opacities = LEVELS.map(|level| {
        let mut bytes = vec![0u8; Opacity::bytes(2, level) as usize];
        let states = Opacity::state_bytes(level) as usize;
        for triangle in 0..2 {
            for k in 0..1u32 << (2 * level) {
                let byte = triangle as usize * states + k as usize / 4;
                bytes[byte] |= (state(triangle, k) << (2 * (k % 4))) as u8;
            }
            let at = Opacity::triangles_at(2, level) as usize + 8 * triangle as usize;
            let offset = triangle * states as u32;
            bytes[at..at + 4].copy_from_slice(&offset.to_ne_bytes());
            bytes[at + 4..at + 6].copy_from_slice(&(level as u16).to_ne_bytes());
            bytes[at + 6..at + 8].copy_from_slice(&2u16.to_ne_bytes());
        }
        bytes
    });
    // Each level's from a multiple of 256 bytes of one buffer.
    let mut offsets = [0; 3];
    for i in 1..3 {
        offsets[i] = offsets[i - 1] + (opacities[i - 1].len() as u64).next_multiple_of(256);
    }
    let all = offsets[2] + opacities[2].len() as u64;

    // A quad, as `rays_find_a_blas_of_packed_vertices` has it: its counts, 0 to 1, taken to -1 to
    // 1 across and down. Triangle 0 is (-1, -1), (1, -1), (1, 1); triangle 1, (-1, -1), (1, 1),
    // (-1, 1). An instance per level, at x = -3, 0 and 3 and z = -5.
    let full = u16::MAX;
    let vertices: Vec<u8> = [[0, 0], [full, 0], [full, full], [0, full]]
        .iter()
        .flat_map(|&[x, y]| {
            let mut vertex = [0; 24];
            vertex[..8].copy_from_slice(bytemuck::cast_slice(&[x, y, 0, 0]));
            vertex
        })
        .collect();
    let indices: &[u32] = &[0, 1, 2, 0, 2, 3];
    let corners = [
        [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0]],
        [[-1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]],
    ];
    let across = |i: usize| 3.0 * i as f32 - 3.0;
    // A ray at each micro-triangle's centroid, and what it should find.
    let mut rays = Vec::new();
    for (placed, level) in LEVELS.into_iter().enumerate() {
        let n = (1u32 << level) as f32;
        for (triangle, [a, b, c]) in (0..2).zip(corners) {
            let mut aim = |u: f32, v: f32| {
                let k = micro_triangle(u, v, level);
                let expected = [0, 1, 2, 2][state(triangle, k) as usize];
                let w = 1.0 - u - v;
                let x = w * a[0] + u * b[0] + v * c[0] + across(placed);
                let y = w * a[1] + u * b[1] + v * c[1];
                rays.extend([x.to_bits(), y.to_bits(), expected, 0]);
            };
            // Row `down` of the grid of n steps along each edge from the first corner holds
            // n - `down` micro-triangles pointing as the triangle does and one fewer between them.
            for down in 0..n as u32 {
                for along in 0..n as u32 - down {
                    let (along, down) = (along as f32, down as f32);
                    aim((along + 1.0 / 3.0) / n, (down + 1.0 / 3.0) / n);
                    if along + down < n - 1.0 {
                        aim((along + 2.0 / 3.0) / n, (down + 2.0 / 3.0) / n);
                    }
                }
            }
        }
    }
    let count = (rays.len() / 4) as u32;
    assert_eq!(count, 2 * (4 + 16 + 1024), "a ray a micro-triangle");

    let mut building = Graph::default();
    let opacity = building.buffer("test opacity", all);
    let copied = building
        .compute(label!("write opacity"))
        .write_buffer(opacity)
        .add();
    let built = building
        .build(label!("build BLAS"))
        .read_buffer(opacity)
        .add();
    let mut tracing = Graph::default();
    let found = tracing.buffer("test found", 16);
    let traced = tracing.compute(label!("trace")).write_buffer(found).add();
    let read = tracing.read_back(label!("read found"), found);

    let buffer =
        |bytes: usize, name| GpuBuffer::new(&device, bytes as u64, name).expect("a buffer");
    let mut vertex_buffer = buffer(vertices.len(), "micromap quad vertices");
    let mut index_buffer = buffer(indices.len() * 4, "micromap quad indices");
    let mut instances = buffer(3 * size_of::<TlasInstance>(), "micromap instances");
    let mut tlas = Tlas::new(&device, "micromap TLAS").expect("a TLAS");
    let mut blases = Vec::new();
    let mut reads = Vec::new();
    for i in 0..5 {
        let graph = if i == 0 { &building } else { &tracing };
        let mut frame = frames
            .begin([Target::Image(&mut image)], graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        // None from the first frame, which builds.
        let (_, bytes) = frame.buffer_read("test found");
        if !bytes.is_empty() {
            reads.push(bytes.to_vec());
        }
        if i == 0 {
            frame
                .write_buffer(&mut vertex_buffer, 0, &vertices)
                .expect("vertices");
            let indices = bytemuck::cast_slice(indices);
            frame
                .write_buffer(&mut index_buffer, 0, indices)
                .expect("indices");
            let mut pass = frame.compute(copied);
            pass.set_pipeline(&copy);
            for (offset, bytes) in offsets.into_iter().zip(&opacities) {
                let from = pass.upload(bytes).expect("states").address();
                let words = (bytes.len() / 4) as u32;
                let to = pass.address(opacity) + offset;
                let push = [0, from, to, 0, 0].map(u64::to_ne_bytes);
                pass.push_constants(&[&push.concat()[..], &words.to_ne_bytes()].concat());
                pass.dispatch([words.div_ceil(64), 1, 1]);
            }
            drop(pass);
            let quad = Triangles {
                vertices: &vertex_buffer,
                first_vertex: 0,
                vertex_stride: 24,
                vertex_count: 4,
                indices: &index_buffer,
                first_index: 0,
                triangles: 2,
                opaque: false,
            };
            let mut build = frame.build(built);
            for (offset, level) in offsets.into_iter().zip(LEVELS) {
                let opacity = Opacity {
                    buffer: opacity,
                    offset,
                    triangles: 2,
                    level,
                };
                let blas = build
                    .blas(&quad, &opacity, "micromap quad")
                    .expect("a BLAS");
                blases.push(blas);
            }
            drop(build);
        } else {
            let placed: Vec<TlasInstance> = (blases.iter().enumerate())
                .map(|(i, blas)| TlasInstance {
                    transform: [
                        [2.0, 0.0, 0.0, across(i) - 1.0],
                        [0.0, 2.0, 0.0, -1.0],
                        [0.0, 0.0, 2.0, -5.0],
                    ],
                    index_and_mask: i as u32 | 0xff << 24,
                    offset_and_flags: 0,
                    blas: blas.address(),
                })
                .collect();
            let placed = bytemuck::cast_slice(&placed);
            frame
                .write_buffer(&mut instances, 0, placed)
                .expect("instances");
            frame
                .build_tlas(&mut tlas, &instances, 0, 3)
                .expect("a TLAS");
            let mut pass = frame.compute(traced);
            pass.set_pipeline(&trace);
            let given = pass.upload(bytemuck::cast_slice(&rays)).expect("rays");
            let push = [tlas.address(), 0, 0, given.address(), pass.address(found)];
            let push = push.map(u64::to_ne_bytes).concat();
            pass.push_constants(&[&push[..], &count.to_ne_bytes()].concat());
            pass.dispatch([count.div_ceil(64), 1, 1]);
            drop(pass);
            frame.read_back(read).expect("a read back");
        }
        frame.submit().expect("the frame's submission");
    }

    // Two tracing frames' counts came back, each of the rays all frames found otherwise.
    assert_eq!(reads.len(), 2, "two frames' counts read back");
    for bytes in &reads {
        let [wrong, ray, found, expected] = bytemuck::pod_read_unaligned::<[u32; 4]>(bytes);
        assert_eq!(
            wrong, 0,
            "{wrong} of {count} rays found otherwise; ray {ray} found {found}, not {expected} (0 \
             nothing, 1 an opaque hit, 2 a candidate alone)"
        );
    }

    drop((
        frames,
        image,
        copy,
        trace,
        tlas,
        blases,
        instances,
        index_buffer,
    ));
    drop((vertex_buffer, device));
}

/// The index of the micro-triangle at weights `u` and `v` of a triangle's second and third corners
/// among a triangle's micro-triangles at subdivision `level`, in their space-filling order: the
/// Vulkan specification's `BarycentricsToSpaceFillingCurveIndex` (appendix VK_EXT_opacity_micromap,
/// "Reference Code"), ported. Copyright 2022-2026 The Khronos Group Inc., CC-BY-4.0.
fn micro_triangle(u: f32, v: f32, level: u32) -> u32 {
    let (u, v) = (u.clamp(0.0, 1.0), v.clamp(0.0, 1.0));
    let n = 1u32 << level;
    // Quantize barycentric coordinates.
    let (fu, fv) = (u * n as f32, v * n as f32);
    let (mut iu, mut iv) = (fu as u32, fv as u32);
    let (uf, vf) = (fu - iu as f32, fv - iv as f32);
    if iu >= n {
        iu = n - 1;
    }
    if iv >= n {
        iv = n - 1;
    }
    let iuv = iu + iv;
    if iuv >= n {
        iu -= iuv - n + 1;
    }
    let mut iw = !(iu + iv);
    if uf + vf >= 1.0 && iuv < n - 1 {
        iw = iw.wrapping_sub(1);
    }
    let mut b0 = !(iu ^ iw);
    b0 &= n - 1;
    let t = (iu ^ iv) & b0;
    let mut f = t;
    f ^= f >> 1;
    f ^= f >> 2;
    f ^= f >> 4;
    f ^= f >> 8;
    let mut b1 = ((f ^ iu) & !b0) | t;
    // Interleave bits.
    for (shift, mask) in [
        (8, 0x00ff_00ff),
        (4, 0x0f0f_0f0f),
        (2, 0x3333_3333),
        (1, 0x5555_5555),
    ] {
        b0 = (b0 | (b0 << shift)) & mask;
        b1 = (b1 | (b1 << shift)) & mask;
    }
    b0 | (b1 << 1)
}

/// The compute pass of [`compute_passes_write_buffers_that_draws_take_commands_from`] on the
/// compute queue.
///
/// That queue is apart from graphics on the RTX 4090 and AMD's GPUs, and the graphics queue on
/// lavapipe. The pass runs beside a graphics pass that clears the image. It writes the commands,
/// and the colors it reads from a buffer that each frame writes before its passes. The two colors
/// swap each frame. Read-backs and draws wait for the pass. The next frame's pass waits for them
/// before writing over its output. Synchronization validation can't check these waits, because it
/// doesn't see what shaders write. It runs four frames, so two begin after the first with what
/// another frame left in each graph buffer.
fn compute_queue_passes_run_beside_the_graphics_queues() {
    let device = device();
    let spirv = spirv(
        "indirect",
        &[
            ("write_main", "compute"),
            ("vertex_main", "vertex"),
            ("fragment_main", "fragment"),
        ],
    );
    let write = ComputePipeline::new(&device, "write commands", &spirv, c"write_main").expect("a");
    let (format, blend) = (ColorImage::FORMAT, Blend::Opaque);
    let desc = GraphicsDesc::new("draw by commands", &spirv, c"fragment_main", format, blend);
    let draw = Pipeline::graphics(&device, &desc).expect("a pipeline");
    let mut source = GpuBuffer::new(&device, 32, "test source").expect("a buffer");
    let mut image = ColorImage::new(&device, 2, 1, "compute queue draws").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let mut graph = Graph::default();
    let color = graph.target(0);
    let (commands, colors, counts) = (
        graph.buffer("test commands", 40),
        graph.buffer("test colors", 48),
        graph.buffer("test counts", 8),
    );
    let cleared = graph.render(label!("clear")).clear(color, [0.0; 4]).add();
    let written = (graph.compute(label!("write")).on_compute_queue())
        .write_buffer(commands)
        .write_buffer(counts)
        .write_buffer(colors)
        .add();
    let read = graph.read_back(label!("read counts"), counts);
    let drawn = (graph.render(label!("draw")).keep(color))
        .indirect(commands)
        .read_buffer(colors)
        .add();
    let (red, green) = ([1.0f32, 0.0, 0.0, 1.0], [0.0f32, 1.0, 0.0, 1.0]);
    let mut reads = Vec::new();
    for number in 0..4 {
        let mut frame = frames
            .begin([Target::Image(&mut image)], &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        reads.push(frame.buffer_read("test counts").0);
        let shown = if number % 2 == 0 {
            [red, green]
        } else {
            [green, red]
        };
        let bytes: Vec<u8> = (shown.as_flattened().iter())
            .flat_map(|channel| channel.to_ne_bytes())
            .collect();
        frame
            .write_buffer(&mut source, 0, &bytes)
            .expect("a buffer written");
        let indices = frame
            .upload(&[0u32, 1, 2].map(u32::to_ne_bytes).concat())
            .expect("indices");
        drop(
            frame
                .render(cleared)
                .expect("an offscreen image is always there"),
        );
        let mut pass = frame.compute(written);
        pass.set_pipeline(&write);
        let [to_commands, to_counts, to_colors] =
            [commands, counts, colors].map(|b| pass.address(b));
        let addresses = [to_commands, to_counts, to_colors, source.address()];
        pass.push_constants(&addresses.map(u64::to_ne_bytes).concat());
        pass.dispatch([1, 1, 1]);
        drop(pass);
        frame.read_back(read).expect("a read back");
        let mut pass = frame
            .render(drawn)
            .expect("an offscreen image is always there");
        pass.set_pipeline(&draw);
        let addresses = [0, 0, pass.address(colors)];
        pass.push_constants(&addresses.map(u64::to_ne_bytes).concat());
        pass.draw_indexed_indirect(indices, commands, 0, 1);
        pass.draw_indexed_indirect(indices, commands, 20, 1);
        drop(pass);
        frame.submit().expect("the frame's submission");
    }
    assert_eq!(reads, [0, 0, 1, 2], "the counts of the frame two before");
    let pixels = image.read_back().expect("the image's pixels");
    assert_eq!(pixels, [0, 255, 0, 255, 255, 0, 0, 255], "green, then red");

    // A pass on the compute queue uses no images. What a frame writes comes before its passes.
    let refused = panics(|| {
        let mut graph = Graph::default();
        let target = graph.target(0);
        let pass = graph.compute(label!("sample")).on_compute_queue();
        let _ = pass.sample(target).add();
    });
    assert!(refused.contains("use buffers alone"), "{refused}");
    let refused = panics(|| {
        let mut frame = frames
            .begin([Target::Image(&mut image)], &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        drop(
            frame
                .render(cleared)
                .expect("an offscreen image is always there"),
        );
        let _ = frame.write_buffer(&mut source, 0, &[0; 16]);
    });
    assert!(refused.contains("before its passes"), "{refused}");
}

/// A pass over an image that draws nothing keeps what the image holds.
///
/// It clears an image, passes over it drawing nothing, then samples it into another, over more
/// frames than are in flight. The image reads back like the clear left it. Synchronization
/// validation sees the second pass's load wait for the first's writes. A pass over the image before
/// anything drew into it is refused before it's recorded.
fn passes_over_keep_what_their_target_holds() {
    let device = device();
    let mut image = ColorImage::new(&device, 16, 16, "kept test target").expect("an image");
    let mut drawn = ColorImage::new(&device, 16, 16, "kept test sampler").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let mut too_soon = Graph::default();
    let kept = too_soon.target(0);
    let over = too_soon.render(label!("too soon")).keep(kept).add();
    let mut frame = frames
        .begin([Target::Image(&mut image)], &too_soon)
        .expect("a frame")
        .expect("an offscreen image can always be rendered into");
    let message = panics(|| drop(frame.render(over)));
    assert!(message.contains("no pass has drawn into it"), "{message}");
    drop(frame);
    let mut graph = Graph::default();
    let (kept, into) = (graph.target(0), graph.target(1));
    let blue = [0.0, 0.0, 1.0, 1.0];
    let clear = graph.render(label!("clear")).clear(kept, blue).add();
    let over = graph.render(label!("kept")).keep(kept).add();
    let sample = (graph.render(label!("sample")))
        .clear(into, [0.0; 4])
        .sample(kept)
        .add();
    for _ in 0..3 {
        let targets = [Target::Image(&mut image), Target::Image(&mut drawn)];
        let mut frame = frames
            .begin(targets, &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        for pass in [clear, over, sample] {
            drop(frame.render(pass));
        }
        frame.submit().expect("the frame's submission");
    }
    let pixels = image.read_back().expect("the image's pixels");
    for pixel in pixels.as_chunks::<4>().0 {
        assert_eq!(*pixel, [0, 0, 255, 255]);
    }
}

/// Clears images a color per frame and reads them back.
///
/// Each frame's pixels can be found once the frame has finished, until the frame two later reads
/// into its slot's buffer. A frame reads a larger image than its slot read before, whole, and
/// samples it after. Synchronization validation checks the copies' barriers.
fn images_read_back_once_their_frame_has_finished() {
    let device = device();
    let mut images = [
        ColorImage::new(&device, 8, 4, "small read target").expect("an image"),
        ColorImage::new(&device, 16, 16, "large read target").expect("an image"),
    ];
    let mut drawn = ColorImage::new(&device, 4, 4, "read sampler").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let pixels_of = |frames: &Frames, frame: u64| {
        let read = frames.image_read(frame).expect("a wait for the frame")?;
        let [width, height] = read.size();
        let mut pixels = vec![0; (width * height * 4) as usize];
        read.read_into(&mut pixels).expect("the pixels");
        Some((read.size(), pixels))
    };
    let red = [1.0, 0.0, 0.0, 1.0];
    let green = [0.0, 1.0, 0.0, 1.0];
    let blue = [0.0, 0.0, 1.0, 1.0];
    // A graph for each color. Its frames read back what it clears, and sample it after.
    let reading = |color| {
        let mut graph = Graph::default();
        let (read, into) = (graph.target(0), graph.target(1));
        let clear = graph.render(label!("clear")).clear(read, color).add();
        let read_back = graph.read_image(label!("read"), read);
        let sample = (graph.render(label!("sample")))
            .clear(into, [0.0; 4])
            .sample(read)
            .add();
        (graph, vec![clear, read_back, sample])
    };
    let graphs = [
        reading(red),
        reading(green),
        reading(blue),
        clearing(1, red),
    ];
    // The image, small or large, of each graph's frame. The frame may or may not read it back.
    for (image, (graph, passes)) in [0, 0, 1, 0].into_iter().zip(&graphs) {
        let targets = [Target::Image(&mut images[image]), Target::Image(&mut drawn)];
        let mut frame = frames
            .begin(targets, graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        drop(frame.render(passes[0]));
        if let &[_, read, sample] = &passes[..] {
            frame.read_image(read).expect("a read");
            drop(frame.render(sample));
        }
        frame.submit().expect("the frame's submission");
    }
    let solid =
        |size: [u32; 2], pixel: [u8; 4]| Some((size, pixel.repeat((size[0] * size[1]) as usize)));
    assert_eq!(pixels_of(&frames, 2), solid([8, 4], [0, 255, 0, 255]));
    assert_eq!(pixels_of(&frames, 3), solid([16, 16], [0, 0, 255, 255]));
    assert_eq!(
        pixels_of(&frames, 1),
        None,
        "frame 3 read into its slot's buffer since"
    );
    assert_eq!(pixels_of(&frames, 4), None, "it read nothing back");
    assert_eq!(pixels_of(&frames, 0), None);
}

/// 16-bit float textures stage 8 bytes per pixel across regions, and 8-byte-per-pixel HDR targets
/// read back whole without overrunning read-back buffers.
fn rgba16f_textures_write_regions_and_hdr_images_read_back() {
    let device = device();
    let spirv = sampling_spirv();
    let desc = GraphicsDesc::new(
        "sample hdr probes",
        &spirv,
        c"fragment_main",
        Format::HDR,
        Blend::Opaque,
    );
    let pipeline = Pipeline::graphics(&device, &desc).expect("an HDR sampling pipeline");
    let mut texture = Texture::new(
        &device,
        4,
        2,
        TextureFormat::Rgba16Float,
        false,
        "rgba16f regions",
    )
    .expect("an Rgba16Float texture");
    let mut target = ColorImage::in_color_space(&device, 3, 1, ColorSpace::ScRgb, "hdr read")
        .expect("an scRGB target");
    let mut frames = Frames::new(&device).expect("frames");

    let half_pixel = |rgba: [u16; 4]| rgba.map(u16::to_ne_bytes).concat();
    // IEEE 754 binary16: [0.5, 0.25, 0.125, 1.0], [2.0, 4.0, 8.0, 1.0], [16.0, 0.0, 3.0, 1.0].
    let base = half_pixel([0x3800, 0x3400, 0x3000, 0x3c00]);
    let first = half_pixel([0x4000, 0x4400, 0x4800, 0x3c00]);
    let second = half_pixel([0x4c00, 0x0000, 0x4200, 0x3c00]);

    let mut graph = Graph::default();
    let out = graph.target(0);
    let draw = graph.render(label!("draw")).clear(out, [0.0; 4]).add();
    let read_back = graph.read_image(label!("read hdr"), out);

    let mut frame = frames
        .begin([Target::Image(&mut target)], &graph)
        .expect("a frame")
        .expect("an offscreen image can always be rendered into");
    let wrong_len = panics(|| {
        let _ = frame.write_texture(&mut texture, [0, 0], [1, 1], &[0; 4]);
    });
    assert!(wrong_len.contains("don't fill"), "{wrong_len}");
    frame
        .write_texture(&mut texture, [0, 0], [4, 2], &base.repeat(8))
        .expect("full 8-bpp write");
    let patched = [first.as_slice(), second.as_slice()].concat();
    frame
        .write_texture_regions(
            &mut texture,
            &[([0, 0], [1, 1]), ([3, 1], [1, 1])],
            &patched,
        )
        .expect("two 8-bpp region writes");
    let probes = [
        Probe {
            level: 0,
            uv: [0.125, 0.25],
            expected: [0; 4],
        },
        Probe {
            level: 0,
            uv: [0.375, 0.25],
            expected: [0; 4],
        },
        Probe {
            level: 0,
            uv: [0.875, 0.75],
            expected: [0; 4],
        },
    ];
    draw_probes(&mut frame, draw, &pipeline, &texture, &probes, None);
    frame.read_image(read_back).expect("an 8-bpp read");
    frame.submit().expect("the frame's submission");

    let read = frames
        .image_read(1)
        .expect("a wait for the frame")
        .expect("a read");
    assert_eq!(read.size(), [3, 1]);
    assert_eq!(read.bytes(), 24);
    let wrong_out = panics(|| {
        let mut half = [0u8; 12];
        let _ = read.read_into(&mut half);
    });
    assert!(wrong_out.contains("24 bytes"), "{wrong_out}");
    let mut got = [0u8; 24];
    read.read_into(&mut got).expect("the HDR pixels");
    let want = [first.as_slice(), base.as_slice(), second.as_slice()].concat();
    assert_eq!(&got[..], &want[..]);
}

/// Makes and drops more images, one at a time, than the bindless sets' 4,096 slots past the placed
/// ones.
///
/// This works only if each image gives its slot back.
fn dropped_images_free_their_slots() {
    let device = device();
    for i in 0..5_000 {
        let image = ColorImage::new(&device, 4, 4, "dropped test image");
        drop(image.unwrap_or_else(|error| panic!("image {i}: {error:#}")));
    }
}

/// Clears an image and the graph's own depth in two passes a frame.
///
/// It runs over more frames than are in flight. So every pass except the first follows another's
/// use of the depth, in its submission or the last. Synchronization validation reports a barrier
/// that doesn't wait for that use. Core validation reports a pass that leaves the depth in the
/// wrong layout.
fn depth_clears_in_every_pass() {
    let device = device();
    let mut image = ColorImage::new(&device, 16, 16, "depth test target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let mut graph = Graph::default();
    let (target, depth) = (graph.target(0), graph.depth("depth test depth", [16, 16]));
    let black = [0.0, 0.0, 0.0, 1.0];
    let passes: Vec<PassId> = (0..2)
        .map(|_| {
            graph
                .render(label!("clear"))
                .clear(target, black)
                .depth(depth)
                .add()
        })
        .collect();
    for _ in 0..3 {
        let mut frame = frames
            .begin([Target::Image(&mut image)], &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        for &pass in &passes {
            drop(frame.render(pass));
        }
        frame.submit().expect("the frame's submission");
    }
}

/// Draws only three triangles' depth into a 16x16 shadow map, then samples it by comparison.
///
/// Each triangle covers its own viewport. A later pass samples the map, over three frames.
///
/// - The left half is flat at 0.5.
/// - The top right is at 1.5, past the near plane. Depth clamp holds it at 1.
/// - The bottom right slopes 0.0375 a texel. A slope-scaled depth bias of 2 takes that back by
///   twice the slope.
///
/// A depth as near as the map's or nearer reads 1, and a farther one 0. So half the bias nearer
/// than the slope reads 1. It wouldn't without the bias, or with the bias's sign wrong.
/// Synchronization validation sees the depth change layouts between the draws and the sampling, but
/// not the sampling. A pipeline without a fragment shader draws only depth. A pipeline clamps or
/// biases depth only where its targets have depth, and draws IDs only beside a color target.
fn shadow_maps_draw_depth_alone_and_sample_by_comparison() {
    let device = device();
    let spirv = spirv(
        "shadow",
        &[
            ("depth_main", "vertex"),
            ("vertex_main", "vertex"),
            ("fragment_main", "fragment"),
        ],
    );
    let desc = |format, fragment, depth_bias, depth_clamp| GraphicsDesc {
        name: "shadow",
        spirv: &spirv,
        vertex: c"depth_main",
        mesh: None,
        fragment,
        format,
        blend: Blend::Opaque,
        depth_write: true,
        depth_equal: false,
        ids_write: false,
        depth_bias,
        depth_clamp,
        constants: &[],
    };
    let depth = Pipeline::graphics(&device, &desc(Format::DEPTH, None, 2.0, true))
        .expect("a pipeline of depth alone");
    let compare = Pipeline::graphics(
        &device,
        &GraphicsDesc {
            vertex: c"vertex_main",
            mesh: None,
            depth_write: false,
            ..desc(ColorImage::FORMAT, Some(c"fragment_main"), 0.0, false)
        },
    )
    .expect("a pipeline");
    let colorless = panics(|| {
        let undrawn = GraphicsDesc {
            depth_write: false,
            ..desc(ColorImage::FORMAT, None, 0.0, false)
        };
        drop(Pipeline::graphics(&device, &undrawn));
    });
    assert!(
        colorless.contains("without a fragment shader"),
        "{colorless}"
    );
    let flat = panics(|| {
        let clamped = GraphicsDesc {
            depth_write: false,
            ..desc(ColorImage::FORMAT, Some(c"fragment_main"), 0.0, true)
        };
        drop(Pipeline::graphics(&device, &clamped));
    });
    assert!(flat.contains("only for targets that have it"), "{flat}");
    let ids_alone = panics(|| {
        let ids = Format::DEPTH.with_ids();
        drop(Pipeline::graphics(&device, &desc(ids, None, 0.0, false)));
    });
    assert!(ids_alone.contains("IDs only beside a color"), "{ids_alone}");

    // Each triangle's viewport, its corners' depths as a triangle that covers the viewport, and a
    // point to compare there. The point is a texel's center, so the filter takes only that texel.
    let corners = |z: [f32; 2]| {
        [
            [-1.0, -1.0, z[0], 1.0],
            [3.0, -1.0, z[1], 1.0],
            [-1.0, 3.0, z[0], 1.0f32],
        ]
    };
    let triangles = [
        ([0, 0], [8, 16], corners([0.5; 2])),
        ([8, 0], [8, 8], corners([1.5; 2])),
        // 0.15 across a unit of clip space, 4 texels, from 0.2 at the left edge.
        ([8, 8], [8, 8], corners([0.2, 0.8])),
    ];
    let sloped = 0.2 + 0.15 * 3.5 / 4.0;
    let probes = [
        ([4, 8], 0.55, 255),
        ([4, 8], 0.45, 0),
        ([12, 4], 0.99, 0),
        ([11, 12], sloped - 0.0375, 255),
    ];
    let mut image =
        ColorImage::new(&device, probes.len() as u32, 1, "shadow probes").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let mut graph = Graph::default();
    let (target, shadow) = (graph.target(0), graph.depth("shadow map", [16, 16]));
    let drawn = graph.render(label!("shadow")).depth(shadow).add();
    let black = [0.0, 0.0, 0.0, 1.0];
    let compared = (graph.render(label!("compare")).clear(target, black))
        .sample(shadow)
        .add();
    for _ in 0..3 {
        let mut frame = frames
            .begin([Target::Image(&mut image)], &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        let mut pass = frame
            .render(drawn)
            .expect("the graph's own images are always there");
        assert_eq!(pass.format(), Format::DEPTH);
        pass.set_pipeline(&depth);
        // In the order `shadow.slang` takes them, the corners first.
        let push = |pass: &mut Pass<'_, '_>, words: [u32; 17]| {
            pass.push_constants(&words.map(u32::to_ne_bytes).concat());
        };
        for (origin, size, corners) in triangles {
            pass.set_viewport(origin, size);
            let mut words = [0; 17];
            for (word, value) in words.iter_mut().zip(corners.as_flattened()) {
                *word = value.to_bits();
            }
            push(&mut pass, words);
            pass.draw(3, 1);
        }
        drop(pass);
        let mut pass = frame
            .render(compared)
            .expect("an offscreen image is always there");
        let map = pass.sampled(shadow);
        pass.set_pipeline(&compare);
        for (x, ([u, v], depth, _)) in (0..).zip(probes) {
            pass.set_viewport([x, 0], [1, 1]);
            let mut words = [0; 17];
            words[12..].copy_from_slice(&[
                map,
                COMPARISON_SAMPLER,
                ((u as f32 + 0.5) / 16.0).to_bits(),
                ((v as f32 + 0.5) / 16.0).to_bits(),
                f32::to_bits(depth),
            ]);
            push(&mut pass, words);
            pass.draw(3, 1);
        }
        drop(pass);
        frame.submit().expect("the frame's submission");
    }
    let pixels = image.read_back().expect("the image's pixels");
    for (pixel, (at, depth, lit)) in pixels.as_chunks::<4>().0.iter().zip(probes) {
        assert_eq!(*pixel, [lit, lit, lit, 255], "{depth} compared at {at:?}");
    }
}

/// The pipelines of `tests/shaders/shadow.slang` for tests of depth images.
struct DepthPipelines {
    /// Draws flat depth alone, into [`Format::DEPTH`].
    depth: Pipeline,
    /// Compares a map's texel under each pixel of a color target the map's size.
    texels: Pipeline,
    /// Compares a map at one point, into a pixel of a color target.
    point: Pipeline,
}

fn depth_pipelines(device: &Arc<Device>) -> DepthPipelines {
    let spirv = spirv(
        "shadow",
        &[
            ("depth_main", "vertex"),
            ("vertex_main", "vertex"),
            ("fragment_main", "fragment"),
            ("texels_main", "fragment"),
        ],
    );
    let pipeline = |vertex, fragment, format, depth_write| {
        let desc = GraphicsDesc {
            name: "depth image test",
            spirv: &spirv,
            vertex,
            mesh: None,
            fragment,
            format,
            blend: Blend::Opaque,
            depth_write,
            depth_equal: false,
            ids_write: false,
            depth_bias: 0.0,
            depth_clamp: false,
            constants: &[],
        };
        Pipeline::graphics(device, &desc).expect("a pipeline")
    };
    DepthPipelines {
        depth: pipeline(c"depth_main", None, Format::DEPTH, true),
        texels: pipeline(
            c"vertex_main",
            Some(c"texels_main"),
            ColorImage::FORMAT,
            false,
        ),
        point: pipeline(
            c"vertex_main",
            Some(c"fragment_main"),
            ColorImage::FORMAT,
            false,
        ),
    }
}

/// The push constants of `shadow.slang`, in its order: the corners, then the map, the sampler, the
/// point and the depth compared.
fn push_shadow(pass: &mut Pass<'_, '_>, words: [u32; 17]) {
    pass.push_constants(&words.map(u32::to_ne_bytes).concat());
}

/// A flat rectangle of depth: its corner, its size and its depth.
type Flat = ([u32; 2], [u32; 2], f32);

/// Records `pass`, which draws depth alone, as `rects`.
fn draw_flat(frame: &mut Frame<'_>, pass: PassId, pipelines: &DepthPipelines, rects: &[Flat]) {
    let mut pass = frame.render(pass).expect("depth is always there");
    assert_eq!(pass.format(), Format::DEPTH);
    pass.set_pipeline(&pipelines.depth);
    for &(origin, size, z) in rects {
        pass.set_viewport(origin, size);
        let corners = [
            [-1.0, -1.0, z, 1.0],
            [3.0, -1.0, z, 1.0],
            [-1.0, 3.0, z, 1.0f32],
        ];
        let mut words = [0; 17];
        for (word, value) in words.iter_mut().zip(corners.as_flattened()) {
            *word = value.to_bits();
        }
        push_shadow(&mut pass, words);
        pass.draw(3, 1);
    }
}

/// Records `pass`, which clears its color target, `map`'s size, and compares each texel of `map`,
/// which it samples, with `depth`.
fn compare_texels(
    frame: &mut Frame<'_>,
    pass: PassId,
    pipelines: &DepthPipelines,
    map: ImageId,
    depth: f32,
) {
    let mut pass = frame
        .render(pass)
        .expect("an offscreen image is always there");
    let index = pass.sampled(map);
    pass.set_pipeline(&pipelines.texels);
    let mut words = [0; 17];
    words[12..].copy_from_slice(&[index, COMPARISON_SAMPLER, 0, 0, depth.to_bits()]);
    push_shadow(&mut pass, words);
    pass.draw(3, 1);
}

/// Which of `image`'s pixels are lit, as [`compare_texels`] drew them, top row first.
///
/// # Panics
///
/// If a pixel is neither white nor black.
fn lit(image: &mut ColorImage) -> Vec<bool> {
    let pixels = image.read_back().expect("the image's pixels");
    (pixels.as_chunks::<4>().0.iter())
        .map(|pixel| match pixel {
            [255, 255, 255, 255] => true,
            [0, 0, 0, 255] => false,
            _ => panic!("a comparison reads {pixel:?}, neither lit nor unlit"),
        })
        .collect()
}

/// Whether each texel of a `size` image is lit, top row first, as `lit_at` says by column and row.
fn texels(size: [u32; 2], lit_at: impl Fn(u32, u32) -> bool) -> Vec<bool> {
    let [width, height] = size;
    (0..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .map(|(x, y)| lit_at(x, y))
        .collect()
}

/// Runs a frame of `graph`, whose `pass` compares `map`, target 1, with `depth`, into target 0.
/// Returns which texels are lit.
#[expect(clippy::too_many_arguments, reason = "a test's helper")]
fn compared(
    frames: &mut Frames,
    image: &mut ColorImage,
    depth_image: &mut DepthImage,
    graph: &Graph,
    pass: PassId,
    map: ImageId,
    pipelines: &DepthPipelines,
    depth: f32,
) -> Vec<bool> {
    let mut frame = frames
        .begin([Target::Image(image), Target::Depth(depth_image)], graph)
        .expect("a frame")
        .expect("an offscreen image can always be rendered into");
    compare_texels(&mut frame, pass, pipelines, map, depth);
    frame.submit().expect("the frame's submission");
    lit(image)
}

const BLACK: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// Draws depth into a depth target in one frame, and samples it in later frames that don't draw
/// it.
///
/// The left half is at 0.3 and the right at 0.7. Comparisons at 0.25, 0.5 and 0.75 tell each
/// texel's depth between them. Three frames that don't use the target leave what it holds. The
/// target is among the first frame's targets, and not among the other two's.
fn depth_targets_keep_their_depth_from_frame_to_frame() {
    let device = device();
    let pipelines = depth_pipelines(&device);
    let size = [16, 16];
    let mut depth = DepthImage::new(&device, "kept depth", size).expect("a depth image");
    assert_eq!(depth.size(), size);
    let mut image = ColorImage::new(&device, 16, 16, "kept depth probes").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let mut drawing = Graph::default();
    let target = drawing.target(1);
    let drawn = drawing.render(label!("draw depth")).depth(target).add();
    let mut comparing = Graph::default();
    let (probes, map) = (comparing.target(0), comparing.target(1));
    let compare = (comparing.render(label!("compare")).clear(probes, BLACK))
        .sample(map)
        .add();
    let (idle, idle_passes) = clearing(1, BLACK);

    let mut frame = frames
        .begin(
            [Target::Image(&mut image), Target::Depth(&mut depth)],
            &drawing,
        )
        .expect("a frame")
        .expect("an offscreen image can always be rendered into");
    let halves = [([0, 0], [8, 16], 0.3), ([8, 0], [8, 16], 0.7)];
    draw_flat(&mut frame, drawn, &pipelines, &halves);
    frame.submit().expect("the frame's submission");
    let check =
        |frames: &mut Frames, image: &mut ColorImage, depth: &mut DepthImage, when: &str| {
            for (reference, left, right) in
                [(0.25, false, false), (0.5, true, false), (0.75, true, true)]
            {
                let found = compared(
                    frames, image, depth, &comparing, compare, map, &pipelines, reference,
                );
                let want = texels(size, |x, _| if x < 8 { left } else { right });
                assert_eq!(found, want, "{when}, compared at {reference}");
            }
        };
    check(&mut frames, &mut image, &mut depth, "the frame after");
    for among in [true, false, false] {
        let mut targets = vec![Target::Image(&mut image)];
        if among {
            targets.push(Target::Depth(&mut depth));
        }
        let mut frame = frames
            .begin(targets, &idle)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        drop(frame.render(idle_passes[0]));
        frame.submit().expect("the frame's submission");
    }
    check(&mut frames, &mut image, &mut depth, "frames later");
}

/// Copies two rectangles of a graph's depth into a depth target, and leaves the rest.
///
/// Frame 1 draws 0.3 over the target. Frame 2 draws the graph's depth at 0.7 on the left and 0.1
/// on the right, copies a rectangle from each half, and samples the target. The second rectangle
/// reaches the target's right and bottom edges. Comparisons at 0.5, in frame 2, and at 0.2, in
/// frame 3, tell the three depths apart.
fn depth_copies_move_their_rectangles_and_leave_the_rest() {
    let device = device();
    let pipelines = depth_pipelines(&device);
    let size = [16, 16];
    let mut depth = DepthImage::new(&device, "copied depth", size).expect("a depth image");
    let mut image = ColorImage::new(&device, 16, 16, "copied depth probes").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let mut drawing = Graph::default();
    let target = drawing.target(1);
    let drawn = drawing.render(label!("draw depth")).depth(target).add();
    let mut copying = Graph::default();
    let (probes, map) = (copying.target(0), copying.target(1));
    let fresh = copying.depth("fresh depth", size);
    let fresh_drawn = copying
        .render(label!("draw fresh depth"))
        .depth(fresh)
        .add();
    let copied = copying.copy_depth(label!("copy depth"), fresh, map);
    let compare = (copying.render(label!("compare")).clear(probes, BLACK))
        .sample(map)
        .add();
    let regions = [
        CopyRegion {
            from: [2, 3],
            to: [1, 1],
            size: [4, 3],
        },
        CopyRegion {
            from: [9, 5],
            to: [10, 12],
            size: [6, 4],
        },
    ];
    // What each texel holds: 0.7 from the first region, 0.1 from the second, else 0.3.
    let inside = |region: &CopyRegion, x: u32, y: u32| {
        let [left, top] = region.to;
        (left..left + region.size[0]).contains(&x) && (top..top + region.size[1]).contains(&y)
    };
    let held = |x, y| {
        if inside(&regions[0], x, y) {
            0.7
        } else if inside(&regions[1], x, y) {
            0.1
        } else {
            0.3
        }
    };

    let mut frame = frames
        .begin(
            [Target::Image(&mut image), Target::Depth(&mut depth)],
            &drawing,
        )
        .expect("a frame")
        .expect("an offscreen image can always be rendered into");
    draw_flat(&mut frame, drawn, &pipelines, &[([0, 0], size, 0.3)]);
    frame.submit().expect("the frame's submission");
    let mut frame = frames
        .begin(
            [Target::Image(&mut image), Target::Depth(&mut depth)],
            &copying,
        )
        .expect("a frame")
        .expect("an offscreen image can always be rendered into");
    let halves = [([0, 0], [8, 16], 0.7), ([8, 0], [8, 16], 0.1)];
    draw_flat(&mut frame, fresh_drawn, &pipelines, &halves);
    frame.copy_depth(copied, &regions);
    compare_texels(&mut frame, compare, &pipelines, map, 0.5);
    frame.submit().expect("the frame's submission");
    assert_eq!(
        lit(&mut image),
        texels(size, |x, y| 0.5 >= held(x, y)),
        "compared at 0.5"
    );
    let mut comparing = Graph::default();
    let (probes, map) = (comparing.target(0), comparing.target(1));
    let compare = (comparing.render(label!("compare")).clear(probes, BLACK))
        .sample(map)
        .add();
    let found = compared(
        &mut frames,
        &mut image,
        &mut depth,
        &comparing,
        compare,
        map,
        &pipelines,
        0.2,
    );
    assert_eq!(
        found,
        texels(size, |x, y| 0.2 >= held(x, y)),
        "compared at 0.2"
    );
}

/// A pass added within some of its image's pixels clears and draws only those.
///
/// A graph's depth is drawn whole at 0.7. A second pass, within a rectangle of it, clears the
/// depth and draws 0.1 over the whole image. So the rectangle holds 0.1, which a pass that hadn't
/// cleared it would have failed to draw behind the 0.7. The rest holds 0.7, which a pass that
/// cleared or drew past the rectangle would have lost. The image is copied whole into a depth
/// target and compared at 0.5 and, in the next frame, at 0.05.
///
/// A pass within no pixels, or within pixels past its image, is refused: a graph image's as the
/// pass is added, and a target's as it's recorded.
fn passes_within_some_pixels_clear_and_draw_only_those() {
    let device = device();
    let pipelines = depth_pipelines(&device);
    let size = [16, 16];
    let (origin, within) = ([4, 2], [8, 6]);
    let mut depth = DepthImage::new(&device, "area depth", size).expect("a depth image");
    let mut image = ColorImage::new(&device, 16, 16, "area depth probes").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let mut graph = Graph::default();
    let (probes, map) = (graph.target(0), graph.target(1));
    let fresh = graph.depth("area test depth", size);
    let whole = graph.render(label!("draw whole")).depth(fresh).add();
    let part = (graph.render(label!("draw part")).depth(fresh))
        .within(origin, within)
        .add();
    let copied = graph.copy_depth(label!("copy depth"), fresh, map);
    let compare = (graph.render(label!("compare")).clear(probes, BLACK))
        .sample(map)
        .add();
    let everything = [CopyRegion {
        from: [0, 0],
        to: [0, 0],
        size,
    }];
    let inside = |x: u32, y: u32| {
        (origin[0]..origin[0] + within[0]).contains(&x)
            && (origin[1]..origin[1] + within[1]).contains(&y)
    };
    let held = |x, y| if inside(x, y) { 0.1 } else { 0.7 };
    for reference in [0.5, 0.05] {
        let mut frame = frames
            .begin(
                [Target::Image(&mut image), Target::Depth(&mut depth)],
                &graph,
            )
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        draw_flat(&mut frame, whole, &pipelines, &[([0, 0], size, 0.7)]);
        // Its viewport, and so its scissor, is the whole image, which the pass clips.
        draw_flat(&mut frame, part, &pipelines, &[([0, 0], size, 0.1)]);
        frame.copy_depth(copied, &everything);
        compare_texels(&mut frame, compare, &pipelines, map, reference);
        frame.submit().expect("the frame's submission");
        assert_eq!(
            lit(&mut image),
            texels(size, |x, y| reference >= held(x, y)),
            "compared at {reference}"
        );
    }

    for (origin, within) in [([0, 0], [0, 4]), ([12, 0], [8, 4]), ([0, u32::MAX], [4, 4])] {
        let refused = panics(|| {
            let mut graph = Graph::default();
            let depth = graph.depth("area test depth", size);
            let _ = (graph.render(label!("past")).depth(depth))
                .within(origin, within)
                .add();
        });
        assert!(refused.contains("draws within"), "{refused}");
    }
    let mut past = Graph::default();
    let target = past.target(0);
    let drawn = (past.render(label!("past")).clear(target, BLACK))
        .within([8, 8], [8, 9])
        .add();
    let mut frame = frames
        .begin([Target::Image(&mut image)], &past)
        .expect("a frame")
        .expect("an offscreen image can always be rendered into");
    let refused = panics(|| drop(frame.render(drawn)));
    assert!(refused.contains("past its 16x16 images"), "{refused}");
}

/// A depth target is copied into another, and a pass draws over what a target holds.
///
/// Frame 1 draws the first target at 0.7 on the left and 0.1 on the right. Frame 2 copies it whole
/// into the second, then a pass that keeps the second's depth draws 0.4 within a rectangle of it.
/// So the rectangle holds the nearer of the two: 0.7 on the left, which a pass that cleared would
/// have lost, and 0.4 on the right. The rest holds what was copied. Comparisons at 0.5 and at 0.2
/// tell the three depths apart, and the first target holds what it did.
///
/// A copy from a target into itself is refused as it's declared. A pass that keeps the depth of a
/// target nothing has written, and a copy from one, are refused as they're recorded.
fn depth_targets_copy_into_each_other_and_are_drawn_over() {
    let device = device();
    let pipelines = depth_pipelines(&device);
    let size = [16, 16];
    let (origin, within) = ([6, 3], [8, 9]);
    let mut still = DepthImage::new(&device, "copied from", size).expect("a depth image");
    let mut over = DepthImage::new(&device, "drawn over", size).expect("a depth image");
    let mut image = ColorImage::new(&device, 16, 16, "drawn over probes").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let mut drawing = Graph::default();
    let target = drawing.target(1);
    let drawn = drawing.render(label!("draw depth")).depth(target).add();
    let mut graph = Graph::default();
    let (probes, from, to) = (graph.target(0), graph.target(1), graph.target(2));
    let copied = graph.copy_depth(label!("copy depth"), from, to);
    let kept = (graph.render(label!("draw over")).keep_depth(to))
        .within(origin, within)
        .add();
    let compare = (graph.render(label!("compare")).clear(probes, BLACK))
        .sample(to)
        .add();
    let everything = [CopyRegion {
        from: [0, 0],
        to: [0, 0],
        size,
    }];
    let inside = |x: u32, y: u32| {
        (origin[0]..origin[0] + within[0]).contains(&x)
            && (origin[1]..origin[1] + within[1]).contains(&y)
    };
    let first = |x: u32| if x < 8 { 0.7_f32 } else { 0.1 };
    let held = |x, y| {
        if inside(x, y) {
            first(x).max(0.4)
        } else {
            first(x)
        }
    };

    let mut frame = frames
        .begin(
            [Target::Image(&mut image), Target::Depth(&mut still)],
            &drawing,
        )
        .expect("a frame")
        .expect("an offscreen image can always be rendered into");
    let halves = [([0, 0], [8, 16], 0.7), ([8, 0], [8, 16], 0.1)];
    draw_flat(&mut frame, drawn, &pipelines, &halves);
    frame.submit().expect("the frame's submission");
    let mut frame = frames
        .begin(
            [
                Target::Image(&mut image),
                Target::Depth(&mut still),
                Target::Depth(&mut over),
            ],
            &graph,
        )
        .expect("a frame")
        .expect("an offscreen image can always be rendered into");
    frame.copy_depth(copied, &everything);
    // Its viewport, and so its scissor, is the whole image, which the pass clips.
    draw_flat(&mut frame, kept, &pipelines, &[([0, 0], size, 0.4)]);
    compare_texels(&mut frame, compare, &pipelines, to, 0.5);
    frame.submit().expect("the frame's submission");
    assert_eq!(
        lit(&mut image),
        texels(size, |x, y| 0.5 >= held(x, y)),
        "compared at 0.5"
    );
    let mut comparing = Graph::default();
    let (probes, map) = (comparing.target(0), comparing.target(1));
    let compare = (comparing.render(label!("compare")).clear(probes, BLACK))
        .sample(map)
        .add();
    let mut compared_at = |depth_image: &mut DepthImage, reference| {
        compared(
            &mut frames,
            &mut image,
            depth_image,
            &comparing,
            compare,
            map,
            &pipelines,
            reference,
        )
    };
    assert_eq!(
        compared_at(&mut over, 0.2),
        texels(size, |x, y| 0.2 >= held(x, y)),
        "compared at 0.2"
    );
    assert_eq!(
        compared_at(&mut still, 0.2),
        texels(size, |x, _| 0.2 >= first(x)),
        "the target copied from"
    );

    let refused = panics(|| {
        let mut graph = Graph::default();
        let target = graph.target(0);
        graph.copy_depth(label!("copy onto itself"), target, target);
    });
    assert!(
        refused.contains("other than the image it copies"),
        "{refused}"
    );
    // Targets nothing has written.
    let mut unwritten = DepthImage::new(&device, "unwritten", size).expect("a depth image");
    let mut other = DepthImage::new(&device, "unwritten too", size).expect("a depth image");
    let mut keeping = Graph::default();
    let target = keeping.target(0);
    let kept = keeping
        .render(label!("keep nothing"))
        .keep_depth(target)
        .add();
    let mut frame = frames
        .begin([Target::Depth(&mut unwritten)], &keeping)
        .expect("a frame")
        .expect("a depth image can always be rendered into");
    let refused = panics(|| drop(frame.render(kept)));
    assert!(refused.contains("no pass has drawn into it"), "{refused}");
    drop(frame);
    let mut copying = Graph::default();
    let (from, to) = (copying.target(0), copying.target(1));
    let copied = copying.copy_depth(label!("copy nothing"), from, to);
    let mut frame = frames
        .begin(
            [Target::Depth(&mut unwritten), Target::Depth(&mut other)],
            &copying,
        )
        .expect("a frame")
        .expect("a depth image can always be rendered into");
    let refused = panics(|| frame.copy_depth(copied, &everything));
    assert!(refused.contains("no pass has drawn into it"), "{refused}");
}

/// Uses a depth target in each way a frame can, so synchronization validation sees each draw, copy
/// and change of layout wait for the last, within a frame and across frames. It doesn't see the
/// sampling.
///
/// - Frame 1 clears and draws it, then samples it.
/// - Frame 2 copies all of a graph's depth into it, then a compute pass and a drawing pass sample
///   it.
/// - Frame 3 copies no rectangles into it and samples it. It holds what frame 2 copied.
fn depth_targets_wait_for_their_last_use_within_and_across_frames() {
    let device = device();
    let pipelines = depth_pipelines(&device);
    let size = [16, 16];
    let mut depth = DepthImage::new(&device, "used depth", size).expect("a depth image");
    let mut image = ColorImage::new(&device, 16, 16, "used depth probes").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let mut drawing = Graph::default();
    let (probes, target) = (drawing.target(0), drawing.target(1));
    let drawn = drawing.render(label!("draw depth")).depth(target).add();
    let compare = (drawing.render(label!("compare")).clear(probes, BLACK))
        .sample(target)
        .add();
    let mut copying = Graph::default();
    let (probes, map) = (copying.target(0), copying.target(1));
    let fresh = copying.depth("fresh depth", size);
    let fresh_drawn = copying
        .render(label!("draw fresh depth"))
        .depth(fresh)
        .add();
    let copied = copying.copy_depth(label!("copy depth"), fresh, map);
    let computed = copying.compute(label!("compute")).sample(map).add();
    let copied_compare = (copying.render(label!("compare")).clear(probes, BLACK))
        .sample(map)
        .add();

    let mut frame = frames
        .begin(
            [Target::Image(&mut image), Target::Depth(&mut depth)],
            &drawing,
        )
        .expect("a frame")
        .expect("an offscreen image can always be rendered into");
    draw_flat(&mut frame, drawn, &pipelines, &[([0, 0], size, 0.3)]);
    compare_texels(&mut frame, compare, &pipelines, target, 0.5);
    frame.submit().expect("the frame's submission");
    assert!(lit(&mut image).iter().all(|&lit| lit), "drawn at 0.3");
    // The graph's depth is 0.7, then 0.1. So the target shows 0.7 after the first copy, and
    // would show 0.1 if the copy of no rectangles copied any.
    let whole = [CopyRegion {
        from: [0, 0],
        to: [0, 0],
        size,
    }];
    for (regions, fresh_depth) in [(&whole[..], 0.7), (&[], 0.1)] {
        let mut frame = frames
            .begin(
                [Target::Image(&mut image), Target::Depth(&mut depth)],
                &copying,
            )
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        let flat = [([0, 0], size, fresh_depth)];
        draw_flat(&mut frame, fresh_drawn, &pipelines, &flat);
        frame.copy_depth(copied, regions);
        drop(frame.compute(computed));
        compare_texels(&mut frame, copied_compare, &pipelines, map, 0.5);
        frame.submit().expect("the frame's submission");
        let found = lit(&mut image);
        let count = regions.len();
        assert!(
            found.iter().all(|&lit| !lit),
            "{count} regions copied: at 0.7"
        );
    }
}

/// Refuses each misuse of depth targets and copies of depth.
///
/// - As frames begin: a depth target drawn into as colors, kept as colors, read back or written as
///   storage; an offscreen image drawn into as depth, or copied into or from as depth.
/// - As graphs are built: copies from a graph image of another kind than depth, or into what isn't
///   a target.
/// - As copies are recorded: rectangles of no area or past either image, and a pass that doesn't
///   copy. Each is refused before anything is recorded, so the frame goes on.
/// - A depth image of no area.
fn depth_targets_and_copies_refuse_misuse() {
    let device = device();
    let pipelines = depth_pipelines(&device);
    let size = [16, 16];
    let mut depth = DepthImage::new(&device, "misused depth", size).expect("a depth image");
    let mut image = ColorImage::new(&device, 16, 16, "misused probes").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let message = panics(|| drop(DepthImage::new(&device, "flat depth", [0, 4])));
    assert!(message.contains("an image has an area"), "{message}");

    type Build = fn(&mut Graph);
    let as_depth: [Build; 5] = [
        |graph| {
            let target = graph.target(0);
            graph.render(label!("colors")).clear(target, BLACK).add();
        },
        |graph| {
            let target = graph.target(0);
            graph.render(label!("kept")).keep(target).add();
        },
        |graph| {
            let target = graph.target(0);
            graph.read_image(label!("read back"), target);
        },
        |graph| {
            let target = graph.target(0);
            graph.compute(label!("storage")).write(target).add();
        },
        |graph| {
            let target = graph.target(0);
            graph.compute(label!("overwritten")).overwrite(target).add();
        },
    ];
    for build in as_depth {
        let mut graph = Graph::default();
        build(&mut graph);
        let message = panics(|| {
            let _ = frames.begin([Target::Depth(&mut depth)], &graph);
        });
        assert!(message.contains("target 0 is a depth image"), "{message}");
    }
    let as_colors: [Build; 2] = [
        |graph| {
            let target = graph.target(0);
            graph.render(label!("depth")).depth(target).add();
        },
        |graph| {
            let (target, fresh) = (graph.target(0), graph.depth("fresh", [16, 16]));
            graph.render(label!("fresh")).depth(fresh).add();
            graph.copy_depth(label!("copy"), fresh, target);
        },
    ];
    for build in as_colors {
        let mut graph = Graph::default();
        build(&mut graph);
        let message = panics(|| {
            let _ = frames.begin([Target::Image(&mut image)], &graph);
        });
        assert!(
            message.contains("target 0 is an offscreen image of colors"),
            "{message}"
        );
    }
    let mut graph = Graph::default();
    let (colors, target) = (graph.target(0), graph.target(1));
    graph.render(label!("colors")).clear(colors, BLACK).add();
    graph.copy_depth(label!("copy colors"), colors, target);
    let message = panics(|| {
        let targets = [Target::Image(&mut image), Target::Depth(&mut depth)];
        let _ = frames.begin(targets, &graph);
    });
    assert!(
        message.contains("target 0 is an offscreen image of colors"),
        "{message}"
    );
    let mut graph = Graph::default();
    let (target, color) = (graph.target(0), graph.color("colors", size));
    graph.render(label!("colors")).clear(color, BLACK).add();
    let message = panics(|| {
        let _ = graph.copy_depth(label!("copy"), color, target);
    });
    assert!(message.contains("or a graph image of depth"), "{message}");
    let (fresh, other) = (graph.depth("fresh", size), graph.depth("other", size));
    graph.render(label!("fresh")).depth(fresh).add();
    let message = panics(|| {
        let _ = graph.copy_depth(label!("copy"), fresh, other);
    });
    assert!(message.contains("into a depth target"), "{message}");

    let mut graph = Graph::default();
    let (probes, target) = (graph.target(0), graph.target(1));
    let fresh = graph.depth("fresh", size);
    let drawn = graph.render(label!("fresh")).depth(fresh).add();
    let copied = graph.copy_depth(label!("copy"), fresh, target);
    let compare = (graph.render(label!("compare")).clear(probes, BLACK))
        .sample(target)
        .add();
    let mut frame = frames
        .begin(
            [Target::Image(&mut image), Target::Depth(&mut depth)],
            &graph,
        )
        .expect("a frame")
        .expect("an offscreen image can always be rendered into");
    draw_flat(&mut frame, drawn, &pipelines, &[([0, 0], size, 0.3)]);
    let refused = [
        CopyRegion {
            from: [0, 0],
            to: [12, 0],
            size: [5, 1],
        },
        CopyRegion {
            from: [0, 15],
            to: [0, 0],
            size: [1, 2],
        },
        CopyRegion {
            from: [0, 0],
            to: [0, 0],
            size: [0, 4],
        },
        CopyRegion {
            from: [u32::MAX, 0],
            to: [0, 0],
            size: [2, 2],
        },
    ];
    for region in refused {
        let message = panics(|| frame.copy_depth(copied, &[region]));
        assert!(
            message.contains("but a region has an area and lies within"),
            "{region:?}: {message}"
        );
    }
    let message = panics(|| frame.copy_depth(compare, &[]));
    assert!(message.contains("doesn't copy depth"), "{message}");
    let whole = CopyRegion {
        from: [0, 0],
        to: [0, 0],
        size,
    };
    frame.copy_depth(copied, &[whole]);
    compare_texels(&mut frame, compare, &pipelines, target, 0.5);
    frame.submit().expect("the frame's submission");
    assert!(lit(&mut image).iter().all(|&lit| lit), "copied at 0.3");
}

/// Compares half a texel past a map's edges, where the comparison sampler wraps to the opposite
/// edge.
///
/// The map's left column and top row are at 0.8, and the rest at 0.2. Compared at 0.5, those read
/// 0 and the rest 1. Half a texel past the right edge, the filter takes the right column and the
/// left column equally. Half a texel before the left edge, and past the bottom edge, it takes the
/// opposite edges likewise. Each reads half lit, where clamping to the edges would read 1 or 0.
fn comparisons_wrap_round_the_maps_edges() {
    let device = device();
    let pipelines = depth_pipelines(&device);
    let middle = 8.5 / 16.0;
    // Each probe's point, and whether it's lit, unlit or half lit.
    let probes = [
        ([middle, middle], Some(true)),
        ([0.5 / 16.0, middle], Some(false)),
        ([1.0, middle], None),
        ([0.0, middle], None),
        ([middle, 1.0], None),
    ];
    let mut image =
        ColorImage::new(&device, probes.len() as u32, 1, "wrap probes").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let mut graph = Graph::default();
    let (target, map) = (graph.target(0), graph.depth("wrapped map", [16, 16]));
    let drawn = graph.render(label!("map")).depth(map).add();
    let compare = (graph.render(label!("compare")).clear(target, BLACK))
        .sample(map)
        .add();
    let mut frame = frames
        .begin([Target::Image(&mut image)], &graph)
        .expect("a frame")
        .expect("an offscreen image can always be rendered into");
    let rects = [
        ([0, 0], [1, 16], 0.8),
        ([0, 0], [16, 1], 0.8),
        ([1, 1], [15, 15], 0.2),
    ];
    draw_flat(&mut frame, drawn, &pipelines, &rects);
    let mut pass = frame
        .render(compare)
        .expect("an offscreen image is always there");
    let index = pass.sampled(map);
    pass.set_pipeline(&pipelines.point);
    for (x, ([u, v], _)) in (0..).zip(probes) {
        pass.set_viewport([x, 0], [1, 1]);
        let mut words = [0; 17];
        words[12..].copy_from_slice(&[
            index,
            COMPARISON_SAMPLER,
            f32::to_bits(u),
            f32::to_bits(v),
            f32::to_bits(0.5),
        ]);
        push_shadow(&mut pass, words);
        pass.draw(3, 1);
    }
    drop(pass);
    frame.submit().expect("the frame's submission");
    let pixels = image.read_back().expect("the image's pixels");
    // Half lit is 188 in sRGB, give or take the filter's precision.
    for (pixel, (at, lit)) in pixels.as_chunks::<4>().0.iter().zip(probes) {
        let fits = match lit {
            Some(true) => *pixel == [255; 4],
            Some(false) => *pixel == [0, 0, 0, 255],
            None => pixel[..3].iter().all(|&value| (170..=205).contains(&value)),
        };
        assert!(fits, "compared at {at:?}: {pixel:?}, expected {lit:?}");
    }
}

/// Renders the graph's own IDs beside an image over eight frames, each pass clearing them to 0,
/// and reads pixels of them back:
///
/// - frames 0 to 4: one, none, three, none and two;
/// - frame 5: sixty, then, after another pass, the four of ten more that the most a frame reads
///   leaves, then none;
/// - frames 6 and 7: none.
///
/// Each frame finds what the frame two before read, by its number. It finds none after a frame that
/// read none, like the first two frames find of frame 0. Each frame then samples the IDs from the
/// layout its reads left; frame 5 also samples between its reads.
///
/// Synchronization validation sees each copy wait for the pass before it, a pass wait for the
/// copies before it, and the host wait for the copies. A pixel outside the IDs is refused before
/// anything is recorded. A read of IDs that no pass renders is refused as the graph is built.
fn ids_read_back_two_frames_later() {
    let device = device();
    let mut image = ColorImage::new(&device, 8, 4, "read test target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let black = [0.0, 0.0, 0.0, 1.0];
    let pixels: Vec<[u32; 2]> = (0..70).map(|i| [i % 8, i / 8 % 4]).collect();
    let message = panics(|| {
        let mut unread = Graph::default();
        let unrendered = unread.ids("unrendered", [8, 4]);
        unread.read_ids(label!("too soon"), unrendered);
    });
    assert!(message.contains("before any pass writes it"), "{message}");
    // A pass that renders IDs, one that reads them, and one that samples them, as often as given.
    // With `twice`, two more reads follow the last.
    let graph_of = |times: usize, twice: bool| {
        let mut graph = Graph::default();
        let (target, ids) = (graph.target(0), graph.ids("read test IDs", [8, 4]));
        let mut passes = Vec::new();
        for _ in 0..times {
            passes.push(
                graph
                    .render(label!("ids"))
                    .clear(target, black)
                    .ids(ids)
                    .add(),
            );
            passes.push(graph.read_ids(label!("read ids"), ids));
            passes.push(
                (graph.render(label!("sample ids")))
                    .keep(target)
                    .sample(ids)
                    .add(),
            );
        }
        if twice {
            passes.push(graph.read_ids(label!("read ids"), ids));
            passes.push(graph.read_ids(label!("read ids"), ids));
        }
        (graph, ids, passes)
    };
    let once = graph_of(1, false);
    let sixth = graph_of(2, true);
    // How many IDs each frame reads.
    let counts = [1, 0, 3, 0, 2, MAX_READS, 0, 0];
    for (number, count) in (1..).zip(counts) {
        let (graph, ids, passes) = if count == MAX_READS { &sixth } else { &once };
        let mut frame = frames
            .begin([Target::Image(&mut image)], graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        assert_eq!(frame.number(), number);
        let (before, read) = frame.ids_read();
        let expected = match number {
            1 | 2 => (0, 0),
            _ => (number - 2, counts[number as usize - 3]),
        };
        assert_eq!((before, read.len()), expected, "frame {number}");
        assert!(read.iter().all(|&id| id == [0; 2]), "IDs read {read:?}");
        let mut passes = passes.iter().copied();
        let mut pass = || passes.next().expect("a pass left");
        let sample = |frame: &mut Frame<'_>, pass| {
            let drawn = frame
                .render(pass)
                .expect("an offscreen image is always there");
            let _ = drawn.sampled(*ids);
        };
        drop(frame.render(pass()));
        let read = pass();
        if number == 3 {
            let message = panics(|| {
                let _ = frame.read_ids(read, &[[8, 0]]);
            });
            assert!(message.contains("outside the 8x4 IDs"), "{message}");
        }
        if count < MAX_READS {
            let read = frame.read_ids(read, &pixels[..count]);
            assert_eq!(read.expect("a read"), count, "frame {number}");
            sample(&mut frame, pass());
        } else {
            let read_ids = |frame: &mut Frame<'_>, pass: PassId, pixels: &[[u32; 2]]| {
                frame.read_ids(pass, pixels).expect("a read")
            };
            assert_eq!(read_ids(&mut frame, read, &pixels[..60]), 60);
            sample(&mut frame, pass());
            drop(frame.render(pass()));
            assert_eq!(read_ids(&mut frame, pass(), &pixels[60..]), 4);
            sample(&mut frame, pass());
            assert_eq!(read_ids(&mut frame, pass(), &pixels[60..]), 0);
            assert_eq!(read_ids(&mut frame, pass(), &pixels[..1]), 0);
        }
        frame.submit().expect("the frame's submission");
    }
}

/// A graph's own images share memory where their uses in a frame don't overlap.
///
/// They keep what each pass left for the next, over more frames than are in flight. A color image
/// is cleared red and read back. After its last use, another is cleared blue and sampled into the
/// target. The two take no more memory than the larger. Used together, they take more.
/// Synchronization validation tracks the shared memory. It sees each first use wait for the
/// memory's last draw, clear or copy before it, in its frame or the one before.
fn the_graphs_own_images_share_memory_where_their_uses_dont_overlap() {
    let device = device();
    let spirv = sampling_spirv();
    let pipeline = sampling_pipeline(&device, &spirv);
    let mut image = ColorImage::new(&device, 2, 1, "shared test target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let (red, blue) = ([1.0, 0.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0]);
    // The red image read back, then the blue sampled. With `together`, the red is sampled with it.
    let graph_of = |together: bool| {
        let mut graph = Graph::default();
        let target = graph.target(0);
        let first = graph.color("first", [2, 1]);
        let second = graph.color("second", [2, 1]);
        let clear_red = graph.render(label!("red")).clear(first, red).add();
        let read_red = graph.read_image(label!("read red"), first);
        let clear_blue = graph.render(label!("blue")).clear(second, blue).add();
        let mut sampling = (graph.render(label!("sample")))
            .clear(target, [0.0; 4])
            .sample(second);
        if together {
            sampling = sampling.sample(first);
        }
        let sample = sampling.add();
        (graph, second, [clear_red, read_red, clear_blue, sample])
    };
    let mut bytes = Vec::new();
    for together in [false, true] {
        let (graph, second, [clear_red, read_red, clear_blue, sample]) = graph_of(together);
        for _ in 0..4 {
            let mut frame = frames
                .begin([Target::Image(&mut image)], &graph)
                .expect("a frame")
                .expect("an offscreen image can always be rendered into");
            let number = frame.number();
            drop(frame.render(clear_red));
            frame.read_image(read_red).expect("a read");
            drop(frame.render(clear_blue));
            let mut pass = (frame.render(sample)).expect("an offscreen image is always there");
            pass.set_pipeline(&pipeline);
            for x in 0..2 {
                pass.set_viewport([x, 0], [1, 1]);
                // In the order `sample.slang` takes them: the image, a sampler, its level and a
                // point of it.
                let words = [
                    pass.sampled(second),
                    Sampler::NearestClamp.index(),
                    0.0f32.to_bits(),
                    (x as f32 * 0.5 + 0.25).to_bits(),
                    0.5f32.to_bits(),
                ];
                pass.push_constants(&words.map(u32::to_ne_bytes).concat());
                pass.draw(3, 1);
            }
            drop(pass);
            frame.submit().expect("the frame's submission");
            let read = frames.image_read(number).expect("a wait for the frame");
            let read = read.expect("the frame read the red image back");
            let mut pixels = [0; 8];
            read.read_into(&mut pixels).expect("the pixels");
            assert_eq!(pixels, [255, 0, 0, 255].repeat(2)[..], "frame {number}");
        }
        let pixels = image.read_back().expect("the image's pixels");
        assert_eq!(pixels, [0, 0, 255, 255].repeat(2), "the blue image sampled");
        bytes.push(frames.transient_bytes());
    }
    let [apart, together] = bytes[..] else {
        unreachable!("one for each graph");
    };
    assert!(
        0 < apart && apart < together,
        "images used apart hold {apart} bytes, and used together {together}"
    );
}

/// Depth and colors take turns in the same memory, over more frames than are in flight.
///
/// A pass tests and writes depth. A later pass clears colors blue in the depth's memory, and the
/// last samples them into the target. Synchronization validation sees each first use wait for what
/// the other image left in the memory. It also sees each first use wait for what its own uses left
/// a frame before, of other stages and accesses than the other's.
fn depth_and_colors_take_turns_in_memory() {
    let device = device();
    let spirv = sampling_spirv();
    let pipeline = sampling_pipeline(&device, &spirv);
    let mut image = ColorImage::new(&device, 2, 1, "turns test target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let mut graph = Graph::default();
    let target = graph.target(0);
    let depth = graph.depth("depth", [2, 1]);
    let colors = graph.color("colors", [2, 1]);
    let tested = (graph.render(label!("depth")))
        .clear(target, [0.0; 4])
        .depth(depth)
        .add();
    let blue = (graph.render(label!("blue")))
        .clear(colors, [0.0, 0.0, 1.0, 1.0])
        .add();
    let sample = graph
        .render(label!("sample"))
        .keep(target)
        .sample(colors)
        .add();
    for _ in 0..4 {
        let mut frame = frames
            .begin([Target::Image(&mut image)], &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        drop(frame.render(tested));
        drop(frame.render(blue));
        let mut pass = (frame.render(sample)).expect("an offscreen image is always there");
        pass.set_pipeline(&pipeline);
        // In the order `sample.slang` takes them: the image, a sampler, its level and a point of
        // it.
        let words = [
            pass.sampled(colors),
            Sampler::NearestClamp.index(),
            0.0f32.to_bits(),
            0.5f32.to_bits(),
            0.5f32.to_bits(),
        ];
        pass.push_constants(&words.map(u32::to_ne_bytes).concat());
        pass.draw(3, 1);
        drop(pass);
        frame.submit().expect("the frame's submission");
    }
    let pixels = image.read_back().expect("the image's pixels");
    assert_eq!(pixels, [0, 0, 255, 255].repeat(2), "the blue image sampled");
}

/// Declaring an image anew, at another size, or letting one go stale keeps the other images made.
///
/// The kept image keeps its bindless slot, which a remade image wouldn't: retired slots wait for
/// their frames. The new image of another size takes the block of the one it replaces if it fits.
/// Synchronization validation sees each image's first use in reused memory wait for the last clear
/// there, but not for the sampling.
fn images_declared_anew_keep_those_made() {
    let device = device();
    let mut image = ColorImage::new(&device, 2, 1, "anew test target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    // Clears "kept", and "other" of `other` texels a side if any, then samples them.
    let graph_of = |other: Option<u32>| {
        let mut graph = Graph::default();
        let target = graph.target(0);
        let kept = graph.color("kept", [64, 64]);
        let mut passes = vec![graph.render(label!("kept")).clear(kept, [1.0; 4]).add()];
        let other = other.map(|side| graph.color("other", [side, side]));
        if let Some(other) = other {
            let clear = graph.render(label!("other")).clear(other, [1.0; 4]);
            passes.push(clear.add());
        }
        let mut sampling = (graph.render(label!("sample")))
            .clear(target, [0.0; 4])
            .sample(kept);
        if let Some(other) = other {
            sampling = sampling.sample(other);
        }
        passes.push(sampling.add());
        (graph, kept, passes)
    };
    // The kept image's slot, and the bytes the frame's images hold.
    let mut run = |(graph, kept, passes): &(Graph, gg_gpu::ImageId, Vec<PassId>)| {
        let mut frame = frames
            .begin([Target::Image(&mut image)], graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        let (&sample, rest) = passes.split_last().expect("a sampling pass");
        for &pass in rest {
            drop(frame.render(pass));
        }
        let pass = frame
            .render(sample)
            .expect("an offscreen image is always there");
        let slot = pass.sampled(*kept);
        drop(pass);
        frame.submit().expect("the frame's submission");
        (slot, frames.transient_bytes())
    };
    let (alone, larger, smaller) = (graph_of(None), graph_of(Some(64)), graph_of(Some(32)));
    let (slot, one) = run(&alone);
    let (with_other, two) = run(&larger);
    assert_eq!(with_other, slot, "the kept image kept as another came");
    assert!(two > one, "the other image takes a block of its own");
    let (resized, bytes) = run(&smaller);
    assert_eq!(resized, slot, "the kept image kept as the other shrank");
    assert_eq!(bytes, two, "the smaller image takes the larger's block");
    for frame in 0..=UNDECLARED_FRAMES {
        let (kept, _) = run(&alone);
        assert_eq!(kept, slot, "the kept image kept {frame} frames on");
    }
    assert_eq!(run(&alone), (slot, one), "the stale image's block retired");
}

/// A graph's own image that frames stop declaring frees its memory after [`UNDECLARED_FRAMES`].
///
/// Two images, sampled together, each take memory of their own. Once frames declare only one,
/// both stay for [`UNDECLARED_FRAMES`] frames less one, then the other's memory goes. Declared
/// every other frame, both images stay. Synchronization validation sees the remade images' first
/// uses follow the retired ones' clears, but not their sampling.
fn images_left_undeclared_free_their_memory() {
    let device = device();
    let mut image = ColorImage::new(&device, 2, 1, "undeclared test target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    // Clears "kept", and "dropped" if `both`, then samples them while clearing the target.
    let graph_of = |both: bool| {
        let mut graph = Graph::default();
        let target = graph.target(0);
        let kept = graph.color("kept", [64, 64]);
        let mut passes = vec![graph.render(label!("kept")).clear(kept, [1.0; 4]).add()];
        let dropped = both.then(|| graph.color("dropped", [64, 64]));
        if let Some(dropped) = dropped {
            passes.push(
                graph
                    .render(label!("dropped"))
                    .clear(dropped, [1.0; 4])
                    .add(),
            );
        }
        let mut sampling = (graph.render(label!("sample")))
            .clear(target, [0.0; 4])
            .sample(kept);
        if let Some(dropped) = dropped {
            sampling = sampling.sample(dropped);
        }
        passes.push(sampling.add());
        (graph, passes)
    };
    let (both, one) = (graph_of(true), graph_of(false));
    let mut run = |(graph, passes): &(Graph, Vec<PassId>)| {
        let mut frame = frames
            .begin([Target::Image(&mut image)], graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        for &pass in passes {
            drop(frame.render(pass));
        }
        frame.submit().expect("the frame's submission");
        frames.transient_bytes()
    };
    run(&both);
    let together = run(&both);
    for frame in 1..UNDECLARED_FRAMES {
        assert_eq!(run(&one), together, "undeclared for {frame} frames");
    }
    let alone = run(&one);
    assert!(
        0 < alone && alone < together,
        "one image holds {alone} bytes, and two used together {together}"
    );
    assert_eq!(run(&both), together, "the image declared again");
    for frame in 0..UNDECLARED_FRAMES * 2 {
        let graph = if frame % 2 == 0 { &one } else { &both };
        assert_eq!(run(graph), together, "toggled for {frame} frames");
    }
}

/// Frames that hold an image show it as an earlier frame left it, and let go of nothing.
///
/// A frame clears "shown" blue, with other images and a buffer before it. More frames than
/// [`UNDECLARED_FRAMES`] then hold it and declare only an image of their own, whose uses the shown
/// image's overlap. Each shows blue. The frames' memory stays, so the next frame that declares it
/// all makes nothing again. An image isn't held once another used its memory, or before any frame
/// drew it. Synchronization validation sees each clear and change of layout wait for the last, but
/// not the sampling.
fn held_images_show_as_an_earlier_frame_left_them() {
    const SIZE: [u32; 2] = [64, 64];
    let device = device();
    let spirv = sampling_spirv();
    let pipeline = sampling_pipeline(&device, &spirv);
    let mut image = ColorImage::new(&device, 2, 1, "held test target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    assert!(!frames.holds("shown", SIZE), "no frame drew it");
    // Both graphs clear their images, then sample the shown one into the target. With `after`, two
    // images used together come after, which take the memory of the two HDR images before them.
    let drawn = |after: bool| {
        let mut graph = Graph::default();
        let target = graph.target(0);
        let before = graph.hdr("before", SIZE);
        let shown = graph.hdr("shown", SIZE);
        let over = graph.color("over", SIZE);
        let first = graph.render(label!("before")).clear(before, [1.0; 4]).add();
        let blue = [0.0, 0.0, 1.0, 1.0];
        let blue = (graph.render(label!("shown")).sample(before)).clear(shown, blue);
        let blue = blue.add();
        let second = graph.render(label!("over")).clear(over, [1.0; 4]).add();
        let sample = graph.render(label!("sample")).clear(target, [0.0; 4]);
        let sample = sample.sample(shown).sample(over).add();
        let mut passes = vec![first, blue, second, sample];
        if after {
            let images = ["after 0", "after 1"].map(|name| graph.hdr(name, SIZE));
            let clear = graph.render(label!("after")).clear(images[0], [1.0; 4]);
            passes.push(clear.add());
            let clear = graph.render(label!("after")).clear(images[1], [1.0; 4]);
            passes.push(clear.sample(images[0]).add());
        }
        (graph, shown, sample, passes)
    };
    let held = || {
        let mut graph = Graph::default();
        let target = graph.target(0);
        let shown = graph.held("shown", SIZE);
        let over = graph.color("over", SIZE);
        let second = graph.render(label!("over")).clear(over, [0.0; 4]).add();
        let sample = graph.render(label!("sample")).clear(target, [0.0; 4]);
        let sample = sample.sample(shown).sample(over).add();
        (graph, shown, sample, vec![second, sample])
    };
    let run = |frames: &mut Frames,
               image: &mut ColorImage,
               graph: &(Graph, gg_gpu::ImageId, PassId, Vec<PassId>)| {
        let (graph, shown, sample, passes) = graph;
        let mut frame = frames
            .begin([Target::Image(image)], graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        let mut slot = 0;
        for &pass in passes {
            let mut recorded = frame.render(pass).expect("an image that's always there");
            if pass == *sample {
                slot = recorded.sampled(*shown);
                recorded.set_pipeline(&pipeline);
                // In the order `sample.slang` takes them: the image, a sampler, its level and a
                // point of it.
                let words = [
                    slot,
                    Sampler::NearestClamp.index(),
                    0.0f32.to_bits(),
                    0.5f32.to_bits(),
                    0.5f32.to_bits(),
                ];
                recorded.push_constants(&words.map(u32::to_ne_bytes).concat());
                recorded.draw(3, 1);
            }
        }
        frame.submit().expect("the frame's submission");
        let pixels = image.read_back().expect("the image's pixels");
        assert_eq!(pixels, [0, 0, 255, 255].repeat(2), "the blue image sampled");
        (slot, frames.transient_bytes())
    };
    let made = run(&mut frames, &mut image, &drawn(false));
    for frame in 0..UNDECLARED_FRAMES * 2 {
        assert!(frames.holds("shown", SIZE), "held for {frame} frames");
        let shown = run(&mut frames, &mut image, &held());
        assert_eq!(shown, made, "held for {frame} frames");
    }
    assert!(!frames.holds("shown", [32, 32]), "another size");
    assert_eq!(run(&mut frames, &mut image, &drawn(false)), made, "after");
    assert_eq!(run(&mut frames, &mut image, &drawn(true)), made, "shared");
    assert!(
        !frames.holds("shown", SIZE),
        "an image drawn after it took its memory"
    );
    let message = panics(|| drop(frames.begin([Target::Image(&mut image)], &held().0)));
    assert!(message.contains("no frame before left it"), "{message}");
}

/// The frame two later finds how long a frame's passes took on the GPU.
///
/// That later frame reuses the frame's resources. The time runs from the first pass's beginning to
/// the last's end. No time is found before then.
fn frames_time_their_passes_on_the_gpu() {
    let device = device();
    let mut image = ColorImage::new(&device, 64, 64, "timed test target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let once = clearing(1, [0.0, 1.0, 0.0, 1.0]);
    let mut twice = Graph::default();
    let target = twice.target(0);
    let passes: Vec<PassId> = (0..2)
        .map(|_| twice.render(label!("timed")).clear(target, [0.0; 4]).add())
        .collect();
    let twice = (twice, passes);
    for number in 1..=4 {
        let (graph, passes) = if number % 2 == 0 { &twice } else { &once };
        let mut frame = frames
            .begin([Target::Image(&mut image)], graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        for &pass in passes {
            drop(frame.render(pass));
        }
        frame.submit().expect("the frame's submission");
        let timed = frames.gpu_time();
        // As frame 3 began, it read frame 1's timestamps.
        assert_eq!(
            timed.is_some(),
            number >= 3,
            "after frame {number}: {timed:?}"
        );
    }
}

/// While a compute pass runs long, the wait's `gpu.slow_wait` names it. Its stage has most of the
/// frame's GPU time: on lavapipe, a busy CPU holds up the short stages for some 30 ms each.
///
/// The marks and the stages' timestamps come between passes that compute and passes that draw.
fn a_slow_pass_is_named_and_its_stage_timed(log: &Path) {
    let device = device();
    let spirv = spirv("spin", &[("main", "compute")]);
    let spin = ComputePipeline::new(&device, "spin", &spirv, c"main").expect("a pipeline");
    let mut image = ColorImage::new(&device, 64, 64, "slow test target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    frames.time_stages(true);
    frames.mark_passes().expect("the marks' memory");
    let mut graph = Graph::default();
    let (target, spun) = (graph.target(0), graph.buffer("test spun", 4));
    let mut add = |stage, slow| {
        graph.stage(stage);
        let compute = graph.compute(slow).write_buffer(spun).add();
        let draw = graph.render(label!("test draw")).clear(target, [0.0; 4]);
        (compute, draw.add())
    };
    let passes = [
        add("before", label!("test quick")),
        add("during", label!("test slow")),
        add("after", label!("test last")),
    ];
    for _ in 0..3 {
        let mut frame = frames
            .begin([Target::Image(&mut image)], &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        for ((compute, draw), turns) in passes.into_iter().zip([1, 20_000_000, 1]) {
            let mut pass = frame.compute(compute);
            pass.set_pipeline(&spin);
            let push = [pass.address(spun), turns];
            pass.push_constants(&push.map(u64::to_ne_bytes).concat());
            pass.dispatch([1, 1, 1]);
            drop(pass);
            drop(frame.render(draw));
        }
        frame.submit().expect("the frame's submission");
        harness::settle_slowly(&mut frames, Duration::from_millis(10)).expect("the frame's end");
    }
    let log = std::fs::read_to_string(log).expect("the JSON log");
    let named =
        |line: &str| line.contains("gpu.slow_wait") && line.contains(r#"test slow\" of frame"#);
    assert!(
        log.lines().any(named),
        "no warning names the slow pass, by itself or as the last of a run"
    );
    let stages = frames.stage_times();
    let whole = frames.gpu_time().expect("the first frame's time");
    let names: Vec<&str> = stages.iter().map(|&(name, _)| name).collect();
    assert_eq!(names, ["before", "during", "after"]);
    let sum: Duration = stages.iter().map(|&(_, time)| time).sum();
    assert!(sum.abs_diff(whole) < whole / 100, "{stages:?} of {whole:?}");
    assert!(stages[1].1 > whole / 2, "{stages:?} of {whole:?}");
}

/// Streamed textures can be written over on every upload path the GPU has.
///
/// On `path`, it streams a texture, one with mip levels and a buffer in a frame, each whole in
/// one part. It then writes over a pixel of the texture in each of the two frames after the one
/// that shows it, more frames than are in flight.
///
/// - Validation checks the layout each path leaves the texture in against the one the write starts
///   from. It doesn't check that for what the bindless sets sample.
/// - Validation checks the levels' copies against each level's size and the staged bytes.
/// - A write to a texture whose slot shows a stand-in is refused before anything is recorded.
fn streamed_textures_can_be_written_over_on_every_path(path: UploadPath) {
    let Some(device) = device_uploading_by(path) else {
        return;
    };
    let mut image = ColorImage::new(&device, 4, 4, "fill test target").expect("an image");
    let format = TextureFormat::Rgba8Srgb;
    let mut stand_in = stand_in(&device, "fill test stand-in");
    let texture = Texture::placed(&device, 1, &stand_in, "streamed test texture");
    let mut texture = texture.expect("a texture");
    // 5x3, 2x1 and 1x1.
    let levels = Texture::placed(&device, 2, &stand_in, "mipmapped test texture");
    let mut levels = levels.expect("a texture");
    let mut buffer = GpuBuffer::new(&device, 64, "streamed test buffer").expect("a buffer");
    let mut frames = Frames::new(&device).expect("frames");
    let (graph, passes) = clearing(1, [0.0, 0.0, 0.0, 1.0]);
    let mut writes = 0;
    for i in 0..20 {
        let mut frame = frames
            .begin([Target::Image(&mut image)], &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        if i == 0 {
            write_stand_in(&mut frame, &mut stand_in);
            let message = panics(|| {
                let _ = frame.write_texture(&mut texture, [0, 0], [1, 1], &[0; 4]);
            });
            assert!(message.contains("shows a stand-in"), "{message}");
            texture.refill(8, 2, format, false).expect("an image");
            stream_whole(&mut frame, &mut texture, &[255; 8 * 2 * 4]);
            levels.refill(5, 3, format, true).expect("an image");
            stream_whole(&mut frame, &mut levels, &[127; (5 * 3 + 2 + 1) * 4]);
            let copied = frame.stream_buffer(&mut buffer, &[7; 64], u64::MAX);
            assert_eq!(copied.expect("a copy"), 64);
        }
        let shown = frame.finish_texture(&mut texture).expect("a finish");
        frame.finish_texture(&mut levels).expect("a finish");
        frame.finish_buffer(&mut buffer).expect("a finish");
        if shown && writes < 2 {
            let write = frame.write_texture(&mut texture, [writes, 0], [1, 1], &[0; 4]);
            write.expect("a write");
            writes += 1;
        }
        drop(frame.render(passes[0]));
        frame.submit().expect("the frame's submission");
        if writes == 2 && i >= 2 {
            break;
        }
    }
    assert_eq!(
        writes, 2,
        "uploading by {path}: the texture was never shown"
    );
    assert_eq!(texture.size(), [8, 2]);
    drop((frames, texture, levels, buffer, stand_in, image, device));
}

/// BC7 textures stream and decode on every upload path the GPU has.
///
/// On `path`, it streams BC7 textures in a frame, each whole in one part:
///
/// - One of 13x5 pixels, whose 4 by 2 blocks reach past its sides.
/// - One of 13x5 with its mip levels, 6x2, 3x1 and 1x1. Copies and validation check these against
///   each level's blocks and the staged bytes.
/// - One of a pixel.
///
/// Each block is solid in a color of its own. The GPU samples each texture in the frame that shows
/// them and the two after. It finds each block decoded in its level and place. A write to a BC7
/// texture is refused before anything is recorded.
fn bc7_textures_stream_and_decode_on_every_path(path: UploadPath) {
    let Some(device) = device_uploading_by(path) else {
        return;
    };
    let spirv = sampling_spirv();
    let pipeline = sampling_pipeline(&device, &spirv);
    let format = TextureFormat::Bc7Srgb;
    let cases = [
        ("bc7 single level", [13, 5], false),
        ("bc7 chain", [13, 5], true),
        ("bc7 pixel", [1, 1], true),
    ];
    let mut stand_in = stand_in(&device, "bc7 stand-in");
    let mut textures = Vec::new();
    let mut images = Vec::new();
    let mut fills = Vec::new();
    for (slot, (name, size, mipmapped)) in (0..).zip(cases) {
        let texture = Texture::placed(&device, slot, &stand_in, name);
        let mut texture = texture.expect("a texture");
        texture
            .refill(size[0], size[1], format, mipmapped)
            .expect("an image");
        textures.push(texture);
        let fill = bc7_blocks(size, mipmapped);
        assert_eq!(fill.0.len() as u64, format.bytes(size, mipmapped), "{name}");
        let image = ColorImage::new(&device, fill.1.len() as u32, 1, "bc7 probes");
        images.push(image.expect("an image"));
        fills.push(fill);
    }
    let mut frames = Frames::new(&device).expect("frames");
    let (graph, passes) = clearing(images.len(), [0.0; 4]);
    let mut shown_at = None;
    for i in 0..20 {
        let mut frame = frames
            .begin(images.iter_mut().map(Target::Image), &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        if i == 0 {
            write_stand_in(&mut frame, &mut stand_in);
            for (texture, (pixels, _)) in textures.iter_mut().zip(&fills) {
                stream_whole(&mut frame, texture, pixels);
            }
        }
        let mut shown = true;
        for texture in &mut textures {
            shown &= frame.finish_texture(texture).expect("a finish");
        }
        if shown && shown_at.is_none() {
            shown_at = Some(i);
            let message = panics(|| {
                let _ = frame.write_texture(&mut textures[0], [0, 0], [1, 1], &[0; 4]);
            });
            assert!(
                message.contains("compressed texture is streamed"),
                "{message}"
            );
        }
        for (&pass, (texture, (_, probes))) in passes.iter().zip(textures.iter().zip(&fills)) {
            draw_probes(&mut frame, pass, &pipeline, texture, probes, None);
        }
        frame.submit().expect("the frame's submission");
        for ((image, (_, probes)), (name, ..)) in images.iter_mut().zip(&fills).zip(cases) {
            let what = format!("{name}, uploading by {path}, frame {i}");
            match shown_at {
                Some(_) => check_probes(image, probes, &what),
                None => check_probes(image, &white_probes(probes), &what),
            }
        }
        if shown_at.is_some_and(|at| i >= at + 2) {
            break;
        }
    }
    assert!(shown_at.is_some(), "uploading by {path}: never shown");
    drop((frames, textures, images, stand_in, pipeline, device));
}

/// A texture refills between RGBA8 and BC7 on every upload path the GPU has.
///
/// On `path`, it refills one texture in turn, each image streamed whole in a frame: RGBA8 of
/// 2x2, BC7 of 13x5 with mip levels, RGBA8 of 5x3 with mip levels, then BC7 of 4x4 and of a pixel.
/// Each refill makes the image anew in its format, and validation checks the copies against that
/// format. The GPU samples the image before until the frame that shows the new one, and the new
/// one from then. Pixels of another format's size are refused before anything changes.
fn textures_refill_between_rgba8_and_bc7_on_every_path(path: UploadPath) {
    let Some(device) = device_uploading_by(path) else {
        return;
    };
    let spirv = sampling_spirv();
    let pipeline = sampling_pipeline(&device, &spirv);
    let (rgba8, bc7) = (TextureFormat::Rgba8Srgb, TextureFormat::Bc7Srgb);
    let steps = [
        (rgba8, [2, 2], false),
        (bc7, [13, 5], true),
        (rgba8, [5, 3], true),
        (bc7, [4, 4], false),
        (bc7, [1, 1], false),
    ];
    // Wide enough for the most probes a step has, the 12 of 13x5's blocks in four levels.
    let mut image = ColorImage::new(&device, 12, 1, "refill probes").expect("an image");
    let mut stand_in = stand_in(&device, "refill stand-in");
    let texture = Texture::placed(&device, 5, &stand_in, "refilled format test texture");
    let mut texture = texture.expect("a texture");
    let mut frames = Frames::new(&device).expect("frames");
    let (graph, passes) = clearing(1, [0.0; 4]);
    // What the slot showed before the step, to sample until the step's image is shown.
    let mut before: Option<([u32; 2], Vec<Probe>)> = None;
    for (i, (format, size, mipmapped)) in steps.into_iter().enumerate() {
        let (pixels, probes) = if format == bc7 {
            bc7_blocks(size, mipmapped)
        } else {
            rgba8_levels(size, mipmapped)
        };
        texture
            .refill(size[0], size[1], format, mipmapped)
            .expect("an image");
        let mut shown = false;
        for frame_in_step in 0..20 {
            let mut frame = frames
                .begin([Target::Image(&mut image)], &graph)
                .expect("a frame")
                .expect("an offscreen image can always be rendered into");
            if i == 0 && frame_in_step == 0 {
                write_stand_in(&mut frame, &mut stand_in);
            }
            if frame_in_step == 0 {
                // Pixels of RGBA8's size for BC7's, and of BC7's for RGBA8's. A 2x2 texture
                // takes 16 bytes in both.
                let other = if format == bc7 { rgba8 } else { bc7 };
                let wrong = vec![0; other.bytes(size, mipmapped) as usize];
                if wrong.len() != pixels.len() {
                    let message = panics(|| {
                        let _ = frame.stream_texture(&mut texture, &wrong, u64::MAX);
                    });
                    assert!(message.contains("don't fill"), "{message}");
                }
                stream_whole(&mut frame, &mut texture, &pixels);
            }
            shown = frame.finish_texture(&mut texture).expect("a finish");
            let (expected, what) = match (&before, shown) {
                (_, true) => (&probes, "shown"),
                (Some((_, probes)), false) => (probes, "before"),
                (None, false) => (&white_probes(&probes), "the stand-in"),
            };
            draw_probes(&mut frame, passes[0], &pipeline, &texture, expected, None);
            frame.submit().expect("the frame's submission");
            let what = format!("{format:?} {size:?}, uploading by {path}, step {i}, {what}");
            check_probes(&mut image, expected, &what);
            if shown {
                break;
            }
        }
        assert!(shown, "uploading by {path}: step {i} never shown");
        assert_eq!(texture.size(), size);
        before = Some((size, probes));
    }
    drop((frames, texture, stand_in, image, pipeline, device));
}

/// Streams a 64x64 texture with mip levels, 21,844 bytes, and a buffer of 4,096 bytes of indices
/// on `path`, a part a frame, within budgets of 4 KiB and 1 KiB.
///
/// - Each part keeps within its budget, in whole rows. The texture takes six parts: four of 16
///   rows of its first level, its second level whole, and its five smaller levels together.
///   Validation checks the parts against the levels and the staged bytes.
/// - The GPU samples the slot's white stand-in until the frame that shows the texture, then its
///   levels. On the graphics queue or the host, that frame is the last part's. On a transfer
///   queue, it is a later one, because no frame waits for the transfer queue's copies.
/// - The buffer draws the probes by its indices from the frame that takes it. Like the texture,
///   that frame is at the earliest the last part's.
/// - Then the texture is hidden behind the stand-in, which the next frames sample. An image is
///   streamed into it again and hidden after its first part, whose copies may still run. Another
///   is streamed whole, handed over on the transfer queue, and discarded in the next frame before
///   it's shown. The frames go on, with validation silent.
fn textures_and_buffers_stream_by_parts_on_every_path(path: UploadPath) {
    const BUDGET: u64 = 4096;
    let Some(device) = device_uploading_by(path) else {
        return;
    };
    let spirv = sampling_spirv();
    let pipeline = sampling_pipeline(&device, &spirv);
    let format = TextureFormat::Rgba8Srgb;
    let mut stand_in = stand_in(&device, "parts stand-in");
    let texture = Texture::placed(&device, 3, &stand_in, "streamed by parts");
    let mut texture = texture.expect("a texture");
    let (pixels, probes) = rgba8_levels([64, 64], true);
    let total = pixels.len() as u64;
    let white = white_probes(&probes);
    let image = ColorImage::new(&device, probes.len() as u32, 1, "parts probes");
    let mut image = image.expect("an image");
    let mut buffer = GpuBuffer::new(&device, 4096, "streamed indices").expect("a buffer");
    let indices: Vec<u8> = (0..1024u32).flat_map(|i| (i % 3).to_ne_bytes()).collect();
    texture.refill(64, 64, format, true).expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let (graph, passes) = clearing(1, [0.0; 4]);
    let (mut texture_copied, mut buffer_copied) = (0, 0);
    let (mut texture_parts, mut buffer_parts) = (0, 0);
    let (mut shown_at, mut taken_at) = (None, None);
    let mut hidden_at = None;
    for i in 0..40 {
        let mut frame = frames
            .begin([Target::Image(&mut image)], &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        if i == 0 {
            write_stand_in(&mut frame, &mut stand_in);
        }
        // The image streamed whole in the frame before, and handed over on the transfer
        // queue, is discarded before the frame could show it.
        let discarded = hidden_at.is_some_and(|at| i == at + 4);
        if discarded {
            assert_eq!(texture.streamed(), total);
            texture.discard();
            assert_eq!((texture.streamed(), texture.size()), (0, [0, 0]));
        }
        if texture_copied < total {
            let copied = frame.stream_texture(&mut texture, &pixels, BUDGET);
            let copied = copied.expect("a copy");
            assert!(
                copied <= BUDGET,
                "{copied} bytes, past the budget, by {path}"
            );
            texture_copied += copied;
            texture_parts += 1;
        }
        if buffer_copied < 4096 {
            let copied = frame.stream_buffer(&mut buffer, &indices, BUDGET / 4);
            let copied = copied.expect("a copy");
            assert_eq!(copied, 1024, "by {path}");
            buffer_copied += copied;
            buffer_parts += 1;
        }
        let shown = frame.finish_texture(&mut texture).expect("a finish");
        assert!(!(discarded && shown), "nothing left to show");
        if shown && shown_at.is_none() {
            shown_at = Some(i);
            assert_eq!(
                texture_copied, total,
                "shown before its last part, by {path}"
            );
        }
        let taken = frame.finish_buffer(&mut buffer).expect("a finish");
        if taken && taken_at.is_none() {
            taken_at = Some(i);
            assert_eq!(buffer_copied, 4096, "taken before its last part, by {path}");
        }
        // Once shown and sampled, it is hidden. Then it is streamed into again and hidden
        // mid-stream.
        let hide = shown_at.is_some_and(|at| i == at + 2);
        if hide {
            frame.hide_texture(&mut texture, &stand_in);
            hidden_at = Some(i);
            assert_eq!(texture.size(), [0, 0]);
        }
        if hidden_at.is_some_and(|at| i == at + 2) {
            texture.refill(64, 64, format, true).expect("an image");
            let copied = frame.stream_texture(&mut texture, &pixels, BUDGET);
            assert_eq!(copied.expect("a copy"), BUDGET);
            assert_eq!(texture.streamed(), BUDGET);
            frame.hide_texture(&mut texture, &stand_in);
            assert_eq!(texture.streamed(), 0);
        }
        // Streamed whole, and handed over on the transfer queue, for the next frame to
        // discard before it could be shown.
        if hidden_at.is_some_and(|at| i == at + 3) {
            texture.refill(64, 64, format, true).expect("an image");
            stream_whole(&mut frame, &mut texture, &pixels);
        }
        let expected = if shown && !hide && hidden_at.is_none() {
            &probes
        } else {
            &white
        };
        draw_probes(
            &mut frame,
            passes[0],
            &pipeline,
            &texture,
            expected,
            taken.then_some(&buffer),
        );
        frame.submit().expect("the frame's submission");
        let what = format!("uploading by {path}, frame {i}");
        check_probes(&mut image, expected, &what);
        if hidden_at.is_some_and(|at| i >= at + 6) {
            break;
        }
    }
    let shown_at = shown_at.unwrap_or_else(|| panic!("by {path}: never shown"));
    let taken_at = taken_at.unwrap_or_else(|| panic!("by {path}: never taken"));
    assert_eq!((texture_parts, buffer_parts), (6, 4), "by {path}");
    match path {
        UploadPath::TransferQueue => {
            assert!(
                shown_at > 5 && taken_at > 3,
                "by {path}: {shown_at}, {taken_at}"
            );
        }
        UploadPath::HostImageCopy | UploadPath::GraphicsQueue => {
            assert_eq!((shown_at, taken_at), (5, 3), "by {path}");
        }
    }
    drop((frames, texture, buffer, stand_in, image, pipeline, device));
}

/// A frame shows a streamed texture's image only before its passes.
///
/// It streams an image into a texture, then in each frame after, begins a pass before finishing
/// the texture. Once the copies are done, the frame refuses to show the image after the pass,
/// because the pass would sample it before it's ready. The refusal comes before anything changes.
/// The frame still submits, and the next frame shows the image before its passes.
fn textures_come_to_show_images_before_the_frames_passes() {
    let device = device();
    let mut image = ColorImage::new(&device, 4, 4, "refill test target").expect("an image");
    let format = TextureFormat::Rgba8Srgb;
    let mut stand_in = stand_in(&device, "refill test stand-in");
    let texture = Texture::placed(&device, 4, &stand_in, "refilled test texture");
    let mut texture = texture.expect("a texture");
    let mut frames = Frames::new(&device).expect("frames");
    let (graph, passes) = clearing(1, [0.0, 0.0, 0.0, 1.0]);
    let mut refused = false;
    for i in 0..20 {
        let mut frame = frames
            .begin([Target::Image(&mut image)], &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        if i == 0 {
            write_stand_in(&mut frame, &mut stand_in);
            texture.refill(3, 1, format, false).expect("an image");
            stream_whole(&mut frame, &mut texture, &[127; 3 * 4]);
        }
        if refused {
            let shown = frame.finish_texture(&mut texture).expect("a finish");
            assert!(shown, "shown before the next frame's passes");
            assert_eq!(texture.size(), [3, 1]);
            drop(frame.render(passes[0]));
            frame.submit().expect("the frame's submission");
            break;
        }
        drop(frame.render(passes[0]));
        match tries(|| frame.finish_texture(&mut texture)) {
            Ok(Ok(false)) => {}
            Ok(Ok(true)) => panic!("shown after the frame's pass"),
            Ok(Err(error)) => panic!("{error:#}"),
            Err(message) => {
                assert!(message.contains("before the frame's passes"), "{message}");
                assert_eq!(texture.size(), [0, 0], "a refused finish changes nothing");
                refused = true;
            }
        }
        frame.submit().expect("the frame's submission");
    }
    assert!(refused, "the copies never finished");
}

/// Stand-ins' images live while slots show them.
///
/// It drops a placed texture's stand-in a frame after writing it, and a hidden texture's stand-in
/// in the frame that hides it. Each slot holds its stand-in's image and draws white in every frame
/// after, with validation silent. That lasts until the slot shows an image of its own, and the
/// stand-in's image goes. Blue textures of the stand-ins' size are made once each stand-in's
/// frames finish. So memory freed too soon is taken and written over, rather than left reading
/// white.
fn stand_ins_live_while_slots_show_them() {
    let device = device();
    let pipeline = sampling_pipeline(&device, &sampling_spirv());
    let probe = |expected| {
        [Probe {
            level: 0,
            uv: [0.5, 0.5],
            expected,
        }]
    };
    let mut image = ColorImage::new(&device, 1, 1, "stand-in probes").expect("an image");
    let mut dropped = Some(stand_in(&device, "dropped stand-in"));
    let placed = Texture::placed(&device, 8, dropped.as_ref().expect("made"), "stood in for");
    let mut placed = placed.expect("a texture");
    let mut frames = Frames::new(&device).expect("frames");
    let (graph, passes) = clearing(1, [0.0; 4]);
    let red = [255, 0, 0, 255];
    let (mut shown, mut hidden_at) = (false, None);
    let mut reusing = Vec::new();
    for i in 0..24 {
        let mut frame = frames
            .begin([Target::Image(&mut image)], &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        match i {
            0 => write_stand_in(&mut frame, dropped.as_mut().expect("made")),
            1 => drop(dropped.take()),
            6 => {
                placed
                    .refill(1, 1, TextureFormat::Rgba8Srgb, false)
                    .expect("an image");
                stream_whole(&mut frame, &mut placed, &red);
            }
            _ => {}
        }
        if i >= 6 && hidden_at.is_none() {
            shown = frame.finish_texture(&mut placed).expect("a finish");
        }
        // Two frames after it shows its own image, it is hidden behind a stand-in dropped at once.
        if shown && hidden_at.is_none() && i >= 8 {
            let mut again = stand_in(&device, "hiding stand-in");
            write_stand_in(&mut frame, &mut again);
            frame.hide_texture(&mut placed, &again);
            drop(again);
            hidden_at = Some(i);
        }
        let after_hidden = hidden_at.is_some_and(|at| (at + 3..at + 6).contains(&i));
        if (3..6).contains(&i) || after_hidden {
            let format = TextureFormat::Rgba8Srgb;
            let texture = Texture::new(&device, 1, 1, format, false, "reusing stand-ins' memory");
            let mut texture = texture.expect("a texture");
            let blue = [0, 0, 255, 255];
            frame
                .write_texture(&mut texture, [0, 0], [1, 1], &blue)
                .expect("a write");
            reusing.push(texture);
        }
        let expected = if shown && hidden_at.is_none() {
            red
        } else {
            [255; 4]
        };
        draw_probes(
            &mut frame,
            passes[0],
            &pipeline,
            &placed,
            &probe(expected),
            None,
        );
        frame.submit().expect("the frame's submission");
        check_probes(&mut image, &probe(expected), &format!("frame {i}"));
        if hidden_at.is_some_and(|at| i >= at + 6) {
            break;
        }
    }
    assert!(
        hidden_at.is_some(),
        "the texture never showed its own image"
    );
    drop((frames, placed, reusing, image, pipeline, device));
}

/// Texture slots that no texture holds sample the device's stand-in, transparent black.
///
/// - A slot past the placed ones, never given out, samples it.
/// - So does a placed slot never taken.
/// - A slot freed by a dropped texture samples it, not the texture's destroyed view, once the
///   frames that may sample the texture have finished. KosmicKrisp reads a destroyed view as
///   black too, so only other drivers tell the two apart.
fn free_slots_sample_the_stand_in() {
    let device = device();
    let pipeline = sampling_pipeline(&device, &sampling_spirv());
    let mut image = ColorImage::new(&device, 3, 1, "free slot probes").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    // Gray, so that black is sampled rather than left.
    let (graph, passes) = clearing(1, [0.5; 4]);
    let format = TextureFormat::Rgba8Srgb;
    let texture = Texture::new(&device, 1, 1, format, false, "freed slot texture");
    let mut texture = Some(texture.expect("a texture"));
    let freed = texture.as_ref().expect("made").index();
    let never = freed + 4_000;
    let placed = PLACED_TEXTURES - 1;
    let (red, black) = ([255, 0, 0, 255], [0; 4]);
    for i in 0..6 {
        let mut frame = frames
            .begin([Target::Image(&mut image)], &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        match i {
            0 => {
                let texture = texture.as_mut().expect("made");
                let written = frame.write_texture(texture, [0, 0], [1, 1], &red);
                written.expect("a write");
            }
            // It retires until this frame has finished, which the frame two later notes.
            1 => drop(texture.take()),
            _ => {}
        }
        // The freed slot is sampled only while its texture lives, and once it has retired.
        let first = match i {
            0 => (freed, red),
            1 | 2 => (never, black),
            _ => (freed, black),
        };
        let slots = [first, (never, black), (placed, black)];
        let mut pass = frame
            .render(passes[0])
            .expect("an offscreen image is always there");
        pass.set_pipeline(&pipeline);
        for (x, &(slot, _)) in (0..).zip(&slots) {
            pass.set_viewport([x, 0], [1, 1]);
            // In the order `sample.slang` takes them.
            let words = [
                slot,
                Sampler::NearestClamp.index(),
                0,
                0.5f32.to_bits(),
                0.5f32.to_bits(),
            ];
            pass.push_constants(&words.map(u32::to_ne_bytes).concat());
            pass.draw(3, 1);
        }
        drop(pass);
        frame.submit().expect("the frame's submission");
        let pixels = image.read_back().expect("the image's pixels");
        for (pixel, &(slot, expected)) in pixels.as_chunks::<4>().0.iter().zip(&slots) {
            assert_eq!(*pixel, expected, "frame {i}: slot {slot}");
        }
    }
}

/// Dropping a buffer bound at set 0, binding 3 (`Frame::set_texture_slots`) reverts bound and
/// queued bindless sets back to the stand-in cleanly, whether dropped while a frame is in flight
/// or after the GPU is idle.
fn dropped_texture_slots_buffers_revert_to_the_stand_in() {
    let device = device();
    let mut image = ColorImage::new(&device, 1, 1, "texture slots target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let (graph, passes) = clearing(1, [0.25; 4]);
    let run =
        |frames: &mut Frames, image: &mut ColorImage, setup: &mut dyn FnMut(&mut Frame<'_>)| {
            let mut frame = frames
                .begin([Target::Image(image)], &graph)
                .expect("a frame")
                .expect("an offscreen image can always be rendered into");
            setup(&mut frame);
            let pass = frame
                .render(passes[0])
                .expect("an offscreen image is always there");
            drop(pass);
            frame.submit().expect("the frame's submission");
        };

    // Case 1: bind in frame 0 (slot 0), drop while frame 0 may still be in flight, then run
    // frames on slots 1 and 0 so `Bindless::apply` never touches the retiring/destroyed buffer.
    let mut a = GpuBuffer::new(&device, 16, "slots a").expect("buffer a");
    run(&mut frames, &mut image, &mut |frame| {
        frame.write_buffer(&mut a, 0, &[0; 16]).expect("write a");
        frame.set_texture_slots(&a);
    });
    drop(a);
    for _ in 0..3 {
        run(&mut frames, &mut image, &mut |_| {});
    }

    // Case 2: bind in a frame, wait for idle so `drop` destroys the buffer immediately while
    // bound in one set and queued in the other, then run more frames.
    let mut b = GpuBuffer::new(&device, 16, "slots b").expect("buffer b");
    run(&mut frames, &mut image, &mut |frame| {
        frame.write_buffer(&mut b, 0, &[0; 16]).expect("write b");
        frame.set_texture_slots(&b);
    });
    frames.settle().expect("settled");
    drop(b);
    for _ in 0..3 {
        run(&mut frames, &mut image, &mut |_| {});
    }

    // Case 3: bind across both sets, then drop while frames are in flight and continue rendering.
    let mut c = GpuBuffer::new(&device, 16, "slots c").expect("buffer c");
    run(&mut frames, &mut image, &mut |frame| {
        frame.write_buffer(&mut c, 0, &[0; 16]).expect("write c");
        frame.set_texture_slots(&c);
    });
    run(&mut frames, &mut image, &mut |_| {});
    drop(c);
    for _ in 0..3 {
        run(&mut frames, &mut image, &mut |_| {});
    }

    // Case 4: bind `d`, drop `d` during the same recording frame, then bind `e` before submit.
    let mut d = Some(GpuBuffer::new(&device, 16, "slots d").expect("buffer d"));
    let mut e = GpuBuffer::new(&device, 32, "slots e").expect("buffer e");
    run(&mut frames, &mut image, &mut |frame| {
        let mut first = d.take().expect("buffer d");
        frame
            .write_buffer(&mut first, 0, &[0; 16])
            .expect("write d");
        frame.set_texture_slots(&first);
        drop(first);
        frame.write_buffer(&mut e, 0, &[0; 32]).expect("write e");
        frame.set_texture_slots(&e);
    });
    for _ in 0..3 {
        run(&mut frames, &mut image, &mut |_| {});
    }
    drop(e);
    frames.settle().expect("settled");
}

/// A pipeline's constants specialize its shaders: `sample.slang` specialized to invert draws what it
/// samples inverted. Without constants, it keeps the shader's default.
fn pipelines_specialize_their_shaders_by_their_constants() {
    let device = device();
    let spirv = sampling_spirv();
    let plain = sampling_pipeline(&device, &spirv);
    let (format, blend) = (ColorImage::FORMAT, Blend::Opaque);
    let inverted = GraphicsDesc {
        constants: &[1],
        ..GraphicsDesc::new("inverted probes", &spirv, c"fragment_main", format, blend)
    };
    let inverted = Pipeline::graphics(&device, &inverted).expect("a pipeline");
    let mut image = ColorImage::new(&device, 2, 1, "specialized probes").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let (graph, passes) = clearing(1, [0.5; 4]);
    let format = TextureFormat::Rgba8Srgb;
    let texture = Texture::new(&device, 1, 1, format, false, "specialized texture");
    let mut texture = texture.expect("a texture");
    let mut frame = frames
        .begin([Target::Image(&mut image)], &graph)
        .expect("a frame")
        .expect("an offscreen image can always be rendered into");
    let written = frame.write_texture(&mut texture, [0, 0], [1, 1], &[255, 0, 0, 255]);
    written.expect("a write");
    let mut pass = frame
        .render(passes[0])
        .expect("an offscreen image is always there");
    for (x, pipeline) in (0..).zip([&plain, &inverted]) {
        pass.set_pipeline(pipeline);
        pass.set_viewport([x, 0], [1, 1]);
        // In the order `sample.slang` takes them.
        let words = [
            texture.index(),
            Sampler::NearestClamp.index(),
            0,
            0.5f32.to_bits(),
            0.5f32.to_bits(),
        ];
        pass.push_constants(&words.map(u32::to_ne_bytes).concat());
        pass.draw(3, 1);
    }
    drop(pass);
    frame.submit().expect("the frame's submission");
    let pixels = image.read_back().expect("the image's pixels");
    assert_eq!(pixels, [255, 0, 0, 255, 0, 255, 255, 255]);
}

/// A wait for a signal that never comes warns `gpu.slow_wait`, then fails with `gpu.hang` past its
/// deadline.
///
/// The device is then hung. A frame's wait for the GPU fails at once with the same code. Dropping
/// the frames and the device leaks what the GPU may still use, and logs `gpu.hang_leaked`,
/// without a validation message.
fn missed_signals_end_waits_with_a_code(log: &Path) {
    let instance = own_instance();
    let validation = instance.validation();
    let device = device_on(&instance);
    let mut image = ColorImage::new(&device, 4, 4, "hang test target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let (graph, passes) = clearing(1, [0.0; 4]);
    for _ in 0..2 {
        let mut frame = frames
            .begin([Target::Image(&mut image)], &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        drop(frame.render(passes[0]));
        frame.submit().expect("the frame's submission");
    }
    let (slice, deadline) = (Duration::from_millis(20), Duration::from_millis(100));
    let error = harness::miss_a_signal(&device, slice, deadline).expect_err("a hang");
    assert_eq!(error.code(), codes::GPU_HANG, "{error:#}");
    let start = Instant::now();
    let begun = frames
        .begin([Target::Image(&mut image)], &graph)
        .map(|_| ());
    let error = begun.expect_err("a hung device's wait fails");
    assert_eq!(error.code(), codes::GPU_HANG, "{error:#}");
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "the wait failed at once"
    );
    drop((frames, image, device, instance));
    check(&validation);

    let log = std::fs::read_to_string(log).expect("the JSON log");
    let seen: Vec<String> = log
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|event| event["code"].as_str().map(str::to_owned))
        .collect();
    for code in [codes::GPU_SLOW_WAIT, codes::GPU_HANG_LEAKED] {
        assert!(
            seen.iter().any(|logged| logged == code.as_str()),
            "no {code} logged"
        );
    }
}

/// Images with a side past any device's limit are refused with `gpu.image_too_large`.
///
/// Both an offscreen image and a graph's own image are refused before Vulkan is asked. The frames
/// go on with a graph that fits.
fn images_past_the_devices_most_are_refused() {
    let device = device();
    let past = 1 << 20;
    let error = ColorImage::new(&device, past, 1, "too wide")
        .err()
        .expect("refused");
    assert_eq!(error.code(), codes::GPU_IMAGE_TOO_LARGE, "{error:#}");
    assert!(error.to_string().contains("\"too wide\""), "{error}");
    let mut image = ColorImage::new(&device, 1, 1, "too large target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let (mut graph, _) = clearing(1, [0.0; 4]);
    let tall = graph.color("too tall", [1, past]);
    graph.render(label!("too tall")).clear(tall, [0.0; 4]).add();
    let error = frames
        .begin([Target::Image(&mut image)], &graph)
        .err()
        .expect("refused");
    assert_eq!(error.code(), codes::GPU_IMAGE_TOO_LARGE, "{error:#}");
    let (graph, passes) = clearing(1, [0.0; 4]);
    let frame = frames.begin([Target::Image(&mut image)], &graph);
    let mut frame = frame.expect("a frame").expect("an offscreen image");
    drop(frame.render(passes[0]));
    frame.submit().expect("the frame's submission");
}

/// Buffers stay within the device's buffer limit, here lowered to 3 MiB.
///
/// - A buffer past the limit is refused with `gpu.buffer_too_large`, before Vulkan is asked.
/// - A frame's uploads of more than the limit, each within it, all go in. The arena grows to the
///   limit and no further, then keeps a buffer no larger.
/// - An upload past the limit is refused with that code, and the frame goes on.
/// - A graph's buffer whose power of two would pass the limit is made at the limit.
fn buffers_past_the_devices_limit_are_refused() {
    const LIMIT: u64 = 3 << 20;
    let device = device();
    harness::limit_buffers(&device, LIMIT);
    let error = GpuBuffer::new(&device, LIMIT + 1, "too large")
        .err()
        .expect("refused");
    assert_eq!(error.code(), codes::GPU_BUFFER_TOO_LARGE, "{error:#}");
    assert!(error.to_string().contains("\"too large\""), "{error}");
    drop(GpuBuffer::new(&device, LIMIT, "at the limit").expect("a buffer"));
    let mut image = ColorImage::new(&device, 1, 1, "buffer limit target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let (mut graph, passes) = clearing(1, [0.0; 4]);
    let wide = graph.buffer("test wide", (2 << 20) + 16);
    let write = graph.compute(label!("write")).write_buffer(wide).add();
    for frame_number in 0..3 {
        let mut frame = frames
            .begin([Target::Image(&mut image)], &graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        if frame_number == 0 {
            // Doubling alone would make the third buffer 4 MiB.
            for len in [768 << 10, 768 << 10, 3 << 19, 5 << 19] {
                frame
                    .upload(&vec![1; len])
                    .expect("an upload within the limit");
            }
            let past = vec![1; LIMIT as usize + 1];
            let error = frame.upload(&past).expect_err("refused");
            assert_eq!(error.code(), codes::GPU_BUFFER_TOO_LARGE, "{error:#}");
        }
        drop(frame.render(passes[0]));
        drop(frame.compute(write));
        frame.submit().expect("the frame's submission");
    }
    let bytes = frames.transient_bytes();
    assert!(bytes <= LIMIT, "the graph's own buffers take {bytes} bytes");
    // The first frame's arena, merged as its slot came round, and the second's, which took none.
    let arenas = frames.arenas();
    assert_eq!(arenas.peak, 11 << 19);
    assert!(arenas.held <= LIMIT, "{arenas:?}");
}

/// A frame's arena makes room for what it reserves as it begins, in buffers within the device's
/// buffer limit, here lowered to 3 MiB.
///
/// - 7 MiB reserved take four buffers of 3 MiB, so uploads of 2, 2, 2 and 1 MiB need no more
///   memory once the frame has begun.
/// - A reserve that memory has no room for fails the frame before it begins, with
///   `gpu.out_of_memory`. The frames haven't failed, and the next frame that fits begins.
/// - A later reserve of 4 MiB takes three of the four buffers, so it needs no memory.
fn a_frame_finds_its_reserve_before_it_begins() {
    const LIMIT: u64 = 3 << 20;
    let device = device();
    harness::limit_buffers(&device, LIMIT);
    let mut image = ColorImage::new(&device, 1, 1, "reserve target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let (graph, passes) = clearing(1, [0.0; 4]);
    frames.reserve(7 << 20);
    let mut frame = frames
        .begin([Target::Image(&mut image)], &graph)
        .expect("a frame")
        .expect("an offscreen image can always be rendered into");
    harness::limit_memory(&device, 0);
    for len in [2 << 20, 2 << 20, 2 << 20, 1 << 20] {
        frame
            .upload(&vec![1; len])
            .expect("an upload in the reserve");
    }
    drop(frame.render(passes[0]));
    frame.submit().expect("the frame's submission");
    frames.reserve(16 << 20);
    let error = (frames.begin([Target::Image(&mut image)], &graph))
        .err()
        .expect("no room");
    assert_eq!(error.code(), codes::GPU_OUT_OF_MEMORY, "{error:#}");
    assert!(!frames.failed());
    harness::limit_memory(&device, u64::MAX);
    let frame = frames.begin([Target::Image(&mut image)], &graph);
    let mut frame = frame.expect("a frame").expect("an offscreen image");
    drop(frame.render(passes[0]));
    frame.submit().expect("the frame's submission");
    harness::limit_memory(&device, 0);
    frames.reserve(4 << 20);
    let frame = frames.begin([Target::Image(&mut image)], &graph);
    let mut frame = frame
        .expect("the buffers kept")
        .expect("an offscreen image");
    drop(frame.render(passes[0]));
    frame.submit().expect("the frame's submission");
}

/// A frame that memory has no room for holds nothing it made, and keeps what the frames before it
/// made.
///
/// Memory has room for one more buffer of 3 MiB, the device's buffer limit here.
///
/// - A graph whose two buffers of 1 MiB grow to 3 MiB each fails after making the first. The
///   buffers of 1 MiB stay, and the frame after needs no memory.
/// - A reserve of 7 MiB, in four buffers of the limit, fails after making the first. The frame
///   after then has room for its reserve of 2 MiB, which an arena keeps a quarter more for.
/// - Where memory has room for a reserve but not for a quarter more, the arena takes the reserve.
/// - An arena that can't grow keeps what it had, so the frame after needs no memory.
fn a_frame_that_doesnt_fit_holds_nothing_it_made() {
    const LIMIT: u64 = 3 << 20;
    let device = device();
    harness::limit_buffers(&device, LIMIT);
    let mut image = ColorImage::new(&device, 1, 1, "unfitting target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let graph = |size: u64| {
        let mut graph = Graph::default();
        let target = graph.target(0);
        let (first, second) = (graph.buffer("first", size), graph.buffer("second", size));
        let written = (graph.compute(label!("write")))
            .write_buffer(first)
            .write_buffer(second)
            .add();
        let cleared = graph.render(label!("clear")).clear(target, [0.0; 4]).add();
        (graph, written, cleared)
    };
    let render = |frames: &mut Frames, image: &mut ColorImage, graph: &(Graph, PassId, PassId)| {
        let (graph, written, cleared) = graph;
        let frame = frames.begin([Target::Image(image)], graph)?;
        let mut frame = frame.expect("an offscreen image can always be rendered into");
        drop(frame.compute(*written));
        drop(frame.render(*cleared));
        frame.submit()
    };
    let (small, large) = (graph(1 << 20), graph(LIMIT));
    for _ in 0..2 {
        render(&mut frames, &mut image, &small).expect("a frame");
    }
    let allocated = || device.memory_budget().allocated;
    let before = allocated();
    harness::limit_memory(&device, LIMIT + (1 << 19));
    let error = render(&mut frames, &mut image, &large).expect_err("no room for the second");
    assert_eq!(error.code(), codes::GPU_OUT_OF_MEMORY, "{error:#}");
    assert_eq!(
        allocated(),
        before,
        "the graph's first buffer of 3 MiB went"
    );
    harness::limit_memory(&device, 0);
    render(&mut frames, &mut image, &small).expect("the buffers of 1 MiB kept");
    // The arenas are empty, because no frame so far reserved or uploaded anything.
    harness::limit_memory(&device, LIMIT + (1 << 20));
    let mut reserving = |bytes: u64| {
        frames.reserve(bytes);
        render(&mut frames, &mut image, &small)
    };
    let error = reserving(7 << 20).expect_err("no room for the second");
    assert_eq!(error.code(), codes::GPU_OUT_OF_MEMORY, "{error:#}");
    reserving(2 << 20).expect("room once the first went");
    harness::limit_memory(&device, (2 << 20) + (1 << 18));
    reserving(2 << 20).expect("room for the reserve alone");
    let error = reserving(7 << 20).expect_err("no room for the first");
    assert_eq!(error.code(), codes::GPU_OUT_OF_MEMORY, "{error:#}");
    harness::limit_memory(&device, 0);
    reserving(2 << 20).expect("the arena's buffer kept");
    assert!(!frames.failed());
}

/// An arena that can't remake its buffers goes on with the old ones only if they take its reserve
/// as a frame places its uploads. Otherwise the frame fails as it begins, rather than as it
/// uploads.
///
/// The device's buffer limit is lowered to 3 MiB, and memory has no room for more buffers.
///
/// - Buffers of 1 and 2 MiB hold a reserve of 2.5 MiB in all. But uploads of 0.4, 0.7 and 1.4 MiB
///   leave the first buffer's end unused, and the last upload doesn't fit.
/// - Two buffers of the limit hold a reserve of 4 MiB in all. But uploads of 0.5, 2.6 and 0.9 MiB
///   take three buffers. Three, as a reserve past the limit takes, need no memory.
fn an_arena_goes_on_only_with_buffers_that_take_its_reserve() {
    const LIMIT: u64 = 3 << 20;
    const TENTH: u64 = (1 << 20) / 10;
    let device = device();
    harness::limit_buffers(&device, LIMIT);
    let mut image = ColorImage::new(&device, 1, 1, "reserve target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let (graph, passes) = clearing(1, [0.0; 4]);
    // A frame reserving `reserve` that makes uploads of `tenths` of a MiB, or the begin's error.
    let mut render = |frames: &mut Frames, reserve: u64, tenths: &[u64]| {
        frames.reserve(reserve);
        let frame = frames.begin([Target::Image(&mut image)], &graph)?;
        let mut frame = frame.expect("an offscreen image can always be rendered into");
        for &tenths in tenths {
            let bytes = vec![1; (tenths * TENTH) as usize];
            frame.upload(&bytes).expect("an upload in the reserve");
        }
        drop(frame.render(passes[0]));
        frame.submit().expect("the frame's submission");
        Ok::<_, gg_core::Error>(())
    };
    // Slot 0's arena grows to buffers of 1 and 2 MiB.
    render(&mut frames, 0, &[10, 10]).expect("a frame");
    render(&mut frames, 0, &[]).expect("a frame");
    harness::limit_memory(&device, 0);
    let error = render(&mut frames, 25 * TENTH, &[4, 7, 14]).expect_err("no room as placed");
    assert_eq!(error.code(), codes::GPU_OUT_OF_MEMORY, "{error:#}");
    assert!(!frames.failed());
    // Merged into one buffer, they take it.
    harness::limit_memory(&device, u64::MAX);
    render(&mut frames, 25 * TENTH, &[4, 7, 14]).expect("a frame");
    // Slot 1's arena grows to two buffers of the limit.
    render(&mut frames, 0, &[30, 30]).expect("a frame");
    render(&mut frames, 0, &[]).expect("a frame");
    harness::limit_memory(&device, 0);
    let error = render(&mut frames, 40 * TENTH, &[5, 26, 9]).expect_err("two buffers of three");
    assert_eq!(error.code(), codes::GPU_OUT_OF_MEMORY, "{error:#}");
    harness::limit_memory(&device, u64::MAX);
    render(&mut frames, 40 * TENTH, &[5, 26, 9]).expect("a frame");
    render(&mut frames, 0, &[]).expect("a frame");
    harness::limit_memory(&device, 0);
    render(&mut frames, 40 * TENTH, &[5, 26, 9]).expect("three buffers of the limit kept");
    assert!(!frames.failed());
}

/// What frames let go of goes as the next frame begins, once the GPU has finished the frames that
/// may use it.
///
/// A buffer dropped after the GPU finished the last frame goes as the next begins. It doesn't wait
/// for that frame's slot to come round.
fn what_the_gpu_finished_goes_as_the_next_frame_begins() {
    let device = device();
    let mut image = ColorImage::new(&device, 1, 1, "finished target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let (graph, passes) = clearing(1, [0.0; 4]);
    let mut render = || {
        let frame = frames.begin([Target::Image(&mut image)], &graph);
        let mut frame = frame.expect("a frame").expect("an offscreen image");
        drop(frame.render(passes[0]));
        frame.submit().expect("the frame's submission");
    };
    render();
    let buffer = GpuBuffer::new(&device, 1 << 20, "dropped").expect("a buffer");
    // The read waits for the GPU to finish the frame.
    let mut read = ColorImage::new(&device, 1, 1, "waited").expect("an image");
    read.read_back().expect("a read");
    let held = device.memory_budget().allocated;
    drop(buffer);
    render();
    let allocated = device.memory_budget().allocated;
    assert!(allocated + (1 << 20) <= held, "{allocated} of {held} bytes");
}

/// Short runs of frames skipped for want of memory (fewer than [`SKIP_EVICT_FRAMES`] of the same
/// graph in a row) let go of nothing the frames before them had. So a graph that fit before begins
/// again with no more memory, after two different short spikes.
///
/// A graph writes a buffer of 1 MiB and samples an image of 2 MiB. Memory then has no room for
/// more, and each frame reserves 16 MiB, so it's skipped.
///
/// - Frames of a graph that declares neither are skipped `SKIP_EVICT_FRAMES - 1` times.
/// - Frames of another, with a buffer of 1 MiB under another name, are skipped
///   `SKIP_EVICT_FRAMES - 1` times too.
///
/// Had the first run let go of the buffer or the image, the second's buffer would take that room,
/// and the first graph would find none.
fn skipped_frames_let_go_of_nothing_the_frames_before_had() {
    let device = device();
    let mut image = ColorImage::new(&device, 1, 1, "skipped target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    // A graph writing a buffer named `buffer` and sampling an image, each if given.
    let graph_of = |buffer: Option<&'static str>, sampled: bool| {
        let mut graph = Graph::default();
        let target = graph.target(0);
        let written = buffer.map(|name| {
            let buffer = graph.buffer(name, 1 << 20);
            graph.compute(label!("write")).write_buffer(buffer).add()
        });
        let sampled = sampled.then(|| graph.color("sampled", [1024, 512]));
        let cleared = sampled.map(|sampled| {
            (graph.render(label!("clear")))
                .clear(sampled, [1.0; 4])
                .add()
        });
        let mut last = graph.render(label!("sample")).clear(target, [0.0; 4]);
        if let Some(sampled) = sampled {
            last = last.sample(sampled);
        }
        let last = last.add();
        (graph, written, cleared, last)
    };
    type Shape = (Graph, Option<PassId>, Option<PassId>, PassId);
    let render = |frames: &mut Frames, image: &mut ColorImage, graph: &Shape| {
        let (graph, written, cleared, last) = graph;
        let frame = frames.begin([Target::Image(image)], graph)?;
        let mut frame = frame.expect("an offscreen image can always be rendered into");
        if let Some(pass) = written {
            drop(frame.compute(*pass));
        }
        if let Some(pass) = cleared {
            drop(frame.render(*pass));
        }
        drop(frame.render(*last));
        frame.submit()
    };
    let fit = graph_of(Some("kept"), true);
    let (first, second) = (graph_of(None, false), graph_of(Some("spike"), false));
    for _ in 0..2 {
        render(&mut frames, &mut image, &fit).expect("a frame");
    }
    harness::limit_memory(&device, 0);
    let runs = [
        (&first, SKIP_EVICT_FRAMES - 1),
        (&second, SKIP_EVICT_FRAMES - 1),
    ];
    for (graph, skips) in runs {
        for _ in 0..skips {
            frames.reserve(16 << 20);
            let error = render(&mut frames, &mut image, graph).expect_err("no room");
            assert_eq!(error.code(), codes::GPU_OUT_OF_MEMORY, "{error:#}");
        }
    }
    for i in 0..4 {
        let rendered = render(&mut frames, &mut image, &fit);
        rendered.unwrap_or_else(|error| panic!("frame {i} after the spikes: {error:#}"));
    }
    assert!(!frames.failed());
}

/// An arena reserving past the buffer limit sizes its trailing spare by `largest`, fitting
/// worst-case splits without allocating a full limit-sized spare.
fn an_arena_sizes_its_spare_by_the_largest_upload() {
    const LIMIT: u64 = 3 << 20;
    const KIB: u64 = 1 << 10;
    let device = device();
    harness::limit_buffers(&device, LIMIT);
    let mut image = ColorImage::new(&device, 1, 1, "spare target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let (graph, passes) = clearing(1, [0.0; 4]);

    // Slot 0: 4 MiB reserve with 256 KiB largest -> 1 full (3 MiB) + 1.25 MiB spare = 4.25 MiB.
    frames.reserve_sized(4 << 20, 256 * KIB);
    let mut frame = frames
        .begin([Target::Image(&mut image)], &graph)
        .expect("a frame")
        .expect("an offscreen image");
    // Drop the frame lock momentarily only via checking after submit, or upload first under 0 headroom.
    harness::limit_memory(&device, 0);
    let chunk = vec![1u8; (256 * KIB) as usize];
    for _ in 0..11 {
        frame.upload(&chunk).expect("fits in full buffer");
    }
    // 16 B leaves 256 KiB - 16 B in buffer 0, forcing the next 256 KiB chunk into the spare.
    frame.upload(&[1u8; 16]).expect("fills past limit - m");
    for _ in 0..4 {
        frame.upload(&chunk).expect("fits in sized spare");
    }
    frame
        .upload(&vec![1u8; (256 * KIB - 16) as usize])
        .expect("final chunk fits in sized spare");
    drop(frame.render(passes[0]));
    frame.submit().expect("the frame's submission");
    let slot0_held = LIMIT + 1280 * KIB;
    assert_eq!(frames.arenas().held, slot0_held);

    // Slot 1: conservative `reserve(4 MiB)` -> 2 full (6 MiB) + 1 MiB spare = 7 MiB.
    harness::limit_memory(&device, u64::MAX);
    frames.reserve(4 << 20);
    let mut frame = frames
        .begin([Target::Image(&mut image)], &graph)
        .expect("a frame")
        .expect("an offscreen image");
    harness::limit_memory(&device, 0);
    for size in [512 * KIB, 2600 * KIB, 984 * KIB] {
        frame
            .upload(&vec![1u8; size as usize])
            .expect("fits in conservative plan");
    }
    drop(frame.render(passes[0]));
    frame.submit().expect("the frame's submission");
    assert_eq!(frames.arenas().held, slot0_held + 2 * LIMIT + (1 << 20));
    assert!(!frames.failed());
}

/// Graph buffers shrink after [`BUFFER_SHRINK_WINDOW`] half-empty frames, and ignore OOM when a
/// shrink allocation cannot fit.
fn graph_buffers_shrink_after_a_window_half_empty() {
    let device = device();
    let mut image = ColorImage::new(&device, 1, 1, "shrink target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let graph_of = |size: u64| {
        let mut graph = Graph::default();
        let target = graph.target(0);
        let buffer = graph.buffer("growable", size);
        let write = graph.compute(label!("write")).write_buffer(buffer).add();
        let clear = graph.render(label!("clear")).clear(target, [0.0; 4]).add();
        (graph, buffer, write, clear)
    };
    // Gives whether the frame's buffer was new, which a frame that recorded its use leaves false.
    type Shape = (Graph, BufferId, PassId, PassId);
    let render = |frames: &mut Frames, image: &mut ColorImage, shape: &Shape| {
        let (graph, buffer, write, clear) = shape;
        let mut frame = frames
            .begin([Target::Image(image)], graph)?
            .expect("an offscreen image");
        let new = frame.is_new(*buffer);
        drop(frame.compute(*write));
        drop(frame.render(*clear));
        frame.submit().map(|()| new)
    };
    let large = graph_of(4 << 20);
    let small = graph_of(1 << 20);
    assert!(render(&mut frames, &mut image, &large).expect("spike frame"));
    assert_eq!(frames.transient_bytes(), 4 << 20);
    for _ in 0..BUFFER_SHRINK_WINDOW - 1 {
        assert!(!render(&mut frames, &mut image, &small).expect("small frame"));
        assert_eq!(frames.transient_bytes(), 4 << 20);
    }
    // Completes the window and arms `shrink_to = Some(1 MiB)`.
    assert!(!render(&mut frames, &mut image, &small).expect("window end frame"));
    assert_eq!(frames.transient_bytes(), 4 << 20);
    // Under zero headroom, shrinking fails cleanly and reuses the existing 4 MiB buffer.
    harness::limit_memory(&device, 0);
    assert!(!render(&mut frames, &mut image, &small).expect("OOM on shrink reuses buffer"));
    assert_eq!(frames.transient_bytes(), 4 << 20);
    // With headroom restored, the next full window shrinks down to 1 MiB, in one frame.
    harness::limit_memory(&device, u64::MAX);
    let new = (0..BUFFER_SHRINK_WINDOW)
        .filter(|_| render(&mut frames, &mut image, &small).expect("post-oom small frame"))
        .count();
    assert_eq!(new, 1);
    frames.settle().expect("settle");
    assert_eq!(frames.transient_bytes(), 1 << 20);
    assert!(!frames.failed());
}

/// Across a run of skipped frames where a graph buffer keeps growing, at most the last begun
/// buffer and the newest unbegun buffer stay held.
fn skipped_run_keeps_only_last_begun_and_newest_graph_buffer() {
    let device = device();
    let mut image = ColorImage::new(&device, 1, 1, "skip-run target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let graph_of = |size: u64| {
        let mut graph = Graph::default();
        let target = graph.target(0);
        let buffer = graph.buffer("growing", size);
        let write = graph.compute(label!("write")).write_buffer(buffer).add();
        let clear = graph.render(label!("clear")).clear(target, [0.0; 4]).add();
        (graph, write, clear)
    };
    let render = |frames: &mut Frames, image: &mut ColorImage, shape: &(Graph, PassId, PassId)| {
        let (graph, write, clear) = shape;
        let mut frame = frames
            .begin([Target::Image(image)], graph)?
            .expect("an offscreen image");
        drop(frame.compute(*write));
        drop(frame.render(*clear));
        frame.submit()
    };
    let base = graph_of(1 << 20);
    for _ in 0..2 {
        render(&mut frames, &mut image, &base).expect("base frame");
    }
    assert_eq!(frames.transient_bytes(), 1 << 20);
    // Headroom holds 8 MiB (enough for the newest buffer) but not 2 + 4 + 8 = 14 MiB.
    harness::limit_memory(&device, (8 << 20) + (1 << 19));
    for size in [2 << 20, 4 << 20, 8 << 20] {
        let grown = graph_of(size);
        frames.reserve(64 << 20);
        let error = render(&mut frames, &mut image, &grown).expect_err("arena OOM skips frame");
        assert_eq!(error.code(), codes::GPU_OUT_OF_MEMORY, "{error:#}");
        assert_eq!(frames.transient_bytes(), (1 << 20) + size);
    }
    // Reverting to the last begun size succeeds with zero extra memory and destroys the unbegun
    // 8 MiB buffer immediately.
    harness::limit_memory(&device, 0);
    render(&mut frames, &mut image, &base).expect("reverts to last begun buffer");
    assert_eq!(frames.transient_bytes(), 1 << 20);
    assert!(!frames.failed());
}

/// Skipping the same graph shape [`SKIP_EVICT_FRAMES`] frames in a row evicts undeclared
/// transients so the new graph fits under tight memory.
fn consecutive_skips_of_the_same_graph_evict_undeclared_transients() {
    let device = device();
    let mut image = ColorImage::new(&device, 1, 1, "evict target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let graph_of = |buffer: Option<(&'static str, u64)>, sampled: bool| {
        let mut graph = Graph::default();
        let target = graph.target(0);
        let written = buffer.map(|(name, size)| {
            let buffer = graph.buffer(name, size);
            graph.compute(label!("write")).write_buffer(buffer).add()
        });
        let sampled = sampled.then(|| graph.color("sampled", [1024, 512]));
        let cleared = sampled.map(|sampled| {
            (graph.render(label!("clear")))
                .clear(sampled, [1.0; 4])
                .add()
        });
        let mut last = graph.render(label!("sample")).clear(target, [0.0; 4]);
        if let Some(sampled) = sampled {
            last = last.sample(sampled);
        }
        let last = last.add();
        (graph, written, cleared, last)
    };
    type Shape = (Graph, Option<PassId>, Option<PassId>, PassId);
    let render = |frames: &mut Frames, image: &mut ColorImage, graph: &Shape| {
        let (graph, written, cleared, last) = graph;
        let mut frame = frames
            .begin([Target::Image(image)], graph)?
            .expect("an offscreen image");
        if let Some(pass) = written {
            drop(frame.compute(*pass));
        }
        if let Some(pass) = cleared {
            drop(frame.render(*pass));
        }
        drop(frame.render(*last));
        frame.submit()
    };
    let old = graph_of(Some(("old_buf", 1 << 20)), true);
    for _ in 0..2 {
        render(&mut frames, &mut image, &old).expect("old graph frame");
    }
    let old_bytes = frames.transient_bytes();
    assert!(old_bytes >= 3 << 20, "expected >= 3 MiB, got {old_bytes}");
    harness::limit_memory(&device, 0);
    // Buffer sizes grow across the consecutive skips, verifying the skip signature ignores sizes.
    for skip in 0..SKIP_EVICT_FRAMES {
        let next = graph_of(
            Some(("new_buf", (1 << 20) + u64::from(skip) * (64 << 10))),
            false,
        );
        let error = render(&mut frames, &mut image, &next).expect_err("OOM before eviction");
        assert_eq!(error.code(), codes::GPU_OUT_OF_MEMORY, "{error:#}");
        if skip + 1 < SKIP_EVICT_FRAMES {
            assert_eq!(frames.transient_bytes(), old_bytes);
        }
    }
    assert_eq!(frames.transient_bytes(), 0);
    let next = graph_of(Some(("new_buf", 1 << 20)), false);
    render(&mut frames, &mut image, &next).expect("fits after undeclared eviction");
    assert_eq!(frames.transient_bytes(), 1 << 20);
    assert!(!frames.failed());
}

/// Skipping a growing-buffer graph [`SKIP_EVICT_FRAMES`] frames in a row evicts the undersized
/// old `begun` buffer of the same declared name so the larger buffer can fit.
fn consecutive_skips_evict_undersized_begun_buffers_of_declared_names() {
    let device = device();
    let mut image = ColorImage::new(&device, 1, 1, "grow evict target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let graph_of = |size: u64| {
        let mut graph = Graph::default();
        let target = graph.target(0);
        let buffer = graph.buffer("growing", size);
        let write = graph.compute(label!("write")).write_buffer(buffer).add();
        let clear = graph.render(label!("clear")).clear(target, [0.0; 4]).add();
        (graph, write, clear)
    };
    let render = |frames: &mut Frames,
                  image: &mut ColorImage,
                  (graph, write, clear): &(Graph, PassId, PassId)| {
        let mut frame = frames
            .begin([Target::Image(image)], graph)?
            .expect("an offscreen image");
        drop(frame.compute(*write));
        drop(frame.render(*clear));
        frame.submit()
    };
    let small = graph_of(2 << 20);
    for _ in 0..2 {
        render(&mut frames, &mut image, &small).expect("initial small buffer frame");
    }
    assert_eq!(frames.transient_bytes(), 2 << 20);
    // Allow 2.5 MiB headroom: 4 MiB fails while the old 2 MiB `begun` buffer is held, and fits
    // once the 4th skip evicts and settles the undersized 2 MiB buffer.
    harness::limit_memory(&device, (2 << 20) + (512 << 10));
    let large = graph_of(4 << 20);
    for skip in 0..SKIP_EVICT_FRAMES {
        let error = render(&mut frames, &mut image, &large).expect_err("OOM before eviction");
        assert_eq!(error.code(), codes::GPU_OUT_OF_MEMORY, "{error:#}");
        if skip + 1 < SKIP_EVICT_FRAMES {
            assert_eq!(frames.transient_bytes(), 2 << 20);
        }
    }
    assert_eq!(frames.transient_bytes(), 0);
    render(&mut frames, &mut image, &large).expect("larger buffer fits after undersized eviction");
    assert_eq!(frames.transient_bytes(), 4 << 20);
    assert!(!frames.failed());
}

/// Retired unfenced present semaphores stay queued until later frames finish, then drain and
/// destroy cleanly, and any remaining semaphores destroy cleanly when the device drops.
fn retired_present_semaphores_destroy_after_later_frames_and_on_drop() {
    let device = device();
    let mut image = ColorImage::new(&device, 1, 1, "present retire target").expect("an image");
    let mut frames = Frames::new(&device).expect("frames");
    let (graph, passes) = clearing(1, [0.0; 4]);
    let mut render = |frames: &mut Frames| {
        let mut frame = frames
            .begin([Target::Image(&mut image)], &graph)
            .expect("a frame")
            .expect("an offscreen image");
        drop(frame.render(passes[0]));
        frame.submit().expect("the frame's submission");
    };
    render(&mut frames);
    device
        .retire_test_present_semaphore()
        .expect("retire semaphore");
    assert_eq!(device.retired_present_semaphores(), 1);
    for _ in 0..3 {
        render(&mut frames);
    }
    frames.settle().expect("settle");
    assert_eq!(device.retired_present_semaphores(), 1);
    render(&mut frames);
    frames.settle().expect("settle");
    assert_eq!(device.retired_present_semaphores(), 0);

    // A second semaphore retired right before dropping is drained and destroyed by `Device::drop`.
    device
        .retire_test_present_semaphore()
        .expect("retire semaphore before drop");
    assert_eq!(device.retired_present_semaphores(), 1);
    drop((frames, image, device));
}

/// Forgotten frames and passes are caught.
///
/// - A forgotten frame is caught by the next frame.
/// - A forgotten pass is caught by the frame's next call, its submission among them. After that,
///   no frame begins again.
///
/// Each reaches the JSON log as an error with its code. The frame's error comes as the frames
/// drop, and the pass's as the frame drops. Nothing forgotten reaches the GPU, so validation is
/// silent.
fn forgotten_frames_and_passes_are_caught(log: &Path) {
    let (graph, _) = clearing(1, [0.0, 0.0, 0.0, 1.0]);
    // Each case is on a device of its own, because a device has one `Frames`, and a caught leak
    // ends it.
    {
        let device = device();
        let mut image = ColorImage::new(&device, 4, 4, "forgotten frame target").expect("an image");
        let mut frames = Frames::new(&device).expect("frames");
        let mut read_graph = Graph::default();
        let target = read_graph.target(0);
        let cleared = (read_graph.render(label!("cleared")))
            .clear(target, [0.0; 4])
            .add();
        let read = read_graph.read_image(label!("read"), target);
        let mut frame = frames
            .begin([Target::Image(&mut image)], &read_graph)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        drop(frame.render(cleared));
        frame.read_image(read).expect("a read");
        mem::forget(frame);
        // What it read is never waited for, because the GPU never gets the frame.
        let read = frames.image_read(1).expect("no wait");
        assert!(read.is_none(), "a frame never submitted read nothing");
        let message = panics(|| {
            let _ = frames.begin([Target::Image(&mut image)], &graph);
        });
        assert!(message.contains("frame 1 was forgotten"), "{message}");
        drop((frames, image, device));
    }
    {
        let device = device();
        let mut image = ColorImage::new(&device, 4, 4, "forgotten pass target").expect("an image");
        let mut frames = Frames::new(&device).expect("frames");
        let (mut two, passes_of_two) = clearing(1, [0.0, 0.0, 0.0, 1.0]);
        let target = two.target(0);
        let next = two.render(label!("next")).keep(target).add();
        let mut frame = frames
            .begin([Target::Image(&mut image)], &two)
            .expect("a frame")
            .expect("an offscreen image can always be rendered into");
        mem::forget(frame.render(passes_of_two[0]));
        let message = panics(|| drop(frame.render(next)));
        assert!(message.contains("a pass was forgotten"), "{message}");
        let message = panics(|| {
            let _ = frame.submit();
        });
        assert!(message.contains("a pass was forgotten"), "{message}");
        // The frame's drop failed the frame instead of submitting it, as the submission unwound.
        let error = frames
            .begin([Target::Image(&mut image)], &graph)
            .err()
            .expect("no frame begins after a failed one");
        assert_eq!(error.code(), codes::GPU_FRAME_FAILED);
        drop((frames, image, device));
    }

    let log = std::fs::read_to_string(log).expect("the JSON log");
    for code in [codes::GPU_FRAME_FORGOTTEN, codes::GPU_PASS_FORGOTTEN] {
        let logged = log
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .any(|event| event["code"] == code.as_str() && event["level"] == "ERROR");
        assert!(logged, "the JSON log has no {code} error");
    }
}

/// Gives one device's frame objects that another device made.
///
/// The objects are a target, textures to write, stream, finish and hide, a stand-in, a buffer to
/// stream and finish, and an upload's indices. Each is refused before anything is recorded, so
/// the frame still submits. The graph's own images are the frame's device's.
fn another_devices_objects_are_refused() {
    let other = device();
    let device = device();
    let mut image = ColorImage::new(&device, 4, 4, "identity test target").expect("an image");
    let mut others_image = ColorImage::new(&other, 4, 4, "the other's image").expect("an image");
    let format = TextureFormat::Rgba8Srgb;
    let others_texture = Texture::new(&other, 1, 1, format, false, "the other's texture");
    let mut others_texture = others_texture.expect("a texture");
    let mut others_buffer = GpuBuffer::new(&other, 12, "the other's buffer").expect("a buffer");
    let mut own_stand_in = stand_in(&device, "own stand-in");
    let placed = Texture::placed(&device, 6, &own_stand_in, "own placed texture");
    let mut placed = placed.expect("a texture");
    let mut frames = Frames::new(&device).expect("frames");
    let mut others_frames = Frames::new(&other).expect("frames");
    let refused = |message: String| {
        assert!(message.contains("made by another device"), "{message}");
    };
    let (graph, passes) = clearing(1, [0.0, 0.0, 0.0, 1.0]);
    refused(panics(|| {
        let targets = [Target::Image(&mut image), Target::Image(&mut others_image)];
        let _ = frames.begin(targets, &graph);
    }));
    refused(panics(|| {
        let _ = Texture::placed(&device, 7, &others_texture, "stood in by the other's");
    }));
    let mut frame = frames
        .begin([Target::Image(&mut image)], &graph)
        .expect("a frame")
        .expect("an offscreen image can always be rendered into");
    write_stand_in(&mut frame, &mut own_stand_in);
    refused(panics(|| {
        let _ = frame.stream_texture(&mut others_texture, &[255; 4], u64::MAX);
    }));
    refused(panics(|| {
        let _ = frame.write_texture(&mut others_texture, [0, 0], [1, 1], &[255; 4]);
    }));
    refused(panics(|| {
        let _ = frame.finish_texture(&mut others_texture);
    }));
    refused(panics(|| {
        frame.hide_texture(&mut others_texture, &own_stand_in)
    }));
    refused(panics(|| frame.hide_texture(&mut placed, &others_texture)));
    refused(panics(|| {
        let _ = frame.stream_buffer(&mut others_buffer, &[7; 12], u64::MAX);
    }));
    refused(panics(|| {
        let _ = frame.finish_buffer(&mut others_buffer);
    }));
    let mut others_frame = others_frames
        .begin([Target::Image(&mut others_image)], &graph)
        .expect("a frame")
        .expect("an offscreen image can always be rendered into");
    let others_indices = others_frame.upload(&[0; 12]).expect("an upload");
    let mut pass = frame
        .render(passes[0])
        .expect("an offscreen image is always there");
    refused(panics(|| pass.draw_indexed(others_indices, 0, 3, 0, 1)));
    drop(pass);
    frame.submit().expect("the frame's submission");
    drop(others_frame.render(passes[0]));
    others_frame.submit().expect("the other frame's submission");
}

/// A device has one `Frames` at a time.
///
/// Once one has begun a frame, the device has no other, because its frame numbers would repeat. A
/// `Frames` dropped before beginning any, like a failed one, leaves the device to another.
fn frames_that_began_none_leave_the_device_to_another() {
    let device = device();
    let mut image = ColorImage::new(&device, 4, 4, "claim test target").expect("an image");
    let refused = |message: String| assert!(message.contains("one Frames"), "{message}");
    let first = Frames::new(&device).expect("frames");
    refused(panics(|| drop(Frames::new(&device))));
    drop(first);
    let mut frames = Frames::new(&device).expect("frames again, as the first began none");
    let (graph, passes) = clearing(1, [0.0, 0.0, 0.0, 1.0]);
    let mut frame = frames
        .begin([Target::Image(&mut image)], &graph)
        .expect("a frame")
        .expect("an offscreen image can always be rendered into");
    drop(frame.render(passes[0]));
    frame.submit().expect("the frame's submission");
    drop(frames);
    refused(panics(|| drop(Frames::new(&device))));
}

/// Makes a texture in a placed slot, then asks for that slot again and for one that isn't placed.
///
/// Both are refused before anything is made, so dropping the device leaks nothing. VMA would abort
/// on a leak. A stand-in without an image of its own is refused too.
fn refused_texture_slots_leak_nothing() {
    let device = device();
    let stand_in = stand_in(&device, "slot test stand-in");
    let placed = Texture::placed(&device, 7, &stand_in, "placed test texture");
    let placed = placed.expect("a texture");
    let message = panics(|| {
        let _ = Texture::placed(&device, 7, &stand_in, "the same slot");
    });
    assert!(message.contains("texture slot 7 is in use"), "{message}");
    let message = panics(|| {
        let slot = PLACED_TEXTURES;
        let _ = Texture::placed(&device, slot, &stand_in, "a slot past the placed");
    });
    assert!(message.contains("isn't one of the"), "{message}");
    let message = panics(|| {
        let _ = Texture::placed(
            &device,
            8,
            &placed,
            "stood in by a slot that shows a stand-in",
        );
    });
    assert!(message.contains("shows a stand-in"), "{message}");
    // Dropped without an image, its slot comes free.
    drop(placed);
    let again = Texture::placed(&device, 7, &stand_in, "placed again");
    drop(again.expect("the slot came free"));
}

/// Asks a pass for what the device can't draw; each is refused before it's recorded.
///
/// It asks for a viewport wider than the limit, one past the bounds, and indices from a buffer no
/// frame has taken. Because each is refused before it's recorded, the pass goes on.
fn passes_refuse_what_the_device_cant_draw() {
    let device = device();
    let mut image = ColorImage::new(&device, 4, 4, "limits test target").expect("an image");
    let buffer = GpuBuffer::new(&device, 12, "unfilled test buffer").expect("a buffer");
    let mut frames = Frames::new(&device).expect("frames");
    let (graph, passes) = clearing(1, [0.0, 0.0, 0.0, 1.0]);
    let mut frame = frames
        .begin([Target::Image(&mut image)], &graph)
        .expect("a frame")
        .expect("an offscreen image can always be rendered into");
    let mut pass = frame
        .render(passes[0])
        .expect("an offscreen image is always there");
    let message = panics(|| pass.set_viewport([0, 0], [u32::MAX, 1]));
    assert!(message.contains("viewports of up to"), "{message}");
    let message = panics(|| pass.set_viewport([u32::MAX - 1, 0], [1, 1]));
    assert!(message.contains("reach at most"), "{message}");
    let message = panics(|| pass.draw_indexed(&buffer, 0, 3, 0, 1));
    assert!(message.contains("once a frame has filled it"), "{message}");
    drop(pass);
    frame.submit().expect("the frame's submission");
}

/// Saves a device's pipeline cache and loads it into other devices of the same GPU.
///
/// A whole cache loads. A changed or cut-short cache doesn't, and no driver is given it, so
/// validation is silent. A device loads one cache. The header's unit tests cover another GPU's
/// data. The renderer's GPU tests cover drivers filling caches as pipelines are made.
fn pipeline_caches_load_what_this_gpu_saved_whole(log: &Path) {
    let first = device();
    assert_eq!(first.pipeline_cache().expect("no cache"), None);
    assert!(
        !first
            .load_pipeline_cache(&[], None)
            .expect("an empty cache")
    );
    let saved = first.pipeline_cache().expect("the cache's data");
    let saved = saved.expect("a cache");
    let message = panics(|| {
        let _ = first.load_pipeline_cache(&saved, None);
    });
    assert!(message.contains("cache once"), "{message}");
    drop(first);

    let file = Path::new("cut short/pipelines.bin");
    let loads = |data: &[u8]| {
        device()
            .load_pipeline_cache(data, Some(file))
            .expect("a cache")
    };
    assert!(loads(&saved), "whole");
    let mut changed = saved.clone();
    *changed.last_mut().expect("data") ^= 1;
    assert!(!loads(&changed), "changed");
    assert!(!loads(&saved[..saved.len() - 1]), "cut short");

    let log = std::fs::read_to_string(log).expect("the JSON log");
    let named = (log.lines())
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .any(|event| {
            event["code"] == codes::GPU_PIPELINE_CACHE.as_str()
                && event["path"] == file.display().to_string()
                && (event["message"].as_str()).is_some_and(|text| text.contains("cut short/"))
        });
    assert!(
        named,
        "no `gpu.pipeline_cache` warning names {}",
        file.display()
    );
}

/// Asks a device to capture its work, which the device refuses without RenderDoc.
///
/// Only RenderDoc's layer captures. The tests turn it off with the other implicit layers.
fn captures_are_refused_without_renderdoc() {
    let device = device();
    let error = device
        .start_capture()
        .err()
        .expect("no capture without RenderDoc");
    assert_eq!(error.code(), codes::GPU_NO_RENDERDOC, "{error:#}");
}

/// Breaks a Vulkan rule on purpose, and checks that validation's error reaches the JSON log
/// with its VUID and the debug name of the object involved.
fn validation_errors_reach_the_json_log(log: &Path) {
    const NAME: &str = "deliberately misviewed image";
    let instance = own_instance();
    let validation = instance.validation();
    let device = device_on(&instance);
    let image = ColorImage::new(&device, 4, 4, NAME).expect("an image");
    let info = vk::ImageViewCreateInfo::default()
        .image(image.raw())
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(vk::Format::R32_SFLOAT)
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        });
    // SAFETY: deliberately invalid: the view's format differs from the image's, and the image
    // wasn't made with a mutable format. Validation reports it before the driver sees it. Both
    // formats are 32 bits a texel, so the driver makes the view regardless. The view is destroyed
    // unused.
    unsafe {
        let view = device
            .raw()
            .create_image_view(&info, None)
            .expect("an image view");
        device.raw().destroy_image_view(view, None);
    }
    drop((image, device, instance));
    assert!(validation.messages() >= 1, "validation counted nothing");

    let log = std::fs::read_to_string(log).expect("the JSON log");
    let event = log
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|event| {
            event["code"] == codes::GPU_VALIDATION.as_str()
                && event["objects"]
                    .as_str()
                    .is_some_and(|objects| objects.contains(NAME))
        })
        .unwrap_or_else(|| panic!("the JSON log has no validation error naming {NAME:?}"));
    assert_eq!(event["level"], "ERROR");
    let vuid = event["vuid"].as_str().unwrap_or_default();
    assert!(
        vuid.starts_with("VUID-VkImageViewCreateInfo-"),
        "the VUID is {vuid:?}"
    );
}

/// Surfaces of AppKit's windows, on the main thread, where the harness runs the tests.
///
/// The windows don't show, because they're never ordered in.
#[cfg(target_os = "macos")]
mod appkit {
    use std::ptr::NonNull;

    use gg_gpu::{MetalInstance, MetalRays, Surface, Swapchain};
    use objc2::rc::{Retained, Weak, autoreleasepool};
    use objc2::runtime::AnyObject;
    use objc2::{Encode, Encoding, class, msg_send};
    use raw_window_handle::{
        AppKitWindowHandle, DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle,
        WindowHandle,
    };

    use super::*;

    // Without it, the process has no NSWindow.
    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {}

    const TWO_DOUBLES: &[Encoding] = &[Encoding::Double, Encoding::Double];

    /// A `CGSize`: its width and height.
    #[repr(C)]
    struct Size([f64; 2]);

    // SAFETY: the encoding is `CGSize`'s, whose fields lie as the array's do.
    unsafe impl Encode for Size {
        const ENCODING: Encoding = Encoding::Struct("CGSize", TWO_DOUBLES);
    }

    /// A `CGRect`: its origin, then its size.
    #[repr(C)]
    struct Rect([f64; 2], Size);

    // SAFETY: the encoding is `CGRect`'s, whose fields lie as these do.
    unsafe impl Encode for Rect {
        const ENCODING: Encoding = Encoding::Struct(
            "CGRect",
            &[Encoding::Struct("CGPoint", TWO_DOUBLES), Size::ENCODING],
        );
    }

    /// What a window's view has for a layer before its surface is made.
    #[derive(Clone, Copy, Debug)]
    enum Before {
        NoLayer,
        /// AppKit's own, as winit asks for.
        Backed,
        /// A `CAMetalLayer` already.
        Metal,
    }

    struct TestWindow {
        window: Retained<AnyObject>,
        view: Retained<AnyObject>,
    }

    // SAFETY: the tests send it messages and drop it only on the main thread. Another thread only
    // reads its view's address.
    unsafe impl Send for TestWindow {}
    // SAFETY: as above.
    unsafe impl Sync for TestWindow {}

    impl TestWindow {
        /// A window of `size` points, and a view of that size that isn't in it yet.
        fn new(size: [f64; 2], before: Before) -> Arc<Self> {
            let rect = || Rect([0.0, 0.0], Size(size));
            // SAFETY: these are AppKit's methods, on the main thread. 2 is a buffered backing
            // store, NSWindow's only kind, and 0 a window without a frame.
            unsafe {
                let _: Retained<AnyObject> = msg_send![class!(NSApplication), sharedApplication];
                let window = msg_send![
                    msg_send![class!(NSWindow), alloc],
                    initWithContentRect: rect(),
                    styleMask: 0_usize,
                    backing: 2_usize,
                    defer: true,
                ];
                let window: Retained<AnyObject> = window;
                let () = msg_send![&window, setReleasedWhenClosed: false];
                let view = msg_send![msg_send![class!(NSView), alloc], initWithFrame: rect()];
                let view: Retained<AnyObject> = view;
                if let Before::Metal = before {
                    let layer: Retained<AnyObject> = msg_send![class!(CAMetalLayer), new];
                    let () = msg_send![&view, setLayer: &*layer];
                }
                if let Before::Backed | Before::Metal = before {
                    let () = msg_send![&view, setWantsLayer: true];
                }
                Arc::new(Self { window, view })
            }
        }

        fn show_view(&self) {
            // SAFETY: NSWindow's method takes a view, on the main thread.
            let () = unsafe { msg_send![&self.window, setContentView: &*self.view] };
        }

        fn resize(&self, size: [f64; 2]) {
            // SAFETY: NSWindow's method takes a CGSize, on the main thread.
            let () = unsafe { msg_send![&self.window, setContentSize: Size(size)] };
        }

        fn layer(&self) -> Retained<AnyObject> {
            // SAFETY: NSView's method returns its layer or nil, on the main thread.
            let layer: Option<Retained<AnyObject>> = unsafe { msg_send![&self.view, layer] };
            layer.expect("the view has a layer")
        }

        fn scale(&self) -> f64 {
            // SAFETY: NSWindow's property is a CGFloat, read on the main thread.
            unsafe { msg_send![&self.window, backingScaleFactor] }
        }
    }

    impl Drop for TestWindow {
        fn drop(&mut self) {
            // SAFETY: NSWindow's method, on the main thread. The window isn't released by it.
            let () = unsafe { msg_send![&self.window, close] };
        }
    }

    impl HasWindowHandle for TestWindow {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            let view = NonNull::from(&*self.view).cast();
            // SAFETY: the view lives as long as the window, which the handle borrows.
            Ok(unsafe { WindowHandle::borrow_raw(AppKitWindowHandle::new(view).into()) })
        }
    }

    impl HasDisplayHandle for TestWindow {
        fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
            Ok(DisplayHandle::appkit())
        }
    }

    /// A layer's width, height and scale.
    fn size_and_scale(layer: &AnyObject) -> ([f64; 2], f64) {
        // SAFETY: CALayer's properties are a CGRect and a CGFloat.
        let (Rect(_, Size(size)), scale) =
            unsafe { (msg_send![layer, bounds], msg_send![layer, contentsScale]) };
        (size, scale)
    }

    /// An instance of a test's own that presents to windows, made before any.
    fn windowed_instance() -> Arc<Instance> {
        let instance = Instance::new(&InstanceDesc {
            app_name: "gpu tests",
            validation: true,
            windows: true,
        })
        .expect("a Vulkan instance");
        harness::assert_validating(&instance.validation());
        instance
    }

    /// Several windows present in one frame, each at its own size. Once they and their surfaces
    /// are dropped, nothing holds their views or layers.
    pub fn windows_free_their_views_and_layers() {
        let mut held = Vec::new();
        let validation = autoreleasepool(|_| {
            let sizes = [[64.0, 32.0], [48.0, 80.0], [20.0, 30.0]];
            let befores = [Before::Backed, Before::NoLayer, Before::Metal];
            let windows: Vec<_> = (sizes.into_iter().zip(befores))
                .map(|(size, before)| TestWindow::new(size, before))
                .collect();
            let instance = windowed_instance();
            let surfaces: Vec<Surface> = (windows.iter().zip(befores))
                .map(|(window, before)| {
                    window.show_view();
                    let name = format!("{before:?} window");
                    let surface = Surface::new(&instance, window.clone(), &name);
                    let surface = surface.expect("a surface");
                    held.push((before, "view", Weak::from_retained(&window.view)));
                    held.push((before, "layer", Weak::from_retained(&window.layer())));
                    surface
                })
                .collect();
            let device = Device::new(
                &instance,
                GpuChoice::Best,
                Some(&surfaces[0]),
                None,
                None,
                None,
                None,
            );
            let device = device.expect("a GPU that supports Vulkan 1.4");
            let mut swapchains: Vec<Swapchain> = (surfaces.into_iter())
                .map(|surface| Swapchain::new(&device, surface, 1, 1, true).expect("a swapchain"))
                .collect();
            for swapchain in &mut swapchains {
                swapchain.set_visible(true);
            }
            let mut frames = Frames::new(&device).expect("frames");
            let (graph, passes) = clearing(swapchains.len(), [0.0, 0.0, 0.0, 1.0]);
            let mut frame = frames
                .begin(swapchains.iter_mut().map(Target::Swapchain), &graph)
                .expect("a frame")
                .expect("images to present");
            for ((pass, window), size) in passes.into_iter().zip(&windows).zip(sizes) {
                let (_, scale) = size_and_scale(&window.layer());
                let pixels = size.map(|points| (points * scale) as u32);
                let pass = frame.render(pass).expect("the window's image");
                assert_eq!(pass.size(), pixels);
            }
            frame.submit().expect("the frame's submission");
            instance.validation()
        });
        // Core Animation holds the layers it has changes of until they're committed.
        // SAFETY: CATransaction's `flush` takes and returns nothing.
        let () = autoreleasepool(|_| unsafe { msg_send![class!(CATransaction), flush] });
        let leaked: Vec<_> = (held.iter())
            .filter(|(.., object)| object.load().is_some())
            .map(|(before, what, _)| (before, what))
            .collect();
        assert!(leaked.is_empty(), "still held: {leaked:?}");
        check(&validation);
    }

    /// A swapchain keeps an image for the next frame, which takes it without a wait. One kept goes
    /// with a swapchain that's rebuilt or dropped before a frame takes it.
    pub fn frames_take_the_images_kept_for_them() {
        let validation = autoreleasepool(|_| {
            let window = TestWindow::new([64.0, 32.0], Before::Backed);
            window.show_view();
            let instance = windowed_instance();
            let surface = Surface::new(&instance, window.clone(), "window").expect("a surface");
            let device = Device::new(
                &instance,
                GpuChoice::Best,
                Some(&surface),
                None,
                None,
                None,
                None,
            )
            .expect("a GPU that supports Vulkan 1.4");
            let mut swapchain = Swapchain::new(&device, surface, 64, 32, true).expect("made");
            let mut frames = Frames::new(&device).expect("frames");
            let (graph, passes) = clearing(1, [0.0, 0.0, 0.0, 1.0]);
            for i in 0..24 {
                let mut frame = frames
                    .begin([Target::Swapchain(&mut swapchain)], &graph)
                    .expect("a frame")
                    .expect("an image to present");
                frame.render(passes[0]).expect("the window's image");
                frame.submit().expect("the frame's submission");
                // Some frames find none kept, and asking again keeps the one there is.
                for _ in 0..i % 3 {
                    frames.await_next(Some(&mut swapchain)).expect("a wait");
                }
                match i {
                    8 => {
                        window.resize([80.0, 48.0]);
                        swapchain.resize(80, 48);
                    }
                    11 => swapchain.set_vsync(false),
                    14 => swapchain.set_vsync(true),
                    _ => {}
                }
            }
            frames.await_next(Some(&mut swapchain)).expect("a wait");
            drop((frames, swapchain));
            instance.validation()
        });
        check(&validation);
    }

    /// A clear takes little enough recording that Metal can still be building the frame's
    /// instances when Vulkan submits it. The build's signal must precede the present.
    pub fn presents_wait_for_metals_instance_builds() {
        let validation = autoreleasepool(|_| {
            let window = TestWindow::new([64.0, 32.0], Before::Backed);
            window.show_view();
            let instance = windowed_instance();
            let surface = Surface::new(&instance, window.clone(), "window").expect("a surface");
            let device = Device::new(
                &instance,
                GpuChoice::Best,
                Some(&surface),
                None,
                None,
                None,
                None,
            )
            .expect("a GPU that supports Vulkan 1.4");
            if !device.metal_rays() {
                harness::skip("no Metal rays");
                return instance.validation();
            }
            let mut swapchain = Swapchain::new(&device, surface, 64, 32, true).expect("made");
            let mut frames = Frames::new(&device).expect("frames");
            let (graph, passes) = clearing(1, [0.0, 0.0, 0.0, 1.0]);
            let mut rays = MetalRays::new(&device).expect("Metal rays");
            rays.triangles(0, &[[0, 0, 0], [1, 0, 0], [0, 1, 0]], &[0, 1, 2])
                .expect("one triangle");
            let mut image = ColorImage::new(&device, 4, 4, "offscreen").expect("an image");
            for offscreen in [false, true] {
                let target = if offscreen {
                    Target::Image(&mut image)
                } else {
                    Target::Swapchain(&mut swapchain)
                };
                let mut frame = frames
                    .begin([target], &graph)
                    .expect("a frame")
                    .expect("a target to clear");
                let instances = (0..16_384).map(|id| MetalInstance {
                    id,
                    triangles: 0,
                    columns: [
                        [1.0, 0.0, 0.0],
                        [0.0, 1.0, 0.0],
                        [0.0, 0.0, 1.0],
                        [(id % 128) as f32, (id / 128) as f32, 0.0],
                    ],
                    both_faces: false,
                    tested: false,
                });
                rays.build(&mut frame, instances).expect("instances");
                frame.render(passes[0]).expect("a clear");
                frame.submit().expect("the frame's submission");
                if offscreen {
                    // The next frame presents without issuing a build of its own.
                    let mut frame = frames
                        .begin([Target::Swapchain(&mut swapchain)], &graph)
                        .expect("a frame")
                        .expect("an image to present");
                    frame.render(passes[0]).expect("the window's image");
                    frame.submit().expect("the frame's submission");
                }
            }
            drop((frames, rays, swapchain));
            instance.validation()
        });
        check(&validation);
    }

    /// The layer a surface makes follows its view's size and its window's scale. Another surface
    /// for the window presents to the same layer.
    pub fn layers_take_their_windows_size_and_scale() {
        let validation = autoreleasepool(|_| {
            let shown = TestWindow::new([64.0, 32.0], Before::Backed);
            let instance = windowed_instance();
            let surface = |window: &Arc<TestWindow>| {
                Surface::new(&instance, window.clone(), "window").expect("a surface")
            };
            shown.show_view();
            let first = surface(&shown);
            let layer = shown.layer();
            assert_eq!(size_and_scale(&layer), ([64.0, 32.0], shown.scale()));
            let _second = surface(&shown);
            drop(first);
            assert_eq!(Retained::as_ptr(&shown.layer()), Retained::as_ptr(&layer));
            shown.resize([80.0, 48.0]);
            assert_eq!(size_and_scale(&layer), ([80.0, 48.0], shown.scale()));

            // A view that goes into a window changes scale as one does whose window moves to
            // another display, which a test can't do. No display's scale is 5.
            for before in [Before::Backed, Before::NoLayer] {
                let hidden = TestWindow::new([64.0, 32.0], before);
                let _surface = surface(&hidden);
                let layer = hidden.layer();
                // SAFETY: CALayer's property is a CGFloat.
                let () = unsafe { msg_send![&layer, setContentsScale: 5.0_f64] };
                hidden.show_view();
                assert_eq!(
                    size_and_scale(&layer),
                    ([64.0, 32.0], hidden.scale()),
                    "{before:?}"
                );
            }
            instance.validation()
        });
        check(&validation);
    }

    /// Only the main thread may use AppKit, so a surface is refused on another.
    pub fn surfaces_are_refused_off_the_main_thread() {
        let window = TestWindow::new([64.0, 32.0], Before::Backed);
        let instance = windowed_instance();
        let made = std::thread::scope(|scope| {
            let making =
                scope.spawn(|| Surface::new(&instance, window.clone(), "window").map(drop));
            making.join().expect("no panic")
        });
        assert_eq!(made.expect_err("another thread").code(), codes::GPU_WINDOW);
    }

    /// Dropping a swapchain after its device hung leaves both the swapchain and its surface
    /// undestroyed, without destroying the surface first (VUID-vkDestroySurfaceKHR-surface-01266).
    pub fn hung_devices_leave_swapchains_and_surfaces_undestroyed() {
        let validation = autoreleasepool(|_| {
            let window = TestWindow::new([64.0, 32.0], Before::Backed);
            window.show_view();
            let instance = windowed_instance();
            let validation = instance.validation();
            let surface =
                Surface::new(&instance, window.clone(), "hung window").expect("a surface");
            let device = Device::new(
                &instance,
                GpuChoice::Best,
                Some(&surface),
                None,
                None,
                None,
                None,
            )
            .expect("a GPU that supports Vulkan 1.4");
            let swapchain = Swapchain::new(&device, surface, 64, 32, true).expect("a swapchain");
            let (slice, deadline) = (Duration::from_millis(20), Duration::from_millis(100));
            let error = harness::miss_a_signal(&device, slice, deadline).expect_err("a hang");
            assert_eq!(error.code(), codes::GPU_HANG, "{error:#}");
            drop((swapchain, device, instance));
            validation
        });
        check(&validation);
    }
}
