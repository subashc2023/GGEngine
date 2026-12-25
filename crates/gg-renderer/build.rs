//! Compiles `shaders/` to SPIR-V with `slangc`, running as many compiles at once as cargo runs
//! jobs.
//!
//! The `slangc` is `SLANGC` if set, else the Vulkan SDK's under `VULKAN_SDK`, else the first on the
//! path. The crate gets the same one as `GG_SLANGC` and compiles games' shaders with it.

use std::env;
use std::path::{self, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

/// Shaders that draw, each a vertex and a fragment shader.
const SHADERS: [&str; 19] = [
    "circle",
    "egui",
    "grid",
    "line",
    "model",
    "model_glass",
    "model_masked",
    "model_opaque",
    "model_refracting",
    "outline",
    "panel",
    "particles",
    "sky",
    "sprite",
    "sprite_cut",
    "sprite_kept",
    "text",
    "tonemap",
    "view",
];

/// Shaders that compute, with their entry points.
const COMPUTE: [(&str, &[&str]); 33] = [
    (
        "ao",
        &[
            "prefilter_main",
            "occlusion_main",
            "denoise_main",
            "denoise_last_main",
            "upsample_main",
        ],
    ),
    (
        "atmosphere",
        &[
            "transmittance_main",
            "multiple_main",
            "sky_view_main",
            "aerial_main",
            "cube_main",
        ],
    ),
    ("behind", &["copy_main", "down_main"]),
    (
        "bloom",
        &["first_main", "down_main", "up_main", "composite_main"],
    ),
    ("clusters", &["bin_main"]),
    ("cull", &["choose_main", "offsets_main", "write_main"]),
    (
        "depth_of_field",
        &[
            "coc_resolve_main",
            "downsample_main",
            "prefilter_main",
            "tiles_main",
            "dilate_main",
            "gather_main",
            "composite_main",
        ],
    ),
    ("emit", &["emit_main", "grow_main", "moved_main"]),
    ("focus", &["clear_main", "focus_main", "band_main"]),
    (
        "exposure",
        &["clear_main", "histogram_main", "average_main"],
    ),
    ("fogging", &["fog_main"]),
    ("fog_volume", &["air_main", "light_main", "sum_main"]),
    ("gather", &["gather_main"]),
    ("glass_rays", &["glass_rays_main"]),
    ("lens", &["lens_main"]),
    ("meshlets", &["meshlets_main"]),
    ("opacity", &["opacity_main"]),
    (
        "near_light",
        &["points_main", "accumulate_main", "blur_main", "spread_main"],
    ),
    (
        "motion_blur",
        &[
            "velocity_main",
            "tiles_main",
            "neighbors_main",
            "gather_main",
        ],
    ),
    ("outline_distances", &["distances_main"]),
    (
        "probes",
        &[
            "clear_main",
            "entering_main",
            "schedule_main",
            "ways_main",
            "states_main",
            "irradiance_main",
            "distances_main",
        ],
    ),
    ("pyramid", &["depth_main", "reduce_main"]),
    (
        "reflections",
        &[
            "depth_main",
            "reduce_main",
            "trace_main",
            "prepare_dispatch_main",
            "blur_main",
            "keep_main",
        ],
    ),
    ("resolve", &["resolve_main"]),
    ("view_blur", &["first_main", "last_main"]),
    ("view_distances", &["distances_main"]),
    ("view_mode", &["view_mode_main"]),
    ("skin", &["skin_main"]),
    ("smaa", &["edges_main", "weights_main", "blend_main"]),
    ("taa", &["resolve_main"]),
    (
        "trace",
        &[
            "trace_main",
            "trace_coated_main",
            "trace_sized_main",
            "trace_coated_sized_main",
            "trace_cloth_main",
            "probes_main",
            "rt_reflections_main",
            "near_main",
            "emitters_centroids_main",
            "emitters_morton_main",
            "emitters_radix_hist_main",
            "emitters_radix_scan_main",
            "emitters_radix_scatter_main",
            "emitters_topology_main",
            "emitters_partition_main",
            "emitters_leaves_main",
            "emitters_subtrees_main",
            "emitters_trunk_main",
            "sky_weights_main",
            "sky_main",
        ],
    ),
    ("visibility", &["shade_main", "normal_main", "motion_main"]),
    (
        "prefilter",
        &[
            "cube_main",
            "downsample_main",
            "irradiance_main",
            "specular_main",
            "brdf_main",
        ],
    ),
];

fn main() {
    println!("cargo::rerun-if-env-changed=SLANGC");
    println!("cargo::rerun-if-env-changed=VULKAN_SDK");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let slangc = slangc();
    let Some(name) = slangc.to_str() else {
        panic!(
            "slangc's path, {}, isn't UTF-8; set SLANGC to one that is",
            slangc.display()
        );
    };
    if slangc.components().count() > 1 {
        // Replacing the compiler binary in place recompiles the shaders.
        println!("cargo::rerun-if-changed={name}");
    } else {
        // A bare name is resolved through PATH, so PATH changes re-probe slangc.
        println!("cargo::rerun-if-env-changed=PATH");
    }
    println!("cargo::rustc-env=GG_SLANGC={name}");
    check_release(&slangc);
    // The whole directory, so a change to an included file recompiles too.
    println!("cargo::rerun-if-changed=shaders");
    let mut jobs = Jobs::default();
    let drawing: &[(&str, &str)] = &[("vertex_main", "vertex"), ("fragment_main", "fragment")];
    for shader in SHADERS {
        jobs.add(shader, shader, drawing);
    }
    // The upscaling: colors and IDs, colors alone, or IDs alone.
    let alone = &[("colors_main", "fragment"), ("ids_main", "fragment")];
    let upscaling = [drawing, alone].concat();
    jobs.add("upscale", "upscale", &upscaling);
    // The atmosphere's drawn sky, compiled apart from its tables' compute shaders.
    jobs.add("atmosphere", "atmosphere_sky", drawing);
    // The masked model shader's cut-out shadows, compiled apart from it. So the masked model shader
    // keeps to games' shaders' contract of two entry points.
    let shadow = &[("vertex_main", "vertex"), ("shadow_main", "fragment")];
    jobs.add("model_masked", "model_masked_shadow", shadow);
    // The cut sprite shader's shadows, likewise.
    jobs.add("sprite_cut", "sprite_cut_shadow", shadow);
    // What passes through glass, and its normals for its rays, likewise apart.
    let through = &[
        ("vertex_main", "vertex"),
        ("through_main", "fragment"),
        ("front_main", "fragment"),
    ];
    jobs.add("model_glass", "model_glass_through", through);
    // The back faces of solids' glass that bends light, what's past them, and the glass's normals,
    // likewise apart.
    let backs = &[
        ("vertex_main", "vertex"),
        ("back_main", "fragment"),
        ("beyond_main", "fragment"),
        ("front_main", "fragment"),
    ];
    jobs.add("model_refracting", "model_refracting_backs", backs);
    // What glass lets through of the shadows' light, into their maps of it, likewise apart.
    let passing = &[("vertex_main", "vertex"), ("passing_main", "fragment")];
    jobs.add("model_glass", "model_glass_passing", passing);
    jobs.add("model_refracting", "model_refracting_passing", passing);
    // What draws on the canvas, for that pass, whose target holds what shows through it.
    let canvas = &[("vertex_main", "vertex"), ("canvas_main", "fragment")];
    for name in ["circle", "panel", "sprite", "text"] {
        jobs.add(name, &format!("{name}_canvas"), canvas);
    }
    // The opaque and masked model shaders' meshlets, through vertex shaders or a mesh shader. Each
    // compiles apart, so a device without mesh shaders takes no mesh shader's SPIR-V. The mesh
    // shader compiles only by itself: gg-gpu's `GraphicsDesc::mesh` says why.
    let meshlets = ("meshlet_vertex_main", "vertex");
    for name in ["model_opaque", "model_masked"] {
        let entries = &[meshlets, ("fragment_main", "fragment")];
        jobs.add(name, &format!("{name}_meshlets"), entries);
        let mesh = &[("mesh_main", "mesh")];
        jobs.add(name, &format!("{name}_mesh"), mesh);
        // Their meshlets into the visibility buffer compile the same way, with the mesh shader by
        // itself. Its fragment shader is by itself too, because it reads its primitive's ID. Only
        // devices drawing through mesh shaders enable that capability.
        let entries = &[
            ("meshlet_visibility_main", "vertex"),
            ("visibility_main", "fragment"),
        ];
        jobs.add(name, &format!("{name}_visibility"), entries);
        let mesh = &[("mesh_visibility_main", "mesh")];
        jobs.add(name, &format!("{name}_visibility_mesh"), mesh);
        let fragment = &[("visibility_primitive_main", "fragment")];
        let spirv = format!("{name}_visibility_primitive");
        jobs.add(name, &spirv, fragment);
        // Their normals and motion, for reflections and ambient occlusion, compile apart like the
        // masked one's shadows. There are two: by index, and by meshlets through vertex shaders.
        // Mesh shader pipelines take the first's fragment shaders.
        let normals = &[
            ("vertex_main", "vertex"),
            ("normal_main", "fragment"),
            ("motion_main", "fragment"),
        ];
        jobs.add(name, &format!("{name}_normals"), normals);
        // Their shadows from a light of some size, cut at its sphere, likewise apart.
        let lamp = &[("vertex_main", "vertex"), ("lamp_main", "fragment")];
        jobs.add(name, &format!("{name}_lamp"), lamp);
        let normals = &[
            meshlets,
            ("normal_main", "fragment"),
            ("motion_main", "fragment"),
        ];
        jobs.add(name, &format!("{name}_meshlets_normals"), normals);
    }
    // The shaders of materials with layers over them (shaders/layers.slang). Only what shades, or
    // finds normals, differs: the rest of their modules are the plain shaders' own.
    let layered = &["LAYERED"];
    for name in ["model", "model_opaque", "model_masked"] {
        jobs.add_defined(name, &format!("{name}_layered"), drawing, layered);
    }
    for name in ["model_opaque", "model_masked"] {
        let entries = &[meshlets, ("fragment_main", "fragment")];
        jobs.add_defined(name, &format!("{name}_layered_meshlets"), entries, layered);
        for (spirv, vertex) in [
            ("normals", ("vertex_main", "vertex")),
            ("meshlets_normals", meshlets),
        ] {
            let normals = &[
                vertex,
                ("normal_main", "fragment"),
                ("motion_main", "fragment"),
            ];
            jobs.add_defined(name, &format!("{name}_layered_{spirv}"), normals, layered);
        }
    }
    let shaded = &[("shade_main", "compute"), ("normal_main", "compute")];
    jobs.add_defined("visibility", "visibility_layered", shaded, layered);
    let shadow = &[meshlets, ("shadow_main", "fragment")];
    let spirv = "model_masked_meshlets_shadow";
    jobs.add("model_masked", spirv, shadow);
    for (shader, entries) in COMPUTE {
        let entries: Vec<_> = (entries.iter()).map(|&entry| (entry, "compute")).collect();
        jobs.add(shader, shader, &entries);
    }
    // The path tracer without ray queries, compiled apart from the one with them, with the passes
    // that trace nothing. So a device without them takes no SPIR-V that needs them.
    let walked = &[
        ("walk_main", "compute"),
        ("walk_coated_main", "compute"),
        ("walk_sized_main", "compute"),
        ("walk_coated_sized_main", "compute"),
        ("walk_cloth_main", "compute"),
        ("probes_main", "compute"),
        ("rt_reflections_main", "compute"),
        ("near_main", "compute"),
        ("emitters_centroids_main", "compute"),
        ("emitters_morton_main", "compute"),
        ("emitters_radix_hist_main", "compute"),
        ("emitters_radix_scan_main", "compute"),
        ("emitters_radix_scatter_main", "compute"),
        ("emitters_topology_main", "compute"),
        ("emitters_partition_main", "compute"),
        ("emitters_leaves_main", "compute"),
        ("emitters_subtrees_main", "compute"),
        ("emitters_trunk_main", "compute"),
        ("sky_weights_main", "compute"),
        ("sky_main", "compute"),
    ];
    jobs.add_defined("trace", "trace_walked", walked, &["WALKED_PROBES"]);
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        jobs.add_defined(
            "trace",
            "trace_metal",
            &[
                ("rt_generate_main", "compute"),
                ("rt_reflections_main", "compute"),
            ],
            &["WALKED_PROBES", "METAL_INTERSECTIONS"],
        );
    }
    // The screen's reflections in fog that has a volume, apart: what lights the air is much code for
    // views that have none.
    let tracing = &[("trace_main", "compute")];
    jobs.add_defined(
        "reflections",
        "reflections_in_air",
        tracing,
        &["LIGHTS_AIR"],
    );
    // Lit particles, apart for the same reason.
    jobs.add_defined("particles", "particles_lit", drawing, &["LIGHTS_AIR"]);
    // The path tracer by itself, for its digest: `trace` and `trace_walked` hold the raster's rays
    // too, whose edits change nothing paths find.
    let paths: Vec<_> = (walked.iter())
        .chain(&[("trace_main", "compute")])
        .filter(|(entry, _)| !matches!(*entry, "probes_main" | "rt_reflections_main" | "near_main"))
        .copied()
        .collect();
    jobs.add_defined("trace", TRACER, &paths, &["WALKED_PROBES"]);
    jobs.run(&slangc, &out);
    println!("cargo::rustc-env=GG_TRACER={}", tracer_digest(&out));
}

/// What the path tracer by itself compiles into, which nothing runs.
const TRACER: &str = "tracer";

/// The shaders besides the tracer's that make what paths read: the skies, the masks' micromaps and
/// skinned vertices.
const TRACED_SHADERS: [&str; 4] = ["atmosphere", "opacity", "prefilter", "skin"];

/// The code that feeds the tracer, tables and all. `src/ggx_ltc.rs`'s table is the raster's alone.
const TRACED_SOURCES: [&str; 6] = [
    "src/cloth.rs",
    "src/ggx_coat.rs",
    "src/ggx_glass.rs",
    "src/ggx_layers.rs",
    "src/trace.rs",
    "src/traced.rs",
];

/// A digest of what decides the light paths find: the shaders as compiled in `out`, and the code.
///
/// The crate gets it as `gg_renderer::TRACER`. The code counts as written, so a comment changes it.
fn tracer_digest(out: &Path) -> String {
    let compiled = [TRACER].into_iter().chain(TRACED_SHADERS);
    let compiled = compiled.map(|name| out.join(format!("{name}.spv")));
    let mut hash = gg_sha256::Hasher::new();
    for path in compiled.chain(TRACED_SOURCES.map(PathBuf::from)) {
        if path.starts_with("src") {
            println!("cargo::rerun-if-changed={}", path.display());
        }
        let bytes = std::fs::read(&path)
            .unwrap_or_else(|error| panic!("can't read {}: {error}", path.display()));
        // Its length keeps one file's end apart from the next one's start.
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(&bytes);
    }
    gg_sha256::hex(&hash.finalize())[..32].to_owned()
}

/// The compiles `main` queues, which [`Jobs::run`] runs at once.
#[derive(Default)]
struct Jobs(Vec<Job>);

/// Entry points of `shaders/<shader>.slang`, each with its stage, compiled into `<spirv>.spv`.
struct Job {
    shader: String,
    spirv: String,
    entries: Vec<(String, String)>,
    defines: Vec<String>,
}

impl Jobs {
    fn add(&mut self, shader: &str, spirv: &str, entries: &[(&str, &str)]) {
        self.add_defined(shader, spirv, entries, &[]);
    }

    fn add_defined(
        &mut self,
        shader: &str,
        spirv: &str,
        entries: &[(&str, &str)],
        defines: &[&str],
    ) {
        let entries = entries.iter();
        let entries = entries.map(|&(entry, stage)| (entry.to_owned(), stage.to_owned()));
        self.0.push(Job {
            shader: shader.to_owned(),
            spirv: spirv.to_owned(),
            entries: entries.collect(),
            defines: defines.iter().map(|&d| d.to_owned()).collect(),
        });
    }

    /// Runs every compile, as many at once as cargo runs jobs, and panics with the first failure.
    ///
    /// Each edit under `shaders/` reruns every compile. One at a time, they took about 7 s.
    fn run(self, slangc: &Path, out: &Path) {
        let jobs = self.0;
        // Cargo's `-j`, which build scripts get as `NUM_JOBS`.
        let workers = env::var("NUM_JOBS")
            .ok()
            .and_then(|jobs| jobs.parse().ok())
            .or_else(|| thread::available_parallelism().ok().map(usize::from))
            .unwrap_or(1)
            .clamp(1, jobs.len().max(1));
        let next = AtomicUsize::new(0);
        let mut failures: Vec<(usize, String)> = thread::scope(|scope| {
            let workers: Vec<_> = (0..workers)
                .map(|_| {
                    scope.spawn(|| {
                        let mut failures = Vec::new();
                        loop {
                            let index = next.fetch_add(1, Ordering::Relaxed);
                            let Some(job) = jobs.get(index) else {
                                return failures;
                            };
                            if let Err(failure) = compile(slangc, out, job) {
                                failures.push((index, failure));
                            }
                        }
                    })
                })
                .collect();
            let workers = workers.into_iter();
            let failures = workers.flat_map(|worker| worker.join().expect("a compile panicked"));
            failures.collect()
        });
        // The first in `main`'s order, so a broken shader reports the same failure every build.
        failures.sort_by_key(|&(index, _)| index);
        if let Some((_, failure)) = failures.into_iter().next() {
            panic!("{failure}");
        }
    }
}

/// Compiles `job` with `slangc` into `out`, or says why it couldn't.
fn compile(slangc: &Path, out: &Path, job: &Job) -> Result<(), String> {
    let source = format!("shaders/{}.slang", job.shader);
    let mut command = Command::new(slangc);
    command
        .arg(&source)
        // The same flags `compile` in src/shader/mod.rs uses for games' shaders; it says why.
        .args(["-target", "spirv", "-fvk-use-entrypoint-name"])
        .arg("-O0")
        .arg("-matrix-layout-column-major")
        .args(["-warnings-as-errors", "38006"])
        .args(["-warnings-disable", "39001"]);
    for define in &job.defines {
        command.arg(format!("-D{define}"));
    }
    for (entry, stage) in &job.entries {
        command.args(["-entry", entry, "-stage", stage]);
    }
    let output = command
        .arg("-o")
        .arg(out.join(format!("{}.spv", job.spirv)))
        .output()
        .map_err(|error| {
            format!(
                "can't run {}: {error}; run `gg setup` (`cargo gg setup` in the engine's workspace), \
                 or set SLANGC to slangc's path",
                slangc.display()
            )
        })?;
    if !output.status.success() {
        return Err(format!(
            "slangc failed on {source}:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

/// Warns if `slangc` isn't the release CI pins, its action's `SLANG`.
///
/// Each release's SPIR-V differs, so a shader test can pass under one and fail under another.
/// `the_model_shaders_load_the_frame_whole` did so under 2025.23.2 and 2026.20. Silent where
/// either release can't be read.
fn check_release(slangc: &Path) {
    const ACTION: &str = "../../.github/actions/slangc/action.yml";
    println!("cargo::rerun-if-changed={ACTION}");
    let Ok(action) = std::fs::read_to_string(ACTION) else {
        return;
    };
    let Some(pinned) = action.lines().find_map(|line| {
        let value = line.trim().strip_prefix("SLANG:")?.trim();
        Some(value.trim_matches('"').to_owned())
    }) else {
        return;
    };
    // slangc prints its release to stderr, as `2026.17-25-gc7954ebd1` or `2025.23.2`.
    let Ok(output) = Command::new(slangc).arg("-version").output() else {
        return;
    };
    let printed = String::from_utf8_lossy(&output.stderr);
    let release = printed.trim();
    if release.is_empty() {
        return;
    }
    let same = release
        .strip_prefix(&pinned)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['-', '.']));
    if !same {
        println!(
            "cargo::warning=slangc {release}, at {}, isn't {pinned}, the release CI builds with: \
             shaders' tests may pass here and fail there. Set SLANGC to a slangc {pinned}",
            slangc.display()
        );
    }
}

/// Returns slangc's path, absolute unless it's a bare name to look up on the path.
///
/// The path is absolute because the build runs in the crate's directory, and games' shaders
/// compile wherever they run.
fn slangc() -> PathBuf {
    let found = found();
    if found.components().count() > 1 {
        path::absolute(&found).unwrap_or_else(|error| {
            panic!(
                "can't make slangc's path, {}, absolute: {error}",
                found.display()
            )
        })
    } else {
        found
    }
}

fn found() -> PathBuf {
    if let Some(path) = env::var_os("SLANGC") {
        return path.into();
    }
    let exe = if cfg!(windows) {
        "slangc.exe"
    } else {
        "slangc"
    };
    if let Some(sdk) = env::var_os("VULKAN_SDK") {
        // The SDK's tools are in `Bin` on Windows and `bin` elsewhere.
        for dir in ["Bin", "bin"] {
            let path = PathBuf::from(&sdk).join(dir).join(exe);
            if path.exists() {
                return path;
            }
        }
    }
    PathBuf::from(exe)
}
