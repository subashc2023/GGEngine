//! GPU tests against reference images, on the loader's GPU (lavapipe in Linux CI).
//!
//! The tests' main turns off the loader's implicit layers before any thread exists. It then runs
//! the tests whose names contain a non-flag argument, or all of them if there is none. Renderers
//! share an instance, except in tests of how one is made. `GG_UPDATE_REFERENCES=1` writes each
//! output as its new reference.

// For setting the environment; see the SAFETY comment.
#![allow(unsafe_code)]
#![allow(clippy::let_underscore_must_use, reason = "tests discard freely")]

use std::collections::HashSet;
use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, FRAC_PI_6, PI, SQRT_2};
use std::f64::consts::FRAC_1_SQRT_2 as FRAC_1_SQRT_2_F64;
use std::fs::{self, File};
use std::io::BufWriter;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bytemuck::NoUninit;
use gg_core::math::{self, DVec3, Mat4, Quat, Vec2, Vec3, Vec4};
use gg_diag::Code;
use gg_gpu::ColorSpace;
use gg_gpu::harness::{self, Tests};
use gg_renderer::{
    AlphaMode, AmbientOcclusion, Antialiasing, Atmosphere, AutoExposure, Births, Blend, Bursts,
    Channel, Circle, ColorGrading, ColorVision, CutBefore, DEFAULT_UPLOAD_BUDGET, DepthOfField,
    DisplayOutput, DrawCounts, Draws, EguiFrame, Emission, EmitterShape, Fog, FrameImage, Glyph,
    Grid, GridLines, Hdr, ImageKind, KeptSprite, KeptSprites, Lens, Line, Lod, Lods,
    MAX_MESHLET_TRIANGLES, MAX_MESHLET_VERTICES, Map, Material, Materials, Mesh, MeshDraw, Meshes,
    Meshlet, Meshlets, Mipmaps, ModelMesh, ModelVertex, MotionBlur, Outline, PackedVertex, Panel,
    Particles, PixelPick, Pixels, Pose, Projection, Reflections, RenderData, RenderLight,
    RenderLightKind, Renderer, Sampled, Sampler, Scene, Settings, Shader, Shaders, ShadowDrawn,
    ShadowMoved, ShadowQuality, SkinVertex, SkyImage, Sprite, SpriteSheet, TRACED_BOUNCES, Texels,
    Texture, Textures, TiltShift, Tonemapper, Tracing, UploadPath, Uploads, ViewCallback, ViewMode,
    Viewpoint, Viewport, Vulkan, Workflow, Wrap, codes,
};

/// Runs each test by name. With `uploading by`, it passes the upload path to each test and names
/// the path in the test's name.
macro_rules! run {
    ($tests:ident $(, $test:ident)+ $(,)?) => {
        $($tests.run(stringify!($test), $test);)+
    };
    ($tests:ident uploading by $path:ident $(, $test:ident)+ $(,)?) => {
        $($tests.run(&format!("{} uploading by {}", stringify!($test), $path), || $test($path));)+
    };
    ($tests:ident by meshlets $(, $test:ident)+ $(,)?) => {
        $($tests.run(&format!("{} by meshlets", stringify!($test)), $test);)+
    };
    ($tests:ident walking hierarchies $(, $test:ident)+ $(,)?) => {
        $($tests.run(&format!("{} walking hierarchies", stringify!($test)), $test);)+
    };
}

fn main() -> ExitCode {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("logs");
    // SAFETY: no other thread exists yet.
    let log = unsafe { harness::begin("renderer-gpu-tests", &dir) };

    let mut tests = Tests::from_args();
    run!(
        tests,
        ui_matches_its_reference,
        sprites_match_their_reference,
        kept_sprites_draw_as_sprites_between_ticks,
        lit_sprites_shade_by_their_normals_and_surfaces,
        cut_sprites_write_depth_and_cut_out,
        batches_match_their_reference,
        circles_match_their_reference,
        panels_match_their_reference,
        a_panel_shows_through_its_mask_once_that_has_streamed,
        text_matches_its_reference,
        text_effects_match_their_reference,
        the_canvas_matches_its_reference,
        the_canvas_shows_its_colors_under_any_tonemapper,
        outlines_match_their_reference,
        tonemappers_match_their_reference,
        colors_past_a_half_float_show_as_its_brightest,
        bloom_spreads_light_round_what_is_bright_and_no_further,
        a_lone_bright_pixel_blooms_less_than_a_square_of_its_light,
        color_grading_transforms_as_it_says,
        dithering_keeps_a_gradients_mean_and_breaks_its_bands,
        a_translucent_canvas_is_dithered_without_a_tonemapper,
        dark_shades_have_no_bands,
        black_stays_0_whatever_the_display_is_set_to,
        hdr_keeps_sdrs_mid_tones_and_rolls_highlights_off_to_its_peak,
        color_visions_part_confused_colors_and_keep_grays,
        brightness_bends_the_mid_tones_alone,
        a_view_blur_is_a_soft_defocus,
        a_still_blurred_view_is_kept_and_goes_on_as_if_drawn,
        a_kept_view_is_drawn_again_once_it_would_differ,
        an_hdr_output_shows_outlines_and_ui_and_reads_back_sdr,
        exposure_adapts_frame_by_frame_from_a_bright_view_to_a_dark_one,
        exposure_meters_between_its_percentiles,
        a_viewports_exposure_adapts_apart_from_the_games_own,
        an_exposure_jump_under_antialiasing_leaves_no_ghost,
        a_sprites_new_frame_under_antialiasing_leaves_no_ghost,
        a_still_cut_sprite_settles_under_antialiasing,
        a_hopping_cut_sprite_lands_without_a_ghost,
        a_cut_sprites_new_cell_under_antialiasing_leaves_no_ghost,
        auto_exposed_frames_match_their_reference,
        depth_of_field_blurs_what_is_off_its_focus,
        tilt_shift_blurs_the_rows_past_its_band,
        motion_blur_smears_what_moves_and_the_turning_camera,
        lenses_vignette_fringe_and_grain_the_view,
        shaders_read_the_frames_data,
        lights_shade_as_the_brdf_defines,
        back_faces_flip_their_normal_maps,
        lit_spheres_match_their_reference,
        many_lights_match_their_reference,
        a_uniform_sky_lights_white_as_itself,
        the_sky_shows_each_way_behind_the_world,
        sky_lit_spheres_match_their_reference,
    );
    run_cornell_boxes(&mut tests, "");
    run!(
        tests,
        the_rasters_lights_match_cycles_in_the_cornell_box,
        path_traced_ground_shades_as_its_brdf,
        path_traced_sky_light_is_drawn_toward_a_bright_patch,
        path_traced_sunlight_matches_the_rasters,
        the_rasters_sky_light_matches_paths_traced,
        the_rasters_sky_light_matches_paths_traced_at_grazing,
        the_rasters_sky_light_under_taa_matches_paths_traced,
        a_windows_reflection_under_taa_streaks_as_the_paths_do,
        the_rasters_glass_matches_paths_traced,
        path_traced_light_leaves_the_rasters_passes_alone,
        path_traced_light_accumulates_until_the_view_moves,
        path_traced_masks_cover_as_the_raster_draws_them,
        path_traced_micromaps_change_no_pixel,
        path_traced_glass_passes_its_share_of_whats_behind,
        path_traced_sunlight_passes_through_glass,
        path_traced_blends_cover_as_their_alpha,
        path_traced_tints_show_as_the_rasters,
        emissive_draws_add_to_their_emission_when_drawn_and_traced,
        path_traced_emitters_in_rough_reflections_converge,
        path_traced_light_is_even_where_a_normal_map_turns_from_the_view,
        specular_glossiness_shades_as_its_metallic_roughness_equal,
        a_skys_sun_lights_once,
        a_skys_bright_cloud_isnt_its_sun,
        a_starry_sky_has_no_sun,
        a_turned_sky_shows_and_lights_as_its_image_turned,
        a_sky_turned_every_frame_lights_by_its_sun,
        atmospheres_match_their_references,
        the_suns_disk_shows_the_transmittance,
        the_haze_dims_and_lights_what_is_far,
        the_skys_light_falls_smoothly_through_dusk,
        an_image_sky_renders_as_it_did_before_an_atmosphere,
        ambient_occlusion_darkens_the_skys_light_near_what_hides_it,
        ambient_occlusion_leaves_the_lights_alone,
        ambient_occlusion_darkens_what_comes_into_view_in_the_second_pass,
        ambient_occlusion_averages_its_noise_away,
        ambient_occlusion_holds_to_the_world_as_the_view_pans,
        ambient_occlusion_leaves_no_trail_behind_what_moves,
        ambient_occlusion_at_half_size_darkens_the_skys_light_near_what_hides_it,
        ambient_occlusion_at_half_size_holds_to_the_world_as_the_view_pans,
        specular_occlusion_dims_the_skys_reflection_by_the_way_to_the_eye,
        reflections_mirror_what_the_view_shows,
        reflections_follow_an_exposures_jump,
        reflections_mirror_what_lights_light_under_a_dark_sky,
        reflections_leave_what_they_dont_take_as_it_is,
        reflections_mirror_about_the_shading_normal,
        reflections_blur_in_place_at_any_view_size,
        a_rough_reflection_slides_with_the_view,
        a_rough_balls_reflection_holds_still_as_the_view_turns,
        a_rough_reflection_takes_in_its_own_surface_alone,
        a_reflection_keeps_its_light_beside_what_is_too_rough,
        normals_images_show_as_normals,
        the_back_depth_holds_closed_meshes_far_sides,
        a_balls_hidden_side_shows_in_the_floor,
        rays_go_on_past_what_they_pass_behind,
        a_ray_into_a_balls_outline_takes_its_colors,
        the_traced_reflection_is_unblurred,
        reflection_rays_tell_why_a_ray_misses,
        views_show_parts_of_shading_and_images_in_place_of_light,
        a_part_of_shading_shows_no_particles_and_unlit_draws_as_unlit_materials,
        the_light_shows_as_what_surfaces_diffuse_and_what_they_reflect,
        a_small_smooth_balls_highlight_holds_as_it_moves_within_a_pixel,
        a_masked_textures_coverage_holds_as_it_shrinks,
        a_bumpy_planes_highlight_holds_as_it_shrinks,
        fog_dims_and_lights_as_its_integral_says,
        fog_of_no_density_or_opacity_changes_nothing,
        fogged_scenes_match_their_reference,
        fog_takes_the_suns_shadows,
        fog_under_a_roof_takes_none_of_the_skys_light,
        a_slot_lets_in_less_of_the_sky_than_the_open,
        volumetric_fog_settles_in_a_still_view,
        the_viewport_turning_keeps_the_fog_and_occlusion_histories,
        lamps_light_the_fog_round_them,
        a_sprite_fogs_as_what_is_behind_it,
        shadows_fall_where_their_casters_put_them,
        culling_keeps_what_each_view_sees,
        the_scene_draws_as_draws_do,
        occlusion_culling_draws_what_shows,
        occlusion_culling_draws_what_shows_with_ambient_occlusion,
        what_blends_goes_over_what_is_opaque_behind_it_in_any_order,
        shadows_hold_still_as_the_view_moves,
        surfaces_cast_no_shadows_on_themselves,
        shadowed_models_match_their_reference,
        sprites_cast_and_take_shadows,
        shadow_maps_wait_for_a_caster,
        low_shadows_leave_out_what_is_too_small_to_show,
        kept_shadows_show_as_fresh_ones_while_the_view_moves,
        kept_shadows_follow_what_moves,
        kept_shadows_take_in_what_comes_to_hold_still,
        kept_shadows_follow_a_skin,
        kept_shadows_are_drawn_afresh_when_all_may_have_changed,
        kept_shadows_are_drawn_each_frame_under_a_games_shader,
        a_kept_shadow_map_shows_by_its_name,
        a_cut_sprites_shadow_is_the_same_at_any_render_scale,
        lines_match_their_reference,
        lines_show_whole_over_faces_they_lie_on,
        grids_match_their_reference,
        views_match_their_reference,
        views_read_back_as_they_render,
        pixels_show_in_the_view,
        placed_pixels_show_moved_and_scaled,
        a_view_in_the_ui_matches_its_reference,
        replaced_shaders_draw_from_the_next_frame,
        pipelines_go_through_the_cache,
        pipelines_made_at_the_start_draw_alike,
        capturing_needs_renderdoc,
        depth_matches_its_reference,
        levels_of_detail_match_their_reference,
        models_match_their_reference,
        tinted_models_match_their_reference,
        skinned_meshes_move_with_their_joints,
        particles_match_their_reference,
        particles_stretch_along_their_motion,
        particles_fade_where_they_meet_what_is_opaque,
        mixed_textures_match_their_reference,
        picks_answer_what_their_frame_drew,
        picks_wait_through_frames_that_read_none,
        picks_see_through_the_grid,
        a_scaled_view_upscales_under_its_canvas,
        a_scaled_view_samples_textures_as_at_its_own_size,
        a_scaled_view_is_sharpened_within_its_neighbors,
        removed_assets_draw_nothing_or_their_stand_in,
        a_reserved_written_texture_shows_its_stand_in_until_its_first_write,
        frame_draws_that_dont_fit_draw_nothing,
        scene_instances_that_dont_fit_draw_nothing,
        indices_past_the_bindless_set_read_its_first_slot,
        antialiasing_smooths_edges_frame_by_frame,
        antialiasing_follows_what_moves,
        a_far_scene_draws_as_at_the_origin_through_its_origins_move,
        antialiasing_leaves_no_trail,
        antialiasing_steadies_what_is_thinner_than_a_pixel,
        antialiasing_settles_without_a_jump_once_the_view_stops,
        antialiasing_forgets_its_history_at_a_cut,
        a_view_that_stops_antialiasing_lets_its_history_go,
        antialiasing_keeps_still_dark_colors_as_drawn,
        antialiasing_leaves_no_trail_behind_dark_specks,
        antialiasing_steadies_what_is_thinner_than_a_pixel_as_the_view_moves,
        antialiasing_leaves_no_trail_behind_what_crosses_flickering_pixels,
        antialiasing_keeps_no_ghost_of_what_blinks_in_a_still_view,
        antialiasing_upscales_edges_frame_by_frame,
        antialiasing_upscaling_steadies_what_is_thinner_than_a_pixel,
        antialiasing_upscaling_leaves_no_trail,
        antialiasing_upscaling_keeps_its_history_at_the_views_size,
        antialiasing_upscaling_makes_no_upscaled_colors,
        reflections_mirror_the_whole_view_under_antialiasing_upscaling,
        depth_of_field_blurs_alike_under_antialiasing_upscaling,
        motion_blur_smears_alike_under_antialiasing_upscaling,
        smaa_smooths_edges_in_a_frame,
        smaa_blends_by_how_much_of_each_pixel_the_edge_covers,
        smaa_blends_along_diagonals_by_how_much_they_cover,
        smaa_blends_light_up_to_a_half_floats_brightest,
        sprites_lit_at_their_corners_blend_smoothly,
    );
    // The path tracer again, walking the renderer's own hierarchies as a GPU without ray queries
    // has it, against the same numbers and references.
    WALKED.store(true, Ordering::Relaxed);
    run_cornell_boxes(&mut tests, " walking hierarchies");
    run!(
        tests walking hierarchies,
        path_traced_ground_shades_as_its_brdf,
        path_traced_sky_light_is_drawn_toward_a_bright_patch,
        path_traced_sunlight_matches_the_rasters,
        the_rasters_sky_light_matches_paths_traced,
        the_rasters_sky_light_matches_paths_traced_at_grazing,
        the_rasters_sky_light_under_taa_matches_paths_traced,
        a_windows_reflection_under_taa_streaks_as_the_paths_do,
        the_rasters_glass_matches_paths_traced,
        path_traced_light_leaves_the_rasters_passes_alone,
        path_traced_light_accumulates_until_the_view_moves,
        path_traced_masks_cover_as_the_raster_draws_them,
        path_traced_glass_passes_its_share_of_whats_behind,
        path_traced_sunlight_passes_through_glass,
        path_traced_blends_cover_as_their_alpha,
        path_traced_tints_show_as_the_rasters,
        emissive_draws_add_to_their_emission_when_drawn_and_traced,
        path_traced_emitters_in_rough_reflections_converge,
        path_traced_light_is_even_where_a_normal_map_turns_from_the_view,
    );
    WALKED.store(false, Ordering::Relaxed);
    run!(tests, walked_paths_find_what_ray_queries_find);
    tests.run("a_renderer_tracing_nothing_shows_black", || {
        a_renderer_tracing_nothing_shows_black(&log);
    });
    tests.run("culling_past_its_budget_draws_unculled", || {
        culling_past_its_budget_draws_unculled(&log);
    });
    tests.run("meshes_past_the_buffer_limit_are_refused_for_good", || {
        meshes_past_the_buffer_limit_are_refused_for_good(&log);
    });
    tests.run("draws_past_the_cap_of_parameters_draw_up_to_it", || {
        draws_past_the_cap_of_parameters_draw_up_to_it(&log);
    });
    tests.run("lights_past_the_cap_keep_the_sun_and_the_nearest", || {
        lights_past_the_cap_keep_the_sun_and_the_nearest(&log);
    });
    tests.run("frames_whose_buffers_dont_fit_are_skipped", || {
        frames_whose_buffers_dont_fit_are_skipped(&log);
    });
    run!(
        tests,
        a_world_that_fit_draws_again_after_a_skipped_spike,
        a_world_that_fit_draws_again_after_two_different_spikes,
        a_world_draws_again_after_a_skipped_frame_grew_its_particle_pool,
        a_world_draws_again_after_a_skipped_frame_grew_its_scene_table,
        a_taa_view_draws_again_after_a_skipped_frame_at_another_size,
        a_taa_view_draws_again_after_a_skipped_frame_without_antialiasing,
        skipped_frames_free_what_they_let_go_of,
        frames_skipped_past_the_limit_end_the_renderer,
        a_scene_whose_tables_grow_halfway_holds_nothing_it_made,
        a_scene_that_empties_its_last_slot_draws_again,
        records_of_emptied_slots_hold_no_room,
    );
    // Models' shading again, by meshlets through the visibility buffer, against the same
    // references.
    CUT_MESHLETS.store(true, Ordering::Relaxed);
    run!(
        tests by meshlets,
        lights_shade_as_the_brdf_defines,
        the_rasters_lights_match_cycles_in_the_cornell_box,
        back_faces_flip_their_normal_maps,
        lit_spheres_match_their_reference,
        many_lights_match_their_reference,
        a_uniform_sky_lights_white_as_itself,
        sky_lit_spheres_match_their_reference,
        specular_glossiness_shades_as_its_metallic_roughness_equal,
        a_skys_sun_lights_once,
        atmospheres_match_their_references,
        ambient_occlusion_darkens_the_skys_light_near_what_hides_it,
        ambient_occlusion_leaves_the_lights_alone,
        ambient_occlusion_darkens_what_comes_into_view_in_the_second_pass,
        specular_occlusion_dims_the_skys_reflection_by_the_way_to_the_eye,
        reflections_mirror_what_the_view_shows,
        reflections_mirror_what_lights_light_under_a_dark_sky,
        reflections_leave_what_they_dont_take_as_it_is,
        reflections_mirror_about_the_shading_normal,
        a_reflection_keeps_its_light_beside_what_is_too_rough,
        normals_images_show_as_normals,
        the_back_depth_holds_closed_meshes_far_sides,
        views_show_parts_of_shading_and_images_in_place_of_light,
        the_light_shows_as_what_surfaces_diffuse_and_what_they_reflect,
        a_small_smooth_balls_highlight_holds_as_it_moves_within_a_pixel,
        fog_dims_and_lights_as_its_integral_says,
        fog_of_no_density_or_opacity_changes_nothing,
        fogged_scenes_match_their_reference,
        a_still_blurred_view_is_kept_and_goes_on_as_if_drawn,
        auto_exposed_frames_match_their_reference,
        surfaces_cast_no_shadows_on_themselves,
        shadowed_models_match_their_reference,
        kept_shadows_show_as_fresh_ones_while_the_view_moves,
        kept_shadows_follow_what_moves,
        kept_shadows_take_in_what_comes_to_hold_still,
        kept_shadows_are_drawn_afresh_when_all_may_have_changed,
        models_match_their_reference,
        tinted_models_match_their_reference,
        path_traced_tints_show_as_the_rasters,
        emissive_draws_add_to_their_emission_when_drawn_and_traced,
        mixed_textures_match_their_reference,
        picks_answer_what_their_frame_drew,
        the_scene_draws_as_draws_do,
        a_scaled_view_samples_textures_as_at_its_own_size,
    );
    CUT_MESHLETS.store(false, Ordering::Relaxed);
    // The rest take their names from what the GPU answers, and runners that skip have no driver.
    if tests.skips() {
        return tests.finish();
    }
    // Through mesh shaders where the GPU has them, and through vertex shaders.
    for mesh_shaders in [true, false] {
        let settings = Settings {
            mesh_shaders: Some(mesh_shaders),
            ..settings(None)
        };
        if let Err(error) = Renderer::headless_on(&harness::instance(), &settings, 1, 1) {
            assert_eq!(
                error.code(),
                gg_gpu::codes::GPU_NO_MESH_SHADERS,
                "{error:#}"
            );
            println!("tests drawing meshlets through mesh shaders skipped: {error}");
            continue;
        }
        let through = if mesh_shaders { "mesh" } else { "vertex" };
        let name = format!("meshlets_draw_as_their_indices_do through {through} shaders");
        tests.run(&name, || meshlets_draw_as_their_indices_do(mesh_shaders));
    }
    // Only by the GPU's own upload path: the renderer streams through the same calls on every
    // path, and gg-gpu's tests make those calls on each path.
    let path = renderer(1, 1).upload_path();
    run!(
        tests uploading by path,
        meshes_match_their_reference,
        textures_match_their_reference,
        sheets_match_their_reference,
        a_large_texture_draws_once_streamed,
        large_assets_stream_over_frames_within_the_budget,
        a_reload_draws_the_old_until_the_new_is_drawable,
        bc7_textures_sample_as_their_blocks,
        replaced_meshes_and_textures_draw_once_they_are_there,
        mipmaps_match_their_reference,
    );
    tests.finish()
}

/// The tests' clear color, linear RGBA.
const CLEAR: [f32; 4] = [0.02, 0.03, 0.05, 1.0];

/// A small upload budget, in bytes a frame, so a test's larger assets take several frames.
const SMALL_BUDGET: u64 = 64 << 10;

/// Vulkan under validation, loading as a run loads it, for a test of a renderer's own start. Others
/// share [`harness::instance`].
fn vulkan() -> Vulkan {
    Vulkan::load("renderer gpu tests", true, false)
}

/// Settings that upload by `uploads` if given, else by the GPU's best way.
fn settings(uploads: Option<UploadPath>) -> Settings<'static> {
    Settings {
        gpu: gg_renderer::GpuChoice::Best,
        vsync: false,
        uploads,
        mesh_shaders: None,
        tracing: Tracing::Best,
        micromaps: None,
        visibility_buffer: true,
        half_size_occlusion: None,
        upload_budget: DEFAULT_UPLOAD_BUDGET,
        shaders: &[],
        pipeline_cache: None,
        pipeline_cache_file: None,
        capture: None,
        most_skipped: None,
    }
}

fn renderer(width: u32, height: u32) -> Renderer {
    renderer_uploading(width, height, None)
}

/// [`renderer`], computing ambient occlusion at half the view's size if `half`, else at its own.
fn renderer_occluding(width: u32, height: u32, half: bool) -> Renderer {
    let settings = Settings {
        half_size_occlusion: Some(half),
        ..settings(None)
    };
    Renderer::headless_on(&harness::instance(), &settings, width, height).expect("a renderer")
}

/// [`renderer`], uploading by `uploads` if given.
fn renderer_uploading(width: u32, height: u32, uploads: Option<UploadPath>) -> Renderer {
    renderer_within(width, height, uploads, DEFAULT_UPLOAD_BUDGET)
}

/// [`renderer_uploading`], copying at most `budget` bytes a frame.
fn renderer_within(width: u32, height: u32, uploads: Option<UploadPath>, budget: u64) -> Renderer {
    let settings = Settings {
        upload_budget: budget,
        ..settings(uploads)
    };
    let instance = harness::instance();
    let renderer = Renderer::headless_on(&instance, &settings, width, height).expect("a renderer");
    if let Some(uploads) = uploads {
        assert_eq!(
            renderer.upload_path(),
            uploads,
            "the renderer uploads as asked"
        );
    }
    renderer
}

fn shader(file: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/shaders")
        .join(file)
}

/// A test's assets, their uploads, and what its frames shade with.
///
/// It also holds no draws, which serve as the canvas.
#[derive(Default)]
struct Stores {
    meshes: Meshes,
    shaders: Shaders,
    textures: Textures,
    materials: Materials,
    scene: Scene,
    uploads: Uploads,
    lights: Vec<RenderLight>,
    sky: Option<SkyImage>,
    atmosphere: Option<Atmosphere>,
    ambient_occlusion: Option<AmbientOcclusion>,
    reflections: Option<Reflections>,
    none: Draws,
}

impl Stores {
    /// A frame cleared to [`CLEAR`], with the stores' lighting and the uploads since the last.
    /// It has no canvas, picks, outline or post-processing. Its time is 0, and its exposure a
    /// fixed 1.
    fn data<'a>(
        &'a mut self,
        viewport: Viewport,
        viewpoint: Viewpoint,
        draws: &'a Draws,
    ) -> RenderData<'a> {
        let Self {
            meshes,
            shaders,
            textures,
            materials,
            scene,
            uploads,
            lights,
            sky,
            atmosphere,
            ambient_occlusion,
            reflections,
            none,
        } = self;
        uploads.take(meshes, shaders, textures, materials);
        uploads.take_scene(scene);
        RenderData {
            clear_color: CLEAR,
            tonemapper: Tonemapper::None,
            display: DisplayOutput::default(),
            antialiasing: Antialiasing::None,
            render_scale: 1.0,
            exposure: 1.0,
            auto_exposure: None,
            from_viewport: false,
            time: 0.0,
            lights,
            sky: *sky,
            atmosphere: *atmosphere,
            bloom: 0.0,
            color_grading: ColorGrading::IDENTITY,
            ambient_occlusion: *ambient_occlusion,
            fog: None,
            reflections: *reflections,
            depth_of_field: None,
            motion_blur: None,
            shadow_quality: ShadowQuality::default(),
            lens: Lens::NONE,
            view_blur: 0.0,
            viewport,
            viewpoint,
            origin: DVec3::ZERO,
            cut: false,
            uploads,
            draws,
            canvas: none,
            picks: &[],
            read_picks: true,
            outline: None,
            read_view: false,
            list_images: false,
            pixels: None,
            view_mode: None,
        }
    }
}

/// Renders until every mesh and texture added is drawable.
///
/// Through a transfer queue, that takes more than a frame.
fn settle(
    renderer: &mut Renderer,
    stores: &mut Stores,
    viewport: Viewport,
    viewpoint: Viewpoint,
    draws: &Draws,
) {
    for _ in 0..200 {
        render_without_ui(renderer, stores.data(viewport, viewpoint, draws));
        if renderer.streaming().is_empty() {
            return;
        }
    }
    panic!(
        "still streaming after 200 frames: {:?}",
        renderer.streaming()
    );
}

fn filling(size: [u32; 2]) -> Viewport {
    Viewport {
        origin: [0, 0],
        size,
    }
}

fn pixel_at(frame: &[u8], width: u32, [x, y]: [u32; 2]) -> [u8; 4] {
    let at = ((y * width + x) * 4) as usize;
    <[u8; 4]>::try_from(&frame[at..at + 4]).expect("a pixel")
}

/// Whether two pixels are within 1 a channel, because sRGB encoding may round.
fn close(pixel: [u8; 4], color: [u8; 4]) -> bool {
    pixel.iter().zip(color).all(|(&a, b)| a.abs_diff(b) <= 1)
}

/// How many events of `code` the JSON log at `log` holds.
fn logged(log: &Path, code: Code) -> usize {
    let log = fs::read_to_string(log).expect("the JSON log");
    log.matches(&format!("\"code\":\"{code}\"")).count()
}

/// `CLEAR`, sRGB-encoded, as a frame reads back.
///
/// Compare by [`close`]: lavapipe rounds it otherwise.
const CLEARED: [u8; 4] = [39, 48, 63, 255];

/// A linear channel in 8-bit sRGB, as the frame's target encodes it.
fn encoded(linear: f32) -> u8 {
    level(linear).round() as u8
}

/// A linear channel in 8-bit sRGB's levels, unrounded, and past 255 for light past white.
fn level(linear: f32) -> f32 {
    let encoded = if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * math::libm::powf(linear, 1.0 / 2.4) - 0.055
    };
    encoded * 255.0
}

/// A unit square of positions, as `flat_color.slang` takes them.
fn square(meshes: &mut Meshes) -> Mesh<[f32; 3]> {
    let corners = [
        [-0.5, -0.5, 0.0],
        [0.5, -0.5, 0.0],
        [0.5, 0.5, 0.0],
        [-0.5, 0.5, 0.0],
    ];
    meshes
        .add("square", &corners, &[0, 1, 2, 2, 3, 0])
        .expect("a mesh")
}

/// `flat_color.slang`, opaque: positions, and a color a draw.
fn flat_shader(shaders: &mut Shaders) -> Shader<[f32; 3], Vec4> {
    shaders
        .add("flat color", &shader("flat_color.slang"), Blend::Opaque)
        .expect("a shader")
}

fn metallic(metallic: f32, roughness: f32) -> Workflow {
    Workflow::MetallicRoughness {
        metallic,
        roughness,
    }
}

/// A model's mesh of one level.
fn add_model(
    meshes: &mut Meshes,
    name: &str,
    vertices: &[ModelVertex],
    indices: &[u32],
) -> Mesh<PackedVertex> {
    let packed = ModelMesh::pack(name, vertices, indices.to_vec(), Vec::new());
    let mut packed = packed.expect("a mesh");
    if CUT_MESHLETS.load(Ordering::Relaxed) {
        cut_meshlets(&mut packed);
    }
    meshes.add_model(name, &packed).expect("a mesh")
}

/// Whether [`add_model`] cuts meshlets, for `main`'s second run of the shading tests.
///
/// It can be a global because the tests run in turn.
static CUT_MESHLETS: AtomicBool = AtomicBool::new(false);

/// A model's unit square facing +Z, counterclockwise, its texture upright, its tangent +X.
fn model_square(meshes: &mut Meshes) -> Mesh<PackedVertex> {
    let corner = |[x, y]: [f32; 2], uv: [f32; 2]| ModelVertex {
        position: Vec3::new(x, y, 0.0),
        uv: Vec2::from(uv),
        color: Vec4::ONE,
        normal: Vec3::Z,
        tangent: Vec4::new(1.0, 0.0, 0.0, 1.0),
    };
    let corners = [
        corner([-0.5, -0.5], [0.0, 1.0]),
        corner([0.5, -0.5], [1.0, 1.0]),
        corner([0.5, 0.5], [1.0, 0.0]),
        corner([-0.5, 0.5], [0.0, 0.0]),
    ];
    add_model(meshes, "model square", &corners, &[0, 1, 2, 2, 3, 0])
}

/// A window of egui widgets against its reference.
///
/// The UI's pipeline is made by the first frame with a UI, so frames without one make none.
fn ui_matches_its_reference() {
    const WIDTH: u32 = 320;
    const HEIGHT: u32 = 200;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let draws = Draws::default();
    let data = stores.data(filling([WIDTH, HEIGHT]), Viewpoint::default(), &draws);
    render_without_ui(&mut renderer, data);
    assert_eq!(renderer.ui_pipelines(), 0, "a frame without UI made one");

    let egui = egui::Context::default();
    // No animation, so the first frames show the window as it stays.
    egui.global_style_mut(|style| style.animation_time = 0.0);
    let mut value = 0.25;
    // egui sizes a new window from the frame before: the second is the first settled.
    for _ in 0..2 {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(WIDTH as f32, HEIGHT as f32),
            )),
            time: Some(0.0),
            ..Default::default()
        };
        let mut output = egui.run_pass(input, |ctx| {
            egui::Window::new("GGEngine")
                .fixed_pos([16.0, 16.0])
                .show(ctx, |ui| {
                    ui.label("Rendered by gg-renderer");
                    let _ = ui.button("A button");
                    ui.add(egui::Slider::new(&mut value, 0.0..=1.0));
                });
        });
        let primitives = egui.tessellate(output.shapes, output.pixels_per_point);
        let ui = EguiFrame {
            primitives: &primitives,
            textures: &mut output.textures_delta,
            pixels_per_point: output.pixels_per_point,
        };
        let data = stores.data(filling([WIDTH, HEIGHT]), Viewpoint::default(), &draws);
        assert!(
            renderer.render_with_ui(data, ui, &mut []).expect("a frame"),
            "an offscreen image can always be rendered into"
        );
    }
    assert_eq!(renderer.ui_pipelines(), 1, "the UI's frames made one");
    check(renderer, "ui", WIDTH, HEIGHT);
}

/// Two squares and a vertex-colored triangle, in part of the image, against its reference.
///
/// Each has its own vertex type, shader and transform. Pixels that differ:
///
/// - matrices transposed or misordered, or meshes out of order: thousands (the first square,
///   turned and scaled, under the triangle);
/// - a draw given another's parameters: a thousand (the second, a `MeshDraw` joining the first's
///   instanced draw);
/// - the view's image shown off its place: thousands.
///
/// The triangle comes in the last of more frames than are in flight, streamed after the rest.
fn meshes_match_their_reference(path: UploadPath) {
    const WIDTH: u32 = 320;
    const HEIGHT: u32 = 200;
    let mut renderer = renderer_uploading(WIDTH, HEIGHT, Some(path));
    let mut stores = Stores::default();
    // 40 pixels a unit.
    let viewpoint = Viewpoint {
        position: DVec3::new(1.0, 0.5, 0.0),
        projection: Projection::Orthographic {
            height: 4.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let transform = |scale, turn: f32, [x, y]: [f32; 2]| {
        Mat4::from_scale_rotation_translation(
            Vec3::splat(scale),
            Quat::from_rotation_z(math::to_radians(turn)),
            Vec3::new(x, y, 0.0),
        )
    };
    // Positions, and a color a draw.
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let mut draws = Draws::default();
    let blue = Vec4::new(0.2, 0.3, 0.8, 1.0);
    draws.push(square, flat, transform(2.5, 30.0, [0.5, 0.5]), blue);
    let orange = Vec4::new(0.9, 0.4, 0.1, 1.0);
    let second = MeshDraw::new(square, flat, orange);
    draws.push_draw(transform(0.8, 0.0, [3.2, 1.8]), &second, 0);
    // Off the corner, to show where the view is.
    let viewport = Viewport {
        origin: [40, 20],
        size: [240, 160],
    };
    for frame in 0..3 {
        if frame == 2 {
            // Positions, then colors; no parameters.
            let colored = (stores.shaders)
                .add::<[f32; 7], ()>("vertex color", &shader("vertex_color.slang"), Blend::Opaque)
                .expect("a shader");
            let corner = |[x, y, z]: [f32; 3], [r, g, b, a]: [f32; 4]| [x, y, z, r, g, b, a];
            // Pointing up.
            let vertices = [
                corner([0.0, 0.5, 0.0], [1.0, 0.0, 0.0, 1.0]),
                corner([0.5, -0.5, 0.0], [0.0, 1.0, 0.0, 1.0]),
                corner([-0.5, -0.5, 0.0], [0.0, 0.0, 1.0, 1.0]),
            ];
            let triangle = (stores.meshes)
                .add("triangle", &vertices, &[0, 1, 2])
                .expect("a mesh");
            draws.push(triangle, colored, transform(2.0, 0.0, [1.0, 0.5]), ());
        }
        let data = stores.data(viewport, viewpoint, &draws);
        render_without_ui(&mut renderer, data);
    }
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    check(renderer, "meshes", WIDTH, HEIGHT);
}

/// What `textured.slang` takes with each draw.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct Sampling {
    texture: Texture,
    sampler: u32,
}

/// Two textured squares against their reference.
///
/// A checkerboard is tiled on a square, then a texture with alpha is drawn over it and over the
/// clear color. Each draw names its texture and sampler. What shows a fault:
///
/// - sharp tiles, twice each way: a sampler that is ignored clamps and blurs;
/// - a third color at the top left: a flip moves it;
/// - the white texture in slot 0, never drawn: wrong slots show it or each other;
/// - texels opaque, half, a quarter and wholly transparent: blending as opaque or premultiplied
///   changes thousands of pixels;
/// - sRGB: sampled undecoded, colors come out brighter.
///
/// The one with alpha comes in the last frame, streamed after the other.
fn textures_match_their_reference(path: UploadPath) {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer_uploading(WIDTH, HEIGHT, Some(path));
    let mut stores = Stores::default();
    // 40 pixels a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    // Positions, then texture coordinates.
    let textured = (stores.shaders)
        .add::<[f32; 5], Sampling>("textured", &shader("textured.slang"), Blend::Alpha)
        .expect("a shader");
    // A unit square, its texture upright, over texture coordinates 0 to `extent`.
    let mut square = |name, extent: f32| {
        let corners = [
            [-0.5, -0.5, 0.0, 0.0, extent],
            [0.5, -0.5, 0.0, extent, extent],
            [0.5, 0.5, 0.0, extent, 0.0],
            [-0.5, 0.5, 0.0, 0.0, 0.0],
        ];
        (stores.meshes)
            .add(name, &corners, &[0, 1, 2, 2, 3, 0])
            .expect("a mesh")
    };
    let tiled = square("tiled square", 2.0);
    let plain = square("square", 1.0);
    // 2 units across, at `x`.
    let place =
        |x| Mat4::from_translation(Vec3::new(x, 0.0, 0.0)) * Mat4::from_scale(Vec3::splat(2.0));

    // sRGB: red and blue, yellow at the top left.
    let checkerboard: Vec<u8> = (0..16)
        .flat_map(|i| match (i % 4, i / 4) {
            (0, 0) => [250, 220, 60, 255],
            (x, y) if (x + y) % 2 == 0 => [200, 60, 40, 255],
            _ => [40, 90, 200, 255],
        })
        .collect();
    let checkerboard = (stores.textures)
        .add("checkerboard", [4, 4], &checkerboard, Mipmaps::None)
        .expect("a texture");
    let mut draws = Draws::default();
    // Pixels 40 to 120, 10 a texel.
    let sampling = Sampling {
        texture: checkerboard,
        sampler: Sampler::NearestRepeat.index(),
    };
    draws.push(tiled, textured, place(-1.0), sampling);
    for frame in 0..3 {
        if frame == 2 {
            // White opaque and half; red a quarter opaque, and nothing.
            let pixels = [
                [255, 255, 255, 255],
                [255, 255, 255, 128],
                [255, 0, 0, 64],
                [0, 0, 0, 0],
            ];
            let translucent = (stores.textures)
                .add("translucent", [2, 2], pixels.as_flattened(), Mipmaps::None)
                .expect("a texture");
            // Over the checkerboard's right half and the clear color, 40 pixels a texel.
            let sampling = Sampling {
                texture: translucent,
                sampler: Sampler::NearestClamp.index(),
            };
            draws.push(plain, textured, place(0.0), sampling);
        }
        let data = stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
    }
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    check(renderer, "textures", WIDTH, HEIGHT);
}

/// Sprites of a 4 by 4 sheet against their reference.
///
/// The sprites show the sheet whole, a quarter, flipped, tiled 3 by 2 and tinted half
/// transparent. One sprite has only a color. What shows a fault:
///
/// - a color per texel: coordinates flipped, turned or misplaced change hundreds of pixels;
/// - a half transparent quarter: alpha dropped changes hundreds more;
/// - the color-only sprite, the white texture tinted: a tint dropped, or another default, shows.
fn sprites_match_their_reference() {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // 40 pixels a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    // sRGB, red growing rightward, green downward; the bottom left quarter half transparent.
    let sheet: Vec<u8> = (0..16)
        .flat_map(|i| {
            let (x, y) = (i % 4, i / 4);
            let alpha = if x < 2 && y >= 2 { 128 } else { 255 };
            [40 + 60 * x, 40 + 60 * y, 120, alpha]
        })
        .collect();
    let sheet = stores.textures.add("sheet", [4, 4], &sheet, Mipmaps::None);
    let sheet = sheet.expect("a texture");
    // Every sprite's edges fall between pixels.
    let place = |[x, y]: [f32; 2], [width, height]: [f32; 2]| {
        Mat4::from_translation(Vec3::new(x, y, 0.0))
            * Mat4::from_scale(Vec3::new(width, height, 1.0))
    };
    let whole = Sprite {
        texture: Some(sheet),
        sampler: Sampler::NearestClamp,
        ..Sprite::default()
    };
    let mut draws = Draws::default();
    // Along the top, 60 pixels across: 15 pixels a texel whole, 30 the quarter.
    draws.push_sprite(place([-2.0, 1.0], [1.5, 1.5]), whole);
    let quarter = Sprite {
        rect: [Vec2::new(0.5, 0.0), Vec2::new(1.0, 0.5)],
        ..whole
    };
    draws.push_sprite(place([0.0, 1.0], [1.5, 1.5]), quarter);
    let flipped = Sprite {
        rect: [Vec2::new(1.0, 0.0), Vec2::new(0.0, 1.0)],
        ..whole
    };
    draws.push_sprite(place([2.0, 1.0], [1.5, 1.5]), flipped);
    // Tiled 8 pixels a texel, so no pixel's center is on a texel's edge; the tinted one over the
    // orange's right third, 20 pixels.
    let tiled = Sprite {
        rect: [Vec2::ZERO, Vec2::new(3.0, 2.0)],
        sampler: Sampler::NearestRepeat,
        ..whole
    };
    draws.push_sprite(place([-1.75, -1.0], [2.4, 1.6]), tiled);
    let orange = Sprite {
        color: Vec4::new(0.9, 0.4, 0.1, 1.0),
        ..Sprite::default()
    };
    draws.push_sprite(place([0.5, -1.0], [1.5, 1.5]), orange);
    let tinted = Sprite {
        color: Vec4::new(0.3, 0.8, 1.0, 0.5),
        ..whole
    };
    draws.push_sprite(place([1.5, -1.0], [1.5, 1.5]), tinted);
    // More frames than are in flight.
    for _ in 0..3 {
        let data = stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
    }
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    check(renderer, "sprites", WIDTH, HEIGHT);
}

/// Kept sprites draw as sprites at the transforms their records blend to, at the frame's alpha.
///
/// Each moves, turns and grows between its two poses, with its sheet's quarter and a tint. Drawn
/// at alpha 0.25, then again at 0.75 with no record set between, they match sprites pushed at the
/// blended transforms within a level a channel. So a frame between ticks moves them by its alpha
/// alone. A slot never set draws nothing.
fn kept_sprites_draw_as_sprites_between_ticks() {
    const WIDTH: u32 = 160;
    const HEIGHT: u32 = 120;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 3.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let sheet: Vec<u8> = (0..16)
        .flat_map(|i| [40 + 60 * (i % 4), 40 + 60 * (i / 4), 120, 255])
        .collect();
    let sheet = stores.textures.add("sheet", [4, 4], &sheet, Mipmaps::None);
    let sprite = Sprite {
        texture: Some(sheet.expect("a texture")),
        rect: [Vec2::new(0.5, 0.0), Vec2::new(1.0, 0.5)],
        sampler: Sampler::NearestClamp,
        color: Vec4::new(1.0, 0.8, 0.6, 1.0),
        ..Sprite::default()
    };
    let pose = |x: f32, turn: f32, size: f32| Pose {
        translation: Vec3::new(x, 0.0, 0.0),
        rotation: Quat::from_rotation_z(turn),
        scale: Vec3::new(size, size, 1.0),
    };
    let records = [
        KeptSprite::new(pose(-1.5, 0.0, 0.8), pose(-0.5, 0.6, 1.0), &sprite, 7),
        KeptSprite::new(pose(1.5, -0.4, 0.6), pose(1.0, 0.0, 0.9), &sprite, 8),
    ];
    let mut kept = KeptSprites::default();
    for (slot, record) in [(3, records[0]), (9, records[1])] {
        assert!(kept.set(slot, record));
    }
    for alpha in [0.25, 0.75] {
        let mut placed = Draws::default();
        placed.set_kept_alpha(alpha);
        placed.extend_kept_sprites(&mut stores.shaders, [3, 9, 5].into_iter());
        let mut pushed = Draws::default();
        for record in &records {
            pushed.push_sprite(record.transform(alpha), sprite);
        }
        let mut shown = Vec::new();
        for draws in [&placed, &pushed] {
            for _ in 0..3 {
                stores.uploads.take_kept_sprites(&mut kept);
                let data = stores.data(filling([WIDTH, HEIGHT]), viewpoint, draws);
                render_without_ui(&mut renderer, data);
            }
            shown.push(frame_pixels(&mut renderer));
        }
        let most = (shown[0].iter().zip(&shown[1]))
            .map(|(a, b)| a.abs_diff(*b))
            .max();
        assert!(
            most <= Some(1),
            "at alpha {alpha}, a channel differs by {most:?}"
        );
        let drawn = (shown[0].chunks(4))
            .filter(|pixel| pixel[..3] != shown[0][..3])
            .count();
        assert!(
            drawn > 1000,
            "at alpha {alpha}, {drawn} pixels show sprites"
        );
    }
    shut_down(renderer);
}

/// Lit sprites shade by the frame's lights, facing as their normal maps bend them.
///
/// - Of three texels tilted left, flat and right, under a light from the right, the right is
///   brightest and the left darkest.
/// - A metallic gray of the surface map shades darker than the dielectric under the same light:
///   a metal diffuses nothing.
/// - An unlit sprite of the same color shows its color, and a lit one shows it without lights.
fn lit_sprites_shade_by_their_normals_and_surfaces() {
    const WIDTH: u32 = 160;
    const HEIGHT: u32 = 80;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // 20 pixels a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    // Normals tilted 0.6 left, flat, and 0.6 right, as their bytes store them.
    let tilt = |x: f32| [((x * 0.5 + 0.5) * 255.0).round() as u8, 128, 255, 255];
    let normals: Vec<u8> = [-0.6, 0.0, 0.6].into_iter().flat_map(tilt).collect();
    let normals = stores
        .textures
        .add("normals", [3, 1], &normals, Mipmaps::None);
    let normals = normals.expect("a texture");
    // Unoccluded, half rough, wholly metallic.
    let metal = stores
        .textures
        .add("metal", [1, 1], &[255, 128, 255, 255], Mipmaps::None);
    let metal = metal.expect("a texture");
    // White, the normal map's size: the maps are sampled where the texture's texels are.
    let white = stores
        .textures
        .add("white", [3, 1], &[255; 12], Mipmaps::None);
    let white = white.expect("a texture");
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    let lit = Sprite {
        color: gray,
        texture: Some(white),
        lit: true,
        normal_map: Some(normals),
        sampler: Sampler::NearestClamp,
        ..Sprite::default()
    };
    let place = |[x, y]: [f32; 2], [width, height]: [f32; 2]| {
        Mat4::from_translation(Vec3::new(x, y, 0.0))
            * Mat4::from_scale(Vec3::new(width, height, 1.0))
    };
    let mut draws = Draws::default();
    // Across the top: the three tilts, 20 pixels each, from x -1.5 to 1.5.
    draws.push_sprite(place([0.0, 1.0], [3.0, 1.0]), lit);
    // Along the bottom: flat dielectric, flat metal, unlit.
    let flat = Sprite {
        normal_map: None,
        ..lit
    };
    draws.push_sprite(place([-2.5, -1.0], [1.0, 1.0]), flat);
    let metallic = Sprite {
        surface_map: Some(metal),
        ..flat
    };
    draws.push_sprite(place([-0.5, -1.0], [1.0, 1.0]), metallic);
    let unlit = Sprite {
        color: gray,
        ..Sprite::default()
    };
    draws.push_sprite(place([1.5, -1.0], [1.0, 1.0]), unlit);
    // From the right and in front, shining down and to the left.
    stores.lights = vec![RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::new(-1.0, 0.0, -1.0).normalize(),
        color: Vec3::splat(PI),
        range: None,
        shadow_distance: None,
    }];
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let frame = |renderer: &mut Renderer| {
        renderer
            .read_back()
            .expect("the frame's pixels")
            .expect("a headless renderer's frame can be read back")
    };
    let pixels = frame(&mut renderer);
    // A unit's middle: pixel x 80 + 20 * x, y 40 - 20 * y.
    let at = |x: f32, y: f32| {
        pixel_at(
            &pixels,
            WIDTH,
            [(80.0 + 20.0 * x) as u32, (40.0 - 20.0 * y) as u32],
        )
    };
    let [left, middle, right] = [-1.0, 0.0, 1.0].map(|x| at(x, 1.0)[0]);
    assert!(left < middle && middle < right, "{left} {middle} {right}");
    let [dielectric, metallic, unlit] = [-2.5, -0.5, 1.5].map(|x| at(x, -1.0));
    // A byte of 128 is 1/255 off flat.
    let flat_like = dielectric[0].abs_diff(middle) <= 1;
    assert!(
        flat_like,
        "a flat sprite shades as a flat normal: {dielectric:?} {middle}"
    );
    assert!(metallic[0] < dielectric[0], "{metallic:?} {dielectric:?}");
    let half = encoded(0.5);
    assert!(close(unlit, [half, half, half, 255]), "{unlit:?}");
    // Without lights, a lit sprite shows its color as an unlit one does.
    stores.lights.clear();
    for _ in 0..3 {
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    }
    let pixels = frame(&mut renderer);
    let at = |x: f32, y: f32| {
        pixel_at(
            &pixels,
            WIDTH,
            [(80.0 + 20.0 * x) as u32, (40.0 - 20.0 * y) as u32],
        )
    };
    assert_eq!(at(-2.5, -1.0), at(1.5, -1.0), "unlit without lights");
    shut_down(renderer);
}

/// Cut sprites draw opaque, writing depth, cut out below their cutoffs, and snapped sprites stand
/// on their texels.
///
/// - Two cut sprites crossing, each turned 30° about Y, each show where they're nearer, drawn in
///   either order. Blending, the later covers the earlier.
/// - A cut sprite's texels at or past its cutoff show whole, and those below it show nothing.
/// - A snapped sprite 0.3 of a texel off draws as one on its texels. Unsnapped, it doesn't.
fn cut_sprites_write_depth_and_cut_out() {
    const WIDTH: u32 = 160;
    const HEIGHT: u32 = 80;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // 20 pixels a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -2.0,
            far: 2.0,
        },
        ..Viewpoint::default()
    };
    // Alphas of 1, 0.2, 0.8 and 0, white.
    let alphas: Vec<u8> = [255, 51, 204, 0]
        .into_iter()
        .flat_map(|alpha| [255, 255, 255, alpha])
        .collect();
    let alphas = stores
        .textures
        .add("alphas", [4, 1], &alphas, Mipmaps::None);
    let alphas = alphas.expect("a texture");
    // A checker of 4 by 4 texels.
    let checker: Vec<u8> = (0..16)
        .flat_map(|i| match (i % 4 + i / 4) % 2 {
            0 => [255, 255, 255, 255],
            _ => [40, 40, 40, 255],
        })
        .collect();
    let checker = stores
        .textures
        .add("checker", [4, 4], &checker, Mipmaps::None);
    let checker = checker.expect("a texture");
    let crossing = |turn: f32| {
        Mat4::from_scale_rotation_translation(
            Vec3::new(2.0, 1.6, 1.0),
            Quat::from_rotation_y(turn),
            Vec3::new(-2.0, 1.0, 0.0),
        )
    };
    let tinted = |r, g| Sprite {
        color: Vec4::new(r, g, 0.0, 1.0),
        cutoff: Some(0.5),
        ..Sprite::default()
    };
    // Red's left is nearer, green's right.
    let red = (crossing(FRAC_PI_6), tinted(1.0, 0.0), 0);
    let green = (crossing(-FRAC_PI_6), tinted(0.0, 1.0), 0);
    let cut_out = Sprite {
        color: Vec4::new(0.0, 0.0, 1.0, 1.0),
        texture: Some(alphas),
        sampler: Sampler::NearestClamp,
        cutoff: Some(0.5),
        ..Sprite::default()
    };
    let strip = Mat4::from_scale_rotation_translation(
        Vec3::new(2.0, 1.0, 1.0),
        Quat::IDENTITY,
        Vec3::new(-2.0, -1.0, 0.0),
    );
    let snapped = Sprite {
        texture: Some(checker),
        sampler: Sampler::NearestClamp,
        snap: true,
        ..Sprite::default()
    };
    // Half a unit a texel.
    let checkered = |x: f32| {
        Mat4::from_scale_rotation_translation(
            Vec3::new(2.0, 2.0, 1.0),
            Quat::IDENTITY,
            Vec3::new(x, 0.0, 0.0),
        )
    };
    let viewport = filling([WIDTH, HEIGHT]);
    let mut drawn = |stores: &mut Stores, draws: &Draws| {
        settle(&mut renderer, stores, viewport, viewpoint, draws);
        frame_pixels(&mut renderer)
    };
    let mut frames = Vec::new();
    for (first, second) in [(red, green), (green, red)] {
        let mut draws = Draws::default();
        let sprites = [first, second, (strip, cut_out, 0)];
        let sprites = sprites.map(|(at, sprite, id)| (at, sprite, id, None));
        draws.extend_cut_sprites(&mut stores.shaders, sprites.into_iter());
        draws.push_sprite(checkered(2.15), snapped);
        frames.push(drawn(&mut stores, &draws));
    }
    let mut blended = Draws::default();
    blended.push_sprite(red.0, red.1);
    blended.push_sprite(green.0, green.1);
    let blended = drawn(&mut stores, &blended);
    let mut on_texels = Draws::default();
    on_texels.push_sprite(checkered(2.0), snapped);
    let on_texels = drawn(&mut stores, &on_texels);
    let mut unsnapped = Draws::default();
    unsnapped.push_sprite(
        checkered(2.15),
        Sprite {
            snap: false,
            ..snapped
        },
    );
    let unsnapped = drawn(&mut stores, &unsnapped);
    shut_down(renderer);
    let at = |pixels: &[u8], x: f32, y: f32| {
        pixel_at(
            pixels,
            WIDTH,
            [(80.0 + 20.0 * x) as u32, (40.0 - 20.0 * y) as u32],
        )
    };
    let (red, green) = ([255, 0, 0, 255], [0, 255, 0, 255]);
    for frame in &frames {
        assert!(
            close(at(frame, -2.5, 1.0), red),
            "{:?}",
            at(frame, -2.5, 1.0)
        );
        assert!(
            close(at(frame, -1.5, 1.0), green),
            "{:?}",
            at(frame, -1.5, 1.0)
        );
        let blue = [0, 0, 255, 255];
        for (x, shown) in [(-2.75, true), (-2.25, false), (-1.75, true), (-1.25, false)] {
            let expected = if shown { blue } else { CLEARED };
            let found = at(frame, x, -1.0);
            assert!(
                close(found, expected),
                "at {x}: {found:?}, not {expected:?}"
            );
        }
    }
    assert!(frames[0] == frames[1], "the cut sprites' order shows");
    assert!(
        close(at(&blended, -2.5, 1.0), green),
        "{:?}",
        at(&blended, -2.5, 1.0)
    );
    let checkers = |pixels: &[u8]| region(pixels, WIDTH, [100, 0], [60, HEIGHT]);
    assert!(
        checkers(&frames[0]) == checkers(&on_texels),
        "the snapped sprite is off its texels"
    );
    assert!(
        checkers(&unsnapped) != checkers(&on_texels),
        "the unsnapped sprite is on its texels"
    );
    compare("cut_sprites", WIDTH, HEIGHT, &frames[0]);
}

/// Sprites lit at their corners blend the light smoothly across them, as tiles a light lit.
///
/// - Two white squares side by side, sharing the light along their shared edge, show no seam.
/// - A square lit alike at every corner shows that light, to within its packing.
/// - A [lit](Sprite::lit) sprite takes its corners' mean as its color.
fn sprites_lit_at_their_corners_blend_smoothly() {
    const WIDTH: u32 = 160;
    const HEIGHT: u32 = 80;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // 20 pixels a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let place = |[x, y]: [f32; 2], size: f32| {
        Mat4::from_translation(Vec3::new(x, y, 0.0)) * Mat4::from_scale(Vec3::new(size, size, 1.0))
    };
    let white = Sprite::default();
    let (dark, warm) = (Vec3::ZERO, Vec3::new(1.0, 0.6, 0.2));
    let (blue, bright) = (Vec3::new(0.2, 0.2, 1.0), Vec3::ONE);
    let quarter = Vec3::splat(0.25);
    // Corners bottom left, bottom right, top right, top left.
    let sprites = [
        // From x -3.5 to -1.5, dark to warm; then on to x 0.5, warm to blue below and white above.
        (place([-2.5, 0.0], 2.0), white, [dark, warm, warm, dark], 1),
        (
            place([-0.5, 0.0], 2.0),
            white,
            [warm, blue, bright, warm],
            2,
        ),
        (place([2.5, 1.0], 1.5), white, [quarter; 4], 3),
        (
            place([2.5, -1.0], 1.5),
            Sprite { lit: true, ..white },
            [dark, bright, bright, dark],
            4,
        ),
    ];
    let mut draws = Draws::default();
    draws.extend_shaded_sprites(sprites.into_iter());
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let pixels = renderer
        .read_back()
        .expect("the frame's pixels")
        .expect("a headless renderer's frame can be read back");
    // Pixel x 80 + 20 * x, y 40 - 20 * y.
    let at = |x: f32, y: f32| {
        let pixel = [(80.0 + 20.0 * x) as u32, (40.0 - 20.0 * y) as u32];
        pixel_at(&pixels, WIDTH, pixel)
    };
    // Across the shared edge, between pixel columns 49 and 50, the light steps no more than it
    // does between the columns either side.
    let step = |a: [u8; 4], b: [u8; 4]| (0..3).map(|c| a[c].abs_diff(b[c])).max().unwrap_or(0);
    for row in [22, 30, 40, 50, 58] {
        let [far_left, left, right, far_right] =
            [48, 49, 50, 51].map(|column| pixel_at(&pixels, WIDTH, [column, row]));
        let inside = step(far_left, left).max(step(right, far_right));
        let across = step(left, right);
        assert!(
            across <= inside + 2,
            "a seam at row {row}: {left:?} {right:?}"
        );
    }
    let warm_edge = at(-1.55, 0.0);
    assert!(
        warm_edge[0] > warm_edge[1] && warm_edge[1] > warm_edge[2],
        "{warm_edge:?}"
    );
    let even = at(2.5, 1.0);
    let expected = encoded(0.25);
    let within = even[..3]
        .iter()
        .all(|&channel| channel.abs_diff(expected) <= 6);
    assert!(within, "a quarter's light: {even:?} against {expected}");
    let half = encoded(0.5);
    let mean = at(2.0, -1.0);
    assert!(
        mean[..3].iter().all(|&channel| channel.abs_diff(half) <= 1),
        "{mean:?}"
    );
    check(renderer, "corner_lit_sprites", WIDTH, HEIGHT);
}

/// Circles against their reference.
///
/// - a disc;
/// - a ring a fifth of its radius thick;
/// - a disc faded over half its radius;
/// - an ellipse;
/// - a half transparent disc over a sprite's corner;
/// - discs 8 and 3 pixels across, just as smooth.
///
/// Drawing the whole quad, or dropping alpha, changes hundreds of pixels.
fn circles_match_their_reference() {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // 40 pixels a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let place = |[x, y]: [f32; 2], [width, height]: [f32; 2]| {
        Mat4::from_translation(Vec3::new(x, y, 0.0))
            * Mat4::from_scale(Vec3::new(width, height, 1.0))
    };
    let colored = |color: [f32; 4]| Circle {
        color: Vec4::from(color),
        ..Circle::default()
    };
    let mut draws = Draws::default();
    // First, under the purple disc.
    let orange = Sprite {
        color: Vec4::new(0.9, 0.4, 0.1, 1.0),
        ..Sprite::default()
    };
    draws.push_sprite(place([0.25, -1.25], [1.0, 1.0]), orange);
    let ring = Circle {
        thickness: 0.2,
        ..colored([0.9, 0.5, 0.1, 1.0])
    };
    let faded = Circle {
        fade: 0.5,
        ..colored([0.1, 0.8, 0.9, 1.0])
    };
    for (at, size, circle) in [
        ([-2.0, 1.0], [1.5, 1.5], Circle::default()),
        ([0.0, 1.0], [1.5, 1.5], ring),
        ([2.0, 1.0], [1.5, 1.5], faded),
        ([-1.75, -1.0], [2.2, 1.2], colored([0.2, 0.8, 0.3, 1.0])),
        ([0.75, -0.75], [1.2, 1.2], colored([0.6, 0.2, 0.9, 0.5])),
        ([2.0, -1.0], [0.2, 0.2], Circle::default()),
        ([2.5, -1.0], [0.075, 0.075], Circle::default()),
    ] {
        draws.push_circle(&mut stores.shaders, place(at, size), circle);
    }
    // More frames than are in flight.
    for _ in 0..3 {
        let data = stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
    }
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    check(renderer, "circles", WIDTH, HEIGHT);
}

/// Panels against their reference.
///
/// - a rounded panel with a border;
/// - a shade from opaque to clear across, over a sprite;
/// - a soft glow;
/// - a panel half revealed from the left;
/// - a panel with a band of light across it;
/// - a pill, its radius past half its height, and a border thinner than a pixel.
///
/// Dropping the rounding, the easing or the softness changes hundreds of pixels.
fn panels_match_their_reference() {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // A pixel a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let blue = Vec4::new(0.05, 0.2, 0.8, 1.0);
    let orange = Vec4::new(0.9, 0.35, 0.05, 1.0);
    let size = Vec2::new(64.0, 56.0);
    let under = Sprite {
        color: orange,
        ..Sprite::default()
    };
    let mut draws = Draws::default();
    let at = |x: f32, y: f32| Mat4::from_translation(Vec3::new(x, y, 0.0));
    draws.push_sprite(
        at(0.0, 40.0) * Mat4::from_scale(Vec3::new(64.0, 24.0, 1.0)),
        under,
    );
    let bordered = Panel {
        radius: 14.0,
        border: 4.0,
        border_color: Vec4::ONE,
        ..Panel::plain(size, blue)
    };
    let glow = Panel {
        softness: 28.0,
        ..Panel::plain(size, orange)
    };
    let revealed = Panel {
        reveal: 0.5,
        ..Panel::down(size, Vec4::ONE, blue)
    };
    let shining = Panel {
        shine: Vec2::new(0.5, 0.2),
        shine_color: Vec4::new(0.8, 0.8, 0.8, 0.0),
        ..Panel::plain(size, blue)
    };
    let pill = Panel {
        radius: 100.0,
        border: 0.5,
        border_color: Vec4::ONE,
        ..Panel::plain(Vec2::new(64.0, 24.0), blue * 0.5)
    };
    for (x, y, panel) in [
        (-78.0, 40.0, bordered),
        (0.0, 40.0, Panel::across(size, blue, blue.with_w(0.0))),
        (78.0, 40.0, glow),
        (-78.0, -40.0, revealed),
        (0.0, -40.0, shining),
        (78.0, -40.0, pill),
    ] {
        draws.push_panel(&mut stores.shaders, at(x, y), &panel);
    }
    let view = filling([WIDTH, HEIGHT]);
    // More frames than are in flight.
    for _ in 0..3 {
        render_without_ui(&mut renderer, stores.data(view, viewpoint, &draws));
    }
    settle(&mut renderer, &mut stores, view, viewpoint, &draws);
    check(renderer, "panels", WIDTH, HEIGHT);
}

/// A panel shows only where its mask has alpha. Until the mask has streamed nothing shows, not the
/// whole panel through the white pixel that stands in for a texture.
fn a_panel_shows_through_its_mask_once_that_has_streamed() {
    const SIDE: u32 = 32;
    let mut renderer = renderer(SIDE, SIDE);
    let mut stores = Stores::default();
    let mask = (stores.textures)
        .reserve("mask", [4, 4], Mipmaps::AlphaWeighted)
        .expect("a texture");
    let panel = Panel {
        mask: Some(mask),
        ..Panel::plain(Vec2::splat(32.0), Vec4::ONE)
    };
    let mut draws = Draws::default();
    draws.push_panel(&mut stores.shaders, Mat4::IDENTITY, &panel);
    let (view, viewpoint) = (filling([SIDE; 2]), pixel_viewpoint(SIDE));
    // The middles of its left half and its right one.
    let mut halves = |stores: &mut Stores| {
        settle(&mut renderer, stores, view, viewpoint, &draws);
        // What was streamed last shows in the frame after.
        render_without_ui(&mut renderer, stores.data(view, viewpoint, &draws));
        let frame = frame_pixels(&mut renderer);
        [[6, 16], [26, 16]].map(|at| pixel_at(&frame, SIDE, at))
    };
    let waits = halves(&mut stores);
    // Its left half covers, and its right doesn't.
    let pixels = [
        [255, 255, 255, 255],
        [255; 4],
        [255, 255, 255, 0],
        [255, 255, 255, 0],
    ];
    let pixels: Vec<u8> = pixels.concat().repeat(4);
    (stores.textures).fill(mask, pixels).expect("its pixels");
    let shows = halves(&mut stores);
    shut_down(renderer);
    for pixel in waits {
        assert!(close(pixel, CLEARED), "{pixel:?} before its mask came");
    }
    assert!(close(shows[0], [255; 4]), "{:?} where it covers", shows[0]);
    assert!(close(shows[1], CLEARED), "{:?} where it doesn't", shows[1]);
}

/// How far the distances of [`ring_and_square`]'s field reach, in its texels.
const FIELD_RANGE: f32 = 8.0;

/// A field of two cells, a ring then a square, as a page of glyphs holds them.
fn ring_and_square(stores: &mut Stores) -> Texture {
    /// Each cell's texels across and down.
    const CELL: u32 = 32;
    // Signed distances inward from the edges, in texels, at each texel's middle.
    let ring = |x: f32, y: f32| {
        let from = Vec2::new(x, y).length();
        (12.0 - from).min(from - 6.0)
    };
    let square = |x: f32, y: f32| {
        let outside = Vec2::new(x.abs() - 11.0, y.abs() - 11.0);
        let past = outside.max(Vec2::ZERO).length();
        if past > 0.0 {
            -past
        } else {
            -outside.max_element()
        }
    };
    let mut pixels = Vec::with_capacity((CELL * 2 * CELL * 4) as usize);
    for y in 0..CELL {
        for cell in [&ring as &dyn Fn(f32, f32) -> f32, &square] {
            for x in 0..CELL {
                let middle = CELL as f32 / 2.0;
                let distance = cell(x as f32 + 0.5 - middle, y as f32 + 0.5 - middle);
                let byte = ((distance / FIELD_RANGE + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
                pixels.extend_from_slice(&[byte; 4]);
            }
        }
    }
    let field = (stores.textures).add("field", [CELL * 2, CELL], pixels, Texels::Data);
    field.expect("a field")
}

/// Cell `cell` of [`ring_and_square`]'s `field`: 0 for the ring, 1 for the square.
fn glyph_of(field: Texture, cell: f32, color: Vec4) -> Glyph {
    Glyph {
        color,
        field,
        rect: [Vec2::new(cell / 2.0, 0.0), Vec2::new(cell / 2.0 + 0.5, 1.0)],
        range: FIELD_RANGE,
        grow: 0.0,
        softness: 0.0,
        under: None,
    }
}

/// Glyphs of a ring and a square against their reference.
///
/// This test computes the glyphs' distance field.
///
/// - Rings are 8 to 120 pixels across, from a quarter of a pixel a texel to nearly four. Each is
///   smoothed over a pixel.
/// - Squares keep square corners: one plain, one turned, one half transparent and one small.
///
/// Drawing the whole quad would change hundreds of pixels.
fn text_matches_its_reference() {
    const WIDTH: u32 = 320;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let field = ring_and_square(&mut stores);
    let glyph = |cell, color: [f32; 4]| glyph_of(field, cell, Vec4::from(color));
    // 40 pixels a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let place = |[x, y]: [f32; 2], size: f32, angle: f32| {
        Mat4::from_scale_rotation_translation(
            Vec3::new(size, size, 1.0),
            Quat::from_rotation_z(angle),
            Vec3::new(x, y, 0.0),
        )
    };
    let mut draws = Draws::default();
    // First, under the half transparent square.
    let orange = Sprite {
        color: Vec4::new(0.9, 0.4, 0.1, 1.0),
        ..Sprite::default()
    };
    draws.push_sprite(place([1.25, -1.25], 1.0, 0.0), orange);
    let white = [1.0; 4];
    let rings = [
        (-3.4, 0.2),
        (-3.0, 0.4),
        (-2.4, 0.8),
        (-1.2, 1.6),
        (1.2, 3.0),
    ];
    let mut glyphs: Vec<(Mat4, Glyph, u64)> = (rings.iter())
        .map(|&(x, size)| (place([x, 1.0], size, 0.0), glyph(0.0, white), 0))
        .collect();
    glyphs.extend(
        [
            (
                place([-3.0, -1.0], 1.2, 0.0),
                glyph(1.0, [0.2, 0.8, 0.3, 1.0]),
            ),
            (
                place([-1.25, -1.0], 1.2, 0.5),
                glyph(1.0, [0.1, 0.8, 0.9, 1.0]),
            ),
            (
                place([0.75, -0.75], 1.2, 0.0),
                glyph(1.0, [0.6, 0.2, 0.9, 0.5]),
            ),
            (place([3.0, -1.0], 0.6, 0.0), glyph(1.0, white)),
        ]
        .map(|(at, glyph)| (at, glyph, 0)),
    );
    draws.extend_glyphs(&mut stores.shaders, glyphs.into_iter());
    // More frames than are in flight.
    for _ in 0..3 {
        let data = stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
    }
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    check(renderer, "text", WIDTH, HEIGHT);
}

/// Outlines, shadows and glows under glyphs, against their reference.
///
/// Along the top, over an orange bar:
///
/// - a ring and a square, each outlined, the square's outline round at its corners;
/// - the two half transparent, whose outlines must not show through them;
/// - an outline alone, its square left out.
///
/// Along the bottom: a soft shadow set off from its square, a glow round a ring, an outline and a
/// glow that ask for more than the field reaches, and a small outlined ring.
///
/// Drawing the half transparent square's outline whole changes over 1,000 pixels.
fn text_effects_match_their_reference() {
    const WIDTH: u32 = 400;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let field = ring_and_square(&mut stores);
    // A pixel a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let at = |x: f32, y: f32, size: f32| {
        Mat4::from_translation(Vec3::new(x, y, 0.0)) * Mat4::from_scale(Vec3::new(size, size, 1.0))
    };
    let mut draws = Draws::default();
    let orange = Sprite {
        color: Vec4::new(0.9, 0.4, 0.1, 1.0),
        ..Sprite::default()
    };
    let bar = Mat4::from_scale(Vec3::new(380.0, 24.0, 1.0));
    draws.push_sprite(
        Mat4::from_translation(Vec3::new(0.0, 40.0, 0.0)) * bar,
        orange,
    );
    let blue = Vec4::new(0.05, 0.2, 0.8, 1.0);
    let plain = |cell, color| glyph_of(field, cell, color);
    let outline = |cell, grow, color: Vec4, under| Glyph {
        grow,
        under: Some(under),
        ..glyph_of(field, cell, color)
    };
    let soft = |cell, grow, softness, color| Glyph {
        grow,
        softness,
        ..glyph_of(field, cell, color)
    };
    let half = Vec4::new(1.0, 1.0, 1.0, 0.5);
    let glyphs = [
        (at(-160.0, 40.0, 72.0), outline(0.0, 2.0, blue, 1.0)),
        (at(-160.0, 40.0, 72.0), plain(0.0, Vec4::ONE)),
        (at(-80.0, 40.0, 72.0), outline(1.0, 2.0, blue, 1.0)),
        (at(-80.0, 40.0, 72.0), plain(1.0, Vec4::ONE)),
        (
            at(0.0, 40.0, 72.0),
            outline(0.0, 2.0, blue.with_w(0.5), 0.5),
        ),
        (at(0.0, 40.0, 72.0), plain(0.0, half)),
        (
            at(80.0, 40.0, 72.0),
            outline(1.0, 2.0, blue.with_w(0.5), 0.5),
        ),
        (at(80.0, 40.0, 72.0), plain(1.0, half)),
        (at(160.0, 40.0, 72.0), outline(1.0, 2.0, Vec4::ONE, 0.0)),
        (at(-156.0, -44.0, 72.0), soft(1.0, 0.0, 3.0, blue)),
        (at(-160.0, -40.0, 72.0), plain(1.0, Vec4::ONE)),
        (at(-80.0, -40.0, 72.0), soft(0.0, 1.0, 3.0, orange.color)),
        (at(-80.0, -40.0, 72.0), plain(0.0, Vec4::ONE)),
        (at(0.0, -40.0, 72.0), outline(1.0, 100.0, blue, 1.0)),
        (at(0.0, -40.0, 72.0), plain(1.0, Vec4::ONE)),
        (at(80.0, -40.0, 72.0), soft(0.0, 0.0, 100.0, orange.color)),
        (at(150.0, -40.0, 16.0), outline(0.0, 2.0, blue, 1.0)),
        (at(150.0, -40.0, 16.0), plain(0.0, Vec4::ONE)),
    ];
    let glyphs = glyphs.map(|(at, glyph)| (at, glyph, 0));
    draws.extend_glyphs(&mut stores.shaders, glyphs.into_iter());
    let view = filling([WIDTH, HEIGHT]);
    // More frames than are in flight.
    for _ in 0..3 {
        render_without_ui(&mut renderer, stores.data(view, viewpoint, &draws));
    }
    settle(&mut renderer, &mut stores, view, viewpoint, &draws);
    check(renderer, "text_effects", WIDTH, HEIGHT);
}

/// A view's canvas over its world, against its reference.
///
/// The canvas holds squares in its corners, a half transparent bar and a disc. The world holds a
/// near opaque square and a nearer sprite. A canvas drawn at the far plane, under the square, makes
/// 3,360 pixels differ.
fn the_canvas_matches_its_reference() {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewport = Viewport {
        origin: [40, 20],
        size: [160, 120],
    };
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 4.0),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.5,
        },
        ..Viewpoint::default()
    };
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let mut draws = Draws::default();
    // 0.7 ahead, where the view is about 0.81 by 1.08: all but its right edge.
    let near = Mat4::from_scale_rotation_translation(
        Vec3::new(1.0, 0.85, 1.0),
        Quat::IDENTITY,
        Vec3::new(-0.1, 0.0, 3.3),
    );
    draws.push(square, flat, near, Vec4::new(0.4, 0.4, 0.4, 1.0));
    let cyan = Sprite {
        color: Vec4::new(0.1, 0.8, 0.9, 1.0),
        ..Sprite::default()
    };
    // 0.55 ahead, about 15 pixels across.
    let in_front = Mat4::from_scale_rotation_translation(
        Vec3::new(0.08, 0.08, 1.0),
        Quat::IDENTITY,
        Vec3::new(0.04, 0.0, 3.45),
    );
    draws.push_sprite(in_front, cyan);
    // In pixels from the view's bottom left.
    let place = |[x, y]: [f32; 2], [width, height]: [f32; 2]| {
        Mat4::from_translation(Vec3::new(x, y, 0.0))
            * Mat4::from_scale(Vec3::new(width, height, 1.0))
    };
    let colored = |color: [f32; 4]| Sprite {
        color: Vec4::from(color),
        ..Sprite::default()
    };
    let mut canvas = Draws::default();
    for (at, color) in [
        ([8.0, 8.0], [0.9, 0.1, 0.1, 1.0]),
        ([152.0, 8.0], [0.1, 0.8, 0.2, 1.0]),
        ([8.0, 112.0], [0.1, 0.2, 0.9, 1.0]),
        ([152.0, 112.0], [0.9, 0.8, 0.1, 1.0]),
    ] {
        canvas.push_sprite(place(at, [16.0, 16.0]), colored(color));
    }
    canvas.push_sprite(
        place([80.0, 60.0], [120.0, 20.0]),
        colored([1.0, 1.0, 1.0, 0.5]),
    );
    let orange = Circle {
        color: Vec4::new(0.9, 0.5, 0.1, 1.0),
        ..Circle::default()
    };
    canvas.push_circle(
        &mut stores.shaders,
        place([40.0, 90.0], [24.0, 24.0]),
        orange,
    );
    // More frames than are in flight, and until everything is drawable.
    for _ in 0..200 {
        let data = RenderData {
            canvas: &canvas,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        if renderer.streaming().is_empty() {
            break;
        }
    }
    assert!(renderer.streaming().is_empty());
    check(renderer, "canvas", WIDTH, HEIGHT);
}

/// The canvas shows its colors as given under every tonemapper, over a view the tonemapper maps.
///
/// White on the canvas shows as 255 and a 0.2 gray as 124, give or take the dither's step. The
/// world's white under it maps as the tonemapper says: ACES shows it at about 206. Half a canvas's
/// white lays half over the view. The frame's output and the view read back agree, though only the
/// read back keeps the view's tonemapped image.
fn the_canvas_shows_its_colors_under_any_tonemapper() {
    const WIDTH: u32 = 64;
    const HEIGHT: u32 = 32;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint::default();
    let mut draws = Draws::default();
    draws.push_sprite(Mat4::from_scale(Vec3::splat(8.0)), Sprite::default());
    // In pixels from the view's bottom left.
    let place = |[x, y]: [f32; 2], [width, height]: [f32; 2]| {
        Mat4::from_translation(Vec3::new(x, y, 0.0))
            * Mat4::from_scale(Vec3::new(width, height, 1.0))
    };
    let colored = |color: [f32; 4]| Sprite {
        color: Vec4::from(color),
        ..Sprite::default()
    };
    let mut canvas = Draws::default();
    canvas.push_sprite(place([8.0, 16.0], [16.0, 32.0]), colored([1.0; 4]));
    canvas.push_sprite(
        place([24.0, 16.0], [16.0, 32.0]),
        colored([0.2, 0.2, 0.2, 1.0]),
    );
    canvas.push_sprite(
        place([40.0, 16.0], [16.0, 32.0]),
        colored([0.0, 0.0, 0.0, 0.5]),
    );
    let viewport = filling([WIDTH, HEIGHT]);
    let [white, gray, half, world] = [[8, 16], [24, 16], [40, 16], [56, 16]];
    // Until everything is drawable: the first frame draws no sprite whose texture still streams.
    for _ in 0..200 {
        let data = RenderData {
            canvas: &canvas,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        if renderer.streaming().is_empty() {
            break;
        }
    }
    assert!(renderer.streaming().is_empty());
    for tonemapper in Tonemapper::ALL {
        for read_view in [false, true] {
            let data = RenderData {
                tonemapper,
                read_view,
                canvas: &canvas,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            let frame = frame_pixels(&mut renderer);
            let at = |pixel| pixel_at(&frame, WIDTH, pixel);
            assert_eq!(at(white), [255; 4], "{tonemapper:?}'s canvas white");
            let got = at(gray);
            assert!(
                close(got, [124, 124, 124, 255]),
                "{tonemapper:?}'s canvas gray is {got:?}"
            );
            // Half black over the view halves its linear light.
            let shown = at(world);
            let halved = |channel: u8| {
                let linear = (f32::from(channel) / 255.0 + 0.055) / 1.055;
                encoded(0.5 * math::libm::powf(linear, 2.4))
            };
            let [r, ..] = at(half);
            assert!(
                r.abs_diff(halved(shown[0])) <= 2,
                "{tonemapper:?} shows {r} under half black, over {shown:?}"
            );
            if tonemapper == Tonemapper::Aces {
                assert!(
                    (200..=212).contains(&shown[0]),
                    "ACES maps the world's white to {shown:?}"
                );
            }
            let read = view_read(&renderer);
            assert_eq!(read, read_view.then_some(([WIDTH, HEIGHT], frame)));
        }
    }
    shut_down(renderer);
}

/// Outlines of IDs 3 and 7, 3 pixels wide, against their reference.
///
/// - An outline goes round a disc and a square of 7.
/// - One shape's outline goes round 7's corner and a square of 3 over it.
/// - An outline stops at the view's edge.
/// - No outline goes round squares of no entity and of 5.
///
/// The band and glow are read off the disc's row.
///
/// - Outlines of no IDs, or 0, NaN and negative widths, change no pixel.
/// - Picks are read back first: synchronization validation sees the outline's ID reads wait.
/// - The view read back shows the outline as the frame does.
fn outlines_match_their_reference() {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // 40 pixels a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let place = |[x, y]: [f32; 2], [width, height]: [f32; 2]| {
        Mat4::from_translation(Vec3::new(x, y, 0.0))
            * Mat4::from_scale(Vec3::new(width, height, 1.0))
    };
    let colored = |[r, g, b]: [f32; 3]| Sprite {
        color: Vec4::new(r, g, b, 1.0),
        ..Sprite::default()
    };
    let mut draws = Draws::default();
    let disc = Circle {
        color: Vec4::new(0.2, 0.6, 0.9, 1.0),
        ..Circle::default()
    };
    // 60 pixels across, its middle at (60, 50).
    let disc = (place([-1.5, 0.75], [1.5, 1.5]), disc, 7);
    draws.extend_circles(&mut stores.shaders, [disc].into_iter());
    draws.extend_sprites(
        [
            // From (120, 110) to (180, 170), past the view's bottom.
            (place([0.75, -1.5], [1.5, 1.5]), colored([0.3, 0.7, 0.3]), 7),
            // From (160, 98) to (192, 130), over the square's corner.
            (place([1.4, -0.85], [0.8, 0.8]), colored([0.8, 0.3, 0.3]), 3),
            (
                place([-1.5, -1.25], [0.8, 0.8]),
                colored([0.6, 0.6, 0.6]),
                0,
            ),
            (place([2.3, 1.0], [0.8, 0.8]), colored([0.8, 0.8, 0.2]), 5),
        ]
        .into_iter(),
    );
    let orange = Vec4::new(1.0, 0.35, 0.02, 1.0);
    let outline = |ids, width| Outline {
        ids,
        color: orange,
        width,
    };
    // A frame without an outline, everything drawable.
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    let mut plain = None;
    let nothing = [
        outline(&[], 3.0),
        outline(&[7], 0.0),
        outline(&[7], f32::NAN),
        outline(&[3, 7], -1.0),
    ];
    for outlined in [None].into_iter().chain(nothing.map(Some)) {
        let data = RenderData {
            outline: outlined,
            ..stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let pixels = (renderer.read_back())
            .expect("the frame's pixels")
            .expect("a headless renderer's frame can be read back");
        let Some(plain) = &plain else {
            plain = Some(pixels);
            continue;
        };
        let differing = (pixels.iter().zip(plain))
            .filter(|&(&a, &b)| a.abs_diff(b) > 1)
            .count();
        assert_eq!(differing, 0, "{outlined:?} outlined something");
    }
    // More frames than are in flight, each picking the disc's middle first.
    let picks = [PixelPick {
        tag: 1,
        pixel: [60, 50],
    }];
    for _ in 0..3 {
        let data = RenderData {
            picks: &picks,
            outline: Some(outline(&[3, 7], 3.0)),
            read_view: true,
            ..stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    let read = view_read(&renderer);
    let pixels = frame_pixels(&mut renderer);
    assert_eq!(read, Some(([WIDTH, HEIGHT], pixels.clone())));
    // Left of the disc (first pixel x = 30) along its middle row, red blends as light from 39 to
    // 255 by alpha. The band is solid to 3 pixels and smoothed over the next. The glow follows:
    // half the band's alpha at its inner edge, falling by the square to 0 at twice the width.
    let (clear, orange_red) = (decoded(39), 1.0);
    for (away, alpha) in [
        (1, 1.0),
        (2, 1.0),
        (3, 1.0),
        (4, 0.5 * (2.0f32 / 3.0) * (2.0 / 3.0)),
        (5, 0.5 * (1.0f32 / 3.0) * (1.0 / 3.0)),
        (6, 0.0),
        (9, 0.0),
    ] {
        let red = f32::from(pixels[((50 * WIDTH + 30 - away) * 4) as usize]);
        let want = f32::from(encoded(clear + alpha * (orange_red - clear)));
        assert!(
            (red - want).abs() <= 2.0,
            "{away} pixels from the disc, red is {red}, not {want}"
        );
    }
    shut_down(renderer);
    compare("outlines", WIDTH, HEIGHT, &pixels);
}

/// Grids against their references, set up like the engine's grid sets them for its camera.
///
/// - On the ground in perspective: antialiased, each power of ten fading into the next, and all
///   fading toward the horizon.
/// - In XY, orthographic: crisp and a pixel wide, with the line at x = 10 brighter.
fn grids_match_their_reference() {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let red = Vec3::new(0.8, 0.1, 0.1);
    let green = Vec3::new(0.1, 0.7, 0.1);
    let blue = Vec3::new(0.1, 0.3, 0.9);
    // Showing the horizon; the square a thousand times the eye's height.
    let above = Viewpoint {
        position: DVec3::new(0.3, 2.0, 3.0),
        rotation: Quat::from_rotation_x(-PI / 8.0),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    let around_foot = Mat4::from_cols(
        Vec4::new(2000.0, 0.0, 0.0, 0.0),
        Vec4::new(0.0, 0.0, 2000.0, 0.0),
        Vec4::Y,
        Vec4::new(0.3, 0.0, 3.0, 1.0),
    );
    let ground = Grid {
        first: red,
        first_center: 0.3,
        second: blue,
        second_center: 3.0,
        eye: Vec3::new(0.0, 2.0, 0.0),
        coarsest: 3.0,
        normal: Vec3::Y,
        lines: GridLines::Perspective,
    };
    // 16 pixels a unit; the square twice the view's width.
    let facing = Viewpoint {
        position: DVec3::new(5.0, 1.5, 0.0),
        projection: Projection::Orthographic {
            height: 10.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let over_view = Mat4::from_cols(
        Vec4::new(30.0, 0.0, 0.0, 0.0),
        Vec4::new(0.0, 10.0, 0.0, 0.0),
        Vec4::Z,
        Vec4::new(5.0, 1.5, 0.0, 1.0),
    );
    let upright = Grid {
        first: red,
        first_center: 5.0,
        second: green,
        second_center: 1.5,
        eye: Vec3::NEG_Z,
        coarsest: 3.0,
        normal: Vec3::Z,
        lines: GridLines::Crisp,
    };
    for (name, viewpoint, transform, grid) in [
        ("grid_perspective", above, around_foot, ground),
        ("grid_crisp", facing, over_view, upright),
    ] {
        let mut draws = Draws::default();
        draws.push_grid(&mut stores.meshes, &mut stores.shaders, transform, grid);
        // More frames than are in flight.
        for _ in 0..3 {
            let data = stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws);
            render_without_ui(&mut renderer, data);
        }
        settle(
            &mut renderer,
            &mut stores,
            filling([WIDTH, HEIGHT]),
            viewpoint,
            &draws,
        );
        compare(name, WIDTH, HEIGHT, &frame_pixels(&mut renderer));
    }
    shut_down(renderer);
}

/// Lines in perspective against their reference.
///
/// - Lines 1, 2, 4 and 8 pixels wide, and one half a pixel wide, drawn a pixel wide at half
///   brightness.
/// - A turned square's outline, whose lines meet at its corners.
/// - A receding line, as wide all along.
/// - A line to behind the camera, cut at the near plane. Uncut, it would be mirrored through the
///   view's middle.
/// - A line behind an opaque square and one in front of it.
/// - A wide half transparent line over a sprite.
fn lines_match_their_reference() {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // At z = 0, 34.6 pixels a unit.
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 4.0),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.5,
        },
        ..Viewpoint::default()
    };
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let mut draws = Draws::default();
    let mut line = |draws: &mut Draws,
                    transform: Mat4,
                    [from, to]: [[f32; 3]; 2],
                    color: [f32; 4],
                    width: f32| {
        let drawn = Line {
            from: Vec3::from(from),
            to: Vec3::from(to),
            color: Vec4::from(color),
            width,
        };
        draws.push_line(&mut stores.shaders, transform, drawn, 0);
    };
    for (y, color, width) in [
        (2.0, [0.9, 0.9, 0.9, 1.0], 1.0),
        (1.75, [0.9, 0.3, 0.3, 1.0], 2.0),
        (1.5, [0.3, 0.9, 0.3, 1.0], 4.0),
        (1.2, [0.3, 0.5, 0.9, 1.0], 8.0),
        (0.9, [0.9, 0.9, 0.9, 1.0], 0.5),
    ] {
        let ends = [[-3.2, y, 0.0], [-0.8, y, 0.0]];
        line(&mut draws, Mat4::IDENTITY, ends, color, width);
    }
    let receding = [[-1.0, -0.8, 2.5], [-1.0, -0.8, -40.0]];
    line(
        &mut draws,
        Mat4::IDENTITY,
        receding,
        [0.1, 0.8, 0.9, 1.0],
        3.0,
    );
    let behind = [[1.0, -1.0, 0.0], [1.0, -1.0, 8.0]];
    line(
        &mut draws,
        Mat4::IDENTITY,
        behind,
        [0.9, 0.2, 0.8, 1.0],
        4.0,
    );
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    let hiding =
        Mat4::from_translation(Vec3::new(2.2, -1.4, 0.5)) * Mat4::from_scale(Vec3::splat(0.8));
    draws.push(square, flat, hiding, gray);
    let hidden = [[1.5, -1.4, 0.0], [2.9, -1.4, 0.0]];
    line(
        &mut draws,
        Mat4::IDENTITY,
        hidden,
        [0.9, 0.5, 0.1, 1.0],
        4.0,
    );
    let shown = [[1.8, -1.0, 1.0], [2.5, -1.7, 1.0]];
    line(&mut draws, Mat4::IDENTITY, shown, [0.9, 0.5, 0.1, 1.0], 4.0);
    let orange = Sprite {
        color: Vec4::new(0.9, 0.4, 0.1, 1.0),
        ..Sprite::default()
    };
    draws.push_sprite(Mat4::from_translation(Vec3::new(0.2, 0.2, 0.0)), orange);
    let across = [[-0.6, -0.4, 0.0], [1.0, 0.8, 0.0]];
    line(
        &mut draws,
        Mat4::IDENTITY,
        across,
        [0.2, 0.4, 1.0, 0.5],
        10.0,
    );
    let turned = Mat4::from_scale_rotation_translation(
        Vec3::splat(1.2),
        Quat::from_rotation_z(PI / 6.0),
        Vec3::new(1.8, 1.3, 0.0),
    );
    let yellow = Vec4::new(0.9, 0.8, 0.1, 1.0);
    draws.push_rect(&mut stores.shaders, turned, yellow, 3.0, 0);
    // More frames than are in flight.
    for _ in 0..3 {
        let data = stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
    }
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    check(renderer, "lines", WIDTH, HEIGHT);
}

/// A line lying on a face that slopes across it shows its whole width.
///
/// A gray square, turned 70 degrees from facing the camera, slopes across a red line 8 pixels wide
/// drawn on it. Unbiased, the half of the line where the face comes nearer would be gray.
fn lines_show_whole_over_faces_they_lie_on() {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 4.0),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.5,
        },
        ..Viewpoint::default()
    };
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    // 70 degrees.
    let turned = Mat4::from_rotation_y(PI * 7.0 / 18.0);
    let mut draws = Draws::default();
    let face = turned * Mat4::from_scale(Vec3::splat(3.0));
    draws.push(square, flat, face, Vec4::new(0.5, 0.5, 0.5, 1.0));
    let line = Line {
        from: Vec3::new(0.0, -1.0, 0.0),
        to: Vec3::new(0.0, 1.0, 0.0),
        color: Vec4::new(0.9, 0.1, 0.1, 1.0),
        width: 8.0,
    };
    draws.push_line(&mut stores.shaders, turned, line, 0);
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    let pixels = frame_pixels(&mut renderer);
    let at = |x: u32| {
        let i = ((HEIGHT / 2 * WIDTH + x) * 4) as usize;
        [pixels[i], pixels[i + 1], pixels[i + 2]]
    };
    // The line covers the 8 pixels about the view's middle, 116 to 123.
    for x in 116..124 {
        let [r, g, _] = at(x);
        assert!(r > 2 * g, "pixel {x} of the line shows {:?}", at(x));
    }
    // The face shows gray a few pixels beside it, on both sides.
    for x in [110, 129] {
        let [r, g, b] = at(x);
        let gray = r.abs_diff(g) <= 2 && g.abs_diff(b) <= 2 && r > 64;
        assert!(gray, "pixel {x} of the face shows {:?}", at(x));
    }
    shut_down(renderer);
}

/// Three runs, each one instanced draw, against their reference.
///
/// The runs are sprites, a mesh band, and sprites in reverse over the band, so one run read as
/// another shows.
///
/// - Each sprite's texture, tint, scale and turn differ from its neighbors'. A sprite drawn with a
///   neighbor's transform or parameters, or not drawn at all, fails the comparison.
/// - The last run has 20,000 sprites, all but six out of view. Only the last frame draws it, in
///   the first frame's slot. An arena merges what it grew into once its slot comes round, so the
///   big run's megabyte lands in a buffer grown mid-frame.
fn batches_match_their_reference() {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    const BIG: usize = 20_000;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // 40 pixels a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    // sRGB.
    let quadrants = [
        [220, 50, 40, 255],
        [240, 200, 40, 255],
        [40, 170, 70, 255],
        [40, 80, 220, 255],
    ];
    let quadrants = (stores.textures)
        .add("quadrants", [2, 2], quadrants.as_flattened(), Mipmaps::None)
        .expect("a texture");
    let (light, dark) = ([240, 240, 240, 255], [20, 20, 20, 255]);
    let checker = [light, dark, dark, light];
    let checker = (stores.textures)
        .add("checker", [2, 2], checker.as_flattened(), Mipmaps::None)
        .expect("a texture");
    let white = Sprite::default().texture;
    let looks = [
        (white, Vec4::new(0.9, 0.4, 0.1, 1.0)),
        (Some(quadrants), Vec4::ONE),
        (Some(checker), Vec4::new(0.3, 0.8, 1.0, 1.0)),
        (white, Vec4::new(0.6, 0.2, 0.9, 1.0)),
        (Some(quadrants), Vec4::new(1.0, 1.0, 1.0, 0.5)),
        (Some(checker), Vec4::new(1.0, 0.9, 0.3, 1.0)),
    ];
    // Each turned 25° more than the one before, wider or taller by turns.
    let sprite = |place: usize, y: f32, look: usize| {
        let (texture, color) = looks[look];
        let size = if place.is_multiple_of(2) {
            Vec3::new(0.8, 0.6, 1.0)
        } else {
            Vec3::new(0.6, 0.8, 1.0)
        };
        let transform = Mat4::from_scale_rotation_translation(
            size,
            Quat::from_rotation_z(math::to_radians(place as f32 * 25.0)),
            Vec3::new(place as f32 - 2.5, y, 0.0),
        );
        let sprite = Sprite {
            color,
            texture,
            sampler: Sampler::NearestClamp,
            ..Sprite::default()
        };
        (transform, sprite)
    };
    // Positions, and a color a draw.
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let band = Mat4::from_scale(Vec3::new(5.8, 0.9, 1.0));
    let slate = Vec4::new(0.25, 0.3, 0.4, 1.0);
    let away = Mat4::from_translation(Vec3::new(100.0, 100.0, 0.0));
    let unseen = Sprite {
        color: Vec4::new(1.0, 0.0, 1.0, 1.0),
        texture: Some(quadrants),
        ..Sprite::default()
    };
    let mut draws = Draws::default();
    // More frames than are in flight, the last in the slot of the first.
    for frame in 0..3 {
        draws.clear();
        for place in 0..6 {
            let (transform, sprite) = sprite(place, 1.2, place);
            draws.push_sprite(transform, sprite);
        }
        draws.push(square, flat, band, slate);
        if frame == 2 {
            for i in 0..BIG {
                // The first and last three are seen.
                let place = match i {
                    0..3 => i,
                    _ if i >= BIG - 3 => i + 6 - BIG,
                    _ => {
                        draws.push_sprite(away, unseen);
                        continue;
                    }
                };
                let (transform, sprite) = sprite(place, -0.7, 5 - place);
                draws.push_sprite(transform, sprite);
            }
        }
        let data = stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
    }
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    let drew = DrawCounts {
        draws: 3,
        instances: 6 + 1 + BIG,
        triangles: 2 * (6 + 1 + BIG),
    };
    let viewport = filling([WIDTH, HEIGHT]);
    let drawn = drawn_again(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    assert_eq!(drawn, drew, "each run is one instanced draw");
    check(renderer, "batches", WIDTH, HEIGHT);
}

/// A sprite sheet's cells, packed edge to edge and magnified, against their reference.
///
/// Each cell's hue differs from its neighbors', so sampling past a cell's edge shows.
///
/// - Linear and nearest: cells side by side, turned or flipped; a rectangle across cells; and a
///   rectangle cutting texels 0.3 in.
/// - Only linear: a cell of a sheet whose edges' coordinates round to just past them; the sheet
///   tiled past its edge, its edge texels not blending with those they'd wrap to; and a rectangle
///   of no width.
///
/// Every edge falls between pixels. On a pixel's center, a nearest sampler takes the neighbor or
/// not, depending on how the GPU rounds. So the linear sprites check the shader's bounds, which are
/// the same for both samplers. The odd sizes, 8 by 4 and 46 by 2, check that each upload path
/// copies rows whole.
fn sheets_match_their_reference(path: UploadPath) {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 200;
    let mut renderer = renderer_uploading(WIDTH, HEIGHT, Some(path));
    let mut stores = Stores::default();
    // 40 pixels a unit, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 5.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    // 4 by 2 cells, sRGB, each lightest at its top left and darkest at its bottom right.
    let hues: [[u8; 3]; 8] = [
        [220, 40, 40],
        [40, 200, 220],
        [230, 210, 40],
        [40, 60, 220],
        [40, 190, 60],
        [210, 50, 200],
        [60, 60, 70],
        [240, 140, 30],
    ];
    let pixels: Vec<u8> = (0..32_usize)
        .flat_map(|i| {
            let (x, y) = (i % 8, i / 8);
            let shade = 1.0 - 0.2 * (x % 2 + y % 2) as f32;
            let [r, g, b] = hues[y / 2 * 4 + x / 2].map(|c| (f32::from(c) * shade) as u8);
            [r, g, b, 255]
        })
        .collect();
    let sheet = SpriteSheet {
        texture: (stores.textures.add("sheet", [8, 4], &pixels, Mipmaps::None)).expect("a texture"),
        size: [8, 4],
        cell: [2, 2],
    };
    // 23 cells, yellow and blue by turns. Cell 14's edges are texels 28 and 30. Their coordinates,
    // multiplied by 46, come to 27.999998 and 30.000002.
    let strip: Vec<u8> = (0..92_usize)
        .flat_map(|i| {
            if i % 46 / 2 % 2 == 0 {
                [230, 210, 40, 255]
            } else {
                [40, 60, 220, 255]
            }
        })
        .collect();
    let strip = SpriteSheet {
        texture: (stores.textures.add("strip", [46, 2], &strip, Mipmaps::None)).expect("a texture"),
        size: [46, 2],
        cell: [2, 2],
    };
    let place = |[x, y]: [f32; 2], [width, height]: [f32; 2], turn: f32| {
        Mat4::from_scale_rotation_translation(
            Vec3::new(width, height, 1.0),
            Quat::from_rotation_z(turn),
            Vec3::new(x, y, 0.0),
        )
    };
    let mut flipped = sheet.sprite([2, 0], [1, 1]);
    let [top_left, bottom_right] = flipped.rect;
    flipped.rect = [
        Vec2::new(bottom_right.x, top_left.y),
        Vec2::new(top_left.x, bottom_right.y),
    ];
    let mut draws = Draws::default();
    // 16 pixels a texel.
    for (y, sampler, turns) in [
        (1.8, Sampler::LinearClamp, [0.0, 0.0]),
        (0.6, Sampler::NearestClamp, [FRAC_PI_2, PI]),
    ] {
        let cells = [
            (
                sheet.sprite([1, 0], [1, 1]),
                [-2.2, y],
                [0.8, 0.8],
                turns[0],
            ),
            (
                sheet.sprite([2, 1], [1, 1]),
                [-1.0, y],
                [0.8, 0.8],
                turns[1],
            ),
            (sheet.sprite([1, 1], [2, 1]), [0.6, y], [1.6, 0.8], 0.0),
            (flipped, [2.2, y], [0.8, 0.8], 0.0),
        ];
        for (sprite, at, size, turn) in cells {
            draws.push_sprite(place(at, size, turn), Sprite { sampler, ..sprite });
        }
    }
    // Texels 1 to 5 across, 1 to 3 down.
    let pixel_cells = SpriteSheet {
        cell: [1, 1],
        ..sheet
    };
    let across = pixel_cells.sprite([1, 1], [4, 2]);
    draws.push_sprite(place([-1.8, -0.6], [1.6, 0.8], 0.0), across);
    // 20 pixels a texel: 6 pixels of each edge show the texel it cuts.
    let cut = Sprite {
        texture: Some(sheet.texture),
        rect: [
            Vec2::new(1.7 / 8.0, 0.7 / 4.0),
            Vec2::new(3.3 / 8.0, 2.3 / 4.0),
        ],
        ..Sprite::default()
    };
    for (x, sampler) in [(0.0, Sampler::NearestClamp), (1.6, Sampler::LinearClamp)] {
        draws.push_sprite(place([x, -0.6], [0.8, 0.8], 0.0), Sprite { sampler, ..cut });
    }
    let between = strip.sprite([14, 0], [1, 1]);
    draws.push_sprite(place([-2.0, -1.8], [1.2, 0.8], 0.0), between);
    // Texels 6 to 10 across, past the sheet's right edge.
    let tiled = Sprite {
        texture: Some(sheet.texture),
        rect: [Vec2::new(0.75, 0.0), Vec2::new(1.25, 1.0)],
        sampler: Sampler::LinearRepeat,
        ..Sprite::default()
    };
    draws.push_sprite(place([-0.4, -1.8], [1.2, 0.8], 0.0), tiled);
    // On the edge between texels 3 and 4.
    let line = Sprite {
        texture: Some(sheet.texture),
        rect: [Vec2::new(0.5, 0.0), Vec2::new(0.5, 1.0)],
        ..Sprite::default()
    };
    draws.push_sprite(place([0.8, -1.8], [0.4, 0.8], 0.0), line);
    // More frames than are in flight.
    for _ in 0..3 {
        let data = stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
    }
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    check(renderer, "sheets", WIDTH, HEIGHT);
}

/// The `meshes` scene and a band of a texel a pixel, in a view resized each frame.
///
/// The view is whole, then shut (only the clear color), then sizes where only one side changes at
/// a time. The 160 by 160 frame is the reference, and the same size again must match it. Pixels
/// that differ:
///
/// - the image left its first size: 15,217;
/// - the aspect ratio from the whole image: 8,917;
/// - the view at the image's corner: 22,662; past its place: 38,400;
/// - the image remade a frame late, or only for a new width: 8,523;
/// - shown a pixel off: the band's 3,200.
///
/// The fourth frame remakes the image the third may still use. Validation sees the image destroyed
/// only once the GPU is done.
fn views_match_their_reference() {
    const WIDTH: u32 = 320;
    const HEIGHT: u32 = 200;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        position: DVec3::new(1.0, 0.5, 0.0),
        projection: Projection::Orthographic {
            height: 4.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let transform = |scale, turn: f32, [x, y]: [f32; 2]| {
        Mat4::from_scale_rotation_translation(
            Vec3::splat(scale),
            Quat::from_rotation_z(math::to_radians(turn)),
            Vec3::new(x, y, 0.0),
        )
    };
    let flat = flat_shader(&mut stores.shaders);
    let colored = (stores.shaders)
        .add::<[f32; 7], ()>("vertex color", &shader("vertex_color.slang"), Blend::Opaque)
        .expect("a shader");
    let square = square(&mut stores.meshes);
    let corner = |[x, y, z]: [f32; 3], [r, g, b, a]: [f32; 4]| [x, y, z, r, g, b, a];
    let vertices = [
        corner([0.0, 0.5, 0.0], [1.0, 0.0, 0.0, 1.0]),
        corner([0.5, -0.5, 0.0], [0.0, 1.0, 0.0, 1.0]),
        corner([-0.5, -0.5, 0.0], [0.0, 0.0, 1.0, 1.0]),
    ];
    let triangle = (stores.meshes)
        .add("triangle", &vertices, &[0, 1, 2])
        .expect("a mesh");
    // Shifted a texel any way, each shows another color.
    let tile = [
        [255, 255, 255, 255],
        [255, 0, 0, 255],
        [0, 0, 255, 255],
        [0, 0, 0, 255],
    ];
    let tile = (stores.textures)
        .add("tile", [2, 2], tile.as_flattened(), Mipmaps::None)
        .expect("a texture");
    let mut draws = Draws::default();
    let blue = Vec4::new(0.2, 0.3, 0.8, 1.0);
    draws.push(square, flat, transform(2.5, 30.0, [0.5, 0.5]), blue);
    let orange = Vec4::new(0.9, 0.4, 0.1, 1.0);
    draws.push(square, flat, transform(0.8, 0.0, [3.2, 1.8]), orange);
    draws.push(triangle, colored, transform(2.0, 0.0, [1.0, 0.5]), ());
    // Along the last view's bottom, a texel a pixel, centers on centers.
    let band = Sprite {
        texture: Some(tile),
        rect: [Vec2::ZERO, Vec2::new(80.0, 10.0)],
        sampler: Sampler::NearestRepeat,
        ..Sprite::default()
    };
    let along = Mat4::from_translation(Vec3::new(1.0, -1.25, 0.0))
        * Mat4::from_scale(Vec3::new(4.0, 0.5, 1.0));
    draws.push_sprite(along, band);

    let view = |origin, size| Viewport { origin, size };
    let views = [
        view([0, 0], [WIDTH, HEIGHT]),
        view([100, 20], [0, 160]),
        view([40, 10], [160, 180]),
        view([100, 20], [160, 160]),
        view([100, 20], [200, 140]),
        view([100, 20], [200, 160]),
        view([100, 20], [160, 160]),
        view([100, 20], [160, 160]),
        view([100, 20], [160, 160]),
    ];
    let read_back = |renderer: &mut Renderer| {
        (renderer.read_back())
            .expect("the frame's pixels")
            .expect("a headless renderer's frame can be read back")
    };
    // Everything drawable first.
    settle(&mut renderer, &mut stores, views[0], viewpoint, &draws);
    let mut shown = None;
    for (frame, viewport) in views.into_iter().enumerate() {
        let data = stores.data(viewport, viewpoint, &draws);
        render_without_ui(&mut renderer, data);
        match frame {
            1 => {
                let pixels = read_back(&mut renderer);
                // `CLEAR`, encoded.
                let clear = [39, 48, 63, 255];
                for pixel in pixels.as_chunks::<4>().0 {
                    let close = pixel.iter().zip(clear).all(|(&a, b)| a.abs_diff(b) <= 1);
                    assert!(close, "a shut view left {pixel:?}, not the clear color");
                }
            }
            3 => {
                // The shut view's nothing, two frames later.
                assert_eq!(renderer.drawn(), DrawCounts::default());
                let pixels = read_back(&mut renderer);
                compare("views", WIDTH, HEIGHT, &pixels);
                shown = Some(pixels);
            }
            _ => {}
        }
    }
    // Two squares, a triangle and a sprite's quad.
    let drawn = DrawCounts {
        draws: 3,
        instances: 4,
        triangles: 7,
    };
    assert_eq!(renderer.drawn(), drawn);
    assert!(
        Some(read_back(&mut renderer)) == shown,
        "the view showed otherwise once it was 160 by 160 again and kept that size"
    );
    check(renderer, "views", WIDTH, HEIGHT);
}

/// Depth against its reference.
///
/// - Opaque squares cross, hide one drawn later, and stack in draw order at one z, like in 2D.
/// - An opaque square in front hides a sprite.
/// - Translucent sprites test depth without writing it.
///
/// The first frame's near square covers most of the view. Later frames clear their depth, so they
/// don't remember that square. Pixels that differ:
///
/// - if opaque squares don't write depth: 2,957;
/// - if sprites write it: 1,118;
/// - if sprites don't test it: 1,444.
fn depth_matches_its_reference() {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 4.0),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.5,
        },
        ..Viewpoint::default()
    };
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let placed = |size: f32, turn: f32, at: [f32; 3]| {
        Mat4::from_scale_rotation_translation(
            Vec3::splat(size),
            Quat::from_rotation_y(math::to_radians(turn)),
            Vec3::from(at),
        )
    };
    let color = |r, g, b| Vec4::new(r, g, b, 1.0);
    let translucent = |color: [f32; 4]| Sprite {
        color: Vec4::from(color),
        ..Sprite::default()
    };
    let scene = |occluded: bool| {
        let mut draws = Draws::default();
        if occluded {
            let gray = color(0.5, 0.5, 0.5);
            draws.push(square, flat, placed(3.0, 0.0, [0.0, 0.0, 2.0]), gray);
        }
        let crossing = [(0.0, color(0.8, 0.1, 0.1)), (60.0, color(0.1, 0.7, 0.1))];
        for (turn, color) in crossing {
            draws.push(square, flat, placed(1.4, turn, [-1.8, 0.8, 0.0]), color);
        }
        let blue = color(0.1, 0.2, 0.8);
        draws.push(square, flat, placed(1.0, 0.0, [1.4, 0.9, 1.0]), blue);
        let yellow = color(0.8, 0.7, 0.1);
        draws.push(square, flat, placed(1.6, 0.0, [1.9, 0.6, -1.0]), yellow);
        let white = color(0.9, 0.9, 0.9);
        draws.push(square, flat, placed(0.8, 0.0, [-0.3, 1.6, 0.0]), white);
        let purple = color(0.4, 0.1, 0.6);
        draws.push(square, flat, placed(0.8, 0.0, [0.1, 1.4, 0.0]), purple);
        let magenta = color(0.8, 0.1, 0.6);
        draws.push(square, flat, placed(1.0, 0.0, [-1.5, -1.2, 0.3]), magenta);
        let behind = translucent([1.0, 1.0, 1.0, 0.6]);
        draws.push_sprite(placed(2.0, 0.0, [-1.95, -1.55, -0.8]), behind);
        let nearer = translucent([0.1, 0.9, 0.9, 0.5]);
        draws.push_sprite(placed(1.2, 0.0, [1.2, -1.1, 0.5]), nearer);
        let farther = translucent([0.9, 0.5, 0.1, 0.5]);
        draws.push_sprite(placed(1.4, 0.0, [1.6, -0.8, -0.5]), farther);
        draws
    };
    for frame in 0..3 {
        let draws = scene(frame == 0);
        let data = stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
    }
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &scene(false),
    );
    check(renderer, "depth", WIDTH, HEIGHT);
}

/// Ten instances of a square with two levels of detail, against their reference.
///
/// Level 0 is the square's two triangles. Level 1 is another triangle, the square's lower left
/// half, whose error spans a pixel 6.4 from the camera. Near instances show whole squares, and far
/// ones halves. Picks read each instance's ID back.
///
/// - Five opaque, near and far mixed: drawn by level, in two draws, not four.
/// - Five blended, drawn in order: four draws.
/// - Counted: 6 draws, 10 instances, 15 triangles. All at level 0 would make 20 triangles, and all
///   at level 1 would make 10, in 2 draws each.
fn levels_of_detail_match_their_reference() {
    const WIDTH: u32 = 320;
    const HEIGHT: u32 = 200;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // 100 / distance pixels a unit.
    let viewpoint = Viewpoint {
        projection: Projection::Perspective {
            fov: FRAC_PI_2,
            near: 0.5,
        },
        ..Viewpoint::default()
    };
    let flat = |stores: &mut Stores, name, blend| {
        (stores.shaders)
            .add::<[f32; 3], Vec4>(name, &shader("flat_color.slang"), blend)
            .expect("a shader")
    };
    let opaque = flat(&mut stores, "flat color", Blend::Opaque);
    let blended = flat(&mut stores, "flat color blended", Blend::Alpha);
    let corners = [
        [-1.0, -1.0, 0.0],
        [1.0, -1.0, 0.0],
        [1.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0],
    ];
    // Level 1's half is neither of level 0's, so a wrong start shows.
    let indices = [0, 1, 2, 2, 3, 0, 3, 0, 1];
    let lods = Lods {
        levels: vec![
            Lod {
                start: 0,
                count: 6,
                error: 0.0,
            },
            Lod {
                start: 6,
                count: 3,
                error: 0.05,
            },
        ],
        center: Vec3::ZERO,
        radius: SQRT_2,
    };
    let square = (stores.meshes)
        .add_lods("square", &corners, &indices, lods)
        .expect("a mesh");
    // Center in pixels, distance, color, level. Level 1's error spans 0.05 * 100 / (distance -
    // 1.41) pixels: 1.6 at 4.5, 0.66 at 9.
    let blue = Vec4::new(0.1, 0.2, 0.8, 1.0);
    let orange = Vec4::new(0.9, 0.4, 0.1, 1.0);
    let green = Vec4::new(0.1, 0.7, 0.2, 1.0);
    let yellow = Vec4::new(0.8, 0.7, 0.1, 1.0);
    let violet = Vec4::new(0.6, 0.2, 0.9, 1.0);
    let see_through = |color: Vec4| Vec4::new(color.x, color.y, color.z, 0.6);
    let top = [
        ([30.0, 55.0], 4.5, orange, 0),
        ([95.0, 55.0], 9.0, green, 1),
        ([160.0, 55.0], 4.0, blue, 0),
        ([225.0, 55.0], 12.0, yellow, 1),
        ([290.0, 55.0], 10.0, violet, 1),
    ];
    let bottom = [
        ([30.0, 150.0], 9.0, see_through(violet), 1),
        ([95.0, 150.0], 4.5, see_through(orange), 0),
        ([160.0, 150.0], 4.0, see_through(green), 0),
        ([225.0, 150.0], 12.0, see_through(blue), 1),
        ([290.0, 150.0], 5.0, see_through(yellow), 0),
    ];
    let rows = [(opaque, top), (blended, bottom)];
    let instances = (rows.into_iter()).flat_map(|(shader, row)| row.map(|row| (shader, row)));
    let mut draws = Draws::default();
    let mut picks = Vec::new();
    // ID; pixels inside and outside level 1's triangle, 3 or more off level 0's diagonal at 12;
    // color; level.
    let mut shows = Vec::new();
    for (id, (shader, ([x, y], depth, color, level))) in (1..).zip(instances) {
        let at = Vec3::new(
            (x - 160.0) * depth / 100.0,
            (100.0 - y) * depth / 100.0,
            -depth,
        );
        let draw = MeshDraw::new(square, shader, color);
        draws.push_draw(Mat4::from_translation(at), &draw, id);
        let pixels = |[mesh_x, mesh_y]: [f32; 2]| {
            let at = [x + mesh_x * 100.0 / depth, y - mesh_y * 100.0 / depth];
            at.map(|side| side as u32)
        };
        let (inside, outside) = (pixels([-0.7, -0.2]), pixels([0.2, 0.7]));
        picks.push(PixelPick {
            tag: id,
            pixel: inside,
        });
        shows.push((id, inside, outside, color, level));
    }
    // Everything drawable first; then three frames, more than the first's picks need.
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    let drew = DrawCounts {
        draws: 6,
        instances: 10,
        triangles: 15,
    };
    for frame in 0..3 {
        let asked: &[PixelPick] = if frame == 0 { &picks } else { &[] };
        let data = RenderData {
            picks: asked,
            ..stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    assert_eq!(
        renderer.drawn(),
        drew,
        "the first frame's, as the third began"
    );
    let found: Vec<(u64, u64)> = shows.iter().map(|&(id, ..)| (id, id)).collect();
    assert_eq!(renderer.picked(), found, "each pick found its instance");

    let frame = frame_pixels(&mut renderer);
    shut_down(renderer);
    let pixel = |[x, y]: [u32; 2]| {
        let at = ((y * WIDTH + x) * 4) as usize;
        <[u8; 3]>::try_from(&frame[at..at + 3]).expect("a pixel")
    };
    let clear = pixel([2, 2]);
    for (id, inside, outside, color, level) in shows {
        // Blended over the clear color in linear space.
        let over = |channel: usize| color[channel] * color.w + CLEAR[channel] * (1.0 - color.w);
        let expected = [0, 1, 2].map(over).map(encoded);
        let shown = pixel(inside);
        let close = (shown.iter().zip(expected)).all(|(&got, want)| got.abs_diff(want) <= 3);
        assert!(close, "instance {id} shows {shown:?}, not {expected:?}");
        let other = pixel(outside);
        match level {
            0 => assert_eq!(other, shown, "instance {id}'s other half"),
            _ => assert_eq!(other, clear, "instance {id}'s other half"),
        }
    }
    compare("levels", WIDTH, HEIGHT, &frame);
}

/// A 64 MiB texture of one color, streamed over four frames, shows in every pixel once drawable.
///
/// So each part copied whole rows.
fn a_large_texture_draws_once_streamed(path: UploadPath) {
    const SIDE: u32 = 32;
    const TEXELS: u32 = 4096;
    // sRGB-encoded.
    const COLOR: [u8; 4] = [200, 80, 40, 255];
    let mut renderer = renderer_uploading(SIDE, SIDE, Some(path));
    let mut stores = Stores::default();
    // Positions, then texture coordinates.
    let textured = (stores.shaders)
        .add::<[f32; 5], Sampling>("textured", &shader("textured.slang"), Blend::Opaque)
        .expect("a shader");
    // The whole view, 2 units square.
    let corners = [
        [-1.0, -1.0, 0.0, 0.0, 1.0],
        [1.0, -1.0, 0.0, 1.0, 1.0],
        [1.0, 1.0, 0.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0, 0.0, 0.0],
    ];
    let square = (stores.meshes)
        .add("square", &corners, &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    let pixels = COLOR.repeat((TEXELS * TEXELS) as usize);
    let large = (stores.textures)
        .add("large", [TEXELS, TEXELS], &pixels, Mipmaps::None)
        .expect("a texture");
    let mut draws = Draws::default();
    let sampling = Sampling {
        texture: large,
        sampler: Sampler::NearestClamp.index(),
    };
    draws.push(square, textured, Mat4::IDENTITY, sampling);
    let viewpoint = Viewpoint::default();
    let data = stores.data(filling([SIDE, SIDE]), viewpoint, &draws);
    render_without_ui(&mut renderer, data);
    // Still streaming, with whatever else isn't drawable yet.
    let streaming = renderer.streaming();
    assert!(
        streaming.assets >= 1 && streaming.bytes < 64 << 20 && streaming.bytes >= 48 << 20,
        "a frame of the default budget copied: {streaming:?}"
    );
    settle(
        &mut renderer,
        &mut stores,
        filling([SIDE, SIDE]),
        viewpoint,
        &draws,
    );
    let pixels = frame_pixels(&mut renderer);
    shut_down(renderer);
    for pixel in pixels.as_chunks::<4>().0 {
        assert!(
            close(*pixel, COLOR),
            "read back {pixel:?}, expected {COLOR:?}"
        );
    }
}

/// What a pixel of [`large_assets_stream_over_frames_within_the_budget`] shows.
///
/// It shows the clear color while its mesh isn't drawable, the stand-in while its texture isn't,
/// then its own color.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shows {
    Clear,
    StandIn,
    Own,
}

/// Streams three assets at 64 KiB a frame, reading back a pixel of each every frame.
///
/// The assets are a texture of colors (256 KiB), a texture of data (96 KiB) and a mesh (324 KiB).
/// Each pixel shows, in order:
///
/// - colors: the clear color while its mesh isn't drawable, the stand-in's white, then its own;
/// - data: the clear color until its own. Its stand-in's zeros are transparent, and shaders
///   discard transparent texels, like text's does;
/// - the mesh: the clear color, then its own.
///
/// What's streaming counts down, and nothing undrawable is counted drawn.
fn large_assets_stream_over_frames_within_the_budget(path: UploadPath) {
    const SIDE: u32 = 64;
    const GRID: u32 = 96;
    // sRGB-encoded, and data.
    const COLORS: [[u8; 4]; 2] = [[200, 80, 40, 255], [40, 160, 220, 255]];
    let mut renderer = renderer_within(SIDE, SIDE, Some(path), SMALL_BUDGET);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    // Opaque, so data's zeros show black.
    let textured = (stores.shaders)
        .add::<[f32; 5], Sampling>("textured", &shader("textured.slang"), Blend::Opaque)
        .expect("a shader");
    let corners = [
        [-0.5, -0.5, 0.0, 0.0, 1.0],
        [0.5, -0.5, 0.0, 1.0, 1.0],
        [0.5, 0.5, 0.0, 1.0, 0.0],
        [-0.5, 0.5, 0.0, 0.0, 0.0],
    ];
    let square = (stores.meshes)
        .add("square", &corners, &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    let vertices: Vec<[f32; 3]> = (0..GRID * GRID)
        .map(|i| {
            let (x, y) = (i % GRID, i / GRID);
            let along = |at: u32| at as f32 / (GRID - 1) as f32 - 0.5;
            [along(x), along(y), 0.0]
        })
        .collect();
    let indices: Vec<u32> = (0..(GRID - 1) * (GRID - 1))
        .flat_map(|cell| {
            let (x, y) = (cell % (GRID - 1), cell / (GRID - 1));
            let at = |dx, dy| (y + dy) * GRID + x + dx;
            [at(0, 0), at(1, 0), at(1, 1), at(1, 1), at(0, 1), at(0, 0)]
        })
        .collect();
    let dense = (stores.meshes)
        .add("dense", &vertices, &indices)
        .expect("a mesh");
    let large = COLORS[0].repeat(256 * 256);
    let large = (stores.textures)
        .add("large", [256, 256], &large, Mipmaps::None)
        .expect("a texture");
    let field = COLORS[1].repeat(192 * 128);
    let field = (stores.textures)
        .add("field", [192, 128], &field, Texels::Data)
        .expect("a texture");
    let mesh_bytes = (vertices.len() * 12 + indices.len() * 4) as u64;
    let total = mesh_bytes + 256 * 256 * 4 + 192 * 128 * 4;
    let viewpoint = Viewpoint::default();
    let place = |[x, y]: [f32; 2], [width, height]: [f32; 2]| {
        Mat4::from_translation(Vec3::new(x, y, 0.0))
            * Mat4::from_scale(Vec3::new(width, height, 1.0))
    };
    let mut draws = Draws::default();
    let nearest = Sampler::NearestClamp.index();
    let sampling = |texture| Sampling {
        texture,
        sampler: nearest,
    };
    draws.push(
        square,
        textured,
        place([-0.5, 0.5], [1.0, 1.0]),
        sampling(large),
    );
    draws.push(
        square,
        textured,
        place([0.5, 0.5], [1.0, 1.0]),
        sampling(field),
    );
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    draws.push(dense, flat, place([0.0, -0.5], [2.0, 1.0]), gray);
    let mut shown: [Vec<Shows>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    let mut streaming = Vec::new();
    let mut instances = Vec::new();
    for _ in 0..200 {
        let data = stores.data(filling([SIDE, SIDE]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
        streaming.push(renderer.streaming());
        instances.push(renderer.drawn().instances);
        let frame = frame_pixels(&mut renderer);
        let zeros = [0, 0, 0, 0];
        // Alpha isn't read: where the zeros draw, alpha is the view pass's.
        let rgb = |pixel: [u8; 4]| [pixel[0], pixel[1], pixel[2], 255];
        let shows = |at: [u32; 2], own: [u8; 4], stand_in: [u8; 4]| {
            let pixel = rgb(pixel_at(&frame, SIDE, at));
            if close(pixel, CLEARED) {
                Shows::Clear
            } else if close(pixel, rgb(stand_in)) {
                Shows::StandIn
            } else if close(pixel, own) {
                Shows::Own
            } else {
                panic!("by {path}: {pixel:?} at {at:?} is none of the colors expected")
            }
        };
        let data = COLORS[1].map(|channel| encoded(f32::from(channel) / 255.0));
        shown[0].push(shows([16, 16], COLORS[0], [255; 4]));
        shown[1].push(shows([48, 16], rgb(data), zeros));
        shown[2].push(shows([32, 48], [188, 188, 188, 255], [255; 4]));
        if renderer.streaming().is_empty() {
            break;
        }
    }
    // What each frame drew comes back two frames later.
    for _ in 0..2 {
        let data = stores.data(filling([SIDE, SIDE]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
        instances.push(renderer.drawn().instances);
    }
    let instances = &instances[2..];
    shut_down(renderer);
    let frames = streaming.len();
    assert!(
        frames >= (total / SMALL_BUDGET) as usize && frames < 200,
        "by {path}: {frames} frames for {total} bytes"
    );
    // Each pixel shows its phases in order, and the texture shows the white stand-in for at least
    // a frame.
    for (i, shown) in shown.iter().enumerate() {
        let phases: Vec<Shows> = shown.chunk_by(|a, b| a == b).map(|run| run[0]).collect();
        let expected: &[Shows] = match (i, phases.first()) {
            (0, Some(Shows::Clear)) => &[Shows::Clear, Shows::StandIn, Shows::Own],
            (0, _) => &[Shows::StandIn, Shows::Own],
            _ => &[Shows::Clear, Shows::Own],
        };
        assert_eq!(phases, expected, "by {path}: pixel {i} showed {shown:?}");
    }
    assert!(
        shown[0].contains(&Shows::StandIn),
        "by {path}: the texture never showed its stand-in: {:?}",
        shown[0]
    );
    // Bytes left fall from under the total to 0.
    assert!(streaming[0].bytes < total, "by {path}: {:?}", streaming[0]);
    for pair in streaming.windows(2) {
        assert!(
            pair[1].bytes <= pair[0].bytes && pair[1].assets <= pair[0].assets,
            "by {path}: {pair:?}"
        );
    }
    let last = streaming.last().expect("a frame");
    assert_eq!((last.assets, last.bytes), (0, 0), "by {path}");
    // The dense mesh isn't counted until drawable.
    assert_eq!(*instances.last().expect("a frame"), 3, "by {path}");
    assert!(instances[0] < 3, "by {path}: {instances:?}");
}

/// Replaces a texture and a mesh with larger ones, streamed over frames.
///
/// Each frame draws the old asset, never the stand-in, until the new one is drawable. The new mesh
/// covers only the left half.
fn a_reload_draws_the_old_until_the_new_is_drawable(path: UploadPath) {
    const SIDE: u32 = 16;
    const GRID: u32 = 96;
    let mut renderer = renderer_within(SIDE, SIDE, Some(path), SMALL_BUDGET);
    let mut stores = Stores::default();
    let textured = (stores.shaders)
        .add::<[f32; 5], Sampling>("textured", &shader("textured.slang"), Blend::Opaque)
        .expect("a shader");
    // The whole view, 2 units square: positions, then texture coordinates.
    let whole = [
        [-1.0, -1.0, 0.0, 0.0, 1.0],
        [1.0, -1.0, 0.0, 1.0, 1.0],
        [1.0, 1.0, 0.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0, 0.0, 0.0],
    ];
    let square = (stores.meshes)
        .add("square", &whole, &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    let (red, green) = ([255, 0, 0, 255], [0, 255, 0, 255]);
    let texture = (stores.textures)
        .add("color", [2, 2], red.repeat(4), Mipmaps::None)
        .expect("a texture");
    let mut draws = Draws::default();
    let sampling = Sampling {
        texture,
        sampler: Sampler::NearestClamp.index(),
    };
    draws.push(square, textured, Mat4::IDENTITY, sampling);
    let viewpoint = Viewpoint::default();
    settle(
        &mut renderer,
        &mut stores,
        filling([SIDE, SIDE]),
        viewpoint,
        &draws,
    );
    let left_and_right = |renderer: &mut Renderer| {
        let frame = frame_pixels(renderer);
        [[SIDE / 4, SIDE / 2], [SIDE * 3 / 4, SIDE / 2]].map(|at| pixel_at(&frame, SIDE, at))
    };
    assert_eq!(left_and_right(&mut renderer), [red, red], "by {path}");
    // The left half.
    let vertices: Vec<[f32; 5]> = (0..GRID * GRID)
        .map(|i| {
            let (x, y) = (i % GRID, i / GRID);
            let along = |at: u32| at as f32 / (GRID - 1) as f32;
            [
                along(x) - 1.0,
                along(y) * 2.0 - 1.0,
                0.0,
                along(x),
                1.0 - along(y),
            ]
        })
        .collect();
    let indices: Vec<u32> = (0..(GRID - 1) * (GRID - 1))
        .flat_map(|cell| {
            let (x, y) = (cell % (GRID - 1), cell / (GRID - 1));
            let at = |dx, dy| (y + dy) * GRID + x + dx;
            [at(0, 0), at(1, 0), at(1, 1), at(1, 1), at(0, 1), at(0, 0)]
        })
        .collect();
    (stores.meshes)
        .replace("square", square, &vertices, &indices)
        .expect("the mesh replaced");
    (stores.textures)
        .replace(
            "color",
            texture,
            [256, 256],
            green.repeat(256 * 256),
            Mipmaps::None,
        )
        .expect("the texture replaced");
    let (mut texture_at, mut mesh_at) = (None, None);
    for frame in 0..200 {
        let data = stores.data(filling([SIDE, SIDE]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
        let [left, right] = left_and_right(&mut renderer);
        if left == green && texture_at.is_none() {
            texture_at = Some(frame);
        }
        if close(right, CLEARED) && mesh_at.is_none() {
            mesh_at = Some(frame);
        }
        let expected_left = if texture_at.is_some() { green } else { red };
        assert_eq!(left, expected_left, "by {path}, frame {frame}");
        let expected_right = if mesh_at.is_some() {
            CLEARED
        } else {
            expected_left
        };
        assert!(
            close(right, expected_right),
            "by {path}, frame {frame}: {right:?}"
        );
        if renderer.streaming().is_empty() {
            break;
        }
    }
    assert!(
        texture_at.is_some_and(|at| at >= 3) && mesh_at.is_some_and(|at| at >= 3),
        "by {path}: the texture showed at {texture_at:?} and the mesh at {mesh_at:?}"
    );
    assert_eq!(left_and_right(&mut renderer)[0], green, "by {path}");
    shut_down(renderer);
}

/// A BC7 block of one sRGB `color`, whose channels are all odd.
///
/// The block is mode 6, with both endpoints `color` (7 bits a channel plus a shared low bit) and
/// every index 0. Its bits, from the least:
///
/// - the mode, bit 6 set;
/// - each channel's two endpoints, RGBA;
/// - the shared bits;
/// - the indices.
fn bc7_block(color: [u8; 4]) -> [u8; 16] {
    assert!(color.iter().all(|channel| channel % 2 == 1), "{color:?}");
    let mut bits = 1u128 << 6;
    for (i, channel) in color.into_iter().enumerate() {
        let high = u128::from(channel >> 1);
        bits |= high << (7 + 14 * i) | high << (14 + 14 * i);
    }
    // Both endpoints' shared low bits.
    bits |= 0b11 << 63;
    bits.to_le_bytes()
}

/// BC7 textures sample as their blocks decode.
///
/// - One level of 13 by 5 texels, whose blocks cover its edges.
/// - A chain, sampled trilinearly at its third level.
/// - RGBA8 in place of the first texture, then BC7 in place of that.
fn bc7_textures_sample_as_their_blocks(path: UploadPath) {
    const SIDE: u32 = 16;
    const COLORS: [[u8; 4]; 4] = [
        [201, 81, 41, 255],
        [21, 161, 61, 255],
        [41, 91, 221, 255],
        [233, 211, 33, 255],
    ];
    let mut renderer = renderer_uploading(SIDE, SIDE, Some(path));
    let mut stores = Stores::default();
    let textured = (stores.shaders)
        .add::<[f32; 5], Sampling>("textured", &shader("textured.slang"), Blend::Opaque)
        .expect("a shader");
    // The whole view, 2 units square: positions, then texture coordinates.
    let corners = [
        [-1.0, -1.0, 0.0, 0.0, 1.0],
        [1.0, -1.0, 0.0, 1.0, 1.0],
        [1.0, 1.0, 0.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0, 0.0, 0.0],
    ];
    let square = (stores.meshes)
        .add("square", &corners, &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    let blocks = |count: usize, color| bc7_block(color).repeat(count);
    let one = Texels::Bc7 { mipmapped: false };
    let chain = Texels::Bc7 { mipmapped: true };
    // 4x2 blocks.
    let level = (stores.textures)
        .add("level", [13, 5], blocks(8, COLORS[0]), one)
        .expect("a texture");
    // 16x16 blocks, 8x8, 4x4, 2x2, then three of one; the first a color, the rest another.
    let rest = [64, 16, 4, 1, 1, 1]
        .map(|count| blocks(count, COLORS[2]))
        .concat();
    let levels = [blocks(256, COLORS[1]), rest].concat();
    let chained = (stores.textures)
        .add("chain", [64, 64], levels, chain)
        .expect("a texture");
    let viewpoint = Viewpoint::default();
    let mut frame = |stores: &mut Stores, texture, sampler, expected: [u8; 4], what: &str| {
        let mut draws = Draws::default();
        let sampling = Sampling { texture, sampler };
        draws.push(square, textured, Mat4::IDENTITY, sampling);
        settle(
            &mut renderer,
            stores,
            filling([SIDE, SIDE]),
            viewpoint,
            &draws,
        );
        let pixels = frame_pixels(&mut renderer);
        for pixel in pixels.as_chunks::<4>().0 {
            assert!(
                close(*pixel, expected),
                "{what}: read back {pixel:?}, expected {expected:?}"
            );
        }
    };
    let nearest = Sampler::NearestClamp.index();
    frame(&mut stores, level, nearest, COLORS[0], "a level");
    let trilinear = Wrap::Clamp.anisotropic();
    frame(
        &mut stores,
        chained,
        trilinear,
        COLORS[2],
        "a chain's third level",
    );
    let replaced =
        (stores.textures).replace("level", level, [2, 2], COLORS[3].repeat(4), Mipmaps::None);
    replaced.expect("RGBA8 in place of BC7");
    frame(
        &mut stores,
        level,
        nearest,
        COLORS[3],
        "RGBA8 in place of BC7",
    );
    let replaced = (stores.textures).replace(
        "level",
        level,
        [5, 5],
        [blocks(4, COLORS[1]), blocks(2, COLORS[1])].concat(),
        chain,
    );
    replaced.expect("BC7 in place of RGBA8");
    frame(
        &mut stores,
        level,
        nearest,
        COLORS[1],
        "BC7 in place of RGBA8",
    );
    shut_down(renderer);
}

/// A mesh and texture replaced while earlier frames may still draw them.
///
/// The new ones draw once they are there. Validation, including synchronization validation, sees
/// the old ones go only once the GPU is done.
fn replaced_meshes_and_textures_draw_once_they_are_there(path: UploadPath) {
    const SIZE: u32 = 16;
    let mut renderer = renderer_uploading(SIZE, SIZE, Some(path));
    let mut stores = Stores::default();
    // Positions, then texture coordinates.
    let textured = (stores.shaders)
        .add::<[f32; 5], Sampling>("textured", &shader("textured.slang"), Blend::Opaque)
        .expect("a shader");
    // The whole view, 2 units square.
    let whole = [
        [-1.0, -1.0, 0.0, 0.0, 1.0],
        [1.0, -1.0, 0.0, 1.0, 1.0],
        [1.0, 1.0, 0.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0, 0.0, 0.0],
    ];
    let indices = [0, 1, 2, 2, 3, 0];
    let square = (stores.meshes)
        .add("square", &whole, &indices)
        .expect("a mesh");
    let red = [255, 0, 0, 255].repeat(4);
    let texture = (stores.textures)
        .add("color", [2, 2], &red, Mipmaps::None)
        .expect("a texture");
    let mut draws = Draws::default();
    let sampling = Sampling {
        texture,
        sampler: Sampler::NearestClamp.index(),
    };
    draws.push(square, textured, Mat4::IDENTITY, sampling);
    let viewpoint = Viewpoint::default();
    let left_and_right = |renderer: &mut Renderer| {
        let pixels = (renderer.read_back())
            .expect("the frame's pixels")
            .expect("a headless renderer's frame can be read back");
        let at = |x: u32| {
            let at = ((SIZE / 2 * SIZE + x) * 4) as usize;
            <[u8; 4]>::try_from(&pixels[at..at + 4]).expect("a pixel")
        };
        [at(SIZE / 4), at(SIZE * 3 / 4)]
    };
    let (red, green) = ([255, 0, 0, 255], [0, 255, 0, 255]);
    for frame in 0..6 {
        if frame == 3 {
            let left_half = whole.map(|[x, y, z, u, v]| [x.min(0.0), y, z, u, v]);
            (stores.meshes)
                .replace("square", square, &left_half, &indices)
                .expect("the mesh replaced");
            let pixels = green.repeat(4 * 4);
            (stores.textures)
                .replace("color", texture, [4, 4], &pixels, Mipmaps::Averaged)
                .expect("the texture replaced");
        }
        let data = stores.data(filling([SIZE, SIZE]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
        // Reading back waits for the GPU, so no frame reads back just before the replacements.
        match frame {
            0 => {
                settle(
                    &mut renderer,
                    &mut stores,
                    filling([SIZE, SIZE]),
                    viewpoint,
                    &draws,
                );
                assert_eq!(left_and_right(&mut renderer), [red, red], "red");
            }
            3 | 5 => {
                settle(
                    &mut renderer,
                    &mut stores,
                    filling([SIZE, SIZE]),
                    viewpoint,
                    &draws,
                );
                let [left, right] = left_and_right(&mut renderer);
                assert_eq!(left, green, "green on the left");
                assert!(![red, green].contains(&right), "the clear color, {right:?}");
            }
            _ => {}
        }
    }
    shut_down(renderer);
}

/// A written texture reserved shows its stand-in until its first write, then its image: cleared to
/// transparent zeros, but where written.
///
/// Validation, synchronization included, sees the slot switch images between frames that may
/// still sample the stand-in.
fn a_reserved_written_texture_shows_its_stand_in_until_its_first_write() {
    const SIZE: u32 = 16;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let textured = (stores.shaders)
        .add::<[f32; 5], Sampling>("textured", &shader("textured.slang"), Blend::Opaque)
        .expect("a shader");
    let whole = [
        [-1.0, -1.0, 0.0, 0.0, 1.0],
        [1.0, -1.0, 0.0, 1.0, 1.0],
        [1.0, 1.0, 0.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0, 0.0, 0.0],
    ];
    let square = (stores.meshes)
        .add("square", &whole, &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    let page = (stores.textures)
        .reserve_written("page", [4, 4], Mipmaps::None)
        .expect("a texture");
    let mut draws = Draws::default();
    let sampling = Sampling {
        texture: page,
        sampler: Sampler::NearestClamp.index(),
    };
    draws.push(square, textured, Mat4::IDENTITY, sampling);
    let viewpoint = Viewpoint::default();
    let left_and_right = |renderer: &mut Renderer| {
        let pixels = (renderer.read_back())
            .expect("the frame's pixels")
            .expect("a headless renderer's frame can be read back");
        let at = |x: u32| {
            let at = ((SIZE / 2 * SIZE + x) * 4) as usize;
            <[u8; 4]>::try_from(&pixels[at..at + 4]).expect("a pixel")
        };
        [at(SIZE / 4), at(SIZE * 3 / 4)]
    };
    let (white, red) = ([255; 4], [255, 0, 0, 255]);
    for frame in 0..6 {
        if frame == 3 {
            stores
                .textures
                .write(page, [0, 0], [2, 4], &red.repeat(2 * 4));
        }
        let data = stores.data(filling([SIZE, SIZE]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
        if frame == 0 || frame == 3 || frame == 5 {
            settle(
                &mut renderer,
                &mut stores,
                filling([SIZE, SIZE]),
                viewpoint,
                &draws,
            );
            let [left, right] = left_and_right(&mut renderer);
            if frame == 0 {
                assert_eq!([left, right], [white; 2], "the stand-in");
            } else {
                assert_eq!(left, red, "written on the left, frame {frame}");
                // Transparent zeros, which draw nothing over the clear color.
                assert!(![red, white].contains(&right), "the clear color, {right:?}");
            }
        }
    }
    shut_down(renderer);
}

/// Removed assets draw nothing or their stand-in.
///
/// - A removed texture shows its stand-in. A removed mesh or shader draws nothing and counts no
///   draw.
/// - Removing again does nothing. An image or vertices for a removed asset are dropped.
/// - A texture removed while it streams shows the stand-in at once. A texture replaced while it
///   streams streams the replacement from the start.
fn removed_assets_draw_nothing_or_their_stand_in() {
    const SIDE: u32 = 64;
    let mut renderer = renderer_within(SIDE, SIDE, None, SMALL_BUDGET);
    let mut stores = Stores::default();
    let flat = |stores: &mut Stores, name| {
        (stores.shaders)
            .add::<[f32; 3], Vec4>(name, &shader("flat_color.slang"), Blend::Opaque)
            .expect("a shader")
    };
    let (flat_a, flat_b) = (flat(&mut stores, "flat a"), flat(&mut stores, "flat b"));
    let textured = (stores.shaders)
        .add::<[f32; 5], Sampling>("textured", &shader("textured.slang"), Blend::Opaque)
        .expect("a shader");
    let corners = [
        [-0.5, -0.5, 0.0, 0.0, 1.0],
        [0.5, -0.5, 0.0, 1.0, 1.0],
        [0.5, 0.5, 0.0, 1.0, 0.0],
        [-0.5, 0.5, 0.0, 0.0, 0.0],
    ];
    let indices = [0, 1, 2, 2, 3, 0];
    let textured_square = (stores.meshes)
        .add("textured square", &corners, &indices)
        .expect("a mesh");
    let (plain_a, plain_b) = (square(&mut stores.meshes), square(&mut stores.meshes));
    let red = [255, 0, 0, 255];
    let texture = (stores.textures)
        .add("red", [2, 2], red.repeat(4), Mipmaps::None)
        .expect("a texture");
    let viewpoint = Viewpoint::default();
    // A quadrant each, the last for a texture that streams.
    let place = |[x, y]: [f32; 2]| Mat4::from_translation(Vec3::new(x, y, 0.0));
    let sampling = |texture| Sampling {
        texture,
        sampler: Sampler::NearestClamp.index(),
    };
    let scene = |streamed: Option<Texture>| {
        let mut draws = Draws::default();
        draws.push(
            textured_square,
            textured,
            place([-0.5, 0.5]),
            sampling(texture),
        );
        let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
        draws.push(plain_a, flat_a, place([0.5, 0.5]), gray);
        draws.push(plain_b, flat_b, place([-0.5, -0.5]), gray);
        if let Some(streamed) = streamed {
            draws.push(
                textured_square,
                textured,
                place([0.5, -0.5]),
                sampling(streamed),
            );
        }
        draws
    };
    let pixels = [[16, 16], [48, 16], [16, 48], [48, 48]];
    let shown = |renderer: &mut Renderer| {
        let frame = frame_pixels(renderer);
        pixels.map(|at| pixel_at(&frame, SIDE, at))
    };
    // The gray, linear 0.5, encodes to 187.5, which drivers round either way.
    let shows = |renderer: &mut Renderer, colors: [[u8; 4]; 4], what: &str| {
        let shown = shown(renderer);
        let matched = (shown.iter().zip(colors)).all(|(&pixel, color)| close(pixel, color));
        assert!(matched, "{what}: {shown:?}, not {colors:?}");
    };
    let (white, gray) = ([255; 4], [188, 188, 188, 255]);
    let draws = scene(None);
    settle(
        &mut renderer,
        &mut stores,
        filling([SIDE, SIDE]),
        viewpoint,
        &draws,
    );
    shows(&mut renderer, [red, gray, gray, CLEARED], "drawn");
    let drawn = drawn_again(
        &mut renderer,
        &mut stores,
        filling([SIDE, SIDE]),
        viewpoint,
        &draws,
    );
    assert_eq!(drawn.instances, 3);

    stores.textures.remove(texture);
    stores.textures.remove(texture);
    render_without_ui(
        &mut renderer,
        stores.data(filling([SIDE, SIDE]), viewpoint, &draws),
    );
    let removed = [white, gray, gray, CLEARED];
    shows(&mut renderer, removed, "the texture removed");
    let drawn = drawn_again(
        &mut renderer,
        &mut stores,
        filling([SIDE, SIDE]),
        viewpoint,
        &draws,
    );
    assert_eq!(drawn.instances, 3);
    stores.meshes.remove(plain_a);
    stores.meshes.remove(plain_a);
    render_without_ui(
        &mut renderer,
        stores.data(filling([SIDE, SIDE]), viewpoint, &draws),
    );
    let removed = [white, CLEARED, gray, CLEARED];
    shows(&mut renderer, removed, "the mesh removed");
    let drawn = drawn_again(
        &mut renderer,
        &mut stores,
        filling([SIDE, SIDE]),
        viewpoint,
        &draws,
    );
    assert_eq!(drawn.instances, 2);
    stores.shaders.remove(flat_b);
    stores.shaders.remove(flat_b);
    render_without_ui(
        &mut renderer,
        stores.data(filling([SIDE, SIDE]), viewpoint, &draws),
    );
    let removed = [white, CLEARED, CLEARED, CLEARED];
    shows(&mut renderer, removed, "the shader removed");
    let drawn = drawn_again(
        &mut renderer,
        &mut stores,
        filling([SIDE, SIDE]),
        viewpoint,
        &draws,
    );
    assert_eq!(drawn.instances, 1);
    // An image and vertices for what's removed change nothing.
    (stores.textures)
        .replace("red", texture, [2, 2], red.repeat(4), Mipmaps::None)
        .expect("checked, then dropped");
    let quarter = corners.map(|[x, y, z, ..]| [x / 2.0, y / 2.0, z]);
    (stores.meshes)
        .replace("plain a", plain_a, &quarter, &indices)
        .expect("checked, then dropped");
    settle(
        &mut renderer,
        &mut stores,
        filling([SIDE, SIDE]),
        viewpoint,
        &draws,
    );
    shows(&mut renderer, removed, "dropped");

    // Removed after a frame streams part of it.
    let green = [0, 255, 0, 255];
    let streamed = (stores.textures)
        .add(
            "streamed",
            [256, 256],
            green.repeat(256 * 256),
            Mipmaps::None,
        )
        .expect("a texture");
    let draws = scene(Some(streamed));
    render_without_ui(
        &mut renderer,
        stores.data(filling([SIDE, SIDE]), viewpoint, &draws),
    );
    assert_eq!(renderer.streaming().assets, 1);
    assert_eq!(
        shown(&mut renderer)[3],
        white,
        "the stand-in while it streams"
    );
    stores.textures.remove(streamed);
    render_without_ui(
        &mut renderer,
        stores.data(filling([SIDE, SIDE]), viewpoint, &draws),
    );
    assert!(
        renderer.streaming().is_empty(),
        "{:?}",
        renderer.streaming()
    );
    for _ in 0..3 {
        render_without_ui(
            &mut renderer,
            stores.data(filling([SIDE, SIDE]), viewpoint, &draws),
        );
        assert_eq!(shown(&mut renderer)[3], white, "removed while it streamed");
    }

    // Replaced after a frame streams part of it.
    let blue = [0, 0, 255, 255];
    let replaced = (stores.textures)
        .add(
            "replaced",
            [256, 256],
            green.repeat(256 * 256),
            Mipmaps::None,
        )
        .expect("a texture");
    let draws = scene(Some(replaced));
    render_without_ui(
        &mut renderer,
        stores.data(filling([SIDE, SIDE]), viewpoint, &draws),
    );
    let before = renderer.streaming();
    assert!(
        before.assets == 1 && before.bytes < 256 * 256 * 4,
        "{before:?}"
    );
    (stores.textures)
        .replace(
            "replaced",
            replaced,
            [256, 256],
            blue.repeat(256 * 256),
            Mipmaps::None,
        )
        .expect("the texture replaced");
    render_without_ui(
        &mut renderer,
        stores.data(filling([SIDE, SIDE]), viewpoint, &draws),
    );
    let after = renderer.streaming();
    assert!(
        after.assets == 1
            && after.bytes < 256 * 256 * 4
            && after.bytes >= 256 * 256 * 4 - SMALL_BUDGET,
        "the replacement alone, a part in: {after:?}"
    );
    assert_eq!(
        shown(&mut renderer)[3],
        white,
        "the stand-in until the replacement"
    );
    settle(
        &mut renderer,
        &mut stores,
        filling([SIDE, SIDE]),
        viewpoint,
        &draws,
    );
    assert_eq!(shown(&mut renderer)[3], blue, "the replacement");
    shut_down(renderer);
}

/// The sides of [`misfit_draws`]' frames.
const MISFIT_SIDE: u32 = 64;

/// What `renderer` shows of a gray square at the top left and of a draw at the top right that
/// `put` puts there, as `stores` add them.
///
/// `put` takes the draw's transform. The square is `square` drawn with `flat`.
fn misfit_draws(
    renderer: &mut Renderer,
    stores: &mut Stores,
    (square, flat): (Mesh<[f32; 3]>, Shader<[f32; 3], Vec4>),
    put: impl FnOnce(&mut Stores, &mut Draws, Mat4),
) -> [[u8; 4]; 2] {
    let place = |x: f32| Mat4::from_translation(Vec3::new(x, 0.5, 0.0));
    let mut draws = Draws::default();
    draws.draw_scene();
    draws.push(square, flat, place(-0.5), Vec4::new(0.5, 0.5, 0.5, 1.0));
    put(stores, &mut draws, place(0.5));
    let viewport = filling([MISFIT_SIDE; 2]);
    settle(renderer, stores, viewport, Viewpoint::default(), &draws);
    let frame = frame_pixels(renderer);
    [[16, 16], [48, 16]].map(|at| pixel_at(&frame, MISFIT_SIDE, at))
}

/// A frame's draw of parts this renderer doesn't hold, or that don't fit each other, draws nothing.
///
/// Each is what a world's text could hold: a mesh or shader past those handed out, a mesh of
/// another vertex type than its shader's, or parameters of another size than its shader takes. A
/// square beside it draws as ever. That square is a mesh of its own, because a run that doesn't fit
/// leaves out each of its draws.
fn frame_draws_that_dont_fit_draw_nothing() {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let (square, other) = (square(&mut stores.meshes), square(&mut stores.meshes));
    let wide = (stores.meshes)
        .add("wide square", &[[0.0f32; 5]; 4], &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    let red = MeshDraw::new(other, flat, Vec4::new(1.0, 0.0, 0.0, 1.0));
    let (mesh, shader, opaque, culls, params) = red.parts();
    let (past, wide) = (4_000_000_000, wide.index());
    let cases = [
        ("a mesh past the meshes", past, shader, params),
        ("a shader past the shaders", mesh, past, params),
        ("a mesh of another vertex type", wide, shader, params),
        ("parameters of another size", mesh, shader, &params[..4]),
    ];
    for (what, mesh, shader, params) in cases {
        let draw = MeshDraw::from_parts(mesh, shader, opaque, culls, params).expect("parts");
        let put = |_: &mut Stores, draws: &mut Draws, at| draws.push_draw(at, &draw, 1);
        let shown = misfit_draws(&mut renderer, &mut stores, (square, flat), put);
        let gray = [188, 188, 188, 255];
        assert!(
            close(shown[0], gray) && close(shown[1], CLEARED),
            "{what}: {shown:?}"
        );
    }
    shut_down(renderer);
}

/// A scene's instance whose parts don't fit each other draws nothing.
///
/// One is a mesh of another vertex type than its shader's. The other names a shader taking more
/// parameters than an instance holds ([`MeshDraw::MAX_PARAMS`]). A square beside it draws as ever.
fn scene_instances_that_dont_fit_draw_nothing() {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let wide = (stores.meshes)
        .add("wide square", &[[0.0f32; 5]; 4], &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    let red = MeshDraw::new(square, flat, Vec4::new(1.0, 0.0, 0.0, 1.0));
    let (_, flat_index, opaque, culls, params) = red.parts();
    (stores.shaders)
        .add::<[f32; 3], [Vec4; 5]>("wide params", &shader("wide_params.slang"), Blend::Opaque)
        .expect("a shader");
    // The last added, which no `MeshDraw` can hold.
    let wide_params = stores.shaders.count() - 1;
    let cases = [
        ("a mesh of another vertex type", wide.index(), flat_index),
        ("a shader of wide parameters", square.index(), wide_params),
    ];
    for (what, mesh, shader) in cases {
        let draw = MeshDraw::from_parts(mesh, shader, opaque, culls, params).expect("parts");
        let put = |stores: &mut Stores, _: &mut Draws, at| {
            stores.scene.clear();
            stores.scene.set(0, at, &draw, 1);
        };
        let shown = misfit_draws(&mut renderer, &mut stores, (square, flat), put);
        let gray = [188, 188, 188, 255];
        assert!(
            close(shown[0], gray) && close(shown[1], CLEARED),
            "{what}: {shown:?}"
        );
    }
    shut_down(renderer);
}

/// A game's draw whose parameters name a texture and a sampler past the bindless set samples the
/// white texture through `LinearClamp`, slot 0 of each.
///
/// It's what a world's text could hold: [`MeshDraw::check`] passes it, because a game's shader's
/// parameters are its own. The engine bounds the shader's indices into the set, where a read past
/// it could lose the device. The draws are through a shader of unsigned indices and one of signed,
/// where `u32::MAX` is -1. Sampler 10 is one past the comparison sampler. A square beside each
/// draws as ever.
fn indices_past_the_bindless_set_read_its_first_slot() {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let corners = [
        [-0.5, -0.5, 0.0, 0.0, 1.0],
        [0.5, -0.5, 0.0, 1.0, 1.0],
        [0.5, 0.5, 0.0, 1.0, 0.0],
        [-0.5, 0.5, 0.0, 0.0, 0.0],
    ];
    let textured_square = (stores.meshes)
        .add("textured square", &corners, &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    for file in ["textured.slang", "signed_indices.slang"] {
        let textured = (stores.shaders)
            .add::<[f32; 5], [u32; 2]>(file, &shader(file), Blend::Opaque)
            .expect("a shader");
        for (texture, sampler) in [(u32::MAX, 10), (65_536, u32::MAX)] {
            let draw = MeshDraw::new(textured_square, textured, [texture, sampler]);
            draw.check(&stores.shaders, 0).expect("a game's draw");
            let put = |_: &mut Stores, draws: &mut Draws, at| draws.push_draw(at, &draw, 1);
            let shown = misfit_draws(&mut renderer, &mut stores, (square, flat), put);
            let (gray, white) = ([188, 188, 188, 255], [255; 4]);
            assert!(
                close(shown[0], gray) && close(shown[1], white),
                "{file}, texture {texture} and sampler {sampler}: {shown:?}"
            );
        }
    }
    shut_down(renderer);
}

/// Models with materials against their reference.
///
/// - Squares wound like glTF's fronts: facing the camera, turned away, mirrored (so clockwise),
///   both, and double-sided. Each is culled or drawn as its facing and sides say.
/// - A masked square, mirrored, drawn after the mirrored ones on another pipeline that keeps their
///   faces.
/// - A blended square over an opaque one.
/// - Corner colors multiplied by the material's.
///
/// Each run of one mesh and shader drawing the same faces is one draw.
fn models_match_their_reference() {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 4.0),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.5,
        },
        ..Viewpoint::default()
    };
    // Like `model_square`, with `colors` counterclockwise from its bottom left.
    let mut square = |name, colors: [Vec4; 4]| {
        let corner = |[x, y]: [f32; 2], uv: [f32; 2], color| ModelVertex {
            position: Vec3::new(x, y, 0.0),
            uv: Vec2::from(uv),
            color,
            normal: Vec3::Z,
            tangent: Vec4::X,
        };
        let corners = [
            corner([-0.5, -0.5], [0.0, 1.0], colors[0]),
            corner([0.5, -0.5], [1.0, 1.0], colors[1]),
            corner([0.5, 0.5], [1.0, 0.0], colors[2]),
            corner([-0.5, 0.5], [0.0, 0.0], colors[3]),
        ];
        add_model(&mut stores.meshes, name, &corners, &[0, 1, 2, 2, 3, 0])
    };
    let plain = square("square", [Vec4::ONE; 4]);
    let (red_corner, green_corner) = (Vec4::new(1.0, 0.0, 0.0, 1.0), Vec4::new(0.0, 1.0, 0.0, 1.0));
    let blue_corner = Vec4::new(0.0, 0.0, 1.0, 1.0);
    let corners = [red_corner, green_corner, blue_corner, Vec4::ONE];
    let colored = square("colored square", corners);
    // The left column at least half opaque, the right less.
    let cutout = [
        [255, 64, 64, 255],
        [64, 255, 64, 40],
        [64, 64, 255, 200],
        [255, 255, 64, 100],
    ];
    let cutout = (stores.textures)
        .add("cutout", [2, 2], cutout.as_flattened(), Mipmaps::None)
        .expect("a texture");
    let material = |color: [f32; 4], alpha, double_sided| Material {
        base_color: Vec4::from(color),
        alpha,
        double_sided,
        ..Material::default()
    };
    let placed = |[x, y, z]: [f32; 3], turned: bool, mirrored: bool| {
        let turn = if turned { PI } else { 0.0 };
        let scale = Vec3::new(if mirrored { -0.9 } else { 0.9 }, 0.9, 0.9);
        Mat4::from_translation(Vec3::new(x, y, z))
            * Mat4::from_scale(scale)
            * Mat4::from_rotation_y(turn)
    };
    let opaque = |color, double_sided| material(color, AlphaMode::Opaque, double_sided);
    let red = opaque([0.8, 0.1, 0.1, 1.0], false);
    let green = opaque([0.1, 0.7, 0.1, 1.0], false);
    let blue = opaque([0.1, 0.2, 0.8, 1.0], false);
    let yellow = opaque([0.8, 0.7, 0.1, 1.0], false);
    let white = opaque([0.9, 0.9, 0.9, 1.0], true);
    let cyan = opaque([0.1, 0.7, 0.8, 1.0], false);
    let masked = Material {
        base_color_texture: Sampled {
            texture: cutout,
            nearest: true,
            wrap: Wrap::Clamp,
        },
        ..material([1.0; 4], AlphaMode::Mask { cutoff: 0.5 }, false)
    };
    let blended = material([0.9, 0.1, 0.8, 0.5], AlphaMode::Blend, false);
    let tinted = opaque([1.0, 0.5, 1.0, 1.0], false);
    let (materials, shaders) = (&mut stores.materials, &mut stores.shaders);
    let mut draw = |mesh, material: &Material| {
        let material = materials.add(material);
        MeshDraw::with_material(mesh, material, materials, shaders)
    };
    let scene = [
        (draw(plain, &red), placed([-2.0, 0.9, 0.0], false, false)),
        (draw(plain, &green), placed([-1.0, 0.9, 0.0], true, false)),
        (draw(plain, &blue), placed([0.0, 0.9, 0.0], false, true)),
        (draw(plain, &yellow), placed([1.0, 0.9, 0.0], true, true)),
        (draw(plain, &masked), placed([-1.6, -0.9, 0.0], false, true)),
        (draw(plain, &white), placed([2.0, 0.9, 0.0], true, false)),
        (draw(plain, &cyan), placed([0.0, -0.9, -0.2], false, false)),
        (
            draw(plain, &blended),
            placed([0.3, -0.7, 0.2], false, false),
        ),
        (
            draw(colored, &tinted),
            placed([1.6, -0.9, 0.0], false, false),
        ),
    ];
    let mut draws = Draws::default();
    for (draw, transform) in &scene {
        draws.push_draw(*transform, draw, 0);
    }
    for _ in 0..2 {
        let data = stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
    }
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    // The two turned away single-sided squares, cut into meshlets, are culled by their cones.
    let turned_away = if CUT_MESHLETS.load(Ordering::Relaxed) {
        4
    } else {
        0
    };
    let drawn = DrawCounts {
        draws: 7,
        instances: 9,
        triangles: 18 - turned_away,
    };
    let viewport = filling([WIDTH, HEIGHT]);
    // Counted past the frame they became drawable in, because that frame drew meshlets by their
    // indices.
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let drew = drawn_again(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    assert_eq!(drew, drawn);
    check(renderer, "models", WIDTH, HEIGHT);
}

/// Tinted plates of white materials over a white floor, against their reference.
///
/// The scene holds some plates, and the others are pushed. A light points down 2 for each 1 along
/// +X, so it shadows the plates a unit along +X.
///
/// - At X -2, opaque: untinted, red and green.
/// - At X 1: masked blue; masked at a quarter alpha, below its cutoff, so neither it nor its shadow
///   shows; and blended yellow at half alpha.
fn tinted_models_match_their_reference() {
    const SIZE: u32 = 128;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let white = Material {
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let materials = [
        white,
        Material {
            alpha: AlphaMode::Mask { cutoff: 0.5 },
            ..white
        },
        Material {
            alpha: AlphaMode::Blend,
            ..white
        },
    ];
    let [opaque, masked, blended] = materials.map(|material| {
        let material = stores.materials.add(&material);
        MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
    });
    let tint = |draw: &MeshDraw, [r, g, b, a]: [f32; 4]| {
        draw.tinted(Vec4::new(r, g, b, a), &stores.shaders)
    };
    let plate = |x: f32, z: f32| facing_up(1.0, Vec3::new(x, 2.0, z));
    let held = [
        (opaque, plate(-2.0, -2.5)),
        (tint(&opaque, [1.0, 0.2, 0.2, 1.0]), plate(-2.0, 0.0)),
        (tint(&masked, [1.0, 1.0, 1.0, 0.25]), plate(1.0, 0.0)),
    ];
    let pushed = [
        (opaque, facing_up(20.0, Vec3::ZERO)),
        (tint(&opaque, [0.2, 1.0, 0.2, 1.0]), plate(-2.0, 2.5)),
        (tint(&masked, [0.2, 0.2, 1.0, 1.0]), plate(1.0, -2.5)),
        (tint(&blended, [1.0, 1.0, 0.2, 0.5]), plate(1.0, 2.5)),
    ];
    let mut draws = Draws::default();
    draws.draw_scene();
    for (slot, (draw, at)) in (0..).zip(held) {
        stores.scene.set(slot, at, &draw, u64::from(slot) + 1);
    }
    for (draw, at) in pushed {
        draws.push_draw(at, &draw, 0);
    }
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 8.0, 21.0);
    let viewport = filling([SIZE, SIZE]);
    stores.lights = vec![sun(Vec3::new(1.0, -2.0, 0.0), Some(100.0))];
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let frame = frame_pixels(&mut renderer);
    // The pixel at `x`, `z` from the origin, the view's center.
    let at = |x: f32, z: f32| {
        let pixel = [(64.0 + 16.0 * x) as u32, (64.0 + 16.0 * z) as u32];
        pixel_at(&frame, SIZE, pixel)
    };
    let (plain, red, green) = (at(-2.0, -2.5), at(-2.0, 0.0), at(-2.0, 2.5));
    assert!(plain[0] > 100 && plain[0] == plain[1], "untinted {plain:?}");
    assert!(red[0] > 100 && red[1] < red[0] / 2, "red {red:?}");
    assert!(green[1] > 100 && green[0] < green[1] / 2, "green {green:?}");
    let blue = at(1.0, -2.5);
    assert!(blue[2] > 100 && blue[0] < blue[2] / 2, "blue {blue:?}");
    // The faded masked plate shows the floor unshadowed, like the floor farther along +X.
    let floor = at(3.0, 0.0);
    assert!(close(at(1.0, 0.0), floor), "the faded plate");
    assert!(close(at(2.0, 0.0), floor), "the faded plate's shadow");
    check(renderer, "tinted models", SIZE, SIZE);
}

/// Unlit white squares, tinted or not, show their tints when drawn and when traced.
///
/// The squares are held by the scene or pushed, under no light or sky. A masked square tinted below
/// its cutoff shows what's behind it. Through ray queries, they are traced only on a GPU with them.
fn path_traced_tints_show_as_the_rasters() {
    const SIZE: u32 = 64;
    let tracing = tracing_renderer(SIZE, SIZE);
    let traces = tracing.is_some();
    let mut renderer = tracing.unwrap_or_else(|| renderer(SIZE, SIZE));
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let unlit = Material {
        unlit: true,
        ..Material::default()
    };
    let materials = [
        unlit,
        Material {
            alpha: AlphaMode::Mask { cutoff: 0.5 },
            ..unlit
        },
    ];
    let [opaque, masked] = materials.map(|material| {
        let material = stores.materials.add(&material);
        MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
    });
    let tints = [
        Vec4::new(0.5, 0.25, 1.0, 1.0),
        Vec4::new(1.0, 1.0, 1.0, 0.25),
        Vec4::new(0.25, 1.0, 0.5, 1.0),
        Vec4::new(0.5, 0.5, 0.25, 1.0),
    ];
    let tinted = |draw: &MeshDraw, tint| draw.tinted(tint, &stores.shaders);
    // 16 pixels a unit: the scene's at Z -1, the pushed at Z 1, X -1, 0 and 1 in turn.
    let up = |x: f32, z: f32| facing_up(1.0, Vec3::new(x, 0.0, z));
    let held = [
        (opaque, up(-1.0, -1.0)),
        (tinted(&opaque, tints[0]), up(0.0, -1.0)),
        (tinted(&masked, tints[1]), up(1.0, -1.0)),
    ];
    let pushed = [
        (tinted(&opaque, tints[2]), up(-1.0, 1.0)),
        (tinted(&masked, tints[3]), up(0.0, 1.0)),
    ];
    let mut draws = Draws::default();
    draws.draw_scene();
    for (slot, (draw, at)) in (0..).zip(held) {
        stores.scene.set(slot, at, &draw, u64::from(slot) + 1);
    }
    for (draw, at) in pushed {
        draws.push_draw(at, &draw, 0);
    }
    let viewpoint = looking_down(Vec3::new(0.0, 2.0, 0.0), 4.0, 4.0);
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut frames = vec![(frame_pixels(&mut renderer), "raster")];
    if traces {
        let traced = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 4);
        frames.push((traced, "traced"));
    }
    let centers = [[16, 16], [32, 16], [48, 16], [16, 48], [32, 48], [48, 48]];
    for (frame, what) in &frames {
        let [plain, a, faded, b, c, empty] =
            centers.map(|center| linear_mean(frame, SIZE, center, 4));
        let expected = [
            (plain, Vec3::ONE),
            (a, tints[0].truncate()),
            (b, tints[2].truncate()),
            (c, tints[3].truncate()),
            (faded, empty),
        ];
        for (i, (shown, expected)) in expected.into_iter().enumerate() {
            assert!(
                (shown - expected).abs().max_element() < 0.02,
                "{what}: square {i} shows {shown}, not {expected}"
            );
        }
    }
    shut_down(renderer);
}

/// Black squares with an emissive show it, added to their materials' emission, when drawn and
/// when traced.
///
/// The squares are held by the scene or pushed. A sun shines up at their backs, and there's no sky,
/// so only emission shows: with no light at all, surfaces show their base colors. Two emissives on
/// one draw add. A blended square shows its emissive too; the path tracer traces only
/// opaque and masked draws. Through ray queries, they are traced only on a GPU with them.
fn emissive_draws_add_to_their_emission_when_drawn_and_traced() {
    const SIZE: u32 = 64;
    let tracing = tracing_renderer(SIZE, SIZE);
    let traces = tracing.is_some();
    let mut renderer = tracing.unwrap_or_else(|| renderer(SIZE, SIZE));
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let black = Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let glowing = Material {
        emissive: Vec3::new(0.25, 0.0, 0.0),
        ..black
    };
    let blended = Material {
        alpha: AlphaMode::Blend,
        ..black
    };
    let [black, glowing, blended] = [black, glowing, blended].map(|material| {
        let material = stores.materials.add(&material);
        MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
    });
    let emissives = [
        Vec3::new(0.5, 0.25, 0.75),
        Vec3::new(0.0, 0.5, 0.25),
        Vec3::new(0.25, 0.25, 0.0),
        Vec3::new(0.75, 0.0, 0.5),
    ];
    let emitting = |draw: &MeshDraw, emissive| draw.emitting(emissive, &stores.shaders);
    // 16 pixels a unit: the scene's at Z -1, the pushed at Z 1, X -1, 0 and 1 in turn.
    let up = |x: f32, z: f32| facing_up(1.0, Vec3::new(x, 0.0, z));
    let held = [
        (black, up(-1.0, -1.0)),
        (emitting(&black, emissives[0]), up(0.0, -1.0)),
        (emitting(&glowing, emissives[1]), up(1.0, -1.0)),
    ];
    let twice = emitting(&emitting(&black, emissives[2]), emissives[2]);
    let pushed = [
        (twice, up(-1.0, 1.0)),
        (emitting(&blended, emissives[3]), up(0.0, 1.0)),
    ];
    let mut draws = Draws::default();
    draws.draw_scene();
    for (slot, (draw, at)) in (0..).zip(held) {
        stores.scene.set(slot, at, &draw, u64::from(slot) + 1);
    }
    for (draw, at) in pushed {
        draws.push_draw(at, &draw, 0);
    }
    let viewpoint = looking_down(Vec3::new(0.0, 2.0, 0.0), 4.0, 4.0);
    let viewport = filling([SIZE, SIZE]);
    stores.lights = vec![sun(Vec3::Y, None)];
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut frames = vec![(frame_pixels(&mut renderer), "raster")];
    if traces {
        let traced = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 4);
        frames.push((traced, "traced"));
    }
    let centers = [[16, 16], [32, 16], [48, 16], [16, 48], [32, 48]];
    for (frame, what) in &frames {
        let [plain, a, b, c, d] = centers.map(|center| linear_mean(frame, SIZE, center, 4));
        let mut expected = vec![
            (plain, Vec3::ZERO),
            (a, emissives[0]),
            (b, emissives[1] + Vec3::new(0.25, 0.0, 0.0)),
            (c, emissives[2] * 2.0),
        ];
        if *what == "raster" {
            expected.push((d, emissives[3]));
        }
        for (i, (shown, expected)) in expected.into_iter().enumerate() {
            assert!(
                (shown - expected).abs().max_element() < 0.02,
                "{what}: square {i} shows {shown}, not {expected}"
            );
        }
    }
    shut_down(renderer);
}

/// A skinned strip of two joints, at its foot and middle, against its reference.
///
/// Copies of the strip show its top turned, slid, and, given no skin this frame, straight up as
/// bound. Each copy is its own mesh, posed apart, like each skinned model's instance is.
fn skinned_meshes_move_with_their_joints() {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 128;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 4.0,
            near: 0.1,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    // Joint 0 moves the lowest two rows, each joint moves the middle one by half, and joint 1 moves
    // the rest.
    let rows = [-1.0, -0.5, 0.0, 0.5, 1.0];
    let mut vertices = Vec::new();
    let mut skin = Vec::new();
    for (row, y) in rows.into_iter().enumerate() {
        let weights = match row {
            0 | 1 => [1.0, 0.0, 0.0, 0.0],
            2 => [0.5, 0.5, 0.0, 0.0],
            _ => [0.0, 1.0, 0.0, 0.0],
        };
        for x in [-0.25, 0.25] {
            vertices.push(ModelVertex {
                position: Vec3::new(x, y, 0.0),
                uv: Vec2::ZERO,
                color: Vec4::ONE,
                normal: Vec3::Z,
                tangent: Vec4::X,
            });
            skin.push(SkinVertex::new([0, 1, 0, 0], weights));
        }
    }
    let indices: Vec<u32> = (0..4)
        .flat_map(|row| {
            let at = 2 * row;
            [at, at + 1, at + 3, at + 3, at + 2, at]
        })
        .collect();
    let reach = [Vec3::new(-1.5, -1.5, -0.5), Vec3::new(1.5, 1.5, 0.5)];
    let strip = ModelMesh::pack_skinned("strip", &vertices, indices, Vec::new(), skin, reach)
        .expect("a mesh");
    let copies = ["bent strip", "slid strip", "straight strip"]
        .map(|name| stores.meshes.add_model(name, &strip).expect("a mesh"));
    let material = Material {
        base_color: Vec4::new(0.9, 0.5, 0.1, 1.0),
        unlit: true,
        double_sided: true,
        ..Material::default()
    };
    let material = stores.materials.add(&material);
    let (materials, shaders) = (&mut stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    for (copy, x) in copies.into_iter().zip([-1.6, 0.0, 1.6]) {
        let draw = MeshDraw::with_material(copy, material, materials, shaders);
        draws.push_draw(Mat4::from_translation(Vec3::new(x, 0.0, 0.0)), &draw, 0);
    }
    // About the strip's middle, where joint 1 was bound.
    let bent = Mat4::from_rotation_z(PI / 4.0);
    let slid = Mat4::from_translation(Vec3::new(0.5, 0.0, 0.0));
    draws.skin(copies[0], [Mat4::IDENTITY, bent]);
    draws.skin(copies[1], [Mat4::IDENTITY, slid]);
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    render_without_ui(
        &mut renderer,
        stores.data(filling([WIDTH, HEIGHT]), viewpoint, &draws),
    );
    check(renderer, "skinned", WIDTH, HEIGHT);
}

/// Particles between squares against their reference.
///
/// - a fountain blended by alpha;
/// - a fire adding light past 1 against drag;
/// - a burst of spinning sparks of a texture's cells.
///
/// The second frame's births lie along the fountain's move. The first frame's births are carried on
/// only by their ages. A third frame at the same time without births, like a paused world's, draws
/// the same.
fn particles_match_their_reference() {
    const WIDTH: u32 = 160;
    const HEIGHT: u32 = 96;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Perspective {
            fov: 1.0,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    let at = |x: f32, y: f32| Mat4::from_translation(Vec3::new(x, y, 0.0));
    let mut squares = Draws::default();
    let back =
        Mat4::from_translation(Vec3::new(0.0, 0.0, -1.0)) * Mat4::from_scale(Vec3::splat(8.0));
    squares.push(square, flat, back, Vec4::new(0.08, 0.08, 0.1, 1.0));
    let front = Mat4::from_translation(Vec3::new(0.0, -0.9, 0.5))
        * Mat4::from_scale(Vec3::new(0.6, 0.3, 1.0));
    squares.push(square, flat, front, Vec4::new(0.3, 0.3, 0.32, 1.0));
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &squares);
    let disc = Emission {
        shape: EmitterShape::Point,
        speed: [0.0; 2],
        lifetime: [1.0; 2],
        spin: [0.0; 2],
        acceleration: Vec3::ZERO,
        drag: 0.0,
        size: [0.1; 2],
        color: [Vec4::ONE; 2],
        texture: None,
        cells: [1, 1],
        additive: false,
        stretch: 0.0,
        softness: 0.0,
    };
    let fountain = Emission {
        shape: EmitterShape::Cone {
            angle: 0.35,
            radius: 0.05,
        },
        speed: [2.6, 3.2],
        lifetime: [1.0, 1.2],
        acceleration: Vec3::new(0.0, -6.0, 0.0),
        drag: 0.2,
        size: [0.12, 0.06],
        color: [Vec4::new(0.4, 0.7, 1.0, 0.9), Vec4::new(0.2, 0.4, 1.0, 0.0)],
        ..disc
    };
    let fire = Emission {
        shape: EmitterShape::Sphere { radius: 0.15 },
        speed: [0.1, 0.4],
        lifetime: [0.5, 0.9],
        acceleration: Vec3::new(0.0, 3.0, 0.0),
        drag: 1.5,
        size: [0.35, 0.1],
        color: [
            Vec4::new(4.0, 1.6, 0.4, 0.8),
            Vec4::new(1.5, 0.2, 0.05, 0.0),
        ],
        additive: true,
        ..disc
    };
    let sparks = Emission {
        speed: [1.5, 2.5],
        lifetime: [0.6, 1.0],
        spin: [-6.0, 6.0],
        acceleration: Vec3::new(0.0, -3.0, 0.0),
        color: [Vec4::new(3.0, 2.0, 0.6, 1.0), Vec4::new(2.0, 0.6, 0.1, 0.0)],
        texture: Some(Texture::WHITE),
        cells: [2, 1],
        additive: true,
        ..disc
    };
    let drawn =
        |id: u64, now: f64, most: u32, births: Births, bursts: Bursts, emission| Particles {
            id,
            fresh: false,
            most,
            now,
            tick: 1.0 / 64.0,
            births,
            bursts,
            emission,
        };
    // Births every `every` ticks from `time`, placed between `from`, at `then`, and `to`, at `now`.
    let births = |first, count, (time, every), (from, to), (then, now): (f64, f64)| Births {
        first,
        count,
        time,
        every,
        from,
        to,
        along: ((time - then) / (now - then)) as f32,
        step: (every / (now - then)) as f32,
    };
    let (fountain_at, moved, fire_at, sparks_at) =
        (at(-1.6, -1.2), at(-1.3, -1.2), at(0.0, -1.0), at(1.6, 0.3));
    let burst = Bursts {
        first: 0,
        count: 1,
        size: 48,
        skip: 0,
        time: 40.0,
        at: sparks_at,
    };
    let frames = [
        (
            32.0,
            births(0, 129, (0.0, 0.25), (fountain_at, fountain_at), (0.0, 32.0)),
            births(0, 161, (0.0, 0.2), (fire_at, fire_at), (0.0, 32.0)),
            Bursts::none(sparks_at),
        ),
        (
            48.0,
            births(129, 64, (32.25, 0.25), (fountain_at, moved), (32.0, 48.0)),
            births(161, 80, (32.2, 0.2), (fire_at, fire_at), (32.0, 48.0)),
            burst,
        ),
        (
            48.0,
            Births::none(moved),
            Births::none(fire_at),
            Bursts::none(sparks_at),
        ),
    ];
    let frame = |(now, spray, flame, burst): (f64, Births, Births, Bursts)| {
        let mut draws = Draws::default();
        draws.push(square, flat, back, Vec4::new(0.08, 0.08, 0.1, 1.0));
        draws.push(square, flat, front, Vec4::new(0.3, 0.3, 0.32, 1.0));
        draws.push_particles(drawn(1, now, 308, spray, Bursts::none(moved), fountain));
        draws.push_particles(drawn(2, now, 288, flame, Bursts::none(fire_at), fire));
        draws.push_particles(drawn(3, now, 48, Births::none(sparks_at), burst, sparks));
        draws
    };
    for drawn in &frames[..2] {
        let draws = frame(*drawn);
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    }
    let born = frame_pixels(&mut renderer);
    let draws = frame(frames[2]);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    assert!(
        frame_pixels(&mut renderer) == born,
        "a frame at the same time without births draws the same"
    );
    check(renderer, "particles", WIDTH, HEIGHT);
}

/// A stretched particle draws along its motion, as long as its size and its streak, behind where
/// it is. One without a stretch draws round.
///
/// Each speeds up along +X from rest, a unit a pixel. At 1 s it goes 16 units a second, 8 units on
/// from its birth. A stretch of 2 s streaks it 32 units behind, besides its size of 8.
fn particles_stretch_along_their_motion() {
    const WIDTH: u32 = 128;
    const HEIGHT: u32 = 64;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let round = Emission {
        shape: EmitterShape::Point,
        speed: [0.0; 2],
        lifetime: [10.0; 2],
        spin: [0.0; 2],
        acceleration: Vec3::new(16.0, 0.0, 0.0),
        drag: 0.0,
        size: [8.0; 2],
        color: [Vec4::ONE; 2],
        texture: None,
        cells: [1, 1],
        additive: false,
        stretch: 0.0,
        softness: 0.0,
    };
    let stretched = Emission {
        stretch: 2.0,
        ..round
    };
    // One particle born at (20, y) at tick 0, drawn at tick 64.
    let one = |id: u64, y: f32, emission: Emission| {
        let at = Mat4::from_translation(Vec3::new(20.0, y, 0.0));
        let births = Births {
            first: 0,
            count: 1,
            time: 0.0,
            every: 1.0,
            from: at,
            to: at,
            along: 1.0,
            step: 0.0,
        };
        Particles {
            id,
            fresh: false,
            most: 1,
            now: 64.0,
            tick: 1.0 / 64.0,
            births,
            bursts: Bursts::none(at),
            emission,
        }
    };
    let viewport = filling([WIDTH, HEIGHT]);
    settle(
        &mut renderer,
        &mut stores,
        viewport,
        viewpoint,
        &Draws::default(),
    );
    // The frame they're born in, then one at the same time without births, which reads them back
    // as the reference test does.
    for born in [true, false] {
        let mut draws = Draws::default();
        for (id, y, emission) in [(1, 16.0, round), (2, -16.0, stretched)] {
            let drawn = one(id, y, emission);
            let births = if born {
                drawn.births
            } else {
                Births::none(drawn.births.to)
            };
            draws.push_particles(Particles { births, ..drawn });
        }
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    }
    let pixels = frame_pixels(&mut renderer);
    // The least and most columns and rows, of `rows`, that differ from the clear color.
    let drawn = |rows: std::ops::Range<u32>| {
        let mut bounds = [u32::MAX, u32::MAX, 0, 0];
        for y in rows.clone() {
            for x in 0..WIDTH {
                if !close(pixel_at(&pixels, WIDTH, [x, y]), CLEARED) {
                    bounds = [
                        bounds[0].min(x),
                        bounds[1].min(y),
                        bounds[2].max(x),
                        bounds[3].max(y),
                    ];
                }
            }
        }
        assert!(bounds[0] <= bounds[2], "nothing drew in rows {rows:?}");
        [
            bounds[2] - bounds[0] + 1,
            bounds[3] - bounds[1] + 1,
            bounds[0],
            bounds[2],
        ]
    };
    let [wide, tall, _, front] = drawn(0..HEIGHT / 2);
    assert!(wide.abs_diff(tall) <= 1, "round: {wide} by {tall}");
    let [long, thick, back, ahead] = drawn(HEIGHT / 2..HEIGHT);
    assert!(
        thick.abs_diff(tall) <= 1,
        "as thick as round: {thick}, {tall}"
    );
    assert!(
        long.abs_diff(wide + 32) <= 2,
        "streaked 32 units: {long}, {wide}"
    );
    assert!(
        ahead.abs_diff(front) <= 1,
        "its front where it is: {ahead}, {front}"
    );
    assert!(back + 30 <= front, "streaked behind: {back} to {ahead}");
}

/// Soft particles fade out in front of what's opaque behind them, by smoothstep over their
/// softness, and nowhere else. Only a frame drawing soft particles makes the view's distances, and
/// they change no other draw.
///
/// Black walls fill the view's lower half: the left a quarter of the softness behind the particles'
/// plane, and the right twice it. Additive discs of size 24 and softness 8 sit over the walls'
/// seam and over nothing. Of the light a hard disc adds, a soft one adds smoothstep of 1/4 over the
/// near wall, 0.156, and all of it elsewhere. Alike under an orthographic and a perspective
/// projection, without and with fog.
fn particles_fade_where_they_meet_what_is_opaque() {
    const WIDTH: u32 = 128;
    const HEIGHT: u32 = 64;
    const SOFTNESS: f32 = 8.0;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let viewport = filling([WIDTH, HEIGHT]);
    // From 64 units ahead of the particles' plane, z = 0, a unit a pixel there in both projections.
    let looking = |projection| Viewpoint {
        position: DVec3::new(0.0, 0.0, 64.0),
        projection,
        ..Viewpoint::default()
    };
    let projections = [
        Projection::Orthographic {
            height: HEIGHT as f32,
            near: 1.0,
            far: 256.0,
        },
        Projection::Perspective {
            fov: 2.0 * math::libm::atanf(0.5),
            near: 1.0,
        },
    ];
    // The walls' tops are at y = 0, and they meet at x = 0: the view's middle row and column.
    let wall = |x: f32, z: f32| {
        Mat4::from_translation(Vec3::new(x, -128.0, z)) * Mat4::from_scale(Vec3::splat(256.0))
    };
    let walled = |particles: &[Particles]| {
        let mut draws = Draws::default();
        draws.push(square, flat, wall(-128.0, -SOFTNESS / 4.0), Vec4::W);
        draws.push(square, flat, wall(128.0, -2.0 * SOFTNESS), Vec4::W);
        for &drawn in particles {
            draws.push_particles(drawn);
        }
        draws
    };
    let disc = Emission {
        shape: EmitterShape::Point,
        speed: [0.0; 2],
        lifetime: [10.0; 2],
        spin: [0.0; 2],
        acceleration: Vec3::ZERO,
        drag: 0.0,
        size: [24.0; 2],
        // Half white, so neither the walls nor the clear color clips the light it adds.
        color: [Vec4::new(0.5, 0.5, 0.5, 1.0); 2],
        texture: None,
        cells: [1, 1],
        additive: true,
        stretch: 0.0,
        softness: SOFTNESS,
    };
    // A particle of emitter `id` at (0, y), born at tick 0 if `born`, drawn at tick 64.
    let one = |id: u64, y: f32, softness: f32, born: bool| {
        let at = Mat4::from_translation(Vec3::new(0.0, y, 0.0));
        let births = Births {
            first: 0,
            count: u32::from(born),
            time: 0.0,
            every: 1.0,
            from: at,
            to: at,
            along: 1.0,
            step: 0.0,
        };
        Particles {
            id,
            fresh: false,
            most: 1,
            now: 64.0,
            tick: 1.0 / 64.0,
            births,
            bursts: Bursts::none(at),
            emission: Emission { softness, ..disc },
        }
    };
    let pair =
        |softness: f32, born: bool| [one(1, -16.0, softness, born), one(2, 16.0, softness, born)];
    // Over the near wall, the far wall and nothing: the lower disc's left and right halves, and the
    // upper disc, as left, top, right and bottom.
    let regions = [[52, 36, 64, 60], [64, 36, 76, 60], [52, 4, 76, 28]];
    let thin = Fog {
        density: 0.004,
        falloff: 0.0,
        luminance: 0.05,
        volume: 0.0,
        ..Fog::default()
    };
    settle(
        &mut renderer,
        &mut stores,
        viewport,
        looking(projections[0]),
        &walled(&[]),
    );
    for (projection, fog) in projections
        .into_iter()
        .flat_map(|seen| [(seen, None), (seen, Some(thin))])
    {
        let case = format!("{projection:?}, fogged {}", fog.is_some());
        // The frame's pixels, and whether it made the view's distances.
        let mut render = |draws: &Draws| {
            let data = RenderData {
                fog,
                list_images: true,
                ..stores.data(viewport, looking(projection), draws)
            };
            render_without_ui(&mut renderer, data);
            let made = (renderer.images().iter()).any(|image| image.name == "view distances");
            (frame_pixels(&mut renderer), made)
        };
        let (bare, made) = render(&walled(&[]));
        assert!(!made, "{case}: walls alone make distances");
        render(&walled(&pair(SOFTNESS, true)));
        let (soft, made) = render(&walled(&pair(SOFTNESS, false)));
        assert!(made, "{case}: soft particles make no distances");
        let (hard, made) = render(&walled(&pair(0.0, false)));
        assert!(!made, "{case}: hard particles make distances");
        // The linear light `pixels` add to the walls' alone over `region`.
        let added = |pixels: &[u8], [left, top, right, bottom]: [u32; 4]| {
            let mut sum = 0.0;
            for y in top..bottom {
                for x in left..right {
                    let [shown, under] =
                        [pixels, &bare].map(|frame| pixel_at(frame, WIDTH, [x, y]));
                    sum += (0..3)
                        .map(|c| decoded(shown[c]) - decoded(under[c]))
                        .sum::<f32>();
                }
            }
            sum
        };
        let [near, far, nothing] =
            regions.map(|region| added(&soft, region) / added(&hard, region));
        assert!(
            (near - 0.156).abs() < 0.03,
            "{case}: over the near wall, {near} of the light"
        );
        assert!(
            (far - 1.0).abs() < 0.03 && (nothing - 1.0).abs() < 0.03,
            "{case}: over the far wall, {far} of the light, and over nothing, {nothing}"
        );
        // An emitter with no particles yet makes the distances and the pass of what blends.
        let unborn = Particles {
            fresh: true,
            ..one(3, 0.0, SOFTNESS, false)
        };
        let (empty, made) = render(&walled(&[unborn]));
        assert!(made, "{case}: an unborn soft emitter makes no distances");
        assert!(
            empty == bare,
            "{case}: drawing what blends apart changes the walls"
        );
    }
}

/// A run of sprites and a run of model squares, against their reference.
///
/// Each sprite and square is 4 pixels, and they alternate two textures and samplers. An instance is
/// half a subgroup of 32, so subgroups mix textures. Indexing without `NonUniformResourceIndex`
/// makes 3,844 pixels differ on AMD's driver.
fn mixed_textures_match_their_reference() {
    const WIDTH: u32 = 128;
    const HEIGHT: u32 = 64;
    const SIDE: u32 = 4;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // A unit a pixel, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    // sRGB; the checker blends under a linear filter.
    let quadrants = [
        [220, 50, 40, 255],
        [240, 200, 40, 255],
        [40, 170, 70, 255],
        [40, 80, 220, 255],
    ];
    let quadrants = (stores.textures)
        .add("quadrants", [2, 2], quadrants.as_flattened(), Mipmaps::None)
        .expect("a texture");
    let (light, dark) = ([240, 240, 240, 255], [20, 20, 20, 255]);
    let checker = [light, dark, dark, light];
    let checker = (stores.textures)
        .add("checker", [2, 2], checker.as_flattened(), Mipmaps::None)
        .expect("a texture");
    let sprites = [
        Sprite {
            texture: Some(quadrants),
            sampler: Sampler::NearestClamp,
            ..Sprite::default()
        },
        Sprite {
            texture: Some(checker),
            sampler: Sampler::LinearClamp,
            ..Sprite::default()
        },
    ];
    let square = model_square(&mut stores.meshes);
    let nearest = Material {
        base_color_texture: Sampled {
            texture: quadrants,
            nearest: true,
            wrap: Wrap::Clamp,
        },
        ..Material::default()
    };
    let linear = Material {
        base_color_texture: Sampled {
            wrap: Wrap::Clamp,
            ..Sampled::of(checker)
        },
        ..Material::default()
    };
    let squares = [nearest, linear].map(|material| {
        let material = stores.materials.add(&material);
        MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
    });
    let (columns, rows) = (WIDTH / SIDE, HEIGHT / 2 / SIDE);
    let place = |column: u32, row: u32, top: f32| {
        let side = SIDE as f32;
        let x = (column as f32 + 0.5) * side - WIDTH as f32 / 2.0;
        let y = top - (row as f32 + 0.5) * side;
        Mat4::from_translation(Vec3::new(x, y, 0.0)) * Mat4::from_scale(Vec3::new(side, side, 1.0))
    };
    let mut draws = Draws::default();
    for row in 0..rows {
        for column in 0..columns {
            let sprite = sprites[((column + row) % 2) as usize];
            draws.push_sprite(place(column, row, HEIGHT as f32 / 2.0), sprite);
        }
    }
    for row in 0..rows {
        for column in 0..columns {
            let square = &squares[((column + row) % 2) as usize];
            draws.push_draw(place(column, row, 0.0), square, 0);
        }
    }
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    let instances = (columns * rows) as usize;
    let drawn = DrawCounts {
        draws: 2,
        instances: 2 * instances,
        triangles: 4 * instances,
    };
    let viewport = filling([WIDTH, HEIGHT]);
    let drew = drawn_again(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    assert_eq!(drew, drawn, "each run is one instanced draw");
    check(renderer, "mixed_textures", WIDTH, HEIGHT);
}

/// Picks answer, two frames on, what drew on top in their own frame.
///
/// IDs hold a kind and the frame, and two overlapping sprites swap each frame. Picks through
/// transparent texels, past a circle's edge, on a layer's sprite of no entity and on the clear
/// answer what's behind, or 0. Picks outside the view are answered 0 at once. Two frames after a
/// frame without picks, no picks are answered.
fn picks_answer_what_their_frame_drew() {
    const WIDTH: u32 = 96;
    const HEIGHT: u32 = 64;
    // IDs' high halves; `TOP`, the pair's later.
    const MESH: u64 = 1;
    const MODEL: u64 = 2;
    const FIRST: u64 = 3;
    const SECOND: u64 = 4;
    const HALVED: u64 = 5;
    const BLENDED: u64 = 6;
    const TOP: u64 = 7;
    const ODD: u64 = 8;
    const CIRCLE: u64 = 9;
    const LINE: u64 = 10;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // A unit a pixel.
    let viewport = Viewport {
        origin: [16, 8],
        size: [64, 48],
    };
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 48.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    // In view pixels from its top left.
    let over = |[x0, y0]: [f32; 2], [x1, y1]: [f32; 2]| {
        let center = Vec3::new((x0 + x1) / 2.0 - 32.0, 24.0 - (y0 + y1) / 2.0, 0.0);
        Mat4::from_translation(center) * Mat4::from_scale(Vec3::new(x1 - x0, y1 - y0, 1.0))
    };
    let flat = flat_shader(&mut stores.shaders);
    let mesh = MeshDraw::new(
        square(&mut stores.meshes),
        flat,
        Vec4::new(0.2, 0.3, 0.8, 1.0),
    );
    let model_square = model_square(&mut stores.meshes);
    let material = stores.materials.add(&Material::default());
    let model = MeshDraw::with_material(
        model_square,
        material,
        &stores.materials,
        &mut stores.shaders,
    );
    // Opaque on the left, wholly transparent on the right.
    let half = [[200, 40, 40, 255], [0, 0, 0, 0]];
    let half = (stores.textures)
        .add("half", [2, 1], half.as_flattened(), Mipmaps::None)
        .expect("a texture");
    let halved = Sprite {
        texture: Some(half),
        sampler: Sampler::NearestClamp,
        ..Sprite::default()
    };
    let tinted = |color: [f32; 4]| Sprite {
        color: Vec4::from(color),
        ..Sprite::default()
    };
    let id = |kind: u64, frame: u64| kind << 32 | frame;
    let scene = |frame: u64, shaders: &mut Shaders| {
        let mut draws = Draws::default();
        let circle = Circle {
            color: Vec4::new(0.8, 0.8, 0.2, 1.0),
            ..Circle::default()
        };
        let circle = (over([2.0, 28.0], [18.0, 44.0]), circle, id(CIRCLE, frame));
        draws.extend_circles(shaders, [circle].into_iter());
        let line = Line {
            from: Vec3::new(10.0, -6.0, 0.0),
            to: Vec3::new(30.0, -6.0, 0.0),
            color: Vec4::new(0.9, 0.3, 0.9, 1.0),
            width: 3.0,
        };
        draws.push_line(shaders, Mat4::IDENTITY, line, id(LINE, frame));
        draws.push_draw(over([20.0, 2.0], [40.0, 22.0]), &mesh, id(MESH, frame));
        draws.push_draw(over([44.0, 2.0], [56.0, 14.0]), &model, id(MODEL, frame));
        let first = (over([2.0, 2.0], [12.0, 12.0]), tinted([0.9, 0.4, 0.1, 1.0]));
        let second = (over([6.0, 6.0], [16.0, 16.0]), tinted([0.1, 0.8, 0.3, 1.0]));
        let pair = [(first, FIRST), (second, SECOND)];
        let pair = if frame.is_multiple_of(2) {
            [pair[1], pair[0]]
        } else {
            pair
        };
        let pair = pair.map(|((at, sprite), kind)| (at, sprite, id(kind, frame)));
        draws.extend_sprites(pair.into_iter());
        let halved = (over([24.0, 4.0], [32.0, 12.0]), halved, id(HALVED, frame));
        let blended = tinted([1.0, 1.0, 1.0, 0.5]);
        let blended = (
            over([34.0, 14.0], [38.0, 20.0]),
            blended,
            id(BLENDED, frame),
        );
        draws.extend_sprites([halved, blended].into_iter());
        // A layer's, of no entity.
        draws.push_sprite(over([22.0, 14.0], [28.0, 20.0]), tinted([1.0; 4]));
        if !frame.is_multiple_of(2) {
            let odd = tinted([0.6, 0.6, 0.2, 1.0]);
            let odd = (over([56.0, 36.0], [64.0, 44.0]), odd, id(ODD, frame));
            draws.extend_sprites([odd].into_iter());
        }
        draws
    };
    // Each pick's pixel and what's on top there, or 0.
    let pixels = [
        ([8, 8], TOP),
        ([3, 3], FIRST),
        ([22, 4], MESH),
        ([30, 8], MESH),
        ([25, 8], HALVED),
        ([36, 16], BLENDED),
        ([24, 16], 0),
        ([50, 8], MODEL),
        ([60, 40], ODD),
        ([10, 36], CIRCLE),
        ([3, 29], 0),
        ([50, 30], LINE),
        ([50, 33], 0),
        ([64, 10], 0),
        ([10, 48], 0),
    ];
    let tag = |frame: u64, i: usize| frame * 100 + i as u64;
    let answers = |frame: u64, inside: bool| -> Vec<(u64, u64)> {
        let top = if frame.is_multiple_of(2) {
            FIRST
        } else {
            SECOND
        };
        let seen = |&(_, &([x, y], _)): &(usize, &([u32; 2], u64))| (x < 64 && y < 48) == inside;
        (pixels.iter().enumerate().filter(seen))
            .map(|(i, &(_, kind))| match kind {
                0 => (tag(frame, i), 0),
                ODD if frame.is_multiple_of(2) => (tag(frame, i), 0),
                TOP => (tag(frame, i), id(top, frame)),
                kind => (tag(frame, i), id(kind, frame)),
            })
            .collect()
    };
    // Everything drawable first.
    let first = scene(0, &mut stores.shaders);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &first);
    let mut answered = Vec::new();
    for frame in 1..=6 {
        let draws = scene(frame, &mut stores.shaders);
        let picks: Vec<PixelPick> = if [1, 2, 4].contains(&frame) {
            let pick = |(i, &(pixel, _)): (usize, &([u32; 2], u64))| PixelPick {
                tag: tag(frame, i),
                pixel,
            };
            pixels.iter().enumerate().map(pick).collect()
        } else {
            Vec::new()
        };
        let data = RenderData {
            picks: &picks,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        answered.push(renderer.picked().to_vec());
    }
    let expected = [
        answers(1, false),
        answers(2, false),
        answers(1, true),
        [answers(2, true), answers(4, false)].concat(),
        Vec::new(),
        answers(4, true),
    ];
    for (frame, (answered, expected)) in (1..).zip(answered.iter().zip(&expected)) {
        assert_eq!(answered, expected, "frame {frame}'s answers");
    }
    shut_down(renderer);
}

/// A view rendered at half its size samples textures at the level its own size would, on sprites
/// and on models of each alpha mode and glass, with and without a visibility buffer. Its canvas
/// samples as ever.
///
/// The texture is a checkerboard of single texels, black and white, a texel a pixel. Its next level
/// is gray all over. At half size, each pixel's middle is a white texel's, so the finest level
/// shows white where the next would show gray. Without lights, glass passes nothing, so it shows
/// its color as the others do.
fn a_scaled_view_samples_textures_as_at_its_own_size() {
    const WIDTH: u32 = 232;
    const HEIGHT: u32 = 48;
    let viewport = filling([WIDTH, HEIGHT]);
    // A unit a pixel.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let checker: Vec<u8> = (0..32 * 32)
        .flat_map(|i| {
            let shade = if (i % 32 + i / 32) % 2 == 0 { 255 } else { 0 };
            [shade, shade, shade, 255]
        })
        .collect();
    // 32 pixels a side, its top left `x` and 8.5 pixels from the view's.
    let placed = |x: f32| {
        let center = Vec3::new(
            x + 16.0 - WIDTH as f32 / 2.0,
            HEIGHT as f32 / 2.0 - 24.5,
            0.0,
        );
        Mat4::from_translation(center) * Mat4::from_scale(Vec3::new(32.0, 32.0, 1.0))
    };
    // Each model shader draws one square: opaque, masked, blended and glass, by transmission.
    let looks = [
        (AlphaMode::Opaque, 0.0),
        (AlphaMode::Mask { cutoff: 0.5 }, 0.0),
        (AlphaMode::Blend, 0.0),
        (AlphaMode::Opaque, 0.8),
    ];
    let lefts = [72.5, 112.5, 152.5, 192.5];
    // Without a visibility buffer, models' meshlets draw by the model shaders' own pipelines.
    for visibility_buffer in [true, false] {
        let settings = Settings {
            visibility_buffer,
            ..settings(None)
        };
        let instance = harness::instance();
        let renderer = Renderer::headless_on(&instance, &settings, WIDTH, HEIGHT);
        let mut renderer = renderer.expect("a renderer");
        let mut stores = Stores::default();
        let checker = (stores.textures)
            .add("fine checker", [32, 32], &checker, Mipmaps::Averaged)
            .expect("a texture");
        let sprite = Sprite {
            texture: Some(checker),
            ..Sprite::default()
        };
        let square = model_square(&mut stores.meshes);
        let mut draws = Draws::default();
        draws.push_sprite(placed(8.5), sprite);
        for ((alpha, transmission), left) in looks.into_iter().zip(lefts) {
            let material = stores.materials.add(&Material {
                base_color_texture: Sampled::of(checker),
                alpha,
                transmission,
                ..Material::default()
            });
            let (materials, shaders) = (&stores.materials, &mut stores.shaders);
            let model = MeshDraw::with_material(square, material, materials, shaders);
            draws.push_draw(placed(left), &model, 0);
        }
        // Two texels a pixel, between them.
        let mut canvas = Draws::default();
        let at = Mat4::from_translation(Vec3::new(56.0, 24.0, 0.0));
        canvas.push_sprite(at * Mat4::from_scale(Vec3::new(16.0, 16.0, 1.0)), sprite);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        for (render_scale, drawn) in [(1.0, [188, 188, 188, 255]), (0.5, [255; 4])] {
            for _ in 0..2 {
                let data = RenderData {
                    render_scale,
                    canvas: &canvas,
                    ..stores.data(viewport, viewpoint, &draws)
                };
                render_without_ui(&mut renderer, data);
            }
            let shown = frame_pixels(&mut renderer);
            let on_canvas = [188, 188, 188, 255];
            let models = lefts.map(|left| ([left as u32 + 16, 24], drawn));
            let others = [([24, 24], drawn), ([56, 24], on_canvas)];
            for (pixel, expected) in others.into_iter().chain(models) {
                let shown = pixel_at(&shown, WIDTH, pixel);
                assert!(
                    close(shown, expected),
                    "{pixel:?} at {render_scale}, visibility buffer {visibility_buffer}: {shown:?}, \
                     not {expected:?}"
                );
            }
        }
        shut_down(renderer);
    }
}

/// A view rendered at half its size and upscaled, against the same view at its own size.
///
/// - Within flat squares, it shows the same colors, without antialiasing and with TAA.
/// - The canvas draws at the view's own pixels: a sprite 5 pixels wide at an odd pixel keeps its
///   edges.
/// - Picks answer at the view's own pixels, without antialiasing and with TAA.
/// - Under TAA, an outline shows at the view's own pixels, as at its own size.
/// - The scale changing between frames remakes what's kept at the scaled size under validation.
fn a_scaled_view_upscales_under_its_canvas() {
    const WIDTH: u32 = 128;
    const HEIGHT: u32 = 96;
    const LEFT: u64 = 1 << 32;
    const RIGHT: u64 = 2 << 32;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewport = filling([WIDTH, HEIGHT]);
    // A unit a pixel.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    // In view pixels from its top left.
    let over = |[x0, y0]: [f32; 2], [x1, y1]: [f32; 2]| {
        let center = Vec3::new(
            (x0 + x1) / 2.0 - WIDTH as f32 / 2.0,
            HEIGHT as f32 / 2.0 - (y0 + y1) / 2.0,
            0.0,
        );
        Mat4::from_translation(center) * Mat4::from_scale(Vec3::new(x1 - x0, y1 - y0, 1.0))
    };
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let red = MeshDraw::new(square, flat, Vec4::new(0.8, 0.2, 0.1, 1.0));
    let blue = MeshDraw::new(square, flat, Vec4::new(0.1, 0.3, 0.9, 1.0));
    let mut draws = Draws::default();
    draws.push_draw(over([8.0, 8.0], [56.0, 88.0]), &red, LEFT);
    draws.push_draw(over([72.0, 8.0], [120.0, 88.0]), &blue, RIGHT);
    // Centered in canvas pixels from the view's bottom left: x 61 to 66, y 51 to 56 from the top.
    let mut canvas = Draws::default();
    let white = Sprite {
        color: Vec4::ONE,
        ..Sprite::default()
    };
    let at = Mat4::from_translation(Vec3::new(63.5, 42.5, 0.0));
    canvas.push_sprite(at * Mat4::from_scale(Vec3::new(5.0, 5.0, 1.0)), white);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let render = |renderer: &mut Renderer, stores: &mut Stores, scale, antialiasing, picks| {
        let data = RenderData {
            render_scale: scale,
            antialiasing,
            canvas: &canvas,
            picks,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(renderer, data);
    };
    render(&mut renderer, &mut stores, 1.0, Antialiasing::None, &[]);
    let full = frame_pixels(&mut renderer);
    let inside = [[32, 48], [12, 12], [96, 48], [116, 84]];
    let white = [255; 4];
    for antialiasing in [Antialiasing::None, Antialiasing::Taa] {
        for scale in [0.75, 0.5, 1.0, 0.5] {
            for _ in 0..4 {
                render(&mut renderer, &mut stores, scale, antialiasing, &[]);
            }
        }
        let scaled = frame_pixels(&mut renderer);
        for pixel in inside {
            let [shown, expected] = [&scaled, &full].map(|frame| pixel_at(frame, WIDTH, pixel));
            assert!(
                close(shown, expected),
                "{antialiasing:?} at {pixel:?}: {shown:?}"
            );
        }
        for pixel in [[61, 51], [65, 55]] {
            let shown = pixel_at(&scaled, WIDTH, pixel);
            assert!(
                close(shown, white),
                "{antialiasing:?} at {pixel:?}: {shown:?}"
            );
        }
        for pixel in [[60, 53], [66, 53], [63, 50], [63, 56]] {
            let shown = pixel_at(&scaled, WIDTH, pixel);
            assert!(
                close(shown, CLEARED),
                "{antialiasing:?} at {pixel:?}: {shown:?}"
            );
        }
    }
    let picks = [
        ([12, 12], LEFT),
        ([119, 87], RIGHT),
        ([63, 53], 0),
        ([64, 4], 0),
    ];
    let asked: Vec<PixelPick> = (picks.iter().enumerate())
        .map(|(tag, &(pixel, _))| PixelPick {
            tag: tag as u64,
            pixel,
        })
        .collect();
    let expected: Vec<(u64, u64)> = (picks.iter().enumerate())
        .map(|(tag, &(_, id))| (tag as u64, id))
        .collect();
    for antialiasing in [Antialiasing::None, Antialiasing::Taa] {
        let mut answered = Vec::new();
        for frame in 0..3 {
            let asking = if frame == 0 { &asked[..] } else { &[] };
            render(&mut renderer, &mut stores, 0.5, antialiasing, asking);
            answered.extend_from_slice(renderer.picked());
        }
        assert_eq!(answered, expected, "{antialiasing:?}");
    }
    // The left square's outline, 2 pixels wide, at the view's own pixels under TAA's upscaling as
    // at its own size. Its edges lie between drawn pixels at either scale.
    let outline = Outline {
        ids: &[LEFT],
        color: Vec4::new(1.0, 0.35, 0.02, 1.0),
        width: 2.0,
    };
    let mut outlined = |scale| {
        for _ in 0..4 {
            let data = RenderData {
                render_scale: scale,
                antialiasing: Antialiasing::Taa,
                canvas: &canvas,
                outline: Some(outline),
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        frame_pixels(&mut renderer)
    };
    let (full, half) = (outlined(1.0), outlined(0.5));
    let unoutlined = pixel_at(&full, WIDTH, [64, 4]);
    for pixel in [[6, 48], [7, 48], [57, 48], [32, 6], [32, 89]] {
        let [shown, expected] = [&half, &full].map(|frame| pixel_at(frame, WIDTH, pixel));
        assert!(
            close(shown, expected) && !close(shown, unoutlined),
            "the outline at {pixel:?} shows {shown:?} upscaled, not {expected:?}"
        );
    }
    for pixel in [[4, 48], [60, 48], [64, 48]] {
        let shown = pixel_at(&half, WIDTH, pixel);
        assert!(
            close(shown, CLEARED),
            "the outline reaches {pixel:?} upscaled: {shown:?}"
        );
    }
    shut_down(renderer);
}

/// A view drawn at half its size without TAA is sharpened as it's tonemapped, against its upscaled
/// colors shown in its place.
///
/// - Flat insides show as upscaled.
/// - The edges between grays get steeper: the Laplacian's energy grows by more than a quarter.
/// - No pixel leaves the range of the five round it as upscaled, so an edge gets no halo.
fn a_scaled_view_is_sharpened_within_its_neighbors() {
    const WIDTH: u32 = 96;
    const HEIGHT: u32 = 64;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewport = filling([WIDTH, HEIGHT]);
    // A unit a pixel.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    // In view pixels from its top left.
    let over = |[x0, y0]: [f32; 2], [x1, y1]: [f32; 2]| {
        let center = Vec3::new(
            (x0 + x1) / 2.0 - WIDTH as f32 / 2.0,
            HEIGHT as f32 / 2.0 - (y0 + y1) / 2.0,
            0.0,
        );
        Mat4::from_translation(center) * Mat4::from_scale(Vec3::new(x1 - x0, y1 - y0, 1.0))
    };
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let gray = |level| MeshDraw::new(square, flat, Vec4::new(level, level, level, 1.0));
    let (light, dark) = (gray(0.45), gray(0.12));
    // A wide square, and bars 2 to 6 pixels wide, lighter and darker than the gray round them.
    let mut draws = Draws::default();
    draws.push_draw(over([8.0, 8.0], [40.0, 56.0]), &light, 0);
    for (i, width) in [2.0, 3.0, 4.0, 6.0].into_iter().enumerate() {
        let x = 48.0 + 11.0 * i as f32;
        draws.push_draw(over([x, 8.0], [x + width, 28.0]), &light, 0);
        draws.push_draw(over([x, 36.0], [x + width, 56.0]), &dark, 0);
    }
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut frame = |view_mode| {
        for _ in 0..2 {
            let data = RenderData {
                clear_color: [0.25, 0.25, 0.25, 1.0],
                render_scale: 0.5,
                view_mode,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        frame_pixels(&mut renderer)
    };
    let sharpened = frame(None);
    let upscaled = frame(Some(ViewMode::Image("view upscaled")));
    for pixel in [[24, 32], [4, 4], [90, 60]] {
        let [shown, expected] = [&sharpened, &upscaled].map(|frame| pixel_at(frame, WIDTH, pixel));
        assert!(
            close(shown, expected),
            "the flat {pixel:?} shows {shown:?} sharpened, not {expected:?}"
        );
    }
    // Grays, so red stands for each channel. Pixels past the edges take the edge's.
    let at = |frame: &[u8], x: i32, y: i32| {
        let [x, y] = [x.clamp(0, WIDTH as i32 - 1), y.clamp(0, HEIGHT as i32 - 1)];
        i32::from(pixel_at(frame, WIDTH, [x as u32, y as u32])[0])
    };
    let mut energies = [0; 2];
    for y in 0..HEIGHT as i32 {
        for x in 0..WIDTH as i32 {
            let round = [(0, 0), (-1, 0), (1, 0), (0, -1), (0, 1)];
            let (low, high) = (round.iter()).fold((i32::MAX, i32::MIN), |(low, high), (dx, dy)| {
                let level = at(&upscaled, x + dx, y + dy);
                (low.min(level), high.max(level))
            });
            let shown = at(&sharpened, x, y);
            assert!(
                low - 1 <= shown && shown <= high + 1,
                "({x}, {y}) shows {shown} sharpened, past the {low} to {high} round it upscaled"
            );
            for (frame, energy) in [&sharpened, &upscaled].into_iter().zip(&mut energies) {
                let laplacian = 4 * at(frame, x, y)
                    - (round[1..].iter())
                        .map(|(dx, dy)| at(frame, x + dx, y + dy))
                        .sum::<i32>();
                *energy += i64::from(laplacian * laplacian);
            }
        }
    }
    let [sharp, soft] = energies;
    assert!(
        sharp * 4 > soft * 5,
        "the Laplacian's energy is {sharp} sharpened and {soft} upscaled"
    );
    shut_down(renderer);
}

/// A frame that reads no picks still answers earlier ones.
///
/// Picks that frame asks wait for a frame that reads them. That frame answers the pick outside the
/// view at once. It answers the other pick two frames later, with what it drew.
fn picks_wait_through_frames_that_read_none() {
    let mut renderer = renderer(8, 8);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = MeshDraw::new(square(&mut stores.meshes), flat, Vec4::ONE);
    let viewpoint = Viewpoint::default();
    let pick = |tag, pixel| PixelPick { tag, pixel };
    let frames = [
        (vec![pick(1, [1, 1])], true, vec![]),
        (vec![pick(2, [3, 3]), pick(3, [8, 1])], false, vec![]),
        (vec![], false, vec![(1, 1)]),
        (vec![], true, vec![(3, 0)]),
        (vec![], true, vec![]),
        (vec![], true, vec![(2, 4)]),
    ];
    // The square drawable first.
    let mut first = Draws::default();
    first.push_draw(Mat4::from_scale(Vec3::splat(2.0)), &square, 0);
    settle(
        &mut renderer,
        &mut stores,
        filling([8, 8]),
        viewpoint,
        &first,
    );
    for (frame, (picks, read_picks, expected)) in (1..).zip(frames) {
        let mut draws = Draws::default();
        draws.push_draw(Mat4::from_scale(Vec3::splat(2.0)), &square, frame);
        let data = RenderData {
            picks: &picks,
            read_picks,
            ..stores.data(filling([8, 8]), viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        assert_eq!(renderer.picked(), expected, "frame {frame}'s answers");
    }
    shut_down(renderer);
}

/// Picks along the grid's X axis answer the square the grid is drawn over, at the square's depth.
///
/// The grid is only for seeing by, so it leaves the IDs under it.
fn picks_see_through_the_grid() {
    const SIZE: u32 = 32;
    const SQUARE: u64 = 7;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let blue = Vec4::new(0.2, 0.3, 0.8, 1.0);
    let square = MeshDraw::new(square(&mut stores.meshes), flat, blue);
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: SIZE as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let over_view = Mat4::from_cols(
        Vec4::new(2.0 * SIZE as f32, 0.0, 0.0, 0.0),
        Vec4::new(0.0, 2.0 * SIZE as f32, 0.0, 0.0),
        Vec4::Z,
        Vec4::W,
    );
    let grid = Grid {
        first: Vec3::new(0.8, 0.1, 0.1),
        first_center: 0.0,
        second: Vec3::new(0.1, 0.7, 0.1),
        second_center: 0.0,
        eye: Vec3::NEG_Z,
        coarsest: 3.0,
        normal: Vec3::Z,
        lines: GridLines::Crisp,
    };
    let mut draws = Draws::default();
    draws.push_draw(Mat4::from_scale(Vec3::splat(SIZE as f32)), &square, SQUARE);
    draws.push_grid(&mut stores.meshes, &mut stores.shaders, over_view, grid);
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let rows = [SIZE / 2 - 1, SIZE / 2];
    let picks: Vec<PixelPick> = (rows.iter())
        .flat_map(|&y| (0..SIZE).map(move |x| [x, y]))
        .enumerate()
        .map(|(tag, pixel)| PixelPick {
            tag: tag as u64,
            pixel,
        })
        .collect();
    let data = RenderData {
        picks: &picks,
        ..stores.data(viewport, viewpoint, &draws)
    };
    render_without_ui(&mut renderer, data);
    let frame = frame_pixels(&mut renderer);
    // The axis shows on one of its two rows, away from the major lines.
    let plain = pixel_at(&frame, SIZE, [8, 8]);
    assert!(
        (rows.iter()).any(|&y| !close(pixel_at(&frame, SIZE, [8, y]), plain)),
        "the grid's X axis draws over the square"
    );
    // Answered once their frame is done.
    let mut answered = renderer.picked().to_vec();
    for _ in 0..3 {
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        answered.extend_from_slice(renderer.picked());
    }
    let expected: Vec<_> = (0..picks.len() as u64).map(|tag| (tag, SQUARE)).collect();
    assert_eq!(answered, expected, "the picks along the grid's X axis");
    shut_down(renderer);
}

/// What `level.slang` takes with each draw.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct Level {
    texture: Texture,
    sampler: u32,
    level: f32,
}

/// Every mip level of two textures against their reference.
///
/// - The first texture is alpha-weighted. Its quadrants are checkered at 1, 2, 4 and 8 texels, and
///   each level evens out one more. Its green and clear quadrant blends to half-transparent green,
///   with none of the clear's color.
/// - The second texture, 5 by 3, has odd sides, so its levels take parts of three texels.
///
/// Validation can't see a level left unfilled, because the bindless set samples unchecked.
/// Validation can't see a level filled from the wrong bytes either. Both faults show here.
fn mipmaps_match_their_reference(path: UploadPath) {
    const WIDTH: u32 = 640;
    const HEIGHT: u32 = 64;
    let mut renderer = renderer_uploading(WIDTH, HEIGHT, Some(path));
    let mut stores = Stores::default();
    // A unit a pixel, around the origin.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let leveled = (stores.shaders)
        .add::<[f32; 5], Level>("level", &shader("level.slang"), Blend::Alpha)
        .expect("a shader");
    let corners = [
        [-32.0, -32.0, 0.0, 0.0, 1.0],
        [32.0, -32.0, 0.0, 1.0, 1.0],
        [32.0, 32.0, 0.0, 1.0, 0.0],
        [-32.0, 32.0, 0.0, 0.0, 0.0],
    ];
    let square = (stores.meshes)
        .add("square", &corners, &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    // sRGB.
    let checkers: Vec<u8> = (0..64 * 64)
        .flat_map(|i| {
            let (x, y) = (i % 64, i / 64);
            let (cell, colors) = match (x < 32, y < 32) {
                (true, true) => (1, [[255, 255, 255, 255], [0, 0, 0, 255]]),
                (false, true) => (2, [[230, 40, 40, 255], [40, 60, 230, 255]]),
                (true, false) => (4, [[40, 200, 60, 255], [255, 0, 255, 0]]),
                (false, false) => (8, [[250, 210, 40, 255], [40, 40, 40, 255]]),
            };
            colors[(x / cell + y / cell) % 2]
        })
        .collect();
    let checkers = (stores.textures)
        .add("checkers", [64, 64], &checkers, Mipmaps::AlphaWeighted)
        .expect("a texture");
    let odd: Vec<u8> = (0..15u32)
        .flat_map(|i| [i * 17, 255 - i * 13, i * 71 % 256, 255].map(|c| c as u8))
        .collect();
    let odd = (stores.textures)
        .add("odd", [5, 3], &odd, Mipmaps::Averaged)
        .expect("a texture");
    let mut draws = Draws::default();
    let levels = (0..7)
        .map(|level| (checkers, level))
        .chain((0..3).map(|level| (odd, level)));
    for (i, (texture, level)) in levels.enumerate() {
        let x = i as f32 * 64.0 + 32.0 - WIDTH as f32 / 2.0;
        let level = Level {
            texture,
            sampler: Sampler::NearestClamp.index(),
            level: level as f32,
        };
        draws.push(
            square,
            leveled,
            Mat4::from_translation(Vec3::new(x, 0.0, 0.0)),
            level,
        );
    }
    settle(
        &mut renderer,
        &mut stores,
        filling([WIDTH, HEIGHT]),
        viewpoint,
        &draws,
    );
    check(renderer, "mipmaps", WIDTH, HEIGHT);
}

/// A view painted by a `ViewCallback` between two of the UI's rects, against its reference.
///
/// The callback's clip cuts the view and its outline. Thousands of pixels change if the view also
/// shows at `data.viewport`'s origin, shows unclipped, or shows over the later rect. A view of no
/// area draws only the UI.
fn a_view_in_the_ui_matches_its_reference() {
    const WIDTH: u32 = 320;
    const HEIGHT: u32 = 200;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let flat = flat_shader(&mut stores.shaders);
    let colored = (stores.shaders)
        .add::<[f32; 7], ()>("vertex color", &shader("vertex_color.slang"), Blend::Opaque)
        .expect("a shader");
    let square = square(&mut stores.meshes);
    let corner = |[x, y, z]: [f32; 3], [r, g, b, a]: [f32; 4]| [x, y, z, r, g, b, a];
    let vertices = [
        corner([0.0, 0.5, 0.0], [1.0, 0.0, 0.0, 1.0]),
        corner([0.5, -0.5, 0.0], [0.0, 1.0, 0.0, 1.0]),
        corner([-0.5, -0.5, 0.0], [0.0, 0.0, 1.0, 1.0]),
    ];
    let triangle = (stores.meshes)
        .add("triangle", &vertices, &[0, 1, 2])
        .expect("a mesh");
    let mut draws = Draws::default();
    let blue = Vec4::new(0.2, 0.3, 0.8, 1.0);
    draws.push(square, flat, Mat4::from_scale(Vec3::splat(10.0)), blue);
    draws.push(triangle, colored, Mat4::from_scale(Vec3::splat(3.0)), ());
    // Across the clip's right edge.
    let yellow = Sprite {
        color: Vec4::new(0.9, 0.8, 0.2, 1.0),
        ..Sprite::default()
    };
    let across = Mat4::from_translation(Vec3::new(2.0, 0.5, 0.0));
    draws.extend_sprites([(across, yellow, 7)].into_iter());
    let outline = Outline {
        ids: &[7],
        color: Vec4::new(1.0, 0.35, 0.02, 1.0),
        width: 3.0,
    };

    let egui = egui::Context::default();
    let rect = |[x0, y0]: [f32; 2], [x1, y1]: [f32; 2]| {
        egui::Rect::from_min_max(egui::pos2(x0, y0), egui::pos2(x1, y1))
    };
    let input = egui::RawInput {
        screen_rect: Some(rect([0.0, 0.0], [WIDTH as f32, HEIGHT as f32])),
        ..Default::default()
    };
    let mut output = egui.run_ui(input, |ui| {
        let painter = ui.painter();
        let red = egui::Color32::from_rgb(200, 60, 60);
        painter.rect_filled(rect([8.0, 8.0], [208.0, 128.0]), 0.0, red);
        // A point a pixel.
        let clipped = painter.with_clip_rect(rect([40.0, 30.0], [240.0, 170.0]));
        clipped.add(egui::PaintCallback {
            rect: rect([40.0, 20.0], [280.0, 180.0]),
            callback: Arc::new(ViewCallback),
        });
        let green = egui::Color32::from_rgb(60, 200, 60);
        painter.rect_filled(rect([120.0, 80.0], [180.0, 120.0]), 4.0, green);
    });
    let primitives = egui.tessellate(output.shapes, output.pixels_per_point);
    // Settled without the UI, because the UI's texture changes come only once.
    settle(
        &mut renderer,
        &mut stores,
        filling([240, 160]),
        viewpoint,
        &draws,
    );
    for size in [[240, 160], [0, 0]] {
        let ui = EguiFrame {
            primitives: &primitives,
            textures: &mut output.textures_delta,
            pixels_per_point: output.pixels_per_point,
        };
        let data = RenderData {
            outline: Some(outline),
            ..stores.data(filling(size), viewpoint, &draws)
        };
        assert!(
            renderer.render_with_ui(data, ui, &mut []).expect("a frame"),
            "an offscreen image can always be rendered into"
        );
        let pixels = (renderer.read_back())
            .expect("the frame's pixels")
            .expect("a headless renderer's frame can be read back");
        if size == [0, 0] {
            // The clear color in the callback's clip; red in the red rect.
            let pixel = |x: u32, y: u32| {
                let at = ((y * WIDTH + x) * 4) as usize;
                [pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]]
            };
            for (x, y, want) in [(220, 150, [39, 48, 63, 255]), (100, 50, [200, 60, 60, 255])] {
                let got = pixel(x, y);
                let close = got.iter().zip(want).all(|(&a, b)| a.abs_diff(b) <= 1);
                assert!(close, "at ({x}, {y}), {got:?} rather than {want:?}");
            }
        } else {
            compare("view_in_ui", WIDTH, HEIGHT, &pixels);
        }
    }
    shut_down(renderer);
}

/// Gray and orange from 0.05 to 16 times white through each tonemapper, against their reference.
/// Gray at 0.5 and 2 maps as each tonemapper's formula says. Only the reference checks AgX's gray.
fn tonemappers_match_their_reference() {
    const WIDTH: u32 = 256;
    const HEIGHT: u32 = 64;
    const BRIGHTNESS: [f32; 8] = [0.05, 0.18, 0.5, 1.0, 2.0, 4.0, 8.0, 16.0];
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let viewpoint = Viewpoint::default();
    let mut draws = Draws::default();
    for (column, brightness) in (0..).zip(BRIGHTNESS) {
        let x = column as f32 - 3.5;
        for (y, color) in [(0.5, Vec3::ONE), (-0.5, Vec3::new(1.0, 0.35, 0.05))] {
            let at = Mat4::from_translation(Vec3::new(x, y, 0.0));
            draws.push(square, flat, at, (color * brightness).extend(1.0));
        }
    }
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // Gray at 0.5 and at 2.
    let grays = [[80, 16], [144, 16]];
    // Stephen Hill's fit of ACES's transforms, whose matrices keep gray gray.
    let aces = |v: f32| {
        (v * (v + 0.024_578_6) - 0.000_090_537) / (v * (0.983_729 * v + 0.432_951) + 0.238_081)
    };
    let mut rows = Vec::new();
    for tonemapper in [
        Tonemapper::None,
        Tonemapper::PbrNeutral,
        Tonemapper::Aces,
        Tonemapper::Agx,
    ] {
        let data = RenderData {
            tonemapper,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let frame = frame_pixels(&mut renderer);
        // PBR Neutral takes 0.04 off, and rolls 1.96 off to 1 - 0.24² / (1.96 + 0.24 - 0.76).
        let expected = match tonemapper {
            Tonemapper::None => Some([0.5, 1.0]),
            Tonemapper::PbrNeutral => Some([0.46, 0.96]),
            Tonemapper::Aces => Some([aces(0.5), aces(2.0)]),
            Tonemapper::Agx => None,
        };
        for (pixel, gray) in grays.into_iter().zip(expected.into_iter().flatten()) {
            let gray = encoded(gray);
            let got = pixel_at(&frame, WIDTH, pixel);
            assert!(
                close(got, [gray, gray, gray, 255]),
                "{tonemapper:?} maps gray to {got:?} at {pixel:?}, not {gray}"
            );
        }
        rows.extend(frame);
    }
    shut_down(renderer);
    compare("tonemappers", WIDTH, HEIGHT * 4, &rows);
}

/// Colors past a half float's most show as white through PBR Neutral, and NaN shows as black.
///
/// The colors are red, which may round to infinite, infinite red and infinite white. They show so
/// under each antialiasing, frame after frame. Except at the NaN square, no pixel is darker than
/// the clear color in a channel and brighter in none, like a pixel blended with NaN would be.
/// Beside the red, TAA's filter spreads some of the red's light. Those pixels are redder, and
/// darker in green and blue, which PBR Neutral takes more off.
fn colors_past_a_half_float_show_as_its_brightest() {
    const WIDTH: u32 = 64;
    const HEIGHT: u32 = 16;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let viewpoint = Viewpoint::default();
    let mut draws = Draws::default();
    let colors = [
        Vec3::new(1.0e6, 0.0, 0.0),
        Vec3::new(f32::INFINITY, 0.0, 0.0),
        Vec3::INFINITY,
        Vec3::NAN,
    ];
    for (x, color) in [-3.0, -1.0, 1.0, 3.0].into_iter().zip(colors) {
        let at = Mat4::from_translation(Vec3::new(x, 0.0, 0.0));
        draws.push(square, flat, at, color.extend(1.0));
    }
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let shown = [[255; 4], [255; 4], [255; 4], [0, 0, 0, 255]];
    for antialiasing in [Antialiasing::None, Antialiasing::Taa, Antialiasing::Smaa] {
        for frame in 0..4 {
            let data = RenderData {
                tonemapper: Tonemapper::PbrNeutral,
                antialiasing,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            let pixels = frame_pixels(&mut renderer);
            for (middle, color) in [[8, 8], [24, 8], [40, 8], [56, 8]].into_iter().zip(shown) {
                let got = pixel_at(&pixels, WIDTH, middle);
                assert!(
                    close(got, color),
                    "{antialiasing:?}, frame {frame}: {got:?} at {middle:?}, not {color:?}"
                );
            }
            // Pixels left of the NaN square and its neighbor, checked against the corner's clear
            // color.
            let clear = pixel_at(&pixels, WIDTH, [0, 0]);
            let dark = (0..HEIGHT)
                .flat_map(|y| (0..51).map(move |x| [x, y]))
                .map(|at| (at, pixel_at(&pixels, WIDTH, at)))
                .find(|(_, pixel)| {
                    let darker = |(&got, clear): (&u8, u8)| got < clear.saturating_sub(1);
                    let brighter = |(&got, clear): (&u8, u8)| got > clear.saturating_add(1);
                    pixel.iter().zip(clear).any(darker) && !pixel.iter().zip(clear).any(brighter)
                });
            assert!(
                dark.is_none(),
                "{antialiasing:?}, frame {frame}: {dark:?} is darker than the clear color, {clear:?}"
            );
        }
    }
    shut_down(renderer);
}
/// A bright square in the world blooms evenly and fades, and one on the canvas doesn't bloom.
///
/// The canvas draws after the bloom. Both hold with or without TAA. Without bloom, nothing spreads.
/// Where the view isn't graded, the tonemapping blends the bloom in, as bloom's own last pass does
/// where it is.
/// No light passes the three levels' reach, 52.5 pixels in all:
///
/// - each downsample into level k adds 2^(k + 1) pixels (13 taps, 2 texels out);
/// - each upsample from level i + 1, and the final blend, adds 3.5 × 2^i (a bilinear tent 2 texels
///   out).
fn bloom_spreads_light_round_what_is_bright_and_no_further() {
    const WIDTH: u32 = 256;
    const HEIGHT: u32 = 128;
    // Pixels from the square's edges.
    const REACH: f32 = 52.5;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let bright = Vec4::new(64.0, 64.0, 64.0, 1.0);
    let mut draws = Draws::default();
    // Over pixels 63 and 64 each way.
    let at = Mat4::from_scale_rotation_translation(
        Vec3::new(2.0, 2.0, 1.0),
        Quat::IDENTITY,
        Vec3::new(-64.0, 0.0, 0.0),
    );
    draws.push(square, flat, at, bright);
    // Over pixels 191 and 192 across and 63 and 64 down.
    let mut canvas = Draws::default();
    let on_canvas = Mat4::from_translation(Vec3::new(192.0, 64.0, 0.0))
        * Mat4::from_scale(Vec3::new(2.0, 2.0, 1.0));
    canvas.push_sprite(
        on_canvas,
        Sprite {
            color: bright,
            ..Sprite::default()
        },
    );
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let render = |renderer: &mut Renderer, stores: &mut Stores, bloom, antialiasing, grading| {
        let mut pixels = Vec::new();
        // Enough frames for TAA's history to settle.
        for _ in 0..16 {
            let data = RenderData {
                bloom,
                antialiasing,
                color_grading: grading,
                canvas: &canvas,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(renderer, data);
            pixels = frame_pixels(renderer);
        }
        pixels
    };
    let background = [CLEAR[0], CLEAR[1], CLEAR[2]].map(encoded);
    let background = [background[0], background[1], background[2], 255];
    let red = |pixels: &[u8], at: [u32; 2]| pixel_at(pixels, WIDTH, at)[0];
    // Red `d` pixels right, left, below and above the square.
    let around = |pixels: &[u8], d: u32| {
        [
            red(pixels, [64 + d, 64]),
            red(pixels, [63 - d, 64]),
            red(pixels, [64, 64 + d]),
            red(pixels, [64, 63 - d]),
        ]
    };
    let plain = ColorGrading::IDENTITY;
    // A grading that changes no color by a level, which keeps bloom's last pass.
    let barely = ColorGrading {
        offset: Vec3::splat(1.0e-7),
        ..plain
    };
    // How many bytes of two frames differ by more than a level.
    let differing =
        |a: &[u8], b: &[u8]| a.iter().zip(b).filter(|(a, b)| a.abs_diff(**b) > 1).count();
    let unbloomed = render(&mut renderer, &mut stores, 0.0, Antialiasing::None, plain);
    for d in [2, 8] {
        assert!(
            close(pixel_at(&unbloomed, WIDTH, [64 + d, 64]), background),
            "without bloom, the square's light spreads {d} pixels"
        );
    }
    let bloomed = render(&mut renderer, &mut stores, 0.25, Antialiasing::None, plain);
    let by_its_pass = render(&mut renderer, &mut stores, 0.25, Antialiasing::None, barely);
    assert_eq!(
        differing(&bloomed, &by_its_pass),
        0,
        "the tonemapping blends the bloom in unlike bloom's last pass"
    );
    let mut nearer = u8::MAX;
    for d in [2, 4, 8, 16, 24] {
        let light = around(&bloomed, d);
        assert!(
            light.iter().all(|&l| l.abs_diff(light[0]) <= 1),
            "the square's light {d} pixels away isn't the same each way: {light:?}"
        );
        assert!(
            light[0] > background[0] && light[0] < nearer,
            "the square's light {d} pixels away is {}, not between the background's {} and \
             {nearer} nearer",
            light[0],
            background[0]
        );
        nearer = light[0];
    }
    // Whether pixel `at` overlaps the reach round the square, on pixels 63 and 64.
    let reached = |at: u32| (at + 1) as f32 > 63.0 - REACH && (at as f32) < 65.0 + REACH;
    for y in 0..HEIGHT {
        for x in 0..WIDTH * 5 / 8 {
            let got = pixel_at(&bloomed, WIDTH, [x, y]);
            assert!(
                (reached(x) && reached(y)) || close(got, background),
                "the square's light reaches ({x}, {y}), past the levels' reach: {got:?}"
            );
        }
    }
    let canvas_light = |pixels: &[u8]| {
        for (x, y) in [(194, 64), (189, 64), (192, 67), (192, 60), (200, 64)] {
            let got = pixel_at(pixels, WIDTH, [x, y]);
            assert!(
                close(got, background),
                "the canvas's square blooms to ({x}, {y}): {got:?}"
            );
        }
        assert_eq!(red(pixels, [192, 64]), 255, "the canvas's square shows");
    };
    canvas_light(&bloomed);
    let antialiased = render(&mut renderer, &mut stores, 0.25, Antialiasing::Taa, plain);
    canvas_light(&antialiased);
    // Frames without TAA start the next TAA's history afresh, as they started this one's.
    render(&mut renderer, &mut stores, 0.25, Antialiasing::None, plain);
    let by_its_pass = render(&mut renderer, &mut stores, 0.25, Antialiasing::Taa, barely);
    assert_eq!(
        differing(&antialiased, &by_its_pass),
        0,
        "antialiased, the tonemapping blends the bloom in unlike bloom's last pass"
    );
    let light = around(&antialiased, 8);
    assert!(
        light.iter().all(|&l| l > background[0]),
        "antialiased, the square's light doesn't spread: {light:?}"
    );
    shut_down(renderer);
    compare("bloom", WIDTH, HEIGHT, &bloomed);
}

/// A lone pixel of 65,504 blooms under half as much as a 4 by 4 square of the same light.
///
/// The bloom is measured 6 to 24 pixels out. Karis's average weighs the first downsample's boxes by
/// 1 / (1 + luminance), so a firefly doesn't bloom into a blot.
fn a_lone_bright_pixel_blooms_less_than_a_square_of_its_light() {
    const SIZE: u32 = 128;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    // A unit to a pixel, from the view's middle.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: SIZE as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let brightest = 65_504.0;
    // A square `side` pixels a side round `middle`, holding `brightest` in all.
    let lit = |side: f32, middle: Vec2| {
        let mut draws = Draws::default();
        let at = Mat4::from_scale_rotation_translation(
            Vec3::new(side, side, 1.0),
            Quat::IDENTITY,
            middle.extend(0.0),
        );
        let color = Vec3::splat(brightest / (side * side)).extend(1.0);
        draws.push(square, flat, at, color);
        draws
    };
    let viewport = filling([SIZE, SIZE]);
    let background = decoded(encoded(CLEAR[0]));
    let mut spread = |draws: &Draws| {
        settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
        let data = RenderData {
            bloom: 0.0005,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(&mut renderer, data);
        let pixels = frame_pixels(&mut renderer);
        let mut light = 0.0;
        for y in 0..SIZE {
            for x in 0..SIZE {
                let far = x.abs_diff(64).max(y.abs_diff(64));
                if (6..=24).contains(&far) {
                    light += decoded(pixel_at(&pixels, SIZE, [x, y])[0]) - background;
                }
            }
        }
        light
    };
    // Only pixel (64, 64), then pixels 62 to 65 each way.
    let lone = spread(&lit(1.0, Vec2::new(0.5, -0.5)));
    let patch = spread(&lit(4.0, Vec2::ZERO));
    shut_down(renderer);
    assert!(patch > 1.0, "the square's light hardly spreads: {patch}");
    assert!(
        lone < 0.5 * patch,
        "a lone pixel spreads {lone} of light, against {patch} from a square of its light"
    );
}

/// Color grading without a tonemapper, against its reference.
///
/// Each channel is within a step of `ColorGrading::graded`, which `color_grading.rs` checks. The
/// identity and a color grading a hair off change nothing. The canvas isn't graded.
fn color_grading_transforms_as_it_says() {
    const WIDTH: u32 = 128;
    const HEIGHT: u32 = 8;
    const COLORS: [Vec3; 16] = [
        Vec3::new(0.18, 0.18, 0.18),
        Vec3::new(0.5, 0.5, 0.5),
        Vec3::new(0.8, 0.1, 0.05),
        Vec3::new(0.1, 0.6, 0.2),
        Vec3::new(0.05, 0.1, 0.7),
        Vec3::new(0.9, 0.4, 0.1),
        Vec3::new(0.02, 0.01, 0.03),
        Vec3::new(0.9, 0.9, 0.6),
        Vec3::new(0.3, 0.05, 0.6),
        Vec3::new(0.65, 0.55, 0.05),
        Vec3::new(0.02, 0.4, 0.45),
        Vec3::new(0.33, 0.27, 0.21),
        Vec3::new(0.7, 0.02, 0.3),
        Vec3::new(0.12, 0.12, 0.35),
        Vec3::new(0.45, 0.8, 0.6),
        Vec3::new(0.004, 0.06, 0.01),
    ];
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    // A unit to a pixel, from the view's middle.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let mut draws = Draws::default();
    for (i, color) in COLORS.into_iter().enumerate() {
        let at = Mat4::from_scale_rotation_translation(
            Vec3::new(8.0, 8.0, 1.0),
            Quat::IDENTITY,
            Vec3::new(i as f32 * 8.0 + 4.0 - WIDTH as f32 / 2.0, 0.0, 0.0),
        );
        draws.push(square, flat, at, color.extend(1.0));
    }
    // Red over the first square's top left 4 by 4, clear of its middle.
    let red = Vec4::new(0.8, 0.1, 0.05, 1.0);
    let mut canvas = Draws::default();
    let corner = Mat4::from_translation(Vec3::new(2.0, 6.0, 0.0))
        * Mat4::from_scale(Vec3::new(4.0, 4.0, 1.0));
    canvas.push_sprite(
        corner,
        Sprite {
            color: red,
            ..Sprite::default()
        },
    );
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut graded = |color_grading: ColorGrading, canvas: &Draws| {
        let data = RenderData {
            color_grading,
            canvas,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        frame_pixels(&mut renderer)
    };
    let none = Draws::default();
    // Each square's middle pixel.
    let middles = |pixels: &[u8]| -> Vec<[u8; 4]> {
        (0..COLORS.len() as u32)
            .map(|i| pixel_at(pixels, WIDTH, [i * 8 + 4, 4]))
            .collect()
    };
    // Each square within a step of what `color_grading` makes of it on the CPU.
    let shows = |pixels: &[u8], what: &str, color_grading: ColorGrading| {
        for (got, color) in middles(pixels).into_iter().zip(COLORS) {
            let want = color_grading.graded(color).to_array().map(encoded);
            let near = (got.iter().zip(want)).all(|(&g, w)| g.abs_diff(w) <= 1);
            assert!(near, "{what} shows {color} as {got:?}, not {want:?}");
        }
    };
    let mut rows = Vec::new();
    let grades = [
        ("the identity", ColorGrading::IDENTITY),
        (
            "saturation 0",
            ColorGrading {
                saturation: 0.0,
                ..ColorGrading::IDENTITY
            },
        ),
        (
            "saturation 2",
            ColorGrading {
                saturation: 2.0,
                ..ColorGrading::IDENTITY
            },
        ),
        (
            "a slope of a half",
            ColorGrading {
                slope: Vec3::splat(0.5),
                ..ColorGrading::IDENTITY
            },
        ),
        (
            "contrast 1.5",
            ColorGrading {
                contrast: 1.5,
                ..ColorGrading::IDENTITY
            },
        ),
        (
            "ASC CDL",
            ColorGrading {
                slope: Vec3::new(0.8, 1.1, 0.9),
                offset: Vec3::new(0.05, 0.0, 0.02),
                power: Vec3::new(1.2, 0.9, 1.0),
                ..ColorGrading::IDENTITY
            },
        ),
        (
            "a golden hour",
            ColorGrading {
                temperature: 0.35,
                tint: 0.05,
                contrast: 1.15,
                saturation: 1.25,
                slope: Vec3::new(1.05, 1.0, 0.95),
                offset: Vec3::new(0.0, 0.0, 0.01),
                power: Vec3::ONE,
            },
        ),
        (
            "the coolest and greenest white balance",
            ColorGrading {
                temperature: -1.0,
                tint: -1.0,
                ..ColorGrading::IDENTITY
            },
        ),
        (
            "a warmer white balance",
            ColorGrading {
                temperature: 0.5,
                ..ColorGrading::IDENTITY
            },
        ),
    ];
    for (what, color_grading) in grades {
        let pixels = graded(color_grading, &none);
        shows(&pixels, what, color_grading);
        rows.push(pixels);
    }
    let ungraded = &rows[0];
    for (got, color) in middles(ungraded).into_iter().zip(COLORS) {
        let want = color.to_array().map(encoded);
        let near = (got.iter().zip(want)).all(|(&g, w)| g.abs_diff(w) <= 1);
        assert!(near, "ungraded, {color} shows as {got:?}, not {want:?}");
    }
    for got in middles(&rows[1]) {
        assert!(got[0] == got[1] && got[1] == got[2], "{got:?} isn't gray");
    }
    let [r, _, b, _] = middles(&rows[8])[0];
    assert!(
        r > b + 4,
        "a warmer white balance makes mid gray {r} red and {b} blue"
    );
    let nearly = graded(
        ColorGrading {
            contrast: 1.0 + 1.0e-6,
            ..ColorGrading::IDENTITY
        },
        &none,
    );
    let differs = (nearly.iter().zip(ungraded)).filter(|(a, b)| a.abs_diff(**b) > 1);
    assert_eq!(
        differs.count(),
        0,
        "color grading a hair from the identity changes the view"
    );
    let gray_under_canvas = graded(
        ColorGrading {
            saturation: 0.0,
            ..ColorGrading::IDENTITY
        },
        &canvas,
    );
    let want = red.truncate().to_array().map(encoded);
    let got = pixel_at(&gray_under_canvas, WIDTH, [1, 1]);
    let near = (got.iter().zip(want)).all(|(&g, w)| g.abs_diff(w) <= 1);
    assert!(
        near,
        "the canvas's red is graded to {got:?}, not left {want:?}"
    );
    let [r, g, b, _] = middles(&gray_under_canvas)[0];
    assert!(r == g && g == b, "the world under the canvas isn't graded");
    shut_down(renderer);
    compare(
        "color_grading",
        WIDTH,
        HEIGHT * rows.len() as u32,
        &rows.concat(),
    );
}

/// PBR Neutral's dither breaks a gradient's bands and keeps its mean.
///
/// The gradient spans 2.3 steps of 8 bits. The dither makes many changes a row, not rounding's 2
/// band edges. It keeps each 16 columns' mean within a tenth of a step. Black and white stay exact.
fn dithering_keeps_a_gradients_mean_and_breaks_its_bands() {
    const WIDTH: u32 = 256;
    const HEIGHT: u32 = 64;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    // A unit to a pixel, from the view's middle.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let shade = |x: u32| 0.2 + 0.01 * (x as f32 + 0.5) / WIDTH as f32;
    // The gradient, or what PBR Neutral makes of it: the gradient 0.04 less.
    let gradient = |less: f32| {
        let mut draws = Draws::default();
        for x in 0..WIDTH {
            let at = Mat4::from_scale_rotation_translation(
                Vec3::new(1.0, HEIGHT as f32, 1.0),
                Quat::IDENTITY,
                Vec3::new(x as f32 + 0.5 - WIDTH as f32 / 2.0, 0.0, 0.0),
            );
            draws.push(square, flat, at, Vec3::splat(shade(x) - less).extend(1.0));
        }
        draws
    };
    let (drawn, mapped) = (gradient(0.0), gradient(0.04));
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &drawn);
    let data = RenderData {
        tonemapper: Tonemapper::PbrNeutral,
        ..stores.data(viewport, viewpoint, &drawn)
    };
    render_without_ui(&mut renderer, data);
    let dithered = frame_pixels(&mut renderer);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &mapped));
    let rounded = frame_pixels(&mut renderer);
    // Black, and 65,504, which PBR Neutral rolls off to within a millionth of white.
    let mut ends = Draws::default();
    for (x, gray) in [(-0.25, 0.0), (0.25, 65_504.0)] {
        let at = Mat4::from_scale_rotation_translation(
            Vec3::new(WIDTH as f32 / 2.0, HEIGHT as f32, 1.0),
            Quat::IDENTITY,
            Vec3::new(x * WIDTH as f32, 0.0, 0.0),
        );
        ends.push(square, flat, at, Vec3::splat(gray).extend(1.0));
    }
    let data = RenderData {
        tonemapper: Tonemapper::PbrNeutral,
        ..stores.data(viewport, viewpoint, &ends)
    };
    render_without_ui(&mut renderer, data);
    let ended = frame_pixels(&mut renderer);
    shut_down(renderer);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let want = if x < WIDTH / 2 { 0 } else { 255 };
            let got = pixel_at(&ended, WIDTH, [x, y]);
            assert_eq!(got, [want, want, want, 255], "dithered at ({x}, {y})");
        }
    }
    // How often each row's gray changes.
    let changes = |pixels: &[u8]| -> Vec<usize> {
        let gray = |x, y| pixel_at(pixels, WIDTH, [x, y])[1];
        let row = |y| (1..WIDTH).filter(|&x| gray(x, y) != gray(x - 1, y)).count();
        (0..HEIGHT).map(row).collect()
    };
    // Rounded, a row changes only at its bands' 2 edges, where the GPU's rounding may waver
    // between pixels.
    let banded = changes(&rounded).into_iter().max().expect("rows");
    assert!(banded <= 6, "rounded, a row changes {banded} times");
    let least = changes(&dithered).into_iter().min().expect("rows");
    assert!(least > 64, "dithered, a row changes only {least} times");
    // The gradient in 8-bit steps, sRGB-encoded.
    let exact = |x: u32| {
        let linear = shade(x) - 0.04;
        255.0 * (1.055 * math::libm::powf(linear, 1.0 / 2.4) - 0.055)
    };
    let mean_of = |pixels: &[u8], columns: std::ops::Range<u32>| {
        let sum: f32 = (columns.clone())
            .flat_map(|x| (0..HEIGHT).map(move |y| [x, y]))
            .map(|at| f32::from(pixel_at(pixels, WIDTH, at)[1]))
            .sum();
        sum / (columns.len() as u32 * HEIGHT) as f32
    };
    let mut rounding_strays = 0.0_f32;
    for start in (0..WIDTH).step_by(16) {
        let columns = start..start + 16;
        let want = columns.clone().map(exact).sum::<f32>() / 16.0;
        let got = mean_of(&dithered, columns.clone());
        assert!(
            (got - want).abs() < 0.1,
            "dithered, columns {columns:?} average {got}, not {want}"
        );
        rounding_strays = rounding_strays.max((mean_of(&rounded, columns) - want).abs());
    }
    assert!(
        rounding_strays > 0.2,
        "rounding keeps the mean within {rounding_strays}, which tells dithering nothing"
    );
}

/// A viewpoint of a unit to a pixel, from the middle of a view `height` pixels high.
fn pixel_viewpoint(height: u32) -> Viewpoint {
    Viewpoint {
        projection: Projection::Orthographic {
            height: height as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    }
}

/// Draws of `colors` as columns of even widths, left to right, over a view of `size` pixels seen
/// from [`pixel_viewpoint`].
fn columns(stores: &mut Stores, size: [u32; 2], colors: &[Vec3]) -> Draws {
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let [width, height] = size.map(|side| side as f32);
    let column = width / colors.len() as f32;
    let mut draws = Draws::default();
    for (i, color) in colors.iter().enumerate() {
        let middle = (i as f32 + 0.5) * column - width / 2.0;
        let at = Mat4::from_scale_rotation_translation(
            Vec3::new(column, height, 1.0),
            Quat::IDENTITY,
            Vec3::new(middle, 0.0, 0.0),
        );
        draws.push(square, flat, at, color.extend(1.0));
    }
    draws
}

/// A sprite of linear RGBA `color` on the canvas, over the pixels from `[x, y]`, the view's bottom
/// left first, `size` across and up.
fn canvas_sprite(canvas: &mut Draws, [x, y]: [f32; 2], size: [f32; 2], color: [f32; 4]) {
    let middle = Vec3::new(x + size[0] / 2.0, y + size[1] / 2.0, 0.0);
    let at = Mat4::from_translation(middle) * Mat4::from_scale(Vec3::new(size[0], size[1], 1.0));
    let color = Vec4::from(color);
    canvas.push_sprite(
        at,
        Sprite {
            color,
            ..Sprite::default()
        },
    );
}

/// A headless renderer's last frame in `space` as linear light, SDR's white at 1.
///
/// The frame showed `hdr`. ST 2084's and BT.2087's inverses decode HDR10.
fn frame_light(renderer: &mut Renderer, space: ColorSpace, hdr: Hdr) -> Vec<Vec3> {
    let pixels = frame_pixels(renderer);
    match space {
        ColorSpace::Srgb => {
            let decoded = |byte: u8| {
                let value = f32::from(byte) / 255.0;
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    math::libm::powf((value + 0.055) / 1.055, 2.4)
                }
            };
            let chunks = pixels.as_chunks::<4>().0.iter();
            chunks
                .map(|&[r, g, b, _]| Vec3::from([r, g, b].map(decoded)))
                .collect()
        }
        ColorSpace::ScRgb => {
            let white = hdr.paper_white / ColorSpace::SCRGB_ONE;
            let chunks = pixels.as_chunks::<8>().0.iter();
            chunks
                .map(|pixel| {
                    let at =
                        |i: usize| math::from_half(u16::from_le_bytes([pixel[i], pixel[i + 1]]));
                    Vec3::new(at(0), at(2), at(4)) / white
                })
                .collect()
        }
        ColorSpace::Hdr10 => {
            // In nits.
            let decoded = |code: u32| {
                let p = math::libm::powf(code as f32 / 1023.0, 1.0 / 78.84375);
                let ratio = (p - 0.835_937_5).max(0.0) / (18.851_563 - 18.6875 * p);
                10_000.0 * math::libm::powf(ratio, 1.0 / 0.159_301_76)
            };
            let chunks = pixels.as_chunks::<4>().0.iter();
            chunks
                .map(|&pixel| {
                    let word = u32::from_le_bytes(pixel);
                    let [r, g, b] = [0, 10, 20].map(|shift| decoded((word >> shift) & 1023));
                    let light = Vec3::new(
                        1.660_491 * r - 0.587_641 * g - 0.072_850 * b,
                        -0.124_550 * r + 1.132_9 * g - 0.008_349 * b,
                        -0.018_151 * r - 0.100_579 * g + 1.118_73 * b,
                    );
                    light / hdr.paper_white
                })
                .collect()
        }
    }
}

/// Black is 0 to the bit, in SDR, scRGB and HDR10, whatever is set.
///
/// It's black in the view, under a half black canvas and under an opaque one, through each
/// tonemapper, brightness and color vision, blurred or not. An OLED display then turns it off.
fn black_stays_0_whatever_the_display_is_set_to() {
    const SIZE: [u32; 2] = [32, 16];
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let viewpoint = pixel_viewpoint(SIZE[1]);
    let draws = columns(&mut stores, SIZE, &[Vec3::ZERO]);
    let mut canvas = Draws::default();
    canvas_sprite(&mut canvas, [0.0, 0.0], [8.0, 16.0], [0.0, 0.0, 0.0, 1.0]);
    canvas_sprite(&mut canvas, [8.0, 0.0], [8.0, 16.0], [0.0, 0.0, 0.0, 0.5]);
    let viewport = filling(SIZE);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    for space in [ColorSpace::Srgb, ColorSpace::ScRgb, ColorSpace::Hdr10] {
        renderer.set_offscreen_color_space(space);
        for tonemapper in Tonemapper::ALL {
            for brightness in [0.25, 1.0, 4.0] {
                for color_vision in ColorVision::ALL {
                    for view_blur in [0.0, 1.0] {
                        let display = DisplayOutput {
                            hdr: Some(Hdr::default()),
                            brightness,
                            color_vision,
                        };
                        let data = RenderData {
                            clear_color: [0.0, 0.0, 0.0, 1.0],
                            tonemapper,
                            display,
                            view_blur,
                            canvas: &canvas,
                            ..stores.data(viewport, viewpoint, &draws)
                        };
                        render_without_ui(&mut renderer, data);
                        let pixels = frame_pixels(&mut renderer);
                        let lit =
                            match space {
                                ColorSpace::Srgb => (pixels.as_chunks::<4>().0.iter())
                                    .any(|pixel| pixel[..3] != [0; 3]),
                                ColorSpace::ScRgb => (pixels.as_chunks::<8>().0.iter())
                                    .any(|pixel| pixel[..6] != [0; 6]),
                                // Alpha has the top 2 bits.
                                ColorSpace::Hdr10 => (pixels.as_chunks::<4>().0.iter())
                                    .any(|&pixel| u32::from_le_bytes(pixel) << 2 != 0),
                            };
                        assert!(
                            !lit,
                            "black isn't 0 in {space:?} through {tonemapper:?}, blurred by \
                             {view_blur}, with {display:?}"
                        );
                    }
                }
            }
        }
    }
    shut_down(renderer);
}

/// HDR shows SDR's mid-tones as SDR does, and rolls highlights off to the display's peak.
///
/// In scRGB and HDR10, at two paper whites and peaks:
///
/// - Up to each tonemapper's knee, gray shows as its SDR formula says, AgX's as its SDR frame.
/// - Past the knee, it brightens with the light, over SDR's. The brightest light reaches the peak,
///   and nothing of the view passes it.
/// - Without a tonemapper, light shows as drawn, up to the peak.
/// - The canvas's white shows at the paper white. What's brighter on it shows as bright as it's
///   drawn, past the peak too: a picture to set the peak by is brighter than the peak. SDR clamps
///   it at white.
fn hdr_keeps_sdrs_mid_tones_and_rolls_highlights_off_to_its_peak() {
    const GRAYS: [f32; 12] = [
        0.02, 0.05, 0.18, 0.5, 0.75, 1.0, 2.0, 4.0, 8.0, 16.0, 64.0, 65_504.0,
    ];
    const COLUMN: u32 = 8;
    const SIZE: [u32; 2] = [COLUMN * GRAYS.len() as u32, 16];
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let viewpoint = pixel_viewpoint(SIZE[1]);
    let draws = columns(&mut stores, SIZE, &GRAYS.map(Vec3::splat));
    // Along the bottom: white, then five times it.
    let mut canvas = Draws::default();
    canvas_sprite(&mut canvas, [0.0, 0.0], [16.0, 4.0], [1.0; 4]);
    canvas_sprite(&mut canvas, [16.0, 0.0], [16.0, 4.0], [5.0, 5.0, 5.0, 1.0]);
    let viewport = filling(SIZE);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut shown = |space, tonemapper, hdr| {
        renderer.set_offscreen_color_space(space);
        let data = RenderData {
            tonemapper,
            display: DisplayOutput {
                hdr: Some(hdr),
                ..DisplayOutput::default()
            },
            canvas: &canvas,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let light = frame_light(&mut renderer, space, hdr);
        let at = |x: u32, y: u32| light[(y * SIZE[0] + x) as usize];
        let grays: Vec<f32> = (0..GRAYS.len() as u32)
            .map(|i| {
                // The middle pixels' mean, as HDR10 is dithered.
                let pixels = (2..6).flat_map(|x| (2..10).map(move |y| [x, y]));
                let sum: f32 = pixels.map(|[x, y]| at(i * COLUMN + x, y).y).sum();
                sum / 32.0
            })
            .collect();
        (grays, [at(8, 14).y, at(24, 14).y])
    };
    let aces = |v: f32| {
        (v * (v + 0.024_578_6) - 0.000_090_537) / (v * (0.983_729 * v + 0.432_951) + 0.238_081)
    };
    let dim = Hdr {
        paper_white: 300.0,
        peak: 600.0,
        ..Hdr::default()
    };
    for hdr in [Hdr::default(), dim] {
        let headroom = hdr.peak / hdr.paper_white;
        for tonemapper in Tonemapper::ALL {
            let (sdr, clamped) = shown(ColorSpace::Srgb, tonemapper, hdr);
            assert_eq!(clamped, [1.0, 1.0], "SDR's canvas ends at white");
            for (space, tolerance) in [(ColorSpace::ScRgb, 0.002), (ColorSpace::Hdr10, 0.02)] {
                let what = format!("{space:?} through {tonemapper:?} with {hdr:?}");
                let (got, canvas) = shown(space, tonemapper, hdr);
                for (gray, (&got, &sdr)) in GRAYS.into_iter().zip(got.iter().zip(&sdr)) {
                    // What the tonemapper's formula shows the gray at, where this knows it.
                    let want = match tonemapper {
                        Tonemapper::PbrNeutral => {
                            let less = if gray < 0.08 {
                                gray - 6.25 * gray * gray
                            } else {
                                0.04
                            };
                            let (x, d) = (gray - less, headroom - 0.76);
                            let rolled = headroom - d * d / (x + d - 0.76);
                            Some(if x < 0.76 { x } else { rolled })
                        }
                        Tonemapper::Aces => (gray <= 1.0).then(|| aces(gray)),
                        Tonemapper::Agx => None,
                        Tonemapper::None => Some(gray.min(headroom)),
                    };
                    if let Some(want) = want {
                        assert!(
                            (got - want).abs() <= tolerance * want + 1e-4,
                            "{what}: {gray} shows at {got} times white, not {want}"
                        );
                    } else if gray <= 1.0 {
                        // SDR's frame is dithered in steps of 8 bits.
                        assert!(
                            (got - sdr).abs() <= 0.01 * sdr + 0.002,
                            "{what}: {gray} shows at {got} times white, and at {sdr} in SDR"
                        );
                    } else {
                        assert!(
                            got > sdr,
                            "{what}: {gray} shows at {got}, under SDR's {sdr}"
                        );
                    }
                }
                assert!(
                    got.is_sorted_by(|a, b| a < b) || tonemapper == Tonemapper::None,
                    "{what}: brighter light doesn't show brighter: {got:?}"
                );
                let most = got[GRAYS.len() - 1];
                // Two of HDR10's codes are 0.9% apart here. GPUs round light between them either
                // way.
                let over = match space {
                    ColorSpace::Hdr10 => 1.009,
                    _ => 1.005,
                };
                assert!(
                    (0.99 * headroom..=over * headroom).contains(&most),
                    "{what}: the brightest light shows at {most} times white, not {headroom}"
                );
                for (light, want) in canvas.into_iter().zip([1.0, 5.0]) {
                    assert!(
                        (light - want).abs() <= tolerance * want,
                        "{what}: the canvas's {want} shows at {light} times the paper white"
                    );
                }
            }
        }
    }
    shut_down(renderer);
}

/// Each color vision parts two colors its eye confuses, and leaves every gray as it is.
///
/// The colors are as far apart to that eye as Machado's matrices say. Grays stay to the bit in SDR
/// and scRGB, past white too.
fn color_visions_part_confused_colors_and_keep_grays() {
    const SIZE: [u32; 2] = [128, 16];
    // Machado, Oliveira and Fernandes's, as shaders/tonemap.slang has them, with a pair nearly
    // alike to each eye.
    let visions = [
        (
            ColorVision::Protanopia,
            [
                Vec3::new(0.152_286, 1.052_583, -0.204_868),
                Vec3::new(0.114_503, 0.786_281, 0.099_216),
                Vec3::new(-0.003_882, -0.048_116, 1.051_998),
            ],
            [Vec3::new(0.6, 0.15, 0.1), Vec3::new(0.25, 0.2, 0.1)],
        ),
        (
            ColorVision::Deuteranopia,
            [
                Vec3::new(0.367_322, 0.860_646, -0.227_968),
                Vec3::new(0.280_085, 0.672_501, 0.047_413),
                Vec3::new(-0.011_820, 0.042_940, 0.968_881),
            ],
            [Vec3::new(0.6, 0.15, 0.1), Vec3::new(0.0, 0.4, 0.075)],
        ),
        (
            ColorVision::Tritanopia,
            [
                Vec3::new(1.255_528, -0.076_749, -0.178_779),
                Vec3::new(-0.078_411, 0.930_809, 0.147_602),
                Vec3::new(0.004_733, 0.691_367, 0.303_900),
            ],
            [Vec3::new(0.1, 0.3, 0.7), Vec3::new(0.05, 0.375, 0.35)],
        ),
    ];
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let viewpoint = pixel_viewpoint(SIZE[1]);
    let viewport = filling(SIZE);
    // 0 to twice white, so half of them are past it.
    let grays: Vec<Vec3> = (0..64).map(|i| Vec3::splat(i as f32 / 31.5)).collect();
    let gray_draws = columns(&mut stores, SIZE, &grays);
    let pairs = visions.map(|(.., pair)| columns(&mut stores, SIZE, &pair));
    let hdr = Hdr::default();
    let mut show = |renderer: &mut Renderer, space, color_vision, draws: &Draws| {
        renderer.set_offscreen_color_space(space);
        settle(renderer, &mut stores, viewport, viewpoint, draws);
        let data = RenderData {
            display: DisplayOutput {
                hdr: Some(hdr),
                color_vision,
                ..DisplayOutput::default()
            },
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(renderer, data);
    };
    for space in [ColorSpace::Srgb, ColorSpace::ScRgb] {
        show(&mut renderer, space, ColorVision::Off, &gray_draws);
        let off = frame_pixels(&mut renderer);
        for (vision, ..) in visions {
            show(&mut renderer, space, vision, &gray_draws);
            let on = frame_pixels(&mut renderer);
            assert!(off == on, "{vision:?} changes grays in {space:?}");
        }
    }
    for ((vision, sees, pair), draws) in visions.into_iter().zip(&pairs) {
        let seen = |[a, b]: [Vec3; 2]| {
            let eye = |color: Vec3| Vec3::from(sees.map(|row| row.dot(color)));
            (eye(a) - eye(b)).length()
        };
        // The middles of the two columns.
        let mut shown = |vision| {
            show(&mut renderer, ColorSpace::Srgb, vision, draws);
            let light = frame_light(&mut renderer, ColorSpace::Srgb, hdr);
            [light[32], light[96]]
        };
        let off = shown(ColorVision::Off);
        assert!(
            (off[0] - pair[0]).length() < 0.01 && (off[1] - pair[1]).length() < 0.01,
            "off, {pair:?} shows as {off:?}"
        );
        let (before, after) = (seen(off), seen(shown(vision)));
        assert!(
            before < 0.07 && after > 0.25,
            "{vision:?}'s eye sees {pair:?} {before} apart uncorrected, and {after} corrected"
        );
    }
    shut_down(renderer);
}

/// The player's brightness bends the mid-tones, the view's and the canvas's alike.
///
/// - Each color's brightest channel is raised to 1 over it, and the hue stays.
/// - Black, white and HDR's light past white stay.
/// - A brightness of 1, or none that's finite, changes no byte under any tonemapper.
/// - A tool's view of an image shows without it.
fn brightness_bends_the_mid_tones_alone() {
    const SIZE: [u32; 2] = [128, 16];
    const COLUMN: u32 = 32;
    let brown = Vec3::new(0.4, 0.2, 0.1);
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let viewpoint = pixel_viewpoint(SIZE[1]);
    let colors = [Vec3::ZERO, brown, Vec3::ONE, Vec3::splat(3.0)];
    let draws = columns(&mut stores, SIZE, &colors);
    // The view's brown, over the bottom of its black.
    let mut canvas = Draws::default();
    let [r, g, b] = brown.to_array();
    canvas_sprite(&mut canvas, [0.0, 0.0], [32.0, 4.0], [r, g, b, 1.0]);
    let viewport = filling(SIZE);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let hdr = Hdr::default();
    let mut render = |renderer: &mut Renderer, brightness, tonemapper, view_mode| {
        let data = RenderData {
            tonemapper,
            display: DisplayOutput {
                hdr: Some(hdr),
                brightness,
                ..DisplayOutput::default()
            },
            canvas: &canvas,
            view_mode,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(renderer, data);
    };
    for (space, past) in [(ColorSpace::Srgb, 1.0), (ColorSpace::ScRgb, 3.0)] {
        renderer.set_offscreen_color_space(space);
        for brightness in [0.5, 1.0, 2.0] {
            render(&mut renderer, brightness, Tonemapper::None, None);
            let light = frame_light(&mut renderer, space, hdr);
            let at = |x: u32, y: u32| light[(y * SIZE[0] + x) as usize];
            let bent = brown * (math::libm::powf(0.4, 1.0 / brightness) / 0.4);
            let wants = [Vec3::ZERO, bent, Vec3::ONE, Vec3::splat(past)];
            let column = |i: usize| at(i as u32 * COLUMN + 16, 4);
            let shown = (wants.into_iter().enumerate())
                .map(|(i, want)| (column(i), want))
                .chain([(at(16, 14), bent)]);
            for (got, want) in shown {
                assert!(
                    (got - want).abs().max_element() <= 0.005 * past,
                    "at a brightness of {brightness}, {space:?} shows {got}, not {want}"
                );
            }
        }
    }
    renderer.set_offscreen_color_space(ColorSpace::Srgb);
    for tonemapper in Tonemapper::ALL {
        render(&mut renderer, 1.0, tonemapper, None);
        let unset = frame_pixels(&mut renderer);
        render(&mut renderer, f32::NAN, tonemapper, None);
        let nan = frame_pixels(&mut renderer);
        assert!(unset == nan, "{tonemapper:?} shows NaN's brightness");
        render(&mut renderer, 2.0, tonemapper, None);
        let brighter = frame_pixels(&mut renderer);
        assert!(unset != brighter, "{tonemapper:?} shows no brightness");
    }
    let image = Some(ViewMode::Image("view colors"));
    render(&mut renderer, 1.0, Tonemapper::None, image);
    let unset = frame_pixels(&mut renderer);
    render(&mut renderer, 2.0, Tonemapper::None, image);
    assert!(
        unset == frame_pixels(&mut renderer),
        "an image a tool reads shows the player's brightness"
    );
    shut_down(renderer);
}

/// A blurred view is out of focus: an edge spreads as a Gaussian does, as wide as asked.
///
/// - At each blur, the edge's spread is that share of a 40th of the view's shorter side, 6 pixels.
///   At 1, its profile is the Gaussian's, rising pixel by pixel without a step or a kink.
/// - Detail is gone rather than glowing: stripes of 4 pixels are even.
/// - An even color stays, and so does the canvas, sharp.
/// - 0, less and NaN change no byte, and make none of the blur's images.
/// - It holds under TAA at half the render scale, and is dithered without a tonemapper.
fn a_view_blur_is_a_soft_defocus() {
    const SIZE: [u32; 2] = [320, 240];
    const WIDEST: f32 = 6.0;
    // scRGB then holds light as it is.
    let hdr = Hdr {
        paper_white: ColorSpace::SCRGB_ONE,
        peak: 1_000.0,
        ..Hdr::default()
    };
    let display = DisplayOutput {
        hdr: Some(hdr),
        ..DisplayOutput::default()
    };
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let viewpoint = pixel_viewpoint(SIZE[1]);
    let viewport = filling(SIZE);
    let edge = columns(&mut stores, SIZE, &[Vec3::ZERO, Vec3::splat(0.8)]);
    let stripes: Vec<Vec3> = (0..80).map(|i| Vec3::splat((i % 2) as f32)).collect();
    let stripes = columns(&mut stores, SIZE, &stripes);
    let even = columns(&mut stores, SIZE, &[Vec3::new(0.3, 0.5, 0.05)]);
    // Over the view's middle 8 pixels, along its bottom.
    let mut canvas = Draws::default();
    canvas_sprite(&mut canvas, [156.0, 0.0], [8.0, 8.0], [1.0; 4]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &even);
    renderer.set_offscreen_color_space(ColorSpace::ScRgb);
    let mut row = |renderer: &mut Renderer, draws: &Draws, view_blur, y: u32| -> Vec<Vec3> {
        let data = RenderData {
            display,
            view_blur,
            canvas: &canvas,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(renderer, data);
        let start = (y * SIZE[0]) as usize;
        frame_light(renderer, ColorSpace::ScRgb, hdr)[start..start + SIZE[0] as usize].to_vec()
    };
    // The blur weighs light by 1 over 1 plus its brightest channel, so the edge is even in that.
    let weighed = |light: f32| light / (1.0 + light);
    for blur in [0.1, 0.25, 0.5, 0.75, 1.0] {
        let shown = row(&mut renderer, &edge, blur, 100);
        let profile: Vec<f32> = shown
            .iter()
            .map(|light| weighed(light.y) / weighed(0.8))
            .collect();
        // Each step's share of the rise, at the boundary between two pixels.
        let steps: Vec<(f32, f32)> = (1..)
            .zip(profile.windows(2))
            .map(|(x, pair)| (x as f32, pair[1] - pair[0]))
            .collect();
        let risen: f32 = steps.iter().map(|(_, step)| step).sum();
        let middle: f32 = steps.iter().map(|(x, step)| x * step).sum::<f32>() / risen;
        let variance: f32 = (steps.iter())
            .map(|(x, step)| (x - middle) * (x - middle) * step)
            .sum::<f32>()
            / risen;
        let (got, want) = (math::libm::sqrtf(variance), blur * WIDEST);
        assert!(
            (got - want).abs() < 0.05 * want + 0.05 && (middle - 160.0).abs() < 0.05,
            "a blur of {blur} spreads the edge at {middle} by {got} pixels, not {want}"
        );
        assert!(
            steps.iter().all(|&(_, step)| step > -1e-3),
            "a blur of {blur} doesn't rise across the edge"
        );
        if blur == 1.0 {
            for (x, &got) in (0..).zip(&profile) {
                let deviations = (x as f32 + 0.5 - 160.0) / WIDEST;
                let want = 0.5 * (1.0 + math::libm::erff(deviations / SQRT_2));
                // Two levels' mix, which is near a Gaussian but not one.
                assert!(
                    (got - want).abs() < 0.03,
                    "the edge is {got} risen at {x}, not a Gaussian's {want}"
                );
            }
            // The Gaussian's slope turns by at most 0.24 over its variance, a pixel.
            let kink = (steps.windows(2))
                .map(|pair| (pair[1].1 - pair[0].1).abs())
                .fold(0.0, f32::max);
            assert!(
                kink < 0.02,
                "the edge's slope turns by {kink} within a pixel"
            );
        }
    }
    let striped = row(&mut renderer, &stripes, 1.0, 100);
    let inner = striped[40..280].iter().map(|light| light.y);
    let (least, most) = inner.fold((f32::MAX, f32::MIN), |(least, most), light| {
        (least.min(light), most.max(light))
    });
    assert!(
        most - least < 0.01,
        "blurred, stripes still range from {least} to {most}"
    );
    for (x, light) in row(&mut renderer, &even, 1.0, 100).into_iter().enumerate() {
        let want = Vec3::new(0.3, 0.5, 0.05);
        assert!(
            (light - want).abs().max_element() < 0.002,
            "blurred, {want} shows as {light} at {x}"
        );
    }
    let over = row(&mut renderer, &edge, 1.0, 236);
    for (x, light) in (150..170).zip(&over[150..170]) {
        let on_canvas = (156..164).contains(&x);
        assert_eq!(light.y == 1.0, on_canvas, "{light} on the canvas at {x}");
    }

    renderer.set_offscreen_color_space(ColorSpace::Srgb);
    let mut render = |renderer: &mut Renderer, view_blur, antialiasing, render_scale| {
        let data = RenderData {
            view_blur,
            antialiasing,
            render_scale,
            canvas: &canvas,
            list_images: true,
            ..stores.data(viewport, viewpoint, &edge)
        };
        render_without_ui(renderer, data);
        let blurs = (renderer.images().iter()).any(|image| image.name.starts_with("view blur"));
        (frame_pixels(renderer), blurs)
    };
    let (sharp, made) = render(&mut renderer, 0.0, Antialiasing::None, 1.0);
    assert!(!made, "a view without a blur makes the blur's images");
    for none in [-1.0, f32::NAN] {
        let (pixels, made) = render(&mut renderer, none, Antialiasing::None, 1.0);
        assert!(
            pixels == sharp && !made,
            "a blur of {none} changes the view"
        );
    }
    let (blurred, made) = render(&mut renderer, 1.0, Antialiasing::None, 1.0);
    assert!(made, "a blurred view makes the blur's images");
    let rows = |pixels: &[u8], y: u32| region(pixels, SIZE[0], [0, y], [SIZE[0], 1]);
    assert!(
        (100..104).any(|y| rows(&blurred, y) != rows(&blurred, y + 1)),
        "a blurred view isn't dithered without a tonemapper"
    );
    // At half the scale, the blur is the same share of the view.
    for _ in 0..8 {
        let (scaled, _) = render(&mut renderer, 1.0, Antialiasing::Taa, 0.5);
        for x in [100, 150, 160, 170, 220] {
            let (got, want) = (
                pixel_at(&scaled, SIZE[0], [x, 100]),
                pixel_at(&blurred, SIZE[0], [x, 100]),
            );
            assert!(
                got[1].abs_diff(want[1]) <= 6,
                "at half the scale, {got:?} at {x}, not {want:?}"
            );
        }
    }
    shut_down(renderer);
}

/// Without a tonemapper, what a translucent canvas covers is dithered, and flat colors aren't.
///
/// A gradient of the canvas's alpha over black, 13 steps of 8 bits wide, changes many times a row
/// rather than at its bands' edges, and keeps its mean. The bare view keeps its colors, and so does
/// an opaque canvas those of 8 bits.
fn a_translucent_canvas_is_dithered_without_a_tonemapper() {
    const SIZE: [u32; 2] = [256, 64];
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let viewpoint = pixel_viewpoint(SIZE[1]);
    let viewport = filling(SIZE);
    // Black above, where the gradient is. Gray along the bottom 16 rows.
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let mut draws = Draws::default();
    let gray = Vec4::new(0.2, 0.2, 0.2, 1.0);
    let bottom = Mat4::from_scale_rotation_translation(
        Vec3::new(256.0, 16.0, 1.0),
        Quat::IDENTITY,
        Vec3::new(0.0, -24.0, 0.0),
    );
    draws.push(square, flat, bottom, gray);
    let alpha = |x: u32| 0.01 + 0.01 * (x as f32 + 0.5) / SIZE[0] as f32;
    let mut canvas = Draws::default();
    for x in 0..SIZE[0] {
        let color = [1.0, 1.0, 1.0, alpha(x)];
        canvas_sprite(&mut canvas, [x as f32, 32.0], [1.0, 32.0], color);
    }
    let light = math::libm::powf((124.0 / 255.0 + 0.055) / 1.055, 2.4);
    let opaque = [light, light, light, 1.0];
    canvas_sprite(&mut canvas, [0.0, 16.0], [256.0, 16.0], opaque);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let data = RenderData {
        clear_color: [0.0, 0.0, 0.0, 1.0],
        canvas: &canvas,
        ..stores.data(viewport, viewpoint, &draws)
    };
    render_without_ui(&mut renderer, data);
    let pixels = frame_pixels(&mut renderer);
    shut_down(renderer);
    let at = |x, y| pixel_at(&pixels, SIZE[0], [x, y]);
    // Rows count from the top.
    for y in 0..32 {
        let changes = (1..SIZE[0]).filter(|&x| at(x, y) != at(x - 1, y)).count();
        assert!(changes > 64, "row {y} changes only {changes} times");
    }
    for start in (0..SIZE[0]).step_by(16) {
        let columns = start..start + 16;
        let exact = |x: u32| 255.0 * (1.055 * math::libm::powf(alpha(x), 1.0 / 2.4) - 0.055);
        let want = columns.clone().map(exact).sum::<f32>() / 16.0;
        let sum: f32 = (columns.clone())
            .flat_map(|x| (0..32).map(move |y| [x, y]))
            .map(|[x, y]| f32::from(at(x, y)[1]))
            .sum();
        let got = sum / (16.0 * 32.0);
        assert!(
            (got - want).abs() < 0.1,
            "columns {columns:?} average {got}, not {want}"
        );
    }
    for y in 32..SIZE[1] {
        for x in 0..SIZE[0] {
            assert_eq!(at(x, y), [124, 124, 124, 255], "at ({x}, {y})");
        }
    }
}

/// A UI's dark shades have no bands: a panel's shade, a glow and a shadow, over daylight and over a
/// page that covers the view, in 8 bits and in HDR10, with a tonemapper and without.
///
/// - Each 8 columns average what the shade is there: to a tenth of a step in 8 bits, and to a fifth
///   in HDR10, which GPUs encode less exactly. A band is half a step off at its edges.
/// - The same page again is the same to the bit, so a still one doesn't crawl.
fn dark_shades_have_no_bands() {
    const SIZE: [u32; 2] = [1024, 256];
    const ACROSS: u32 = 8;
    const DAYLIGHT: f32 = 0.79;
    const PAGE: f32 = 0.006;
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let viewpoint = pixel_viewpoint(SIZE[1]);
    let viewport = filling(SIZE);
    let draws = columns(&mut stores, SIZE, &[Vec3::splat(DAYLIGHT)]);
    let eased = |t: f32| {
        let t = t.clamp(0.0, 1.0);
        t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
    };
    let gray = |light: f32, alpha: f32| Vec3::splat(light).extend(alpha);
    let size = SIZE.map(|side| side as f32);
    // Taller than the view, so only its sides fade.
    let soft = |color: Vec4| Panel {
        softness: size[0] / 2.0,
        ..Panel::plain(Vec2::new(size[0], 8.0 * size[0]), color)
    };
    let across = |left: Vec4, right: Vec4| Panel::across(size.into(), left, right);
    let page = |light: f32| across(gray(light, 1.0), gray(light, 1.0));
    // How far in from the nearer side, of half the width.
    let inward = |x: f32| eased(2.0 * x.min(1.0 - x));
    // The panels of each shade, and its light a share of the way across, over daylight.
    type Light<'a> = &'a dyn Fn(f32, f32) -> f32;
    let shades: [(&str, Vec<Panel>, Light<'_>); 4] = [
        (
            "a shade over daylight",
            vec![across(gray(0.0, 1.0), gray(0.0, 0.9))],
            &|x, day| day * 0.1 * eased(x),
        ),
        (
            "a page's own shade",
            vec![across(gray(0.0, 1.0), gray(PAGE, 1.0))],
            &|x, _| PAGE * eased(x),
        ),
        (
            "a glow on a black page",
            vec![page(0.0), soft(gray(1.0, PAGE))],
            &|x, _| PAGE * inward(x),
        ),
        (
            "a shadow on a page",
            vec![page(PAGE), soft(gray(0.0, 1.0))],
            &|x, _| PAGE * (1.0 - inward(x)),
        ),
    ];
    let canvases: Vec<Draws> = (shades.iter())
        .map(|(_, panels, _)| {
            let mut canvas = Draws::default();
            let middle = Vec3::new(size[0] / 2.0, size[1] / 2.0, 0.0);
            for panel in panels {
                let at = Mat4::from_translation(middle);
                canvas.push_panel(&mut stores.shaders, at, panel);
            }
            canvas
        })
        .collect();
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let hdr = Hdr::default();
    let spaces = [
        (ColorSpace::Srgb, 255.0, 0.1),
        (ColorSpace::Hdr10, 1023.0, 0.2),
    ];
    for (space, steps, tolerance) in spaces {
        renderer.set_offscreen_color_space(space);
        // What the output holds `light` as, in its steps.
        let encoded = |light: f32| match space {
            ColorSpace::Hdr10 => {
                let p = math::libm::powf(light * hdr.paper_white / 10_000.0, 0.159_301_76);
                let ratio = (0.835_937_5 + 18.851_563 * p) / (1.0 + 18.6875 * p);
                steps * math::libm::powf(ratio, 78.84375)
            }
            _ if light <= 0.003_130_8 => steps * light * 12.92,
            _ => steps * (1.055 * math::libm::powf(light, 1.0 / 2.4) - 0.055),
        };
        for tonemapper in [Tonemapper::None, Tonemapper::PbrNeutral] {
            let day = match tonemapper {
                Tonemapper::None => DAYLIGHT,
                _ => DAYLIGHT - 0.04,
            };
            for ((name, _, light), canvas) in shades.iter().zip(&canvases) {
                let mut render = || {
                    let data = RenderData {
                        tonemapper,
                        display: DisplayOutput {
                            hdr: Some(hdr),
                            ..DisplayOutput::default()
                        },
                        canvas,
                        ..stores.data(viewport, viewpoint, &draws)
                    };
                    render_without_ui(&mut renderer, data);
                    frame_pixels(&mut renderer)
                };
                let pixels = render();
                let what = format!("{name} in {space:?} through {tonemapper:?}");
                assert!(pixels == render(), "{what} changes as it rests");
                let held = |x: u32, y: u32| {
                    let pixel = pixel_at(&pixels, SIZE[0], [x, y]);
                    match space {
                        ColorSpace::Hdr10 => (u32::from_le_bytes(pixel) >> 10) & 1023,
                        _ => u32::from(pixel[1]),
                    }
                };
                let wanted = |x: u32| encoded(light((x as f32 + 0.5) / size[0], day));
                for start in (0..SIZE[0]).step_by(ACROSS as usize) {
                    let columns = start..start + ACROSS;
                    let want = columns.clone().map(wanted).sum::<f32>() / ACROSS as f32;
                    let at = columns.flat_map(|x| (0..SIZE[1]).map(move |y| (x, y)));
                    let sum: u32 = at.map(|(x, y)| held(x, y)).sum();
                    let got = sum as f32 / (ACROSS * SIZE[1]) as f32;
                    assert!(
                        (got - want).abs() < tolerance,
                        "{what} averages step {got} from column {start}, not {want}"
                    );
                }
            }
        }
    }
    shut_down(renderer);
}

/// How many frames draw a still blurred view before it's kept: `SETTLED` in src/kept_view.rs.
const SETTLED: u64 = 128;

/// A world for the tests of kept views: a ball over a floor of mirrors, in a sun's shadow, with a
/// burst of particles, and everything that accumulates over frames.
struct Held {
    renderer: Renderer,
    stores: Stores,
    ball: MeshDraw,
    /// What every frame picks.
    picks: &'static [PixelPick],
    /// Whether frames meter their view for auto exposure. [`Held::stream`] turns it off.
    metering: bool,
}

/// What a frame of [`Held`] shows.
#[derive(Clone, Copy, Debug, PartialEq)]
struct HeldFrame {
    size: [u32; 2],
    /// The frame of the world's it's at, which moves the ball, the view and the particles.
    at: u32,
    view_blur: f32,
    render_scale: f32,
    display: DisplayOutput,
}

impl HeldFrame {
    fn first() -> Self {
        Self {
            size: [192, 128],
            at: 0,
            view_blur: 0.0,
            render_scale: 1.0,
            display: DisplayOutput::default(),
        }
    }
}

impl Held {
    fn new(picks: &'static [PixelPick]) -> Self {
        let [width, height] = HeldFrame::first().size;
        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [128, 64], |x, y| {
            let shade = 0.2 + 0.6 * (x / 8 % 2) as f32;
            [shade, 0.5 * shade, 1.0 - y as f32 / 64.0]
        });
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        stores.lights = vec![RenderLight {
            kind: RenderLightKind::Directional,
            position: Vec3::ZERO,
            direction: Vec3::new(-0.4, -1.0, -0.3).normalize(),
            color: Vec3::splat(PI),
            range: None,
            shadow_distance: Some(20.0),
        }];
        let square = model_square(&mut stores.meshes);
        let sphere = sphere(&mut stores.meshes, 0.5, 24, 48);
        let mut draw = |mesh, color, workflow| {
            let material = stores.materials.add(&Material {
                base_color: color,
                workflow,
                ..Material::default()
            });
            MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders)
        };
        let floor = draw(square, Vec4::new(0.9, 0.9, 0.9, 1.0), metallic(1.0, 0.1));
        let wall = draw(square, Vec4::new(0.1, 0.2, 0.85, 1.0), metallic(0.0, 0.5));
        let ball = draw(sphere, Vec4::new(0.8, 0.1, 0.1, 1.0), metallic(0.0, 0.4));
        let lying = Quat::from_rotation_x(-FRAC_PI_2);
        let lying =
            Mat4::from_scale_rotation_translation(Vec3::new(8.0, 8.0, 1.0), lying, Vec3::ZERO);
        stores.scene.set(0, lying, &floor, 1);
        let standing = Mat4::from_translation(Vec3::new(1.6, 0.8, -1.2));
        let standing = standing * Mat4::from_scale(Vec3::new(1.0, 1.6, 1.0));
        stores.scene.set(1, standing, &wall, 2);
        Self {
            renderer: renderer(width, height),
            stores,
            ball,
            picks,
            metering: true,
        }
    }

    /// Renders `frame` under `canvas`, or a square, and picks `picks` besides its own.
    fn render_over(&mut self, frame: HeldFrame, canvas: Option<&Draws>, picks: &[PixelPick]) {
        let HeldFrame {
            size,
            at,
            view_blur,
            render_scale,
            display,
        } = frame;
        let time = at as f32 / 60.0;
        let mut draws = Draws::default();
        draws.draw_scene();
        let rolling = Vec3::new(-1.2 + time, 0.5, -1.0);
        draws.push_draw(Mat4::from_translation(rolling), &self.ball, 3);
        let place = Mat4::from_translation(Vec3::new(0.6, 1.4, -0.5));
        draws.push_particles(Particles {
            id: 9,
            fresh: false,
            most: 64,
            now: f64::from(at),
            tick: 1.0 / 60.0,
            births: Births::none(place),
            bursts: Bursts {
                count: u32::from(at == 1),
                size: 40,
                time: 1.0,
                ..Bursts::none(place)
            },
            emission: Emission {
                shape: EmitterShape::Sphere { radius: 0.6 },
                speed: [0.1, 0.3],
                lifetime: [4.0; 2],
                spin: [0.0; 2],
                acceleration: Vec3::ZERO,
                drag: 0.0,
                size: [0.3; 2],
                color: [Vec4::new(0.9, 0.7, 0.1, 0.9); 2],
                texture: None,
                cells: [1, 1],
                additive: false,
                stretch: 0.0,
                softness: 0.0,
            },
        });
        let mut square = Draws::default();
        canvas_sprite(
            &mut square,
            [20.0, 20.0],
            [40.0, 24.0],
            [0.9, 0.5, 0.1, 0.5],
        );
        let picks = [self.picks, picks].concat();
        let viewpoint = Viewpoint {
            position: DVec3::new(f64::from(time) * 0.5, 1.2, 4.0),
            rotation: Quat::from_rotation_x(-0.2),
            projection: Projection::Perspective {
                fov: PI / 3.0,
                near: 0.1,
            },
        };
        let data = RenderData {
            tonemapper: Tonemapper::PbrNeutral,
            antialiasing: Antialiasing::Taa,
            auto_exposure: self.metering.then(|| AutoExposure {
                min: -4.0,
                ..AutoExposure::default()
            }),
            ambient_occlusion: Some(AmbientOcclusion::default()),
            reflections: Some(Reflections::default()),
            motion_blur: Some(MotionBlur::default()),
            bloom: 0.1,
            time,
            view_blur,
            render_scale,
            display,
            canvas: canvas.unwrap_or(&square),
            picks: &picks,
            ..self.stores.data(filling(size), viewpoint, &draws)
        };
        render_without_ui(&mut self.renderer, data);
    }

    fn render(&mut self, frame: HeldFrame) {
        self.render_over(frame, None, &[]);
    }

    /// Renders `frame` until everything is drawable, in a multiple of 8 frames, without metering.
    ///
    /// Frames before that draw no world, and how many they are depends on when the assets stream
    /// in, which differs between worlds and runs. A world that metered them would start its
    /// exposure from a different mean, and its cycles of 8 frames, the antialiasing's offsets and
    /// the occlusion's noise, would start at a different frame. So the worlds of a test stream
    /// first, and then meter and cycle alike.
    fn stream(&mut self, frame: HeldFrame) {
        self.metering = false;
        for drawn in 1..=200 {
            self.render(frame);
            self.pixels();
            if drawn % 8 == 0 && self.renderer.streaming().is_empty() {
                self.metering = true;
                return;
            }
        }
        panic!("the assets never streamed in");
    }

    /// Renders `frame`, and returns whether the view was kept for it.
    fn keeps(&mut self, frame: HeldFrame) -> bool {
        let before = self.renderer.frames_kept();
        self.render(frame);
        self.renderer.frames_kept() > before
    }

    fn pixels(&mut self) -> Vec<u8> {
        frame_pixels(&mut self.renderer)
    }
}

/// The most any channel of two frames' pixels differ by.
fn apart(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len());
    (a.iter().zip(b))
        .map(|(&a, &b)| a.abs_diff(b))
        .max()
        .unwrap_or(0)
}

/// A blurred view whose inputs stay is kept, and shows as one that frames go on drawing.
///
/// Three renderers play [`Held`]'s world. Then it holds behind a blur. One renderer keeps the view
/// after [`SETTLED`] frames. The others never do, because they pick every frame. One of them goes
/// on drawing the held world. The other holds it only for the frames the first drew.
///
/// - Each frame kept shows within 3 levels of the one drawn.
/// - Once the world goes on, sharp, the first frame and those after are within 1 level of the
///   shorter pause's, but for a few pixels. So what accumulates over frames goes on as if the
///   frames kept hadn't been. A kept view holds its exposure's last metered mean, where a drawn one
///   re-meters its jittered frames, and antialiasing turns that difference of about 1e-5 into a few
///   levels on a few edge pixels.
/// - The frames kept let go of no memory, and those after take what the frames before the pause
///   took. A frame of a world that moves takes more than a still one: a scratch shadow map.
fn a_still_blurred_view_is_kept_and_goes_on_as_if_drawn() {
    const PLAYED: u32 = 24;
    // After the resume, the pixels that may be off by more than 1 level, and by how much. On an
    // RTX 4090 at most 2 pixels are off, by at most 3 levels. On an Apple M5 Max, by meshlets, 2
    // are, one of them by up to 6: the same pixel each frame, which is off by 5 with no light
    // casting shadows, and as much with the shadow maps kept as with each drawn afresh every
    // frame. A resume that loses what accumulates moves thousands of pixels.
    const RESUME_OFF: usize = 16;
    const RESUME_MOST: u8 = 8;
    // Past the frames after which a graph frees images left undeclared. Odd, because the images
    // that frames write and read by turns must go on in turn.
    const KEPT: u64 = 129;
    const PICK: &[PixelPick] = &[PixelPick {
        tag: 1,
        pixel: [0, 0],
    }];
    let (mut keeping, mut drawing) = (Held::new(&[]), Held::new(PICK));
    let mut shorter = Held::new(PICK);
    let mut frame = HeldFrame::first();
    for world in [&mut keeping, &mut drawing, &mut shorter] {
        world.stream(frame);
        for _ in 0..8 {
            world.render(frame);
        }
        assert!(world.renderer.streaming().is_empty());
        for at in 1..=PLAYED {
            world.render(HeldFrame { at, ..frame });
        }
    }
    let played = keeping.renderer.transient_bytes();
    (frame.at, frame.view_blur) = (PLAYED, 1.0);
    // The first frame finds that the blur changed, and the next copies the draws to compare with.
    for held in 0..=SETTLED {
        assert!(!keeping.keeps(frame), "kept after {held} frames");
        drawing.render(frame);
        shorter.render(frame);
    }
    let bytes = keeping.renderer.transient_bytes();
    for held in 0..KEPT {
        assert!(keeping.keeps(frame), "drawn after {held} frames kept");
        drawing.render(frame);
        let most = apart(&keeping.pixels(), &drawing.pixels());
        assert!(most <= 3, "{most} levels off after {held} frames kept");
        assert_eq!(keeping.renderer.transient_bytes(), bytes, "memory held");
    }
    assert_eq!(drawing.renderer.frames_kept(), 0, "a pick needs the IDs");
    frame.view_blur = 0.0;
    for after in 1..=24 {
        frame.at += 1;
        assert!(!keeping.keeps(frame), "kept, though the world goes on");
        shorter.render(frame);
        let (kept, drawn) = (keeping.pixels(), shorter.pixels());
        let most = apart(&kept, &drawn);
        let off = (kept.chunks(4).zip(drawn.chunks(4)))
            .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 1))
            .count();
        assert!(
            off <= RESUME_OFF && most <= RESUME_MOST,
            "frame {after} after: {off} pixels off by more than 1, the most {most} levels"
        );
        assert_eq!(keeping.renderer.transient_bytes(), played, "memory");
    }
    for world in [keeping, drawing, shorter] {
        shut_down(world.renderer);
    }
}

/// A kept view is drawn again for what would show otherwise, and only then.
///
/// src/kept_view.rs tests each input it compares. Here a renderer that keeps the view shows what
/// one that always draws it shows, within 3 levels, as these change behind the pause:
///
/// - the canvas, the display's brightness, and HDR: the view stays kept;
/// - a pick: one frame draws the view, answers as it should, and the next keeps it at once;
/// - the window's size, and the render scale: the view is drawn until it settles;
/// - a blur of 0, as a page of graphics settings asks for: every frame draws it.
fn a_kept_view_is_drawn_again_once_it_would_differ() {
    const PICK: PixelPick = PixelPick {
        tag: 1,
        pixel: [0, 0],
    };
    let hdr = Hdr::default();
    let (mut keeping, mut drawing) = (Held::new(&[]), Held::new(&[PICK]));
    let mut frame = HeldFrame {
        at: 8,
        view_blur: 1.0,
        ..HeldFrame::first()
    };
    for world in [&mut keeping, &mut drawing] {
        world.stream(HeldFrame { at: 0, ..frame });
        for at in 0..8 {
            world.render(HeldFrame { at, ..frame });
        }
    }
    // Renders the same in both until the first keeps the view, which takes `drawn` frames.
    let settle = |keeping: &mut Held, drawing: &mut Held, frame: HeldFrame, drawn: u64| {
        for i in 0..drawn {
            assert!(!keeping.keeps(frame), "{frame:?} kept after {i} frames");
            drawing.render(frame);
        }
        assert!(keeping.keeps(frame), "{frame:?} drawn after {drawn} frames");
        drawing.render(frame);
        let most = apart(&keeping.pixels(), &drawing.pixels());
        assert!(most <= 3, "{frame:?} is {most} levels off");
    };
    settle(&mut keeping, &mut drawing, frame, SETTLED + 1);
    let shown = keeping.pixels();

    // What's over the view.
    let mut canvas = Draws::default();
    canvas_sprite(&mut canvas, [0.0, 0.0], [96.0, 128.0], [0.1, 0.2, 0.7, 0.5]);
    let before = keeping.renderer.frames_kept();
    for world in [&mut keeping, &mut drawing] {
        world.render_over(frame, Some(&canvas), &[]);
    }
    assert_eq!(keeping.renderer.frames_kept(), before + 1, "another canvas");
    let most = apart(&keeping.pixels(), &drawing.pixels());
    assert!(most <= 3, "under another canvas, {most} levels off");
    assert!(apart(&keeping.pixels(), &shown) > 20, "the canvas shows");

    // The display.
    frame.display.brightness = 1.5;
    settle(&mut keeping, &mut drawing, frame, 0);
    frame.display.hdr = Some(hdr);
    for world in [&mut keeping, &mut drawing] {
        (world.renderer).set_offscreen_color_space(ColorSpace::ScRgb);
    }
    assert!(keeping.keeps(frame), "drawn again for HDR");
    drawing.render(frame);
    let [kept, drawn] = [&mut keeping, &mut drawing]
        .map(|world| frame_light(&mut world.renderer, ColorSpace::ScRgb, hdr));
    // In levels that go on past white, because the eye tells highlights apart no better than SDR's.
    let levels = |light: &Vec3| Vec3::from(light.to_array().map(level));
    let most = (kept.iter().zip(&drawn))
        .map(|(kept, drawn)| (levels(kept) - levels(drawn)).abs().max_element())
        .fold(0.0, f32::max);
    assert!(most <= 3.0, "in HDR, {most} levels off");
    assert!(
        kept.iter().any(|light| light.max_element() > 0.2),
        "the view shows"
    );
    frame.display = DisplayOutput::default();
    for world in [&mut keeping, &mut drawing] {
        (world.renderer).set_offscreen_color_space(ColorSpace::Srgb);
    }
    settle(&mut keeping, &mut drawing, frame, 0);

    // A pick on the canvas's sprite, and one on the floor.
    let before = keeping.renderer.frames_kept();
    let picks = [([30, 90], 0), ([96, 120], 1)];
    let picks: Vec<(PixelPick, u64)> = (1..)
        .zip(picks)
        .map(|(tag, (pixel, id))| (PixelPick { tag, pixel }, id))
        .collect();
    let asked: Vec<PixelPick> = picks.iter().map(|&(pick, _)| pick).collect();
    keeping.render_over(frame, None, &asked);
    assert_eq!(keeping.renderer.frames_kept(), before, "a pick draws");
    assert!(keeping.keeps(frame), "drawn again after a pick");
    assert!(keeping.keeps(frame), "drawn again after a pick");
    let expected: Vec<(u64, u64)> = picks.iter().map(|&(pick, id)| (pick.tag, id)).collect();
    assert_eq!(keeping.renderer.picked(), expected);

    // The view's size, and the size it renders at.
    for size in [[160, 120], [200, 140]] {
        frame.size = size;
        for world in [&mut keeping, &mut drawing] {
            world.renderer.resize(size[0], size[1]);
        }
        settle(&mut keeping, &mut drawing, frame, SETTLED + 1);
    }
    frame.render_scale = 0.5;
    settle(&mut keeping, &mut drawing, frame, SETTLED + 1);
    settle(&mut keeping, &mut drawing, frame, 0);

    // A page that shows the view sharp, then back.
    let sharp = HeldFrame {
        view_blur: 0.0,
        ..frame
    };
    for _ in 0..SETTLED + 8 {
        assert!(!keeping.keeps(sharp), "a sharp view kept");
    }
    for _ in 0..=SETTLED {
        assert!(!keeping.keeps(frame), "kept as soon as it's blurred");
    }
    assert!(keeping.keeps(frame));
    shut_down(keeping.renderer);
    shut_down(drawing.renderer);
}

/// An HDR output keeps its highlights under an outline, in a UI that paints the view and as the
/// view is read back, and shows the UI at the paper white.
///
/// The view read back is SDR's, to the byte, outline and all.
fn an_hdr_output_shows_outlines_and_ui_and_reads_back_sdr() {
    const SIZE: [u32; 2] = [96, 64];
    let hdr = Hdr::default();
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let viewpoint = pixel_viewpoint(SIZE[1]);
    let viewport = filling(SIZE);
    let mut draws = columns(&mut stores, SIZE, &[Vec3::splat(8.0), Vec3::splat(0.1)]);
    let sprite = Sprite {
        color: Vec4::new(0.1, 0.3, 0.2, 1.0),
        ..Sprite::default()
    };
    let place = Mat4::from_translation(Vec3::new(24.0, 0.0, 0.0))
        * Mat4::from_scale(Vec3::new(16.0, 16.0, 1.0));
    draws.extend_sprites([(place, sprite, 7)].into_iter());
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let outline = Outline {
        ids: &[7],
        color: Vec4::new(1.0, 1.0, 1.0, 1.0),
        width: 3.0,
    };
    // The view painted by the UI, then a white square over its right.
    let egui = egui::Context::default();
    let all = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(96.0, 64.0));
    let input = egui::RawInput {
        screen_rect: Some(all),
        ..Default::default()
    };
    let mut output = egui.run_ui(input, |ui| {
        let painter = ui.painter();
        painter.add(egui::PaintCallback {
            rect: all,
            callback: Arc::new(ViewCallback),
        });
        let square = egui::Rect::from_min_size(egui::pos2(80.0, 0.0), egui::vec2(16.0, 16.0));
        painter.rect_filled(square, 0.0, egui::Color32::WHITE);
    });
    let primitives = egui.tessellate(output.shapes, output.pixels_per_point);
    let pixels_per_point = output.pixels_per_point;
    let mut render = |renderer: &mut Renderer, outlined: bool, painted: bool, read_view| {
        let data = RenderData {
            tonemapper: Tonemapper::PbrNeutral,
            display: DisplayOutput {
                hdr: Some(hdr),
                ..DisplayOutput::default()
            },
            outline: outlined.then_some(outline),
            read_view,
            ..stores.data(viewport, viewpoint, &draws)
        };
        let ui = EguiFrame {
            primitives: if painted { &primitives } else { &[] },
            textures: &mut output.textures_delta,
            pixels_per_point,
        };
        assert!(
            renderer.render_with_ui(data, ui, &mut []).expect("a frame"),
            "an offscreen image can always be rendered into"
        );
    };
    render(&mut renderer, true, false, false);
    let sdr = frame_pixels(&mut renderer);
    // PBR Neutral rolls 7.96 off toward the headroom.
    let headroom = hdr.peak / hdr.paper_white;
    let d = headroom - 0.76;
    let highlight = headroom - d * d / (7.96 + d - 0.76);
    for (space, tolerance) in [(ColorSpace::ScRgb, 0.002), (ColorSpace::Hdr10, 0.03)] {
        renderer.set_offscreen_color_space(space);
        for outlined in [false, true] {
            for painted in [false, true] {
                for read_view in [false, true] {
                    let what = format!(
                        "{space:?}, outlined {outlined}, painted {painted}, read {read_view}"
                    );
                    render(&mut renderer, outlined, painted, read_view);
                    let light = frame_light(&mut renderer, space, hdr);
                    let at = |x: u32, y: u32| light[(y * SIZE[0] + x) as usize].y;
                    let near = |got: f32, want: f32| (got - want).abs() <= tolerance * want + 1e-3;
                    let got = at(16, 32);
                    assert!(
                        near(got, highlight),
                        "{what}: the highlight shows at {got} times white, not {highlight}"
                    );
                    // The outline's band, 2 pixels above the sprite.
                    let got = at(72, 22);
                    let want = if outlined { 1.0 } else { 0.06 };
                    assert!(near(got, want), "{what}: {got} in the outline, not {want}");
                    if painted {
                        let got = at(88, 8);
                        assert!(near(got, 1.0), "{what}: the UI's white shows at {got}");
                    }
                    let read = view_read(&renderer);
                    assert_eq!(read.is_some(), read_view, "{what}");
                    if let Some((size, pixels)) = read
                        && outlined
                    {
                        assert!(
                            size == SIZE && pixels == sdr,
                            "{what}: the view reads back other than SDR's"
                        );
                    }
                }
            }
        }
    }
    shut_down(renderer);
}

/// A uniform sky's exposure adapts frame by frame, with frames 0.1 s apart.
///
/// - The exposure is the one given until the first metering returns in frame 3. The metering puts
///   the exposure value 3 stops past the luminance's log2.
/// - The exposure value moves down 2 stops a second and up 4.
/// - Compensation takes effect in its own frame.
/// - With auto exposure off, the exposure is the one given.
///
/// Each frame's sky shows its luminance times the exposure.
fn exposure_adapts_frame_by_frame_from_a_bright_view_to_a_dark_one() {
    const SIZE: u32 = 32;
    const DT: f32 = 0.1;
    // The middles of two of the meter's bins, in eighths of a stop from 2^-12, 8 stops apart.
    const BRIGHT: f32 = 12.0625;
    const DARK: f32 = 4.0625;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [64, 32], |_, _| [1.0; 3]);
    let lit = |stores: &mut Stores, log2: f32| {
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: math::libm::exp2f(log2),
            rotation: 0.0,
        });
    };
    lit(&mut stores, BRIGHT);
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Viewpoint::default();
    let draws = Draws::default();
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let auto_exposure = AutoExposure {
        min: -6.0,
        max: 22.0,
        compensation: 0.0,
        speed_up: 4.0,
        speed_down: 2.0,
        low_percentile: 0.1,
        high_percentile: 0.9,
    };
    let given = gg_renderer::light_scale(10.0);
    let mut time = 0.0;
    // Checks a frame's exposure value against `expected`, and its sky against 2^`shown` times it.
    let mut frame = |stores: &mut Stores, auto_exposure, shown: f32, expected: f32| {
        time += DT;
        let data = RenderData {
            exposure: given,
            auto_exposure,
            time,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let exposure = renderer.exposure();
        let ev100 = -math::libm::log2f(1.2 * exposure);
        assert!(
            (ev100 - expected).abs() < 1e-3,
            "at {time}s, the exposure value is {ev100}, not {expected}"
        );
        let sky = (math::libm::exp2f(shown) * exposure).min(1.0);
        let pixel = pixel_at(&frame_pixels(&mut renderer), SIZE, [SIZE / 2, SIZE / 2]);
        let expected = encoded(sky);
        assert!(
            pixel[..3]
                .iter()
                .all(|&channel| channel.abs_diff(expected) <= 1),
            "at {time}s, the sky shows {pixel:?}, not {expected}"
        );
    };
    let on = Some(auto_exposure);
    for _ in 0..2 {
        frame(&mut stores, on, BRIGHT, 10.0);
    }
    let bright = BRIGHT + 3.0;
    for _ in 0..3 {
        frame(&mut stores, on, BRIGHT, bright);
    }
    lit(&mut stores, DARK);
    for _ in 0..2 {
        frame(&mut stores, on, DARK, bright);
    }
    let dark = DARK + 3.0;
    let mut expected = bright;
    while expected > dark {
        expected = (expected - auto_exposure.speed_down * DT).max(dark);
        frame(&mut stores, on, DARK, expected);
    }
    frame(&mut stores, on, DARK, dark);
    lit(&mut stores, BRIGHT);
    for _ in 0..2 {
        frame(&mut stores, on, BRIGHT, dark);
    }
    while expected < bright {
        expected = (expected + auto_exposure.speed_up * DT).min(bright);
        frame(&mut stores, on, BRIGHT, expected);
    }
    let brighter = Some(AutoExposure {
        compensation: 1.0,
        ..auto_exposure
    });
    for _ in 0..3 {
        frame(&mut stores, brighter, BRIGHT, bright - 1.0);
    }
    let narrower = Some(AutoExposure {
        low_percentile: 0.3,
        ..auto_exposure
    });
    frame(&mut stores, narrower, BRIGHT, bright);
    frame(&mut stores, None, BRIGHT, 10.0);
    shut_down(renderer);
}

/// Exposure meters a sky between its percentiles.
///
/// The sky is 8 stops brighter above the horizon than below, and adapts at once. The meter takes
/// the halves' mean, the bright half or the dark half, as its percentiles say. These change
/// nothing:
///
/// - a white canvas, drawn after the meter;
/// - TAA and SMAA, whose colors the meter reads;
/// - TAA upscaling from half the size, within 0.05 stops.
///
/// What's darker than the bins isn't metered.
fn exposure_meters_between_its_percentiles() {
    const SIZE: u32 = 32;
    // The middles of two of the meter's bins, 8 stops apart.
    const BRIGHT: f32 = 10.0625;
    const DARK: f32 = 2.0625;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let [bright, dark] = [BRIGHT, DARK].map(math::libm::exp2f);
    // Fine enough that the horizon's texels blend within no pixel.
    let size = [512, 256];
    let halves = sky_texture(&mut stores.textures, size, |_, y| {
        [if y < size[1] / 2 { bright } else { dark }; 3]
    });
    let black = sky_texture(&mut stores.textures, size, |_, y| {
        [if y < size[1] / 2 { 0.0 } else { dark }; 3]
    });
    let shown = |stores: &mut Stores, texture| {
        stores.sky = Some(SkyImage {
            texture,
            luminance: 1.0,
            rotation: 0.0,
        });
    };
    shown(&mut stores, black);
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Viewpoint {
        projection: Projection::Perspective {
            fov: 1.5,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    let draws = Draws::default();
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    shown(&mut stores, halves);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let instant = AutoExposure {
        min: -6.0,
        max: 22.0,
        speed_up: 1000.0,
        speed_down: 1000.0,
        ..AutoExposure::default()
    };
    let mut time = 0.0;
    let none = Draws::default();
    // The third frame's exposure value, which the first's metering sets, and its middle pixel.
    let mut metered =
        |stores: &mut Stores, auto_exposure: AutoExposure, canvas: &Draws, antialiasing| {
            for _ in 0..3 {
                time += 0.1;
                let data = RenderData {
                    auto_exposure: Some(auto_exposure),
                    time,
                    canvas,
                    antialiasing,
                    ..stores.data(viewport, viewpoint, &draws)
                };
                render_without_ui(&mut renderer, data);
            }
            let ev100 = -math::libm::log2f(1.2 * renderer.exposure());
            let middle = pixel_at(&frame_pixels(&mut renderer), SIZE, [SIZE / 2, SIZE / 2]);
            (ev100, middle)
        };
    let cases = [
        (0.1, 0.9, (BRIGHT + DARK) / 2.0),
        (0.6, 0.9, BRIGHT),
        (0.0, 0.4, DARK),
    ];
    for (low_percentile, high_percentile, mean) in cases {
        let auto_exposure = AutoExposure {
            low_percentile,
            high_percentile,
            ..instant
        };
        let (ev100, _) = metered(&mut stores, auto_exposure, &none, Antialiasing::None);
        assert!(
            (ev100 - (mean + 3.0)).abs() < 1e-3,
            "between {low_percentile} and {high_percentile}, {ev100}, not {}",
            mean + 3.0
        );
    }
    // A white canvas over the view, drawn after the meter, isn't metered.
    let mut canvas = Draws::default();
    let whole = Mat4::from_scale_rotation_translation(
        Vec3::new(SIZE as f32, SIZE as f32, 1.0),
        Quat::IDENTITY,
        Vec3::new(SIZE as f32 / 2.0, SIZE as f32 / 2.0, 0.0),
    );
    canvas.push_sprite(whole, Sprite::default());
    let (ev100, pixel) = metered(&mut stores, instant, &canvas, Antialiasing::None);
    let mean = (BRIGHT + DARK) / 2.0;
    assert!(
        (ev100 - (mean + 3.0)).abs() < 1e-3,
        "under a canvas of white, {ev100}, not {}",
        mean + 3.0
    );
    assert_eq!(pixel, [255; 4], "the canvas shows over the view");
    let mut antialiased = [Antialiasing::Taa, Antialiasing::Smaa].map(|antialiasing| {
        let (ev100, _) = metered(&mut stores, instant, &none, antialiasing);
        assert!(
            (ev100 - (mean + 3.0)).abs() < 1e-3,
            "antialiased as {antialiasing:?}, {ev100}, not {}",
            mean + 3.0
        );
        ev100
    });
    antialiased.sort_by(f32::total_cmp);
    assert!(
        antialiased[1] - antialiased[0] < 1e-3,
        "temporally and by SMAA, {antialiased:?}"
    );
    shown(&mut stores, black);
    let (ev100, _) = metered(&mut stores, instant, &none, Antialiasing::None);
    assert!(
        (ev100 - (DARK + 3.0)).abs() < 1e-3,
        "under a black sky, {ev100}, not {}",
        DARK + 3.0
    );
    // Drawn at half the size and upscaled by TAA, the meter reads the whole view. Metering the
    // bright quarter at its top left would read 4 stops more.
    shown(&mut stores, halves);
    for _ in 0..3 {
        time += 0.1;
        let data = RenderData {
            auto_exposure: Some(instant),
            time,
            antialiasing: Antialiasing::Taa,
            render_scale: 0.5,
            ..stores.data(viewport, viewpoint, &none)
        };
        render_without_ui(&mut renderer, data);
    }
    let upscaled = -math::libm::log2f(1.2 * renderer.exposure());
    assert!(
        (upscaled - (mean + 3.0)).abs() < 0.05,
        "TAA upscaling from half the size meters {upscaled}, not {}",
        mean + 3.0
    );
    shut_down(renderer);
}

/// A viewport's exposure adapts apart from the game's own.
///
/// The game's view sees a bright sky and a tool's viewport sees a dark one, both adapting at once.
/// Each settles at its own sky's exposure. A frame of the game's view during the viewport's, like a
/// capture, takes the game's exposure. That frame's metering, two frames later, leaves the
/// viewport's alone.
fn a_viewports_exposure_adapts_apart_from_the_games_own() {
    const SIZE: u32 = 32;
    // The middles of two of the meter's bins, 8 stops apart.
    const BRIGHT: f32 = 12.0625;
    const DARK: f32 = 4.0625;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [64, 32], |_, _| [1.0; 3]);
    let lit = |stores: &mut Stores, log2: f32| {
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: math::libm::exp2f(log2),
            rotation: 0.0,
        });
    };
    lit(&mut stores, BRIGHT);
    let viewport = filling([SIZE, SIZE]);
    let draws = Draws::default();
    settle(
        &mut renderer,
        &mut stores,
        viewport,
        Viewpoint::default(),
        &draws,
    );
    let instant = AutoExposure {
        min: -6.0,
        max: 22.0,
        speed_up: 1000.0,
        speed_down: 1000.0,
        ..AutoExposure::default()
    };
    let mut time = 0.0;
    // A frame's exposure value and sky pixel, the viewport's if `from_viewport`.
    let mut frame = |stores: &mut Stores, from_viewport: bool| {
        time += 0.1;
        lit(stores, if from_viewport { DARK } else { BRIGHT });
        let data = RenderData {
            exposure: gg_renderer::light_scale(10.0),
            auto_exposure: Some(instant),
            from_viewport,
            time,
            ..stores.data(viewport, Viewpoint::default(), &draws)
        };
        render_without_ui(&mut renderer, data);
        let ev100 = -math::libm::log2f(1.2 * renderer.exposure());
        let pixel = pixel_at(&frame_pixels(&mut renderer), SIZE, [SIZE / 2, SIZE / 2]);
        (ev100, pixel)
    };
    let near = |got: f32, want: f32| (got - want).abs() < 1e-3;
    for _ in 0..4 {
        frame(&mut stores, false);
    }
    let (own, shown) = frame(&mut stores, false);
    assert!(
        near(own, BRIGHT + 3.0),
        "the game's own view settles at {own}"
    );
    for _ in 0..4 {
        frame(&mut stores, true);
    }
    let (viewed, _) = frame(&mut stores, true);
    assert!(near(viewed, DARK + 3.0), "the viewport settles at {viewed}");
    let (captured, pixel) = frame(&mut stores, false);
    assert!(
        near(captured, own),
        "a frame of the game's own view takes {captured}, not {own}"
    );
    assert!(
        close(pixel, shown),
        "it shows the sky as {pixel:?}, not {shown:?}"
    );
    for i in 0..3 {
        let (after, _) = frame(&mut stores, true);
        assert!(
            near(after, viewed),
            "{i} frames on, the viewport takes {after}, not {viewed}"
        );
    }
    shut_down(renderer);
}

/// An exposure jump under TAA leaves no ghost.
///
/// The sky is fine checkers a hundredfold apart. At such contrast, TAA's clip passes much history.
/// The exposure is held at a quarter of its settled value, then adapts. The third frame jumps 4
/// times brighter, yet lands as near the settled view as settled frames do. The resolve must scale
/// its history by the change, or it ghosts.
fn an_exposure_jump_under_antialiasing_leaves_no_ghost() {
    const SIZE: u32 = 32;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [256, 128], |x, y| {
        [if (x + y) % 2 == 0 { 1.0 } else { 0.01 }; 3]
    });
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 4000.0,
        rotation: 0.0,
    });
    let viewport = filling([SIZE, SIZE]);
    // About a texel a pixel.
    let viewpoint = Viewpoint {
        projection: Projection::Perspective {
            fov: 0.8,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    let draws = Draws::default();
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut time = 0.0;
    let mut frame = |stores: &mut Stores, exposure: f32, auto_exposure: Option<AutoExposure>| {
        time += 0.1;
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            exposure,
            auto_exposure,
            time,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        (frame_pixels(&mut renderer), renderer.exposure())
    };
    let adapting = Some(AutoExposure::default());
    let given = gg_renderer::light_scale(12.0);
    let mut last = frame(&mut stores, given, adapting);
    let mut before = last.clone();
    for _ in 0..40 {
        before = last;
        last = frame(&mut stores, given, adapting);
    }
    let (settled, adapted) = last;
    let still = linear_distance(&before.0, &settled);
    for _ in 0..30 {
        frame(&mut stores, adapted / 4.0, None);
    }
    for _ in 0..2 {
        frame(&mut stores, adapted / 4.0, adapting);
    }
    let (jumped, exposure) = frame(&mut stores, adapted / 4.0, adapting);
    let ratio = exposure / adapted;
    assert!(
        (ratio - 1.0).abs() < 0.02,
        "it jumped to {ratio} of what it settled at"
    );
    let ghost = linear_distance(&jumped, &settled);
    assert!(
        ghost < 2.0 * still + 0.002,
        "the frame of the jump is {ghost} from what it settled at, one settled frame {still} from \
         the one before"
    );
    shut_down(renderer);
}

/// A sprite's new frame under TAA shows within a few frames, as a flipbook's does.
///
/// The sprite is stripes 2 pixels wide, settled under TAA, then swapped for the stripes between.
/// Each pixel's 3 by 3 neighborhood spans black and white, so the clip keeps the old stripes. The
/// sprite marks its pixels as covered, so they take half of each frame: 6 frames on, each stripe
/// shows its new color. A still pixel's share, 0.04, would leave most of the old.
fn a_sprites_new_frame_under_antialiasing_leaves_no_ghost() {
    const SIZE: u32 = 48;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    // 24 pixels a unit.
    let viewpoint = Viewpoint::default();
    let stripes = |first: u8| -> Vec<u8> {
        let texel = |i: u8| if i % 2 == first { 255 } else { 0 };
        (0..8)
            .flat_map(|i| [texel(i), texel(i), texel(i), 255])
            .collect()
    };
    let mut add = |name: &str, first| {
        let texture = stores
            .textures
            .add(name, [8, 1], stripes(first), Mipmaps::None);
        let texture = texture.expect("a texture");
        Sprite {
            texture: Some(texture),
            sampler: Sampler::NearestClamp,
            ..Sprite::default()
        }
    };
    let [before, after] = [add("before", 0), add("after", 1)];
    // 16 pixels across and down, its edges on pixels' edges: 2 pixels a texel.
    let place = Mat4::from_scale(Vec3::new(16.0 / 24.0, 16.0 / 24.0, 1.0));
    let drawn = |sprite| {
        let mut draws = Draws::default();
        draws.push_sprite(place, sprite);
        draws
    };
    let [before, after] = [drawn(before), drawn(after)];
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &before);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &after);
    let mut frame = |stores: &mut Stores, draws: &Draws| {
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(&mut renderer, data);
        frame_pixels(&mut renderer)
    };
    for _ in 0..40 {
        frame(&mut stores, &before);
    }
    let mut shown = Vec::new();
    for _ in 0..6 {
        shown = frame(&mut stores, &after);
    }
    let mut settled = Vec::new();
    for _ in 0..40 {
        settled = frame(&mut stores, &after);
    }
    // The stripes' pixels on the sprite's middle row, against the new stripes settled.
    let row = |frame: &[u8]| -> Vec<u8> {
        (16..32)
            .map(|column| pixel_at(frame, SIZE, [column, 24])[0])
            .collect()
    };
    let (shown, settled) = (row(&shown), row(&settled));
    let off = shown.iter().zip(&settled).map(|(a, b)| a.abs_diff(*b));
    assert!(
        off.max() < Some(24),
        "6 frames on, the row shows {shown:?}; settled, {settled:?}"
    );
    shut_down(renderer);
}

/// A 4 by 4 checker of a face's skin and outline, cut, sampled nearest, for the cut sprite tests
/// under TAA.
fn face_checker(stores: &mut Stores) -> Texture {
    let texels: Vec<u8> = (0..16)
        .flat_map(|i| match (i % 4 + i / 4) % 2 {
            0 => [240, 192, 150, 255],
            _ => [30, 24, 34, 255],
        })
        .collect();
    let texture = stores
        .textures
        .add("face checker", [4, 4], &texels, Mipmaps::None);
    texture.expect("a texture")
}

/// The most any channel of any pixel changes from frame to frame over `frames` frames.
fn most_change(frames: usize, mut frame: impl FnMut() -> Vec<u8>) -> u8 {
    let mut last = frame();
    let mut most = 0;
    for _ in 1..frames {
        let next = frame();
        let change = last.iter().zip(&next).map(|(a, b)| a.abs_diff(*b)).max();
        most = most.max(change.unwrap_or(0));
        last = next;
    }
    most
}

/// A still cut sprite of crisp pixel art settles under TAA, as a model does: its frames stop
/// changing.
///
/// Its texels are 5.4 pixels across, so their edges fall within pixels and the view's offsets move
/// them. Drawn with its frame before, TAA keeps it. Drawn without, it takes half of each frame, and
/// its edges shimmer at the offsets: the walking traveler's face in the showcase's diorama.
fn a_still_cut_sprite_settles_under_antialiasing() {
    const SIZE: u32 = 48;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    // 24 pixels a unit.
    let viewpoint = Viewpoint::default();
    let viewport = filling([SIZE, SIZE]);
    let texture = face_checker(&mut stores);
    let sprite = Sprite {
        texture: Some(texture),
        sampler: Sampler::NearestClamp,
        cutoff: Some(0.5),
        ..Sprite::default()
    };
    let place = Mat4::from_scale_rotation_translation(
        Vec3::new(0.9, 0.9, 1.0),
        Quat::IDENTITY,
        Vec3::new(0.013, -0.021, 0.0),
    );
    let before = CutBefore {
        transform: place,
        shown: (sprite.texture, sprite.rect),
    };
    let mut changes = Vec::new();
    for tracked in [Some(before), None] {
        let mut draws = Draws::default();
        let drawn = [(place, sprite, 1, tracked)];
        draws.extend_cut_sprites(&mut stores.shaders, drawn.into_iter());
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let mut frame = || {
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            frame_pixels(&mut renderer)
        };
        for _ in 0..40 {
            frame();
        }
        changes.push(most_change(16, frame));
    }
    shut_down(renderer);
    let [tracked, untracked] = [changes[0], changes[1]];
    assert!(
        tracked <= 2,
        "settled, a channel still changes by {tracked} from frame to frame"
    );
    assert!(
        untracked > 20,
        "without its frame before, it changes by only {untracked}: the test can't see shimmer"
    );
}

/// A cut sprite that hops a texel lands whole under TAA, from where its frame before drew it: the
/// frame it lands in is as it settles there, with no ghost of where it was.
fn a_hopping_cut_sprite_lands_without_a_ghost() {
    const SIZE: u32 = 48;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    // 24 pixels a unit: 16 pixels across, 4 a texel, on pixels' edges.
    let viewpoint = Viewpoint::default();
    let viewport = filling([SIZE, SIZE]);
    let texture = face_checker(&mut stores);
    let sprite = Sprite {
        texture: Some(texture),
        sampler: Sampler::NearestClamp,
        cutoff: Some(0.5),
        ..Sprite::default()
    };
    let at = |pixels: f32| {
        Mat4::from_scale_rotation_translation(
            Vec3::new(16.0 / 24.0, 16.0 / 24.0, 1.0),
            Quat::IDENTITY,
            Vec3::new(pixels / 24.0, 0.0, 0.0),
        )
    };
    let draws = |shaders: &mut Shaders, now: Mat4, was: Mat4| {
        let mut draws = Draws::default();
        let before = CutBefore {
            transform: was,
            shown: (sprite.texture, sprite.rect),
        };
        let drawn = [(now, sprite, 1, Some(before))];
        draws.extend_cut_sprites(shaders, drawn.into_iter());
        draws
    };
    // 2 texels to the right.
    let [from, to] = [at(-4.0), at(4.0)];
    let shaders = &mut stores.shaders;
    let still = draws(shaders, from, from);
    let (landing, landed) = (draws(shaders, to, from), draws(shaders, to, to));
    settle(&mut renderer, &mut stores, viewport, viewpoint, &still);
    let mut frame = |stores: &mut Stores, draws: &Draws| {
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(&mut renderer, data);
        frame_pixels(&mut renderer)
    };
    for _ in 0..40 {
        frame(&mut stores, &still);
    }
    let first = frame(&mut stores, &landing);
    let mut settled = Vec::new();
    for _ in 0..40 {
        settled = frame(&mut stores, &landed);
    }
    shut_down(renderer);
    // Pixels a channel of which is off by more than a tenth. A pixel's width of the hop's trailing
    // edge may blend, where the clip keeps both sides.
    let off = (first.chunks(4).zip(settled.chunks(4)))
        .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 25))
        .count();
    assert!(
        off <= 16,
        "{off} pixels of the frame it lands in are off from where it settles"
    );
}

/// A cut sprite's new cell under TAA shows within a few frames, against the old cell its frame
/// before shows, as a blended sprite's new frame does.
///
/// As [`a_sprites_new_frame_under_antialiasing_leaves_no_ghost`], with the stripes two cells of a
/// sheet. The texels that changed take half of each frame for the 6 frames the old cell is shown;
/// a still pixel's share, 0.04, would leave most of the old.
fn a_cut_sprites_new_cell_under_antialiasing_leaves_no_ghost() {
    const SIZE: u32 = 48;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    // 24 pixels a unit.
    let viewpoint = Viewpoint::default();
    // Two cells of 8 by 1 texels: stripes, then the stripes between.
    let texel = |i: u8, first: u8| if i % 2 == first { 255 } else { 0 };
    let cells: Vec<u8> = (0..16)
        .flat_map(|i| {
            let shade = texel(i % 8, i / 8);
            [shade, shade, shade, 255]
        })
        .collect();
    let sheet = stores.textures.add("cells", [16, 1], &cells, Mipmaps::None);
    let sheet = sheet.expect("a texture");
    let cell = |at: f32| [Vec2::new(at / 2.0, 0.0), Vec2::new((at + 1.0) / 2.0, 1.0)];
    let sprite = Sprite {
        texture: Some(sheet),
        sampler: Sampler::NearestClamp,
        cutoff: Some(0.5),
        ..Sprite::default()
    };
    // 16 pixels across and down, its edges on pixels' edges: 2 pixels a texel.
    let place = Mat4::from_scale(Vec3::new(16.0 / 24.0, 16.0 / 24.0, 1.0));
    let drawn = |shaders: &mut Shaders, now: f32, was: f32| {
        let mut draws = Draws::default();
        let before = CutBefore {
            transform: place,
            shown: (Some(sheet), cell(was)),
        };
        let shown = Sprite {
            rect: cell(now),
            ..sprite
        };
        let drawn = [(place, shown, 1, Some(before))];
        draws.extend_cut_sprites(shaders, drawn.into_iter());
        draws
    };
    let shaders = &mut stores.shaders;
    let before = drawn(shaders, 0.0, 0.0);
    let (changing, after) = (drawn(shaders, 1.0, 0.0), drawn(shaders, 1.0, 1.0));
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &before);
    let mut frame = |stores: &mut Stores, draws: &Draws| {
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(&mut renderer, data);
        frame_pixels(&mut renderer)
    };
    for _ in 0..40 {
        frame(&mut stores, &before);
    }
    let mut shown = Vec::new();
    for _ in 0..6 {
        shown = frame(&mut stores, &changing);
    }
    let mut settled = Vec::new();
    for _ in 0..40 {
        settled = frame(&mut stores, &after);
    }
    shut_down(renderer);
    // The stripes' pixels on the sprite's middle row, against the new stripes settled.
    let row = |frame: &[u8]| -> Vec<u8> {
        (16..32)
            .map(|column| pixel_at(frame, SIZE, [column, 24])[0])
            .collect()
    };
    let (shown, settled) = (row(&shown), row(&settled));
    let off = shown.iter().zip(&settled).map(|(a, b)| a.abs_diff(*b));
    assert!(
        off.max() < Some(24),
        "6 frames on, the row shows {shown:?}; settled, {settled:?}"
    );
}

/// A lit scene and an unlit square adapt as the lights drop 8 stops, against a reference.
///
/// The reference holds four frames:
///
/// - settled;
/// - the drop;
/// - a second later, at 4 stops a second;
/// - settled again, within a step of 8 bits of the first.
///
/// The unlit square never changes. A frame at the settled exposure, not adapting, matches.
fn auto_exposed_frames_match_their_reference() {
    const SIZE: u32 = 64;
    const DT: f32 = 0.1;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [64, 32], |_, y| {
        if y < 16 {
            [0.6, 0.8, 1.0]
        } else {
            [0.3, 0.25, 0.2]
        }
    });
    let at = |stores: &mut Stores, darker: f32| {
        let dimmed = math::libm::exp2f(-darker);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 4000.0 * dimmed,
            rotation: 0.0,
        });
        stores.lights = vec![RenderLight {
            color: Vec3::splat(100_000.0 * dimmed),
            ..sun(Vec3::new(1.0, -2.0, -1.0), None)
        }];
    };
    at(&mut stores, 0.0);
    let square = model_square(&mut stores.meshes);
    let ball = sphere(&mut stores.meshes, 0.5, 16, 32);
    let mut draws = Draws::default();
    let mut drawn = |stores: &mut Stores, mesh, color: Vec4, unlit, at: Mat4| {
        let material = stores.materials.add(&Material {
            base_color: color,
            workflow: metallic(0.0, 0.6),
            unlit,
            ..Material::default()
        });
        let draw = MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders);
        draws.push_draw(at, &draw, 0);
    };
    drawn(
        &mut stores,
        square,
        Vec4::ONE,
        false,
        facing_up(8.0, Vec3::ZERO),
    );
    for (x, color) in [
        (-1.2, [0.9; 3]),
        (0.0, [0.8, 0.1, 0.1]),
        (1.2, [0.1, 0.2, 0.8]),
    ] {
        let color = Vec3::from(color).extend(1.0);
        let at = Mat4::from_translation(Vec3::new(x, 0.5, 0.0));
        drawn(&mut stores, ball, color, false, at);
    }
    let orange = Vec4::new(0.8, 0.4, 0.1, 1.0);
    let over = Mat4::from_scale_rotation_translation(
        Vec3::splat(0.6),
        Quat::IDENTITY,
        Vec3::new(0.0, 1.8, 0.5),
    );
    drawn(&mut stores, square, orange, true, over);
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 2.0, 5.0),
        rotation: Quat::from_rotation_x(-0.3),
        projection: Projection::Perspective {
            fov: 0.9,
            near: 0.1,
        },
    };
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let auto_exposure = AutoExposure {
        speed_down: 4.0,
        ..AutoExposure::default()
    };
    let mut time = 0.0;
    let mut frame = |stores: &mut Stores| {
        time += DT;
        let data = RenderData {
            tonemapper: Tonemapper::PbrNeutral,
            exposure: gg_renderer::light_scale(15.0),
            auto_exposure: Some(auto_exposure),
            time,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        (frame_pixels(&mut renderer), renderer.exposure())
    };
    let (bright, bright_exposure) = settled(&mut stores, &mut frame);
    at(&mut stores, 8.0);
    let (first, _) = frame(&mut stores);
    for _ in 1..10 {
        frame(&mut stores);
    }
    let (second, _) = frame(&mut stores);
    let (dark, dark_exposure) = settled(&mut stores, &mut frame);
    let stops = math::libm::log2f(dark_exposure / bright_exposure);
    assert!((stops - 8.0).abs() < 1e-3, "settled {stops} stops apart");
    let unlit = pixel_of(viewpoint, [SIZE, SIZE], Vec3::new(0.0, 1.8, 0.5));
    let shown = pixel_at(&bright, SIZE, unlit);
    for frame in [&first, &second, &dark] {
        let pixel = pixel_at(frame, SIZE, unlit);
        assert_eq!(
            pixel, shown,
            "the unlit square shows otherwise at another exposure"
        );
    }
    let floor = pixel_of(viewpoint, [SIZE, SIZE], Vec3::new(2.5, 0.0, 1.5));
    let [lit, dimmed] = [&bright, &first].map(|frame| decoded(pixel_at(frame, SIZE, floor)[1]));
    assert!(
        dimmed < lit / 8.0,
        "the floor shows {dimmed} 8 stops darker, against {lit}"
    );
    let apart = (bright.iter().zip(&dark))
        .filter(|(a, b)| a.abs_diff(**b) > 1)
        .count();
    assert_eq!(apart, 0, "settled lit 8 stops darker, it shows otherwise");
    let unadapted = RenderData {
        tonemapper: Tonemapper::PbrNeutral,
        exposure: dark_exposure,
        ..stores.data(viewport, viewpoint, &draws)
    };
    render_without_ui(&mut renderer, unadapted);
    assert!(
        frame_pixels(&mut renderer) == dark,
        "adapting shows otherwise than the exposure"
    );
    let frames = side_by_side_of(&[&bright, &first, &second, &dark], SIZE, SIZE);
    shut_down(renderer);
    compare("auto_exposure", SIZE * 4, SIZE, &frames);
}

/// Renders `frame` until its exposure settles, and returns that frame.
///
/// Settled means the exposure moves under a thousandth of a stop over three frames, with its
/// meterings two frames late. The meter can keep a view cycling by 0.0002 stops, as
/// docs/DEFECTS.md keeps. Panics past 100 frames.
fn settled(
    stores: &mut Stores,
    frame: &mut impl FnMut(&mut Stores) -> (Vec<u8>, f32),
) -> (Vec<u8>, f32) {
    let mut last = frame(stores).1;
    let mut still = 0;
    for _ in 0..100 {
        let next = frame(stores);
        still = if math::libm::log2f(next.1 / last).abs() < 1e-3 {
            still + 1
        } else {
            0
        };
        if still == 2 {
            return next;
        }
        last = next.1;
    }
    panic!("the exposure still moves after 100 frames: {last}");
}

/// The depth of field tests' scene, and each square's middle.
///
/// Squares sit at 2, 4 and 8 over stripes at 12, seen through 20° vertically (a 68 mm lens on
/// full frame).
struct FocusScene {
    draws: Draws,
    viewpoint: Viewpoint,
    near: Vec3,
    focused: Vec3,
    far: Vec3,
    /// A second scene in the same view: a red square at 2 and beside it a yellow one at `past`,
    /// over white.
    ///
    /// The yellow square sits just past the focus (a 2.5-pixel circle), within the tiles the red
    /// square's circle reaches. The white is at 200.
    beside: Draws,
    past: Vec3,
}

/// `FocusScene`: red, green and blue squares, each over the next one's left edge.
fn focus_scene(stores: &mut Stores) -> FocusScene {
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let viewpoint = Viewpoint {
        projection: Projection::Perspective {
            fov: math::to_radians(20.0),
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    let (near, focused, far) = (
        Vec3::new(-0.195, 0.03, -2.0),
        Vec3::new(0.0, 0.0, -4.0),
        Vec3::new(0.78, -0.1, -8.0),
    );
    let mut draws = Draws::default();
    let placed = |at: Vec3, side: f32| {
        Mat4::from_scale_rotation_translation(Vec3::new(side, side, 1.0), Quat::IDENTITY, at)
    };
    draws.push(
        square,
        flat,
        placed(near, 0.2),
        Vec4::new(0.9, 0.1, 0.1, 1.0),
    );
    draws.push(
        square,
        flat,
        placed(focused, 0.5),
        Vec4::new(0.1, 0.8, 0.2, 1.0),
    );
    draws.push(
        square,
        flat,
        placed(far, 0.8),
        Vec4::new(0.1, 0.2, 0.9, 1.0),
    );
    for stripe in -40..40 {
        let at = Vec3::new(0.05 + 0.1 * stripe as f32, 0.0, -12.0);
        let at =
            Mat4::from_scale_rotation_translation(Vec3::new(0.1, 5.0, 1.0), Quat::IDENTITY, at);
        let shade = if stripe % 2 == 0 { 0.6 } else { 0.05 };
        draws.push(square, flat, at, Vec4::new(shade, shade, shade, 1.0));
    }
    // 2.5 = 6.3 (1 - 4 / 6.63), of what's infinitely far's 6.3 pixels; 154 pixels a unit there.
    let past = Vec3::new(-0.208, 0.0, -6.63);
    let mut beside = Draws::default();
    let red = Vec4::new(0.9, 0.1, 0.1, 1.0);
    beside.push(square, flat, placed(Vec3::new(-0.137, 0.0, -2.0), 0.1), red);
    beside.push(
        square,
        flat,
        placed(past, 0.13),
        Vec4::new(1.0, 0.9, 0.0, 1.0),
    );
    beside.push(
        square,
        flat,
        placed(Vec3::new(0.0, 0.0, -200.0), 200.0),
        Vec4::ONE,
    );
    FocusScene {
        draws,
        viewpoint,
        near,
        focused,
        far,
        beside,
        past,
    }
}

/// Depth of field blurs [`focus_scene`] where it is off the focus.
///
/// The focus is at 4 through f/1.4, with circles up to 7.2 pixels (6.3 at infinity).
///
/// - What is in focus stays sharp.
/// - What is nearer spreads and fades in from its edge.
/// - What is farther blurs.
/// - A larger circle behind never spreads past a nearer one's.
///
/// TAA and SMAA blur alike. TAA's edges shimmer no more than docs/DEFECTS.md says. f/1000, an
/// orthographic projection and the canvas blur nothing.
fn depth_of_field_blurs_what_is_off_its_focus() {
    const WIDTH: u32 = 640;
    const HEIGHT: u32 = 360;
    let size = [WIDTH, HEIGHT];
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let scene = focus_scene(&mut stores);
    // A white canvas square, 8 pixels from the bottom left.
    let mut canvas = Draws::default();
    let placed = Mat4::from_translation(Vec3::new(16.0, 16.0, 0.0))
        * Mat4::from_scale(Vec3::new(16.0, 16.0, 1.0));
    canvas.push_sprite(placed, Sprite::default());
    let viewport = filling(size);
    let viewpoint = scene.viewpoint;
    settle(
        &mut renderer,
        &mut stores,
        viewport,
        viewpoint,
        &scene.draws,
    );
    let focus = DepthOfField {
        focus_distance: 4.0,
        f_number: 1.4,
        tilt_shift: None,
    };
    // Every frame drawn: one, or under TAA, enough to settle and a cycle of the offsets after.
    let mut frames = |depth_of_field, viewpoint, antialiasing| {
        let count = if antialiasing == Antialiasing::Taa {
            24
        } else {
            1
        };
        let mut drawn = Vec::new();
        for _ in 0..count {
            let data = RenderData {
                depth_of_field,
                antialiasing,
                canvas: &canvas,
                ..stores.data(viewport, viewpoint, &scene.draws)
            };
            render_without_ui(&mut renderer, data);
            drawn.push(frame_pixels(&mut renderer));
        }
        drawn
    };
    let last = |mut drawn: Vec<Vec<u8>>| drawn.pop().expect("a frame");
    let sharp = last(frames(None, viewpoint, Antialiasing::None));
    let blurred = last(frames(Some(focus), viewpoint, Antialiasing::None));
    let still = DepthOfField {
        f_number: 1000.0,
        ..focus
    };
    assert!(
        last(frames(Some(still), viewpoint, Antialiasing::None)) == sharp,
        "a focus that blurs nothing changes the view"
    );
    let flat = Viewpoint {
        projection: Projection::Orthographic {
            height: 1.0,
            near: 0.0,
            far: 20.0,
        },
        ..viewpoint
    };
    assert!(
        last(frames(Some(focus), flat, Antialiasing::None))
            == last(frames(None, flat, Antialiasing::None)),
        "depth of field under an orthographic projection changes the view"
    );
    let antialiased_frames = frames(Some(focus), viewpoint, Antialiasing::Taa);
    let antialiased = antialiased_frames.last().expect("a frame").clone();
    let antialiased_sharp_frames = frames(None, viewpoint, Antialiasing::Taa);
    let antialiased_sharp = antialiased_sharp_frames.last().expect("a frame").clone();
    let smaa = last(frames(Some(focus), viewpoint, Antialiasing::Smaa));
    let smaa_sharp = last(frames(None, viewpoint, Antialiasing::Smaa));
    let data = RenderData {
        depth_of_field: Some(focus),
        ..stores.data(viewport, viewpoint, &scene.beside)
    };
    render_without_ui(&mut renderer, data);
    let beside = frame_pixels(&mut renderer);
    shut_down(renderer);
    // 5 pixels into the yellow square, twice its circle, there's no blue. The white behind (a
    // 6.2-pixel circle) stops at its own, even though the red's widens the gather
    // there to 3.6 texels.
    let [x, y] = pixel_of(viewpoint, size, scene.past + Vec3::new(0.065, 0.0, 0.0));
    let inside = pixel_at(&beside, WIDTH, [x - 5, y]);
    assert!(
        inside[2] <= 8,
        "the white behind the square just past the focus spreads 5 pixels into it: {inside:?}"
    );
    // Under TAA, on the focused square's edges, no channel moves over 16 further across the
    // offsets' cycle than without depth of field. The edge's own pixels take the circle behind in
    // some frames, about 10 further, as docs/DEFECTS.md says.
    let [gx, gy] = pixel_of(viewpoint, size, scene.focused);
    let spread = |drawn: &[Vec<u8>], p: [u32; 2]| {
        let cycle = drawn[drawn.len() - 8..]
            .iter()
            .map(|frame| pixel_at(frame, WIDTH, p));
        let (least, most) = cycle.fold(([u8::MAX; 4], [0; 4]), |(least, most), pixel| {
            (
                std::array::from_fn(|c| least[c].min(pixel[c])),
                std::array::from_fn(|c| most[c].max(pixel[c])),
            )
        });
        (0..3).map(|c| most[c] - least[c]).max().expect("channels")
    };
    let across = (gy - 68..gy - 59).map(|y| [gx + 20, y]);
    let across = across.chain((gy + 59..gy + 68).map(|y| [gx + 20, y]));
    for p in across.chain((gx + 59..gx + 68).map(|x| [x, gy])) {
        let (focused, unfocused) = (
            spread(&antialiased_frames, p),
            spread(&antialiased_sharp_frames, p),
        );
        assert!(
            focused <= unfocused + 16,
            "antialiased, the edge in focus at {p:?} moves {focused} over the offsets' cycle, \
             against {unfocused} without depth of field"
        );
    }
    let at = |pixels: &[u8], [x, y]: [u32; 2]| pixel_at(pixels, WIDTH, [x, y]);
    let differs =
        |a: [u8; 4], b: [u8; 4], by: u8| a.iter().zip(b).any(|(&a, b)| a.abs_diff(b) > by);
    // The green square, 128 pixels round its middle, is as sharp as without depth of field, except
    // where the red's blur reaches.
    let [gx, gy] = pixel_of(viewpoint, size, scene.focused);
    for y in gy - 62..gy + 62 {
        for x in gx - 34..gx + 63 {
            let (got, want) = (at(&blurred, [x, y]), at(&sharp, [x, y]));
            assert!(
                !differs(got, want, 2),
                "the square in focus at ({x}, {y}) is {got:?}, not {want:?}"
            );
            let (got, want) = (at(&antialiased, [x, y]), at(&antialiased_sharp, [x, y]));
            assert!(
                !differs(got, want, 2),
                "antialiased, the square in focus at ({x}, {y}) is {got:?}, not {want:?}"
            );
            let (got, want) = (at(&smaa, [x, y]), at(&smaa_sharp, [x, y]));
            assert!(
                !differs(got, want, 2),
                "by SMAA, the square in focus at ({x}, {y}) is {got:?}, not {want:?}"
            );
        }
    }
    // The red square, 102 pixels round its middle: its light reaches 2 pixels out from its left
    // and top edges, is less 2 in, and reaches 4 pixels into the green.
    let [rx, ry] = pixel_of(viewpoint, size, scene.near);
    let redness = |pixels: &[u8], p| {
        let [r, g, ..] = at(pixels, p);
        i32::from(r) - i32::from(g)
    };
    for (outside, inside) in [
        ([rx - 53, ry], [rx - 49, ry]),
        ([rx, ry - 53], [rx, ry - 49]),
    ] {
        assert!(
            redness(&blurred, outside) > redness(&sharp, outside) + 30,
            "the red square's light doesn't spread out to {outside:?}: {:?} against {:?}",
            at(&blurred, outside),
            at(&sharp, outside)
        );
        assert!(
            redness(&smaa, outside) > redness(&smaa_sharp, outside) + 30,
            "by SMAA, the red square's light doesn't spread out to {outside:?}"
        );
        assert!(
            redness(&blurred, inside) + 20 < redness(&sharp, inside),
            "the red square at {inside:?} doesn't fade toward its edge: {:?} against {:?}",
            at(&blurred, inside),
            at(&sharp, inside)
        );
    }
    let over = [rx + 55, ry];
    assert!(
        redness(&blurred, over) > redness(&sharp, over) + 20,
        "the red square's light doesn't spread over the square in focus at {over:?}: {:?} against \
         {:?}",
        at(&blurred, over),
        at(&sharp, over)
    );
    // The blue square, 102 pixels round its middle: its last pixel and the second past it blur.
    let [bx, by] = pixel_of(viewpoint, size, scene.far);
    for p in [[bx + 51, by], [bx + 53, by]] {
        assert!(
            differs(at(&blurred, p), at(&sharp, p), 20),
            "the blue square's edge doesn't blur at {p:?}: {:?}",
            at(&blurred, p)
        );
    }
    // 4 pixels in from its right edge, past its own circle, the blue square stays blue. The
    // stripes' larger circle doesn't spread over it.
    let inside = [bx + 47, by];
    assert!(
        !differs(at(&blurred, inside), at(&sharp, inside), 8),
        "the stripes behind the blue square spread over it to {inside:?}: {:?}",
        at(&blurred, inside)
    );
    // Along a row below the squares, the stripes' least and most come nearer.
    let contrast = |pixels: &[u8]| {
        let row = (0..WIDTH).map(|x| at(pixels, [x, HEIGHT - 40])[1]);
        let (least, most) = row.fold((u8::MAX, 0), |(l, m), v| (l.min(v), m.max(v)));
        most - least
    };
    assert!(
        contrast(&blurred) + 30 < contrast(&sharp),
        "the stripes keep their contrast: {} against {}",
        contrast(&blurred),
        contrast(&sharp)
    );
    let on_canvas = |pixels: &[u8]| region(pixels, WIDTH, [8, HEIGHT - 24], [16, 16]);
    assert!(on_canvas(&blurred) == on_canvas(&sharp), "the canvas blurs");
    compare("depth_of_field", WIDTH, HEIGHT, &blurred);
}

/// A tilt-shift blurs the rows past its band, the more the farther, alike above and below, without
/// perspective.
///
/// Stripes 6 pixels wide fill the view, the left half nearer than the right. The band is the
/// middle fifth.
///
/// - Rows in the band are as sharp as without depth of field.
/// - Rows past it lose contrast, more at the view's edges than near the band.
/// - Rows as far above as below blur alike, as do the near stripes and the far ones.
fn tilt_shift_blurs_the_rows_past_its_band() {
    const WIDTH: u32 = 320;
    const HEIGHT: u32 = 240;
    let size = [WIDTH, HEIGHT];
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    // 60 pixels a unit.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: 0.0,
            far: 20.0,
        },
        ..Viewpoint::default()
    };
    let mut draws = Draws::default();
    for stripe in -30..30 {
        let z = if stripe < 0 { -2.0 } else { -12.0 };
        let at = Vec3::new(0.05 + 0.1 * stripe as f32, 0.0, z);
        let at =
            Mat4::from_scale_rotation_translation(Vec3::new(0.1, 5.0, 1.0), Quat::IDENTITY, at);
        let shade = if stripe % 2 == 0 { 0.6 } else { 0.05 };
        draws.push(square, flat, at, Vec4::new(shade, shade, shade, 1.0));
    }
    let viewport = filling(size);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let sharp = frame_pixels(&mut renderer);
    let focus = DepthOfField {
        tilt_shift: Some(TiltShift {
            center: 0.5,
            band: 0.2,
            blur: 0.02,
        }),
        ..DepthOfField::default()
    };
    let data = RenderData {
        depth_of_field: Some(focus),
        ..stores.data(viewport, viewpoint, &draws)
    };
    render_without_ui(&mut renderer, data);
    let blurred = frame_pixels(&mut renderer);
    shut_down(renderer);
    // A row's least and most green, over the left half or the right.
    let contrast = |pixels: &[u8], y: u32, right: bool| {
        let xs = if right { 180..300 } else { 20..140 };
        let row = xs.map(|x| pixel_at(pixels, WIDTH, [x, y])[1]);
        let (least, most) = row.fold((u8::MAX, 0), |(l, m), v| (l.min(v), m.max(v)));
        i32::from(most - least)
    };
    for y in [100, 120, 140] {
        assert!(
            region(&blurred, WIDTH, [0, y], [WIDTH, 1])
                == region(&sharp, WIDTH, [0, y], [WIDTH, 1]),
            "row {y} in the band blurs"
        );
    }
    let full = contrast(&sharp, 10, false);
    for right in [false, true] {
        let (top, near_top) = (contrast(&blurred, 10, right), contrast(&blurred, 50, right));
        let (bottom, near_bottom) = (
            contrast(&blurred, 229, right),
            contrast(&blurred, 189, right),
        );
        assert!(
            top + 30 < near_top && near_top + 20 < full,
            "{top} at the top, {near_top} near the band, {full} unblurred"
        );
        assert!(
            (top - bottom).abs() <= 4 && (near_top - near_bottom).abs() <= 4,
            "{top} and {near_top} above, {bottom} and {near_bottom} below"
        );
    }
    assert!(
        (contrast(&blurred, 10, false) - contrast(&blurred, 10, true)).abs() <= 4,
        "the near stripes blur unlike the far"
    );
    compare("tilt_shift", WIDTH, HEIGHT, &blurred);
}

/// Motion blur smears a moving plate and a turning camera's view.
///
/// An unlit plate sits over stripes. The shutter is open half the frame, and tiles of 6 pixels cap
/// the blur.
///
/// - A moving plate blurs only at its side edges.
/// - A turning camera blurs all but the plate's top edge.
/// - A cut, like one from a tool's look, blurs only the plate's own motion.
///
/// The canvas never blurs, and TAA and SMAA blur alike. The moving and turning frames are compared
/// with their reference.
fn motion_blur_smears_what_moves_and_the_turning_camera() {
    const WIDTH: u32 = 384;
    const HEIGHT: u32 = 216;
    let size = [WIDTH, HEIGHT];
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let plate = model_square(&mut stores.meshes);
    let material = stores.materials.add(&Material {
        base_color: Vec4::new(0.95, 0.75, 0.2, 1.0),
        workflow: metallic(0.0, 0.7),
        ..Material::default()
    });
    let draw = MeshDraw::with_material(plate, material, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.draw_scene();
    for stripe in -30..30 {
        let at = Vec3::new(0.1 + 0.2 * stripe as f32, 0.0, -10.0);
        let at =
            Mat4::from_scale_rotation_translation(Vec3::new(0.2, 12.0, 1.0), Quat::IDENTITY, at);
        let shade = if stripe % 2 == 0 { 0.5 } else { 0.05 };
        draws.push(square, flat, at, Vec4::new(shade, shade, shade * 1.2, 1.0));
    }
    // A white canvas square, 8 pixels from the bottom left.
    let mut canvas = Draws::default();
    let placed = Mat4::from_translation(Vec3::new(16.0, 16.0, 0.0))
        * Mat4::from_scale(Vec3::new(16.0, 16.0, 1.0));
    canvas.push_sprite(placed, Sprite::default());
    let viewport = filling(size);
    let seen = |turn: f32| Viewpoint {
        rotation: Quat::from_rotation_y(math::to_radians(turn)),
        projection: Projection::Perspective {
            fov: FRAC_PI_4,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    let at = |x: f32| Mat4::from_translation(Vec3::new(x, 0.0, -4.0));
    stores.scene.set(0, at(0.0), &draw, 1);
    settle(&mut renderer, &mut stores, viewport, seen(0.0), &draws);
    let blur = MotionBlur { shutter: 0.5 };
    // The last of 4 frames, cut to if `cut`.
    let mut render =
        |x: &dyn Fn(f32) -> f32, turn: &dyn Fn(f32) -> f32, motion_blur, antialiasing, cut| {
            let mut pixels = Vec::new();
            for frame in 0..4 {
                stores.scene.set(0, at(x(frame as f32)), &draw, 1);
                let data = RenderData {
                    motion_blur,
                    antialiasing,
                    canvas: &canvas,
                    cut: cut && frame == 3,
                    ..stores.data(viewport, seen(turn(frame as f32)), &draws)
                };
                render_without_ui(&mut renderer, data);
                pixels = frame_pixels(&mut renderer);
            }
            pixels
        };
    let none = Antialiasing::None;
    let (moving, still) = (|frame: f32| 0.3 * frame - 0.45, |_| 0.45);
    let (turning, facing) = (|frame: f32| 4.0 * frame - 6.0, |_| 6.0);
    let sharp = render(&moving, &|_| 0.0, None, none, false);
    let blurred = render(&moving, &|_| 0.0, Some(blur), none, false);
    assert!(
        render(&still, &|_| 0.0, Some(blur), none, false)
            == render(&still, &|_| 0.0, None, none, false),
        "motion blur changes a view where nothing moves"
    );
    let turned_sharp = render(&still, &turning, None, none, false);
    let turned = render(&still, &turning, Some(blur), none, false);
    let unturned = render(&still, &facing, Some(blur), none, false);
    // In a frame cut to, the turn is a jump and blurs nothing. The plate's own motion still blurs.
    let jumped = render(&still, &turning, Some(blur), none, true);
    let moved_jumped = render(&moving, &turning, Some(blur), none, true);
    let moved_turned_sharp = render(&moving, &turning, None, none, false);
    let antialiased = render(&moving, &|_| 0.0, Some(blur), Antialiasing::Taa, false);
    let antialiased_sharp = render(&moving, &|_| 0.0, None, Antialiasing::Taa, false);
    let smaa = render(&moving, &|_| 0.0, Some(blur), Antialiasing::Smaa, false);
    let smaa_sharp = render(&moving, &|_| 0.0, None, Antialiasing::Smaa, false);
    shut_down(renderer);
    assert!(
        jumped == turned_sharp,
        "a camera cut to blurs by its jump from the frame before"
    );
    let pixel = |pixels: &[u8], [x, y]: [u32; 2]| pixel_at(pixels, WIDTH, [x, y]);
    let differs =
        |a: [u8; 4], b: [u8; 4], by: u8| a.iter().zip(b).any(|(&a, b)| a.abs_diff(b) > by);
    // The plate, 0.45 right of the middle at the last frame, spans 65 pixels each way. A pixel past
    // its side edges, over 40 rows, the blurred frame differs from sharp by a tenth on average in
    // linear light. That is past the filter's jitter.
    let [px, py] = pixel_of(seen(0.0), size, Vec3::new(0.45, 0.0, -4.0));
    let apart = |a: &[u8], b: &[u8], x: u32| {
        let rows = py - 20..py + 20;
        let sum: f32 = (rows.clone())
            .map(|y| {
                let (a, b) = (pixel(a, [x, y]), pixel(b, [x, y]));
                (0..3)
                    .map(|c| (decoded(a[c]) - decoded(b[c])).abs())
                    .sum::<f32>()
                    / 3.0
            })
            .sum();
        sum / rows.len() as f32
    };
    for x in [px - 34, px + 34] {
        let blurs = apart(&blurred, &sharp, x);
        assert!(blurs > 0.1, "the moving plate's edge blurs {blurs} at {x}");
        let blurs = apart(&antialiased, &antialiased_sharp, x);
        assert!(
            blurs > 0.1,
            "antialiased, the moving plate's edge blurs {blurs} at {x}"
        );
        let blurs = apart(&smaa, &smaa_sharp, x);
        assert!(
            blurs > 0.1,
            "by SMAA, the moving plate's edge blurs {blurs} at {x}"
        );
    }
    for p in [[px, py - 34], [px, py - 30], [px, py + 30], [px, py + 34]] {
        assert!(
            !differs(pixel(&blurred, p), pixel(&sharp, p), 4),
            "the moving plate's top or bottom edge blurs at {p:?}: {:?} against {:?}",
            pixel(&blurred, p),
            pixel(&sharp, p)
        );
    }
    // Far from the plate's tiles, the stripes stand still and are as they were.
    let corner = |pixels: &[u8]| region(pixels, WIDTH, [0, 0], [96, 64]);
    assert!(
        corner(&blurred) == corner(&sharp),
        "what stands still far from the moving plate blurs"
    );
    // The same holds by SMAA, which draws no offset.
    assert!(
        corner(&smaa) == corner(&smaa_sharp),
        "by SMAA, what stands still far from the moving plate blurs"
    );
    // In a frame cut to while turning, the moving plate still blurs by its own motion. The far
    // stripes don't blur.
    let edge = |x: f32| pixel_of(seen(6.0), size, Vec3::new(x, 0.0, -4.0))[0];
    for x in [edge(-0.05) - 1, edge(0.95) + 1] {
        let blurs = apart(&moved_jumped, &moved_turned_sharp, x);
        assert!(
            blurs > 0.1,
            "cut to, the moving plate's edge blurs {blurs} at {x}"
        );
    }
    assert!(
        corner(&moved_jumped) == corner(&moved_turned_sharp),
        "cut to, what stands still far from the moving plate blurs"
    );
    let on_canvas = |pixels: &[u8]| region(pixels, WIDTH, [8, HEIGHT - 24], [16, 16]);
    assert!(
        on_canvas(&blurred) == on_canvas(&sharp) && on_canvas(&turned) == on_canvas(&sharp),
        "the canvas blurs"
    );
    // The stripes' contrast along a row above the plate, right of where they end.
    let contrast = |pixels: &[u8]| {
        let row = (WIDTH / 4..WIDTH).map(|x| pixel(pixels, [x, 20])[1]);
        let (least, most) = row.fold((u8::MAX, 0), |(l, m), v| (l.min(v), m.max(v)));
        most - least
    };
    assert!(
        contrast(&turned) + 40 < contrast(&turned_sharp),
        "the stripes keep their contrast as the camera turns: {} against {}",
        contrast(&turned),
        contrast(&turned_sharp)
    );
    assert!(
        contrast(&unturned) == contrast(&turned_sharp),
        "the stripes blur where the camera stands still"
    );
    // 3 pixels inside the plate's top edge, nothing changes. 3 pixels above, none of its red shows.
    let top = pixel_of(seen(6.0), size, Vec3::new(0.45, 0.5, -4.0));
    let (inside, above) = ([top[0], top[1] + 3], [top[0], top[1] - 3]);
    assert!(
        !differs(pixel(&turned, inside), pixel(&turned_sharp, inside), 4),
        "the plate's top edge blurs into it as the camera turns about its up, at {inside:?}"
    );
    let [r, _, b, _] = pixel(&turned, above);
    assert!(
        r < b + 10,
        "the plate's top edge blurs past it as the camera turns about its up, at {above:?}"
    );
    compare(
        "motion_blur",
        WIDTH * 2,
        HEIGHT,
        &side_by_side_of(&[&blurred, &turned], WIDTH, HEIGHT),
    );
}

/// A lens vignettes, fringes and grains the view, without a tonemapper.
///
/// - The vignette follows the cos⁴ law, `(1 + (r / R)²)⁻²`, where R is the corners' distance.
/// - Chromatic aberration moves red out and blue in by 4% of the distance from the middle.
/// - Grain is at most a fifth, its deviation within a tenth of the triangular law's. Each frame
///   has its own grain, and the grain is alike across renderers.
///
/// The canvas shows as drawn, also over grain 1 on light of 65,504.
fn lenses_vignette_fringe_and_grain_the_view() {
    const WIDTH: u32 = 256;
    const HEIGHT: u32 = 144;
    let size = [WIDTH, HEIGHT];
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: HEIGHT as f32,
            near: -1.0,
            far: 1.0,
        },
        ..Viewpoint::default()
    };
    let viewport = filling(size);
    // From the view's top left, a unit to a pixel.
    let rectangle = |min: [f32; 2], max: [f32; 2]| {
        let middle = Vec2::new(min[0] + max[0], min[1] + max[1]) * 0.5;
        let at = Vec3::new(
            middle.x - WIDTH as f32 / 2.0,
            HEIGHT as f32 / 2.0 - middle.y,
            0.0,
        );
        let side = Vec3::new(max[0] - min[0], max[1] - min[1], 1.0);
        Mat4::from_scale_rotation_translation(side, Quat::IDENTITY, at)
    };
    let white = Vec4::ONE;
    // A white canvas square, 8 pixels from the bottom left.
    let mut canvas = Draws::default();
    let placed = Mat4::from_translation(Vec3::new(16.0, 16.0, 0.0))
        * Mat4::from_scale(Vec3::new(16.0, 16.0, 1.0));
    canvas.push_sprite(placed, Sprite::default());
    // Renders `frames` frames from a renderer of its own, uploading through the graphics queue.
    // That queue's copies are drawable at once, so frame numbers, and so the grain, match each run.
    let render_as =
        |draw: &dyn Fn(&mut Stores) -> Draws, clear: f32, lens, frames: usize, antialiasing| {
            let mut renderer = renderer_uploading(WIDTH, HEIGHT, Some(UploadPath::GraphicsQueue));
            let mut stores = Stores::default();
            let draws = draw(&mut stores);
            settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
            let mut drawn = Vec::new();
            for _ in 0..frames {
                let data = RenderData {
                    clear_color: [clear, clear, clear, 1.0],
                    lens,
                    antialiasing,
                    canvas: &canvas,
                    ..stores.data(viewport, viewpoint, &draws)
                };
                render_without_ui(&mut renderer, data);
                drawn.push(frame_pixels(&mut renderer));
            }
            shut_down(renderer);
            drawn
        };
    let render = |draw: &dyn Fn(&mut Stores) -> Draws, clear, lens, frames| {
        render_as(draw, clear, lens, frames, Antialiasing::None)
    };
    let nothing = |_: &mut Stores| Draws::default();
    let flat = |stores: &mut Stores| {
        let flat = flat_shader(&mut stores.shaders);
        (flat, square(&mut stores.meshes))
    };
    let on_canvas = |pixels: &[u8]| region(pixels, WIDTH, [8, HEIGHT - 24], [16, 16]);
    let canvas_white = vec![255; 16 * 16 * 4];
    let vignetted = Lens {
        vignette: 1.0,
        ..Lens::NONE
    };
    let vignette = render(&nothing, 0.5, vignetted, 1).remove(0);
    // The same holds antialiased. The lens then reads what the resolve writes for the frame after,
    // or what SMAA blends.
    let antialiased = render_as(&nothing, 0.5, vignetted, 4, Antialiasing::Taa).remove(3);
    let smaa = render_as(&nothing, 0.5, vignetted, 1, Antialiasing::Smaa).remove(0);
    for [x, y] in [
        [0, 0],
        [255, 143],
        [128, 72],
        [40, 100],
        [200, 20],
        [128, 0],
    ] {
        let middle = Vec2::new(x as f32 + 0.5, y as f32 + 0.5) - Vec2::new(128.0, 72.0);
        let away = middle.length() / Vec2::new(128.0, 72.0).length();
        let lit = 1.0 / (1.0 + away * away);
        let want = encoded(0.5 * lit * lit);
        for (frame, way) in [
            (&vignette, "drawn"),
            (&antialiased, "antialiased"),
            (&smaa, "by SMAA"),
        ] {
            let got = pixel_at(frame, WIDTH, [x, y]);
            assert!(
                (0..3).all(|c| got[c].abs_diff(want) <= 1),
                "{way}, the vignette makes ({x}, {y}) {got:?}, not {want}"
            );
        }
    }
    for frame in [&vignette, &antialiased, &smaa] {
        assert!(on_canvas(frame) == canvas_white, "the canvas is vignetted");
    }
    let fringed = Lens {
        chromatic_aberration: 4.0,
        ..Lens::NONE
    };
    let bar = |stores: &mut Stores| {
        let (flat, square) = flat(stores);
        let mut draws = Draws::default();
        draws.push(square, flat, rectangle([16.0, 16.0], [64.0, 48.0]), white);
        draws
    };
    let fringe = render(&bar, 0.0, fringed, 1).remove(0);
    let at = |[x, y]: [u32; 2]| pixel_at(&fringe, WIDTH, [x, y]);
    let [r, g, b, _] = at([13, 32]);
    assert!(
        r > 200 && g < 30 && b < 30,
        "out from the left edge, {:?}",
        [r, g, b]
    );
    let [r, g, b, _] = at([65, 32]);
    assert!(
        b > 200 && r < 30 && g < 30,
        "out from the right edge, {:?}",
        [r, g, b]
    );
    assert!(
        at([40, 32]).iter().all(|&c| c > 240),
        "within, {:?}",
        at([40, 32])
    );
    assert!(on_canvas(&fringe) == canvas_white, "the canvas is fringed");
    let grained = Lens {
        grain: 0.2,
        ..Lens::NONE
    };
    let grain = render(&nothing, 0.5, grained, 2);
    let again = render(&nothing, 0.5, grained, 2);
    assert!(
        grain == again,
        "the grain of a frame's number differs from run to run"
    );
    assert!(
        grain[0] != grain[1],
        "the grain is the same from frame to frame"
    );
    let light: Vec<f32> = (grain[1].as_chunks::<4>().0.iter())
        .map(|pixel| decoded(pixel[1]))
        .collect();
    let mean = light.iter().sum::<f32>() / light.len() as f32;
    assert!((mean - 0.5).abs() < 0.005, "the grain's mean is {mean}");
    // Only the canvas's pixels stray, because the canvas keeps its white.
    let canvas_pixels = 16 * 16;
    let strays = light
        .iter()
        .filter(|&&l| !(0.39..=0.61).contains(&l))
        .count();
    assert!(
        strays <= canvas_pixels,
        "{strays} pixels stray past a fifth of the gray's light"
    );
    // Off the canvas, the deviation is the triangular law's, √(1/6), times the grain's most,
    // 0.5 × 0.2. Rounding to 8 bits, about a hundredth of it, can't cross the bound. Half or twice
    // the grain would.
    let gray: Vec<f32> = (light.iter().enumerate())
        .filter(|&(i, _)| {
            let (x, y) = (i as u32 % WIDTH, i as u32 / WIDTH);
            !((8..24).contains(&x) && (HEIGHT - 24..HEIGHT - 8).contains(&y))
        })
        .map(|(_, &l)| l)
        .collect();
    let count = gray.len() as f32;
    let middle = gray.iter().sum::<f32>() / count;
    let squares: f32 = gray.iter().map(|&l| (l - middle) * (l - middle)).sum();
    let deviation = (squares / count).sqrt();
    let law = 0.5 * 0.2 * (1.0f32 / 6.0).sqrt();
    assert!(
        (deviation / law - 1.0).abs() < 0.1,
        "the grain's standard deviation is {deviation}, against the triangular law's {law}"
    );
    assert!(
        on_canvas(&grain[1]) == canvas_white,
        "the canvas is grained"
    );
    // Grain keeps light of a half float's most at that most. Otherwise the canvas would blend over
    // infinities into NaN, and NaN shows black.
    let brightest = Lens {
        grain: 1.0,
        ..Lens::NONE
    };
    let bright = render(&nothing, 65_504.0, brightest, 1).remove(0);
    assert!(
        on_canvas(&bright) == canvas_white,
        "the canvas over grained light at a half float's brightest isn't white"
    );
    let all = Lens {
        vignette: 0.6,
        chromatic_aberration: 2.0,
        grain: 0.1,
    };
    let squares = |stores: &mut Stores| {
        let (flat, square) = flat(stores);
        let mut draws = Draws::default();
        for [x, y] in [
            [24.0, 20.0],
            [216.0, 20.0],
            [24.0, 108.0],
            [216.0, 108.0],
            [120.0, 56.0],
        ] {
            draws.push(square, flat, rectangle([x, y], [x + 16.0, y + 16.0]), white);
        }
        draws
    };
    let together = render(&squares, 0.3, all, 1).remove(0);
    compare("lens", WIDTH, HEIGHT, &together);
}

/// Lays `frames`, each `width` by `height`, side by side in a row, like a reference holds them.
fn side_by_side_of(frames: &[&[u8]], width: u32, height: u32) -> Vec<u8> {
    let row = (width * 4) as usize;
    (0..height as usize)
        .flat_map(|y| {
            frames
                .iter()
                .flat_map(move |frame| &frame[y * row..(y + 1) * row])
        })
        .copied()
        .collect()
}

/// A shader shows the frame's data: the camera's position left, time and exposure right.
///
/// While adapting, the exposure is the first frame's metering, two frames later.
fn shaders_read_the_frames_data() {
    const SIZE: u32 = 16;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let shader = (stores.shaders)
        .add::<[f32; 3], Vec4>("frame data", &shader("frame_data.slang"), Blend::Opaque)
        .expect("a shader");
    let square = square(&mut stores.meshes);
    let mut draws = Draws::default();
    let huge = Mat4::from_scale(Vec3::splat(100.0));
    draws.push(square, shader, huge, Vec4::ZERO);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.1, 0.2, 0.3),
        ..Viewpoint::default()
    };
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let data = RenderData {
        time: 0.4,
        exposure: 0.6,
        ..stores.data(viewport, viewpoint, &draws)
    };
    render_without_ui(&mut renderer, data);
    let frame = frame_pixels(&mut renderer);
    for (pixel, [r, g, b]) in [([4, 8], [0.1, 0.2, 0.3]), ([12, 8], [0.4, 0.6, 0.0])] {
        let expected = [encoded(r), encoded(g), encoded(b), 255];
        let got = pixel_at(&frame, SIZE, pixel);
        assert!(
            close(got, expected),
            "{got:?} at {pixel:?}, not {expected:?}"
        );
    }
    // The first two frames before a metering comes back, the third after.
    for i in 0..3 {
        let data = RenderData {
            time: 0.4,
            exposure: 0.6,
            auto_exposure: Some(AutoExposure::default()),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let exposure = renderer.exposure();
        let moved = (exposure / 0.6 - 1.0).abs();
        assert!(
            if i < 2 { moved < 1e-5 } else { moved > 0.5 },
            "frame {i} exposed at {exposure}"
        );
        let expected = [encoded(0.4), encoded(exposure), encoded(0.0), 255];
        let got = pixel_at(&frame_pixels(&mut renderer), SIZE, [12, 8]);
        assert!(close(got, expected), "{got:?}, not {expected:?}");
    }
    shut_down(renderer);
}

/// Lights shade model squares lit head-on by the BRDF paths traced take ([`traced_reflected`]),
/// checked at each middle.
///
/// Under `E` = π lux and roughness 1, GGX's lobe is 1/π and its visibility 1/(4 cos). The squares
/// cover unlit, emission, normal and metallic-roughness maps in each format, and maps never filled.
/// The last is specular-glossiness gray of specular 0.2 and diffuse 0.5: it diffuses 0.5 times
/// 0.8, less Fresnel's 0.2 head-on, and reflects 0.2 / 4.
///
/// - A point of 4π candela 2 above lights the first square as the sun did.
/// - With a range, the point does so by KHR_lights_punctual's window.
/// - A spot lights it alike inside its inner cone, and not at all outside its outer.
fn lights_shade_as_the_brdf_defines() {
    const SIDE: u32 = 16;
    const SQUARES: u32 = 11;
    const WIDTH: u32 = SIDE * SQUARES;
    let mut renderer = renderer(WIDTH, SIDE);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 1.0,
            near: 0.5,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    let square = model_square(&mut stores.meshes);
    // A level of 4 by 4 texels, X tilted toward +X by 60°, as a normal map holds it.
    let tilted: [u8; 4] = [238, 128, 255, 255];
    let textures = &mut stores.textures;
    let mut map = |name, texel: [u8; 4], map| {
        let pixels = [texel; 16];
        let added = textures.add(name, [4, 4], pixels.as_flattened(), Texels::Map(map));
        Sampled::of(added.expect("a map"))
    };
    let normals = map("normals", tilted, Map::Normal);
    let dielectric_surface = map("surface", [0, 255, 0, 255], Map::MetallicRoughness);
    // BC5's two channels, each a block of its endpoints and every index 0.
    let mut bc5 = [0; 16];
    bc5[..2].fill(tilted[0]);
    bc5[8..10].fill(tilted[1]);
    let normal_map = Texels::CompressedMap {
        map: Map::Normal,
        bc5: true,
        mipmapped: false,
    };
    let compressed_normals = textures.add("bc5 normals", [4, 4], &bc5[..], normal_map);
    let compressed_normals = Sampled::of(compressed_normals.expect("a BC5 map"));
    // Nearly `tilted`, because BC7's mode 6 holds only odd channels exactly. The shader ignores Z.
    let bc7_tilted: [u8; 4] = [239, 129, 255, 255];
    let bc7_normal_map = Texels::CompressedMap {
        map: Map::Normal,
        bc5: false,
        mipmapped: false,
    };
    let block = bc7_block(bc7_tilted);
    let bc7_normals = textures.add("bc7 normals", [4, 4], &block[..], bc7_normal_map);
    let bc7_normals = Sampled::of(bc7_normals.expect("a BC7 normal map"));
    // And metallic 1/255.
    let surface_map = Texels::CompressedMap {
        map: Map::MetallicRoughness,
        bc5: false,
        mipmapped: false,
    };
    let block = bc7_block([1, 255, 1, 255]);
    let compressed_surface = textures.add("bc7 surface", [4, 4], &block[..], surface_map);
    let compressed_surface = Sampled::of(compressed_surface.expect("a BC7 map"));
    let reserve = |textures: &mut Textures, name, map| {
        let reserved = textures.reserve(name, [4, 4], Texels::Map(map));
        Sampled::of(reserved.expect("a slot"))
    };
    let unfilled_normals = reserve(textures, "unfilled normals", Map::Normal);
    let unfilled_surface = reserve(textures, "unfilled surface", Map::MetallicRoughness);
    let gray = Material {
        base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let metal = Material {
        workflow: metallic(1.0, 1.0),
        ..gray
    };
    let materials = [
        gray,
        Material {
            unlit: true,
            ..gray
        },
        Material {
            base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
            emissive: Vec3::splat(0.25),
            ..metal
        },
        Material {
            normal_texture: Some(normals),
            ..gray
        },
        Material {
            normal_texture: Some(compressed_normals),
            ..gray
        },
        Material {
            normal_texture: Some(unfilled_normals),
            ..gray
        },
        Material {
            metallic_roughness_texture: dielectric_surface,
            ..metal
        },
        Material {
            metallic_roughness_texture: compressed_surface,
            ..metal
        },
        Material {
            metallic_roughness_texture: unfilled_surface,
            ..metal
        },
        Material {
            normal_texture: Some(bc7_normals),
            ..gray
        },
        Material {
            workflow: Workflow::SpecularGlossiness {
                specular: Vec3::splat(0.2),
                glossiness: 0.0,
            },
            ..gray
        },
    ];
    let at = |i: u32| Vec3::new(i as f32 - (SQUARES - 1) as f32 / 2.0, 0.0, 0.0);
    let mut draws = Draws::default();
    for (i, material) in (0..).zip(&materials) {
        let material = stores.materials.add(material);
        let draw =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        draws.push_draw(Mat4::from_translation(at(i)), &draw, 0);
    }
    let pi = Vec3::splat(PI);
    let sun = RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::NEG_Z,
        color: pi,
        range: None,
        shadow_distance: None,
    };
    stores.lights = vec![sun];
    let viewport = filling([WIDTH, SIDE]);
    // The unfilled maps' textures never stream, so frames are rendered until the rest have.
    for _ in 0..4 {
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    }
    // What `ground` shows where its normal is `cos` from the view's way and the light's, both +Z.
    let shaded = |ground: Ground, cos: f32| {
        let cos = f64::from(cos);
        let n = DVec3::new((1.0 - cos * cos).sqrt(), 0.0, cos);
        (traced_reflected(ground, n, DVec3::Z, DVec3::Z).x * std::f64::consts::PI) as f32
    };
    let gray_ground = Ground {
        base: Vec3::splat(0.5),
        metallic: 0.0,
        roughness: 1.0,
        specular: 1.0,
    };
    let lit = |cos: f32| shaded(gray_ground, cos);
    // A tilted normal as the shader makes it from the map's X and Y.
    let cos_of = |tilted: [u8; 4]| {
        let [x, y] = [tilted[0], tilted[1]].map(|byte| f32::from(byte) / 255.0 * 2.0 - 1.0);
        let z = (1.0 - x * x - y * y).sqrt();
        z / (x * x + y * y + z * z).sqrt()
    };
    let tilted_cos = cos_of(tilted);
    let flat = {
        let flat = 128.0_f32 / 255.0 * 2.0 - 1.0;
        let z = (1.0 - 2.0 * flat * flat).sqrt();
        z / (2.0 * flat * flat + z * z).sqrt()
    };
    let barely_metallic = Ground {
        metallic: 1.0 / 255.0,
        ..gray_ground
    };
    let metal_ground = Ground {
        metallic: 1.0,
        ..gray_ground
    };
    let expected = [
        lit(1.0),
        0.5,
        0.25,
        lit(tilted_cos),
        lit(tilted_cos),
        lit(flat),
        lit(1.0),
        shaded(barely_metallic, 1.0),
        shaded(metal_ground, 1.0),
        lit(cos_of(bc7_tilted)),
        0.5 * 0.8 * 0.8 + 0.2 / 4.0,
    ];
    let shown = |renderer: &mut Renderer, i: u32| {
        let frame = frame_pixels(renderer);
        pixel_at(&frame, WIDTH, [i * SIDE + SIDE / 2, SIDE / 2])
    };
    let gray_of = |value: f32| {
        let byte = encoded(value);
        [byte, byte, byte, 255]
    };
    for (i, value) in (0..).zip(expected) {
        let got = shown(&mut renderer, i);
        assert!(
            close(got, gray_of(value)),
            "square {i} shows {got:?}, not {value} encoded, {:?}",
            gray_of(value)
        );
    }
    let over_first = at(0) + Vec3::new(0.0, 0.0, 2.0);
    let point = RenderLight {
        kind: RenderLightKind::Point,
        position: over_first,
        color: Vec3::splat(4.0 * PI),
        ..sun
    };
    let reach2 = (2.0_f32 / 2.5) * (2.0 / 2.5);
    let window = 1.0 - reach2 * reach2;
    let spot = RenderLight {
        kind: RenderLightKind::Spot {
            inner: 0.1,
            outer: 0.2,
        },
        ..point
    };
    let cases = [
        (point, [(0, lit(1.0))]),
        (
            RenderLight {
                range: Some(2.5),
                ..point
            },
            [(0, lit(1.0) * window)],
        ),
        (spot, [(0, lit(1.0))]),
    ];
    for (light, checks) in cases {
        stores.lights = vec![light];
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        for (i, value) in checks {
            let got = shown(&mut renderer, i);
            assert!(
                close(got, gray_of(value)),
                "{light:?}: square {i} shows {got:?}, not {value} encoded"
            );
        }
    }
    // Outside the spot's outer cone, the dielectric of the metallic-roughness map shows nothing.
    assert!(close(shown(&mut renderer, 6), [0, 0, 0, 255]));
    shut_down(renderer);
}

/// Back faces flip their normal maps, on squares lit from above and in front.
///
/// A back face whose map tilts toward +Y shows like a front tilted toward -Y. glTF flips a back
/// face's whole tangent space, bitangent too. A front mirrored across X winds the other way, yet
/// shows like the unmirrored one, double-sided or not.
fn back_faces_flip_their_normal_maps() {
    const SIDE: u32 = 16;
    const WIDTH: u32 = 5 * SIDE;
    let mut renderer = renderer(WIDTH, SIDE);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 1.0,
            near: 0.5,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    let square = model_square(&mut stores.meshes);
    // Levels of 4 by 4 texels, Y of -127/255 and 127/255, as a normal map holds them: about 30°.
    let mut map = |name, y: u8| {
        let pixels = [[128, y, 255, 255]; 16];
        let texels = Texels::Map(Map::Normal);
        let added = stores
            .textures
            .add(name, [4, 4], pixels.as_flattened(), texels);
        Sampled::of(added.expect("a map"))
    };
    let (down, up) = (map("tilted down", 64), map("tilted up", 191));
    let at = |i: f32| Mat4::from_translation(Vec3::new(i - 2.0, 0.0, 0.0));
    let mirrored = Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0));
    let squares = [
        (down, true, at(0.0)),
        (up, true, at(1.0) * Mat4::from_rotation_y(PI)),
        (up, true, at(2.0)),
        (down, true, at(3.0) * mirrored),
        (down, false, at(4.0) * mirrored),
    ];
    let mut draws = Draws::default();
    for (normals, double_sided, transform) in squares {
        let material = stores.materials.add(&Material {
            base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
            workflow: metallic(0.0, 1.0),
            double_sided,
            normal_texture: Some(normals),
            ..Material::default()
        });
        let draw =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        draws.push_draw(transform, &draw, 0);
    }
    stores.lights = vec![RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::new(0.0, -1.0, -1.0).normalize(),
        color: Vec3::splat(PI),
        range: None,
        shadow_distance: None,
    }];
    let viewport = filling([WIDTH, SIDE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // Renders past the frame the mesh became drawable in, because that frame drew it by its
    // indices.
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let frame = frame_pixels(&mut renderer);
    let [down, back, up, mirrored, mirrored_one_side] =
        [0, 1, 2, 3, 4].map(|i| pixel_at(&frame, WIDTH, [i * SIDE + SIDE / 2, SIDE / 2]));
    assert!(
        close(back, down),
        "the back shows {back:?}, not {down:?}, as the front tilted down does"
    );
    assert!(
        !close(back, up),
        "the back shows {back:?}, as the front tilted up does"
    );
    for (sided, shown) in [("double", mirrored), ("single", mirrored_one_side)] {
        assert!(
            close(shown, down),
            "the {sided}-sided front mirrored shows {shown:?}, not {down:?}, as it does unmirrored"
        );
    }
    shut_down(renderer);
}

/// A model's sphere of `radius` about the origin, `rings` from pole to pole and `segments` around.
///
/// Normals point out, and tangents point eastward along latitude.
fn sphere(meshes: &mut Meshes, radius: f32, rings: u32, segments: u32) -> Mesh<PackedVertex> {
    let (vertices, indices) = sphere_of(radius, rings, segments);
    add_model(meshes, "sphere", &vertices, &indices)
}

/// The vertices and indices of [`sphere`]'s mesh.
fn sphere_of(radius: f32, rings: u32, segments: u32) -> (Vec<ModelVertex>, Vec<u32>) {
    use math::libm::{cosf, sinf};
    let mut vertices = Vec::new();
    for ring in 0..=rings {
        let polar = PI * ring as f32 / rings as f32;
        for segment in 0..=segments {
            let around = 2.0 * PI * segment as f32 / segments as f32;
            let normal = Vec3::new(
                sinf(polar) * cosf(around),
                cosf(polar),
                -sinf(polar) * sinf(around),
            );
            vertices.push(ModelVertex {
                position: normal * radius,
                uv: Vec2::new(segment as f32 / segments as f32, ring as f32 / rings as f32),
                color: Vec4::ONE,
                normal,
                tangent: Vec4::new(-sinf(around), 0.0, -cosf(around), 1.0),
            });
        }
    }
    let mut indices = Vec::new();
    let across = segments + 1;
    for ring in 0..rings {
        for segment in 0..segments {
            let at = ring * across + segment;
            let (below, next) = (at + across, at + 1);
            indices.extend_from_slice(&[at, below, next, next, below, below + 1]);
        }
    }
    (vertices, indices)
}

/// Lit spheres of one color match their reference.
///
/// The spheres are opaque, rough 0 to 1 left to right and metallic 0 to 1 top to bottom. They are
/// lit from the upper left front, seen in perspective, through PBR Neutral.
fn lit_spheres_match_their_reference() {
    const SIZE: u32 = 200;
    const STEPS: u32 = 5;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 9.0),
        projection: Projection::Perspective {
            fov: PI / 6.0,
            near: 0.5,
        },
        ..Viewpoint::default()
    };
    let sphere = sphere(&mut stores.meshes, 0.42, 24, 48);
    let mut draws = Draws::default();
    let step = |i: u32| i as f32 / (STEPS - 1) as f32;
    for row in 0..STEPS {
        for column in 0..STEPS {
            let material = Material {
                base_color: Vec4::new(0.9, 0.45, 0.2, 1.0),
                workflow: metallic(step(row), step(column)),
                ..Material::default()
            };
            let material = stores.materials.add(&material);
            let draw =
                MeshDraw::with_material(sphere, material, &stores.materials, &mut stores.shaders);
            let middle = (STEPS - 1) as f32 / 2.0;
            let at = Vec3::new(column as f32 - middle, middle - row as f32, 0.0);
            draws.push_draw(Mat4::from_translation(at), &draw, 0);
        }
    }
    stores.lights = vec![RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::new(1.0, -1.0, -1.0).normalize(),
        color: Vec3::splat(4.0),
        range: None,
        shadow_distance: None,
    }];
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let data = RenderData {
        tonemapper: Tonemapper::PbrNeutral,
        ..stores.data(viewport, viewpoint, &draws)
    };
    render_without_ui(&mut renderer, data);
    check(renderer, "lit_spheres", SIZE, SIZE);
}

/// A floor and spheres under many lights match their references.
///
/// The lights are 81 points in a grid past the views' edges (some shine in from outside), four
/// spots, a far point without a range and a shadowing sun. The scene is drawn in perspective and
/// orthographically. The references are drawn with every light shading every fragment.
fn many_lights_match_their_reference() {
    const WIDTH: u32 = 256;
    const HEIGHT: u32 = 144;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let ball = sphere(&mut stores.meshes, 0.6, 16, 32);
    let floor = Material {
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let shiny = Material {
        base_color: Vec4::new(0.8, 0.8, 0.8, 1.0),
        workflow: metallic(0.0, 0.4),
        ..Material::default()
    };
    let mut draws = Draws::default();
    let floor = stores.materials.add(&floor);
    let floor = MeshDraw::with_material(square, floor, &stores.materials, &mut stores.shaders);
    draws.push_draw(facing_up(24.0, Vec3::ZERO), &floor, 0);
    let shiny = stores.materials.add(&shiny);
    let ball = MeshDraw::with_material(ball, shiny, &stores.materials, &mut stores.shaders);
    for at in [
        [-2.5, -1.0],
        [0.0, 1.5],
        [2.5, -1.0],
        [-1.0, -3.5],
        [3.5, 2.5],
    ] {
        let at = Vec3::new(at[0], 0.6, at[1]);
        draws.push_draw(Mat4::from_translation(at), &ball, 0);
    }
    let colors = [
        Vec3::new(1.0, 0.2, 0.2),
        Vec3::new(0.2, 1.0, 0.2),
        Vec3::new(0.2, 0.3, 1.0),
        Vec3::new(1.0, 0.9, 0.2),
        Vec3::new(1.0, 0.2, 1.0),
        Vec3::new(0.2, 1.0, 1.0),
    ];
    let mut lights = Vec::new();
    for row in 0..9 {
        for column in 0..9 {
            let at = Vec3::new(column as f32 * 1.5 - 6.0, 0.8, row as f32 * 1.5 - 6.0);
            lights.push(RenderLight {
                kind: RenderLightKind::Point,
                position: at,
                direction: Vec3::NEG_Y,
                color: colors[(row * 9 + column) % colors.len()],
                range: Some(2.2),
                shadow_distance: None,
            });
        }
        // The sun goes among them, not first, because a world's lights come in any order.
        if row == 4 {
            lights.push(sun(Vec3::new(0.4, -1.0, -0.3), Some(40.0)));
        }
    }
    for at in [[-3.0, -3.0], [3.0, -3.0], [-3.0, 3.0], [3.0, 3.0]] {
        lights.push(RenderLight {
            kind: RenderLightKind::Spot {
                inner: 0.3,
                outer: 0.5,
            },
            position: Vec3::new(at[0], 4.0, at[1]),
            direction: Vec3::NEG_Y,
            color: Vec3::splat(3.0),
            range: Some(7.0),
            shadow_distance: None,
        });
    }
    lights.push(RenderLight {
        kind: RenderLightKind::Point,
        position: Vec3::new(0.0, 3.0, -9.0),
        direction: Vec3::NEG_Y,
        color: Vec3::new(2.0, 1.4, 0.8),
        range: None,
        shadow_distance: None,
    });
    stores.lights = lights;
    let viewport = filling([WIDTH, HEIGHT]);
    let tilt = -math::libm::atan2f(7.0, 10.0);
    let perspective = Viewpoint {
        position: DVec3::new(0.0, 7.0, 10.0),
        rotation: Quat::from_rotation_x(tilt),
        projection: Projection::Perspective {
            fov: FRAC_PI_4,
            near: 0.5,
        },
    };
    settle(&mut renderer, &mut stores, viewport, perspective, &draws);
    compare("many_lights", WIDTH, HEIGHT, &frame_pixels(&mut renderer));
    let orthographic = looking_down(Vec3::new(0.0, 10.0, 0.0), 12.0, 20.0);
    render_without_ui(&mut renderer, stores.data(viewport, orthographic, &draws));
    check(renderer, "many_lights_orthographic", WIDTH, HEIGHT);
}

/// A sky's texture of `size` texels, each `texel(x, y)`'s linear RGB, made by [`sky_pixels`].
fn sky_texture(
    textures: &mut Textures,
    size: [u32; 2],
    texel: impl Fn(u32, u32) -> [f32; 3],
) -> Texture {
    textures
        .add("sky", size, sky_pixels(size, texel), Texels::Hdr)
        .expect("a sky")
}

/// The pixels of a sky's image of `size` texels, each `texel(x, y)`'s linear RGB with alpha 1.
///
/// The pixels are laid out the way [`Texels::Hdr`] takes them.
fn sky_pixels(size: [u32; 2], texel: impl Fn(u32, u32) -> [f32; 3]) -> Vec<u8> {
    let mut pixels = Vec::new();
    for y in 0..size[1] {
        for x in 0..size[0] {
            let [r, g, b] = texel(x, y);
            for channel in [r, g, b, 1.0] {
                pixels.extend(math::to_half(channel).to_ne_bytes());
            }
        }
    }
    pixels
}

/// A uniform sky of 0.5 lights white as itself, on squares with no lights.
///
/// - A white metal shows 0.5, because what its GGX scatters more than once keeps its reflection
///   whole, as Cycles' Multiscatter GGX adds it.
/// - A white dielectric shows 0.5, smooth or rough: its coat reflects its albedo, and its base
///   gives off the rest (dielectric.slang).
/// - A smooth colored metal shows its color of the 0.5.
/// - A half occlusion map shows half.
/// - Unlit shows its color.
/// - A white dielectric of specular factor 0 shows 0.5, Lambertian: its coat reflects nothing.
///
/// A new sky image prefilters again once it shows.
fn a_uniform_sky_lights_white_as_itself() {
    const SIDE: u32 = 16;
    const SQUARES: u32 = 8;
    const WIDTH: u32 = SIDE * (SQUARES + 1);
    let mut renderer = renderer(WIDTH, SIDE);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 1.0,
            near: 0.5,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    // 2 times the luminance of 0.25 gives 0.5, below where brighter values clamp.
    let sky = sky_texture(&mut stores.textures, [128, 64], |_, _| [2.0; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 0.25,
        rotation: 0.0,
    });
    let half_occluded = stores.textures.add(
        "occlusion",
        [4, 4],
        [[128, 255, 255, 255]; 16].as_flattened(),
        Texels::Map(Map::MetallicRoughness),
    );
    let half_occluded = Sampled::of(half_occluded.expect("an occlusion map"));
    let square = model_square(&mut stores.meshes);
    let white = Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let tint = Vec4::new(1.0, 0.5, 0.25, 1.0);
    let materials = [
        white,
        Material {
            workflow: metallic(0.0, 0.0),
            ..white
        },
        Material {
            workflow: metallic(1.0, 0.5),
            ..white
        },
        Material {
            workflow: metallic(1.0, 1.0),
            ..white
        },
        Material {
            base_color: tint,
            workflow: metallic(1.0, 0.0),
            ..white
        },
        Material {
            occlusion_texture: half_occluded,
            ..white
        },
        Material {
            base_color: Vec4::new(0.3, 0.3, 0.3, 1.0),
            unlit: true,
            ..white
        },
        Material {
            specular: 0.0,
            ..white
        },
    ];
    let at = |i: u32| Vec3::new(i as f32 - SQUARES as f32 / 2.0, 0.0, 0.0);
    let mut draws = Draws::default();
    for (i, material) in (0..).zip(&materials) {
        let material = stores.materials.add(material);
        let draw =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        draws.push_draw(Mat4::from_translation(at(i)), &draw, 0);
    }
    let viewport = filling([WIDTH, SIDE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let frame = frame_pixels(&mut renderer);
    let occluded = 0.5 * 128.0 / 255.0;
    let expected = [
        [0.5; 3],
        [0.5; 3],
        [0.5; 3],
        [0.5; 3],
        [0.5 * tint.x, 0.5 * tint.y, 0.5 * tint.z],
        [occluded; 3],
        [0.3; 3],
        [0.5; 3],
        // The sky, past the squares.
        [0.5; 3],
    ];
    for (i, rgb) in (0..).zip(expected) {
        let [r, g, b] = rgb.map(encoded);
        let got = pixel_at(&frame, WIDTH, [i * SIDE + SIDE / 2, SIDE / 2]);
        // A level's rounding and the table's sampling may take a smooth metal's reflection a
        // little off its color.
        let near = got
            .iter()
            .zip([r, g, b, 255])
            .all(|(&a, b)| a.abs_diff(b) <= 2);
        assert!(near, "square {i} shows {got:?}, not {rgb:?} encoded");
    }
    // The sky is prefiltered again once its texture's new image, of half the light, shows.
    let dimmer = [[math::to_half(1.0).to_ne_bytes(); 4]];
    let dimmer = dimmer.as_flattened().as_flattened().repeat(128 * 64);
    let replaced = stores
        .textures
        .replace("sky", sky, [128, 64], dimmer, Texels::Hdr);
    replaced.expect("another image");
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let frame = frame_pixels(&mut renderer);
    for (i, quarter) in [(0, 0.25), (3, 0.25), (SQUARES, 0.25)] {
        let quarter = encoded(quarter);
        let got = pixel_at(&frame, WIDTH, [i * SIDE + SIDE / 2, SIDE / 2]);
        assert!(
            close(got, [quarter, quarter, quarter, 255]),
            "square {i} shows {got:?} under the dimmer sky"
        );
    }
    shut_down(renderer);
}

/// The sky shows each way behind the world, seen through a narrow view.
///
/// The sky has a color each way, shown at luminance times exposure.
///
/// - Each diagonal round the horizon shows its middle-row column. The center faces +X, and a
///   quarter across faces -Z.
/// - Up and down show the top and bottom rows.
///
/// A BC6H block of one color shows as the GPU decodes it.
fn the_sky_shows_each_way_behind_the_world() {
    const SIZE: u32 = 3;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let colors = [
        [0.25, 0.0, 0.0],
        [0.0, 0.25, 0.0],
        [0.0, 0.0, 0.25],
        [0.25, 0.25, 0.0],
    ];
    let (top, bottom) = ([0.0, 0.25, 0.25], [0.125, 0.125, 0.125]);
    let sky = sky_texture(&mut stores.textures, [4, 3], |x, y| match y {
        0 => top,
        1 => colors[x as usize],
        _ => bottom,
    });
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 8.0,
        rotation: 0.0,
    });
    let draws = Draws::default();
    let viewport = filling([SIZE, SIZE]);
    // Faces `way`. The position doesn't matter, because the sky is as far as can be.
    let looking = |way: Vec3| Viewpoint {
        position: DVec3::new(5.0, -3.0, 2.0),
        rotation: Quat::from_rotation_arc(Vec3::NEG_Z, way),
        projection: Projection::Perspective {
            fov: 0.1,
            near: 0.5,
        },
    };
    settle(
        &mut renderer,
        &mut stores,
        viewport,
        looking(Vec3::X),
        &draws,
    );
    let ways = [
        (Vec3::new(-1.0, 0.0, -1.0), colors[0]),
        (Vec3::new(1.0, 0.0, -1.0), colors[1]),
        (Vec3::new(1.0, 0.0, 1.0), colors[2]),
        (Vec3::new(-1.0, 0.0, 1.0), colors[3]),
        (Vec3::Y, top),
        (Vec3::NEG_Y, bottom),
    ];
    for (way, color) in ways {
        let data = RenderData {
            exposure: 0.5,
            ..stores.data(viewport, looking(way.normalize()), &draws)
        };
        render_without_ui(&mut renderer, data);
        let frame = frame_pixels(&mut renderer);
        // 4 is a luminance of 8 times the exposure of 0.5.
        let [r, g, b] = color.map(|channel: f32| encoded(channel * 4.0));
        let got = pixel_at(&frame, SIZE, [1, 1]);
        assert!(
            close(got, [r, g, b, 255]),
            "looking {way}, {got:?}, not {color:?} times 4 encoded"
        );
    }
    // A BC6H mode 11 block. Its bits, from the lowest: the mode, 3, in 5 bits; two equal endpoints,
    // red, green and blue in 10 bits each; every index 0. Unsigned, a 10-bit endpoint other than 0
    // and 1023 decodes to the half float of bits 31 times it plus 15. Here that's about 0.125,
    // 0.0625 and 0.03125.
    let [r, g, b] = [396_u128, 363, 330];
    let block = (3 | r << 5 | g << 15 | b << 25 | r << 35 | g << 45 | b << 55).to_le_bytes();
    let replaced = (stores.textures).replace("sky", sky, [4, 4], &block[..], Texels::Bc6h);
    replaced.expect("a compressed sky");
    settle(
        &mut renderer,
        &mut stores,
        viewport,
        looking(Vec3::X),
        &draws,
    );
    let data = RenderData {
        exposure: 0.5,
        ..stores.data(viewport, looking(Vec3::X), &draws)
    };
    render_without_ui(&mut renderer, data);
    let frame = frame_pixels(&mut renderer);
    let color = [r, g, b].map(|endpoint| math::from_half(31 * endpoint as u16 + 15));
    let [r, g, b] = color.map(|channel| encoded(channel * 4.0));
    let got = pixel_at(&frame, SIZE, [1, 1]);
    assert!(
        close(got, [r, g, b, 255]),
        "a BC6H sky shows {got:?}, not {color:?} times 4 encoded"
    );
    shut_down(renderer);
}

/// `lit_spheres_match_their_reference`'s spheres, lit only by a sky, match their reference.
///
/// The sky shows behind them: a blue zenith to a pale horizon over dark ground, and a bright sun
/// patch high to the upper left. They're seen through PBR Neutral.
fn sky_lit_spheres_match_their_reference() {
    const SIZE: u32 = 200;
    const STEPS: u32 = 5;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 9.0),
        projection: Projection::Perspective {
            fov: PI / 6.0,
            near: 0.5,
        },
        ..Viewpoint::default()
    };
    let [width, height] = [128, 64];
    let sky = sky_texture(&mut stores.textures, [width, height], |x, y| {
        // How far up, from -1 straight down to 1 straight up, and round, from 0 at -X.
        let up = 1.0 - 2.0 * (y as f32 + 0.5) / height as f32;
        let round = (x as f32 + 0.5) / width as f32;
        let sun = (round - 0.15).abs() < 0.04 && (up - 0.6).abs() < 0.08;
        if sun {
            [40.0, 36.0, 30.0]
        } else if up > 0.0 {
            let pale = 1.0 - up;
            [0.3 + 0.6 * pale, 0.5 + 0.4 * pale, 1.0]
        } else {
            [0.12, 0.09, 0.06]
        }
    });
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let sphere = sphere(&mut stores.meshes, 0.42, 24, 48);
    let mut draws = Draws::default();
    let step = |i: u32| i as f32 / (STEPS - 1) as f32;
    for row in 0..STEPS {
        for column in 0..STEPS {
            let material = Material {
                base_color: Vec4::new(0.9, 0.45, 0.2, 1.0),
                workflow: metallic(step(row), step(column)),
                ..Material::default()
            };
            let material = stores.materials.add(&material);
            let draw =
                MeshDraw::with_material(sphere, material, &stores.materials, &mut stores.shaders);
            let middle = (STEPS - 1) as f32 / 2.0;
            let at = Vec3::new(column as f32 - middle, middle - row as f32, 0.0);
            draws.push_draw(Mat4::from_translation(at), &draw, 0);
        }
    }
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let data = RenderData {
        tonemapper: Tonemapper::PbrNeutral,
        ..stores.data(viewport, viewpoint, &draws)
    };
    render_without_ui(&mut renderer, data);
    check(renderer, "sky_lit_spheres", SIZE, SIZE);
}

/// Whether [`tracing_renderer`] traces by walking hierarchies, for `main`'s second run of the path
/// tracer's tests.
///
/// It can be a global because the tests run in turn.
static WALKED: AtomicBool = AtomicBool::new(false);

/// A renderer of `width` by `height` pixels that traces paths: through ray queries, or by walking
/// hierarchies while [`WALKED`] is set.
///
/// Returns `None` for ray queries on a GPU without them, and prints that.
fn tracing_renderer(width: u32, height: u32) -> Option<Renderer> {
    let tracing = if WALKED.load(Ordering::Relaxed) {
        Tracing::Walked
    } else {
        Tracing::Queried
    };
    let settings = Settings {
        tracing,
        ..settings(None)
    };
    match Renderer::headless_on(&harness::instance(), &settings, width, height) {
        Ok(renderer) => Some(renderer),
        Err(error) => {
            assert_eq!(error.code(), gg_gpu::codes::GPU_NO_RAY_QUERY, "{error:#}");
            println!("path traced tests skipped: {error}");
            None
        }
    }
}

/// Renders the stores' frame showing paths traced, `samples` a pixel, [`TRACED_BOUNCES`] bounces
/// each, until each pixel has taken them all, and returns its pixels.
///
/// A frame takes a path a pixel at least, except while a walk waits for a mesh's hierarchy: a GPU
/// with a transfer queue copies it over a frame or more, more under load.
fn traced(
    renderer: &mut Renderer,
    stores: &mut Stores,
    viewport: Viewport,
    viewpoint: Viewpoint,
    draws: &Draws,
    samples: u32,
) -> Vec<u8> {
    let frames = samples + 100;
    for _ in 0..frames {
        let data = RenderData {
            view_mode: Some(ViewMode::PathTraced {
                samples,
                bounces: TRACED_BOUNCES,
            }),
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(renderer, data);
        if renderer.path_traced() == Some(samples) {
            return frame_pixels(renderer);
        }
    }
    panic!(
        "{:?} of {samples} paths a pixel after {frames} frames",
        renderer.path_traced()
    );
}

/// The paths a pixel [`paths_traced_through_the_cornell_box_match_cycles`] traces, unless
/// `GG_CORNELL_PATHS` sets them.
const CORNELL_PATHS: u32 = 1_024;

/// The batches [`paths_traced_through_the_cornell_box_match_cycles`] reads its light back after:
/// their spread gives each pixel's standard error.
const CORNELL_BATCHES: u32 = 64;

/// The paths a pixel of each of the Cornell box's references took: 16 batches of 16,384, as
/// `tools/blender/cycles_reference.py` rendered them.
const CYCLES_PATHS: f64 = 262_144.0;

/// The Cornell boxes [`paths_traced_through_the_cornell_box_match_cycles`] traces: each one's name,
/// scene, and Cycles' renders of it.
const CORNELL_BOXES: [(&str, &str, [CyclesRender; 2]); 5] = [
    (
        "cornell_box",
        include_str!("references/cornell_box.txt"),
        [
            (
                1,
                include_bytes!("references/cornell_box_1.pfm"),
                include_bytes!("references/cornell_box_1_error.pfm"),
            ),
            (
                8,
                include_bytes!("references/cornell_box_8.pfm"),
                include_bytes!("references/cornell_box_8_error.pfm"),
            ),
        ],
    ),
    (
        "cornell_box_lights",
        include_str!("references/cornell_box_lights.txt"),
        [
            (
                1,
                include_bytes!("references/cornell_box_lights_1.pfm"),
                include_bytes!("references/cornell_box_lights_1_error.pfm"),
            ),
            (
                8,
                include_bytes!("references/cornell_box_lights_8.pfm"),
                include_bytes!("references/cornell_box_lights_8_error.pfm"),
            ),
        ],
    ),
    (
        "cornell_box_metal",
        include_str!("references/cornell_box_metal.txt"),
        [
            (
                1,
                include_bytes!("references/cornell_box_metal_1.pfm"),
                include_bytes!("references/cornell_box_metal_1_error.pfm"),
            ),
            (
                8,
                include_bytes!("references/cornell_box_metal_8.pfm"),
                include_bytes!("references/cornell_box_metal_8_error.pfm"),
            ),
        ],
    ),
    (
        "cornell_box_plastic",
        include_str!("references/cornell_box_plastic.txt"),
        [
            (
                1,
                include_bytes!("references/cornell_box_plastic_1.pfm"),
                include_bytes!("references/cornell_box_plastic_1_error.pfm"),
            ),
            (
                8,
                include_bytes!("references/cornell_box_plastic_8.pfm"),
                include_bytes!("references/cornell_box_plastic_8_error.pfm"),
            ),
        ],
    ),
    (
        "cornell_box_textured",
        include_str!("references/cornell_box_textured.txt"),
        [
            (
                1,
                include_bytes!("references/cornell_box_textured_1.pfm"),
                include_bytes!("references/cornell_box_textured_1_error.pfm"),
            ),
            (
                8,
                include_bytes!("references/cornell_box_textured_8.pfm"),
                include_bytes!("references/cornell_box_textured_8_error.pfm"),
            ),
        ],
    ),
];

/// Runs [`paths_traced_through_the_cornell_box_match_cycles`] as one test for each box, named for
/// the box and then `way`.
///
/// So a failure names its box. `--shard` deals tests in turn, so the boxes spread over the shards.
fn run_cornell_boxes(tests: &mut Tests, way: &str) {
    for cornell_box in CORNELL_BOXES {
        let name = format!(
            "paths_traced_through_the_cornell_box_match_cycles in {}{way}",
            cornell_box.0
        );
        tests.run(&name, || {
            paths_traced_through_the_cornell_box_match_cycles(cornell_box);
        });
    }
}

/// Paths traced through a Cornell box match Cycles' render of it, pixel by pixel.
///
/// The boxes are [`CORNELL_BOXES`]. The first is `references/cornell_box.txt`: Lambertian walls and
/// blocks lit only by the light in its ceiling, an emitter. Then it's
/// `references/cornell_box_lights.txt`, the box lit instead by three point lights and the sun, a
/// hundredfold apart, so the light each point picks changes across it. Then it's
/// `references/cornell_box_metal.txt`, its blocks rough silver and gold, lit by its ceiling's light
/// and the sun: what they scatter more than once comes by Cycles' Multiscatter GGX, which gives the
/// silver seen head-on twice the light it scatters once. Then it's
/// `references/cornell_box_plastic.txt`, its blocks black plastic, glossy and rough, lit alike: the
/// Principled BSDF's specular alone, the coat paths traced lay over a dielectric's base. Then it's
/// `references/cornell_box_textured.txt`, lit alike, its maps sampled at the nearest texel: tiles
/// on its floor, a normal map's facets on its back wall, a block whose metallic and roughness come
/// from maps, a ridged copper face, and a patterned light. Each is traced bouncing at most once,
/// then at most 8 times. Cycles rendered each
/// with the same camera and box filter, by `tools/blender/cycles_reference.py`: 16 batches of
/// 16,384 paths a pixel, their mean `BOX_B.pfm` and its standard error `BOX_B_error.pfm`, BOX the
/// box's file and B the bounces. At once, a bounce counted wrong is 14% of the light; at 8, the
/// light of 9 bounces and more is 0.08%. The engine traces [`CORNELL_PATHS`] paths a pixel and
/// reads its light back as floats after each of [`CORNELL_BATCHES`] batches, so each pixel's
/// spread over them gives its standard error. That's at least what Cycles' spread says a path of
/// its varies by: where a pixel's light comes by rare paths, as at a penumbra's end, its batches
/// may miss them all and claim no noise. Each mean's difference from Cycles', over both standard
/// errors:
///
/// - lies within 6 at every pixel, in each channel, the engine's error there the larger of its
///   own and its 3 by 3 neighbors' mean;
/// - lies within 5 for each square of 8 pixels a side;
/// - lies within 4 for the whole image, each channel's: at 1,024 paths a pixel, a bias of 0.25%
///   fails, and of 0.04% at 65,536.
///
/// A pixel whose batches missed its rare paths reads dark and claims little noise, while its
/// neighbors, lit alike, don't all miss theirs. Roulette makes such paths, as it weighs up those it
/// keeps. At 8 bounces, on their own errors, 302 of the first box's channels read 3 below Cycles
/// and 15 above, and one 6.2 below; on their neighbors', 39 and 13, and none past 4. So a mean of
/// the pixels' differences over their errors would lean below 0 though nothing does.
///
/// `GG_CORNELL_PATHS`, a multiple of the batches, checks more closely. The test writes the
/// engine's light and each pixel's difference over the errors as PFMs, and both as PNGs, the
/// difference red where the engine's is brighter and blue where it's darker, and says where.
///
/// It skips lavapipe, where a box takes about a minute and a GPU about a second. The gates still
/// run it on a GPU, and shorter path traced tests still run on lavapipe.
fn paths_traced_through_the_cornell_box_match_cycles(
    (name, text, references): (&str, &str, [CyclesRender; 2]),
) {
    let paths = std::env::var("GG_CORNELL_PATHS").map_or(CORNELL_PATHS, |paths| {
        paths.parse().expect("GG_CORNELL_PATHS is a count")
    });
    assert!(
        paths > 0 && paths.is_multiple_of(CORNELL_BATCHES),
        "GG_CORNELL_PATHS is a multiple of {CORNELL_BATCHES}"
    );
    let scene = CornellBox::read(text);
    let [width, height] = scene.size;
    let Some(mut renderer) = tracing_renderer(width, height) else {
        return;
    };
    if renderer.gpu_name().contains("llvmpipe") {
        println!("{name} skipped: it takes about a minute on lavapipe");
        return;
    }
    renderer.read_light(true);
    let mut stores = Stores {
        lights: scene.lights.clone(),
        ..Stores::default()
    };
    let draws = scene.draws(&mut stores, |_, finish| finish.material());
    let viewpoint = scene.viewpoint();
    let viewport = filling(scene.size);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let view = (viewport, viewpoint, &draws);
    for (bounces, reference, error) in references {
        let (size, cycles) = read_pfm(reference);
        let (_, cycles_error) = read_pfm(error);
        assert_eq!(size, scene.size, "the reference is of the scene's size");
        let rendered = Rendered {
            name,
            size,
            mean: &cycles,
            error: &cycles_error,
        };
        compared_with_cycles(&mut renderer, &mut stores, view, paths, bounces, rendered);
    }
}

/// The raster's lights light the Cornell box as Cycles' do, pixel by pixel.
///
/// The box is `references/cornell_box_gold.txt`: Lambertian walls, and blocks of rough gold at
/// roughness 0.25, 0.5, 0.75 and 1, lit only by three point lights and the sun. The raster draws it
/// as a view without an environment draws: unantialiased, untonemapped, and with no light casting
/// shadows. Its light is read back as floats. Cycles rendered it from the same camera, by
/// `tools/blender/cycles_reference.py`: direct light only, no object casting shadows, and a sample
/// at each pixel's middle, as the raster takes one. So each pixel shows the same point in both, lit
/// by the same lights, and only the BRDFs and the lights' units and falloff can differ. Cycles took
/// 16 batches of 16,384 paths a pixel: their mean `cornell_box_gold_direct.pfm` and its standard
/// error `cornell_box_gold_direct_error.pfm`.
///
/// - Pixels beside an edge between quads are left out. Cycles takes about one sample in 1,000 up to
///   half a pixel from the middle, whatever its filter, so it shows 0.05% to 0.1% of the light
///   across an edge 0.15 to 0.25 pixels away, far past its noise.
/// - The raster's light is held as half floats, which some GPUs round toward zero, as an M5 Max
///   does: 0.035% dark on average. A color between two half floats, drawn unlit, shows which way
///   this GPU rounds, and each light is taken at the middle of the floats its half float stands
///   for.
/// - The raster's packed corners and normals, and its rasterizer's snapped corners, move its light
///   by up to [`RASTER_PRECISION`] of it.
///
/// Each held pixel's difference from Cycles' is held as [`held_to_cycles`] says, over Cycles'
/// standard error, that rounding and that precision. The test writes the raster's light and those
/// differences in `target/tmp/cornell_box_gold`. It prints each material's light against Cycles'.
fn the_rasters_lights_match_cycles_in_the_cornell_box() {
    let scene = CornellBox::read(include_str!("references/cornell_box_gold.txt"));
    let [width, height] = scene.size;
    let mut renderer = renderer(width, height);
    renderer.read_light(true);
    let mut stores = Stores {
        lights: scene.lights.clone(),
        ..Stores::default()
    };
    let draws = scene.draws(&mut stores, |_, finish| finish.material());
    // Each quad unlit: red its index plus 1 over 64 and blue its material's over 16, which half
    // floats hold exactly, and green `PROBE`, which they don't: three quarters of the way from
    // 0.75 to the next half float, 0.75 + 1/2048.
    const PROBE: f32 = 0.75 + 0.75 / 2048.0;
    let parts = scene.quads_drawn(&mut stores, |quad, material| Material {
        base_color: Vec4::new(
            (quad + 1) as f32 / 64.0,
            PROBE,
            (material + 1) as f32 / 16.0,
            1.0,
        ),
        unlit: true,
        double_sided: true,
        ..Material::default()
    });
    let (viewport, viewpoint) = (filling(scene.size), scene.viewpoint());
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &parts);
    // Black where nothing is drawn, as Cycles' world is.
    let mut light_of = |draws: &Draws| {
        let data = RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(&mut renderer, data);
        light_read(&renderer)
    };
    let shown = light_of(&parts);
    let light = light_of(&draws);
    let quad_of: Vec<u8> = (shown.iter())
        .map(|shown| (shown.x * 64.0).round() as u8)
        .collect();
    let part_of: Vec<u8> = (shown.iter())
        .map(|shown| (shown.z * 16.0).round() as u8)
        .collect();
    let probes: HashSet<u32> = (shown.iter())
        .filter(|shown| shown.y > 0.0)
        .map(|shown| shown.y.to_bits())
        .collect();
    assert_eq!(probes.len(), 1, "every pixel rounds as the others do");
    let toward_zero = shown.iter().any(|shown| shown.y == 0.75);
    let edge = |i: usize| {
        let [x, y] = [i as u32 % width, i as u32 / width];
        let alike = |dx: i32, dy: i32| {
            let [near_x, near_y] = [x as i32 + dx, y as i32 + dy];
            let inside =
                (0..width as i32).contains(&near_x) && (0..height as i32).contains(&near_y);
            !inside || quad_of[(near_y as u32 * width + near_x as u32) as usize] == quad_of[i]
        };
        !(-1..=1).all(|dy| (-1..=1).all(|dx| alike(dx, dy)))
    };
    let left_out: Vec<bool> = (0..light.len()).map(edge).collect();
    let (size, cycles) = read_pfm(include_bytes!("references/cornell_box_gold_direct.pfm"));
    let (_, cycles_error) = read_pfm(include_bytes!(
        "references/cornell_box_gold_direct_error.pfm"
    ));
    assert_eq!(size, scene.size, "the reference is of the scene's size");
    let names: Vec<String> = (scene.materials.iter())
        .map(|(name, _)| name.clone())
        .collect();
    let by = if CUT_MESHLETS.load(Ordering::Relaxed) {
        "_by_meshlets"
    } else {
        ""
    };
    let engine = Engine {
        what: format!(
            "the raster{}, its halves rounded {}",
            by.replace('_', " "),
            if toward_zero {
                "toward zero"
            } else {
                "to the nearest"
            }
        ),
        light: &light,
        variance: &vec![DVec3::ZERO; light.len()],
        toward_zero: Some(toward_zero),
        precision: RASTER_PRECISION,
        left_out: Some(&left_out),
        light_file: format!("raster{by}"),
        z_file: format!("z{by}"),
        parts: Some(Parts {
            of: &part_of,
            names: &names,
        }),
    };
    let rendered = Rendered {
        name: "cornell_box_gold",
        size,
        mean: &cycles,
        error: &cycles_error,
    };
    held_to_cycles(&engine, &rendered);
    shut_down(renderer);
}

/// The share of its light the raster's own precision may move it by, past its rounding to half
/// floats: its packed corners and normals, and its rasterizer's snapped corners. In
/// [`the_rasters_lights_match_cycles_in_the_cornell_box`], its two ways of finding a pixel's point,
/// forward and by meshlets, differ by up to 0.026% over a square of 8 pixels.
const RASTER_PRECISION: f64 = 2e-4;

/// A Cornell box's reference: the most a path bounces, then Cycles' mean and its standard error as
/// PFMs.
type CyclesRender = (u32, &'static [u8], &'static [u8]);

/// Cycles' render of a Cornell box at some bounces: the box's name, which names the folder the
/// test writes in, the render's size, and each pixel's mean and its standard error, top row first.
struct Rendered<'a> {
    name: &'a str,
    size: [u32; 2],
    mean: &'a [Vec3],
    error: &'a [Vec3],
}

/// Checks the light `view` shows, traced `paths` a pixel bouncing at most `bounces` times, against
/// Cycles' render of it, as [`paths_traced_through_the_cornell_box_match_cycles`] says.
fn compared_with_cycles(
    renderer: &mut Renderer,
    stores: &mut Stores,
    view: (Viewport, Viewpoint, &Draws),
    paths: u32,
    bounces: u32,
    rendered: Rendered,
) {
    let pixels = (rendered.size[0] * rendered.size[1]) as usize;
    // Each pixel's mean so far, and the sum of its batches' squared means.
    let mut mean = vec![Vec3::ZERO; pixels];
    let mut squares = vec![DVec3::ZERO; pixels];
    for batch in 1..=CORNELL_BATCHES {
        let read = traced_light(
            renderer,
            stores,
            view,
            batch * (paths / CORNELL_BATCHES),
            bounces,
        );
        for ((now, before), squares) in read.iter().zip(&mut mean).zip(&mut squares) {
            let batch_mean = *now * batch as f32 - *before * (batch - 1) as f32;
            *squares += (batch_mean * batch_mean).as_dvec3();
            *before = *now;
        }
    }
    // The variance of each pixel's mean: its batches' spread, or at least what Cycles' spread says a
    // path of its varies by.
    let batches = f64::from(CORNELL_BATCHES);
    let variance: Vec<DVec3> = (mean.iter().zip(&squares).zip(rendered.error))
        .map(|((mean, squares), cycles_error)| {
            let mean = mean.as_dvec3();
            let spread = (*squares - batches * mean * mean) / (batches - 1.0);
            let error = cycles_error.as_dvec3();
            (spread.max(DVec3::ZERO) / batches).max(error * error * CYCLES_PATHS / f64::from(paths))
        })
        .collect();
    let engine = Engine {
        what: format!("{paths} paths a pixel bouncing up to {bounces} times"),
        light: &mean,
        variance: &variance,
        toward_zero: None,
        precision: 0.0,
        left_out: None,
        light_file: format!("traced_{bounces}"),
        z_file: format!("z_{bounces}"),
        parts: None,
    };
    held_to_cycles(&engine, &rendered);
}

/// The light an engine rendered of a Cornell box, which [`held_to_cycles`] holds to Cycles'.
struct Engine<'a> {
    /// What rendered it, for the summary.
    what: String,
    /// Each pixel's light, top row first, and its mean's variance: 0 where nothing varies.
    light: &'a [Vec3],
    variance: &'a [DVec3],
    /// Whether the GPU rounded the light toward zero as it stored it in half floats, else to the
    /// nearest. Where that's unknown, the rounding counts as a part in 1,000 either way.
    toward_zero: Option<bool>,
    /// The share of its light the engine's own precision may move it by, past its rounding: 0 for
    /// an engine whose noise hides it.
    precision: f64,
    /// The pixels left out, each true: none where `None`.
    left_out: Option<&'a [bool]>,
    /// The names of the images the light and each pixel's difference over the errors are written
    /// as, without their extensions.
    light_file: String,
    z_file: String,
    /// What each pixel shows, for a summary of each part's light.
    parts: Option<Parts<'a>>,
}

/// What each pixel of a box shows: a part's index plus 1, 0 for none, and each part's name.
struct Parts<'a> {
    of: &'a [u8],
    names: &'a [String],
}

/// Checks `engine`'s light against Cycles' `rendered`, as
/// [`paths_traced_through_the_cornell_box_match_cycles`] says.
///
/// - A pixel's error is the larger of its own and its 3 by 3 neighbors' mean.
/// - Each mean's difference from Cycles', over both standard errors and the rounding of the
///   engine's to a half float, lies within 6 at every pixel, within 5 for each square of 8 pixels a
///   side, and within 4 for the image, over the pixels not left out.
/// - Where the GPU's rounding is known, it's uniform over a half float's step at a pixel. Over a
///   square and the image it counts in full, with the engine's `precision`, past the errors:
///   neighbors on a smooth surface round alike.
///
/// Writes the light and each pixel's difference over the errors in the box's folder, as PFMs and
/// PNGs, and prints where, with each part's light against Cycles' where `engine` has parts.
fn held_to_cycles(engine: &Engine, rendered: &Rendered) {
    let Rendered {
        name,
        size,
        mean: cycles,
        error: cycles_error,
    } = *rendered;
    let [width, height] = size;
    let pixels = (width * height) as usize;
    let held = |i: usize| engine.left_out.is_none_or(|left_out| !left_out[i]);
    // Each light as the middle of the floats its half float stands for, and its rounding's
    // variance: uniform over a half float's step where the GPU's rounding is known, else a part in
    // 2^11 taken as a part in 1,000.
    let step = |half: f32| {
        let exponent = math::libm::floorf(math::libm::log2f(half.max(f32::MIN_POSITIVE)));
        math::libm::exp2f(exponent.max(-14.0) - 10.0)
    };
    let mean: Vec<Vec3> = (engine.light.iter())
        .map(|light| match engine.toward_zero {
            Some(true) => *light + Vec3::from_array(light.to_array().map(step)) * 0.5,
            _ => *light,
        })
        .collect();
    let rounding = |i: usize, channel: usize| match engine.toward_zero {
        Some(_) => {
            let step = f64::from(step(engine.light[i][channel]));
            step * step / 12.0
        }
        None => {
            let part = 1e-3 * f64::from(mean[i][channel].max(cycles[i][channel])) + 1e-6;
            part * part
        }
    };
    let precision = |i: usize, channel: usize| {
        engine.precision * f64::from(mean[i][channel].max(cycles[i][channel]))
    };
    // What a square's and the image's differences may hold past their errors, in full: each
    // pixel's rounding and precision, where its rounding is known.
    let allowed = |i: usize, channel: usize| match engine.toward_zero {
        Some(_) => 0.5 * f64::from(step(engine.light[i][channel])) + precision(i, channel),
        None => 0.0,
    };
    // What a pixel's own difference is held to: the larger of that and its 3 by 3 neighbors' mean.
    let pooled: Vec<DVec3> = (0..pixels)
        .map(|i| {
            let [x, y] = [i as u32 % width, i as u32 / width];
            let (mut sum, mut count) = (DVec3::ZERO, 0.0);
            for near_y in y.saturating_sub(1)..=(y + 1).min(height - 1) {
                for near_x in x.saturating_sub(1)..=(x + 1).min(width - 1) {
                    sum += engine.variance[(near_y * width + near_x) as usize];
                    count += 1.0;
                }
            }
            engine.variance[i].max(sum / count)
        })
        .collect();
    // Each mean's variance about Cycles', of the engine's `variances`: both standard errors
    // squared, then at a pixel the rounding and precision, and over squares and the image the
    // rounding where it's unknown.
    let errors = |variances: &[DVec3], i: usize, channel: usize| {
        let reference = f64::from(cycles_error[i][channel]) * f64::from(cycles_error[i][channel]);
        variances[i][channel] + reference
    };
    let variance = |variances: &[DVec3], i: usize, channel: usize| {
        let precision = precision(i, channel);
        errors(variances, i, channel) + rounding(i, channel) + precision * precision
    };
    let spread = |i: usize, channel: usize| match engine.toward_zero {
        Some(_) => errors(engine.variance, i, channel),
        None => errors(engine.variance, i, channel) + rounding(i, channel),
    };
    // How far differences summing to `differs` stray, past `allowed` of them, over errors of
    // variance `varies`.
    let strays = |differs: f64, allowed: f64, varies: f64| {
        let past = (differs.abs() - allowed).max(0.0);
        if past > 0.0 {
            past.copysign(differs) / varies.sqrt()
        } else {
            0.0
        }
    };
    let difference =
        |i: usize, channel: usize| f64::from(mean[i][channel]) - f64::from(cycles[i][channel]);
    let mut z = vec![DVec3::ZERO; pixels];
    let mut worst = (0.0, 0, 0);
    for (i, z) in z.iter_mut().enumerate().filter(|(i, _)| held(*i)) {
        for channel in 0..3 {
            z[channel] = difference(i, channel) / variance(&pooled, i, channel).sqrt();
            if z[channel].abs() > f64::abs(worst.0) {
                worst = (z[channel], i, channel);
            }
        }
    }
    // How far the pixels' differences over their errors spread: about 1 where the errors are
    // right.
    let held_count = (0..pixels).filter(|i| held(*i)).count();
    let count = 3.0 * held_count as f64;
    let mean_z = z.iter().map(|z| z.element_sum()).sum::<f64>() / count;
    let spread_z =
        (z.iter().map(|z| z.length_squared()).sum::<f64>() / count - mean_z * mean_z).sqrt();
    let image_z: [f64; 3] = std::array::from_fn(|channel| {
        let held_pixels = || (0..pixels).filter(|i| held(*i));
        let differs: f64 = held_pixels().map(|i| difference(i, channel)).sum();
        let allows: f64 = held_pixels().map(|i| allowed(i, channel)).sum();
        let varies: f64 = held_pixels().map(|i| spread(i, channel)).sum();
        strays(differs, allows, varies)
    });
    const SQUARE: u32 = 8;
    let mut worst_square = (0.0, [0, 0], 0);
    for top in (0..height).step_by(SQUARE as usize) {
        for left in (0..width).step_by(SQUARE as usize) {
            for channel in 0..3 {
                let (mut differs, mut allows, mut varies) = (0.0, 0.0, 0.0);
                for y in top..(top + SQUARE).min(height) {
                    for x in left..(left + SQUARE).min(width) {
                        let i = (y * width + x) as usize;
                        if held(i) {
                            differs += difference(i, channel);
                            allows += allowed(i, channel);
                            varies += spread(i, channel);
                        }
                    }
                }
                let z = strays(differs, allows, varies);
                if z.abs() > f64::abs(worst_square.0) {
                    worst_square = (z, [left, top], channel);
                }
            }
        }
    }
    let image_mean = |light: &[Vec3]| light.iter().copied().sum::<Vec3>() / pixels as f32;
    let (engine_mean, cycles_mean) = (image_mean(&mean), image_mean(cycles));
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::create_dir_all(&out).expect("a folder for the test's images");
    let z_light: Vec<Vec3> = z.iter().map(|z| z.as_vec3()).collect();
    write_pfm(&out.join(format!("{}.pfm", engine.light_file)), size, &mean);
    write_pfm(&out.join(format!("{}.pfm", engine.z_file)), size, &z_light);
    let light_png: Vec<u8> = (mean.iter())
        .flat_map(|light| {
            let [r, g, b] = light.to_array().map(encoded);
            [r, g, b, 255]
        })
        .collect();
    let light_png_path = out.join(format!("{}.png", engine.light_file));
    write_png(&light_png_path, width, height, &light_png);
    let z_png: Vec<u8> = (z.iter())
        .flat_map(|z| {
            let z = z.element_sum() / 3.0;
            let over = ((z / 6.0).clamp(0.0, 1.0) * 255.0) as u8;
            let under = ((-z / 6.0).clamp(0.0, 1.0) * 255.0) as u8;
            [over, 0, under, 255]
        })
        .collect();
    let z_png_path = out.join(format!("{}.png", engine.z_file));
    write_png(&z_png_path, width, height, &z_png);
    if let Some(parts) = &engine.parts {
        for (part, part_name) in (1..).zip(parts.names) {
            let (mut engine_sum, mut cycles_sum, mut shown, mut farthest) = (0.0, 0.0, 0, 0.0);
            for i in (0..pixels).filter(|i| held(*i) && parts.of[*i] == part) {
                engine_sum += f64::from(luminance(mean[i]));
                cycles_sum += f64::from(luminance(cycles[i]));
                shown += 1;
                farthest = (z[i].to_array().into_iter()).fold(farthest, |far: f64, z| {
                    if z.abs() > far.abs() { z } else { far }
                });
            }
            let off = if cycles_sum > 0.0 {
                format!(
                    "{:+.2}% of Cycles' light",
                    100.0 * (engine_sum / cycles_sum - 1.0)
                )
            } else {
                format!("{engine_sum} where Cycles shows no light")
            };
            println!(
                "{name}: {part_name}: {off} over its {shown} pixels held; its farthest pixel's \
                 difference over the errors {farthest:.2}"
            );
        }
    }
    let (z, i, channel) = worst;
    let (square_z, square, square_channel) = worst_square;
    let summary = format!(
        "{}, {held_count} pixels held: the image's mean {engine_mean} against Cycles' \
         {cycles_mean}, {image_z:.2?} over its errors; the pixels' differences over theirs spread \
         {spread_z:.3}, the farthest pixel's {z:.2} at {:?} in channel {channel}, the farthest \
         square's {square_z:.2} at {square:?} in channel {square_channel}; images in {}",
        engine.what,
        [i as u32 % width, i as u32 / width],
        out.display()
    );
    println!("{name}: {summary}");
    assert!(z.abs() < 6.0, "a pixel strays too far: {summary}");
    assert!(square_z.abs() < 5.0, "a square strays too far: {summary}");
    let image_z = image_z
        .into_iter()
        .fold(0.0, |far: f64, z| far.max(z.abs()));
    assert!(image_z < 4.0, "the image strays too far: {summary}");
}

/// The light paths traced find in the stores' frame of `view`, `samples` paths a pixel and
/// `bounces` bounces each, once each pixel has taken them all: each pixel's mean, top row first.
fn traced_light(
    renderer: &mut Renderer,
    stores: &mut Stores,
    view: (Viewport, Viewpoint, &Draws),
    samples: u32,
    bounces: u32,
) -> Vec<Vec3> {
    let (viewport, viewpoint, draws) = view;
    let frames = samples + 100;
    for _ in 0..frames {
        let data = RenderData {
            view_mode: Some(ViewMode::PathTraced { samples, bounces }),
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(renderer, data);
        if renderer.path_traced() != Some(samples) {
            continue;
        }
        return light_read(renderer);
    }
    panic!(
        "{:?} of {samples} paths a pixel after {frames} frames",
        renderer.path_traced()
    );
}

/// The view's light the last frame read back ([`Renderer::read_light`]): each pixel's linear RGB,
/// top row first.
fn light_read(renderer: &Renderer) -> Vec<Vec3> {
    let read = renderer.light_read().expect("a wait for the frame");
    let read = read.expect("the frame read the view's light back");
    let mut bytes = vec![0; read.bytes() as usize];
    read.read_into(&mut bytes).expect("the view's light");
    (bytes.as_chunks::<8>().0.iter())
        .map(|pixel| {
            let half = |at: usize| math::from_half(u16::from_le_bytes([pixel[at], pixel[at + 1]]));
            Vec3::new(half(0), half(2), half(4))
        })
        .collect()
}

/// A scene file of the Cornell box's format, as `references/cornell_box.txt` says, with the lights
/// `references/cornell_box_lights.txt` adds, the metals `references/cornell_box_metal.txt` adds,
/// the plastics `references/cornell_box_plastic.txt` adds and the textures
/// `references/cornell_box_textured.txt` adds.
struct CornellBox {
    size: [u32; 2],
    /// Where the camera is, a point it looks at, and its field of view from top to bottom, in
    /// degrees.
    camera: (Vec3, Vec3, f32),
    /// Each material's name and what it is.
    materials: Vec<(String, Finish)>,
    /// Each texture's name and texels.
    textures: Vec<(String, BoxTexture)>,
    /// Each material's maps.
    maps: Vec<BoxMap>,
    /// Each quad's material, corners and texture coordinates: 0 where its line gives none.
    quads: Vec<(String, [Vec3; 4], [Vec2; 4])>,
    /// Its point lights and suns, at an exposure of 1.
    lights: Vec<RenderLight>,
}

/// A texture of a [`CornellBox`], sampled at the nearest texel.
struct BoxTexture {
    size: [u32; 2],
    /// A normal map's, else sRGB colors if `srgb`, else bytes read as stored.
    normal: bool,
    srgb: bool,
    wrap: Wrap,
    /// Its texels as its lines give them, its top row first: R, G and B, each 0 to 255, or a unit
    /// normal's X and Y.
    texels: Vec<f32>,
}

impl BoxTexture {
    /// Itself added to `stores` as `name`, sampled at the nearest texel.
    ///
    /// Colors are 8-bit sRGB with levels averaged, which only emitters' estimates of their power
    /// read, and bytes a metallic-roughness map's. A normal map is half floats of its X, Y and Z
    /// each as (N + 1) / 2, its Z what X and Y leave of a unit's length.
    fn sampled(&self, stores: &mut Stores, name: &str) -> Sampled {
        let [width, height] = self.size;
        let count = (width * height) as usize;
        let added = if self.normal {
            assert_eq!(self.texels.len(), 2 * count, "{name}: X and Y a texel");
            let pixels: Vec<u8> = (self.texels.as_chunks::<2>().0.iter())
                .flat_map(|&[x, y]| {
                    let z = (1.0 - x * x - y * y).max(0.0).sqrt();
                    let halves = [x, y, z, 1.0].map(|n| math::to_half((n + 1.0) / 2.0));
                    halves.into_iter().flat_map(u16::to_le_bytes)
                })
                .collect();
            stores.textures.add(name, self.size, pixels, Texels::Hdr)
        } else {
            assert_eq!(self.texels.len(), 3 * count, "{name}: R, G and B a texel");
            let pixels: Vec<u8> = (self.texels.as_chunks::<3>().0.iter())
                .flat_map(|rgb| [rgb[0], rgb[1], rgb[2], 255.0].map(|byte| byte as u8))
                .collect();
            let texels = if self.srgb {
                Texels::from(Mipmaps::Averaged)
            } else {
                Texels::Map(Map::MetallicRoughness)
            };
            stores.textures.add(name, self.size, pixels, texels)
        };
        Sampled {
            texture: added.expect("a texture"),
            nearest: true,
            wrap: self.wrap,
        }
    }
}

/// A material's map of a [`CornellBox`]: the material, the slot it fills, the texture's name, and
/// for a normal map, how much it scales X and Y.
struct BoxMap {
    material: String,
    slot: Slot,
    texture: String,
    scale: f32,
}

/// What a [`BoxMap`] maps: glTF's base color (or reflectance), metallic-roughness, normal or
/// emissive map.
#[derive(Clone, Copy, PartialEq)]
enum Slot {
    Color,
    Surface,
    Normal,
    Emission,
}

/// The vertices of `quads`, each corners and their texture coordinates, two flat triangles a quad
/// whose corners are their own: of its first, second and third corners, and of its first, third
/// and fourth. Each triangle's tangent is [`tangent_of`] it.
fn flat<'a>(quads: impl Iterator<Item = (&'a [Vec3; 4], &'a [Vec2; 4])>) -> Vec<ModelVertex> {
    let mut vertices = Vec::new();
    for (corners, uvs) in quads {
        for triangle in [[0, 1, 2], [0, 2, 3]] {
            let [a, b, c] = triangle.map(|at| corners[at]);
            let normal = (b - a).cross(c - a).normalize();
            let tangent = tangent_of([a, b, c], triangle.map(|at| uvs[at]), normal);
            vertices.extend(triangle.map(|at| ModelVertex {
                position: corners[at],
                uv: uvs[at],
                color: Vec4::ONE,
                normal,
                tangent,
            }));
        }
    }
    vertices
}

/// The tangent of a flat triangle of `corners` and texture coordinates `uvs`, facing `normal`, as
/// MikkTSpace gives Cycles a flat triangle's: along U, square to the normal, its W the sign that
/// runs the bitangent, `cross(normal, tangent) * W`, up the texture, as Blender's V runs. Any
/// tangent square to the normal where the coordinates span no area.
fn tangent_of(corners: [Vec3; 3], uvs: [Vec2; 3], normal: Vec3) -> Vec4 {
    let [along_first, along_second] = [corners[1] - corners[0], corners[2] - corners[0]];
    let [first, second] = [uvs[1] - uvs[0], uvs[2] - uvs[0]];
    let area = first.perp_dot(second);
    if area == 0.0 {
        return normal.any_orthonormal_vector().extend(1.0);
    }
    // The triangle's change of place with U and with V, glTF's, down the texture.
    let by_u = (along_first * second.y - along_second * first.y) / area;
    let by_v = (along_second * first.x - along_first * second.x) / area;
    let tangent = (by_u - normal * normal.dot(by_u)).normalize();
    let sign = if normal.cross(tangent).dot(by_v) > 0.0 {
        -1.0
    } else {
        1.0
    };
    tangent.extend(sign)
}

/// Draws `vertices`, a mesh named `name` added to `stores`, in `material`, into `draws`.
fn draw_flat(
    stores: &mut Stores,
    draws: &mut Draws,
    name: &str,
    vertices: &[ModelVertex],
    material: &Material,
) {
    let indices: Vec<u32> = (0..vertices.len() as u32).collect();
    let mesh = add_model(&mut stores.meshes, name, vertices, &indices);
    let material = stores.materials.add(material);
    let draw = MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders);
    draws.push_draw(Mat4::IDENTITY, &draw, 0);
}

/// A material of a [`CornellBox`].
#[derive(Clone, Copy)]
enum Finish {
    /// Lambertian: its reflectance, and the radiance it gives off.
    Matte { reflectance: Vec3, emission: Vec3 },
    /// glTF's metal: its color head-on and its roughness.
    Metal { color: Vec3, roughness: f32 },
    /// glTF's dielectric, of specular factor 1: its base color and its roughness.
    Plastic { color: Vec3, roughness: f32 },
}

impl Finish {
    /// The engine's material of it, double-sided: a dielectric of specular factor 0 for Lambertian.
    fn material(self) -> Material {
        match self {
            Self::Matte {
                reflectance,
                emission,
            } => Material {
                base_color: reflectance.extend(1.0),
                workflow: metallic(0.0, 1.0),
                specular: 0.0,
                emissive: emission,
                double_sided: true,
                ..Material::default()
            },
            Self::Metal { color, roughness } => Material {
                base_color: color.extend(1.0),
                workflow: metallic(1.0, roughness),
                double_sided: true,
                ..Material::default()
            },
            Self::Plastic { color, roughness } => Material {
                base_color: color.extend(1.0),
                workflow: metallic(0.0, roughness),
                double_sided: true,
                ..Material::default()
            },
        }
    }
}

impl CornellBox {
    /// Its quads drawn, a mesh of each material's in `stores`, each triangle flat, its corners its
    /// own. Each mesh draws in the material `material` makes of its material's index and finish,
    /// with the material's maps, its textures added to `stores`.
    fn draws(&self, stores: &mut Stores, material: impl Fn(usize, Finish) -> Material) -> Draws {
        let textures: Vec<(&str, Sampled)> = (self.textures.iter())
            .map(|(name, texture)| (name.as_str(), texture.sampled(stores, name)))
            .collect();
        let mut draws = Draws::default();
        for (i, (material_name, finish)) in self.materials.iter().enumerate() {
            let quads = (self.quads.iter()).filter(|(of, ..)| of == material_name);
            let vertices = flat(quads.map(|(_, corners, uvs)| (corners, uvs)));
            if vertices.is_empty() {
                continue;
            }
            let mut drawn = material(i, *finish);
            for map in (self.maps.iter()).filter(|map| map.material == *material_name) {
                let found = textures.iter().find(|(name, _)| *name == map.texture);
                let sampled = found.expect("a map's texture").1;
                match map.slot {
                    Slot::Color => drawn.base_color_texture = sampled,
                    Slot::Surface => drawn.metallic_roughness_texture = sampled,
                    Slot::Normal => {
                        drawn.normal_texture = Some(sampled);
                        drawn.normal_scale = map.scale;
                    }
                    Slot::Emission => drawn.emissive_texture = sampled,
                }
            }
            draw_flat(stores, &mut draws, material_name, &vertices, &drawn);
        }
        draws
    }

    /// Its quads drawn, a mesh of each in `stores`, as [`CornellBox::draws`] draws them. Each draws
    /// in the material `material` makes of its index and its material's.
    fn quads_drawn(
        &self,
        stores: &mut Stores,
        material: impl Fn(usize, usize) -> Material,
    ) -> Draws {
        let mut draws = Draws::default();
        for (i, (material_name, corners, uvs)) in self.quads.iter().enumerate() {
            let of = (self.materials.iter()).position(|(name, _)| name == material_name);
            let of = of.expect("a quad's material");
            let vertices = flat(std::iter::once((corners, uvs)));
            draw_flat(
                stores,
                &mut draws,
                material_name,
                &vertices,
                &material(i, of),
            );
        }
        draws
    }

    /// Where its camera sees from.
    fn viewpoint(&self) -> Viewpoint {
        let (eye, toward, fov) = self.camera;
        let forward = (toward - eye).normalize();
        let right = forward.cross(Vec3::Y).normalize();
        let up = right.cross(forward);
        Viewpoint {
            position: eye.as_dvec3(),
            rotation: Quat::from_mat3(&math::Mat3::from_cols(right, up, -forward)),
            projection: Projection::Perspective {
                fov: math::to_radians(fov),
                near: 0.01,
            },
        }
    }

    fn read(text: &str) -> Self {
        let mut size = None;
        let mut camera = None;
        let mut materials = Vec::new();
        let mut textures: Vec<(String, BoxTexture)> = Vec::new();
        let mut maps = Vec::new();
        let mut quads = Vec::new();
        let mut lights = Vec::new();
        let numbers = |words: &[&str]| -> Vec<f32> {
            (words.iter())
                .map(|word| word.parse().expect("a number"))
                .collect()
        };
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or_default();
            let words: Vec<&str> = line.split_whitespace().collect();
            let Some((&kind, rest)) = words.split_first() else {
                continue;
            };
            match kind {
                "size" => {
                    let size_of = |word: &str| word.parse().expect("a size in pixels");
                    size = Some([size_of(rest[0]), size_of(rest[1])]);
                }
                "camera" => {
                    let read = numbers(rest);
                    let point = |at: usize| Vec3::from_slice(&read[at..at + 3]);
                    camera = Some((point(0), point(3), read[6]));
                }
                "material" => {
                    let read = numbers(&rest[1..]);
                    let color = |at: usize| Vec3::from_slice(&read[at..at + 3]);
                    let finish = Finish::Matte {
                        reflectance: color(0),
                        emission: color(3),
                    };
                    materials.push((rest[0].to_owned(), finish));
                }
                "metal" | "plastic" => {
                    let read = numbers(&rest[1..]);
                    let (color, roughness) = (Vec3::from_slice(&read[..3]), read[3]);
                    let finish = if kind == "metal" {
                        Finish::Metal { color, roughness }
                    } else {
                        Finish::Plastic { color, roughness }
                    };
                    materials.push((rest[0].to_owned(), finish));
                }
                "texture" => {
                    let size_of = |word: &str| word.parse().expect("a size in texels");
                    let (normal, srgb) = match rest[3] {
                        "normal" => (true, false),
                        "srgb" => (false, true),
                        "data" => (false, false),
                        kind => panic!("no texture of kind {kind:?}"),
                    };
                    let wrap = match rest[4] {
                        "repeat" => Wrap::Repeat,
                        "extend" => Wrap::Clamp,
                        "mirror" => Wrap::Mirror,
                        wrap => panic!("no texture wrapping {wrap:?}"),
                    };
                    let texture = BoxTexture {
                        size: [size_of(rest[1]), size_of(rest[2])],
                        normal,
                        srgb,
                        wrap,
                        texels: Vec::new(),
                    };
                    textures.push((rest[0].to_owned(), texture));
                }
                "texels" => {
                    let (_, texture) = textures.last_mut().expect("texels after a texture");
                    texture.texels.extend(numbers(rest));
                }
                "map" => {
                    let slot = match rest[1] {
                        "color" => Slot::Color,
                        "surface" => Slot::Surface,
                        "normal" => Slot::Normal,
                        "emission" => Slot::Emission,
                        slot => panic!("no map of slot {slot:?}"),
                    };
                    maps.push(BoxMap {
                        material: rest[0].to_owned(),
                        slot,
                        texture: rest[2].to_owned(),
                        scale: rest
                            .get(3)
                            .map_or(1.0, |scale| scale.parse().expect("a scale")),
                    });
                }
                "quad" => {
                    let read = numbers(&rest[1..]);
                    // Each corner's X, Y and Z, or those and its U and V.
                    let stride = match read.len() {
                        12 => 3,
                        20 => 5,
                        count => panic!("a quad of {count} numbers: 12, or 20 with its UVs"),
                    };
                    let corner = |i: usize| Vec3::from_slice(&read[stride * i..stride * i + 3]);
                    let uv = |i: usize| match stride {
                        5 => Vec2::from_slice(&read[stride * i + 3..stride * i + 5]),
                        _ => Vec2::ZERO,
                    };
                    let uvs = std::array::from_fn(uv);
                    quads.push((rest[0].to_owned(), std::array::from_fn(corner), uvs));
                }
                "point" | "sun" => {
                    let read = numbers(rest);
                    let (at, color) = (Vec3::from_slice(&read[..3]), Vec3::from_slice(&read[3..6]));
                    let point = kind == "point";
                    lights.push(RenderLight {
                        kind: if point {
                            RenderLightKind::Point
                        } else {
                            RenderLightKind::Directional
                        },
                        position: if point { at } else { Vec3::ZERO },
                        direction: if point { Vec3::NEG_Y } else { at.normalize() },
                        color,
                        range: None,
                        shadow_distance: None,
                    });
                }
                _ => panic!("no line of the Cornell box starts {kind:?}"),
            }
        }
        Self {
            size: size.expect("a size"),
            camera: camera.expect("a camera"),
            materials,
            textures,
            maps,
            quads,
            lights,
        }
    }
}

/// The pixels of a PFM of RGB, top row first, and its size.
fn read_pfm(bytes: &[u8]) -> ([u32; 2], Vec<Vec3>) {
    // Three lines: PF, the width and height, and a scale, negative for little-endian floats.
    let mut parts = bytes.splitn(4, |&byte| byte == b'\n');
    let mut line = || std::str::from_utf8(parts.next().expect("a PFM's line")).expect("text");
    assert_eq!(line(), "PF", "a PFM of RGB");
    let size: Vec<u32> = (line().split_whitespace())
        .map(|side| side.parse().expect("a size"))
        .collect();
    let scale: f32 = line().trim().parse().expect("a scale");
    assert!(scale < 0.0, "a PFM of little-endian floats");
    let floats = parts.next().expect("a PFM's pixels");
    let [width, height] = [size[0], size[1]];
    let mut pixels: Vec<Vec3> = (floats.as_chunks::<12>().0.iter())
        .map(|pixel| {
            let channel =
                |at: usize| f32::from_le_bytes(pixel[at..at + 4].try_into().expect("four bytes"));
            Vec3::new(channel(0), channel(4), channel(8))
        })
        .collect();
    assert_eq!(pixels.len(), (width * height) as usize, "a PFM's pixels");
    // A PFM's rows run from the bottom.
    let rows: Vec<Vec<Vec3>> = (pixels.chunks(width as usize).rev())
        .map(<[Vec3]>::to_vec)
        .collect();
    pixels = rows.concat();
    ([width, height], pixels)
}

/// Writes `pixels`, RGB of `size`, top row first, as a PFM.
fn write_pfm(path: &Path, size: [u32; 2], pixels: &[Vec3]) {
    let mut bytes = format!("PF\n{} {}\n-1.0\n", size[0], size[1]).into_bytes();
    for row in pixels.chunks(size[0] as usize).rev() {
        for channel in row.iter().flat_map(|pixel| pixel.to_array()) {
            bytes.extend_from_slice(&channel.to_le_bytes());
        }
    }
    fs::write(path, bytes).expect("a PFM written");
}

/// The linear mean of each channel over the square of pixels `2 * half + 1` across about `center`,
/// in a frame `width` pixels wide.
fn linear_mean(frame: &[u8], width: u32, center: [u32; 2], half: u32) -> Vec3 {
    let mut sum = Vec3::ZERO;
    for y in center[1] - half..=center[1] + half {
        for x in center[0] - half..=center[0] + half {
            let [r, g, b, _] = pixel_at(frame, width, [x, y]);
            sum += Vec3::new(decoded(r), decoded(g), decoded(b));
        }
    }
    sum / ((2 * half + 1) * (2 * half + 1)) as f32
}

/// The mean of `light`, as [`light_read`] gives it, `width` pixels across, over the square of
/// pixels `half` either side of `center`.
fn light_mean(light: &[Vec3], width: u32, center: [u32; 2], half: u32) -> Vec3 {
    let mut sum = Vec3::ZERO;
    for y in center[1] - half..=center[1] + half {
        for x in center[0] - half..=center[0] + half {
            sum += light[(y * width + x) as usize];
        }
    }
    sum / ((2 * half + 1) * (2 * half + 1)) as f32
}

/// Path-traced ground shades as its BRDF says, within 2% each channel.
///
/// Open ground in four strips is seen at 45 degrees: Lambertian (a dielectric of specular factor
/// 0), half metal of roughness 0.5, colored metal of roughness 1, and a colored dielectric of
/// roughness 0.8 and specular factor 0.5. It's traced under a sky of one color, then under only the
/// sun. The reference is the paths' BRDF ([`traced_reflected`]): its dielectric a coat over a
/// Lambertian base, and its metal, each GGX scaled as Cycles' Multiscatter GGX scales it.
/// It's integrated over the sky in f64 ([`traced_albedo`]), and taken times the cosine toward the
/// sun. So it fails on GGX sampled or weighed wrongly against the sky's own sampling, on the lobes'
/// chances, and on the specular factor's IOR.
///
/// First, the albedo tables the multiple scattering reads hold GGX's: at the metals' roughness seen
/// at 45 degrees, its albedo integrated in f64 within 0.2%, and the mean albedo their own albedo's
/// mean over the hemisphere within 0.2%.
fn path_traced_ground_shades_as_its_brdf() {
    const WIDTH: u32 = 128;
    const HEIGHT: u32 = 32;
    let grounds = [
        Ground {
            base: Vec3::splat(0.8),
            metallic: 0.0,
            roughness: 1.0,
            specular: 0.0,
        },
        Ground {
            base: Vec3::splat(0.8),
            metallic: 0.5,
            roughness: 0.5,
            specular: 1.0,
        },
        ROUGH_METAL,
        Ground {
            base: Vec3::new(0.2, 0.5, 0.8),
            metallic: 0.0,
            roughness: 0.8,
            specular: 0.5,
        },
    ];
    let strips = grounds.len() as u32;
    let (up, seen) = (DVec3::Y, SEEN_AT_45.normalize());
    for roughness in [0.5, 1.0] {
        let integrated = albedo_of(up, |l| {
            ggx_once(up, seen, l, roughness).map_or(0.0, |(ggx, _)| ggx)
        });
        let tabled = ggx_albedo(up.dot(seen), roughness);
        assert!(
            (tabled / integrated - 1.0).abs() < 0.002,
            "GGX's albedo at roughness {roughness}: {tabled} in the table, {integrated} integrated"
        );
        // Its mean over the ways in, cosine-weighted: 2 times the integral of E(mu) mu.
        const STEPS: u32 = 4096;
        let mean = (0..STEPS)
            .map(|i| {
                let mu = (f64::from(i) + 0.5) / f64::from(STEPS);
                2.0 * mu * ggx_albedo(mu, roughness)
            })
            .sum::<f64>()
            / f64::from(STEPS);
        let tabled = ggx_mean_albedo(roughness);
        assert!(
            (tabled / mean - 1.0).abs() < 0.002,
            "GGX's mean albedo at roughness {roughness}: {tabled} in the table, {mean} by E"
        );
    }
    let Some(mut renderer) = tracing_renderer(WIDTH, HEIGHT) else {
        return;
    };
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let mut draws = Draws::default();
    for (i, ground) in grounds.iter().enumerate() {
        let material = Material {
            base_color: ground.base.extend(1.0),
            workflow: metallic(ground.metallic, ground.roughness),
            specular: ground.specular,
            ..Material::default()
        };
        let material = stores.materials.add(&material);
        let draw =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        let strip = Mat4::from_translation(Vec3::new(4.0 * i as f32 - 6.0, 0.0, 0.0))
            * Mat4::from_rotation_x(-FRAC_PI_2)
            * Mat4::from_scale(Vec3::new(4.0, 8.0, 1.0));
        draws.push_draw(strip, &draw, 0);
    }
    // Down at 45 degrees, orthographic, so every point of a strip is seen at one angle.
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 10.0, 10.0),
        rotation: Quat::from_rotation_x(-FRAC_PI_4),
        projection: Projection::Orthographic {
            height: 4.0,
            near: 1.0,
            far: 30.0,
        },
    };
    let viewport = filling([WIDTH, HEIGHT]);
    const SKY: f32 = 0.5;
    let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [SKY; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    const SUN: f32 = 2.0;
    let mut check = |stores: &mut Stores, what: &str, expected: &dyn Fn(Ground) -> Vec3| {
        settle(&mut renderer, stores, viewport, viewpoint, &draws);
        let frame = traced(&mut renderer, stores, viewport, viewpoint, &draws, 64);
        for (i, ground) in grounds.iter().enumerate() {
            let center = [WIDTH / strips * i as u32 + WIDTH / strips / 2, HEIGHT / 2];
            let mean = linear_mean(&frame, WIDTH, center, 5);
            let expected = expected(*ground);
            let off = (mean / expected - 1.0).abs().max_element();
            assert!(
                off < 0.02,
                "{what}, strip {i}: {mean} against {expected}, {off:.3} off"
            );
        }
    };
    check(&mut stores, "the sky", &|ground| {
        (traced_albedo(ground, up, seen) * f64::from(SKY)).as_vec3()
    });
    stores.sky = None;
    stores.lights = vec![RenderLight {
        color: Vec3::splat(SUN),
        ..sun(-ROUGH_METAL_SUN, None)
    }];
    let toward_sun = ROUGH_METAL_SUN.as_dvec3().normalize();
    check(&mut stores, "the sun", &|ground| {
        (traced_reflected(ground, up, seen, toward_sun) * f64::from(SUN)).as_vec3()
    });
}

/// A ground's material, as glTF's metallic-roughness has it, with KHR_materials_specular's factor.
#[derive(Clone, Copy)]
struct Ground {
    base: Vec3,
    metallic: f32,
    roughness: f32,
    specular: f32,
}

/// [`path_traced_ground_shades_as_its_brdf`]'s colored metal of roughness 1.
const ROUGH_METAL: Ground = Ground {
    base: Vec3::new(0.9, 0.8, 0.6),
    metallic: 1.0,
    roughness: 1.0,
    specular: 1.0,
};

/// The way a sun lights [`ROUGH_METAL`] from, across the view's way, 63 degrees up.
const ROUGH_METAL_SUN: Vec3 = Vec3::new(-0.5, 1.0, 0.0);

/// The way toward a view down at 45 degrees from +Z, as the ground tests see it, unnormalized.
const SEEN_AT_45: DVec3 = DVec3::new(0.0, 1.0, 1.0);

/// GGX's single scattering of light from unit `l` toward unit `v` about unit normal `n`, of
/// `roughness`, times the cosine, per unit of Fresnel, as shading.slang's `ggx_specular` has it: its
/// distribution times Smith's height-correlated visibility. With it, v.h, the cosine Fresnel takes.
/// None where either way is below the horizon.
fn ggx_once(n: DVec3, v: DVec3, l: DVec3, roughness: f64) -> Option<(f64, f64)> {
    let (n_dot_l, n_dot_v) = (n.dot(l), n.dot(v));
    if n_dot_l <= 0.0 || n_dot_v <= 0.0 {
        return None;
    }
    let alpha2 = math::libm::pow(roughness, 4.0);
    let h = (v + l).normalize();
    let spread = n.dot(h) * n.dot(h) * (alpha2 - 1.0) + 1.0;
    let distribution = alpha2 / (std::f64::consts::PI * spread * spread);
    let visibility = 0.5
        / (n_dot_l * (n_dot_v * n_dot_v * (1.0 - alpha2) + alpha2).sqrt()
            + n_dot_v * (n_dot_l * n_dot_l * (1.0 - alpha2) + alpha2).sqrt());
    Some((distribution * visibility * n_dot_l, v.dot(h).max(0.0)))
}

/// `reflected`, a function of the way in, integrated over the ways in about unit normal `n`: by the
/// midpoint rule in their cosine and their angle round `n`. For roughness 0.5 and up, within 0.01%.
fn albedo_of<T>(n: DVec3, reflected: impl Fn(DVec3) -> T) -> T
where
    T: Default + std::ops::Add<Output = T> + std::ops::Mul<f64, Output = T>,
{
    const RINGS: u32 = 512;
    const SEGMENTS: u32 = 1024;
    let (t, b) = n.any_orthonormal_pair();
    let mut sum = T::default();
    for ring in 0..RINGS {
        let cos = (f64::from(ring) + 0.5) / f64::from(RINGS);
        let sin = (1.0 - cos * cos).sqrt();
        for segment in 0..SEGMENTS {
            let phi = std::f64::consts::TAU * (f64::from(segment) + 0.5) / f64::from(SEGMENTS);
            let l = t * (sin * math::libm::cos(phi)) + b * (sin * math::libm::sin(phi)) + n * cos;
            sum = sum + reflected(l);
        }
    }
    sum * (std::f64::consts::TAU / f64::from(RINGS * SEGMENTS))
}

/// What paths traced reflect of light from unit `l` toward unit `v`, times the cosine, on `ground`
/// of unit normal `n`, as shading.slang's `brdf` has it.
///
/// - GGX, of its metal's Schlick Fresnel scaled by 1 more than [`scattered_again`], and of its
///   dielectric's own ([`Dielectric`]) scaled by 1 more than [`Dielectric::again`].
/// - The coat's Lambertian base: the base color times what the coat lets through toward `v` and
///   from `l`, 1 less its albedo each way ([`Dielectric::coat_albedo`]), over π times 1 less its
///   mean albedo ([`Dielectric::coat_mean`]).
fn traced_reflected(ground: Ground, n: DVec3, v: DVec3, l: DVec3) -> DVec3 {
    let roughness = f64::from(ground.roughness);
    let Some((ggx, v_dot_h)) = ggx_once(n, v, l, roughness) else {
        return DVec3::ZERO;
    };
    let (base, metallic) = (ground.base.as_dvec3(), f64::from(ground.metallic));
    let mu = n.dot(v);
    let again = if metallic > 0.0 {
        scattered_again(base, mu, roughness) * metallic
    } else {
        DVec3::ZERO
    };
    let schlick = base + (DVec3::ONE - base) * math::libm::pow(1.0 - v_dot_h, 5.0);
    let dielectric = Dielectric::of(f64::from(ground.specular));
    let weight = if dielectric.eta == 1.0 {
        0.0
    } else {
        (1.0 - metallic) * (1.0 + dielectric.again(mu, roughness))
    };
    let through = |mu: f64| 1.0 - dielectric.coat_albedo(mu, roughness);
    let coat = through(mu) * through(n.dot(l)) / (1.0 - dielectric.coat_mean(roughness));
    let fresnel = schlick * (DVec3::splat(metallic) + again)
        + DVec3::splat(weight * dielectric.fresnel(v_dot_h));
    let diffuse = base * ((1.0 - metallic) * coat * n.dot(l) / std::f64::consts::PI);
    diffuse + fresnel * ggx
}

/// What `ground` of unit normal `n` reflects toward unit `v` of a sky of one light, as a share, by
/// paths traced: [`traced_reflected`] integrated over the ways in ([`albedo_of`]).
fn traced_albedo(ground: Ground, n: DVec3, v: DVec3) -> DVec3 {
    albedo_of(n, |l| traced_reflected(ground, n, v, l))
}

/// A metallic-roughness material's dielectric, as shaders/dielectric.slang's `Dielectric` takes
/// it: its IOR, what it reflects head-on, and what a dielectric of its IOR reflects head-on.
#[derive(Clone, Copy)]
struct Dielectric {
    eta: f64,
    f0: f64,
    f0_real: f64,
}

impl Dielectric {
    /// The dielectric of specular factor `factor`, as dielectric.slang's `dielectric_of` makes it:
    /// IOR 1.5 and F0 0.04, then F0 times the factor and that F0's IOR, unless the factor is 1.
    fn of(factor: f64) -> Self {
        let f0_of = |ior: f64| ((ior - 1.0) / (ior + 1.0)) * ((ior - 1.0) / (ior + 1.0));
        let (mut f0, mut eta) = (f0_of(1.5), 1.5);
        let level = (0.5 * factor).max(0.0);
        if level != 0.5 {
            f0 *= 2.0 * level;
            let root = f0.clamp(0.0, 0.99).sqrt();
            eta = (1.0 + root) / (1.0 - root);
        }
        Self {
            eta,
            f0: f0.clamp(0.0, 1.0),
            f0_real: f0_of(eta),
        }
    }

    /// Its Fresnel at a cosine of `c` to the microsurface's normal: dielectric.slang's
    /// `dielectric_fresnel`, the dielectric's own ([`fresnel_dielectric`]) remapped onto F0 to 1.
    fn fresnel(self, c: f64) -> f64 {
        let real = fresnel_dielectric(c, self.eta);
        let s = ((real - self.f0_real) / (1.0 - self.f0_real)).clamp(0.0, 1.0);
        self.f0 + (1.0 - self.f0) * s
    }

    /// What its GGX scatters past its first scattering, over what it scatters once, seen at a
    /// cosine of `mu`, of `roughness`: dielectric.slang's `dielectric_again`.
    fn again(self, mu: f64, roughness: f64) -> f64 {
        let albedo = ggx_albedo(mu, roughness);
        let mean = ggx_mean_albedo(roughness);
        let real = (self.eta - 1.0) / (4.08567 + 1.00071 * self.eta);
        let s = ((real - self.f0_real) / (1.0 - self.f0_real)).clamp(0.0, 1.0);
        let fresnel = self.f0 + (1.0 - self.f0) * s;
        let tinted = fresnel * mean / (1.0 - fresnel * (1.0 - mean));
        tinted * ((1.0 - albedo) / albedo)
    }

    /// What its coat of `roughness` reflects of light from a way at a cosine of `mu`: GGX's single
    /// scattering from src/ggx_coat.rs's `GGX_COAT`, scaled by 1 more than [`Dielectric::again`],
    /// as dielectric.slang's `coat_albedo` reads it. 0 where it reflects nothing.
    fn coat_albedo(self, mu: f64, roughness: f64) -> f64 {
        if self.eta == 1.0 {
            return 0.0;
        }
        let (slice, t) = coat_slice(self.eta);
        let y = mu.clamp(0.0, 1.0).sqrt();
        let [low, high] = [slice, (slice + 1).min(COAT_SLICES - 1)]
            .map(|slice| coat_table(&COAT_TABLES[0], 1024 * slice, 32, roughness, y));
        (1.0 + self.again(mu, roughness)) * (low + (high - low) * t)
    }

    /// Its coat's mean albedo, cosine-weighted, as dielectric.slang's `coat_mean` reads
    /// src/ggx_coat.rs's `GGX_COAT_MEAN`. 0 where it reflects nothing.
    fn coat_mean(self, roughness: f64) -> f64 {
        if self.eta == 1.0 {
            return 0.0;
        }
        let (slice, t) = coat_slice(self.eta);
        let [low, high] = [slice, (slice + 1).min(COAT_SLICES - 1)]
            .map(|slice| coat_table(&COAT_TABLES[1], 32 * slice, 1, roughness, 0.0));
        low + (high - low) * t
    }
}

/// The coat's slices of z: src/ggx_coat.rs's `COAT_SLICES`.
const COAT_SLICES: usize = 15;

/// The coat's slice of z for IOR `eta`, kept to the last: the slice below, and the fraction of the
/// way to the next, as dielectric.slang's `coat_slice` has them.
fn coat_slice(eta: f64) -> (usize, f64) {
    let z = (((eta - 1.0) / (eta + 1.0)).abs().sqrt() * 31.0).min((COAT_SLICES - 1) as f64);
    let slice = (z as usize).min(COAT_SLICES - 1);
    (slice, z - slice as f64)
}

/// The coat's tables, `GGX_COAT` and `GGX_COAT_MEAN`, as src/ggx_coat.rs holds them.
static COAT_TABLES: std::sync::LazyLock<[Vec<f64>; 2]> = std::sync::LazyLock::new(|| {
    let source = include_str!("../src/ggx_coat.rs");
    ["GGX_COAT:", "GGX_COAT_MEAN:"].map(|name| {
        let table = &source[source.find(name).expect("the table")..];
        let entries = &table[table.find("= [").expect("its entries") + 3..];
        let entries = &entries[..entries.find("];").expect("their end")];
        (entries.split(','))
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(|entry| entry.parse().expect("an entry"))
            .collect()
    })
});

/// `table`'s `rows` rows of 32 entries from `first`, at `x` across and `y` down, 0 to 1 each,
/// linear between its entries, as dielectric.slang's `read_table` reads it.
fn coat_table(table: &[f64], first: usize, rows: usize, x: f64, y: f64) -> f64 {
    let y = y.clamp(0.0, 1.0) * (rows - 1) as f64;
    let row = (y as usize).min(rows - 1);
    let next_row = (row + 1).min(rows - 1);
    let x = x.clamp(0.0, 1.0) * 31.0;
    let column = (x as usize).min(31);
    let next_column = (column + 1).min(31);
    let at = |row: usize, column: usize| table[first + 32 * row + column];
    let across = x - column as f64;
    let low = at(row, column) + (at(row, next_column) - at(row, column)) * across;
    let high = at(next_row, column) + (at(next_row, next_column) - at(next_row, column)) * across;
    low + (high - low) * (y - row as f64)
}

/// The share of light a dielectric of relative IOR `eta` reflects at a cosine of `c` to the
/// normal, unpolarized: dielectric.slang's `fresnel_dielectric`, Cycles'.
fn fresnel_dielectric(c: f64, eta: f64) -> f64 {
    let eta_cos_t_sq = eta * eta - (1.0 - c * c);
    if eta_cos_t_sq <= 0.0 {
        return 1.0;
    }
    let c = c.abs();
    let cos_t = -eta_cos_t_sq.sqrt() / eta;
    let r_s = (c + eta * cos_t) / (c - eta * cos_t);
    let r_p = (cos_t + eta * c) / (eta * c - cos_t);
    0.5 * (r_s * r_s + r_p * r_p)
}

/// What a metal of head-on color `f0` scatters past its first scattering, over what it scatters
/// once, seen at a cosine of `mu`, of `roughness`: ggx_albedo.slang's `scattered_again`, Cycles'
/// Multiscatter GGX.
fn scattered_again(f0: DVec3, mu: f64, roughness: f64) -> DVec3 {
    let albedo = ggx_albedo(mu, roughness);
    let mean = ggx_mean_albedo(roughness);
    let fresnel = f0 + (DVec3::ONE - f0) / 21.0;
    let tinted = fresnel * mean / (DVec3::ONE - fresnel * (1.0 - mean));
    tinted * ((1.0 - albedo) / albedo)
}

/// Cycles' tables of GGX's albedo, `GGX_E` and `GGX_E_AVG`, as src/ggx_coat.rs holds them.
static GGX_TABLES: std::sync::LazyLock<[Vec<f64>; 2]> = std::sync::LazyLock::new(|| {
    let source = include_str!("../src/ggx_coat.rs");
    ["GGX_E:", "GGX_E_AVG:"].map(|name| {
        let table = &source[source.find(name).expect("the table")..];
        let entries = &table[table.find("= [").expect("its entries") + 3..];
        let entries = &entries[..entries.find("];").expect("their end")];
        (entries.split(','))
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(|entry| entry.parse().expect("an entry"))
            .collect()
    })
});

/// GGX's albedo at a cosine of `mu` and `roughness`, as ggx_albedo.slang's `ggx_albedo` reads it.
fn ggx_albedo(mu: f64, roughness: f64) -> f64 {
    let table = &GGX_TABLES[0];
    assert_eq!(table.len(), 1024, "GGX_E's entries");
    let y = mu.clamp(0.0, 1.0).sqrt() * 31.0;
    let x = roughness.clamp(0.0, 1.0) * 31.0;
    let (row, column) = ((y as usize).min(31), (x as usize).min(31));
    let at = |row: usize, column: usize| table[32 * row.min(31) + column.min(31)];
    let across = x - column as f64;
    let low = at(row, column) + (at(row, column + 1) - at(row, column)) * across;
    let high = at(row + 1, column) + (at(row + 1, column + 1) - at(row + 1, column)) * across;
    low + (high - low) * (y - row as f64)
}

/// GGX's mean albedo at `roughness`, as ggx_albedo.slang's `ggx_mean_albedo` reads it.
fn ggx_mean_albedo(roughness: f64) -> f64 {
    let table = &GGX_TABLES[1];
    assert_eq!(table.len(), 32, "GGX_E_AVG's entries");
    let x = roughness.clamp(0.0, 1.0) * 31.0;
    let i = (x as usize).min(31);
    table[i] + (table[(i + 1).min(31)] - table[i]) * (x - i as f64)
}

/// Path-traced sky light is drawn toward a bright patch of sky, as its light says.
///
/// [`ROUGH_METAL`] is under a sky of 0.5 above the horizon and black below: first even, then 40 times as bright within 3 degrees of
/// [`ROUGH_METAL_SUN`], then of that way mirrored across the view's plane. The patch is too dim
/// beside the sky round it to be cut out as a sun.
///
/// - Its mean light is the sky's by the ground's albedo, plus the patch's light past the sky's by
///   the BRDF toward its middle, within 2% each channel.
/// - Paths draw ways toward the sky by its light, weighed against their bounces'. So its pixels'
///   luminance strays from their mean by under [`EVEN_SKY_STRAY`] of it under the even sky, and
///   [`PATCHED_SKY_STRAY`] under the patch.
/// - The patch comes after frames that don't trace, then moves while frames trace. Either way, the
///   ways are drawn by the sky's new light.
fn path_traced_sky_light_is_drawn_toward_a_bright_patch() {
    const SIZE: u32 = 32;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let metal = Material {
        base_color: Vec4::new(0.9, 0.8, 0.6, 1.0),
        workflow: metallic(1.0, 1.0),
        ..Material::default()
    };
    let metal = stores.materials.add(&metal);
    let floor = MeshDraw::with_material(square, metal, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 10.0, 10.0),
        rotation: Quat::from_rotation_x(-FRAC_PI_4),
        projection: Projection::Orthographic {
            height: 4.0,
            near: 1.0,
            far: 30.0,
        },
    };
    let viewport = filling([SIZE, SIZE]);
    const SKY_SIZE: [u32; 2] = [512, 256];
    const SKY: f32 = 0.5;
    const PATCH: f32 = 40.0 * SKY;
    let seen = SEEN_AT_45.normalize();
    let albedo = traced_albedo(ROUGH_METAL, DVec3::Y, seen).as_vec3();
    let [width, height] = SKY_SIZE.map(|side| side as f32);
    // A texel's way, as an image sky maps it: center column toward +X, top row straight up.
    let way = |x: u32, y: u32| {
        let round = ((x as f32 + 0.5) / width - 0.5) * 2.0 * PI;
        let down = (y as f32 + 0.5) / height * PI;
        let (sine, cosine) = (math::libm::sinf(down), math::libm::cosf(down));
        Vec3::new(
            sine * math::libm::cosf(round),
            cosine,
            sine * math::libm::sinf(round),
        )
    };
    let reach = math::libm::cosf(3.0 * PI / 180.0);
    let in_patch = |x: u32, y: u32, toward: Vec3| way(x, y).dot(toward.normalize()) >= reach;
    // The sky's pixels, with the patch toward `toward`, if any.
    let pixels = |toward: Option<Vec3>| {
        sky_pixels(SKY_SIZE, |x, y| {
            if toward.is_some_and(|toward| in_patch(x, y, toward)) {
                [PATCH; 3]
            } else if y < SKY_SIZE[1] / 2 {
                [SKY; 3]
            } else {
                [0.0; 3]
            }
        })
    };
    // The ground's mean light under the patch toward `toward`: the patch's light past the sky's, by
    // each texel's solid angle, is its illuminance facing it.
    let patched = |toward: Vec3| {
        let mut illuminance = 0.0;
        for y in 0..SKY_SIZE[1] {
            let [top, bottom] = [y, y + 1].map(|row| math::libm::cosf(row as f32 / height * PI));
            let solid = 2.0 * PI / width * (top - bottom);
            let texels = (0..SKY_SIZE[0]).filter(|&x| in_patch(x, y, toward)).count();
            illuminance += (PATCH - SKY) * solid * texels as f32;
        }
        let reflected =
            traced_reflected(ROUGH_METAL, DVec3::Y, seen, toward.as_dvec3().normalize());
        albedo * SKY + reflected.as_vec3() * illuminance
    };
    // Checks the ground's mean light against `expected`, and that its pixels' luminance strays from
    // their mean by under `most` of it.
    let check =
        |renderer: &mut Renderer, stores: &mut Stores, what: &str, expected: Vec3, most: f32| {
            let frame = traced(renderer, stores, viewport, viewpoint, &draws, 64);
            let mean = linear_mean(&frame, SIZE, [SIZE / 2, SIZE / 2], 8);
            let off = (mean / expected - 1.0).abs().max_element();
            assert!(
                off < 0.02,
                "{what}, the ground shows {mean} against {expected}, {off:.3} off"
            );
            let lights: Vec<f32> = (0..SIZE * SIZE)
                .map(|i| linear_mean(&frame, SIZE, [i % SIZE, i / SIZE], 0))
                .map(luminance)
                .collect();
            let mean = lights.iter().sum::<f32>() / lights.len() as f32;
            let variance = lights
                .iter()
                .map(|light| (light - mean) * (light - mean))
                .sum::<f32>()
                / lights.len() as f32;
            let stray = variance.sqrt() / mean;
            assert!(
                stray < most,
                "{what}, the ground's pixels stray by {stray:.3} of their mean"
            );
        };
    let sky = (stores.textures)
        .add("sky", SKY_SIZE, pixels(None), Texels::Hdr)
        .expect("a sky");
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let even = albedo * SKY;
    let what = "under the even sky";
    check(&mut renderer, &mut stores, what, even, EVEN_SKY_STRAY);
    let replace = |stores: &mut Stores, toward: Vec3| {
        (stores.textures)
            .replace("sky", sky, SKY_SIZE, pixels(Some(toward)), Texels::Hdr)
            .expect("a sky");
    };
    replace(&mut stores, ROUGH_METAL_SUN);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // The frame after the patch streams shows it, and prefilters it. So only tracing starting over
    // makes the sky's distribution anew.
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let expected = patched(ROUGH_METAL_SUN);
    let what = "under the patch";
    check(
        &mut renderer,
        &mut stores,
        what,
        expected,
        PATCHED_SKY_STRAY,
    );
    // The patch moves across the view's plane, where the BRDF toward it is the same. Frames go on
    // tracing while it streams, so only its prefiltering makes the sky's distribution anew.
    let mirrored = ROUGH_METAL_SUN * Vec3::new(-1.0, 1.0, 1.0);
    replace(&mut stores, mirrored);
    for _ in 0..200 {
        let data = RenderData {
            view_mode: Some(ViewMode::PathTraced {
                samples: 64,
                bounces: TRACED_BOUNCES,
            }),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        if renderer.streaming().is_empty() {
            break;
        }
    }
    assert!(
        renderer.streaming().is_empty(),
        "the moved patch still streams after 200 frames"
    );
    let expected = patched(mirrored);
    let what = "under the moved patch";
    check(
        &mut renderer,
        &mut stores,
        what,
        expected,
        PATCHED_SKY_STRAY,
    );
}

/// How far [`path_traced_sky_light_is_drawn_toward_a_bright_patch`]'s pixels may stray from their
/// mean under the even sky, as a share of it: 0.055 as traced, 0.092 with bounces weighed by their
/// first scattering alone, 0.023 with no ways drawn toward the sky.
const EVEN_SKY_STRAY: f32 = 0.07;
/// And under the patch: 0.072 as traced, and 0.073 moved; 0.19 with no ways drawn toward the sky,
/// and 0.17 moved with the ways still drawn toward where it was.
const PATCHED_SKY_STRAY: f32 = 0.12;

/// Path-traced sunlight on a rough gray plane matches the raster's within [`SUNLIGHT_ERROR`].
///
/// Only the sun lights the plane. With no sky, the plane sees nothing else. With no shadows, the
/// raster's light is its BRDF times the sun's, and the paths' BRDF is the raster's, shading.slang's
/// `brdf`.
fn path_traced_sunlight_matches_the_rasters() {
    const SIZE: u32 = 64;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let gray = Material {
        base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
        workflow: metallic(0.0, 0.5),
        ..Material::default()
    };
    let gray = stores.materials.add(&gray);
    let floor = MeshDraw::with_material(square, gray, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
    stores.lights = vec![RenderLight {
        color: Vec3::splat(2.0),
        ..sun(Vec3::new(0.3, -1.0, 0.2), None)
    }];
    // Down at the floor, from the side: the specular highlight changes across it.
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 3.0, 4.0),
        rotation: Quat::from_rotation_x(-0.6),
        projection: Projection::Perspective {
            fov: PI / 4.0,
            near: 0.1,
        },
    };
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let raster = frame_pixels(&mut renderer);
    let traced = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 16);
    for center in [[16, 40], [32, 32], [48, 24]] {
        let [raster, traced] = [&raster, &traced].map(|frame| linear_mean(frame, SIZE, center, 6));
        let off = (traced / raster - 1.0).abs().max_element();
        assert!(
            off < SUNLIGHT_ERROR,
            "at {center:?}, traced {traced} and raster {raster}: {off:.4} off"
        );
    }
}

/// How far [`path_traced_sunlight_matches_the_rasters`]'s raster may stray from the paths, as a
/// share of their light.
///
/// The raster is within 0.06% at each place.
const SUNLIGHT_ERROR: f32 = 0.005;

/// The raster's sky light matches the path tracer's.
///
/// Open ground lies under a graded image sky, in strips of roughness 0 to 1, seen from above at 45
/// degrees. Near strips are metal and far ones a gray dielectric. Only the sky lights the ground.
/// So the raster's split sum and its irradiance stand against paths that sample the sky itself.
/// Each strip's mean light is within [`SKY_LIGHT_ERROR`] of the paths' at 256 a pixel, a metal's
/// within [`METAL_SKY_LIGHT_ERROR`]. Both shade by shading.slang's `brdf`, the raster the sky's
/// light by the split sum. The mirror's paths divide GGX's peak by its own, where an f32 can lose
/// it (`ggx_spread`). Both lights are read back as floats: a strip is one color, so 8 bits a channel
/// would round its raster by up to half a step, 0.55%, each GPU its own way.
fn the_rasters_sky_light_matches_paths_traced() {
    const WIDTH: u32 = 200;
    const HEIGHT: u32 = 80;
    const STRIPS: u32 = 5;
    let Some(mut renderer) = tracing_renderer(WIDTH, HEIGHT) else {
        return;
    };
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    stores.sky = Some(graded_sky(&mut stores.textures));
    let mut draws = Draws::default();
    let roughness = |i: u32| i as f32 / (STRIPS - 1) as f32;
    for (row, z) in [(0, 1.5), (1, -1.5)] {
        for i in 0..STRIPS {
            let material = Material {
                base_color: if row == 0 {
                    Vec4::new(0.9, 0.8, 0.6, 1.0)
                } else {
                    Vec4::new(0.5, 0.5, 0.5, 1.0)
                },
                workflow: metallic(if row == 0 { 1.0 } else { 0.0 }, roughness(i)),
                ..Material::default()
            };
            let material = stores.materials.add(&material);
            let draw =
                MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
            let at = Vec3::new(2.0 * i as f32 - 4.0, 0.0, z);
            let strip = Mat4::from_translation(at)
                * Mat4::from_rotation_x(-FRAC_PI_2)
                * Mat4::from_scale(Vec3::new(2.0, 3.0, 1.0));
            draws.push_draw(strip, &draw, 0);
        }
    }
    // Down at 45 degrees, orthographic, so every point of a strip is seen at one angle.
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 10.0, 10.0),
        rotation: Quat::from_rotation_x(-FRAC_PI_4),
        projection: Projection::Orthographic {
            height: 4.0,
            near: 1.0,
            far: 30.0,
        },
    };
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    renderer.read_light(true);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let raster = light_read(&renderer);
    let view = (viewport, viewpoint, &draws);
    let traced = traced_light(&mut renderer, &mut stores, view, 256, TRACED_BOUNCES);
    let mut missed = Vec::new();
    for (row, y) in [("metal", HEIGHT * 3 / 4), ("dielectric", HEIGHT / 4)] {
        for i in 0..STRIPS {
            let center = [WIDTH / STRIPS * i + WIDTH / STRIPS / 2, y];
            let [raster, traced] =
                [&raster, &traced].map(|light| light_mean(light, WIDTH, center, 5));
            let off = luminance(raster) / luminance(traced) - 1.0;
            let bound = if row == "metal" {
                METAL_SKY_LIGHT_ERROR[i as usize]
            } else {
                SKY_LIGHT_ERROR
            };
            if off.abs() >= bound {
                missed.push(format!(
                    "{row} at roughness {:.2}: {:+.1}%",
                    roughness(i),
                    100.0 * off
                ));
            }
        }
    }
    assert!(
        missed.is_empty(),
        "the raster's sky light misses by: {}",
        missed.join("; ")
    );
}

/// The sky-light tests' sky: a blue zenith to a pale horizon, brighter toward -X, over dark ground.
/// It's 512 texels across, so its specular light has an atmosphere's five levels of roughness.
fn graded_sky(textures: &mut Textures) -> SkyImage {
    let texture = sky_texture(textures, GRADED_SKY, graded);
    SkyImage {
        texture,
        luminance: 1.0,
        rotation: 0.0,
    }
}

/// [`graded_sky`]'s texels across and down.
const GRADED_SKY: [u32; 2] = [512, 256];

/// [`graded_sky`]'s texel `x`, `y`.
fn graded(x: u32, y: u32) -> [f32; 3] {
    let [width, height] = GRADED_SKY;
    // How far up, from -1 straight down to 1 straight up, and round, from 0 at -X.
    let up = 1.0 - 2.0 * (y as f32 + 0.5) / height as f32;
    let round = (x as f32 + 0.5) / width as f32;
    if up > 0.0 {
        let pale = 1.0 - up;
        // Brighter toward -X, so the lobes' reach round the sky shows.
        let bright = 1.0 + 0.5 * math::libm::cosf(2.0 * PI * round);
        [
            (0.2 + 0.5 * pale) * bright,
            (0.35 + 0.4 * pale) * bright,
            0.8 * bright,
        ]
    } else {
        [0.12, 0.09, 0.06]
    }
}

/// [`graded_sky`] with two narrow bright windows, 4 degrees across and from 2 to 25 degrees up, 15
/// degrees either side of -Z. Each is about 8 times the sky round it: no sun, which would be 100
/// times.
fn windowed_sky(textures: &mut Textures) -> SkyImage {
    let [width, height] = GRADED_SKY;
    let texture = sky_texture(textures, GRADED_SKY, |x, y| {
        let up = 90.0 * (1.0 - 2.0 * (y as f32 + 0.5) / height as f32);
        // Degrees round from -Z, a quarter of the way across, toward +X.
        let round = 360.0 * ((x as f32 + 0.5) / width as f32 - 0.25);
        let window = [-15.0_f32, 15.0].iter().any(|at| (round - at).abs() < 2.0);
        if window && (2.0..25.0).contains(&up) {
            [6.0, 5.6, 5.0]
        } else {
            graded(x, y)
        }
    });
    SkyImage {
        texture,
        luminance: 1.0,
        rotation: 0.0,
    }
}

/// The raster's sky light matches the paths' near grazing.
///
/// [`the_rasters_sky_light_matches_paths_traced`]'s dielectric strips are seen at a cosine of 0.2.
/// There the sky's diffuse gives way most to its specular. Each strip's mean light is within
/// [`GRAZING_SKY_LIGHT_ERROR`] of the paths' at 256 a pixel.
fn the_rasters_sky_light_matches_paths_traced_at_grazing() {
    const WIDTH: u32 = 200;
    const HEIGHT: u32 = 80;
    const STRIPS: u32 = 5;
    let Some(mut renderer) = tracing_renderer(WIDTH, HEIGHT) else {
        return;
    };
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    stores.sky = Some(graded_sky(&mut stores.textures));
    let mut draws = Draws::default();
    let roughness = |i: u32| i as f32 / (STRIPS - 1) as f32;
    for i in 0..STRIPS {
        let material = Material {
            base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
            workflow: metallic(0.0, roughness(i)),
            ..Material::default()
        };
        let material = stores.materials.add(&material);
        let draw =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        // Long, so the view sees nothing past it.
        let strip = Mat4::from_translation(Vec3::new(2.0 * i as f32 - 4.0, 0.0, 0.0))
            * Mat4::from_rotation_x(-FRAC_PI_2)
            * Mat4::from_scale(Vec3::new(2.0, 40.0, 1.0));
        draws.push_draw(strip, &draw, 0);
    }
    // Orthographic, so every point of a strip is seen at one angle.
    let down = math::libm::asin(0.2);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 14.0 * 0.2, 14.0 * math::libm::cos(down)),
        rotation: Quat::from_rotation_x(-down as f32),
        projection: Projection::Orthographic {
            height: 4.0,
            near: 1.0,
            far: 30.0,
        },
    };
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    renderer.read_light(true);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let raster = light_read(&renderer);
    let view = (viewport, viewpoint, &draws);
    let traced = traced_light(&mut renderer, &mut stores, view, 256, TRACED_BOUNCES);
    let mut missed = Vec::new();
    for i in 0..STRIPS {
        let center = [WIDTH / STRIPS * i + WIDTH / STRIPS / 2, HEIGHT / 2];
        let [raster, traced] = [&raster, &traced].map(|light| light_mean(light, WIDTH, center, 5));
        let off = luminance(raster) / luminance(traced) - 1.0;
        if off.abs() >= GRAZING_SKY_LIGHT_ERROR[i as usize] {
            missed.push(format!(
                "roughness {:.2}: {:+.1}%",
                roughness(i),
                100.0 * off
            ));
        }
    }
    assert!(
        missed.is_empty(),
        "the raster's sky light at grazing misses by: {}",
        missed.join("; ")
    );
}

/// [`the_rasters_sky_light_matches_paths_traced_at_grazing`]'s bounds, by roughness.
///
/// The raster is 2.4% under at roughness 0.25, 4.3% at 0.5 and 2% at 0.75, as docs/DEFECTS.md
/// keeps: the split sum's lookup misses the specular lobe of a glancing view.
const GRAZING_SKY_LIGHT_ERROR: [f32; 5] = [0.01, 0.035, 0.05, 0.03, 0.015];

/// How far the raster's sky light on a dielectric may stray from the paths', as a share of their
/// luminance.
///
/// The raster is within 1.2% at each roughness.
const SKY_LIGHT_ERROR: f32 = 0.015;

/// How far [`the_rasters_sky_light_matches_paths_traced`]'s metal strips may stray, by roughness.
///
/// Roughness 0.75 misses by 4.8% and 1 by 1.5%, as docs/DEFECTS.md keeps: the split sum's lookup
/// alone, since both scale a metal's GGX alike for what it scatters more than once.
const METAL_SKY_LIGHT_ERROR: [f32; 5] = [0.01, 0.01, 0.025, 0.065, 0.02];

/// The raster's sky light under TAA matches paths traced, at 45 degrees and near grazing.
///
/// Under TAA, what's opaque takes the sky's specular light by taps along its own lobe, turned each
/// frame (shading.slang's `sky_lobe`). Long strips of metal of F0 (0.9, 0.8, 0.6), then of a gray
/// dielectric, of roughness 0 to 1, lie under [`graded_sky`], seen at a cosine of 0.71 and then
/// of 0.2. Once TAA settles, each strip's mean light is within [`TAA_SKY_LIGHT_ERROR`] of 256 paths
/// a pixel. The split sum's is up to 18% dark there (docs/DEFECTS.md).
fn the_rasters_sky_light_under_taa_matches_paths_traced() {
    const WIDTH: u32 = 200;
    const HEIGHT: u32 = 80;
    const STRIPS: u32 = 5;
    let Some(mut renderer) = tracing_renderer(WIDTH, HEIGHT) else {
        return;
    };
    renderer.read_light(true);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    stores.sky = Some(graded_sky(&mut stores.textures));
    let roughness = |i: u32| i as f32 / (STRIPS - 1) as f32;
    let viewport = filling([WIDTH, HEIGHT]);
    let mut missed = Vec::new();
    let mut found = Vec::new();
    for (row, base_color, metal) in [
        ("metal", Vec4::new(0.9, 0.8, 0.6, 1.0), 1.0),
        ("dielectric", Vec4::new(0.5, 0.5, 0.5, 1.0), 0.0),
    ] {
        let mut draws = Draws::default();
        for i in 0..STRIPS {
            let material = Material {
                base_color,
                workflow: metallic(metal, roughness(i)),
                ..Material::default()
            };
            let material = stores.materials.add(&material);
            let draw =
                MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
            // Long, so the view sees nothing past it.
            let strip = Mat4::from_translation(Vec3::new(2.0 * i as f32 - 4.0, 0.0, 0.0))
                * Mat4::from_rotation_x(-FRAC_PI_2)
                * Mat4::from_scale(Vec3::new(2.0, 40.0, 1.0));
            draws.push_draw(strip, &draw, 0);
        }
        for (at, cosine) in [(0, FRAC_1_SQRT_2_F64), (1, 0.2)] {
            // Orthographic, so every point of a strip is seen at one angle.
            let down = math::libm::asin(cosine);
            let viewpoint = Viewpoint {
                position: DVec3::new(0.0, 14.0 * cosine, 14.0 * math::libm::cos(down)),
                rotation: Quat::from_rotation_x(-down as f32),
                projection: Projection::Orthographic {
                    height: 4.0,
                    near: 1.0,
                    far: 30.0,
                },
            };
            settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
            for _ in 0..TAA_SETTLES {
                let data = RenderData {
                    antialiasing: Antialiasing::Taa,
                    ..stores.data(viewport, viewpoint, &draws)
                };
                render_without_ui(&mut renderer, data);
            }
            let raster = light_read(&renderer);
            let view = (viewport, viewpoint, &draws);
            let traced = traced_light(&mut renderer, &mut stores, view, 256, TRACED_BOUNCES);
            for i in 0..STRIPS {
                let center = [WIDTH / STRIPS * i + WIDTH / STRIPS / 2, HEIGHT / 2];
                let [raster, traced] =
                    [&raster, &traced].map(|light| light_mean(light, WIDTH, center, 5));
                let off = luminance(raster) / luminance(traced) - 1.0;
                let line = format!(
                    "{row} at a cosine of {cosine:.2}, roughness {:.2}: {:+.1}%",
                    roughness(i),
                    100.0 * off
                );
                if off.abs() >= TAA_SKY_LIGHT_ERROR[at][i as usize] {
                    missed.push(line.clone());
                }
                found.push(line);
            }
        }
    }
    println!("{}", found.join("\n"));
    assert!(
        missed.is_empty(),
        "the raster's sky light under TAA misses by: {}",
        missed.join("; ")
    );
}

/// The frames TAA settles over in the sky-light tests: at a still pixel's share of 0.04 a frame,
/// what's left of its first frames is a ten-thousandth.
const TAA_SETTLES: u32 = 224;

/// How far [`the_rasters_sky_light_under_taa_matches_paths_traced`]'s strips may stray, at a
/// cosine of 0.71 and then of 0.2, by roughness.
///
/// The dielectric is within 0.9% at each. The metal is within 0.7%, but 2% dark at roughness 0.75
/// seen at a cosine of 0.2.
const TAA_SKY_LIGHT_ERROR: [[f32; 5]; 2] = [
    [0.01, 0.01, 0.01, 0.01, 0.015],
    [0.01, 0.01, 0.02, 0.025, 0.015],
];

/// A bright window's reflection in a glossy floor under TAA streaks as the paths' does.
///
/// [`windowed_sky`]'s windows lie 15 degrees either side of the view, which looks down 12 degrees
/// over a dark gray floor, of roughness 0.25 on the left and 0.5 on the right. Once TAA settles,
/// each streak's peak over the floor, and its width at half that, are within [`STREAK_ERROR`] of
/// 1,024 paths a pixel's, at three heights. The split sum's lookup draws the first as a round glow
/// 2.5 times as wide at a quarter to a third of the peak, and shows a tenth to a fifth of the
/// second. The raster's light is its view's in 8 bits, at an exposure that keeps the streaks under
/// white.
fn a_windows_reflection_under_taa_streaks_as_the_paths_do() {
    const WIDTH: u32 = 256;
    const HEIGHT: u32 = 144;
    const EXPOSURE: f32 = 0.25;
    let Some(mut renderer) = tracing_renderer(WIDTH, HEIGHT) else {
        return;
    };
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    stores.sky = Some(windowed_sky(&mut stores.textures));
    let mut draws = Draws::default();
    for (x, roughness) in [(-20.0, 0.25), (20.0, 0.5)] {
        let material = Material {
            base_color: Vec4::new(0.15, 0.15, 0.15, 1.0),
            workflow: metallic(0.0, roughness),
            ..Material::default()
        };
        let material = stores.materials.add(&material);
        let draw =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        let half = Mat4::from_translation(Vec3::new(x, 0.0, -26.0))
            * Mat4::from_rotation_x(-FRAC_PI_2)
            * Mat4::from_scale(Vec3::new(40.0, 60.0, 1.0));
        draws.push_draw(half, &draw, 0);
    }
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 1.5, 6.0),
        rotation: Quat::from_rotation_x(-0.21),
        projection: Projection::Perspective {
            fov: PI / 4.0,
            near: 0.1,
        },
    };
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    for _ in 0..TAA_SETTLES {
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            exposure: EXPOSURE,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    let raster: Vec<f32> = (frame_light(&mut renderer, ColorSpace::Srgb, Hdr::default()).iter())
        .map(|&light| luminance(light) / EXPOSURE)
        .collect();
    renderer.read_light(true);
    let traced: Vec<f32> = (traced_light(
        &mut renderer,
        &mut stores,
        (viewport, viewpoint, &draws),
        1024,
        TRACED_BOUNCES,
    )
    .iter())
    .map(|&light| luminance(light))
    .collect();
    let (width, height) = (WIDTH as usize, HEIGHT as usize);
    let mut missed = Vec::new();
    let mut found = Vec::new();
    for (side, columns) in [("0.25", 0..width / 2), ("0.5", width / 2..width)] {
        for y in [52, 72, 96] {
            assert!(y + 1 < height, "a row inside the view");
            let [raster, traced] =
                [&raster, &traced].map(|light| streak(light, width, y, columns.clone()));
            let [peak, across] = [raster[0] / traced[0] - 1.0, raster[1] / traced[1] - 1.0];
            let line = format!(
                "roughness {side} at row {y}: peak {:+.1}%, width {:+.1}% ({:.1} pixels)",
                100.0 * peak,
                100.0 * across,
                traced[1]
            );
            if peak.abs() >= STREAK_ERROR[0] || across.abs() >= STREAK_ERROR[1] {
                missed.push(line.clone());
            }
            found.push(line);
        }
    }
    println!("{}", found.join("\n"));
    assert!(
        missed.is_empty(),
        "a window's streak under TAA strays from the paths': {}",
        missed.join("; ")
    );
}

/// How far [`a_windows_reflection_under_taa_streaks_as_the_paths_do`]'s streaks may stray from the
/// paths': their peaks, then their widths.
///
/// The peaks are within 1% at roughness 0.25, and 2.5% to 6.5% under at 0.5, the most at the far
/// row, where each tap's blur spreads the window. The widths are within 7%.
const STREAK_ERROR: [f32; 2] = [0.1, 0.1];

/// A streak's peak over its floor in rows `y - 1` to `y + 1` of `light`, `width` across, among
/// `columns`, and its width in pixels where it's over half that: each column the three rows' mean,
/// the floor their least, the edges found between pixels.
fn streak(light: &[f32], width: usize, y: usize, columns: std::ops::Range<usize>) -> [f32; 2] {
    let columns: Vec<usize> = columns.collect();
    let mean = |x: usize| (y - 1..=y + 1).map(|y| light[y * width + x]).sum::<f32>() / 3.0;
    let row: Vec<f32> = (0..columns.len())
        .map(|i| {
            let near = i.saturating_sub(2)..(i + 3).min(columns.len());
            let count = near.len() as f32;
            near.map(|i| mean(columns[i])).sum::<f32>() / count
        })
        .collect();
    let floor = row.iter().copied().fold(f32::MAX, f32::min);
    let (top, peak) = (row.iter().copied().enumerate()).fold((0, f32::MIN), |most, (x, value)| {
        if value > most.1 { (x, value) } else { most }
    });
    let half = floor + (peak - floor) / 2.0;
    // Where the row falls through `half` from `from` stepping by `step`, between pixels.
    let edge = |step: isize| {
        let mut x = top as isize;
        while (0..row.len() as isize).contains(&(x + step)) && row[(x + step) as usize] >= half {
            x += step;
        }
        let next = x + step;
        if !(0..row.len() as isize).contains(&next) {
            return x as f32;
        }
        let (inside, outside) = (row[x as usize], row[next as usize]);
        x as f32 + step as f32 * (inside - half) / (inside - outside)
    };
    [peak - floor, edge(1) - edge(-1)]
}

/// The raster's glass checked against paths traced: a smooth pane of color C and transmission 0.8,
/// double-sided, 1 above an unlit floor, under the graded sky, which lights the pane's own diffuse
/// and reflection. Seen straight down, then 60 degrees from it, then blending at alpha 0.5 straight
/// down, then in the scene straight down, as a world's glass is, without fog and in fog of opacity
/// 0. That fog changes no pixel, but glass then draws in the fog's pass for what blends. Through the
/// pane, the raster's mean light is within 2% each channel of 256 paths', and beside it within 1%.
/// Drawn opaque, the pane would show its own light alone.
fn the_rasters_glass_matches_paths_traced() {
    const SIZE: u32 = 64;
    let floor = Material {
        base_color: Vec4::new(0.8, 0.8, 0.8, 1.0),
        unlit: true,
        ..Material::default()
    };
    let pane = Material {
        base_color: Vec4::new(0.9, 0.8, 0.7, 1.0),
        workflow: metallic(0.0, 0.0),
        double_sided: true,
        transmission: 0.8,
        ..Material::default()
    };
    let blending = Material {
        base_color: Vec4::new(0.9, 0.8, 0.7, 0.5),
        alpha: AlphaMode::Blend,
        ..pane
    };
    // 60 degrees from straight down, toward -Z, at the pane's middle from 6 away. The pane spans
    // the view's middle half across and quarter down.
    let way = Vec3::new(0.0, -0.5, -math::libm::cosf(PI / 6.0));
    let tilted = Viewpoint {
        position: (Vec3::new(-1.0, 1.0, 0.0) - 6.0 * way).as_dvec3(),
        rotation: Quat::from_rotation_x(-PI / 6.0),
        projection: Projection::Orthographic {
            height: 4.0,
            near: 1.0,
            far: 20.0,
        },
    };
    let down = looking_down(Vec3::new(0.0, 3.0, 0.0), 4.0, 10.0);
    // Each case: its pane, its view, whether the pane is in the scene, its fog, and the pixels
    // through the pane and beside it, each a center and how far round it.
    let middles = [([16, 32], 8), ([48, 32], 8)];
    let clear = Some(Fog {
        density: 0.5,
        opacity: 0.0,
        ..Fog::default()
    });
    let cases = [
        ("straight down", pane, down, false, None, middles),
        (
            "60 degrees from it",
            pane,
            tilted,
            false,
            None,
            [([32, 32], 5), ([58, 32], 4)],
        ),
        (
            "blending at alpha 0.5",
            blending,
            down,
            false,
            None,
            middles,
        ),
        ("in the scene", pane, down, true, None, middles),
        (
            "in the scene, in clear fog",
            pane,
            down,
            true,
            clear,
            middles,
        ),
    ];
    for (name, pane, viewpoint, in_scene, fog, [through, beside]) in cases {
        let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
            return;
        };
        let mut stores = Stores::default();
        stores.sky = Some(graded_sky(&mut stores.textures));
        let draws = if in_scene {
            let square = model_square(&mut stores.meshes);
            let [floor, pane] = [&floor, &pane].map(|material| {
                let material = stores.materials.add(material);
                MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
            });
            let mut draws = Draws::default();
            draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
            draws.draw_scene();
            stores
                .scene
                .set(0, facing_up(2.0, Vec3::new(-1.0, 1.0, 0.0)), &pane, 1);
            draws
        } else {
            square_over_a_floor(&mut stores, &floor, &pane)
        };
        let viewport = filling([SIZE, SIZE]);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let data = stores.data(viewport, viewpoint, &draws);
        render_without_ui(&mut renderer, RenderData { fog, ..data });
        let raster = frame_pixels(&mut renderer);
        let traced = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 256);
        let places = [
            (through, 0.02, "through the pane"),
            (beside, 0.01, "beside it"),
        ];
        for ((center, half), bound, place) in places {
            let [raster, traced] =
                [&raster, &traced].map(|frame| linear_mean(frame, SIZE, center, half));
            let off = (raster / traced - 1.0).abs().max_element();
            assert!(
                off < bound,
                "{name}, {place}: raster {raster}, traced {traced}: {off:.4} off"
            );
        }
    }
}

/// Rec. 709's luminance of linear `color`.
fn luminance(color: Vec3) -> f32 {
    color.dot(Vec3::new(0.2126, 0.7152, 0.0722))
}

/// Paths traced read nothing the view's raster passes make.
///
/// A sunlit floor under an atmosphere traces the same with the sun's shadow maps, ambient occlusion
/// and reflections as without them.
fn path_traced_light_leaves_the_rasters_passes_alone() {
    const SIZE: u32 = 32;
    let traced_floor = |passes: bool| {
        let mut renderer = tracing_renderer(SIZE, SIZE)?;
        let mut stores = Stores {
            atmosphere: Some(Atmosphere::EARTH),
            lights: vec![sun(Vec3::new(0.3, -1.0, 0.2), passes.then_some(20.0))],
            ambient_occlusion: passes.then(AmbientOcclusion::default),
            reflections: passes.then(Reflections::default),
            ..Stores::default()
        };
        let square = model_square(&mut stores.meshes);
        let gray = Material {
            base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
            workflow: metallic(0.0, 0.5),
            ..Material::default()
        };
        let gray = stores.materials.add(&gray);
        let floor = MeshDraw::with_material(square, gray, &stores.materials, &mut stores.shaders);
        let mut draws = Draws::default();
        draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
        let viewpoint = Viewpoint {
            position: DVec3::new(0.0, 3.0, 4.0),
            rotation: Quat::from_rotation_x(-0.6),
            projection: Projection::Perspective {
                fov: PI / 4.0,
                near: 0.1,
            },
        };
        let viewport = filling([SIZE, SIZE]);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        Some(traced(
            &mut renderer,
            &mut stores,
            viewport,
            viewpoint,
            &draws,
            4,
        ))
    };
    let Some(without) = traced_floor(false) else {
        return;
    };
    let with = traced_floor(true).expect("a GPU with ray queries once");
    assert!(
        without.iter().any(|&byte| byte > 0),
        "the floor shows nothing"
    );
    assert!(
        with == without,
        "the raster's passes changed the paths traced"
    );
}

/// Paths traced accumulate until the view moves.
///
/// A white diffuse floor is seen straight down, under a sky bright over half its azimuths and black
/// over the rest. So every path brings the bright half's light or none, and every pixel expects the
/// same. The floor's pixels vary about 4 times less at 256 paths a pixel than at 64. A moved
/// viewpoint starts the count over.
fn path_traced_light_accumulates_until_the_view_moves() {
    const SIZE: u32 = 64;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [16, 8], |x, _| {
        if x < 8 { [0.6; 3] } else { [0.0; 3] }
    });
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let square = model_square(&mut stores.meshes);
    // Only diffuse: a specular color of 0 reflects nothing.
    let white = Material {
        base_color: Vec4::ONE,
        workflow: Workflow::SpecularGlossiness {
            specular: Vec3::ZERO,
            glossiness: 0.0,
        },
        ..Material::default()
    };
    let white = stores.materials.add(&white);
    let floor = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
    let viewpoint = looking_down(Vec3::new(0.0, 2.0, 0.0), 4.0, 4.0);
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let variance = |frame: &[u8]| {
        let values: Vec<f32> = frame.chunks(4).map(|pixel| decoded(pixel[1])).collect();
        let mean = values.iter().sum::<f32>() / values.len() as f32;
        values.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / values.len() as f32
    };
    let few = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 64);
    let many = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 256);
    let ratio = variance(&few) / variance(&many);
    assert!(
        (3.4..4.6).contains(&ratio),
        "variance fell {ratio:.2} times"
    );
    let moved = looking_down(Vec3::new(0.1, 2.0, 0.0), 4.0, 4.0);
    let data = RenderData {
        view_mode: Some(ViewMode::PathTraced {
            samples: 256,
            bounces: TRACED_BOUNCES,
        }),
        ..stores.data(viewport, moved, &draws)
    };
    render_without_ui(&mut renderer, data);
    assert!(
        renderer.path_traced().is_some_and(|taken| taken < 256),
        "{:?} paths a pixel after the view moved",
        renderer.path_traced()
    );
}

/// Path-traced masks cover the view like the raster draws them.
///
/// A fence of bars is a masked unlit black square whose texture's alpha is 0 between its bars. It's
/// seen up close under a sky of one color. The share of the view it covers, traced, is within 0.05
/// of the raster's, which draws each pixel's center. Its holes show the sky, and its bars hide it.
/// So rays test a masked material's candidates by its cutoff.
///
/// The square is traced opaque first, so rays find it as built for that, until a masked instance
/// needs it tested.
fn path_traced_masks_cover_as_the_raster_draws_them() {
    const SIZE: u32 = 64;
    const BARS: u32 = 8;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores::default();
    const SKY: f32 = 0.5;
    let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [SKY; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    // Each bar is a texel of alpha 1, with a texel of 0 between bars. Sampled nearest, so the
    // edges are sharp.
    let texels: Vec<u8> = (0..2 * BARS)
        .flat_map(|x| [0, 0, 0, if x % 2 == 0 { 255 } else { 0 }])
        .collect();
    let bars = (stores.textures).add("bars", [2 * BARS, 1], &texels, Texels::Color(Mipmaps::None));
    let fence = Material {
        base_color_texture: Sampled {
            texture: bars.expect("a texture"),
            nearest: true,
            wrap: Wrap::Clamp,
        },
        alpha: AlphaMode::Mask { cutoff: 0.5 },
        unlit: true,
        ..Material::default()
    };
    let fence = stores.materials.add(&fence);
    let solid = stores.materials.add(&Material {
        unlit: true,
        ..Material::default()
    });
    let square = model_square(&mut stores.meshes);
    let fence = MeshDraw::with_material(square, fence, &stores.materials, &mut stores.shaders);
    let solid = MeshDraw::with_material(square, solid, &stores.materials, &mut stores.shaders);
    // The fence fills the view, a little turned, so bars' edges fall between pixels' centers.
    let turned = Quat::from_rotation_z(0.1);
    let placed =
        Mat4::from_rotation_translation(turned, Vec3::ZERO) * Mat4::from_scale(Vec3::splat(2.0));
    let mut draws = Draws::default();
    draws.push_draw(placed, &fence, 0);
    let mut solid_draws = Draws::default();
    solid_draws.push_draw(placed, &solid, 0);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 1.2,
            near: 1.0,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    let viewport = filling([SIZE, SIZE]);
    settle(
        &mut renderer,
        &mut stores,
        viewport,
        viewpoint,
        &solid_draws,
    );
    traced(
        &mut renderer,
        &mut stores,
        viewport,
        viewpoint,
        &solid_draws,
        1,
    );
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let raster = frame_pixels(&mut renderer);
    let traced = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 64);
    // How much of each pixel hides the sky, from its light.
    let covered = |frame: &[u8]| {
        let pixels = frame.chunks(4);
        let count = pixels.len() as f32;
        pixels
            .map(|pixel| 1.0 - decoded(pixel[1]) / SKY)
            .sum::<f32>()
            / count
    };
    let [raster, traced] = [&raster, &traced].map(|frame| covered(frame));
    assert!(
        (0.3..0.7).contains(&raster),
        "the raster's fence covers {raster:.3} of the view"
    );
    assert!(
        (traced - raster).abs() < 0.05,
        "the fence covers {traced:.3} of the view traced, {raster:.3} drawn"
    );
}

/// Opacity micromaps change no pixel. Two masked squares over a white floor, under a sky and a sun,
/// seen at a slant: their texture's alpha is 1 in discs and 0 between, read twice across, one
/// filtered bilinear and one nearest, times their vertices' alpha, 0.3 to 1, so the cutoff of 0.5
/// crosses discs. Traced with micromaps and without (`Settings::micromaps: Some(false)`), the
/// pixels are equal, byte for byte: a known micro-triangle changes no path, so one marked wrong
/// would show. With micromaps, tracing starts over once, as their BLASes come in.
fn path_traced_micromaps_change_no_pixel() {
    const SIZE: u32 = 64;
    const SAMPLES: u32 = 32;
    let render = |micromaps: bool| {
        let settings = Settings {
            tracing: Tracing::Queried,
            micromaps: Some(micromaps),
            ..settings(None)
        };
        let mut renderer = match Renderer::headless_on(&harness::instance(), &settings, SIZE, SIZE)
        {
            Ok(renderer) => renderer,
            Err(error) => {
                let skipped = [
                    gg_gpu::codes::GPU_NO_RAY_QUERY,
                    gg_gpu::codes::GPU_NO_MICROMAPS,
                ];
                assert!(skipped.contains(&error.code()), "{error:#}");
                println!("micromap test skipped: {error}");
                return None;
            }
        };
        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [0.3; 3]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        stores.lights.push(sun(Vec3::new(-0.3, -1.0, -0.4), None));
        // Discs of radius 11 texels every 32, of alpha 1 in a texture 64 across: a micro-triangle
        // at level 5 reads about 6 texels across, so many fall inside a disc or between them.
        let texels: Vec<u8> = (0..64 * 64)
            .flat_map(|i| {
                let (x, y) = ((i % 64) as f32 + 0.5, (i / 64) as f32 + 0.5);
                let (dx, dy) = (x % 32.0 - 16.0, y % 32.0 - 16.0);
                let alpha = if dx * dx + dy * dy < 121.0 { 255 } else { 0 };
                [200, 120, 60, alpha]
            })
            .collect();
        let discs = (stores.textures).add("discs", [64, 64], &texels, Texels::Color(Mipmaps::None));
        let discs = discs.expect("a texture");
        let masked = |nearest| Material {
            base_color_texture: Sampled {
                texture: discs,
                nearest,
                wrap: Wrap::Repeat,
            },
            alpha: AlphaMode::Mask { cutoff: 0.5 },
            double_sided: true,
            ..Material::default()
        };
        // As `model_square`, its texture twice across, its corners' alpha 0.3 to 1.
        let corner = |[x, y]: [f32; 2], uv: [f32; 2], alpha| ModelVertex {
            position: Vec3::new(x, y, 0.0),
            uv: Vec2::from(uv),
            color: Vec4::new(1.0, 1.0, 1.0, alpha),
            normal: Vec3::Z,
            tangent: Vec4::X,
        };
        let corners = [
            corner([-0.5, -0.5], [0.0, 2.0], 0.3),
            corner([0.5, -0.5], [2.0, 2.0], 1.0),
            corner([0.5, 0.5], [2.0, 0.0], 1.0),
            corner([-0.5, 0.5], [0.0, 0.0], 0.7),
        ];
        let faded = add_model(
            &mut stores.meshes,
            "faded square",
            &corners,
            &[0, 1, 2, 2, 3, 0],
        );
        let square = model_square(&mut stores.meshes);
        let (materials, shaders) = (&mut stores.materials, &mut stores.shaders);
        let mut draw = |mesh, material: &Material| {
            let material = materials.add(material);
            MeshDraw::with_material(mesh, material, materials, shaders)
        };
        let floor = draw(square, &Material::default());
        let [bilinear, nearest] = [false, true].map(|nearest| draw(faded, &masked(nearest)));
        let mut draws = Draws::default();
        draws.push_draw(facing_up(20.0, Vec3::ZERO), &floor, 0);
        let tilted = |angle: f32, at: Vec3| {
            facing_up(2.5, at) * Mat4::from_rotation_y(angle) * Mat4::from_rotation_x(0.3)
        };
        draws.push_draw(tilted(0.4, Vec3::new(-0.6, 1.0, 0.2)), &bilinear, 0);
        draws.push_draw(tilted(-0.5, Vec3::new(0.7, 1.8, -0.3)), &nearest, 0);
        let viewpoint = Viewpoint {
            position: DVec3::new(0.0, 4.0, 4.0),
            rotation: Quat::from_rotation_x(-FRAC_PI_4),
            projection: Projection::Perspective {
                fov: 0.9,
                near: 0.1,
            },
        };
        let viewport = filling([SIZE, SIZE]);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        // Each frame's paths, until the pixels have taken them all.
        let mut taken = Vec::new();
        for _ in 0..4 * SAMPLES {
            let data = RenderData {
                view_mode: Some(ViewMode::PathTraced {
                    samples: SAMPLES,
                    bounces: TRACED_BOUNCES,
                }),
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            taken.push(renderer.path_traced().expect("paths traced"));
            if taken.last() == Some(&SAMPLES) {
                break;
            }
        }
        assert_eq!(taken.last(), Some(&SAMPLES), "{taken:?}");
        let restarts = taken.windows(2).filter(|w| w[1] < w[0]).count();
        assert_eq!(restarts, usize::from(micromaps), "{taken:?}");
        Some(frame_pixels(&mut renderer))
    };
    let Some(over) = render(true) else {
        return;
    };
    let tested = render(false).expect("a GPU with micromaps traces rays without");
    let differ = (over.chunks(4).zip(tested.chunks(4)))
        .filter(|(a, b)| a != b)
        .count();
    assert_eq!(differ, 0, "{differ} pixels differ with micromaps");
    // Some of each: the squares, their holes, the floor through them, and the sky.
    let distinct: HashSet<&[u8]> = over.chunks(4).collect();
    assert!(distinct.len() > 64, "{} colors", distinct.len());
}

/// A black dielectric floor of roughness 0.5 under two glowing squares, one facing it and one away,
/// and no other light, seen straight down: small squares, then small ones over a pane of
/// transmission 0.8, then large ones, then small ones with the facing one drawn twice in one place,
/// then small ones among 16 squares 50 away, each of 1,000 times their power, half facing the floor,
/// then small ones beside 16 squares low to the side, each of 10 times their power, behind a wall
/// that hides them from the reflection. Each pixel the reflection covers shows within half to twice
/// its light, and their mean within 2% of it: GGX's single scattering (Smith's height-correlated G,
/// the dielectric's own F), scaled as Multiscatter GGX scales it ([`Dielectric`]), integrated over
/// each square facing the floor in f64, times what the pane passes.
/// Paths that find a small square only by hitting it bring all its light in a few: most pixels
/// black, some far too bright. The large one, which both ways find, checks they weigh each other
/// right. A square drawn twice shows once, as a path hits one copy: picked from both, nearly twice.
/// Picked by power alone, the near square would be picked once in 16,000 among the far ones. The
/// hidden squares lie far off the floor's lobe, which the tree doesn't weigh, so they take most
/// picks: there only the mean is held, as pixels show 0.2 to 2.25 times their light.
fn path_traced_emitters_in_rough_reflections_converge() {
    const SIZE: u32 = 64;
    const HEIGHT: f32 = 1.5;
    const ROUGHNESS: f32 = 0.5;
    // Each case: its squares' side and light, whether the pane is between, whether the facing
    // square is drawn twice, whether the far squares are there, and whether the hidden ones are.
    let cases = [
        (0.05, 5000.0, false, false, false, false),
        (0.05, 5000.0, true, false, false, false),
        (1.0, 7.0, false, false, false, false),
        (0.05, 5000.0, false, true, false, false),
        (0.05, 5000.0, false, false, true, false),
        (0.05, 5000.0, false, false, false, true),
    ];
    let facing = Vec3::new(-0.15, HEIGHT, 0.0);
    // Unit squares in a row along Z, every other one facing the floor.
    let far: [Vec3; 16] = std::array::from_fn(|i| Vec3::new(50.0, HEIGHT, 2.0 * i as f32 - 15.0));
    // Squares of side 0.2 in a row along Z, facing the floor, 14 degrees over its horizon from the
    // reflection, behind a wall at x 1.2 and 1 high.
    let hidden: [Vec3; 16] = std::array::from_fn(|i| Vec3::new(2.0, 0.5, 0.2 * i as f32 - 1.5));
    // The light the floor reflects straight up at `p` from a square facing it at `center`, of
    // `side` and giving off `glow`, times what passes toward it at each way's cosine.
    let floor_dielectric = Dielectric::of(1.0);
    // Seen straight down.
    let floor_again = floor_dielectric.again(1.0, f64::from(ROUGHNESS));
    let reflected = |p: DVec3, center: Vec3, side: f64, glow: f64, passed: &dyn Fn(f64) -> f64| {
        const STEPS: u32 = 16;
        let alpha2 = math::libm::pow(f64::from(ROUGHNESS), 4.0);
        let lambda = |cosine: f64| {
            let tangent2 = (1.0 - cosine * cosine) / (cosine * cosine);
            0.5 * ((1.0 + alpha2 * tangent2).sqrt() - 1.0)
        };
        let across = |k: u32| side * ((f64::from(k) + 0.5) / f64::from(STEPS) - 0.5);
        let mut sum = 0.0;
        for i in 0..STEPS {
            for j in 0..STEPS {
                let q = center.as_dvec3() + DVec3::new(across(i), 0.0, across(j));
                let to = q - p;
                let distance2 = to.length_squared();
                let l = to / distance2.sqrt();
                let h = (l + DVec3::Y).normalize();
                let spread = h.y * h.y * (alpha2 - 1.0) + 1.0;
                let distribution = alpha2 / (std::f64::consts::PI * spread * spread);
                let masking = 1.0 / (1.0 + lambda(l.y));
                let fresnel = (1.0 + floor_again) * floor_dielectric.fresnel(h.y);
                // The BRDF times the cosine, D G F / 4 with the view on the normal, times the
                // square's solid angle, its area times its cosine, l.y, over the distance squared.
                sum += distribution * masking * fresnel / 4.0 * l.y / distance2 * passed(l.y);
            }
        }
        sum * glow * side * side / f64::from(STEPS * STEPS)
    };
    // The pane's roughness of 0, kept to the least the shaders take.
    let pane_roughness = 0.045;
    let through_pane =
        |cosine: f64| 0.8 * (1.0 - floor_dielectric.coat_albedo(cosine, pane_roughness));
    for (side, glow, pane, twice, far_too, hidden_too) in cases {
        let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
            return;
        };
        let mut stores = Stores::default();
        let square = model_square(&mut stores.meshes);
        let materials = [
            Material {
                base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
                workflow: metallic(0.0, ROUGHNESS),
                ..Material::default()
            },
            Material {
                base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
                workflow: metallic(1.0, 1.0),
                emissive: Vec3::splat(glow),
                ..Material::default()
            },
            Material {
                base_color: Vec4::ONE,
                workflow: metallic(0.0, 0.0),
                double_sided: true,
                transmission: 0.8,
                ..Material::default()
            },
            // Black, with a specular color of 0: it reflects nothing.
            Material {
                base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
                workflow: Workflow::SpecularGlossiness {
                    specular: Vec3::ZERO,
                    glossiness: 0.0,
                },
                ..Material::default()
            },
        ];
        let [floor, glowing, glass, wall] = materials.map(|material| {
            let material = stores.materials.add(&material);
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
        });
        let mut draws = Draws::default();
        draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
        // Above where the view's rays start, 1 above the floor, so only reflections show them.
        let down = Quat::from_rotation_x(FRAC_PI_2);
        let scale = Vec3::new(side, side, 1.0);
        let facing_down = Mat4::from_scale_rotation_translation(scale, down, facing);
        draws.push_draw(facing_down, &glowing, 0);
        if twice {
            draws.push_draw(facing_down, &glowing, 0);
        }
        let away = facing + Vec3::new(side + 0.25, 0.0, 0.0);
        draws.push_draw(facing_up(side, away), &glowing, 0);
        let far_glow = 1000.0 * glow * side * side;
        let brighter = Material {
            base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
            workflow: metallic(1.0, 1.0),
            emissive: Vec3::splat(far_glow),
            ..Material::default()
        };
        let brighter = stores.materials.add(&brighter);
        let brighter =
            MeshDraw::with_material(square, brighter, &stores.materials, &mut stores.shaders);
        for (i, &at) in far.iter().enumerate().filter(|_| far_too) {
            let placed = if i % 2 == 0 {
                Mat4::from_rotation_translation(down, at)
            } else {
                facing_up(1.0, at)
            };
            draws.push_draw(placed, &brighter, 0);
        }
        if hidden_too {
            let hidden_glow = 10.0 * glow * side * side / 0.04;
            let hidden_material = Material {
                base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
                workflow: metallic(1.0, 1.0),
                emissive: Vec3::splat(hidden_glow),
                ..Material::default()
            };
            let hidden_material = stores.materials.add(&hidden_material);
            let hidden_draw = MeshDraw::with_material(
                square,
                hidden_material,
                &stores.materials,
                &mut stores.shaders,
            );
            let small = Vec3::new(0.2, 0.2, 1.0);
            for &at in &hidden {
                let placed = Mat4::from_scale_rotation_translation(small, down, at);
                draws.push_draw(placed, &hidden_draw, 0);
            }
            // Facing the reflection, from z -3 to 3 and y -1 to 1.
            let toward = Quat::from_rotation_y(-FRAC_PI_2);
            let placed = Mat4::from_scale_rotation_translation(
                Vec3::new(6.0, 2.0, 1.0),
                toward,
                Vec3::new(1.2, 0.0, 0.0),
            );
            draws.push_draw(placed, &wall, 0);
        }
        if pane {
            draws.push_draw(facing_up(4.0, Vec3::new(0.0, 1.25, 0.0)), &glass, 0);
        }
        let viewpoint = looking_down(Vec3::new(0.0, 2.0, 0.0), 4.0, 4.0);
        let viewport = filling([SIZE, SIZE]);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let frame = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 256);
        let passed: &dyn Fn(f64) -> f64 = if pane { &through_pane } else { &|_| 1.0 };
        // 16 pixels a unit, from -2; each pixel's light the mean of 4 by 4 points across it.
        let at = |pixel: u32, k: u32| (f64::from(pixel) + (f64::from(k) + 0.5) / 4.0) / 16.0 - 2.0;
        let mut sums = [0.0f64; 2];
        let mut ratios = [f64::INFINITY, 0.0f64];
        for y in 24..=40 {
            for x in 24..=40 {
                let mut expected = 0.0;
                for a in 0..4 {
                    for b in 0..4 {
                        let p = DVec3::new(at(x, a), 0.0, at(y, b));
                        let near = reflected(p, facing, f64::from(side), f64::from(glow), passed);
                        let far_light: f64 = (far.iter().step_by(2).filter(|_| far_too))
                            .map(|&at| reflected(p, at, 1.0, f64::from(far_glow), passed))
                            .sum();
                        expected += (near + far_light) / 16.0;
                    }
                }
                let [r, g, b, _] = pixel_at(&frame, SIZE, [x, y]);
                let shown = f64::from(decoded(r) + decoded(g) + decoded(b)) / 3.0;
                sums[0] += shown;
                sums[1] += expected;
                ratios = [
                    ratios[0].min(shown / expected),
                    ratios[1].max(shown / expected),
                ];
            }
        }
        let case = format!(
            "squares of side {side}{}{}{}{}",
            if pane { " over the pane" } else { "" },
            if twice { ", the facing one twice" } else { "" },
            if far_too {
                " among far brighter ones"
            } else {
                ""
            },
            if hidden_too {
                " beside hidden brighter ones"
            } else {
                ""
            }
        );
        assert!(
            hidden_too || (ratios[0] > 0.5 && ratios[1] < 2.0),
            "{case}: pixels show {:.2} to {:.2} times their light",
            ratios[0],
            ratios[1]
        );
        let [shown, expected] = sums.map(|sum| sum / 289.0);
        let off = (shown / expected - 1.0).abs();
        assert!(
            off < 0.02,
            "{case}: the reflection shows {shown:.4} against {expected:.4}, {off:.3} off"
        );
    }
}

/// Path-traced light is even where a normal map turns the normal from the view.
///
/// A white floor's normal map tilts its normal 64 degrees away from the view. The floor is seen
/// from above at 45 degrees under a sky of one color. Every pixel expects the same light, and no
/// traced pixel is 3 times their median (1.7 here). Picking the diffuse lobe by the reflectance
/// toward the view, nearly 1 there, would fail. It takes the lobe once in thousands of paths and
/// weighs it thousands of times, so specks show on a floor whose median is nearly black.
fn path_traced_light_is_even_where_a_normal_map_turns_from_the_view() {
    const SIZE: u32 = 32;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [0.5; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    // A Y of 242/255 as a normal map holds it, about 0.9. It tilts toward the square's +Y, the
    // world's -Z.
    let pixels = [[128, 242, 255, 255]; 16];
    let texels = Texels::Map(Map::Normal);
    let added = (stores.textures).add("tilted", [4, 4], pixels.as_flattened(), texels);
    let white = Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 0.5),
        normal_texture: Some(Sampled::of(added.expect("a map"))),
        ..Material::default()
    };
    let white = stores.materials.add(&white);
    let square = model_square(&mut stores.meshes);
    let floor = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
    // From +Z, down at 45 degrees, orthographic, so every point is seen at one angle.
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 10.0, 10.0),
        rotation: Quat::from_rotation_x(-FRAC_PI_4),
        projection: Projection::Orthographic {
            height: 4.0,
            near: 1.0,
            far: 30.0,
        },
    };
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let frame = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 64);
    let mut lights: Vec<f32> = (frame.as_chunks::<4>().0.iter())
        .map(|&[r, g, b, _]| luminance(Vec3::new(decoded(r), decoded(g), decoded(b))))
        .collect();
    lights.sort_by(f32::total_cmp);
    let median = lights[lights.len() / 2];
    let brightest = lights[lights.len() - 1];
    assert!(
        median > 0.01 && brightest < 3.0 * median,
        "the floor's brightest pixel is {brightest}, its median {median}"
    );
}

/// Draws of [`model_square`] facing up: of `floor`, 40 across at the origin, and of `over`, 2
/// across and 1 above it, over the left half of a 64-pixel view [`looking_down`] from 3 up, 4
/// across. [`over_and_beside`] reads it.
fn square_over_a_floor(stores: &mut Stores, floor: &Material, over: &Material) -> Draws {
    let square = model_square(&mut stores.meshes);
    let [floor, over] = [floor, over].map(|material| {
        let material = stores.materials.add(material);
        MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
    });
    let mut draws = Draws::default();
    draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
    draws.push_draw(facing_up(2.0, Vec3::new(-1.0, 1.0, 0.0)), &over, 0);
    draws
}

/// The linear means of `frame`, as [`square_over_a_floor`] lays it out, over the square and
/// beside it.
fn over_and_beside(frame: &[u8]) -> [Vec3; 2] {
    [[16, 32], [48, 32]].map(|center| linear_mean(frame, 64, center, 8))
}

/// A pane of glass, smooth and thin, of color C and transmission 0.8, seen straight down over an
/// unlit floor, under no sky or lights. Through it, the floor shows times what the pane's diffuse
/// passes, 0.8 (1 - F) C, F Schlick's 0.04 head-on, as KHR_materials_transmission's thin walls
/// pass light. Within 2% each channel. Opaque, the pane shows black; a path through it that stopped
/// showing unlit colors would too.
fn path_traced_glass_passes_its_share_of_whats_behind() {
    const SIZE: u32 = 64;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores::default();
    const FLOOR: f32 = 0.8;
    let tint = Vec3::new(0.9, 0.8, 0.7);
    let floor = Material {
        base_color: Vec4::new(FLOOR, FLOOR, FLOOR, 1.0),
        unlit: true,
        ..Material::default()
    };
    let pane = Material {
        base_color: tint.extend(1.0),
        workflow: metallic(0.0, 0.0),
        transmission: 0.8,
        ..Material::default()
    };
    let draws = square_over_a_floor(&mut stores, &floor, &pane);
    let viewpoint = looking_down(Vec3::new(0.0, 3.0, 0.0), 4.0, 10.0);
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let frame = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 64);
    let [through, beside] = over_and_beside(&frame);
    let expected = 0.8 * 0.96 * tint * FLOOR;
    let off = (through / expected - 1.0).abs().max_element();
    assert!(
        off < 0.02,
        "through the pane, {through} against {expected}: {off:.3} off"
    );
    assert!(
        (beside - FLOOR).abs().max_element() < 0.01,
        "beside it, {beside}"
    );
}

/// A white diffuse floor under the sun, 10 degrees from straight down, with no sky, and a pane of
/// glass of color C that passes all its diffuse light, double-sided, 2 above it, seen straight
/// down. Under the pane, where the sun comes through it, the floor shows the open floor's light
/// times what the pane passes on each crossing, (1 - F) C, F Schlick's at the sun's cosine and then
/// the view's. Within 3% each channel: what the pane reflects between them adds under 1%. Shadow
/// rays that the pane stops leave the floor under it black, and an opaque pane shows its own color.
/// The pane is drawn twice in one place, and passes light once: an exact copy is traced once.
fn path_traced_sunlight_passes_through_glass() {
    const SIZE: u32 = 64;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let tint = Vec3::new(0.9, 0.8, 0.7);
    let materials = [
        // Diffuse alone: a specular color of 0 reflects nothing.
        Material {
            base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
            workflow: Workflow::SpecularGlossiness {
                specular: Vec3::ZERO,
                glossiness: 0.0,
            },
            ..Material::default()
        },
        Material {
            base_color: tint.extend(1.0),
            workflow: metallic(0.0, 0.0),
            double_sided: true,
            transmission: 1.0,
            ..Material::default()
        },
    ];
    let [floor, pane] = materials.map(|material| {
        let material = stores.materials.add(&material);
        MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
    });
    let mut draws = Draws::default();
    draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 0);
    // From x -1.8 to 0.6; the sun's light through it falls 0.35 further along +X.
    for _ in 0..2 {
        draws.push_draw(facing_up(2.4, Vec3::new(-0.6, 2.0, 0.0)), &pane, 0);
    }
    let cosine = math::libm::cosf(math::to_radians(10.0));
    let sine = math::libm::sinf(math::to_radians(10.0));
    stores.lights = vec![RenderLight {
        color: Vec3::splat(4.0),
        ..sun(Vec3::new(sine, -cosine, 0.0), None)
    }];
    // 6 units across, about 10.7 pixels a unit.
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 6.0, 10.0);
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let frame = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 64);
    // Under the pane, x -0.9 to 0, where both the sun and the view come through it; and the open
    // floor, x 1.7 to 2.6.
    let [under, open] = [[27, 32], [55, 32]].map(|center| linear_mean(&frame, SIZE, center, 5));
    let schlick = |cosine: f32| 0.04 + 0.96 * math::libm::powf(1.0 - cosine, 5.0);
    let passed = (1.0 - schlick(cosine)) * (1.0 - schlick(1.0)) * tint * tint;
    let off = (under / open / passed - 1.0).abs().max_element();
    assert!(
        off < 0.03,
        "under the pane, {under} against {open} open: {:.3} passed, not {passed}, {off:.3} off",
        under / open
    );
}

/// An unlit square blending at alpha 0.5 over an unlit floor, seen straight down: traced, it shows
/// what the raster blends, half its color and half the floor's, within 2% each channel, as paths
/// pass a blended surface with the chance its alpha leaves. Without blended models traced, it
/// shows the floor.
fn path_traced_blends_cover_as_their_alpha() {
    const SIZE: u32 = 64;
    let Some(mut renderer) = tracing_renderer(SIZE, SIZE) else {
        return;
    };
    let mut stores = Stores::default();
    let floor = Material {
        base_color: Vec4::new(0.2, 0.5, 0.9, 1.0),
        unlit: true,
        ..Material::default()
    };
    let blended = Material {
        base_color: Vec4::new(0.9, 0.5, 0.2, 0.5),
        alpha: AlphaMode::Blend,
        unlit: true,
        ..Material::default()
    };
    let draws = square_over_a_floor(&mut stores, &floor, &blended);
    let viewpoint = looking_down(Vec3::new(0.0, 3.0, 0.0), 4.0, 10.0);
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let raster = frame_pixels(&mut renderer);
    let traced = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 64);
    let [raster, traced] = [&raster, &traced].map(|frame| over_and_beside(frame)[0]);
    let half = Vec3::new(0.55, 0.5, 0.55);
    assert!(
        (raster - half).abs().max_element() < 0.02,
        "the raster blends {raster}"
    );
    let off = (traced / raster - 1.0).abs().max_element();
    assert!(
        off < 0.02,
        "traced, {traced} against the raster's {raster}: {off:.3} off"
    );
}

/// Paths walked through the renderer's hierarchies find what ray queries find.
///
/// A ball, a mirrored ball, a masked fence, a pane of glass and a blended square stand over a
/// floor, under a sun and a sky, seen with perspective. Traced both ways, a pixel's paths turn by
/// the same numbers, and shadow rays pass the pane and the square alike. So the two frames differ
/// only where a ray meets a triangle's edge, which each way rounds its own way: in fewer than 2
/// pixels in 100. The walk runs on any GPU, and the comparison where there are ray queries.
fn walked_paths_find_what_ray_queries_find() {
    const SIZE: u32 = 96;
    const BARS: u32 = 8;
    let frame = |walked: bool| {
        WALKED.store(walked, Ordering::Relaxed);
        let renderer = tracing_renderer(SIZE, SIZE);
        WALKED.store(false, Ordering::Relaxed);
        let mut renderer = renderer?;
        let mut stores = Stores::default();
        let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [0.5; 3]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        stores.lights = vec![RenderLight {
            color: Vec3::splat(3.0),
            ..sun(Vec3::new(-0.4, -1.0, -0.3).normalize(), None)
        }];
        let gray = stores.materials.add(&Material::default());
        let texels: Vec<u8> = (0..2 * BARS)
            .flat_map(|x| [0, 0, 0, if x % 2 == 0 { 255 } else { 0 }])
            .collect();
        let bars =
            (stores.textures).add("bars", [2 * BARS, 1], &texels, Texels::Color(Mipmaps::None));
        let fence = stores.materials.add(&Material {
            base_color_texture: Sampled {
                texture: bars.expect("a texture"),
                nearest: true,
                wrap: Wrap::Clamp,
            },
            alpha: AlphaMode::Mask { cutoff: 0.5 },
            double_sided: true,
            ..Material::default()
        });
        let pane = stores.materials.add(&Material {
            base_color: Vec4::new(0.9, 0.8, 0.7, 1.0),
            workflow: metallic(0.0, 0.0),
            double_sided: true,
            transmission: 0.9,
            ..Material::default()
        });
        let blended = stores.materials.add(&Material {
            base_color: Vec4::new(0.9, 0.3, 0.2, 0.5),
            alpha: AlphaMode::Blend,
            double_sided: true,
            ..Material::default()
        });
        let square = model_square(&mut stores.meshes);
        let ball = sphere(&mut stores.meshes, 1.0, 24, 48);
        let (materials, shaders) = (&stores.materials, &mut stores.shaders);
        let floor = MeshDraw::with_material(square, gray, materials, shaders);
        let fence = MeshDraw::with_material(square, fence, materials, shaders);
        let pane = MeshDraw::with_material(square, pane, materials, shaders);
        let blended = MeshDraw::with_material(square, blended, materials, shaders);
        let ball = MeshDraw::with_material(ball, gray, materials, shaders);
        let mut draws = Draws::default();
        let down = Mat4::from_translation(Vec3::new(0.0, -1.0, 0.0));
        draws.push_draw(
            down * Mat4::from_rotation_x(-FRAC_PI_2) * Mat4::from_scale(Vec3::splat(12.0)),
            &floor,
            0,
        );
        draws.push_draw(Mat4::from_translation(Vec3::new(-1.3, 0.0, 0.0)), &ball, 1);
        // Mirrored, so its triangles wind the other way in the world.
        let mirrored = Mat4::from_scale(Vec3::new(-1.0, 1.2, 0.8));
        draws.push_draw(
            Mat4::from_translation(Vec3::new(1.3, 0.2, -0.5)) * mirrored,
            &ball,
            2,
        );
        let turned = Mat4::from_rotation_y(0.5) * Mat4::from_scale(Vec3::splat(2.0));
        draws.push_draw(
            Mat4::from_translation(Vec3::new(0.0, 0.0, 1.5)) * turned,
            &fence,
            3,
        );
        // Behind the balls, their light and shadows on the floor in view.
        draws.push_draw(facing_up(2.4, Vec3::new(1.5, 0.3, -2.6)), &pane, 4);
        draws.push_draw(facing_up(2.4, Vec3::new(-1.5, 0.0, -2.6)), &blended, 5);
        let viewpoint = Viewpoint {
            position: DVec3::new(0.0, 2.0, 6.0),
            rotation: Quat::from_rotation_x(-0.3),
            projection: Projection::Perspective {
                fov: 0.8,
                near: 0.1,
            },
        };
        let viewport = filling([SIZE, SIZE]);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let frame = traced(&mut renderer, &mut stores, viewport, viewpoint, &draws, 16);
        Some(frame)
    };
    let walked = frame(true).expect("any GPU walks hierarchies");
    // The sun lights the floor, and the balls and the fence shade it.
    let lit = (walked.chunks(4)).filter(|pixel| pixel[1] > 128).count();
    let shaded = (walked.chunks(4)).filter(|pixel| pixel[1] < 64).count();
    let pixels = (SIZE * SIZE) as usize;
    assert!(
        lit * 10 > pixels && shaded * 20 > pixels,
        "{lit} of {pixels} pixels are lit, and {shaded} shaded"
    );
    let Some(queried) = frame(false) else {
        return;
    };
    let differing = (queried.chunks(4).zip(walked.chunks(4)))
        .filter(|(queried, walked)| {
            let levels = queried.iter().zip(*walked);
            levels.into_iter().any(|(a, b)| a.abs_diff(*b) > 4)
        })
        .count();
    assert!(
        differing * 50 < pixels,
        "{differing} of {pixels} pixels differ by more than 4 levels"
    );
}

/// A view showing paths traced shows black if its renderer traces nothing.
///
/// It warns `renderer.no_tracing` once at any number of frames asking, and says no path was
/// traced.
fn a_renderer_tracing_nothing_shows_black(log: &Path) {
    const SIZE: u32 = 8;
    let settings = Settings {
        tracing: Tracing::Off,
        ..settings(None)
    };
    let mut renderer =
        Renderer::headless_on(&harness::instance(), &settings, SIZE, SIZE).expect("a renderer");
    let mut stores = Stores::default();
    let draws = Draws::default();
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Viewpoint::default();
    let warned = || logged(log, codes::RENDERER_NO_TRACING);
    let before = warned();
    for _ in 0..3 {
        let data = RenderData {
            view_mode: Some(ViewMode::PathTraced {
                samples: 4,
                bounces: TRACED_BOUNCES,
            }),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    assert_eq!(renderer.path_traced(), None);
    let frame = frame_pixels(&mut renderer);
    assert!(
        frame.chunks(4).all(|pixel| pixel == [0, 0, 0, 255]),
        "the view isn't black"
    );
    assert_eq!(warned() - before, 1, "warned once");
}

/// The ambient occlusion tests' scene.
///
/// It holds a floor, walls, spheres ([`BALL`] the large one), a masked panel and a skinned strip.
/// The strip is posed a unit along -Z from where it was bound. A view beside a visibility buffer
/// draws the back wall, which uses a game's shader, and the strip otherwise.
struct OcclusionScene {
    draws: Draws,
    viewpoint: Viewpoint,
    ball: Vec3,
    contact: Vec3,
    corner: Vec3,
    by_back_wall: Vec3,
    open: Vec3,
    back_wall: Vec3,
    hole: Vec3,
    strip: Vec3,
    unposed: Vec3,
}

/// The ID of [`occlusion_scene`]'s large sphere.
const BALL: u64 = 7;

fn occlusion_scene(stores: &mut Stores) -> OcclusionScene {
    let plain = square(&mut stores.meshes);
    let flat = flat_shader(&mut stores.shaders);
    let model = model_square(&mut stores.meshes);
    let ball = sphere(&mut stores.meshes, 1.0, 24, 48);
    // Opaque except its middle half each way.
    let holed: Vec<[u8; 4]> = (0..16)
        .map(|i: u32| {
            let inside = |at: u32| (1..3).contains(&at);
            let alpha = if inside(i % 4) && inside(i / 4) {
                0
            } else {
                255
            };
            [255, 255, 255, alpha]
        })
        .collect();
    let holed = (stores.textures).add(
        "holed",
        [4, 4],
        holed.as_flattened(),
        Texels::Color(Mipmaps::None),
    );
    let holed = Sampled::of(holed.expect("a texture"));
    // A strip from y = -1 to 1 and x = -0.25 to 0.25, bound to joint 0.
    let mut vertices = Vec::new();
    for y in [-1.0, 1.0] {
        for x in [-0.25, 0.25] {
            vertices.push(ModelVertex {
                position: Vec3::new(x, y, 0.0),
                uv: Vec2::ZERO,
                color: Vec4::ONE,
                normal: Vec3::Z,
                tangent: Vec4::X,
            });
        }
    }
    let skin = vec![SkinVertex::new([0, 0, 0, 0], [1.0, 0.0, 0.0, 0.0]); 4];
    let reach = [Vec3::splat(-1.5), Vec3::splat(1.5)];
    let indices = vec![0, 1, 3, 3, 2, 0];
    let strip = ModelMesh::pack_skinned("strip", &vertices, indices, Vec::new(), skin, reach);
    let strip = (stores.meshes).add_model("strip", &strip.expect("a mesh"));
    let strip = strip.expect("a mesh");
    let add = |materials: &mut Materials, material: Material| materials.add(&material);
    let gray = |color: f32, roughness: f32| Material {
        base_color: Vec4::new(color, color, color, 1.0),
        workflow: metallic(0.0, roughness),
        ..Material::default()
    };
    let floor = add(&mut stores.materials, gray(0.8, 1.0));
    let walls = add(&mut stores.materials, gray(0.7, 1.0));
    let round = add(&mut stores.materials, gray(0.8, 0.5));
    let panel = Material {
        base_color_texture: holed,
        alpha: AlphaMode::Mask { cutoff: 0.5 },
        ..gray(0.6, 1.0)
    };
    let panel = add(&mut stores.materials, panel);
    let (materials, shaders) = (&stores.materials, &mut stores.shaders);
    let floor = MeshDraw::with_material(model, floor, materials, shaders);
    let wall = MeshDraw::with_material(model, walls, materials, shaders);
    let round = MeshDraw::with_material(ball, round, materials, shaders);
    let panel = MeshDraw::with_material(model, panel, materials, shaders);
    let standing = MeshDraw::with_material(strip, walls, materials, shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(6.0, Vec3::ZERO), &floor, 0);
    let placed = |scale: Vec3, rotation: Quat, at: Vec3| {
        Mat4::from_scale_rotation_translation(scale, rotation, at)
    };
    let left = Quat::from_rotation_y(FRAC_PI_2);
    let left = placed(Vec3::new(6.0, 4.0, 1.0), left, Vec3::new(-1.5, 2.0, 0.0));
    draws.push_draw(left, &wall, 0);
    let back = placed(
        Vec3::new(6.0, 4.0, 1.0),
        Quat::IDENTITY,
        Vec3::new(0.0, 2.0, -1.0),
    );
    draws.push(plain, flat, back, Vec4::new(0.35, 0.4, 0.5, 1.0));
    let ball = Vec3::new(0.3, 0.5, 0.0);
    for (radius, at, id) in [(0.5, ball, BALL), (0.3, Vec3::new(-1.15, 0.3, 0.5), 0)] {
        draws.push_draw(placed(Vec3::splat(radius), Quat::IDENTITY, at), &round, id);
    }
    let hole = Vec3::new(-0.7, 0.3, 1.6);
    draws.push_draw(facing_up(0.8, hole), &panel, 0);
    // Bound standing at 0.8 along Z, and posed a unit along -Z from there.
    draws.push_draw(
        Mat4::from_translation(Vec3::new(2.2, 1.0, 0.8)),
        &standing,
        0,
    );
    draws.skin(strip, [Mat4::from_translation(Vec3::new(0.0, 0.0, -1.0))]);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 2.4, 3.4),
        rotation: Quat::from_rotation_x(-0.6),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    OcclusionScene {
        draws,
        viewpoint,
        ball,
        contact: Vec3::new(0.3, 0.0, 0.4),
        corner: Vec3::new(-1.35, 0.0, -0.85),
        by_back_wall: Vec3::new(1.6, 0.0, -0.85),
        open: Vec3::new(1.8, 0.0, 1.2),
        back_wall: Vec3::new(0.5, 1.6, -1.0),
        hole,
        strip: Vec3::new(2.2, 0.0, -0.05),
        unposed: Vec3::new(2.2, 0.0, 0.95),
    }
}

/// The pixel of a view `size` pixels across and down that `viewpoint` sees `at` at.
fn pixel_of(viewpoint: Viewpoint, size: [u32; 2], at: Vec3) -> [u32; 2] {
    let [width, height] = size.map(|side| side as f32);
    let clip = viewpoint.view_projection(width / height) * at.extend(1.0);
    let ndc = Vec2::new(clip.x, clip.y) / clip.w;
    let pixel = (ndc + 1.0) / 2.0 * Vec2::new(width, height);
    [pixel.x as u32, pixel.y as u32]
}

/// Ambient occlusion darkens the sky's light near what hides it, in [`occlusion_scene`].
///
/// It darkens near the back wall's, the posed strip's and the panel's cut-out depths too, and
/// hardly darkens elsewhere. The back wall reads no occlusion. The frame is compared with its
/// reference, with and without TAA. Settled in a still view, each frame matches the one 8 before.
/// TAA's resolve asks that of a still pixel it keeps unclipped.
fn ambient_occlusion_darkens_the_skys_light_near_what_hides_it() {
    darkens_the_skys_light_near_what_hides_it(false, "ambient_occlusion");
}

/// [`ambient_occlusion_darkens_the_skys_light_near_what_hides_it`] at half the view's size,
/// upsampled by depth, against a reference of its own.
fn ambient_occlusion_at_half_size_darkens_the_skys_light_near_what_hides_it() {
    darkens_the_skys_light_near_what_hides_it(true, "ambient_occlusion_half");
}

fn darkens_the_skys_light_near_what_hides_it(half: bool, reference: &str) {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 128;
    let mut renderer = renderer_occluding(WIDTH, HEIGHT, half);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [64, 32], |_, _| [0.5; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let scene = occlusion_scene(&mut stores);
    let (viewpoint, draws) = (scene.viewpoint, &scene.draws);
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
    // Renders past the frame the meshes became drawable in, because that frame drew them by their
    // indices.
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, draws));
    let without = frame_pixels(&mut renderer);
    let on = Some(AmbientOcclusion::default());
    let data = RenderData {
        ambient_occlusion: on,
        ..stores.data(viewport, viewpoint, draws)
    };
    render_without_ui(&mut renderer, data);
    let with = frame_pixels(&mut renderer);
    let shown = |frame: &[u8], at: Vec3| {
        let pixel = pixel_at(frame, WIDTH, pixel_of(viewpoint, [WIDTH, HEIGHT], at));
        i32::from(pixel[1])
    };
    for (name, at, least) in [
        ("where the floor meets the sphere", scene.contact, 12),
        ("in the corner of the walls", scene.corner, 20),
        (
            "where the floor meets the back wall",
            scene.by_back_wall,
            12,
        ),
        ("through the panel's hole", scene.hole, 12),
        ("where the floor meets the strip", scene.strip, 12),
    ] {
        let (lit, darkened) = (shown(&without, at), shown(&with, at));
        assert!(
            darkened <= lit - least,
            "{name}, {darkened} with ambient occlusion, not {least} darker than {lit} without"
        );
    }
    for (name, at) in [
        ("out in the open", scene.open),
        ("where the strip was bound", scene.unposed),
    ] {
        let (lit, darkened) = (shown(&without, at), shown(&with, at));
        assert!(
            (lit - darkened).abs() <= 6,
            "{name}, {darkened} with ambient occlusion, not near {lit} without"
        );
    }
    let wall = |frame: &[u8]| {
        let pixel = pixel_of(viewpoint, [WIDTH, HEIGHT], scene.back_wall);
        pixel_at(frame, WIDTH, pixel)
    };
    assert_eq!(
        wall(&with),
        wall(&without),
        "the back wall reads no occlusion"
    );
    compare(reference, WIDTH, HEIGHT, &with);
    let frame = |renderer: &mut Renderer, stores: &mut Stores, antialiasing| {
        let data = RenderData {
            ambient_occlusion: on,
            antialiasing,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(renderer, data);
    };
    // Settled, the frame 8 on draws the same frame again. Noise off an 8-frame cycle, or an
    // unsettled history, wouldn't.
    for _ in 0..128 {
        frame(&mut renderer, &mut stores, Antialiasing::None);
    }
    let first = frame_pixels(&mut renderer);
    for _ in 0..8 {
        frame(&mut renderer, &mut stores, Antialiasing::None);
    }
    let again = frame_pixels(&mut renderer);
    let changed = (first.as_chunks::<4>().0.iter())
        .zip(again.as_chunks::<4>().0)
        .filter(|(a, b)| a != b)
        .count();
    assert_eq!(changed, 0, "pixels differ 8 frames on in a still view");
    for _ in 0..16 {
        frame(&mut renderer, &mut stores, Antialiasing::Taa);
    }
    check(renderer, reference, WIDTH, HEIGHT);
}

/// Ambient occlusion darkens what comes into view in the second pass.
///
/// [`occlusion_scene`] is seen first looking up, so culling finds most of it outside the view. Then
/// it's seen like the other tests see it. That frame draws what came into view in the second pass,
/// depth too, and darkens where the floor meets the large sphere. A pick of the sphere in that
/// frame finds it.
fn ambient_occlusion_darkens_what_comes_into_view_in_the_second_pass() {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 128;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [64, 32], |_, _| [0.5; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    stores.ambient_occlusion = Some(AmbientOcclusion::default());
    let scene = occlusion_scene(&mut stores);
    let (viewpoint, draws) = (scene.viewpoint, &scene.draws);
    let viewport = filling([WIDTH, HEIGHT]);
    let up = Viewpoint {
        rotation: Quat::from_rotation_x(1.2),
        ..viewpoint
    };
    settle(&mut renderer, &mut stores, viewport, up, draws);
    drawn_again(&mut renderer, &mut stores, viewport, up, draws);
    let size = [WIDTH, HEIGHT];
    let pick = PixelPick {
        tag: 1,
        pixel: pixel_of(viewpoint, size, scene.ball),
    };
    let data = RenderData {
        picks: &[pick],
        ..stores.data(viewport, viewpoint, draws)
    };
    render_without_ui(&mut renderer, data);
    let entered = frame_pixels(&mut renderer);
    // The pick is answered as the frame two after it begins.
    drawn_again(&mut renderer, &mut stores, viewport, viewpoint, draws);
    assert_eq!(renderer.picked(), [(1, BALL)], "the pick of the sphere");
    stores.ambient_occlusion = None;
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, draws));
    let lit = frame_pixels(&mut renderer);
    let shown = |frame: &[u8]| pixel_at(frame, WIDTH, pixel_of(viewpoint, size, scene.contact))[1];
    let (lit, darkened) = (i32::from(shown(&lit)), i32::from(shown(&entered)));
    assert!(
        darkened <= lit - 12,
        "where the floor meets the sphere, {darkened} as it comes into view, not 12 darker than \
         {lit} without ambient occlusion"
    );
    shut_down(renderer);
}

/// Ambient occlusion averages its noise away in a still view of [`occlusion_scene`].
///
/// The occlusion's history averages each frame's noise, with TAA or without, instead of fixing
/// grain on the screen. Settled, a frame keeps at most 0.8 of the first frame's grain. At least
/// 0.4 of the first frame's grain is only its own. On an RTX 4090, without TAA and with:
///
/// - kept 0.68 and 0.61, left 0.56 and 0.61;
/// - with a fixed noise, kept 1 and 0.69, left 0 and 0.63.
fn ambient_occlusion_averages_its_noise_away() {
    const WIDTH: u32 = 768;
    const HEIGHT: u32 = 512;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [64, 32], |_, _| [0.5; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let scene = occlusion_scene(&mut stores);
    let (viewpoint, draws) = (scene.viewpoint, &scene.draws);
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
    let on = Some(AmbientOcclusion::default());
    // Returns the last of `frames` frames. The first frame resolves nothing when antialiasing
    // changes.
    let mut render = |ambient_occlusion, antialiasing, frames| {
        for _ in 0..frames {
            let data = RenderData {
                ambient_occlusion,
                antialiasing,
                ..stores.data(viewport, viewpoint, draws)
            };
            render_without_ui(&mut renderer, data);
        }
        frame_pixels(&mut renderer)
    };
    let lit = render(None, Antialiasing::None, 2);
    // The first frame since frames without ambient occlusion, so its history holds nothing.
    let still = render(on, Antialiasing::None, 1);
    let settled = render(on, Antialiasing::None, 64);
    // Enough frames for the resolve to settle on the offsets' mean. 400 frames settle no further.
    let antialiased = render(on, Antialiasing::Taa, 128);
    let [width, height] = [WIDTH as usize, HEIGHT as usize];
    let greens = |frame: &[u8]| -> Vec<f64> {
        (frame.as_chunks::<4>().0.iter())
            .map(|pixel| f64::from(pixel[1]))
            .collect()
    };
    // A summed-area table, past a row and a column of 0s.
    let summed = |values: &[f64]| {
        let row = width + 1;
        let mut sums = vec![0.0; row * (height + 1)];
        for y in 0..height {
            for x in 0..width {
                sums[(y + 1) * row + x + 1] =
                    values[y * width + x] + sums[(y + 1) * row + x] + sums[y * row + x + 1]
                        - sums[y * row + x];
            }
        }
        sums
    };
    // The mean of what `sums` sums over the pixels `reach` or less from `[x, y]` each way.
    let mean = |sums: &[f64], [x, y]: [usize; 2], reach: usize| {
        let row = width + 1;
        let [left, top, right, bottom] = [x - reach, y - reach, x + reach + 1, y + reach + 1];
        let side = (2 * reach + 1) as f64;
        (sums[bottom * row + right] - sums[bottom * row + left] - sums[top * row + right]
            + sums[top * row + left])
            / (side * side)
    };
    // Grain is the 3 by 3 mean less the 9 by 9's. The small box averages away rounding to a byte.
    // Both boxes follow the occlusion's falloff.
    const NEAR: usize = 1;
    const FAR: usize = 4;
    let lit = greens(&lit);
    let open = pixel_of(viewpoint, [WIDTH, HEIGHT], scene.open).map(|side| side as usize);
    let floor = lit[open[1] * width + open[0]];
    let off_floor: Vec<f64> = (lit.iter())
        .map(|&green| f64::from(u8::from((green - floor).abs() > 1.0)))
        .collect();
    let off_floor = summed(&off_floor);
    let (still, settled, antialiased) = (greens(&still), greens(&settled), greens(&antialiased));
    // Darkened floor pixels whose 9 by 9, widened by 2, is all floor. The widening is there
    // because the resolve blends in what's beside an edge.
    let margin = FAR + 2;
    let darkened: Vec<[usize; 2]> = (margin..height - margin)
        .flat_map(|y| (margin..width - margin).map(move |x| [x, y]))
        .filter(|&[x, y]| {
            mean(&off_floor, [x, y], margin) == 0.0 && still[y * width + x] <= floor - 6.0
        })
        .collect();
    assert!(
        darkened.len() >= 200,
        "{} of the floor's pixels darkened, too few to measure",
        darkened.len()
    );
    let grain = |frame: &[f64]| {
        let sums = summed(frame);
        let off = |&at: &[usize; 2]| (mean(&sums, at, NEAR) - mean(&sums, at, FAR)).abs();
        darkened.iter().map(off).sum::<f64>() / darkened.len() as f64
    };
    let darkness = |frame: &[f64]| {
        let by = |&[x, y]: &[usize; 2]| lit[y * width + x] - frame[y * width + x];
        darkened.iter().map(by).sum::<f64>() / darkened.len() as f64
    };
    let (still_grain, still_darkness) = (grain(&still), darkness(&still));
    for (name, settled) in [
        ("without antialiasing", &settled),
        ("antialiased", &antialiased),
    ] {
        let kept = grain(settled);
        let apart: Vec<f64> = still.iter().zip(settled).map(|(a, b)| a - b).collect();
        let left = grain(&apart);
        assert!(
            kept <= 0.8 * still_grain,
            "{name}, settled, the floor's grain is {kept:.3}, not 0.8 of the first frame's \
             {still_grain:.3}: the noise stays from frame to frame"
        );
        assert!(
            left >= 0.4 * still_grain,
            "{name}, {left:.3} of the first frame's grain of {still_grain:.3} is its alone, not \
             0.4 of it: the settled frame shares its noise"
        );
        let darkened = darkness(settled);
        assert!(
            (darkened - still_darkness).abs() <= 0.1 * still_darkness,
            "{name}, the floor darkened by {darkened:.2} settled, not near {still_darkness:.2} in \
             the first frame"
        );
    }
    shut_down(renderer);
}

/// Ambient occlusion leaves no trail behind what moves.
///
/// [`floor_and_ball`]'s sphere rolls 1 and 3 pixels a frame, and is compared with it settled where
/// it ends. At most 400 floor pixels behind it differ by over 2 levels. That holds because each
/// frame's own range round each pixel bounds the history. On an RTX 4090:
///
/// - unbounded, 1,843 and 2,791;
/// - bounded, 265 and 289;
/// - ahead, where the occlusion comes a few frames late, 448 and 546, by at most 8 levels.
fn ambient_occlusion_leaves_no_trail_behind_what_moves() {
    const WIDTH: u32 = 384;
    const HEIGHT: u32 = 256;
    const SIZE: [u32; 2] = [WIDTH, HEIGHT];
    const FRAMES: usize = 48;
    let [width, height] = [WIDTH as usize, HEIGHT as usize];
    let unit = HEIGHT as f32 / (2.0 * FLOOR_ABOVE * math::libm::tanf(FLOOR_FOV / 2.0));
    let viewpoint = floor_seen(0, 1, SIZE);
    // Where the sphere is at `frame`, rolling `speed` pixels a frame to the view's middle at
    // `FRAMES`.
    let at = |speed: f32, frame: usize| {
        let x = (frame as f32 - FRAMES as f32) * speed / unit;
        Vec3::new(x, FLOOR_BALL, 0.0)
    };
    // The last of frames `first` to `last`, the sphere stopping where it ends up.
    let run = |speed: f32, first: usize, last: usize| {
        let mut renderer = renderer(WIDTH, HEIGHT);
        let mut stores = Stores {
            ambient_occlusion: Some(AmbientOcclusion::default()),
            ..Stores::default()
        };
        let (floor, round) = floor_and_ball(&mut stores);
        let draws = |frame: usize| floor_with_balls(&floor, &round, [at(speed, frame.min(FRAMES))]);
        let viewport = filling(SIZE);
        settle(
            &mut renderer,
            &mut stores,
            viewport,
            viewpoint,
            &draws(first),
        );
        for frame in first..=last {
            let drawn = draws(frame);
            render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &drawn));
        }
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        (pixels.as_chunks::<4>().0.iter())
            .map(|pixel| f64::from(pixel[1]))
            .collect::<Vec<f64>>()
    };
    // The sphere resting where it ends up, alike at either speed.
    let rested = run(1.0, FRAMES, FRAMES + 64);
    for speed in [1.0, 3.0] {
        let rolled = run(speed, 0, FRAMES);
        // Counts floor pixels behind the sphere, 4 or more off it, that differ by more than 2
        // levels.
        let ball = floor_balls_shown(viewpoint, SIZE, [at(speed, FRAMES)].into_iter(), 4);
        let behind = (0..height)
            .flat_map(|y| (0..width / 2).map(move |x| y * width + x))
            .filter(|&at| !ball[at] && (rolled[at] - rested[at]).abs() > 2.0)
            .count();
        assert!(
            behind <= 400,
            "rolling {speed} pixels a frame, {behind} of the floor's pixels behind the sphere \
             differ by more than 2 levels from where it rests, not at most 400: its occlusion \
             leaves a trail"
        );
    }
}

/// How high above [`occlusion_floor`] the view looks straight down at it, and its field of view.
const FLOOR_ABOVE: f32 = 3.0;
const FLOOR_FOV: f32 = PI / 3.0;
/// The radius of [`occlusion_floor`]'s spheres, and how far apart they stand.
const FLOOR_BALL: f32 = 0.25;
const FLOOR_BALLS_APART: f32 = 0.8;

/// What draws a floor of gray 0.8 and a sphere of it, sized by [`FLOOR_BALL`].
///
/// It also sets a sky of 0.5 every way in the stores.
fn floor_and_ball(stores: &mut Stores) -> (MeshDraw, MeshDraw) {
    let sky = sky_texture(&mut stores.textures, [64, 32], |_, _| [0.5; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let model = model_square(&mut stores.meshes);
    let ball = sphere(&mut stores.meshes, 1.0, 24, 48);
    let gray = Material {
        base_color: Vec4::new(0.8, 0.8, 0.8, 1.0),
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let gray = stores.materials.add(&gray);
    let (materials, shaders) = (&stores.materials, &mut stores.shaders);
    let floor = MeshDraw::with_material(model, gray, materials, shaders);
    let round = MeshDraw::with_material(ball, gray, materials, shaders);
    (floor, round)
}

/// Draws [`floor_and_ball`]'s floor, `floor`, and its sphere, `round`, standing on it centered at
/// each of `at`.
fn floor_with_balls(
    floor: &MeshDraw,
    round: &MeshDraw,
    at: impl IntoIterator<Item = Vec3>,
) -> Draws {
    let mut draws = Draws::default();
    draws.push_draw(facing_up(40.0, Vec3::ZERO), floor, 0);
    for at in at {
        let scale = Vec3::splat(FLOOR_BALL);
        let placed = Mat4::from_scale_rotation_translation(scale, Quat::IDENTITY, at);
        draws.push_draw(placed, round, 0);
    }
    draws
}

/// Where [`occlusion_floor`]'s spheres' centers are.
fn floor_balls() -> impl Iterator<Item = Vec3> + Clone {
    (-8..=8).flat_map(|x| {
        (-3..=3).map(move |z| {
            Vec3::new(x as f32, 0.0, z as f32) * FLOOR_BALLS_APART + Vec3::Y * FLOOR_BALL
        })
    })
}

/// [`floor_and_ball`]'s floor, with its spheres in rows [`FLOOR_BALLS_APART`] apart.
fn occlusion_floor(stores: &mut Stores) -> Draws {
    let (floor, round) = floor_and_ball(stores);
    floor_with_balls(&floor, &round, floor_balls())
}

/// Where frame `frame` sees [`occlusion_floor`] from.
///
/// The view looks straight down from [`FLOOR_ABOVE`]. It pans along X so the floor moves a pixel
/// left every `over` frames in a view of `size`.
fn floor_seen(frame: usize, over: usize, size: [u32; 2]) -> Viewpoint {
    let unit = size[1] as f32 / (2.0 * FLOOR_ABOVE * math::libm::tanf(FLOOR_FOV / 2.0));
    Viewpoint {
        position: Vec3::new(frame as f32 / (over as f32 * unit), FLOOR_ABOVE, 0.0).as_dvec3(),
        rotation: Quat::from_rotation_x(-FRAC_PI_2),
        projection: Projection::Perspective {
            fov: FLOOR_FOV,
            near: 0.1,
        },
    }
}

/// Which pixels of a view show a sphere of [`FLOOR_BALL`] at one of `centers`, or come near one.
///
/// The view is `size` pixels, from `viewpoint`, a [`floor_seen`]. Pixels go row after row. A pixel
/// comes near a sphere within `margin` pixels.
fn floor_balls_shown(
    viewpoint: Viewpoint,
    size: [u32; 2],
    centers: impl Iterator<Item = Vec3>,
    margin: usize,
) -> Vec<bool> {
    let [width, height] = size.map(|side| side as f32);
    let tan = math::libm::tanf(FLOOR_FOV / 2.0);
    let mut shows = vec![false; (size[0] * size[1]) as usize];
    for center in centers {
        let to = center - viewpoint.position.as_vec3();
        // Only pixels between the corners of the sphere's bounding box, seen on the plane a unit
        // below the eye, and one more each way, can show it. Testing every pixel took 1.4 s a
        // call in a debug build.
        let r = FLOOR_BALL;
        assert!(-to.y > r, "the spheres are below the eye");
        let depths = [-to.y - r, -to.y + r];
        let pixels = |offset: f32, scale: f32, side: f32| {
            let corners = [offset - r, offset + r].map(|at| depths.map(|depth| at / depth));
            let seen = corners.as_flattened().iter().copied();
            let low = seen.clone().fold(f32::MAX, f32::min);
            let high = seen.fold(f32::MIN, f32::max);
            let pixel = |s: f32| (s / scale + 1.0) * side / 2.0 - 0.5;
            let first = (pixel(low).floor() - 1.0).max(0.0) as u32;
            let last = (pixel(high).ceil() + 1.0).clamp(0.0, side - 1.0) as u32;
            first..last + 1
        };
        for y in pixels(to.z, tan, height) {
            for x in pixels(to.x, tan * width / height, width) {
                let ndc = Vec2::new(
                    (x as f32 + 0.5) / width * 2.0 - 1.0,
                    (y as f32 + 0.5) / height * 2.0 - 1.0,
                );
                // The view looks down -Y with its up along -Z, so its pixels' rows run down along
                // +Z.
                let way = Vec3::new(ndc.x * tan * width / height, -1.0, ndc.y * tan).normalize();
                let along = to.dot(way);
                if (to - way * along).length_squared() <= r * r {
                    shows[(y * size[0] + x) as usize] = true;
                }
            }
        }
    }
    // Widened by `margin` each way, across and then down.
    let [width, height] = size.map(|side| side as usize);
    let near =
        |line: usize, length: usize| line.saturating_sub(margin)..(line + margin + 1).min(length);
    let across: Vec<bool> = (0..width * height)
        .map(|at| near(at % width, width).any(|x| shows[at - at % width + x]))
        .collect();
    (0..width * height)
        .map(|at| near(at / width, height).any(|y| across[y * width + at % width]))
        .collect()
}

/// Ambient occlusion holds to the world as the view pans over [`occlusion_floor`].
///
/// The view pans a pixel a frame and a pixel every 8 frames, with TAA and without. Between frames
/// 8 pixels apart, at the same TAA offset, darkened floor points change by at most 0.35 of a level
/// on average.
/// On an RTX 4090, noise fixed on the screen gave 1.11 and 1.07 without TAA, and 0.50 and 0.55
/// with. The history gave 0.24 and 0.27, and 0.21 and 0.24.
fn ambient_occlusion_holds_to_the_world_as_the_view_pans() {
    holds_to_the_world_as_the_view_pans(false);
}

/// [`ambient_occlusion_holds_to_the_world_as_the_view_pans`] at half the view's size.
///
/// At half size, the history moves by half its pixels a frame.
fn ambient_occlusion_at_half_size_holds_to_the_world_as_the_view_pans() {
    holds_to_the_world_as_the_view_pans(true);
}

fn holds_to_the_world_as_the_view_pans(half: bool) {
    const WIDTH: u32 = 384;
    const HEIGHT: u32 = 256;
    const SIZE: [u32; 2] = [WIDTH, HEIGHT];
    // The pixels a point moves between the frames compared.
    const MOVED: usize = 8;
    // The occlusion's reach, 54 pixels here: its default radius times XeGTAO's 1.457. XeGTAO
    // repeats the view's edge pixels past the edge. So points within reach of an edge change as
    // the view pans, by 4 to 10 levels on average.
    const REACH: usize = 56;
    let [width, height] = [WIDTH as usize, HEIGHT as usize];
    let greens = |frame: &[u8]| -> Vec<f64> {
        (frame.as_chunks::<4>().0.iter())
            .map(|pixel| f64::from(pixel[1]))
            .collect()
    };
    for antialiasing in [Antialiasing::None, Antialiasing::Taa] {
        for over in [1, 8] {
            let apart = MOVED * over;
            // Four pairs, a cycle of the offsets apart. They start at frame 96, so every history
            // has settled.
            let firsts = [96, 104, 112, 120];
            let compared: Vec<usize> = (firsts.iter())
                .flat_map(|&first| [first, first + apart])
                .collect();
            let mut renderer = renderer_occluding(WIDTH, HEIGHT, half);
            let mut stores = Stores::default();
            let draws = occlusion_floor(&mut stores);
            let viewport = filling(SIZE);
            settle(
                &mut renderer,
                &mut stores,
                viewport,
                floor_seen(0, over, SIZE),
                &draws,
            );
            let mut shown = std::collections::HashMap::new();
            for frame in 0..=firsts[3] + apart {
                let data = RenderData {
                    ambient_occlusion: Some(AmbientOcclusion::default()),
                    antialiasing,
                    ..stores.data(viewport, floor_seen(frame, over, SIZE), &draws)
                };
                render_without_ui(&mut renderer, data);
                if compared.contains(&frame) {
                    shown.insert(frame, greens(&frame_pixels(&mut renderer)));
                }
            }
            // Without ambient occlusion or antialiasing, which carry nothing from frame to frame.
            let mut lit = std::collections::HashMap::new();
            for &frame in &compared {
                let data = stores.data(viewport, floor_seen(frame, over, SIZE), &draws);
                render_without_ui(&mut renderer, data);
                lit.insert(frame, greens(&frame_pixels(&mut renderer)));
            }
            shut_down(renderer);
            let (mut points, mut changed, mut lit_changed) = (0usize, 0.0, 0usize);
            for &first in &firsts {
                // Points count when darkened, 6 pixels clear of the spheres' edges, and out of
                // reach of the view's edges in both frames. They must also have shown for 48
                // frames, entering from the right.
                let viewpoint = floor_seen(first, over, SIZE);
                let ball = floor_balls_shown(viewpoint, SIZE, floor_balls(), 6);
                let right = (width - REACH).min(width - 2 - 48 / over);
                let (lit_first, shown_first) = (&lit[&first], &shown[&first]);
                let (lit_then, shown_then) = (&lit[&(first + apart)], &shown[&(first + apart)]);
                for y in REACH..height - REACH {
                    for x in MOVED + REACH..right {
                        let at = y * width + x;
                        if shown_first[at] > lit_first[at] - 4.0 || ball[at] {
                            continue;
                        }
                        let then = at - MOVED;
                        points += 1;
                        changed += (shown_first[at] - shown_then[then]).abs();
                        lit_changed += usize::from(lit_first[at] != lit_then[then]);
                    }
                }
            }
            let case =
                format!("{antialiasing:?}, panning a pixel every {over} frames, half {half}");
            assert!(
                points >= 10_000,
                "{case}, {points} points darkened, too few"
            );
            assert_eq!(
                lit_changed, 0,
                "{case}, points change without ambient occlusion: the view doesn't pan by whole \
                 pixels"
            );
            let changed = changed / points as f64;
            assert!(
                changed <= 0.35,
                "{case}, the floor's darkened points change by {changed:.3} on average as the view \
                 pans 8 pixels, not at most 0.35: the occlusion's noise stays on the screen"
            );
        }
    }
}

/// Ambient occlusion darkens only the sky's light, never the lights'.
///
/// [`occlusion_scene`] under a black sky and a shadowing sun renders alike with ambient occlusion
/// and without. Its passes neither run nor take memory without a sky, under an orthographic
/// projection, or at strength 0. With a sky, under perspective, they do.
fn ambient_occlusion_leaves_the_lights_alone() {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 128;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [64, 32], |_, _| [0.0; 3]);
    let sky = SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    };
    stores.sky = Some(sky);
    stores.lights = vec![RenderLight {
        color: Vec3::splat(2.0),
        ..sun(Vec3::new(1.0, -2.0, -1.0), Some(20.0))
    }];
    let scene = occlusion_scene(&mut stores);
    let (viewpoint, draws) = (scene.viewpoint, &scene.draws);
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
    // Renders past the frame that prefilters the sky, because that frame's sun's buffer is the
    // graph's.
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, draws));
    let on = Some(AmbientOcclusion::default());
    // Renders a frame and returns what the graph's own images and buffers take.
    let frame = |renderer: &mut Renderer,
                 stores: &mut Stores,
                 ambient_occlusion: Option<AmbientOcclusion>,
                 sky: Option<SkyImage>,
                 viewpoint: Viewpoint| {
        let data = RenderData {
            ambient_occlusion,
            sky,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(renderer, data);
        renderer.transient_bytes()
    };
    let without = frame(&mut renderer, &mut stores, None, Some(sky), viewpoint);
    let lit = frame_pixels(&mut renderer);
    let above = looking_down(Vec3::new(0.0, 6.0, 0.0), 6.0, 10.0);
    let weak = Some(AmbientOcclusion {
        strength: 0.0,
        ..AmbientOcclusion::default()
    });
    for (name, ambient_occlusion, sky, viewpoint) in [
        ("without a sky", on, None, viewpoint),
        ("under an orthographic projection", on, Some(sky), above),
        ("of a strength of 0", weak, Some(sky), viewpoint),
    ] {
        let bytes = frame(
            &mut renderer,
            &mut stores,
            ambient_occlusion,
            sky,
            viewpoint,
        );
        assert_eq!(bytes, without, "ambient occlusion takes memory {name}");
    }
    let with = frame(&mut renderer, &mut stores, on, Some(sky), viewpoint);
    assert!(
        with > without,
        "ambient occlusion takes no memory, {with} bytes"
    );
    let occluded = frame_pixels(&mut renderer);
    let differ = (lit.iter().zip(&occluded)).filter(|(a, b)| a != b).count();
    assert_eq!(differ, 0, "ambient occlusion changes the lights' light");
    shut_down(renderer);
}

/// The reflection tests' scene.
///
/// Three metal floor strips, rough as `roughness` says and normal-mapped by `normals` if given, lie
/// under a red sphere, a green one and a blue panel. `mirrored` is the red sphere's middle in the
/// floor's mirror. `open` is a point whose mirror sees only sky.
struct ReflectionScene {
    draws: Draws,
    viewpoint: Viewpoint,
    mirrored: Vec3,
    open: Vec3,
}

fn reflection_scene(
    stores: &mut Stores,
    roughness: [f32; 3],
    normals: Option<Sampled>,
) -> ReflectionScene {
    let [width, height] = [128, 64];
    let sky = sky_texture(&mut stores.textures, [width, height], |_, y| {
        let up = 1.0 - 2.0 * (y as f32 + 0.5) / height as f32;
        if up > 0.0 {
            let pale = 1.0 - up;
            [0.25 + 0.45 * pale, 0.4 + 0.35 * pale, 0.9 - 0.05 * pale]
        } else {
            [0.12, 0.09, 0.06]
        }
    });
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let square = model_square(&mut stores.meshes);
    let ball = sphere(&mut stores.meshes, 0.5, 24, 48);
    let add = |materials: &mut Materials, color: Vec4, workflow| {
        materials.add(&Material {
            base_color: color,
            workflow,
            ..Material::default()
        })
    };
    let mut draws = Draws::default();
    let turned = Quat::from_rotation_x(-FRAC_PI_2);
    for (i, roughness) in (0..).zip(roughness) {
        let floor = stores.materials.add(&Material {
            base_color: Vec4::new(0.9, 0.9, 0.9, 1.0),
            workflow: metallic(1.0, roughness),
            normal_texture: normals,
            ..Material::default()
        });
        let floor = MeshDraw::with_material(square, floor, &stores.materials, &mut stores.shaders);
        let at = Vec3::new(-2.4 + 2.4 * i as f32, 0.0, -1.0);
        let strip = Mat4::from_scale_rotation_translation(Vec3::new(2.4, 8.0, 1.0), turned, at);
        draws.push_draw(strip, &floor, 0);
    }
    let shapes = [
        (Vec4::new(0.8, 0.1, 0.1, 1.0), Vec3::new(-2.4, 0.5, -1.0)),
        (Vec4::new(0.1, 0.7, 0.15, 1.0), Vec3::new(0.0, 0.5, -1.5)),
    ];
    for (color, at) in shapes {
        let material = add(&mut stores.materials, color, metallic(0.0, 0.4));
        let draw = MeshDraw::with_material(ball, material, &stores.materials, &mut stores.shaders);
        draws.push_draw(Mat4::from_translation(at), &draw, 0);
    }
    let blue = add(
        &mut stores.materials,
        Vec4::new(0.1, 0.2, 0.85, 1.0),
        metallic(0.0, 0.5),
    );
    let panel = MeshDraw::with_material(square, blue, &stores.materials, &mut stores.shaders);
    let standing = Mat4::from_scale_rotation_translation(
        Vec3::new(1.0, 1.6, 1.0),
        Quat::IDENTITY,
        Vec3::new(2.4, 0.8, -1.2),
    );
    draws.push_draw(standing, &panel, 0);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 1.2, 4.0),
        rotation: Quat::from_rotation_x(-0.2),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    ReflectionScene {
        draws,
        viewpoint,
        mirrored: Vec3::new(-2.4, -0.5, -1.0),
        open: Vec3::new(-1.6, 0.0, 1.5),
    }
}

/// Reflections mirror what the view shows in [`reflection_scene`], against its reference.
///
/// The first frame, with no colors kept, renders as without reflections. The next mirrors the red
/// sphere, and the sky where the mirror sees only sky. TAA and SMAA keep their blended colors, and
/// still mirror the sphere. They do so also after the camera moves past what SMAA's last frame
/// kept.
fn reflections_mirror_what_the_view_shows() {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 128;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let scene = reflection_scene(&mut stores, [0.05, 0.2, 0.4], None);
    let (viewpoint, draws) = (scene.viewpoint, &scene.draws);
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, draws));
    let without = frame_pixels(&mut renderer);
    let on = Some(Reflections::default());
    let reflecting = |renderer: &mut Renderer, stores: &mut Stores, antialiasing| {
        let data = RenderData {
            reflections: on,
            antialiasing,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(renderer, data);
        frame_pixels(renderer)
    };
    let first = reflecting(&mut renderer, &mut stores, Antialiasing::None);
    assert!(
        first == without,
        "a frame without colors kept to trace against renders as one without reflections"
    );
    let with = reflecting(&mut renderer, &mut stores, Antialiasing::None);
    let shown = |frame: &[u8], at: Vec3| {
        pixel_at(frame, WIDTH, pixel_of(viewpoint, [WIDTH, HEIGHT], at)).map(i32::from)
    };
    let [r, g, b, _] = shown(&with, scene.mirrored);
    assert!(
        r > g + 40 && r > b + 40,
        "the mirrored sphere shows [{r}, {g}, {b}], not red"
    );
    let [r, _, b, _] = shown(&without, scene.mirrored);
    assert!(
        b > r,
        "without reflections, the mirror shows [{r}, _, {b}], not the sky"
    );
    let (open, sky) = (shown(&with, scene.open), shown(&without, scene.open));
    let near = open.iter().zip(sky).all(|(a, b)| (a - b).abs() <= 2);
    assert!(
        near,
        "the sky's mirror shows {open:?} with reflections, not {sky:?}"
    );
    compare("reflections", WIDTH, HEIGHT, &with);
    for _ in 0..12 {
        reflecting(&mut renderer, &mut stores, Antialiasing::Taa);
    }
    let resolved = frame_pixels(&mut renderer);
    let [r, g, b, _] = shown(&resolved, scene.mirrored);
    assert!(
        r > g + 40 && r > b + 40,
        "antialiased, the mirrored sphere shows [{r}, {g}, {b}], not red"
    );
    let mut blended = Vec::new();
    for _ in 0..3 {
        blended = reflecting(&mut renderer, &mut stores, Antialiasing::Smaa);
    }
    let [r, g, b, _] = shown(&blended, scene.mirrored);
    assert!(
        r > g + 40 && r > b + 40,
        "antialiased by SMAA, the mirrored sphere shows [{r}, {g}, {b}], not red"
    );
    // The camera moved farther than the sphere is wide. What a ray finds comes from where that
    // point showed the frame before.
    let moved = Viewpoint {
        position: viewpoint.position + DVec3::new(0.6, 0.0, 0.0),
        ..viewpoint
    };
    let data = RenderData {
        reflections: on,
        ..stores.data(viewport, moved, draws)
    };
    render_without_ui(&mut renderer, data);
    let after = frame_pixels(&mut renderer);
    let pixel = pixel_of(moved, [WIDTH, HEIGHT], scene.mirrored);
    let [r, g, b, _] = pixel_at(&after, WIDTH, pixel).map(i32::from);
    assert!(
        r > g + 40 && r > b + 40,
        "the camera moved, the mirrored sphere shows [{r}, {g}, {b}], not red"
    );
    // With the sky twice as bright and the exposure an eighth, the mirrored sphere is a quarter as
    // bright too. Reflections take the kept colors as they are, exposed.
    let sky = stores.sky.expect("the scene's sky");
    stores.sky = Some(SkyImage {
        luminance: 2.0,
        ..sky
    });
    for _ in 0..2 {
        let data = RenderData {
            reflections: on,
            exposure: 0.125,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(&mut renderer, data);
    }
    let quartered = frame_pixels(&mut renderer);
    let mirrored = pixel_of(viewpoint, [WIDTH, HEIGHT], scene.mirrored);
    let (was, now) = (
        pixel_at(&with, WIDTH, mirrored),
        pixel_at(&quartered, WIDTH, mirrored),
    );
    for channel in 0..3 {
        let [was, now] = [was[channel], now[channel]].map(decoded);
        assert!(
            (now - was / 4.0).abs() < 0.005,
            "a quarter of the light, the mirrored sphere's channel {channel} is {now}, not a \
             quarter of {was}"
        );
    }
    shut_down(renderer);
}

/// Reflections follow an exposure's jump in [`reflection_scene`].
///
/// The exposure adapts at once from the one the kept colors were drawn at. The third frame, about 2
/// stops darker, mirrors the sphere like the settled frames do. The kept colors are scaled by the
/// exposure's change.
fn reflections_follow_an_exposures_jump() {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 128;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let scene = reflection_scene(&mut stores, [0.05, 0.2, 0.4], None);
    let (viewpoint, draws) = (scene.viewpoint, &scene.draws);
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
    let instant = AutoExposure {
        speed_up: 1000.0,
        speed_down: 1000.0,
        ..AutoExposure::default()
    };
    let mirrored = pixel_of(viewpoint, [WIDTH, HEIGHT], scene.mirrored);
    let mut time = 0.0;
    let mut frame = |stores: &mut Stores, auto_exposure| {
        time += 0.1;
        let data = RenderData {
            reflections: Some(Reflections::default()),
            auto_exposure,
            time,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(&mut renderer, data);
        let pixel = pixel_at(&frame_pixels(&mut renderer), WIDTH, mirrored);
        (renderer.exposure(), pixel.map(decoded))
    };
    for _ in 0..2 {
        frame(&mut stores, None);
    }
    let shown: Vec<_> = (0..6).map(|_| frame(&mut stores, Some(instant))).collect();
    let (before, jumped, settled) = (shown[1], shown[2], shown[5]);
    assert!(
        jumped.0 < before.0 / 2.0 && (jumped.0 / settled.0 - 1.0).abs() < 0.01,
        "the exposures {:?}",
        shown.iter().map(|frame| frame.0).collect::<Vec<_>>()
    );
    let off = (jumped.1.iter().zip(settled.1)).map(|(a, b)| (a - b).abs());
    assert!(
        off.clone().all(|off| off < 0.005),
        "the mirrored sphere shows {:?} as the exposure jumps, not {:?}",
        jumped.1,
        settled.1
    );
    shut_down(renderer);
}

/// Reflections mirror what lights light under a dark sky.
///
/// [`reflection_scene`] lies under a sky of luminance 0, like an atmosphere's after sunset. Only a
/// sun lights it, exposed at a half. The mirror shows the lit red sphere, even though the sky's
/// specular light that reflections replace is none. Without reflections, it shows next to nothing.
fn reflections_mirror_what_lights_light_under_a_dark_sky() {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 128;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let scene = reflection_scene(&mut stores, [0.05, 0.2, 0.4], None);
    let sky = stores.sky.expect("the scene's sky");
    stores.sky = Some(SkyImage {
        luminance: 0.0,
        ..sky
    });
    // From above and behind the camera, onto the spheres' fronts.
    stores.lights = vec![RenderLight {
        color: Vec3::splat(6.0),
        ..sun(Vec3::new(0.3, -1.0, -0.6), None)
    }];
    let (viewpoint, draws) = (scene.viewpoint, &scene.draws);
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
    let mut frame = |reflections| {
        let data = RenderData {
            reflections,
            exposure: 0.5,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(&mut renderer, data);
        frame_pixels(&mut renderer)
    };
    let without = frame(None);
    // The first frame keeps the colors the second traces against.
    frame(Some(Reflections::default()));
    let with = frame(Some(Reflections::default()));
    let pixel = pixel_of(viewpoint, [WIDTH, HEIGHT], scene.mirrored);
    let [r, g, b, _] = pixel_at(&with, WIDTH, pixel).map(i32::from);
    assert!(
        r > g + 40 && r > b + 40,
        "under a dark sky, the mirrored sphere shows [{r}, {g}, {b}], not red"
    );
    let [r, g, b, _] = pixel_at(&without, WIDTH, pixel);
    assert!(
        r.max(g).max(b) < 24,
        "without reflections, the mirror under a dark sky shows [{r}, {g}, {b}]"
    );
    shut_down(renderer);
}

/// [`reflection_scene`] renders alike with reflections and without in three cases.
///
/// - Every surface is rougher than their `max_roughness` (strips 0.8, shapes 0.4 and 0.5, against
///   0.3). Such surfaces take only the sky's light.
/// - Under an orthographic projection, which reflections don't take.
/// - Without a sky, whose specular light they'd replace.
fn reflections_leave_what_they_dont_take_as_it_is() {
    const WIDTH: u32 = 96;
    const HEIGHT: u32 = 64;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let scene = reflection_scene(&mut stores, [0.8; 3], None);
    let reflections = Reflections {
        max_roughness: 0.3,
        ..Reflections::default()
    };
    let draws = &scene.draws;
    let viewport = filling([WIDTH, HEIGHT]);
    let sky = stores.sky;
    settle(&mut renderer, &mut stores, viewport, scene.viewpoint, draws);
    let above = looking_down(Vec3::new(0.0, 6.0, 0.0), 8.0, 10.0);
    for (name, viewpoint, sky) in [
        (
            "on a floor rougher than their roughness",
            scene.viewpoint,
            sky,
        ),
        ("under an orthographic projection", above, sky),
        ("without a sky", scene.viewpoint, None),
    ] {
        let mut frame = |reflections| {
            let data = RenderData {
                reflections,
                sky,
                ..stores.data(viewport, viewpoint, draws)
            };
            render_without_ui(&mut renderer, data);
            frame_pixels(&mut renderer)
        };
        let without = frame(None);
        // The first frame keeps the colors the second traces against.
        frame(Some(reflections));
        let with = frame(Some(reflections));
        assert!(with == without, "reflections change the frame {name}");
    }
    shut_down(renderer);
}

/// Reflections mirror about the shading normal, not the depth's.
///
/// [`reflection_scene`]'s smooth strips are normal-mapped about 12° toward the camera. They're
/// drawn each way the view draws: by meshlets into the visibility buffer, and by indices, alone and
/// beside a ball cut into meshlets. The floor mirrors the red sphere where the mapped normal says,
/// not where a flat mirror would.
fn reflections_mirror_about_the_shading_normal() {
    mirror_about_the_shading_normal(false);
    if !CUT_MESHLETS.load(Ordering::Relaxed) {
        mirror_about_the_shading_normal(true);
    }
}

/// [`reflections_mirror_about_the_shading_normal`]'s check, with its models cut as [`add_model`]
/// cuts them.
///
/// With `beside_cut`, a ball cut into meshlets is added high and to the right of what it checks.
fn mirror_about_the_shading_normal(beside_cut: bool) {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 128;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // A Y of 100/255 as a normal map holds it, about -0.22. It tilts toward the square's -Y.
    let pixels = [[128, 100, 255, 255]; 16];
    let texels = Texels::Map(Map::Normal);
    let added = (stores.textures).add("tilted", [4, 4], pixels.as_flattened(), texels);
    let map = Sampled::of(added.expect("a map"));
    let mut scene = reflection_scene(&mut stores, [0.05; 3], Some(map));
    if beside_cut {
        let (vertices, indices) = sphere_of(0.4, 12, 24);
        let packed = ModelMesh::pack("cut ball", &vertices, indices, Vec::new());
        let mut packed = packed.expect("a mesh");
        cut_meshlets(&mut packed);
        let ball = stores
            .meshes
            .add_model("cut ball", &packed)
            .expect("a mesh");
        let white = stores.materials.add(&Material::default());
        let ball = MeshDraw::with_material(ball, white, &stores.materials, &mut stores.shaders);
        let high = Mat4::from_translation(Vec3::new(1.2, 2.0, -3.0));
        scene.draws.push_draw(high, &ball, 0);
    }
    let (viewpoint, draws) = (scene.viewpoint, &scene.draws);
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
    let mut frame = |reflections| {
        let data = RenderData {
            reflections,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(&mut renderer, data);
        frame_pixels(&mut renderer)
    };
    let without = frame(None);
    // The first frame keeps the colors the second traces against.
    frame(Some(Reflections::default()));
    let with = frame(Some(Reflections::default()));
    // The map's normal in the world. shading.slang's `shading_normal` bends the floor's normal
    // (+Y) along its tangent (+X) and bitangent (the square's +Y, -Z).
    let mapped = Vec2::new(128.0, 100.0) / 255.0 * 2.0 - 1.0;
    let up = (1.0 - mapped.length_squared()).sqrt();
    let tilted = (Vec3::X * mapped.x - Vec3::Z * mapped.y + Vec3::Y * up).normalize();
    // The point of the first strip whose camera ray, mirrored about `normal`, passes nearest the
    // red sphere's middle.
    let middle = Vec3::new(-2.4, 0.5, -1.0);
    let mirror = |normal: Vec3| {
        let mut nearest = (f32::INFINITY, Vec3::ZERO);
        for i in 0..=240 {
            for j in 0..=400 {
                let at = Vec3::new(-3.6 + 0.01 * i as f32, 0.0, -1.0 + 0.01 * j as f32);
                let way = (at - viewpoint.position.as_vec3()).normalize();
                let ray = way - 2.0 * way.dot(normal) * normal;
                let along = (middle - at).dot(ray).max(0.0);
                let apart = (at + ray * along - middle).length();
                if apart < nearest.0 {
                    nearest = (apart, at);
                }
            }
        }
        nearest.1
    };
    let shown = |frame: &[u8], at: Vec3| {
        pixel_at(frame, WIDTH, pixel_of(viewpoint, [WIDTH, HEIGHT], at)).map(i32::from)
    };
    let red = |[r, g, b, _]: [i32; 4]| r > g + 40 && r > b + 40;
    let [bent, flat] = [tilted, Vec3::Y].map(mirror);
    let [seen, unseen] = [shown(&with, bent), shown(&without, bent)];
    assert!(
        red(seen) && !red(unseen),
        "where the map's normal mirrors the red sphere, the floor shows {seen:?}, and without \
         reflections {unseen:?}"
    );
    let seen = shown(&with, flat);
    assert!(
        !red(seen),
        "where a flat mirror shows the red sphere, the floor shows {seen:?}"
    );
    shut_down(renderer);
}

/// Reflections blur in place at any view size.
///
/// The test shows only the reflection: [`reflection_scene`]'s blue panel in a rough strip's mirror,
/// in views 380 and 384 pixels across. Halvings of 380 drop a column from 95, and halvings of 384
/// drop none. The narrower view shows everything 2 pixels further left, the mirror's middle too.
/// Sampled as if levels that dropped columns still spanned the view, the blur would shift the
/// narrower view's mirror right, more the farther right: 25 pixels here.
fn reflections_blur_in_place_at_any_view_size() {
    const HEIGHT: u32 = 256;
    // Where the panel's mirror centers across in the view's right half, weighed by how much bluer
    // than red and green it shows, and that weight.
    let center = |width: u32| {
        let mut renderer = renderer(width, HEIGHT);
        let mut stores = Stores::default();
        let viewport = filling([width, HEIGHT]);
        let scene = reflection_scene(&mut stores, [0.05, 0.05, 0.4], None);
        let (viewpoint, draws) = (scene.viewpoint, &scene.draws);
        settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
        let reflection = Channel::Reflection;
        let shown = reflection_alone(
            &mut renderer,
            &mut stores,
            viewport,
            viewpoint,
            draws,
            reflection,
        );
        shut_down(renderer);
        let (mut sum, mut weight) = (0.0, 0.0);
        for (i, [r, g, b]) in (0_u32..).zip(shown) {
            let x = i % width;
            if x >= width / 2 {
                let blue = (b - r.max(g)).max(0.0);
                sum += blue * (x as f32 + 0.5);
                weight += blue;
            }
        }
        (sum / weight, weight)
    };
    let (narrower, seen) = center(380);
    let (wider, _) = center(384);
    assert!(seen > 5.0, "the panel's mirror weighs {seen}");
    assert!(
        (narrower + 2.0 - wider).abs() < 1.0,
        "the panel's mirror centers at {narrower} 380 pixels across, at {wider} 384 across"
    );
}

/// The blur tests' scene, for a view 380 by 256.
///
/// - A metal floor, rough as `roughness` says.
/// - An unlit wall of `wall`, 9 units ahead.
/// - An unlit square of `color` facing the camera, `size` across and up from `at`.
///
/// The camera looks on from 1.2 up, like over [`reflection_scene`]'s.
fn backdrop_scene(
    stores: &mut Stores,
    roughness: f32,
    wall: Vec4,
    at: Vec3,
    size: Vec2,
    color: Vec4,
) -> (Draws, Viewpoint) {
    let sky = sky_texture(&mut stores.textures, [128, 64], |_, _| [0.5; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let square = model_square(&mut stores.meshes);
    let mut draws = Draws::default();
    let mut add = |stores: &mut Stores, material: &Material, transform| {
        let material = stores.materials.add(material);
        let draw =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        draws.push_draw(transform, &draw, 0);
    };
    let floor = Material {
        base_color: Vec4::new(0.9, 0.9, 0.9, 1.0),
        workflow: metallic(1.0, roughness),
        ..Material::default()
    };
    let flat = Quat::from_rotation_x(-FRAC_PI_2);
    let under = Vec3::new(0.0, 0.0, -3.0);
    let floor_at = Mat4::from_scale_rotation_translation(Vec3::new(12.0, 14.0, 1.0), flat, under);
    add(stores, &floor, floor_at);
    let unlit = |color| Material {
        base_color: color,
        unlit: true,
        ..Material::default()
    };
    let standing = |size: Vec2, at: Vec3| {
        let middle = at + Vec3::Y * size.y / 2.0;
        Mat4::from_scale_rotation_translation(size.extend(1.0), Quat::IDENTITY, middle)
    };
    let behind = Vec3::new(0.0, 0.0, -5.0);
    add(stores, &unlit(wall), standing(Vec2::new(12.0, 4.0), behind));
    add(stores, &unlit(color), standing(size, at));
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 1.2, 4.0),
        rotation: Quat::from_rotation_x(-0.2),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    (draws, viewpoint)
}

/// Renders only the reflection of `draws` from `viewpoint`, as linear light.
///
/// A first frame keeps the view's colors, and the reflection is traced against them. `channel`
/// picks the reflection as shading takes it, or as traced.
fn reflection_alone(
    renderer: &mut Renderer,
    stores: &mut Stores,
    viewport: Viewport,
    viewpoint: Viewpoint,
    draws: &Draws,
    channel: Channel,
) -> Vec<[f32; 3]> {
    for view_mode in [None, Some(ViewMode::Shading(channel))] {
        let data = RenderData {
            reflections: Some(Reflections::default()),
            view_mode,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(renderer, data);
    }
    let frame = frame_pixels(renderer);
    let pixels = frame.as_chunks::<4>().0.iter();
    pixels
        .map(|pixel| [0, 1, 2].map(|c| decoded(pixel[c])))
        .collect()
}

/// A rough reflection slides with the view.
///
/// [`backdrop_scene`]'s white bar, 0.1 wide and 1.5 up, stands before a black wall. The camera
/// steps right 2 pixels at a time over 16. In only the reflection on a rough floor, the mirror's
/// middle moves each step like a smooth floor's does.
///
/// Levels of 2 by 2 means would hold the middle at a coarse texel's middle, then jump it to the
/// next. That makes a grid the reflection steps across as the view moves. A blur as wide as each
/// pixel's own lobe, which varies, can hold the middle a pixel off a smooth floor's. It does here,
/// where it blurs about 14 pixels.
fn a_rough_reflection_slides_with_the_view() {
    const WIDTH: u32 = 380;
    const HEIGHT: u32 = 256;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewport = filling([WIDTH, HEIGHT]);
    let (black, white) = (Vec4::new(0.0, 0.0, 0.0, 1.0), Vec4::ONE);
    let (at, size) = (Vec3::new(0.5, 1.5, -3.5), Vec2::new(0.1, 1.5));
    let (rough, viewpoint) = backdrop_scene(&mut stores, 0.3, black, at, size, white);
    let (smooth, _) = backdrop_scene(&mut stores, 0.05, black, at, size, white);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &rough);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &smooth);
    // Where the bar's mirror centers across, weighed by its red light.
    let mut center = |draws: &Draws, viewpoint| {
        let reflection = Channel::Reflection;
        let shown = reflection_alone(
            &mut renderer,
            &mut stores,
            viewport,
            viewpoint,
            draws,
            reflection,
        );
        let (mut sum, mut weight) = (0.0, 0.0);
        for (i, [r, _, _]) in (0_u32..).zip(shown) {
            sum += r * ((i % WIDTH) as f32 + 0.5);
            weight += r;
        }
        sum / weight
    };
    // Two pixels at the bar's mirror, about 7.8 units off. A unit a unit away is 128 / tan(30°)
    // pixels.
    let step = 2.0 * 7.8 / (128.0 / math::libm::tanf(PI / 6.0));
    let centers: Vec<_> = (0..8)
        .map(|k| {
            let moved = Viewpoint {
                position: viewpoint.position + DVec3::X * f64::from(k as f32 * step),
                ..viewpoint
            };
            (center(&rough, moved), center(&smooth, moved))
        })
        .collect();
    let (first, last) = (centers[0].1, centers[7].1);
    assert!(
        (first - last).abs() > 8.0,
        "the bar's mirror moved from {first} to {last}"
    );
    for (k, pair) in centers.windows(2).enumerate() {
        let [(rough, smooth), (rough_next, smooth_next)] = [pair[0], pair[1]];
        let [moved, moved_smooth] = [rough_next - rough, smooth_next - smooth];
        assert!(
            (moved - moved_smooth).abs() < 0.75,
            "at step {k}, the bar's mirror moves {moved} on a rough floor, {moved_smooth} on a \
             smooth one: {centers:?}"
        );
    }
    shut_down(renderer);
}

/// A rough ball's reflection holds still as the view turns.
///
/// A metal ball 0.5 rough, 86 pixels across, sits beside a white unlit ball 0.5 off. Both are over
/// [`backdrop_scene`]'s floor, too rough to reflect, and black wall. The view turns right 2 pixels
/// at a time over 64. In only the reflection, the white ball's light on the metal one neither
/// brightens and dims nor wanders over it. A steady drift, as perspective stretches the view's
/// sides, is allowed.
///
/// A flat mirror's blur, 3 times as wide on this ball, read levels whose texels span a third of
/// the ball. The blur swam as the ball moved under them.
fn a_rough_balls_reflection_holds_still_as_the_view_turns() {
    const WIDTH: u32 = 380;
    const HEIGHT: u32 = 256;
    const STEPS: usize = 32;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewport = filling([WIDTH, HEIGHT]);
    let black = Vec4::new(0.0, 0.0, 0.0, 1.0);
    // The backdrop's square, small and as black as the wall.
    let (at, size) = (Vec3::new(0.0, 0.0, -4.0), Vec2::splat(0.1));
    let (mut draws, viewpoint) = backdrop_scene(&mut stores, 0.7, black, at, size, black);
    // A dark sky, so only the white ball's light shows, not the floor's too.
    let sky = stores.sky.expect("the scene's sky");
    stores.sky = Some(SkyImage {
        luminance: 0.0,
        ..sky
    });
    let center = Vec3::new(0.0, 0.5, 1.5);
    let metal = Material {
        base_color: Vec4::ONE,
        workflow: metallic(1.0, 0.5),
        ..Material::default()
    };
    let white = Material {
        base_color: Vec4::ONE,
        unlit: true,
        ..Material::default()
    };
    for (radius, x, material) in [(0.5, 0.0, metal), (0.4, 1.4, white)] {
        let ball = sphere(&mut stores.meshes, radius, 24, 48);
        let material = stores.materials.add(&material);
        let draw = MeshDraw::with_material(ball, material, &stores.materials, &mut stores.shaders);
        draws.push_draw(Mat4::from_translation(center + Vec3::X * x), &draw, 0);
    }
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // Two pixels at the view's middle. There a unit a unit away is 128 / tan(30°) pixels.
    let step = 2.0 * math::libm::tanf(PI / 6.0) / 128.0;
    let seen: Vec<_> = (0..STEPS)
        .map(|k| {
            let turned = Viewpoint {
                rotation: Quat::from_rotation_y(-step * k as f32) * viewpoint.rotation,
                ..viewpoint
            };
            let shown = reflection_alone(
                &mut renderer,
                &mut stores,
                viewport,
                turned,
                &draws,
                Channel::Reflection,
            );
            // The ball's light, and how far right of its middle that light centers.
            let (mut light, mut across) = (0.0, 0.0);
            for (i, [r, _, _]) in (0_u32..).zip(shown) {
                light += r;
                across += r * ((i % WIDTH) as f32 + 0.5);
            }
            let clip = turned.view_projection(WIDTH as f32 / HEIGHT as f32) * center.extend(1.0);
            let middle = (clip.x / clip.w + 1.0) / 2.0 * WIDTH as f32;
            (light, across / light - middle)
        })
        .collect();
    // How far the values stray, at most, from the parabola that fits them best over the steps.
    // That measures a swim's cycles, which a steady drift doesn't have.
    let stray = |values: &[f32]| {
        let middle = (STEPS - 1) as f32 / 2.0;
        let xs = || (0..STEPS).map(|k| k as f32 - middle);
        let mean_square = xs().map(|x| x * x).sum::<f32>() / STEPS as f32;
        // 1, x and x² less its mean are orthogonal over steps even about the middle, so each one
        // fits apart.
        let basis = |x: f32| [1.0, x, x * x - mean_square];
        let fit: [f32; 3] = std::array::from_fn(|i| {
            let (along, squares) = xs()
                .zip(values)
                .fold((0.0, 0.0), |(along, squares), (x, v)| {
                    let b = basis(x)[i];
                    (along + b * v, squares + b * b)
                });
            along / squares
        });
        xs().zip(values)
            .map(|(x, v)| (v - basis(x).iter().zip(fit).map(|(b, c)| b * c).sum::<f32>()).abs())
            .fold(0.0, f32::max)
    };
    let lights: Vec<_> = seen.iter().map(|(light, _)| *light).collect();
    let mean = lights.iter().sum::<f32>() / STEPS as f32;
    let pulse = stray(&lights) / mean;
    let wander = stray(&seen.iter().map(|(_, off)| *off).collect::<Vec<_>>());
    assert!(
        mean > 10.0,
        "the metal ball shows {mean} of the white ball's light"
    );
    assert!(
        pulse < 0.09 && wander < 0.6,
        "as the view turns, the ball's light strays {pulse} of its mean and its middle {wander} \
         pixels from steady: {seen:?}"
    );
    shut_down(renderer);
}

/// A rough reflection takes in only its own surface.
///
/// [`backdrop_scene`]'s rough floor mirrors the wall beside a post 0.6 wide, as blue as the wall.
/// The post's own rays turn back toward the view and find nothing. Only the reflection is shown.
/// It shows the wall's mirror as bright 3 pixels beside the post as 60 pixels further off.
/// Blurring in the post's pixels, of another surface, would dim the mirror beside the post by
/// their trust of 0.
fn a_rough_reflection_takes_in_its_own_surface_alone() {
    const WIDTH: u32 = 380;
    const HEIGHT: u32 = 256;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewport = filling([WIDTH, HEIGHT]);
    let (at, blue) = (Vec3::new(0.5, 0.0, -1.0), Vec4::new(0.2, 0.4, 0.9, 1.0));
    let (draws, viewpoint) = backdrop_scene(&mut stores, 0.4, blue, at, Vec2::splat(0.6), blue);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let reflection = Channel::Reflection;
    let shown = reflection_alone(
        &mut renderer,
        &mut stores,
        viewport,
        viewpoint,
        &draws,
        reflection,
    );
    // The post's left side, halfway up.
    let [x, y] = pixel_of(viewpoint, [WIDTH, HEIGHT], at + Vec3::new(-0.3, 0.3, 0.0));
    let blue = |x: u32| shown[(y * WIDTH + x) as usize][2];
    let (beside, off) = (blue(x - 3), blue(x - 63));
    assert!(
        off > 0.1 && beside > 0.9 * off,
        "the wall's mirror shows {beside} blue beside the post, {off} further off"
    );
    shut_down(renderer);
}

/// A reflection keeps its light beside a surface too rough to show one.
///
/// [`backdrop_scene`]'s floor mirrors the wall. A patch of roughness 0.9, past the 0.6 that
/// reflections reach, lies on the floor's right, facing the same way. It traces no rays and shows
/// no reflection. The floor's mirror is as bright 3 pixels beside it as 60 pixels further off. The
/// blur there leaves the patch out, rather than taking it in as a mirror that found nothing.
fn a_reflection_keeps_its_light_beside_what_is_too_rough() {
    const WIDTH: u32 = 380;
    const HEIGHT: u32 = 256;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewport = filling([WIDTH, HEIGHT]);
    let blue = Vec4::new(0.2, 0.4, 0.9, 1.0);
    let post = Vec3::new(-6.0, 0.0, -1.0);
    let (mut draws, viewpoint) =
        backdrop_scene(&mut stores, 0.4, blue, post, Vec2::splat(0.1), blue);
    let rough = stores.materials.add(&Material {
        base_color: Vec4::new(0.9, 0.9, 0.9, 1.0),
        workflow: metallic(1.0, 0.9),
        ..Material::default()
    });
    let square = model_square(&mut stores.meshes);
    let rough = MeshDraw::with_material(square, rough, &stores.materials, &mut stores.shaders);
    let lying = Quat::from_rotation_x(-FRAC_PI_2);
    let at = Vec3::new(2.5, 0.002, 0.0);
    let patch = Mat4::from_scale_rotation_translation(Vec3::new(4.0, 2.0, 1.0), lying, at);
    draws.push_draw(patch, &rough, 0);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let shown = reflection_alone(
        &mut renderer,
        &mut stores,
        viewport,
        viewpoint,
        &draws,
        Channel::Reflection,
    );
    let [x, y] = pixel_of(viewpoint, [WIDTH, HEIGHT], Vec3::new(0.5, 0.002, -0.5));
    let blue = |x: u32| shown[(y * WIDTH + x) as usize][2];
    let (beside, off, on) = (blue(x - 3), blue(x - 63), blue(x + 6));
    assert!(
        off > 0.1 && beside > 0.95 * off,
        "the wall's mirror shows {beside} blue beside the patch, {off} further off"
    );
    assert_eq!(on, 0.0, "the patch shows a reflection");
    shut_down(renderer);
}

/// Normals images show like normals.
///
/// [`backdrop_scene`]'s floor and wall show in the normals reflections trace from, the visibility
/// buffer's or the model shaders'. They show like [`Channel::Normal`] shows a normal: up, and
/// toward the view. Shown as light, the axes of 0 would be black.
fn normals_images_show_as_normals() {
    const WIDTH: u32 = 96;
    const HEIGHT: u32 = 64;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewport = filling([WIDTH, HEIGHT]);
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    let (at, size) = (Vec3::new(0.0, 0.0, -1.0), Vec2::splat(0.6));
    let (draws, viewpoint) = backdrop_scene(&mut stores, 0.1, gray, at, size, gray);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let name = if CUT_MESHLETS.load(Ordering::Relaxed) {
        "view normals"
    } else {
        "opaque normals"
    };
    // The first frame keeps the colors the second traces against. The tracing makes the normals.
    for view_mode in [None, Some(ViewMode::Image(name))] {
        let data = RenderData {
            reflections: Some(Reflections::default()),
            view_mode,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    let shown = frame_pixels(&mut renderer);
    for (what, point, normal) in [
        ("floor", Vec3::new(-1.5, 0.0, 1.0), [128, 255, 128, 255]),
        ("wall", Vec3::new(-3.0, 3.0, -5.0), [128, 128, 255, 255]),
    ] {
        let got = pixel_at(&shown, WIDTH, pixel_of(viewpoint, [WIDTH, HEIGHT], point));
        assert!(
            close(got, normal),
            "{name} shows the {what} as {got:?}, not {normal:?}"
        );
    }
    shut_down(renderer);
}

/// The back depth holds closed meshes' far sides.
///
/// [`backdrop_scene`]'s floor and wall lie under two balls 0.5 in radius, the right one drawn
/// mirrored. They show in the depth of what's opaque and of its back faces, like
/// [`ViewMode::Image`] shows depth. At each ball's middle, the depths are as far as its front and
/// its back. The floor and wall hide nothing facing away, so they have no back depth.
fn the_back_depth_holds_closed_meshes_far_sides() {
    const WIDTH: u32 = 96;
    const HEIGHT: u32 = 64;
    const RADIUS: f32 = 0.5;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewport = filling([WIDTH, HEIGHT]);
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    let (at, size) = (Vec3::new(3.0, 0.0, -4.0), Vec2::splat(0.1));
    let (mut draws, viewpoint) = backdrop_scene(&mut stores, 0.1, gray, at, size, gray);
    let ball = sphere(&mut stores.meshes, RADIUS, 24, 48);
    let white = stores.materials.add(&Material {
        base_color: Vec4::ONE,
        unlit: true,
        ..Material::default()
    });
    let draw = MeshDraw::with_material(ball, white, &stores.materials, &mut stores.shaders);
    let centers = [Vec3::new(-0.8, 0.5, 2.5), Vec3::new(0.8, 0.5, 2.5)];
    for (center, x) in centers.into_iter().zip([1.0, -1.0]) {
        let scale = Vec3::new(x, 1.0, 1.0);
        let transform = Mat4::from_scale_rotation_translation(scale, Quat::IDENTITY, center);
        draws.push_draw(transform, &draw, 0);
    }
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // The first frame keeps the colors the second traces against. The tracing frame draws the back
    // faces.
    let mut shown = |name| {
        for view_mode in [None, Some(ViewMode::Image(name))] {
            let data = RenderData {
                reflections: Some(Reflections::default()),
                view_mode,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        frame_pixels(&mut renderer)
    };
    let (front, back) = (shown("view depth"), shown("opaque back depth"));
    // A depth is the near plane's distance over the distance ahead.
    let Projection::Perspective { near, .. } = viewpoint.projection else {
        unreachable!("the backdrop's view has perspective");
    };
    let shade = |ahead: f32| 255.0 * (1.0 + math::libm::log2f(near / ahead) / 24.0);
    let eye = viewpoint.position.as_vec3();
    for center in centers {
        let at = pixel_of(viewpoint, [WIDTH, HEIGHT], center);
        let way = center - eye;
        let ahead = way.normalize().dot(viewpoint.rotation * Vec3::NEG_Z);
        let sides = [
            ("front", &front, way.length() - RADIUS),
            ("back", &back, way.length() + RADIUS),
        ];
        for (side, image, along) in sides {
            let got = f32::from(pixel_at(image, WIDTH, at)[0]);
            let expected = shade(along * ahead);
            assert!(
                (got - expected).abs() <= 2.0,
                "the ball at {center} shows its {side} as {got}, not {expected}"
            );
        }
    }
    // The floor between the balls, and the wall over them.
    for (what, point) in [
        ("floor", Vec3::new(0.0, 0.0, 1.0)),
        ("wall", Vec3::new(-3.0, 3.0, -5.0)),
    ] {
        let at = pixel_of(viewpoint, [WIDTH, HEIGHT], point);
        let (front, back) = (pixel_at(&front, WIDTH, at), pixel_at(&back, WIDTH, at));
        assert!(
            front[0] > 0 && back == [0, 0, 0, 255],
            "the {what} shows as {front:?} in front, {back:?} behind"
        );
    }
    shut_down(renderer);
}

/// The traced reflection is unblurred.
///
/// [`a_rough_reflection_slides_with_the_view`]'s white bar shows in the mirror of a floor of
/// roughness 0.4. As traced, its mirror is about as wide as the bar shows (3 pixels). As shading
/// blurs it, the mirror is several times wider. Width counts the pixels over a tenth of the
/// brightest, along the row through the mirror's middle.
fn the_traced_reflection_is_unblurred() {
    const WIDTH: u32 = 380;
    const HEIGHT: u32 = 256;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewport = filling([WIDTH, HEIGHT]);
    let (black, white) = (Vec4::new(0.0, 0.0, 0.0, 1.0), Vec4::ONE);
    let (at, size) = (Vec3::new(0.5, 1.5, -3.5), Vec2::new(0.1, 1.5));
    let (draws, viewpoint) = backdrop_scene(&mut stores, 0.4, black, at, size, white);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mirrored = Vec3::new(0.5, -2.25, -3.5);
    let [_, y] = pixel_of(viewpoint, [WIDTH, HEIGHT], mirrored);
    let mut wide = |channel| {
        let shown = reflection_alone(
            &mut renderer,
            &mut stores,
            viewport,
            viewpoint,
            &draws,
            channel,
        );
        let row = &shown[(y * WIDTH) as usize..((y + 1) * WIDTH) as usize];
        let brightest = row.iter().map(|[r, _, _]| *r).fold(0.0, f32::max);
        let wide = row.iter().filter(|[r, _, _]| *r > brightest / 10.0).count();
        (wide, brightest)
    };
    let traced = wide(Channel::TracedReflection);
    let blurred = wide(Channel::Reflection);
    assert!(
        traced.1 > 0.1 && traced.0 <= 5 && blurred.0 >= 12,
        "the bar's mirror shows (pixels, brightest) {traced:?} as traced, {blurred:?} blurred"
    );
    shut_down(renderer);
}

/// The view the ball tests see: 380 by 256, [`backdrop_scene`]'s.
const BALL_VIEW: [u32; 2] = [380, 256];

/// The ball tests' red ball's color.
const BALL_RED: Vec4 = Vec4::new(0.8, 0.1, 0.1, 1.0);

/// Renders unlit balls on [`backdrop_scene`]'s floor, 0.05 rough, before its gray wall.
///
/// Each ball has a radius, a point it rests on the floor at, and a color. The balls are
/// double-sided if `double_sided`. The scene is rendered settled, then the frame keeping the colors
/// the trace reads. Returns, as 8-bit frames, the traced reflection and the rays' outcomes
/// ([`Channel::ReflectionRays`]), and the view.
fn ball_on_mirror(balls: &[(f32, Vec3, Vec4)], double_sided: bool) -> ([Vec<u8>; 2], Viewpoint) {
    let mut renderer = renderer(BALL_VIEW[0], BALL_VIEW[1]);
    let mut stores = Stores::default();
    let viewport = filling(BALL_VIEW);
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    // The backdrop's square, small, off to the side.
    let (square, size) = (Vec3::new(4.0, 0.0, -4.0), Vec2::splat(0.1));
    let (mut draws, viewpoint) = backdrop_scene(&mut stores, 0.05, gray, square, size, gray);
    for &(radius, at, color) in balls {
        let ball = sphere(&mut stores.meshes, radius, 48, 96);
        let material = stores.materials.add(&Material {
            base_color: color,
            unlit: true,
            double_sided,
            ..Material::default()
        });
        let draw = MeshDraw::with_material(ball, material, &stores.materials, &mut stores.shaders);
        draws.push_draw(Mat4::from_translation(at + Vec3::Y * radius), &draw, 0);
    }
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let shown = [Channel::TracedReflection, Channel::ReflectionRays].map(|channel| {
        for view_mode in [None, Some(ViewMode::Shading(channel))] {
            let data = RenderData {
                reflections: Some(Reflections::default()),
                view_mode,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        frame_pixels(&mut renderer)
    });
    shut_down(renderer);
    (shown, viewpoint)
}

/// A ball's hidden side shows in the floor.
///
/// Below where [`ball_on_mirror`]'s ball, 1 in radius, touches the floor, the floor mirrors its
/// underside as a whole disc. The view doesn't show that underside.
///
/// - Down the column through its middle, 20 pixels from the first whose ray leaves its own surface
///   are trusted over 0.9 and red.
/// - Across 60 columns, the row where the red starts steps at most 2 pixels. Rays passing more than
///   the thickness behind its front were dropped, in rings and spikes stepping 6.
/// - Fewer than 1 in 1,000 of the floor's rays take their last step. 64 steps left 8.
///
/// A double-sided ball may be open. It is taken to be that thick, and drops some.
fn a_balls_hidden_side_shows_in_the_floor() {
    let [width, height] = BALL_VIEW;
    for double_sided in [false, true] {
        let ([traced, rays], viewpoint) =
            ball_on_mirror(&[(1.0, Vec3::ZERO, BALL_RED)], double_sided);
        let at = |image: &[u8], x, y| pixel_at(image, width, [x, y]);
        let [middle, center] = pixel_of(viewpoint, BALL_VIEW, Vec3::Y);
        // The first row below the ball in column `x`. The ball is unlit, so it shows no rays.
        let below = |x| (center..height).find(|&y| at(&rays, x, y)[..3] != [0; 3]);
        let below = |x| below(x).expect("the floor below the ball");
        let own = [255, 255, 0];
        let first = (below(middle)..height).find(|&y| at(&rays, middle, y)[..3] != own);
        let first = first.expect("rays leaving the floor below the ball");
        let column: Vec<_> = (first..first + 20)
            .map(|y| (at(&rays, middle, y), at(&traced, middle, y)))
            .collect();
        let red = |color: [u8; 4]| color[0] > color[1].saturating_add(40);
        let trusted = |&(ray, color): &([u8; 4], [u8; 4])| ray[1] > 229 && red(color);
        if double_sided {
            assert!(
                !column.iter().all(trusted),
                "the double-sided ball's underside shows (ray, color) {column:?}"
            );
            continue;
        }
        assert!(
            column.iter().all(trusted),
            "the ball's underside shows (ray, color) {column:?}"
        );
        // The row where the ball's mirror starts, in column `x`.
        let starts = |x| {
            (below(x)..height)
                .find(|&y| red(at(&traced, x, y)))
                .expect("the ball's mirror")
        };
        let rows: Vec<_> = (middle - 30..=middle + 30).map(starts).collect();
        let step = rows.windows(2).map(|pair| pair[0].abs_diff(pair[1])).max();
        assert!(step <= Some(2), "the ball's mirror starts at rows {rows:?}");
        // Rays going on past the ball step at the finest levels beside it.
        let pixels = rays.as_chunks::<4>().0;
        let traced = pixels.iter().filter(|pixel| pixel[..3] != [0; 3]).count();
        let last_step = pixels.iter().filter(|pixel| pixel[..3] == [255; 3]).count();
        assert!(
            last_step * 1000 < traced,
            "{last_step} of the floor's {traced} rays took their last step"
        );
    }
}

/// [`ball_on_mirror`]'s ball, 0.5 in radius: the floor beside its mirror, whose ray passes behind
/// it, mirrors the wall, trusted over 0.9. That ray was dropped, as far behind the ball's front.
fn rays_go_on_past_what_they_pass_behind() {
    let ball = (0.5, Vec3::new(0.0, 0.0, 1.0), BALL_RED);
    let ([traced, rays], viewpoint) = ball_on_mirror(&[ball], false);
    let beside = pixel_of(viewpoint, BALL_VIEW, Vec3::new(-0.45, 0.0, 0.82));
    let [ray, color] = [&rays, &traced].map(|image| pixel_at(image, BALL_VIEW[0], beside));
    assert!(
        ray[1] > 229 && ray[0] < 26 && color[0].abs_diff(color[2]) < 8 && color[1] > 100,
        "beside the ball's mirror, the ray shows {ray:?} and finds {color:?}"
    );
}

/// A ray into a ball's outline takes that ball's colors.
///
/// [`ball_on_mirror`]'s red ball, 0.5 in radius, partly hides a green one behind it. Floor rays
/// passing behind the red ball come into the green one at the red one's outline. They take the
/// green one's colors. 16 pixels mix the two, a pixel a row where their mirrors meet, like a
/// filtered edge does. Such rays used to take the outline's colors, about half red, in bands up to
/// 4 wide: 289 pixels.
fn a_ray_into_a_balls_outline_takes_its_colors() {
    let green = Vec4::new(0.1, 0.8, 0.1, 1.0);
    let balls = [
        (0.5, Vec3::new(0.0, 0.0, 1.0), BALL_RED),
        (0.5, Vec3::new(0.5, 0.0, -0.5), green),
    ];
    let ([traced, _], _) = ball_on_mirror(&balls, false);
    // Red and green at once, which neither ball, the gray wall nor the sky shows.
    let mixed = traced
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|[r, g, b, _]| *r > b.saturating_add(30) && *g > b.saturating_add(30))
        .count();
    assert!(mixed < 50, "{mixed} pixels mix the balls' colors");
}

/// Reflection rays tell why a ray misses.
///
/// [`backdrop_scene`]'s smooth floor's rays are colored like [`Channel::ReflectionRays`] colors
/// them.
///
/// - Green: a ray to the wall, found and trusted.
/// - Navy: a ray passing under a square standing over the floor, then behind it, past its
///   thickness. No back face bounds the square. The ray goes on. The wall where it lands is behind
///   the square, so the ray passes its reach.
/// - Blue: a ray from near the camera, over the wall, out of the view.
fn reflection_rays_tell_why_a_ray_misses() {
    const WIDTH: u32 = 380;
    const HEIGHT: u32 = 256;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewport = filling([WIDTH, HEIGHT]);
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    let (at, size) = (Vec3::new(0.0, 1.0, -1.0), Vec2::ONE);
    let (draws, viewpoint) = backdrop_scene(&mut stores, 0.1, gray, at, size, gray);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // The first frame keeps the colors the second's trace reads.
    for view_mode in [None, Some(ViewMode::Shading(Channel::ReflectionRays))] {
        let data = RenderData {
            reflections: Some(Reflections::default()),
            view_mode,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
    }
    let shown = frame_pixels(&mut renderer);
    // The floor where it mirrors the wall 2 up, the point under the square, and a point near the
    // camera.
    let pixel = |at| pixel_at(&shown, WIDTH, pixel_of(viewpoint, [WIDTH, HEIGHT], at));
    let wall = pixel(Vec3::new(-3.0, -2.0, -5.0));
    let behind = pixel(Vec3::new(0.0, -0.6, -1.0));
    let near = pixel(Vec3::new(-1.0, 0.0, 2.3));
    assert!(
        wall[1] > 200 && wall[0] < 50 && close(behind, [0, 0, 128, 255]),
        "the wall's ray shows {wall:?}, the one behind the square {behind:?}"
    );
    assert!(close(near, [0, 0, 255, 255]), "the near ray shows {near:?}");
    shut_down(renderer);
}

/// Specular occlusion dims the sky's reflection by the way to the eye.
///
/// Squares lie under a sky of 0.5, with occlusion maps of a half. Diffuse darkens by the half.
/// Specular darkens by Lagarde and de Rousiers' specular occlusion, of the way to the eye and the
/// roughness.
///
/// - A rough dielectric darkens by a half.
/// - A smooth metal head-on darkens less, and grazing darkens more.
/// - A smooth dielectric mixes the two by its reflected share, `f`. A black one without a map
///   shows `f`.
fn specular_occlusion_dims_the_skys_reflection_by_the_way_to_the_eye() {
    const SIDE: u32 = 16;
    const SQUARES: u32 = 5;
    const WIDTH: u32 = SIDE * SQUARES;
    let mut renderer = renderer(WIDTH, SIDE);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 1.0,
            near: 0.5,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    let sky = sky_texture(&mut stores.textures, [128, 64], |_, _| [2.0; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 0.25,
        rotation: 0.0,
    });
    let half = stores.textures.add(
        "occlusion",
        [4, 4],
        [[128, 255, 255, 255]; 16].as_flattened(),
        Texels::Map(Map::MetallicRoughness),
    );
    let half = Sampled::of(half.expect("an occlusion map"));
    let square = model_square(&mut stores.meshes);
    let occluded = |workflow| Material {
        base_color: Vec4::ONE,
        workflow,
        occlusion_texture: half,
        ..Material::default()
    };
    // Turned about X to face the view at a cosine of a quarter, so its height on screen is a
    // quarter.
    let grazing = 0.25_f32;
    let turned = Quat::from_rotation_x(math::libm::acosf(grazing));
    let black = Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        workflow: metallic(0.0, 0.0),
        ..Material::default()
    };
    let squares = [
        (occluded(metallic(0.0, 1.0)), Quat::IDENTITY),
        (occluded(metallic(1.0, 0.0)), Quat::IDENTITY),
        (occluded(metallic(1.0, 0.0)), turned),
        (black, Quat::IDENTITY),
        (occluded(metallic(0.0, 0.0)), Quat::IDENTITY),
    ];
    let mut draws = Draws::default();
    for (i, (material, rotation)) in (0..).zip(&squares) {
        let material = stores.materials.add(material);
        let draw =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        let at = Vec3::new(i as f32 - (SQUARES - 1) as f32 / 2.0, 0.0, 0.0);
        draws.push_draw(Mat4::from_rotation_translation(*rotation, at), &draw, 0);
    }
    let viewport = filling([WIDTH, SIDE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let frame = frame_pixels(&mut renderer);
    // The shader's specular occlusion, in f64. A smooth surface is as rough as the least roughness
    // shading takes.
    let occlusion = 128.0 / 255.0;
    let specular = |n_dot_v: f64, roughness: f64| {
        let alpha = roughness * roughness;
        let power = math::libm::exp2(-16.0 * alpha - 1.0);
        (math::libm::pow(n_dot_v + occlusion, power) - 1.0 + occlusion).clamp(0.0, 1.0)
    };
    let pixel = |i: u32| pixel_at(&frame, WIDTH, [i * SIDE + SIDE / 2, SIDE / 2]);
    // What a dielectric reflects head-on, as the black square shows: Fresnel's 0.04 and multiple
    // scattering.
    let f = f64::from(decoded(pixel(3)[0])) / 0.5;
    assert!(
        (0.03..0.06).contains(&f),
        "a dielectric reflects {f} head-on"
    );
    let head_on = specular(1.0, 0.045);
    let expected = [
        occlusion,
        head_on,
        specular(f64::from(grazing), 0.045),
        f,
        (1.0 - f) * occlusion + f * head_on,
    ];
    assert!(expected[1] > occlusion + 0.15 && expected[2] < occlusion - 0.1);
    for (i, share) in (0..).zip(expected) {
        let value = encoded(0.5 * share as f32);
        let got = pixel(i);
        let near = got
            .iter()
            .zip([value, value, value, 255])
            .all(|(&a, b)| a.abs_diff(b) <= 2);
        assert!(
            near,
            "square {i} shows {got:?}, not 0.5 times {share} encoded, {value}"
        );
    }
    shut_down(renderer);
}

/// Squares show a part of shading or an image the frame makes, in place of light.
///
/// The frame would otherwise antialias, bloom and vignette. A part of shading shows as bytes
/// over 255. A shown image is black where nothing drew, and black for an image the frame doesn't
/// make. A frame of light after matches one before within 1. That frame is at TAA's next offset,
/// because showing frames resolve none, and lavapipe rounds some meshlet pixels otherwise there.
fn views_show_parts_of_shading_and_images_in_place_of_light() {
    const SIDE: u32 = 16;
    const SQUARES: u32 = 3;
    const WIDTH: u32 = SIDE * SQUARES;
    const HEIGHT: u32 = 2 * SIDE;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 2.0,
            near: 0.5,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    let sky = sky_texture(&mut stores.textures, [128, 64], |_, _| [1.0; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 0.25,
        rotation: 0.0,
    });
    stores.lights = vec![RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::new(0.0, -1.0, -1.0).normalize(),
        color: Vec3::splat(1.0),
        range: None,
        shadow_distance: None,
    }];
    let color = Vec4::new(0.5, 0.25, 1.0, 1.0);
    let squares = [
        Material {
            base_color: color,
            workflow: metallic(0.25, 0.75),
            emissive: Vec3::new(0.5, 0.0, 0.0),
            ..Material::default()
        },
        Material {
            base_color: color,
            unlit: true,
            ..Material::default()
        },
        Material {
            base_color: color,
            workflow: Workflow::SpecularGlossiness {
                specular: Vec3::splat(0.04),
                glossiness: 0.5,
            },
            ..Material::default()
        },
    ];
    let square = model_square(&mut stores.meshes);
    let mut draws = Draws::default();
    for (i, material) in (0_u32..).zip(&squares) {
        let material = stores.materials.add(material);
        let draw =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        let at = Vec3::new(i as f32 - (SQUARES - 1) as f32 / 2.0, 0.0, 0.0);
        draws.push_draw(Mat4::from_translation(at), &draw, u64::from(i) + 1);
    }
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut frame = |view_mode| {
        let data = RenderData {
            view_mode,
            antialiasing: Antialiasing::Taa,
            bloom: 1.0,
            lens: Lens {
                vignette: 1.0,
                ..Lens::NONE
            },
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        frame_pixels(&mut renderer)
    };
    let lit = frame(None);
    let square = |frame: &[u8], i: u32| pixel_at(frame, WIDTH, [i * SIDE + SIDE / 2, SIDE]);
    let above = |frame: &[u8]| pixel_at(frame, WIDTH, [SIDE / 2, 2]);
    let near = |got: [u8; 4], [r, g, b]: [u8; 3]| {
        got.iter()
            .zip([r, g, b, 255])
            .all(|(&a, b)| a.abs_diff(b) <= 1)
    };
    let value = |value: f32| (value * 255.0).round() as u8;
    let encoded_color = [encoded(0.5), encoded(0.25), encoded(1.0)];
    let up = [128, 128, 255];
    // The second square, the unlit one, shows only its base color.
    let parts = [
        (
            Channel::BaseColor,
            [encoded_color, encoded_color, encoded_color],
        ),
        (Channel::Normal, [up, [0; 3], up]),
        (Channel::VertexNormal, [up, [0; 3], up]),
        (Channel::Metallic, [[value(0.25); 3], [0; 3], [0; 3]]),
        (
            Channel::Roughness,
            [[value(0.75); 3], [0; 3], [value(0.5); 3]],
        ),
        (Channel::Occlusion, [[255; 3], [0; 3], [255; 3]]),
        (Channel::Emissive, [[encoded(0.5), 0, 0], [0; 3], [0; 3]]),
        // 0.04 mixed with the color by how metallic it is, and the specular color.
        (
            Channel::SpecularColor,
            [
                [encoded(0.155), encoded(0.0925), encoded(0.28)],
                [0; 3],
                [encoded(0.04); 3],
            ],
        ),
    ];
    for (channel, expected) in parts {
        let shown = frame(Some(ViewMode::Shading(channel)));
        for (i, expected) in (0..).zip(expected) {
            let got = square(&shown, i);
            assert!(
                near(got, expected),
                "{channel:?} shows square {i} as {got:?}, not {expected:?}"
            );
        }
        assert_eq!(above(&shown), [0, 0, 0, 255], "{channel:?} shows a sky");
    }
    // Light, which the lit square takes and the unlit one doesn't.
    for channel in [Channel::DirectLight, Channel::SkyLight] {
        let shown = frame(Some(ViewMode::Shading(channel)));
        let [lit_square, unlit] = [square(&shown, 0), square(&shown, 1)];
        assert!(
            lit_square[..3].iter().any(|&channel| channel > 8) && unlit == [0, 0, 0, 255],
            "{channel:?} shows the lit square as {lit_square:?} and the unlit one as {unlit:?}"
        );
    }
    let depth = frame(Some(ViewMode::Image("view depth")));
    let [r, g, b, _] = square(&depth, 0);
    assert!(r > 0 && r == g && g == b, "the depth shows {:?}", [r, g, b]);
    assert_eq!(above(&depth), [0, 0, 0, 255], "where nothing drew");
    let ids = frame(Some(ViewMode::Image("view ids")));
    let colors = [0, 1, 2].map(|i| square(&ids, i));
    assert!(
        colors[0] != colors[1] && colors[1] != colors[2] && colors.iter().all(|c| c[..3] != [0; 3]),
        "the IDs show as {colors:?}"
    );
    assert_eq!(above(&ids), [0, 0, 0, 255], "where no ID drew");
    // Images of the passes after the view's, drawn without antialiasing, at the middle square.
    // The vignette leaves the middle square bright.
    for name in ["bloom 1", "view lensed"] {
        let shown = frame(Some(ViewMode::Image(name)));
        let got = square(&shown, 1);
        assert!(
            got[..3].iter().any(|&channel| channel > 8),
            "{name} shows the middle square as {got:?}"
        );
    }
    // And the sky behind, in the colors as drawn: its gray of luminance 0.25, not the clear color.
    let colors = frame(Some(ViewMode::Image("view colors")));
    let [r, g, b, _] = above(&colors);
    assert!(
        r == g && g == b && r > 100,
        "the sky shows behind the colors as {:?}",
        [r, g, b]
    );
    let missing = frame(Some(ViewMode::Image("no such image")));
    assert!(
        missing.chunks(4).all(|pixel| pixel == [0, 0, 0, 255]),
        "an image the frame doesn't make shows black"
    );
    // Antialiased afresh, at the offset after the one `lit` was drawn at.
    let again = frame(None);
    for at in (0..HEIGHT).flat_map(|y| (0..WIDTH).map(move |x| [x, y])) {
        let (got, was) = (pixel_at(&again, WIDTH, at), pixel_at(&lit, WIDTH, at));
        assert!(
            close(got, was),
            "the light shows again at {at:?} as {got:?}, not {was:?}"
        );
    }
    // The images a show finds, each name once. Showing an image finds the game's frame's images
    // except the show's own. Showing shading finds none after the view's passes. An antialiased
    // frame finds none of antialiasing's.
    let mut listed = |view_mode, antialiasing| {
        let data = RenderData {
            view_mode,
            antialiasing,
            bloom: 1.0,
            lens: Lens {
                vignette: 1.0,
                ..Lens::NONE
            },
            list_images: true,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        renderer.images().to_vec()
    };
    let named =
        |listed: &[FrameImage], name| listed.iter().find(|image| image.name == name).copied();
    let images = listed(Some(ViewMode::Image("view depth")), Antialiasing::Taa);
    let depth = FrameImage {
        name: "view depth",
        kind: ImageKind::Depth,
        size: [WIDTH, HEIGHT],
    };
    assert_eq!(named(&images, "view depth"), Some(depth), "{images:?}");
    let kind = |name| named(&images, name).map(|image| image.kind);
    assert_eq!(kind("view ids"), Some(ImageKind::Ids), "{images:?}");
    assert_eq!(kind("view colors"), Some(ImageKind::Hdr), "{images:?}");
    let bloom = named(&images, "bloom 1").map(|image| image.size);
    assert_eq!(bloom, Some([WIDTH / 2, HEIGHT / 2]), "{images:?}");
    assert!(named(&images, "view lensed").is_some(), "{images:?}");
    assert!(named(&images, "view shown").is_none(), "the show's own");
    let mut names: Vec<_> = images.iter().map(|image| image.name).collect();
    let count = names.len();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), count, "each once: {images:?}");
    let shading = listed(
        Some(ViewMode::Shading(Channel::Roughness)),
        Antialiasing::Taa,
    );
    assert!(named(&shading, "view depth").is_some(), "{shading:?}");
    assert!(named(&shading, "bloom 1").is_none(), "{shading:?}");
    for antialiasing in [Antialiasing::Taa, Antialiasing::Smaa] {
        let lit = listed(None, antialiasing);
        assert!(
            named(&lit, "bloom 1").is_some(),
            "{antialiasing:?}: {lit:?}"
        );
        let names = [
            "view resolved",
            "smaa edges",
            "smaa weights",
            "view antialiased",
        ];
        for name in names {
            assert!(named(&lit, name).is_none(), "{antialiasing:?}: {lit:?}");
        }
    }
    shut_down(renderer);
}

/// A part of shading shows what models draw: sprites, circles and glyphs as an unlit material
/// does, and no particles. The canvas shows its light, because it's the game's UI.
///
/// Before a lit square stand a sprite, a circle, a glyph and an emitter's additive particles,
/// which brighten the square in its light. In its base color the three show their colors, and the
/// square shows through the particles. In its normal the three are black, and the square's normal
/// shows through the particles. A sprite on the canvas shows its color in both.
fn a_part_of_shading_shows_no_particles_and_unlit_draws_as_unlit_materials() {
    const SIDE: u32 = 16;
    const WIDTH: u32 = 4 * SIDE;
    const HEIGHT: u32 = 2 * SIDE;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    // A unit is a side, 16 pixels.
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 2.0,
            near: 0.5,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    stores.lights = vec![RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::new(0.0, -1.0, -1.0).normalize(),
        color: Vec3::splat(1.0),
        range: None,
        shadow_distance: None,
    }];
    let square = model_square(&mut stores.meshes);
    let lit = Material {
        base_color: Vec4::new(0.5, 0.25, 1.0, 1.0),
        workflow: metallic(0.25, 0.75),
        ..Material::default()
    };
    let lit = stores.materials.add(&lit);
    let model = MeshDraw::with_material(square, lit, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(Mat4::from_scale(Vec3::new(8.0, 4.0, 1.0)), &model, 1);
    // Every texel inside a glyph's edges, so a glyph fills its quad.
    let field = stores
        .textures
        .add("field", [4, 4], vec![255; 64], Texels::Data);
    let field = field.expect("a field");
    // A unit across, in the top row, from the left.
    let placed = |i: u32| Mat4::from_translation(Vec3::new(i as f32 - 1.5, 0.5, 1.0));
    let colors = [
        Vec4::new(0.9, 0.2, 0.1, 1.0),
        Vec4::new(0.2, 0.8, 0.3, 1.0),
        Vec4::new(0.3, 0.4, 0.9, 1.0),
    ];
    let sprite = Sprite {
        color: colors[0],
        ..Sprite::default()
    };
    draws.push_sprite(placed(0), sprite);
    let circle = Circle {
        color: colors[1],
        thickness: 1.0,
        fade: 0.0,
    };
    draws.push_circle(&mut stores.shaders, placed(1), circle);
    let glyph = Glyph {
        color: colors[2],
        field,
        rect: [Vec2::ZERO, Vec2::ONE],
        range: 4.0,
        grow: 0.0,
        softness: 0.0,
        under: None,
    };
    draws.extend_glyphs(&mut stores.shaders, std::iter::once((placed(2), glyph, 0)));
    let at = placed(3);
    let emission = Emission {
        shape: EmitterShape::Point,
        speed: [0.0; 2],
        lifetime: [10.0; 2],
        spin: [0.0; 2],
        acceleration: Vec3::ZERO,
        drag: 0.0,
        size: [1.0; 2],
        color: [Vec4::new(1.0, 0.1, 0.1, 0.5); 2],
        texture: Some(Texture::WHITE),
        cells: [1, 1],
        additive: true,
        stretch: 0.0,
        softness: 0.0,
    };
    let births = Births {
        first: 0,
        count: 1,
        time: 0.0,
        every: 1.0,
        from: at,
        to: at,
        along: 0.0,
        step: 1.0 / 16.0,
    };
    draws.push_particles(Particles {
        id: 9,
        fresh: false,
        most: 64,
        now: 16.0,
        tick: 1.0 / 64.0,
        births,
        bursts: Bursts::none(at),
        emission,
    });
    // In pixels from the view's bottom left: the bottom left side.
    let mut canvas = Draws::default();
    let hud = Vec4::new(0.9, 0.8, 0.2, 1.0);
    let corner = Mat4::from_translation(Vec3::new(8.0, 8.0, 0.0))
        * Mat4::from_scale(Vec3::new(16.0, 16.0, 1.0));
    canvas.push_sprite(
        corner,
        Sprite {
            color: hud,
            ..Sprite::default()
        },
    );
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut frame = |view_mode| {
        let data = RenderData {
            view_mode,
            canvas: &canvas,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        frame_pixels(&mut renderer)
    };
    // The top row's middles, left to right, then the square below them and the canvas's sprite.
    let top = |frame: &[u8], i: u32| pixel_at(frame, WIDTH, [i * SIDE + SIDE / 2, SIDE / 2]);
    let below = |frame: &[u8]| pixel_at(frame, WIDTH, [3 * SIDE + SIDE / 2, SIDE + SIDE / 2]);
    let hud_at = |frame: &[u8]| pixel_at(frame, WIDTH, [SIDE / 2, SIDE + SIDE / 2]);
    let rgb = |color: Vec4| [color.x, color.y, color.z].map(encoded);
    let near = |got: [u8; 4], [r, g, b]: [u8; 3]| close(got, [r, g, b, 255]);
    let light = frame(None);
    assert_ne!(
        top(&light, 3),
        below(&light),
        "the particles brighten the square in its light"
    );
    let square_color = rgb(Vec4::new(0.5, 0.25, 1.0, 1.0));
    let up = [128, 128, 255];
    for (channel, unlit, square) in [
        (Channel::BaseColor, colors.map(rgb), square_color),
        (Channel::Normal, [[0; 3]; 3], up),
    ] {
        let shown = frame(Some(ViewMode::Shading(channel)));
        for (i, expected) in (0..).zip(unlit) {
            let got = top(&shown, i);
            assert!(
                near(got, expected),
                "{channel:?} shows draw {i} as {got:?}, not {expected:?}"
            );
        }
        let (got, under) = (top(&shown, 3), below(&shown));
        assert!(
            near(got, square) && near(under, square),
            "{channel:?} shows the square as {under:?}, and through the particles as {got:?}"
        );
        let got = hud_at(&shown);
        assert!(
            near(got, rgb(hud)),
            "{channel:?} shows the canvas's sprite as {got:?}"
        );
    }
    shut_down(renderer);
}

fn the_light_shows_as_what_surfaces_diffuse_and_what_they_reflect() {
    const SIDE: u32 = 16;
    const SQUARES: u32 = 3;
    const WIDTH: u32 = SIDE * SQUARES;
    const HEIGHT: u32 = 2 * SIDE;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 2.0,
            near: 0.5,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    let sky = sky_texture(&mut stores.textures, [128, 64], |_, _| [1.0; 3]);
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 0.25,
        rotation: 0.0,
    });
    // From the viewpoint, so each highlight faces it.
    stores.lights = vec![RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::NEG_Z,
        color: Vec3::splat(1.0),
        range: None,
        shadow_distance: None,
    }];
    // A dielectric, a metal and an unlit square.
    let squares = [
        Material {
            base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
            workflow: metallic(0.0, 0.5),
            ..Material::default()
        },
        Material {
            base_color: Vec4::new(0.4, 0.4, 0.4, 1.0),
            workflow: metallic(1.0, 0.5),
            ..Material::default()
        },
        Material {
            base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
            unlit: true,
            ..Material::default()
        },
    ];
    let square = model_square(&mut stores.meshes);
    let mut draws = Draws::default();
    for (i, material) in (0_u32..).zip(&squares) {
        let material = stores.materials.add(material);
        let draw =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        let at = Vec3::new(i as f32 - (SQUARES - 1) as f32 / 2.0, 0.0, 0.0);
        draws.push_draw(Mat4::from_translation(at), &draw, u64::from(i) + 1);
    }
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // Each square's linear light in `channel`, untonemapped.
    let mut light = |channel| {
        let data = RenderData {
            view_mode: Some(ViewMode::Shading(channel)),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let frame = frame_pixels(&mut renderer);
        [0, 1, 2].map(|i| {
            let [r, g, b, _] = pixel_at(&frame, WIDTH, [i * SIDE + SIDE / 2, SIDE]);
            [r, g, b].map(decoded)
        })
    };
    let [direct, sky, reflection, diffuse, specular] = [
        Channel::DirectLight,
        Channel::SkyLight,
        Channel::Reflection,
        Channel::DiffuseLight,
        Channel::SpecularLight,
    ]
    .map(&mut light);
    // Within the 8-bit rounding of the five values.
    for i in 0..2 {
        for c in 0..3 {
            let parts = direct[i][c] + sky[i][c] + reflection[i][c];
            let split = diffuse[i][c] + specular[i][c];
            assert!(
                (parts - split).abs() <= 0.01,
                "square {i} diffuses {:?} and reflects {:?}, which add up to {split}, not {parts}, \
                 its lights' {:?}, its sky's {:?} and its reflection's {:?}",
                diffuse[i],
                specular[i],
                direct[i],
                sky[i],
                reflection[i]
            );
        }
    }
    // The dielectric's highlight, about 0.05, plus the sky's 0.01.
    assert!(
        specular[0].iter().all(|&c| c > 0.04),
        "the dielectric reflects {:?}",
        specular[0]
    );
    assert_eq!(diffuse[1], [0.0; 3], "the metal diffuses nothing");
    assert!(
        specular[1].iter().all(|&c| c > 0.3),
        "the metal reflects {:?}",
        specular[1]
    );
    assert_eq!(
        [diffuse[2], specular[2]],
        [[0.0; 3]; 2],
        "what's unlit takes no light"
    );
    shut_down(renderer);
}

/// A mirror-smooth ball reflects about the same light wherever it falls within a pixel.
///
/// The ball is 8 pixels across and lit from the view. Its roughness widens by how far its normal
/// turns across each pixel. Unwidened, its highlight is far narrower than a pixel. Widened, the
/// highlight spreads over pixels, rather than lighting one pixel only where the pixel's center hits
/// the highlight.
fn a_small_smooth_balls_highlight_holds_as_it_moves_within_a_pixel() {
    const SIZE: u32 = 32;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    // 16 pixels a unit; the view's center between four pixels.
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 2.0,
            near: 0.5,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    let ball = sphere(&mut stores.meshes, 0.25, 24, 48);
    let material = stores.materials.add(&Material {
        base_color: Vec4::ONE,
        workflow: metallic(1.0, 0.0),
        ..Material::default()
    });
    let draw = MeshDraw::with_material(ball, material, &stores.materials, &mut stores.shaders);
    stores.lights = vec![RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::NEG_Z,
        color: Vec3::splat(0.05),
        range: None,
        shadow_distance: None,
    }];
    let viewport = filling([SIZE, SIZE]);
    // The red light the ball reflects, summed over the view, with its center `offset` pixels right
    // of and below the view's: a pixel's center at 0.5.
    let mut reflected = |offset: f32| {
        let mut draws = Draws::default();
        let at = Vec3::new(offset, -offset, 0.0) / 16.0;
        draws.push_draw(Mat4::from_translation(at), &draw, 1);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let data = RenderData {
            view_mode: Some(ViewMode::Shading(Channel::SpecularLight)),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let frame = frame_pixels(&mut renderer);
        let pixels = frame.as_chunks::<4>().0.iter();
        pixels.map(|pixel| decoded(pixel[0])).sum::<f32>()
    };
    let sums = [0.0, 0.25, 0.5, 0.75].map(&mut reflected);
    let mean = sums.iter().sum::<f32>() / 4.0;
    assert!(mean > 0.1, "the ball reflects {sums:?}");
    for sum in sums {
        assert!(
            (sum / mean - 1.0).abs() < 0.1,
            "the ball reflects {sums:?} as it moves by quarters of a pixel"
        );
    }
    shut_down(renderer);
}

/// A masked texture of scattered leaves covers about the same share of its square at 8 pixels
/// across as at 64, its size in texels.
///
/// Its levels' alpha is scaled to keep the share at the cutoff. Averaged alpha would fall under the
/// cutoff and draw almost nothing.
fn a_masked_textures_coverage_holds_as_it_shrinks() {
    const SIZE: u32 = 64;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 1.0,
            near: 0.5,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    // Three texels in ten opaque, scattered by a hash (lowbias32).
    let hash = math::lowbias32;
    let leaves: Vec<u8> = (0..SIZE * SIZE)
        .flat_map(|i| [255, 255, 255, if hash(i) % 10 < 3 { 255 } else { 0 }])
        .collect();
    let mipmaps = Mipmaps::Coverage { cutoff: 128 };
    let leaves = stores
        .textures
        .add("leaves", [SIZE, SIZE], &leaves, mipmaps);
    let material = stores.materials.add(&Material {
        base_color_texture: Sampled::of(leaves.expect("a texture")),
        alpha: AlphaMode::Mask { cutoff: 0.5 },
        unlit: true,
        ..Material::default()
    });
    let square = model_square(&mut stores.meshes);
    let draw = MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
    let viewport = filling([SIZE, SIZE]);
    // The share of the square's pixels drawn, `across` pixels a side, on pixels' edges.
    let mut covered = |across: u32| {
        let mut draws = Draws::default();
        let scale = Vec3::splat(across as f32 / SIZE as f32);
        draws.push_draw(Mat4::from_scale(scale), &draw, 1);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        let frame = frame_pixels(&mut renderer);
        let drawn = frame
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| pixel[0] > 128);
        drawn.count() as f32 / (across * across) as f32
    };
    let [large, small] = [SIZE, 8].map(&mut covered);
    assert!(large > 0.25, "the leaves cover {large} at {SIZE} pixels");
    assert!(
        (small - large).abs() < 0.1,
        "the leaves cover {large} at {SIZE} pixels and {small} at 8"
    );
    shut_down(renderer);
}

/// A bumpy plane's highlight keeps its brightness at 16 pixels across as at 256.
///
/// The plane is lit and seen head on. 16 pixels is its normal map's fifth level, and 256 its first.
/// The metallic-roughness map's levels are widened by the normals' spread under each texel
/// ([`gg_renderer::widen_by_normals`]). Widened, the small plane's highlight still reads about 25%
/// brighter, on an RTX 4090 and on lavapipe, so the test allows 50%. Unwidened, the averaged
/// normals are flat, and it's 7.7 times as bright. Seen orthographically, only the levels differ.
fn a_bumpy_planes_highlight_holds_as_it_shrinks() {
    const SIZE: u32 = 256;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 1.0,
            near: 0.5,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    // Slopes across and down of about 0.15, each the sum of three uniform hashes (lowbias32).
    let hash = math::lowbias32;
    let slope = |i: u32| {
        let uniform = |n: u32| (hash(3 * i + n) as f32 / u32::MAX as f32) - 0.5;
        let slope = 0.3 * (uniform(0) + uniform(1) + uniform(2));
        ((slope + 1.0) / 2.0 * 255.0).round() as u8
    };
    let normals: Vec<u8> = (0..SIZE * SIZE)
        .flat_map(|i| [slope(2 * i), slope(2 * i + 1), 255, 255])
        .collect();
    // Roughness 0.3, not metallic.
    let mut surface = [255, 77, 0, 255].repeat((SIZE * SIZE) as usize);
    gg_renderer::add_map_mipmaps(&mut surface, [SIZE, SIZE]);
    let paired = gg_renderer::widen_by_normals(&mut surface, [SIZE; 2], &normals, [SIZE; 2], 1.0);
    assert!(paired);
    let textures = &mut stores.textures;
    let normals = textures.add("bumps", [SIZE; 2], &normals, Texels::Map(Map::Normal));
    let surface = textures.add(
        "rough",
        [SIZE; 2],
        &surface,
        Texels::MapLevels(Map::MetallicRoughness),
    );
    let material = stores.materials.add(&Material {
        base_color: Vec4::ONE,
        workflow: metallic(1.0, 1.0),
        metallic_roughness_texture: Sampled::of(surface.expect("a texture")),
        normal_texture: Some(Sampled::of(normals.expect("a texture"))),
        ..Material::default()
    });
    let square = model_square(&mut stores.meshes);
    let draw = MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
    stores.lights = vec![RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::NEG_Z,
        color: Vec3::ONE,
        range: None,
        shadow_distance: None,
    }];
    let viewport = filling([SIZE, SIZE]);
    // The mean red light the plane reflects, `across` pixels a side, on pixels' edges.
    let mut reflected = |across: u32| {
        let mut draws = Draws::default();
        let scale = Vec3::splat(across as f32 / SIZE as f32);
        draws.push_draw(Mat4::from_scale(scale), &draw, 1);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let data = RenderData {
            view_mode: Some(ViewMode::Shading(Channel::SpecularLight)),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let frame = frame_pixels(&mut renderer);
        let pixels = frame.as_chunks::<4>().0.iter();
        pixels.map(|pixel| decoded(pixel[0])).sum::<f32>() / (across * across) as f32
    };
    let [large, small] = [SIZE, 16].map(&mut reflected);
    assert!(large > 0.01, "the plane reflects {large} at {SIZE} pixels");
    assert!(
        (small / large - 1.0).abs() < 0.5,
        "the plane reflects {large} at {SIZE} pixels and {small} at 16"
    );
    shut_down(renderer);
}

/// KHR_materials_pbrSpecularGlossiness shades like its metallic-roughness equal, where one exists.
///
/// - Roughness is 1 less glossiness.
/// - A map's sRGB specular and alpha glossiness act as factors.
///
/// A metal shows at least what its specular-glossiness equal shows, and more where it's rough: only
/// a metallic-roughness metal adds the light its GGX scatters more than once, as paths traced add
/// it. A dielectric has none: a metallic-roughness one is a coat over its base (dielectric.slang),
/// where a specular-glossiness one keeps glTF's BRDF, whose diffuse
/// [`lights_shade_as_the_brdf_defines`] checks.
fn specular_glossiness_shades_as_its_metallic_roughness_equal() {
    const SIDE: u32 = 40;
    const SPHERES: u32 = 3;
    const WIDTH: u32 = SIDE * SPHERES;
    let mut renderer = renderer(WIDTH, SIDE);
    let mut stores = Stores::default();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Orthographic {
            height: 1.0,
            near: 0.5,
            far: 10.0,
        },
        ..Viewpoint::default()
    };
    let [width, height] = [64, 32];
    let sky = sky_texture(&mut stores.textures, [width, height], |_, y| {
        let up = 1.0 - 2.0 * (y as f32 + 0.5) / height as f32;
        if up > 0.0 {
            [0.4, 0.6, 1.0]
        } else {
            [0.15, 0.1, 0.05]
        }
    });
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0,
        rotation: 0.0,
    });
    let sun = RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::new(1.0, -1.0, -1.0).normalize(),
        color: Vec3::splat(2.0),
        range: None,
        shadow_distance: None,
    };
    let point = RenderLight {
        kind: RenderLightKind::Point,
        position: Vec3::new(-1.0, 1.0, 2.0),
        color: Vec3::splat(3.0),
        ..sun
    };
    stores.lights = vec![sun, point];
    // Specular about 0.5 (sRGB) and glossiness 0.6, as a map holds them.
    let [specular_byte, glossiness_byte] = [188, 153];
    let specular = math::libm::powf((f32::from(specular_byte) / 255.0 + 0.055) / 1.055, 2.4);
    let glossiness = f32::from(glossiness_byte) / 255.0;
    let texel = [specular_byte, specular_byte, specular_byte, glossiness_byte];
    let map = stores.textures.add(
        "specular-glossiness",
        [4, 4],
        [texel; 16].as_flattened(),
        Texels::Color(Mipmaps::None),
    );
    let map = Sampled::of(map.expect("a map"));
    let color = Vec4::new(0.9, 0.45, 0.2, 1.0);
    let glossy = |color: Vec4, specular: Vec3, glossiness: f32| Material {
        base_color: color,
        workflow: Workflow::SpecularGlossiness {
            specular,
            glossiness,
        },
        ..Material::default()
    };
    let rough = |metallic_: f32, roughness: f32| Material {
        base_color: color,
        workflow: metallic(metallic_, roughness),
        ..Material::default()
    };
    let black = Vec4::new(0.0, 0.0, 0.0, 1.0);
    let pairs = [
        (rough(1.0, 0.3), glossy(black, color.truncate(), 0.7)),
        (rough(1.0, 0.8), glossy(black, color.truncate(), 0.2)),
        (
            glossy(color, Vec3::splat(specular), glossiness),
            Material {
                metallic_roughness_texture: map,
                ..glossy(color, Vec3::ONE, 1.0)
            },
        ),
    ];
    let sphere = sphere(&mut stores.meshes, 0.42, 24, 48);
    let at = |i: u32| Vec3::new(i as f32 - (SPHERES - 1) as f32 / 2.0, 0.0, 0.0);
    let viewport = filling([WIDTH, SIDE]);
    let mut frames = Vec::new();
    for second in [false, true] {
        let mut draws = Draws::default();
        for (i, &(equal, material)) in (0..).zip(&pairs) {
            let material = stores
                .materials
                .add(if second { &material } else { &equal });
            let draw =
                MeshDraw::with_material(sphere, material, &stores.materials, &mut stores.shaders);
            draws.push_draw(Mat4::from_translation(at(i)), &draw, 0);
        }
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        frames.push(frame_pixels(&mut renderer));
    }
    let middle = |frame: &[u8], i: u32| pixel_at(frame, WIDTH, [i * SIDE + SIDE / 2, SIDE / 2]);
    assert_ne!(
        middle(&frames[0], 0),
        middle(&frames[0], 2),
        "a metal and a specular-glossiness sphere show alike: the spheres didn't draw"
    );
    let pixels = |frame: &[u8]| frame.as_chunks::<4>().0.to_vec();
    // The metals', the first and second pairs.
    let metal = |x: u32| x / SIDE < 2;
    let differ = (pixels(&frames[0]).into_iter().zip(pixels(&frames[1])))
        .enumerate()
        .find(|&(i, (equal, glossy))| {
            if metal(i as u32 % WIDTH) {
                let at_most = |(&glossy, at_least): (&u8, u8)| glossy <= at_least.saturating_add(1);
                !glossy.iter().zip(equal).all(at_most)
            } else {
                !close(glossy, equal)
            }
        });
    if let Some((i, (equal, glossy))) = differ {
        let [x, y] = [i as u32 % WIDTH, i as u32 / WIDTH];
        panic!(
            "sphere {}'s pixel ({x}, {y}) shows {glossy:?} of specular-glossiness, where its \
             equal shows {equal:?}",
            x / SIDE
        );
    }
    let rough_metal = |frame: &[u8]| middle(frame, 1).map(u16::from);
    assert!(
        (rough_metal(&frames[0]).iter().zip(rough_metal(&frames[1]))).any(|(&a, b)| a > b + 1),
        "the rough metal adds no light scattered more than once"
    );
    shut_down(renderer);
}

/// A sky's sun lights once, as a light of what it adds over the sky round it.
///
/// - A floor under a plate shows as under the sunless sky lit by that light. The plate's shadow
///   falls away from the sun.
/// - A directional light shining another way gives way to the sun.
/// - Without a directional light, the sun casts no shadow.
///
/// This holds alike for a sun past 10⁷ cd/m² and one a thousandth as bright. Both are found only
/// by contrast.
fn a_skys_sun_lights_once() {
    const SIZE: u32 = 64;
    const SKY: [u32; 2] = [512, 256];
    const SUN: [u32; 2] = [256, 40];
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 8.0, 21.0);
    let viewport = filling([SIZE, SIZE]);
    // The floor's pixel at `x`, `z` from the origin, the view's center.
    let at = |x: f32, z: f32| [(32.0 + 8.0 * x) as u32, (32.0 + 8.0 * z) as u32];
    // The texel's 6,260, over about 7.2 × 10⁻⁵ sr, lights the floor more than the sky's 0.1. The
    // sky's light keeps the texel to that 0.1.
    let texel = |sun: bool| {
        move |x, y| {
            if sun && [x, y] == SUN {
                [6260.0; 3]
            } else {
                [0.1; 3]
            }
        }
    };
    let sky = sky_texture(&mut stores.textures, SKY, texel(true));
    // The way toward the sun's texel's center, as the image maps ways: 61° up and along +X. Then
    // the solid angle the texel covers.
    let across = ((SUN[0] as f32 + 0.5) / SKY[0] as f32 - 0.5) * 2.0 * PI;
    let down = (SUN[1] as f32 + 0.5) / SKY[1] as f32 * PI;
    let (sin, cos) = (math::libm::sinf, math::libm::cosf);
    let to_sun = Vec3::new(cos(across) * sin(down), cos(down), sin(across) * sin(down));
    let solid_angle = 2.0 * PI * PI / (SKY[0] * SKY[1]) as f32 * sin(down);
    // A floor, and a unit plate 2 above its middle. The sun shadows the floor about a unit along
    // -X, and the other light a unit along -Z.
    let square = model_square(&mut stores.meshes);
    let white = Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let white = stores.materials.add(&white);
    let draw = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(20.0, Vec3::ZERO), &draw, 0);
    draws.push_draw(facing_up(1.0, Vec3::new(0.0, 2.0, 0.0)), &draw, 0);
    let [from_sun, from_other, open] = [at(-1.1, 0.0), at(0.0, -1.0), at(2.0, 2.0)];
    // A texel of 1 is 10⁶ cd/m², then 10³: the sun's 6.26 × 10⁹, then 6.26 × 10⁶.
    for scale in [1.0, 1.0e-3] {
        let luminance = 1.0e6 * scale;
        // The light the sun stands for, and one twice as bright another way.
        let found = RenderLight {
            color: Vec3::splat((6260.0 - 0.1) * solid_angle * luminance),
            ..sun(-to_sun, Some(100.0))
        };
        let other = RenderLight {
            color: found.color * 2.0,
            ..sun(Vec3::new(0.0, -2.0, -1.0), Some(100.0))
        };
        // The sky at 0.2 on the floor. The sun reads back two frames after the sky's prefiltered,
        // and lights from the frame after.
        let floor_shows = |renderer: &mut Renderer, stores: &mut Stores| {
            settle(renderer, stores, viewport, viewpoint, &draws);
            for _ in 0..6 {
                let data = RenderData {
                    exposure: 2.0e-6 / scale,
                    ..stores.data(viewport, viewpoint, &draws)
                };
                render_without_ui(renderer, data);
            }
            frame_pixels(renderer)
        };
        let with = sky_pixels(SKY, texel(true));
        let replaced = (stores.textures).replace("sky", sky, SKY, with, Texels::Hdr);
        replaced.expect("a sky with its sun");
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance,
            rotation: 0.0,
        });
        stores.lights = vec![other];
        let given_way = floor_shows(&mut renderer, &mut stores);
        stores.lights.clear();
        let alone = floor_shows(&mut renderer, &mut stores);
        let without = sky_pixels(SKY, texel(false));
        let replaced = (stores.textures).replace("sky", sky, SKY, without, Texels::Hdr);
        replaced.expect("a sky without its sun");
        stores.lights = vec![found];
        let lit = floor_shows(&mut renderer, &mut stores);
        let pixel = |frame: &[u8], at| pixel_at(frame, SIZE, at);
        assert!(
            pixel(&lit, from_sun)[0] + 32 <= pixel(&lit, open)[0],
            "at {scale}, lit by the light the sun stands for, the plate's shadow shows {:?}, too \
             near the open floor's {:?}",
            pixel(&lit, from_sun),
            pixel(&lit, open)
        );
        for (name, at) in [("sun's", from_sun), ("other's", from_other), ("open", open)] {
            let [got, want] = [pixel(&given_way, at), pixel(&lit, at)];
            assert!(
                close(got, want),
                "at {scale}, under the sky with its sun and a light another way, the floor shows \
                 {got:?} at the {name} shadow, where under the sunless sky lit by the sun's light \
                 it shows {want:?}"
            );
        }
        let [shadowless, want] = [pixel(&alone, from_sun), pixel(&lit, open)];
        assert!(
            close(shadowless, want),
            "at {scale}, under the sky with its sun alone, the floor shows {shadowless:?} where \
             the plate would shadow it, not the open floor's {want:?}"
        );
    }
    shut_down(renderer);
}

/// A cloud's lit edge, 20 times the sky round it, isn't a sun.
///
/// The sky's light keeps the cloud whole. A directional light lights as given, and the cloud adds
/// to it.
fn a_skys_bright_cloud_isnt_its_sun() {
    const SIZE: u32 = 8;
    const SKY: [u32; 2] = [512, 256];
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 1.0, 10.0);
    // A cloud 16 texels square round (256, 64), 45° up. Its middle is 20 times the sky and the rest
    // 19, so the middle is the brightest texel. The 4° round it, which a sun would take, is most of
    // the cloud. The cloud adds about a tenth to the sky's light on the floor.
    let texel = |cloud: bool| {
        move |x: u32, y: u32| {
            if cloud && (248..264).contains(&x) && (56..72).contains(&y) {
                if [x, y] == [256, 64] {
                    [2.0; 3]
                } else {
                    [1.9; 3]
                }
            } else {
                [0.1; 3]
            }
        }
    };
    let sky = sky_texture(&mut stores.textures, SKY, texel(true));
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0e6,
        rotation: 0.0,
    });
    stores.lights = vec![RenderLight {
        color: Vec3::splat(1.0e5),
        ..sun(Vec3::NEG_Y, None)
    }];
    let square = model_square(&mut stores.meshes);
    let white = Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let white = stores.materials.add(&white);
    let floor = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(2.0, Vec3::ZERO), &floor, 0);
    let viewport = filling([SIZE, SIZE]);
    // The sky at 0.2 on the floor, the light about 0.06 more. A sun would read back two frames
    // after the sky's prefiltered, and light from the frame after.
    let floor_shows = |renderer: &mut Renderer, stores: &mut Stores| {
        settle(renderer, stores, viewport, viewpoint, &draws);
        for _ in 0..6 {
            let data = RenderData {
                exposure: 2.0e-6,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(renderer, data);
        }
        pixel_at(&frame_pixels(renderer), SIZE, [SIZE / 2, SIZE / 2])
    };
    let clouded = floor_shows(&mut renderer, &mut stores);
    let clear = sky_pixels(SKY, texel(false));
    let replaced = (stores.textures).replace("sky", sky, SKY, clear, Texels::Hdr);
    replaced.expect("a sky without its cloud");
    let clear = floor_shows(&mut renderer, &mut stores);
    assert!(
        clouded[0] >= clear[0] + 4,
        "lit by the light and the sky, the floor shows {clouded:?} under the cloud, too near \
         {clear:?} under the clear sky"
    );
    shut_down(renderer);
}

/// A starry sky has no sun, though each star outshines the black round it any number of times.
///
/// No star holds the share of the sky's light a sun must, so a directional light lights as given.
fn a_starry_sky_has_no_sun() {
    const SIZE: u32 = 8;
    const SKY: [u32; 2] = [512, 256];
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 1.0, 10.0);
    // 112 stars of 0.1 on black, 22.5° apart across and down, none within 22° of a pole. Each
    // holds at most 1.2% of the sky's light, and adds under a tenth of a level to the floor.
    let texel = |stars: bool| {
        move |x: u32, y: u32| {
            if stars && x.is_multiple_of(32) && y.is_multiple_of(32) && (32..=224).contains(&y) {
                [0.1; 3]
            } else {
                [0.0; 3]
            }
        }
    };
    let sky = sky_texture(&mut stores.textures, SKY, texel(true));
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 1.0e6,
        rotation: 0.0,
    });
    stores.lights = vec![RenderLight {
        color: Vec3::splat(1.0e5),
        ..sun(Vec3::NEG_Y, None)
    }];
    let square = model_square(&mut stores.meshes);
    let white = Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let white = stores.materials.add(&white);
    let floor = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(2.0, Vec3::ZERO), &floor, 0);
    let viewport = filling([SIZE, SIZE]);
    // The light at about 0.06 on the floor. A sun would read back two frames after the sky's
    // prefiltered, and light from the frame after in the light's place.
    let floor_shows = |renderer: &mut Renderer, stores: &mut Stores| {
        settle(renderer, stores, viewport, viewpoint, &draws);
        for _ in 0..6 {
            let data = RenderData {
                exposure: 2.0e-6,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(renderer, data);
        }
        pixel_at(&frame_pixels(renderer), SIZE, [SIZE / 2, SIZE / 2])
    };
    let starry = floor_shows(&mut renderer, &mut stores);
    let black = sky_pixels(SKY, texel(false));
    let replaced = (stores.textures).replace("sky", sky, SKY, black, Texels::Hdr);
    replaced.expect("a sky without its stars");
    let black = floor_shows(&mut renderer, &mut stores);
    assert!(
        close(starry, black),
        "lit by the light, the floor shows {starry:?} under the stars, where under a black sky \
         it shows {black:?}: a star lit in the light's place"
    );
    shut_down(renderer);
}

/// An image sky turned a quarter turn shows and lights like a sky whose texels are turned.
///
/// That holds behind the world, in the light from all around, and in its sun's light, which
/// shadows. A turn relights in the frame it's made. The sun is held while it's searched for again.
fn a_turned_sky_shows_and_lights_as_its_image_turned() {
    const SIZE: u32 = 64;
    const SKY: [u32; 2] = [512, 256];
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    // A sun 61° up toward +X, like `a_skys_sun_lights_once`'s, and a brighter quarter from +Z to
    // -X that isn't a sun. Each texel shows the one `shift` along. A shift of 128 is a quarter turn
    // counterclockwise seen from above, with the sun toward -Z.
    let texel = |shift: u32| {
        move |x: u32, y: u32| {
            let x = (x + shift) % SKY[0];
            if [x, y] == [256, 40] {
                [6260.0; 3]
            } else if x >= 384 {
                [0.4; 3]
            } else {
                [0.1; 3]
            }
        }
    };
    // A floor, a unit plate 2 above its middle, and a ball to its left, lit only by the sky. A
    // directional light gives way to the sun, and the sun shadows as far as it would.
    let square = model_square(&mut stores.meshes);
    let ball = sphere(&mut stores.meshes, 0.5, 24, 48);
    let white = Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let white = stores.materials.add(&white);
    let mut draws = Draws::default();
    for (mesh, placed) in [
        (square, facing_up(20.0, Vec3::ZERO)),
        (square, facing_up(1.0, Vec3::new(0.0, 2.0, 0.0))),
        (ball, Mat4::from_translation(Vec3::new(0.0, 0.5, -2.0))),
    ] {
        let draw = MeshDraw::with_material(mesh, white, &stores.materials, &mut stores.shaders);
        draws.push_draw(placed, &draw, 0);
    }
    stores.lights = vec![sun(Vec3::NEG_Y, Some(100.0))];
    // From behind the plate, 15° down toward +X: the floor, the shadows, the ball, and the sky
    // from +X to +Z, the brighter quarter's turned, above the horizon.
    let viewpoint = Viewpoint {
        position: DVec3::new(-6.0, 3.0, 0.0),
        rotation: Quat::from_rotation_y(-FRAC_PI_2) * Quat::from_rotation_x(-0.26),
        projection: Projection::Perspective {
            fov: 1.2,
            near: 0.5,
        },
    };
    let viewport = filling([SIZE, SIZE]);
    // A texel of 1 is 10⁶ cd/m², exposed as `a_skys_sun_lights_once` exposes it.
    let shows = |renderer: &mut Renderer, stores: &mut Stores, frames: u32| {
        for _ in 0..frames {
            let data = RenderData {
                exposure: 2.0e-6,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(renderer, data);
        }
        frame_pixels(renderer)
    };
    let sky = sky_texture(&mut stores.textures, SKY, texel(128));
    let at = |rotation| SkyImage {
        texture: sky,
        luminance: 1.0e6,
        rotation,
    };
    // The sun reads back two frames after the sky's prefiltered, and lights from the frame after.
    stores.sky = Some(at(0.0));
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let turned = shows(&mut renderer, &mut stores, 6);
    let unturned = sky_pixels(SKY, texel(0));
    let replaced = (stores.textures).replace("sky", sky, SKY, unturned, Texels::Hdr);
    replaced.expect("the sky unturned");
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let before = shows(&mut renderer, &mut stores, 6);
    stores.sky = Some(at(FRAC_PI_2));
    let in_the_turn = shows(&mut renderer, &mut stores, 1);
    let after = shows(&mut renderer, &mut stores, 6);
    let differ = |got: &[u8], want: &[u8]| {
        let [got, want] = [got, want].map(|frame| frame.as_chunks::<4>().0);
        (got.iter().zip(want)).position(|(&got, &want)| !close(got, want))
    };
    assert!(
        differ(&before, &turned).is_some(),
        "the sky unturned shows as its image turned: the view sees nothing a turn moves"
    );
    for (when, frame) in [("in the turn's frame", &in_the_turn), ("after", &after)] {
        if let Some(i) = differ(frame, &turned) {
            let at = [i as u32 % SIZE, i as u32 / SIZE];
            panic!(
                "{when}, the sky turned a quarter shows {:?} at {at:?}, where its image turned \
                 shows {:?}",
                pixel_at(frame, SIZE, at),
                pixel_at(&turned, SIZE, at)
            );
        }
    }
    shut_down(renderer);
}

/// A sky turned every frame from its first lights by its sun, as a sky held still does.
///
/// Each turn prefilters the sky and searches it for its sun again. The search is of the image
/// unturned, so the sun one frame finds holds for the frames after it.
fn a_sky_turned_every_frame_lights_by_its_sun() {
    const SIZE: u32 = 64;
    const SKY: [u32; 2] = [512, 256];
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 8.0, 21.0);
    let viewport = filling([SIZE, SIZE]);
    // The floor's pixel at `x`, `z` from the origin, the view's center.
    let at = |x: f32, z: f32| [(32.0 + 8.0 * x) as u32, (32.0 + 8.0 * z) as u32];
    // `a_skys_sun_lights_once`'s floor, plate and sun, 61° up toward +X, and a directional light
    // another way, which gives way to the sun. The plate shadows the floor about a unit along -X
    // under the sun, and a unit along -Z under the other light.
    let square = model_square(&mut stores.meshes);
    let white = Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let white = stores.materials.add(&white);
    let draw = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(20.0, Vec3::ZERO), &draw, 0);
    draws.push_draw(facing_up(1.0, Vec3::new(0.0, 2.0, 0.0)), &draw, 0);
    stores.lights = vec![RenderLight {
        color: Vec3::splat(1.0e6),
        ..sun(Vec3::new(0.0, -2.0, -1.0), Some(100.0))
    }];
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // A texel of 1 is 10⁶ cd/m², exposed as `a_skys_sun_lights_once` exposes it.
    let shows = |renderer: &mut Renderer, stores: &mut Stores| {
        let data = RenderData {
            exposure: 2.0e-6,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(renderer, data);
    };
    let sky = sky_texture(&mut stores.textures, SKY, |x, y| {
        if [x, y] == [256, 40] {
            [6260.0; 3]
        } else {
            [0.1; 3]
        }
    });
    let turned = |rotation| SkyImage {
        texture: sky,
        luminance: 1.0e6,
        rotation,
    };
    // A thousandth of a radian a frame from the sky's first frame, while its image uploads. The
    // sun reads back two frames after the sky first shows, and lights from the frame after. The
    // plate's shadow moves about a hundredth of a pixel a frame.
    for turn in 0..16 {
        stores.sky = Some(turned(turn as f32 * 1.0e-3));
        shows(&mut renderer, &mut stores);
    }
    let turning = frame_pixels(&mut renderer);
    for _ in 0..6 {
        shows(&mut renderer, &mut stores);
    }
    let still = frame_pixels(&mut renderer);
    let [from_sun, from_other, open] = [at(-1.1, 0.0), at(0.0, -1.0), at(2.0, 2.0)];
    let pixel = |frame: &[u8], at| pixel_at(frame, SIZE, at);
    assert!(
        pixel(&still, from_sun)[0] + 32 <= pixel(&still, open)[0],
        "held still, the sky's sun casts no shadow: the floor shows {:?} behind the plate, too \
         near the open floor's {:?}",
        pixel(&still, from_sun),
        pixel(&still, open)
    );
    for (name, at) in [("sun's", from_sun), ("other's", from_other), ("open", open)] {
        let [got, want] = [pixel(&turning, at), pixel(&still, at)];
        assert!(
            close(got, want),
            "turned every frame, the sky shows the floor {got:?} at the {name} shadow, where held \
             still it shows {want:?}"
        );
    }
    shut_down(renderer);
}

/// The share of light `fog` lets through from `distance` along `way` (`None`: infinitely far).
///
/// It sums 100,000 midpoints in doubles. An unbounded way up ends at e^-40 of the start's density,
/// and an unbounded way down never ends. The share is at least what the fog's opacity leaves.
fn fog_through(fog: &Fog, origin: Vec3, way: Vec3, distance: Option<f32>) -> f32 {
    let (falloff, start) = (f64::from(fog.falloff), f64::from(fog.start));
    let least = 1.0 - fog.opacity;
    let end = match distance {
        Some(distance) => f64::from(distance),
        None if way.y > 0.0 => start + 40.0 / (falloff * f64::from(way.y)),
        None => return least,
    };
    if end <= start {
        return 1.0;
    }
    const STEPS: u32 = 100_000;
    let step = (end - start) / f64::from(STEPS);
    let density = |along: f64| {
        let y = f64::from(origin.y) + f64::from(way.y) * along;
        f64::from(fog.density) * math::libm::exp(-falloff * (y - f64::from(fog.height)))
    };
    let depth: f64 = (0..STEPS)
        .map(|i| density(start + (f64::from(i) + 0.5) * step) * step)
        .sum();
    (math::libm::exp(-depth) as f32).max(least)
}

/// Henyey-Greenstein's phase function of `g` at cosine `cos`, per steradian.
fn henyey_greenstein(g: f32, cos: f32) -> f32 {
    let spread = 1.0 + g * g - 2.0 * g * cos;
    (1.0 - g * g) / (4.0 * PI * spread * math::libm::sqrtf(spread))
}

/// A rectangle of one linear color, blended by alpha, facing along `axis` at `at`, from `least` to
/// `most` on the other two axes in order.
#[derive(Clone, Copy, Debug)]
struct Patch {
    /// 1 for one facing along Y, 2 for one facing along Z.
    axis: usize,
    at: f32,
    least: Vec2,
    most: Vec2,
    color: Vec4,
}

impl Patch {
    /// One facing along Z, `side` across, its center at `center`.
    fn facing(center: Vec3, side: f32, color: Vec4) -> Self {
        let half = Vec2::splat(side / 2.0);
        Self {
            axis: 2,
            at: center.z,
            least: center.truncate() - half,
            most: center.truncate() + half,
            color,
        }
    }

    /// How far along `way` from `origin` it is, if the way meets it.
    fn met(&self, origin: Vec3, way: Vec3) -> Option<f32> {
        let along = (self.at - origin[self.axis]) / way[self.axis];
        let point = origin + way * along;
        let across = if self.axis == 2 {
            Vec2::new(point.x, point.y)
        } else {
            Vec2::new(point.x, point.z)
        };
        let inside = across.cmpge(self.least).all() && across.cmple(self.most).all();
        (along > 0.0 && inside).then_some(along)
    }
}

/// Asserts each of `pixels` shows the `patches` its way meets over the clear color, within 2 a
/// channel.
///
/// The patches are fogged by [`fog_through`] and lit by the fog's luminance and `sun`'s
/// Henyey-Greenstein lobe. `sun` holds the illuminance and the way toward the sun.
fn assert_fogged(
    frame: &[u8],
    size: [u32; 2],
    viewpoint: &Viewpoint,
    fog: &Fog,
    sun: Option<(Vec3, Vec3)>,
    patches: &[Patch],
    pixels: &[[u32; 2]],
) {
    let [width, height] = size.map(|side| side as f32);
    let world_from_clip = viewpoint.view_projection(width / height).inverse();
    let clear = Vec3::new(CLEAR[0], CLEAR[1], CLEAR[2]);
    for &[x, y] in pixels {
        let clip = Vec2::new(x as f32 + 0.5, y as f32 + 0.5) / Vec2::new(width, height) * 2.0 - 1.0;
        let near = world_from_clip.project_point3(clip.extend(1.0));
        // From the camera, or orthographic, from its plane.
        let (origin, way) = match viewpoint.projection {
            Projection::Perspective { .. } => {
                let eye = viewpoint.position.as_vec3();
                (eye, (near - eye).normalize())
            }
            Projection::Orthographic { .. } => {
                let way = viewpoint.rotation * Vec3::NEG_Z;
                (
                    near - way * (near - viewpoint.position.as_vec3()).dot(way),
                    way,
                )
            }
        };
        let sunlight = sun.map_or(Vec3::ZERO, |(light, to_sun)| {
            light * fog.sun * henyey_greenstein(fog.anisotropy, way.dot(to_sun))
        });
        let light = fog.color * (fog.luminance + sunlight);
        let fogged = |distance: Option<f32>, color: Vec3| {
            let through = fog_through(fog, origin, way, distance);
            color * through + light * (1.0 - through)
        };
        // The farthest first.
        let mut met: Vec<(f32, Vec4)> = (patches.iter())
            .filter_map(|patch| Some((patch.met(origin, way)?, patch.color)))
            .collect();
        met.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut expected = fogged(None, clear);
        for (at, color) in met {
            expected = fogged(Some(at), color.truncate()) * color.w + expected * (1.0 - color.w);
        }
        let [r, g, b] = expected.to_array().map(encoded);
        let got = pixel_at(frame, size[0], [x, y]);
        let near = got
            .iter()
            .zip([r, g, b, 255])
            .all(|(&a, b)| a.abs_diff(b) <= 2);
        assert!(
            near,
            "pixel ({x}, {y}) shows {got:?} in {fog:?} from {viewpoint:?}, not {expected} \
             encoded, {:?}",
            [r, g, b]
        );
    }
}

/// A frame of `draws` and `canvas` in `fog`: its pixels.
#[expect(clippy::too_many_arguments, reason = "a frame's every part apart")]
fn fogged_frame(
    renderer: &mut Renderer,
    stores: &mut Stores,
    size: [u32; 2],
    viewpoint: Viewpoint,
    draws: &Draws,
    canvas: &Draws,
    fog: Fog,
    antialiasing: Antialiasing,
) -> Vec<u8> {
    let data = RenderData {
        fog: Some(fog),
        canvas,
        antialiasing,
        ..stores.data(filling(size), viewpoint, draws)
    };
    render_without_ui(renderer, data);
    frame_pixels(renderer)
}

/// Height fog dims and lights each pixel as a numeric integral says.
///
/// The fog is lit by its luminance and a sun's lobe. The cases:
///
/// - quads before and past a black wall;
/// - fog starting past the wall;
/// - looking up and down;
/// - orthographic;
/// - nothing opaque, with the canvas unfogged;
/// - antialiased;
/// - from 100 units above, at e^-100 of the floor's density.
fn fog_dims_and_lights_as_its_integral_says() {
    const SIZE: [u32; 2] = [64, 48];
    /// What's drawn on the engine's quad, across.
    const SIDE: f32 = 1.5;
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let black = Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        unlit: true,
        ..Material::default()
    };
    let black = stores.materials.add(&black);
    let model = MeshDraw::with_material(square, black, &stores.materials, &mut stores.shaders);
    let wall = Mat4::from_scale_rotation_translation(
        Vec3::new(60.0, 120.0, 1.0),
        Quat::IDENTITY,
        Vec3::new(-30.0, 0.0, -10.0),
    );
    let wall_patch = Patch {
        axis: 2,
        at: -10.0,
        least: Vec2::new(-60.0, -60.0),
        most: Vec2::new(0.0, 60.0),
        color: Vec4::new(0.0, 0.0, 0.0, 1.0),
    };
    let floor = facing_up(400.0, Vec3::ZERO);
    let floor_patch = Patch {
        axis: 1,
        at: 0.0,
        least: Vec2::splat(-200.0),
        most: Vec2::splat(200.0),
        color: Vec4::new(0.0, 0.0, 0.0, 1.0),
    };
    // Every texel inside a glyph's edges, so a glyph fills its quad.
    let field = stores
        .textures
        .add("field", [4, 4], vec![255; 64], Texels::Data);
    let field = field.expect("a field");
    let quads = [
        Vec3::new(-2.0, 1.2, -6.0),
        Vec3::new(2.0, 2.6, -12.0),
        Vec3::new(3.5, 1.0, -14.0),
        Vec3::new(1.5, 0.6, -16.0),
    ];
    // The circle half transparent, so what's behind it shows how many times it's fogged.
    let colors = [
        Vec4::new(0.9, 0.2, 0.1, 1.0),
        Vec4::new(0.2, 0.8, 0.3, 0.5),
        Vec4::new(0.3, 0.4, 0.9, 1.0),
        Vec4::new(0.9, 0.8, 0.2, 1.0),
    ];
    let patches: Vec<Patch> = (quads.iter().zip(colors))
        .map(|(&at, color)| Patch::facing(at, SIDE, color))
        .collect();
    // Draws `models`, the quads and, if `particle`, a particle. The particle is born alike each
    // frame, so it draws after a frame without it.
    let drawn = |stores: &mut Stores, models: &[Mat4], particle: bool| {
        let mut draws = Draws::default();
        for &placed in models {
            draws.push_draw(placed, &model, 0);
        }
        let placed = |at: Vec3| Mat4::from_translation(at) * Mat4::from_scale(Vec3::splat(SIDE));
        let [sprite, circle, glyph, particle_color] = colors;
        let sprite = Sprite {
            color: sprite,
            ..Sprite::default()
        };
        draws.push_sprite(placed(quads[0]), sprite);
        let circle = Circle {
            color: circle,
            thickness: 1.0,
            fade: 0.0,
        };
        draws.push_circle(&mut stores.shaders, placed(quads[1]), circle);
        let glyph = Glyph {
            color: glyph,
            field,
            rect: [Vec2::ZERO, Vec2::ONE],
            range: 4.0,
            grow: 0.0,
            softness: 0.0,
            under: None,
        };
        let glyphs = std::iter::once((placed(quads[2]), glyph, 0));
        draws.extend_glyphs(&mut stores.shaders, glyphs);
        if particle {
            let at = Mat4::from_translation(quads[3]);
            let emission = Emission {
                shape: EmitterShape::Point,
                speed: [0.0; 2],
                lifetime: [10.0; 2],
                spin: [0.0; 2],
                acceleration: Vec3::ZERO,
                drag: 0.0,
                size: [SIDE; 2],
                color: [particle_color; 2],
                texture: Some(Texture::WHITE),
                cells: [1, 1],
                additive: false,
                stretch: 0.0,
                softness: 0.0,
            };
            let births = Births {
                first: 0,
                count: 1,
                time: 0.0,
                every: 1.0,
                from: at,
                to: at,
                along: 0.0,
                step: 1.0 / 16.0,
            };
            draws.push_particles(Particles {
                id: 9,
                fresh: false,
                most: 64,
                now: 16.0,
                tick: 1.0 / 64.0,
                births,
                bursts: Bursts::none(at),
                emission,
            });
        }
        draws
    };
    let looking = Viewpoint {
        position: DVec3::new(0.0, 2.0, 0.0),
        projection: Projection::Perspective {
            fov: 1.0,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    let draws = drawn(&mut stores, &[wall], true);
    settle(&mut renderer, &mut stores, filling(SIZE), looking, &draws);
    let none = Draws::default();
    let low = Fog {
        density: 0.08,
        falloff: 0.3,
        height: 1.0,
        start: 10.5,
        opacity: 1.0,
        color: Vec3::ONE,
        luminance: 1.0,
        volume: 0.0,
        ..Fog::default()
    };
    let sunlit = Fog {
        density: 0.3,
        falloff: 0.15,
        height: 3.0,
        start: 0.0,
        opacity: 0.7,
        color: Vec3::new(1.0, 0.8, 0.6),
        luminance: 0.25,
        sun: 1.0,
        anisotropy: 0.5,
        volume: 0.0,
    };
    let to_sun = Vec3::new(1.0, 0.2, -1.0).normalize();
    let sun_light = RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: -to_sun,
        color: Vec3::splat(0.8),
        range: None,
        shadow_distance: None,
    };
    let sunlight = Some((sun_light.color, to_sun));
    let (unaliased, taa) = (Antialiasing::None, Antialiasing::Taa);
    let grid: Vec<[u32; 2]> = [8, 30, 56]
        .into_iter()
        .flat_map(|x| [1, 10, 20, 26, 34, 46].map(|y| [x, y]))
        .collect();
    // The grid's pixels, and those `viewpoint` sees `quads`' centers at.
    let seen = |viewpoint: &Viewpoint, quads: &[Vec3]| {
        let centers = quads.iter().map(|&at| pixel_of(*viewpoint, SIZE, at));
        grid.iter().copied().chain(centers).collect::<Vec<_>>()
    };
    let mut walled = vec![wall_patch];
    walled.extend_from_slice(&patches);
    // Fog lit and thinning about alike everywhere, through a volume reaching past the wall and
    // short of the farther quads, so its froxels hold what the pixels' ways would. The sun's share
    // is 1, which the volume's light takes for no shadows.
    let even = Fog {
        density: 0.12,
        falloff: 0.05,
        start: 2.0,
        anisotropy: 0.0,
        volume: 12.0,
        ..sunlit
    };
    // Through perspective, before and after its start, then lit by the sun too, then through a
    // volume.
    let pixels = seen(&looking, &quads);
    for (fog, sun) in [(low, None), (sunlit, sunlight), (even, sunlight)] {
        stores.lights = sun.map_or(Vec::new(), |_| vec![sun_light]);
        let (renderer, stores) = (&mut renderer, &mut stores);
        let frame = fogged_frame(
            renderer, stores, SIZE, looking, &draws, &none, fog, unaliased,
        );
        assert_fogged(&frame, SIZE, &looking, &fog, sun, &walled, &pixels);
    }
    // Antialiased, at pixels away from edges.
    let flat = [[8, 10], [8, 40], [56, 5], [56, 40]];
    for _ in 0..16 {
        let (renderer, stores) = (&mut renderer, &mut stores);
        fogged_frame(renderer, stores, SIZE, looking, &draws, &none, sunlit, taa);
    }
    let frame = frame_pixels(&mut renderer);
    assert_fogged(&frame, SIZE, &looking, &sunlit, sunlight, &walled, &flat);
    // Orthographic, looking a little up out of the fog. No particle, because a particle faces the
    // view.
    let orthographic = Viewpoint {
        rotation: Quat::from_rotation_x(0.3),
        projection: Projection::Orthographic {
            height: 12.0,
            near: 0.1,
            far: 100.0,
        },
        ..looking
    };
    let draws = drawn(&mut stores, &[wall], false);
    let frame = fogged_frame(
        &mut renderer,
        &mut stores,
        SIZE,
        orthographic,
        &draws,
        &none,
        sunlit,
        unaliased,
    );
    let pixels = seen(&orthographic, &quads[..3]);
    let flat_walled = &walled[..4];
    assert_fogged(
        &frame,
        SIZE,
        &orthographic,
        &sunlit,
        sunlight,
        flat_walled,
        &pixels,
    );
    // Nothing opaque, so the fog's pass fogs only the clear color. The canvas is unfogged.
    let draws = drawn(&mut stores, &[], true);
    let mut canvas = Draws::default();
    let cornered =
        Mat4::from_translation(Vec3::new(4.0, 4.0, 0.0)) * Mat4::from_scale(Vec3::splat(6.0));
    let orange = Vec4::new(0.8, 0.5, 0.2, 1.0);
    let sprite = Sprite {
        color: orange,
        ..Sprite::default()
    };
    canvas.push_sprite(cornered, sprite);
    let frame = fogged_frame(
        &mut renderer,
        &mut stores,
        SIZE,
        looking,
        &draws,
        &canvas,
        sunlit,
        unaliased,
    );
    let pixels = seen(&looking, &quads);
    assert_fogged(&frame, SIZE, &looking, &sunlit, sunlight, &patches, &pixels);
    let [r, g, b] = orange.truncate().to_array().map(encoded);
    let corner = pixel_at(&frame, SIZE[0], [4, SIZE[1] - 5]);
    assert!(
        close(corner, [r, g, b, 255]),
        "the canvas shows {corner:?} in fog"
    );
    // From 100 units above the fog's height, looking down on a floor at it.
    stores.lights.clear();
    let above = Viewpoint {
        position: DVec3::new(0.0, 100.0, 0.0),
        rotation: Quat::from_rotation_x(-FRAC_PI_2),
        ..looking
    };
    let high = Fog {
        density: 0.5,
        falloff: 1.0,
        height: 0.0,
        start: 0.0,
        opacity: 1.0,
        color: Vec3::ONE,
        luminance: 1.0,
        sun: 1.0,
        anisotropy: 0.0,
        volume: 0.0,
    };
    let mut draws = Draws::default();
    draws.push_draw(floor, &model, 0);
    let frame = fogged_frame(
        &mut renderer,
        &mut stores,
        SIZE,
        above,
        &draws,
        &none,
        high,
        unaliased,
    );
    let pixels = [[32, 24], [8, 8], [56, 40]];
    assert_fogged(&frame, SIZE, &above, &high, None, &[floor_patch], &pixels);
    shut_down(renderer);
}

/// Every kind of draw that fog fogs, under a sky and a shadowing sun.
///
/// Its particles are born in [`FoggedScene::settle`]'s last frame, so later frames at the same time
/// draw alike.
struct FoggedScene {
    renderer: Renderer,
    stores: Stores,
    viewport: Viewport,
    viewpoint: Viewpoint,
    /// Each with its transform and ID, the glass last.
    models: Vec<(Mat4, MeshDraw, u64)>,
}

impl FoggedScene {
    fn new(width: u32, height: u32) -> Self {
        let renderer = renderer(width, height);
        let mut stores = Stores::default();
        let [sky_width, sky_height] = [64, 32];
        let sky = sky_texture(&mut stores.textures, [sky_width, sky_height], |_, y| {
            let up = 1.0 - 2.0 * (y as f32 + 0.5) / sky_height as f32;
            if up > 0.0 {
                let pale = 1.0 - up;
                [0.25 + 0.5 * pale, 0.45 + 0.35 * pale, 0.9]
            } else {
                [0.1, 0.08, 0.06]
            }
        });
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 1.0,
            rotation: 0.0,
        });
        stores.lights = vec![RenderLight {
            kind: RenderLightKind::Directional,
            position: Vec3::ZERO,
            direction: -Vec3::new(0.6, 0.25, -1.0).normalize(),
            color: Vec3::new(3.0, 2.8, 2.4),
            range: None,
            shadow_distance: Some(60.0),
        }];
        let viewpoint = Viewpoint {
            position: DVec3::new(0.0, 1.2, 5.0),
            rotation: Quat::from_rotation_x(-0.08),
            projection: Projection::Perspective {
                fov: 0.9,
                near: 0.1,
            },
        };
        let viewport = filling([width, height]);
        let mut models = Vec::new();
        let mut model = |stores: &mut Stores, mesh, material: &Material, placed, id| {
            let material = stores.materials.add(material);
            let draw =
                MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders);
            models.push((placed, draw, id));
        };
        let square = model_square(&mut stores.meshes);
        let ground = Material {
            base_color: Vec4::new(0.5, 0.48, 0.45, 1.0),
            workflow: metallic(0.0, 0.9),
            ..Material::default()
        };
        let floor = facing_up(80.0, Vec3::new(0.0, 0.0, -20.0));
        model(&mut stores, square, &ground, floor, 1);
        let ball = sphere(&mut stores.meshes, 0.5, 16, 32);
        let colors = [
            Vec4::new(0.8, 0.2, 0.15, 1.0),
            Vec4::new(0.2, 0.6, 0.25, 1.0),
            Vec4::new(0.2, 0.3, 0.8, 1.0),
            Vec4::new(0.85, 0.75, 0.3, 1.0),
        ];
        for i in 0..8 {
            let material = Material {
                base_color: colors[i % colors.len()],
                workflow: metallic(0.0, 0.4),
                ..Material::default()
            };
            let side = if i % 2 == 0 { -1.3 } else { 1.3 };
            let at = Mat4::from_translation(Vec3::new(side, 0.5, -3.0 * i as f32));
            model(&mut stores, ball, &material, at, 2 + i as u64);
        }
        let glass = Material {
            base_color: Vec4::new(0.6, 0.8, 1.0, 0.35),
            workflow: metallic(0.0, 0.1),
            alpha: AlphaMode::Blend,
            double_sided: true,
            ..Material::default()
        };
        let pane = Mat4::from_scale_rotation_translation(
            Vec3::new(1.2, 1.2, 1.0),
            Quat::IDENTITY,
            Vec3::new(0.3, 0.9, 1.5),
        );
        model(&mut stores, square, &glass, pane, 20);
        Self {
            renderer,
            stores,
            viewport,
            viewpoint,
            models,
        }
    }

    /// Its models, the glass last, then the rest; the particles' births if `born`.
    fn draws(&mut self, born: bool) -> Draws {
        let stores = &mut self.stores;
        let mut draws = Draws::default();
        for (placed, draw, id) in &self.models {
            draws.push_draw(*placed, draw, *id);
        }
        draws.push_sprite(
            Mat4::from_translation(Vec3::new(-2.5, 1.5, -10.0)),
            Sprite {
                color: Vec4::new(1.0, 0.9, 0.3, 0.8),
                ..Sprite::default()
            },
        );
        let circle = Circle {
            color: Vec4::new(0.9, 0.3, 0.9, 0.9),
            ..Circle::default()
        };
        let far =
            Mat4::from_translation(Vec3::new(2.6, 1.4, -14.0)) * Mat4::from_scale(Vec3::splat(1.5));
        draws.push_circle(&mut stores.shaders, far, circle);
        let at = Mat4::from_translation(Vec3::new(-0.2, 0.2, -2.5));
        let disc = Emission {
            shape: EmitterShape::Cone {
                angle: 0.3,
                radius: 0.05,
            },
            speed: [2.0, 2.6],
            lifetime: [1.0, 1.2],
            spin: [0.0; 2],
            acceleration: Vec3::new(0.0, -3.0, 0.0),
            drag: 0.2,
            size: [0.25, 0.12],
            color: [
                Vec4::new(1.0, 0.5, 0.15, 0.9),
                Vec4::new(1.0, 0.2, 0.05, 0.0),
            ],
            texture: None,
            cells: [1, 1],
            additive: false,
            stretch: 0.0,
            softness: 0.0,
        };
        let births = if born {
            Births {
                first: 0,
                count: 65,
                time: 0.0,
                every: 0.25,
                from: at,
                to: at,
                along: 0.0,
                step: 0.25 / 16.0,
            }
        } else {
            Births::none(at)
        };
        draws.push_particles(Particles {
            id: 30,
            fresh: false,
            most: 96,
            now: 16.0,
            tick: 1.0 / 64.0,
            births,
            bursts: Bursts::none(at),
            emission: disc,
        });
        draws
    }

    /// Its pixels in `fog`, its particles born in an earlier frame.
    fn render(&mut self, fog: Option<Fog>) -> Vec<u8> {
        let draws = self.draws(false);
        let data = RenderData {
            fog,
            tonemapper: Tonemapper::PbrNeutral,
            ..self.stores.data(self.viewport, self.viewpoint, &draws)
        };
        render_without_ui(&mut self.renderer, data);
        frame_pixels(&mut self.renderer)
    }

    /// Settles it, and has a frame give its particles their births.
    fn settle(&mut self) {
        let (viewport, viewpoint) = (self.viewport, self.viewpoint);
        let draws = self.draws(false);
        settle(
            &mut self.renderer,
            &mut self.stores,
            viewport,
            viewpoint,
            &draws,
        );
        let draws = self.draws(true);
        let data = self.stores.data(viewport, viewpoint, &draws);
        render_without_ui(&mut self.renderer, data);
    }
}

/// Fog of no density or opacity draws [`FoggedScene`] as no fog.
///
/// Fog of no opacity still runs the fog's pass. Fog that takes light changes the scene. The same
/// holds with ambient occlusion, with the sky fogged alike. Frames are compared 8 apart with it,
/// because a still view cycles 8 frames' noise, and 2 apart without. So each fogged frame follows
/// one without fog, and its volume starts afresh, with nothing to blend into.
fn fog_of_no_density_or_opacity_changes_nothing() {
    const SIZE: [u32; 2] = [96, 64];
    let mut scene = FoggedScene::new(SIZE[0], SIZE[1]);
    scene.settle();
    let thin = Fog {
        density: 0.0,
        ..Fog::default()
    };
    let clear = Fog {
        density: 0.5,
        opacity: 0.0,
        ..Fog::default()
    };
    let foggy = Fog {
        density: 0.5,
        ..Fog::default()
    };
    // The frame `apart` frames from now, in `fog`, those before it without.
    let later = |scene: &mut FoggedScene, apart: usize, fog| {
        for _ in 1..apart {
            scene.render(None);
        }
        scene.render(fog)
    };
    let mut fogged = Vec::new();
    for occlusion in [None, Some(AmbientOcclusion::default())] {
        scene.stores.ambient_occlusion = occlusion;
        let apart = if occlusion.is_some() {
            for _ in 0..128 {
                scene.render(None);
            }
            8
        } else {
            2
        };
        let without = scene.render(None);
        for (name, fog) in [("no density", thin), ("no opacity", clear)] {
            assert!(
                later(&mut scene, apart, Some(fog)) == without,
                "fog of {name} changes what's drawn, with ambient occlusion {occlusion:?}"
            );
        }
        let frame = later(&mut scene, apart, Some(foggy));
        assert!(
            frame != without,
            "fog changes nothing, with ambient occlusion {occlusion:?}"
        );
        fogged.push(frame);
    }
    for x in [10, 48, 86] {
        let [without, with] =
            [&fogged[0], &fogged[1]].map(|frame| pixel_at(frame, SIZE[0], [x, 2]));
        assert!(
            close(with, without),
            "the fogged sky shows {with:?} with ambient occlusion, {without:?} without"
        );
    }
    shut_down(scene.renderer);
}

/// [`FoggedScene`] in a low height fog against its reference image.
fn fogged_scenes_match_their_reference() {
    const WIDTH: u32 = 200;
    const HEIGHT: u32 = 112;
    let mut scene = FoggedScene::new(WIDTH, HEIGHT);
    scene.settle();
    let fog = Fog {
        density: 0.06,
        falloff: 0.5,
        height: 0.0,
        start: 0.0,
        opacity: 1.0,
        color: Vec3::ONE,
        luminance: 1.0,
        sun: 1.0,
        anisotropy: 0.65,
        volume: 0.0,
    };
    scene.render(Some(fog));
    check(scene.renderer, "fog", WIDTH, HEIGHT);
}

/// Black models in fog lit by a sun alone: a roof with a slot along the view, a floor and a wall
/// ahead, `along` the sun's way.
fn under_a_slotted_roof(stores: &mut Stores) -> Draws {
    let (mut draws, model) = a_floor_and_a_wall(stores);
    let turned = Quat::from_rotation_x(-FRAC_PI_2);
    // The roof's halves, 10 up, 2 apart, from behind the eye to past the wall.
    for x in [-10.5, 10.5] {
        let half = Vec3::new(19.0, 50.0, 1.0);
        let at = Vec3::new(x, 10.0, -20.0);
        draws.push_draw(
            Mat4::from_scale_rotation_translation(half, turned, at),
            &model,
            0,
        );
    }
    draws
}

/// `under_a_slotted_roof` without its roof: a black floor, and a black wall 30 along -Z. Their
/// model draws them, unlit.
fn a_floor_and_a_wall(stores: &mut Stores) -> (Draws, MeshDraw) {
    let square = model_square(&mut stores.meshes);
    let black = Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        unlit: true,
        ..Material::default()
    };
    let black = stores.materials.add(&black);
    let model = MeshDraw::with_material(square, black, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(100.0, Vec3::new(0.0, 0.0, -20.0)), &model, 0);
    let wall = Vec3::new(0.0, 5.0, -30.0);
    let wall =
        Mat4::from_scale_rotation_translation(Vec3::new(60.0, 20.0, 1.0), Quat::IDENTITY, wall);
    draws.push_draw(wall, &model, 0);
    (draws, model)
}

/// Fog under a roof with a slot along the view, lit by a sun from above alone, takes its shadows.
///
/// The air under the slot shows brighter than the air in the roof's shade beside it. With no
/// volume, the fog takes no shadows, and the two show alike.
fn fog_takes_the_suns_shadows() {
    const SIZE: [u32; 2] = [96, 64];
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let draws = under_a_slotted_roof(&mut stores);
    let mut sun = sun(Vec3::new(0.05, -1.0, 0.02), Some(60.0));
    sun.color = Vec3::splat(8.0);
    stores.lights = vec![sun];
    let looking = Viewpoint {
        position: DVec3::new(0.0, 4.0, 0.0),
        projection: Projection::Perspective {
            fov: 1.0,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    settle(&mut renderer, &mut stores, filling(SIZE), looking, &draws);
    let fog = Fog {
        density: 0.1,
        falloff: 0.0,
        luminance: 0.0,
        anisotropy: 0.0,
        ..Fog::default()
    };
    let none = Draws::default();
    let unaliased = Antialiasing::None;
    let mut fogged = |fog| {
        let (renderer, stores) = (&mut renderer, &mut stores);
        fogged_frame(
            renderer, stores, SIZE, looking, &draws, &none, fog, unaliased,
        )
    };
    let shafted = fogged(fog);
    let unshadowed = fogged(Fog { volume: 0.0, ..fog });
    // Along the slot, and a quarter of the view to its left, at the eye's height.
    let (slot, shade) = ([48, 32], [24, 32]);
    let [lit, dark] = [slot, shade].map(|at| pixel_at(&shafted, SIZE[0], at));
    assert!(
        dark[0] + 40 < lit[0],
        "the air under the slot shows {lit:?}, too near the shaded air's {dark:?}"
    );
    let [open, beside] = [slot, shade].map(|at| pixel_at(&unshadowed, SIZE[0], at));
    assert!(
        close(open, beside),
        "without a volume, the air under the slot shows {open:?}, unlike the air beside's \
         {beside:?}"
    );
    shut_down(renderer);
}

/// Fog lit by its luminance alone, as if by a sky, in `under_a_slotted_roof` from 4 up: its pixels
/// after `frames` frames, without the roof's halves if not `roofed`.
fn sky_lit_under_a_slotted_roof(fog: Fog, roofed: bool, frames: usize) -> Vec<u8> {
    const SIZE: [u32; 2] = [96, 64];
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let draws = if roofed {
        under_a_slotted_roof(&mut stores)
    } else {
        a_floor_and_a_wall(&mut stores).0
    };
    let looking = Viewpoint {
        position: DVec3::new(0.0, 4.0, 0.0),
        projection: Projection::Perspective {
            fov: 1.0,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    settle(&mut renderer, &mut stores, filling(SIZE), looking, &draws);
    let none = Draws::default();
    let mut frame = Vec::new();
    for _ in 0..frames {
        let (renderer, stores) = (&mut renderer, &mut stores);
        frame = fogged_frame(
            renderer,
            stores,
            SIZE,
            looking,
            &draws,
            &none,
            fog,
            Antialiasing::None,
        );
    }
    shut_down(renderer);
    frame
}

/// Fog under a roof takes none of the sky's light.
///
/// In one frame, the air in the roof's shade shows darker than the air under its slot, lit by the
/// fog's luminance alone. With no volume, the fog takes the whole sky's light everywhere, and the
/// two show alike.
///
/// The fog starts 3 away: nearer, the shade's pixel's way still lies under the slot, so it would
/// show air that sees the sky. The fog is dense enough that the wall's distance, which differs
/// between the two pixels, changes nothing.
fn fog_under_a_roof_takes_none_of_the_skys_light() {
    const WIDTH: u32 = 96;
    let fog = Fog {
        density: 0.2,
        falloff: 0.0,
        start: 3.0,
        luminance: 1.0,
        anisotropy: 0.0,
        ..Fog::default()
    };
    let covered = sky_lit_under_a_slotted_roof(fog, true, 1);
    let uncovered = sky_lit_under_a_slotted_roof(Fog { volume: 0.0, ..fog }, true, 1);
    // Along the slot, and a quarter of the view to its left, at the eye's height.
    let (slot, shade) = ([48, 32], [24, 32]);
    let [open, dark] = [slot, shade].map(|at| pixel_at(&covered, WIDTH, at));
    assert!(
        u16::from(dark[0]) + 40 < u16::from(open[0]),
        "the air under the slot shows {open:?}, too near the covered air's {dark:?}"
    );
    let [open, beside] = [slot, shade].map(|at| pixel_at(&uncovered, WIDTH, at));
    assert!(
        close(open, beside),
        "without a volume, the air under the slot shows {open:?}, unlike the covered air's \
         {beside:?}"
    );
}

/// The air under a slot in a roof takes the share of the sky's light that the slot shows.
///
/// After 32 still frames, the air along the slot, in linear light, shows between half and twice
/// that share of what it shows without the roof: 2·atan(1/6)/π = 0.105, for a slot 2 wide 6 above
/// the eye. Air seen as open would show it whole.
fn a_slot_lets_in_less_of_the_sky_than_the_open() {
    const WIDTH: u32 = 96;
    let fog = Fog {
        density: 0.1,
        falloff: 0.0,
        luminance: 1.0,
        anisotropy: 0.0,
        ..Fog::default()
    };
    let [slotted, open] = [true, false].map(|roofed| {
        let frame = sky_lit_under_a_slotted_roof(fog, roofed, 32);
        pixel_at(&frame, WIDTH, [48, 32])
    });
    let share = decoded(slotted[0]) / decoded(open[0]);
    let slot = 2.0 * math::libm::atanf(1.0 / 6.0) / PI;
    assert!(
        (slot / 2.0..=slot * 2.0).contains(&share),
        "the air under the slot shows {slotted:?}, {share} of the open's {open:?}, not near {slot}"
    );
}

/// Fog's shafts settle in a still view: after 32 frames, each frame shows within 3 levels of the one
/// before, though each moves the points its froxels are lit at. So does the sky's light it takes
/// under a slotted roof, within 5, though each frame also turns the ways each point looks for the
/// sky.
///
/// The shafts' edges run along the view, so every slice of a pixel's way crosses them. Without
/// blending into the frames before, frames differ there by up to 20 levels. The cover's edges do
/// the same to the sky's light, and froxels this large reach above the roof. So the sky's light
/// flickers by the froxels' points as the shafts do, by up to 5 levels over frames 20 to 33. The
/// ways add nothing to that: 16 fixed ways each frame flickered by up to 4, as 6 turned ones do.
fn volumetric_fog_settles_in_a_still_view() {
    const SIZE: [u32; 2] = [96, 64];
    let fog = Fog {
        density: 0.1,
        falloff: 0.0,
        luminance: 0.0,
        anisotropy: 0.0,
        ..Fog::default()
    };
    let mut sun = sun(Vec3::new(0.05, -1.0, 0.02), Some(60.0));
    sun.color = Vec3::splat(8.0);
    let sky_lit = Fog {
        luminance: 1.0,
        ..fog
    };
    let cases = [
        ("the sun", vec![sun], fog, 3),
        ("the sky", Vec::new(), sky_lit, 5),
    ];
    for (name, lights, fog, bound) in cases {
        let mut renderer = renderer(SIZE[0], SIZE[1]);
        let mut stores = Stores::default();
        let draws = under_a_slotted_roof(&mut stores);
        stores.lights = lights;
        let looking = Viewpoint {
            position: DVec3::new(0.0, 4.0, 0.0),
            projection: Projection::Perspective {
                fov: 1.0,
                near: 0.1,
            },
            ..Viewpoint::default()
        };
        settle(&mut renderer, &mut stores, filling(SIZE), looking, &draws);
        let none = Draws::default();
        let frames: Vec<Vec<u8>> = (0..34)
            .map(|_| {
                let (renderer, stores) = (&mut renderer, &mut stores);
                fogged_frame(
                    renderer,
                    stores,
                    SIZE,
                    looking,
                    &draws,
                    &none,
                    fog,
                    Antialiasing::None,
                )
            })
            .collect();
        for (number, pair) in (32..).zip(frames[32..].windows(2)) {
            let most = (pair[0].iter().zip(&pair[1]))
                .map(|(a, b)| a.abs_diff(*b))
                .max()
                .unwrap_or(0);
            assert!(
                most <= bound,
                "lit by {name}, frame {number} differs from the one before by up to {most} levels"
            );
        }
        shut_down(renderer);
    }
}

/// A tool's viewport turning shows what a camera turning shows: the fog's volume and ambient
/// occlusion keep their histories through the viewport's cuts, as TAA does.
///
/// [`FoggedScene`] turns a little each frame, in a fog with a volume or under ambient occlusion.
/// Seen from the viewport, which cuts with every move, its last frame matches the camera's. Cut to
/// each frame from the camera, it differs, because both histories go.
fn the_viewport_turning_keeps_the_fog_and_occlusion_histories() {
    const SIZE: [u32; 2] = [96, 64];
    const FRAMES: usize = 16;
    let fog = Fog {
        density: 0.06,
        falloff: 0.5,
        luminance: 1.0,
        ..Fog::default()
    };
    // The turn's last frame, each frame cut to or not, from the viewport or not.
    let turned = |fog: Option<Fog>, occlusion, cut: bool, from_viewport: bool| {
        let mut scene = FoggedScene::new(SIZE[0], SIZE[1]);
        scene.stores.ambient_occlusion = occlusion;
        scene.settle();
        let draws = scene.draws(false);
        let start = scene.viewpoint;
        for frame in 0..FRAMES {
            let viewpoint = Viewpoint {
                rotation: Quat::from_rotation_y(0.01 * frame as f32) * start.rotation,
                ..start
            };
            let data = RenderData {
                fog,
                cut,
                from_viewport,
                ..scene.stores.data(scene.viewport, viewpoint, &draws)
            };
            render_without_ui(&mut scene.renderer, data);
        }
        let pixels = frame_pixels(&mut scene.renderer);
        shut_down(scene.renderer);
        pixels
    };
    let cases = [
        ("the fog's volume", Some(fog), None),
        ("ambient occlusion", None, Some(AmbientOcclusion::default())),
    ];
    for (name, fog, occlusion) in cases {
        let moved = turned(fog, occlusion, false, false);
        assert!(
            turned(fog, occlusion, true, true) == moved,
            "{name} forgets its history as the viewport turns"
        );
        assert!(
            turned(fog, occlusion, true, false) != moved,
            "{name} turns alike when cut to, so the test tests nothing"
        );
    }
}

/// A lamp in fog in the dark lights the air round it.
///
/// The air the lamp is seen through shows brighter than the air a quarter of the view aside. With
/// no volume, lamps light no fog, and the two show alike.
fn lamps_light_the_fog_round_them() {
    const SIZE: [u32; 2] = [96, 64];
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let black = Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        unlit: true,
        ..Material::default()
    };
    let black = stores.materials.add(&black);
    let model = MeshDraw::with_material(square, black, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    let wall = Vec3::new(0.0, 2.0, -20.0);
    let wall =
        Mat4::from_scale_rotation_translation(Vec3::new(80.0, 60.0, 1.0), Quat::IDENTITY, wall);
    draws.push_draw(wall, &model, 0);
    stores.lights = vec![RenderLight {
        kind: RenderLightKind::Point,
        position: Vec3::new(0.0, 2.0, -8.0),
        direction: Vec3::NEG_Z,
        color: Vec3::splat(40.0),
        range: Some(8.0),
        shadow_distance: None,
    }];
    let looking = Viewpoint {
        position: DVec3::new(0.0, 2.0, 0.0),
        projection: Projection::Perspective {
            fov: 1.0,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    settle(&mut renderer, &mut stores, filling(SIZE), looking, &draws);
    let fog = Fog {
        density: 0.1,
        falloff: 0.0,
        luminance: 0.0,
        anisotropy: 0.0,
        ..Fog::default()
    };
    let none = Draws::default();
    let mut fogged = |fog| {
        let (renderer, stores) = (&mut renderer, &mut stores);
        fogged_frame(
            renderer,
            stores,
            SIZE,
            looking,
            &draws,
            &none,
            fog,
            Antialiasing::None,
        )
    };
    let lit = fogged(fog);
    let unlit = fogged(Fog { volume: 0.0, ..fog });
    let (through, aside) = ([48, 32], [24, 32]);
    let [near, far] = [through, aside].map(|at| pixel_at(&lit, SIZE[0], at));
    assert!(
        far[0] + 40 < near[0],
        "the air through the lamp shows {near:?}, too near the air aside's {far:?}"
    );
    let [near, far] = [through, aside].map(|at| pixel_at(&unlit, SIZE[0], at));
    assert!(
        close(near, far),
        "without a volume, the air through the lamp shows {near:?}, unlike the air aside's {far:?}"
    );
    shut_down(renderer);
}

/// A sprite just before a wall, of its color, fogs as the wall behind it does.
///
/// Within the volume, the sun lights the fog though its share is 0, which only the closed form
/// takes. So a sprite fogged by the closed form would show darker than the wall beside it.
fn a_sprite_fogs_as_what_is_behind_it() {
    const SIZE: [u32; 2] = [64, 48];
    let mut renderer = renderer(SIZE[0], SIZE[1]);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let gray = Material {
        base_color: Vec4::new(0.3, 0.3, 0.3, 1.0),
        unlit: true,
        ..Material::default()
    };
    let gray = stores.materials.add(&gray);
    let model = MeshDraw::with_material(square, gray, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    let wall = Vec3::new(0.0, 2.0, -12.0);
    let wall =
        Mat4::from_scale_rotation_translation(Vec3::new(40.0, 30.0, 1.0), Quat::IDENTITY, wall);
    draws.push_draw(wall, &model, 0);
    let sprite = Sprite {
        color: Vec4::new(0.3, 0.3, 0.3, 1.0),
        ..Sprite::default()
    };
    let placed =
        Mat4::from_translation(Vec3::new(0.0, 2.0, -11.95)) * Mat4::from_scale(Vec3::splat(3.0));
    draws.push_sprite(placed, sprite);
    let mut sun = sun(Vec3::new(1.0, -0.5, -1.0), None);
    sun.color = Vec3::splat(8.0);
    stores.lights = vec![sun];
    let looking = Viewpoint {
        position: DVec3::new(0.0, 2.0, 0.0),
        projection: Projection::Perspective {
            fov: 1.0,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    settle(&mut renderer, &mut stores, filling(SIZE), looking, &draws);
    let fog = Fog {
        density: 0.08,
        falloff: 0.0,
        luminance: 0.1,
        sun: 0.0,
        anisotropy: 0.0,
        ..Fog::default()
    };
    let none = Draws::default();
    let (renderer_, stores_) = (&mut renderer, &mut stores);
    let frame = fogged_frame(
        renderer_,
        stores_,
        SIZE,
        looking,
        &draws,
        &none,
        fog,
        Antialiasing::None,
    );
    // The sprite's middle, and the wall a little left of its edge, which is 8 pixels away.
    let [sprite, wall] = [[32, 24], [20, 24]].map(|at| pixel_at(&frame, SIZE[0], at));
    let unfogged = encoded(0.3);
    assert!(
        wall[0] > unfogged + 20,
        "the wall shows {wall:?}, too near its unfogged {unfogged}: the sun doesn't light the fog"
    );
    assert!(
        sprite.iter().zip(wall).all(|(&a, b)| a.abs_diff(b) <= 3),
        "the sprite shows {sprite:?}, unlike the wall behind's {wall:?}"
    );
    shut_down(renderer);
}

/// The unit way toward a sun `elevation` above the horizon, `azimuth` round from -Z toward +X.
fn toward_sun(elevation: f32, azimuth: f32) -> Vec3 {
    let (sin, cos) = (math::libm::sinf, math::libm::cosf);
    Vec3::new(
        cos(elevation) * sin(azimuth),
        sin(elevation),
        -cos(elevation) * cos(azimuth),
    )
}

/// Earth's atmosphere at noon and sunset, against their references.
///
/// The view is from 2 m up, under 120,000 lux outside the air. Noon shows a blue sky, paler low.
/// Sunset shows an orange glow, red dim light and bluer ambient light. Ambient occlusion darkens
/// the atmosphere's light, like an image sky's.
fn atmospheres_match_their_references() {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 108;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores {
        atmosphere: Some(Atmosphere::EARTH),
        ..Stores::default()
    };
    let square = model_square(&mut stores.meshes);
    let sphere = sphere(&mut stores.meshes, 0.5, 24, 48);
    let [gray, red, gold, white] = [
        (Vec4::new(0.5, 0.5, 0.5, 1.0), 0.0, 0.9),
        (Vec4::new(0.8, 0.1, 0.1, 1.0), 0.0, 0.3),
        (Vec4::new(1.0, 0.78, 0.34, 1.0), 1.0, 0.25),
        (Vec4::ONE, 0.0, 1.0),
    ]
    .map(|(color, metal, roughness)| {
        stores.materials.add(&Material {
            base_color: color,
            workflow: metallic(metal, roughness),
            ..Material::default()
        })
    });
    let mut draw = |mesh, material| {
        MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders)
    };
    let floor = draw(square, gray);
    let plastic = draw(sphere, red);
    let metal = draw(sphere, gold);
    let rough = draw(sphere, white);
    // A wall facing the view, as the square faces +Z.
    let wall = draw(square, white);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(20_000.0, Vec3::ZERO), &floor, 0);
    for (x, draw) in [(-1.3, &plastic), (0.0, &metal), (1.3, &rough)] {
        let at = Vec3::new(x, 0.5, -4.0 - x.abs() * 0.5);
        draws.push_draw(Mat4::from_translation(at), draw, 0);
    }
    let tall = Mat4::from_scale_rotation_translation(
        Vec3::new(60.0, 160.0, 1.0),
        Quat::IDENTITY,
        Vec3::new(-150.0, 80.0, -600.0),
    );
    draws.push_draw(tall, &wall, 0);
    let viewport = filling([WIDTH, HEIGHT]);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 2.0, 0.0),
        rotation: Quat::from_rotation_x(0.12),
        projection: Projection::Perspective {
            fov: 1.3,
            near: 0.1,
        },
    };
    let skies = [
        ("atmosphere_noon", toward_sun(1.1, -0.9), 15.0),
        ("atmosphere_sunset", toward_sun(0.03, 0.3), 12.0),
    ];
    for (name, to_sun, ev100) in skies {
        stores.lights = vec![RenderLight {
            color: Vec3::splat(120_000.0),
            ..sun(-to_sun, Some(30.0))
        }];
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let data = RenderData {
            tonemapper: Tonemapper::PbrNeutral,
            exposure: 1.0 / (1.2 * math::libm::exp2f(ev100)),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let plain = frame_pixels(&mut renderer);
        compare(name, WIDTH, HEIGHT, &plain);
        // With ambient occlusion.
        let data = RenderData {
            tonemapper: Tonemapper::PbrNeutral,
            exposure: 1.0 / (1.2 * math::libm::exp2f(ev100)),
            ambient_occlusion: Some(AmbientOcclusion::default()),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let occluded = frame_pixels(&mut renderer);
        let darker = (plain.iter().zip(&occluded))
            .filter(|(was, now)| now < was)
            .count();
        assert!(
            darker > 100,
            "{name}: ambient occlusion darkened {darker} channels"
        );
    }
    shut_down(renderer);
}

/// The paper's optical depth from `height` m up along zenith cosine `mu`, of Rayleigh, Mie and
/// ozone extinction in millionths per meter, by 20,000 midpoints.
fn optical_depth(height: f32, mu: f32) -> Vec3 {
    let (ground, top) = (6_360_000.0_f64, 6_460_000.0_f64);
    let earth = Atmosphere::EARTH;
    let from = ground + f64::from(height);
    let mu = f64::from(mu);
    // To where the way leaves the atmosphere's top.
    let reach = -from * mu + (from * from * (mu * mu - 1.0) + top * top).sqrt();
    let steps = 20_000;
    let step = reach / f64::from(steps);
    let mut depth = [0.0_f64; 3];
    for i in 0..steps {
        let t = (f64::from(i) + 0.5) * step;
        let radius = (from * from + t * t + 2.0 * from * t * mu).sqrt();
        let up = (radius - ground) / 1000.0;
        let rayleigh = math::libm::exp(-up / 8.0);
        let mie = math::libm::exp(-up / 1.2);
        let ozone = (1.0 - (up - 25.0).abs() / 15.0).clamp(0.0, 1.0);
        for (channel, depth) in depth.iter_mut().enumerate() {
            let haze = f64::from(earth.mie + earth.mie_absorption);
            *depth += (f64::from(earth.rayleigh[channel]) * rayleigh
                + haze * mie
                + f64::from(earth.ozone[channel]) * ozone)
                * 1.0e-6
                * step;
        }
    }
    Vec3::new(depth[0] as f32, depth[1] as f32, depth[2] as f32)
}

/// The sun's disk shows the paper's transmittance, which the GPU's table holds.
///
/// The sun has luminance 1 outside the air. It is seen from 1 km up, 0°, 60° and 85° from the
/// zenith.
fn the_suns_disk_shows_the_transmittance() {
    const SIZE: u32 = 4;
    let mut renderer = renderer(SIZE, SIZE);
    let earth = Atmosphere::EARTH;
    let mut stores = Stores {
        atmosphere: Some(earth),
        ..Stores::default()
    };
    let half = earth.sun_size / 2.0;
    let solid_angle = 2.0 * PI * (1.0 - math::libm::cosf(half));
    let draws = Draws::default();
    let viewport = filling([SIZE, SIZE]);
    for zenith in [0.0_f32, 60.0, 85.0] {
        let to_sun = toward_sun(FRAC_PI_2 - math::to_radians(zenith), 0.0);
        stores.lights = vec![RenderLight {
            color: Vec3::splat(solid_angle),
            ..sun(-to_sun, None)
        }];
        let viewpoint = Viewpoint {
            position: DVec3::new(0.0, 1000.0, 0.0),
            rotation: Quat::from_rotation_arc(Vec3::NEG_Z, to_sun),
            projection: Projection::Perspective {
                fov: half / 2.0,
                near: 0.5,
            },
        };
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let depth = optical_depth(1000.0, to_sun.y);
        let through = [depth.x, depth.y, depth.z].map(|depth| math::libm::expf(-depth));
        let got = pixel_at(&frame_pixels(&mut renderer), SIZE, [SIZE / 2, SIZE / 2]);
        let [r, g, b] = through.map(encoded);
        let near = (got.iter().zip([r, g, b, 255])).all(|(&got, want)| got.abs_diff(want) <= 2);
        assert!(
            near,
            "{zenith}° from the zenith, the sun's disk shows {got:?}, not the transmittance \
             {through:?} encoded, {:?}",
            [r, g, b]
        );
    }
    shut_down(renderer);
}

/// Integrates a level way from 2 m up, `far` m through the paper's atmosphere.
///
/// It sums 20,000 midpoints in doubles, and returns:
///
/// - the mean transmittance;
/// - single scattering from a zenith sun of 1;
/// - the ground's light, of its albedo, from half of every way round, at any phase.
fn level_way(far: f32) -> (f32, Vec3, Vec3) {
    let (ground, earth) = (6_360_000.0_f64, Atmosphere::EARTH);
    let from = ground + 2.0;
    let steps = 20_000;
    let step = f64::from(far) / f64::from(steps);
    let down = optical_depth(2.0, 1.0);
    let anisotropy = f64::from(earth.mie_anisotropy);
    let albedo = f64::from(earth.ground_albedo.x);
    let rayleigh_phase = 3.0 / (16.0 * std::f64::consts::PI);
    let mie_phase = (1.0 - anisotropy * anisotropy)
        / (4.0 * std::f64::consts::PI * math::libm::pow(1.0 + anisotropy * anisotropy, 1.5));
    let mut depth = [0.0_f64; 3];
    let (mut from_sun, mut from_ground) = ([0.0_f64; 3], [0.0_f64; 3]);
    for i in 0..steps {
        let t = (f64::from(i) + 0.5) * step;
        let up = ((from * from + t * t).sqrt() - ground) / 1000.0;
        let rayleigh = math::libm::exp(-up / 8.0);
        let mie = math::libm::exp(-up / 1.2);
        let ozone = (1.0 - (up - 25.0).abs() / 15.0).clamp(0.0, 1.0);
        for channel in 0..3 {
            let haze = f64::from(earth.mie + earth.mie_absorption);
            let extinction = (f64::from(earth.rayleigh[channel]) * rayleigh
                + haze * mie
                + f64::from(earth.ozone[channel]) * ozone)
                * 1.0e-6;
            let through = math::libm::exp(-depth[channel] - extinction * step / 2.0);
            let sunlit = math::libm::exp(-f64::from(down[channel]));
            let (rayleigh, mie) = (
                f64::from(earth.rayleigh[channel]) * 1.0e-6 * rayleigh,
                f64::from(earth.mie) * 1.0e-6 * mie,
            );
            let phased = rayleigh * rayleigh_phase + mie * mie_phase;
            // From below, half of every way round, whatever the phase function.
            let ground = albedo / std::f64::consts::PI * sunlit * 0.5 * (rayleigh + mie);
            from_sun[channel] += through * phased * sunlit * step;
            from_ground[channel] += through * ground * step;
            depth[channel] += extinction * step;
        }
    }
    let mean = depth
        .iter()
        .map(|depth| math::libm::exp(-depth))
        .sum::<f64>()
        / 3.0;
    let light = |light: [f64; 3]| Vec3::from_array(light.map(|light| light as f32));
    (mean as f32, light(from_sun), light(from_ground))
}

/// The haze dims and lights walls 5 and 20 km off, seen from 2 m up.
///
/// - An emissive wall under a set sun shows the paper's mean transmittance within 8%.
/// - A black wall under a zenith sun shows in-scattering that is bluer and brighter farther. The
///   in-scattering is above single scattering, but within a tenth past single scattering plus the
///   ground's light, as the paper's multiple scattering holds it.
fn the_haze_dims_and_lights_what_is_far() {
    const SIZE: u32 = 4;
    const SUN: f32 = 120_000.0;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores {
        atmosphere: Some(Atmosphere::EARTH),
        ..Stores::default()
    };
    let square = model_square(&mut stores.meshes);
    let [glowing, black] = [
        Material {
            base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
            workflow: metallic(0.0, 1.0),
            emissive: Vec3::ONE,
            ..Material::default()
        },
        // A black metal reflects nothing either way.
        Material {
            base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
            workflow: metallic(1.0, 1.0),
            ..Material::default()
        },
    ]
    .map(|material| {
        let material = stores.materials.add(&material);
        MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders)
    });
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 2.0, 0.0),
        rotation: Quat::IDENTITY,
        projection: Projection::Perspective {
            fov: 0.05,
            near: 0.5,
        },
    };
    let mut shows = |stores: &mut Stores, wall: &MeshDraw, far: f32, exposure: f32| {
        let mut draws = Draws::default();
        let placed = Mat4::from_scale_rotation_translation(
            Vec3::new(far, far, 1.0),
            Quat::IDENTITY,
            Vec3::new(0.0, 2.0, -far),
        );
        draws.push_draw(placed, wall, 0);
        settle(&mut renderer, stores, viewport, viewpoint, &draws);
        let data = RenderData {
            exposure,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let pixel = pixel_at(&frame_pixels(&mut renderer), SIZE, [SIZE / 2, SIZE / 2]);
        Vec3::from_array([pixel[0], pixel[1], pixel[2]].map(decoded))
    };
    let mut lights = Vec::new();
    for far in [5000.0, 20_000.0] {
        let (through, from_sun, from_ground) = level_way(far);
        stores.lights = vec![RenderLight {
            color: Vec3::splat(SUN),
            ..sun(-toward_sun(-0.5, 0.0), None)
        }];
        let shown = shows(&mut stores, &glowing, far, 1.0);
        let mean = shown.element_sum() / 3.0;
        assert!(
            (mean / through - 1.0).abs() < 0.08,
            "{far} m off, the glowing wall shows {shown}, not the transmittance {through}"
        );
        stores.lights = vec![RenderLight {
            color: Vec3::splat(SUN),
            ..sun(Vec3::NEG_Y, None)
        }];
        // Exposed to show the light scattered once from the sun and the ground at a half.
        let most = from_sun + from_ground;
        let exposure = 0.5 / (most.max_element() * SUN);
        let scattered = shows(&mut stores, &black, far, exposure) / (exposure * SUN);
        assert!(
            scattered.cmpge(from_sun).all() && scattered.cmple(1.1 * most).all(),
            "{far} m off, the black wall shows {scattered} of the light scattered toward it, not \
             between the light scattered once from the sun, {from_sun}, and that and the sunlit \
             ground's, {most}"
        );
        assert!(
            scattered.z > scattered.y && scattered.y > scattered.x,
            "{scattered}"
        );
        lights.push(scattered);
    }
    assert!(lights[1].cmpgt(lights[0]).all(), "{lights:?}");
    shut_down(renderer);
}

/// A floor lit only by the sky dims evenly as the sun sinks below the horizon.
///
/// The sun sinks 0.5° to 4.5° below the horizon, 0.05° a frame (`atmosphere.ron`'s at 60 fps).
/// Each frame's fall is within 6% of the last's, allowing for 8-bit steps and the multiple
/// scattering table's texels. Prefiltering too seldom stepped tens of percent.
fn the_skys_light_falls_smoothly_through_dusk() {
    const SIZE: u32 = 4;
    const STEPS: u32 = 80;
    const STEP: f32 = 0.05;
    // What each frame's exposure is for, where the 8-bit image's steps are finest, relatively.
    const SHOWN: f32 = 0.8;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores {
        atmosphere: Some(Atmosphere::EARTH),
        ..Stores::default()
    };
    let square = model_square(&mut stores.meshes);
    let white = stores.materials.add(&Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    });
    let floor = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(20.0, Vec3::ZERO), &floor, 0);
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 3.0, 0.0),
        rotation: Quat::from_rotation_x(-FRAC_PI_2),
        projection: Projection::Perspective {
            fov: 0.2,
            near: 0.1,
        },
    };
    let at = |stores: &mut Stores, elevation: f32| {
        let to_sun = toward_sun(math::to_radians(elevation), 0.0);
        stores.lights = vec![RenderLight {
            color: Vec3::splat(120_000.0),
            ..sun(-to_sun, None)
        }];
    };
    at(&mut stores, -0.5);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut exposure = 1.0e-3;
    let mut lights = Vec::new();
    for step in 0..=STEPS {
        let elevation = -0.5 - STEP * step as f32;
        at(&mut stores, elevation);
        // The first exposed afresh until it shows.
        let tries = if step == 0 { 6 } else { 1 };
        let mut shown = 0.0;
        for _ in 0..tries {
            let data = RenderData {
                exposure,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            let pixel = pixel_at(&frame_pixels(&mut renderer), SIZE, [SIZE / 2, SIZE / 2]);
            shown = decoded(pixel[1]);
            if tries > 1 {
                exposure *= SHOWN / shown.clamp(1.0e-3, 1.0);
            }
        }
        assert!(
            (0.3..0.99).contains(&shown),
            "at {elevation}°, the floor shows {shown}, out of the range its exposure was for"
        );
        lights.push(shown / exposure);
        exposure *= SHOWN / shown;
    }
    let falls: Vec<f32> = (lights.windows(2))
        .map(|pair| math::libm::logf(pair[1] / pair[0]))
        .collect();
    for (i, pair) in falls.windows(2).enumerate() {
        let elevation = -0.5 - STEP * (i + 2) as f32;
        assert!(
            (pair[1] - pair[0]).abs() < 0.06,
            "at {elevation}°, the floor's light fell by {:.1}% where the frame before it fell by \
             {:.1}%: it stepped",
            100.0 * (1.0 - math::libm::expf(pair[1])),
            100.0 * (1.0 - math::libm::expf(pair[0]))
        );
    }
    shut_down(renderer);
}

/// An image sky draws byte for byte as before an atmosphere took its place and left.
///
/// Its light is prefiltered again, and the sun is undimmed.
fn an_image_sky_renders_as_it_did_before_an_atmosphere() {
    const SIZE: u32 = 32;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let sky = sky_texture(&mut stores.textures, [64, 32], |_, y| {
        if y < 16 {
            [0.4, 0.6, 1.0]
        } else {
            [0.15, 0.1, 0.05]
        }
    });
    stores.sky = Some(SkyImage {
        texture: sky,
        luminance: 8000.0,
        rotation: 0.0,
    });
    stores.lights = vec![RenderLight {
        color: Vec3::splat(100_000.0),
        ..sun(Vec3::new(1.0, -1.0, -1.0), Some(20.0))
    }];
    let sphere = sphere(&mut stores.meshes, 0.6, 16, 32);
    let white = Material {
        base_color: Vec4::ONE,
        workflow: metallic(0.0, 0.5),
        ..Material::default()
    };
    let white = stores.materials.add(&white);
    let ball = MeshDraw::with_material(sphere, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(Mat4::IDENTITY, &ball, 0);
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.5, 3.0),
        projection: Projection::Perspective {
            fov: 1.0,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    let frame = |renderer: &mut Renderer, stores: &mut Stores| {
        let data = RenderData {
            tonemapper: Tonemapper::PbrNeutral,
            exposure: 1.0 / (1.2 * math::libm::exp2f(15.0)),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(renderer, data);
        frame_pixels(renderer)
    };
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let before = frame(&mut renderer, &mut stores);
    stores.atmosphere = Some(Atmosphere::EARTH);
    frame(&mut renderer, &mut stores);
    let aired = frame(&mut renderer, &mut stores);
    assert_ne!(aired, before, "the atmosphere shows nothing of its own");
    stores.atmosphere = None;
    frame(&mut renderer, &mut stores);
    let after = frame(&mut renderer, &mut stores);
    assert!(
        after == before,
        "the image sky's frame differs after the atmosphere gave it back"
    );
    shut_down(renderer);
}

/// Places [`model_square`] facing up, `size` across, centered at `at`.
fn facing_up(size: f32, at: Vec3) -> Mat4 {
    let turned = Quat::from_rotation_x(-FRAC_PI_2);
    Mat4::from_scale_rotation_translation(Vec3::new(size, size, 1.0), turned, at)
}

/// A white 1-lux directional light along `direction`, shadowing `shadow_distance` ahead, if given.
fn sun(direction: Vec3, shadow_distance: Option<f32>) -> RenderLight {
    RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: direction.normalize(),
        color: Vec3::ONE,
        range: None,
        shadow_distance,
    }
}

/// Orthographic, down from `at` onto a view `across` units square, its top toward -Z, seeing 1 to
/// `far` below.
fn looking_down(at: Vec3, across: f32, far: f32) -> Viewpoint {
    Viewpoint {
        position: at.as_dvec3(),
        rotation: Quat::from_rotation_x(-FRAC_PI_2),
        projection: Projection::Orthographic {
            height: across,
            near: 1.0,
            far,
        },
    }
}

/// A white floor and the first `plates` of three unit plates 2 above it, facing up.
///
/// The plates are opaque, masked opaque, and masked transparent. The masked transparent plate draws
/// nothing.
fn floor_and_plates(stores: &mut Stores, plates: usize) -> Draws {
    let square = model_square(&mut stores.meshes);
    let white = Material {
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let masked = AlphaMode::Mask { cutoff: 0.5 };
    let materials = [
        white,
        white,
        Material {
            alpha: masked,
            ..white
        },
        Material {
            base_color: Vec4::new(1.0, 1.0, 1.0, 0.0),
            alpha: masked,
            ..white
        },
    ];
    let mut draws = Draws::default();
    let places = [
        facing_up(20.0, Vec3::ZERO),
        facing_up(1.0, Vec3::new(-2.0, 2.0, -2.5)),
        facing_up(1.0, Vec3::new(-2.0, 2.0, 0.0)),
        facing_up(1.0, Vec3::new(-2.0, 2.0, 2.5)),
    ];
    for (material, place) in materials.iter().zip(places).take(1 + plates) {
        let material = stores.materials.add(material);
        let draw =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        draws.push_draw(place, &draw, 0);
    }
    draws
}

/// [`floor_and_plates`] under a light down 2 for each 1 along +X.
///
/// The opaque plates shadow the floor a unit along +X, and the transparent one shadows none, at
/// each quality. A frame has shadow maps only when shadows are cast: four, of each quality's size.
/// Synchronization validation sees each map drawn, sampled, then held and sampled again.
fn shadows_fall_where_their_casters_put_them() {
    const SIZE: u32 = 128;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let draws = floor_and_plates(&mut stores, 3);
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 8.0, 21.0);
    let viewport = filling([SIZE, SIZE]);
    let direction = Vec3::new(1.0, -2.0, 0.0);
    stores.lights = vec![sun(direction, None)];
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // The sizes of the shadow maps the last frame had.
    let maps = |renderer: &Renderer| -> Vec<[u32; 2]> {
        let maps =
            (renderer.images().iter()).filter(|image| image.name.starts_with("shadow cascade"));
        maps.map(|image| image.size).collect()
    };
    let listing = RenderData {
        list_images: true,
        ..stores.data(viewport, viewpoint, &draws)
    };
    render_without_ui(&mut renderer, listing);
    assert_eq!(maps(&renderer), [[0; 2]; 0], "no shadows are cast");
    let lit = frame_pixels(&mut renderer);
    stores.lights = vec![sun(direction, Some(100.0))];
    let qualities = [
        (ShadowQuality::Low, 1024),
        (ShadowQuality::High, 2048),
        (ShadowQuality::VeryHigh, 4096),
    ];
    let frames = qualities.map(|(shadow_quality, side)| {
        for _ in 0..3 {
            let data = RenderData {
                shadow_quality,
                list_images: true,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        assert_eq!(maps(&renderer), [[side; 2]; 4], "{shadow_quality:?}");
        (shadow_quality, frame_pixels(&mut renderer))
    });
    // The floor's pixel at `x`, `z` from the origin, the view's center.
    let at = |x: f32, z: f32| [(64.0 + 16.0 * x) as u32, (64.0 + 16.0 * z) as u32];
    let floor = pixel_at(&lit, SIZE, at(2.5, 0.0));
    assert!(floor[0] > 100 && floor[0] == floor[2], "{floor:?}");
    let dark = [0, 0, 0, 255];
    for (plate, z) in [-2.5, 0.0, 2.5].into_iter().enumerate() {
        let casts = plate < 2;
        let mut checks = vec![
            ((2.5, z), floor),
            ((-0.4, z), floor),
            ((-1.0, z + 0.6), floor),
            ((-1.0, z - 0.6), floor),
        ];
        for in_shadow in [
            (-1.4, z),
            (-1.0, z),
            (-0.6, z),
            (-1.0, z + 0.4),
            (-1.0, z - 0.4),
        ] {
            checks.push((in_shadow, if casts { dark } else { floor }));
        }
        for ((x, z), expected) in checks {
            for (quality, frame) in &frames {
                let found = pixel_at(frame, SIZE, at(x, z));
                assert!(
                    close(found, expected),
                    "{quality:?}, plate {plate}: the floor at ({x}, {z}) is {found:?}, not \
                     {expected:?}"
                );
            }
        }
    }
    shut_down(renderer);
}

/// Low shadows leave out a caster of a few of their maps' texels, and keep a larger one beside it.
/// High ones keep both.
///
/// The view sees far below the floor, so its maps' texels are a tenth of a unit wide.
fn low_shadows_leave_out_what_is_too_small_to_show() {
    const SIZE: u32 = 128;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let mut draws = floor_and_plates(&mut stores, 1);
    let square = model_square(&mut stores.meshes);
    let material = stores.materials.add(&Material::default());
    let small = MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
    // Scaled alike each way, because its sphere is bounded by its longest axis.
    let turned = Quat::from_rotation_x(-FRAC_PI_2);
    let at = Vec3::new(-2.0, 2.0, 0.0);
    let placed = Mat4::from_scale_rotation_translation(Vec3::splat(0.4), turned, at);
    draws.push_draw(placed, &small, 0);
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 8.0, 401.0);
    let viewport = filling([SIZE, SIZE]);
    stores.lights = vec![sun(Vec3::new(1.0, -2.0, 0.0), Some(400.0))];
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let at = |x: f32, z: f32| [(64.0 + 16.0 * x) as u32, (64.0 + 16.0 * z) as u32];
    for (shadow_quality, cast) in [(ShadowQuality::Low, false), (ShadowQuality::High, true)] {
        for _ in 0..3 {
            let data = RenderData {
                shadow_quality,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let frame = frame_pixels(&mut renderer);
        let [floor, plate, small] = [(2.5, 0.0), (-1.0, -2.5), (-1.0, 0.0)]
            .map(|(x, z)| i32::from(pixel_at(&frame, SIZE, at(x, z))[0]));
        assert!(floor > 100, "{shadow_quality:?}: a floor of {floor}");
        assert!(plate < floor / 2, "{shadow_quality:?}: the plate's {plate}");
        let shaded = small < floor - 30;
        assert_eq!(shaded, cast, "{shadow_quality:?}: the small one's {small}");
    }
    shut_down(renderer);
}

/// A cut sprite's shadow is as it is at the view's own size at any render scale, because the maps'
/// pixels are the maps' own.
///
/// The sprite's alpha is a checkerboard of single texels. Its map shows it at a coarser level,
/// where it's whole. At a level biased as the view's, it would have holes.
fn a_cut_sprites_shadow_is_the_same_at_any_render_scale() {
    const SIZE: u32 = 128;
    const TEXELS: u32 = 1024;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let mut draws = floor_and_plates(&mut stores, 0);
    let alphas: Vec<u8> = (0..TEXELS * TEXELS)
        .flat_map(|i| {
            let held = (i % TEXELS + i / TEXELS).is_multiple_of(2);
            [255, 255, 255, if held { 255 } else { 0 }]
        })
        .collect();
    let alphas = (stores.textures)
        .add("fine alphas", [TEXELS; 2], &alphas, Mipmaps::Averaged)
        .expect("a texture");
    let sprite = Sprite {
        texture: Some(alphas),
        cutoff: Some(0.45),
        ..Sprite::default()
    };
    let caster = (facing_up(2.0, Vec3::new(-2.0, 2.0, 0.0)), sprite, 0, None);
    draws.extend_cut_sprites(&mut stores.shaders, [caster].into_iter());
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 8.0, 21.0);
    let viewport = filling([SIZE, SIZE]);
    stores.lights = vec![sun(Vec3::new(1.0, -2.0, 0.0), Some(100.0))];
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // The floor right of the sprite, in its shadow, which is a unit along +X.
    let [x, z] = [64 - 8, 64];
    for render_scale in [1.0, 0.5, 0.25] {
        for _ in 0..3 {
            let data = RenderData {
                render_scale,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let shown = pixel_at(&frame_pixels(&mut renderer), SIZE, [x, z]);
        assert!(shown[0] < 12, "in the shadow at {render_scale}: {shown:?}");
    }
    shut_down(renderer);
}

/// A view with nothing that casts makes no shadow maps, though its light would cast, and shades as
/// with them.
///
/// Lit sprites that blend take the light's shadows but cast none. An opaque square far past the
/// view's side brings the maps, and changes no pixel. Removed, the maps go again.
fn shadow_maps_wait_for_a_caster() {
    const SIZE: u32 = 64;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let lit = Sprite {
        lit: true,
        ..Sprite::default()
    };
    let lying = Mat4::from_rotation_x(-FRAC_PI_2);
    let mut without = Draws::default();
    without.push_sprite(lying, lit);
    let mut with = Draws::default();
    with.push_sprite(lying, lit);
    let aside = Mat4::from_translation(Vec3::new(50.0, 0.0, 0.0));
    with.push(square, flat, aside, Vec4::ONE);
    stores.lights = vec![sun(Vec3::new(0.2, -1.0, 0.0), Some(20.0))];
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 2.0, 21.0);
    let viewport = filling([SIZE, SIZE]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &with);
    let mut frame = |draws| {
        let data = RenderData {
            list_images: true,
            ..stores.data(viewport, viewpoint, draws)
        };
        render_without_ui(&mut renderer, data);
        let maps = (renderer.images().iter())
            .filter(|image| image.name.starts_with("shadow cascade"))
            .count();
        (frame_pixels(&mut renderer), maps)
    };
    let (shadowed, maps) = frame(&with);
    assert_eq!(maps, 4, "a caster has maps");
    let middle = pixel_at(&shadowed, SIZE, [SIZE / 2; 2]);
    assert!(middle[0] > 100, "the sprite is lit: {middle:?}");
    let (alone, maps) = frame(&without);
    assert_eq!(maps, 0, "nothing casts");
    assert!(
        alone == shadowed,
        "the sprite shades otherwise without maps"
    );
    shut_down(renderer);
}

/// Cut sprites cast shadows cut out like them, and lit sprites take shadows, under a light down 2
/// for each 1 along +X, seen from above.
///
/// - A cut sprite standing on the floor, facing the light's way, shadows the floor a half unit
///   along +X, except where its texture's top left texel is transparent.
/// - A lit sprite lying on the floor takes a cut sprite's shadow, and is lit past it.
/// - A sprite that blends casts none.
fn sprites_cast_and_take_shadows() {
    const SIZE: u32 = 128;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let mut draws = floor_and_plates(&mut stores, 0);
    // White but for its top left texel, which is transparent.
    let mut texels = [255; 16];
    texels[..4].copy_from_slice(&[0; 4]);
    let holed = stores.textures.add("holed", [2, 2], &texels, Mipmaps::None);
    let holed = holed.expect("a texture");
    let standing = |x: f32, z: f32| {
        Mat4::from_rotation_translation(Quat::from_rotation_y(FRAC_PI_2), Vec3::new(x, 0.5, z))
    };
    let cut = Sprite {
        texture: Some(holed),
        sampler: Sampler::NearestClamp,
        lit: true,
        cutoff: Some(0.5),
        ..Sprite::default()
    };
    let whole = Sprite {
        texture: None,
        ..cut
    };
    let sprites = [
        (standing(-2.0, 0.0), cut, 0, None),
        (standing(1.0, 2.0), whole, 0, None),
    ];
    draws.extend_cut_sprites(&mut stores.shaders, sprites.into_iter());
    // Blending, it casts nothing.
    draws.push_sprite(
        standing(1.0, -2.0),
        Sprite {
            cutoff: None,
            ..whole
        },
    );
    // Lying on the floor, from x 1 to 2, under the second's shadow.
    let lying = Mat4::from_rotation_translation(
        Quat::from_rotation_x(-FRAC_PI_2),
        Vec3::new(1.5, 0.01, 2.0),
    );
    draws.push_sprite(
        lying,
        Sprite {
            lit: true,
            ..Sprite::default()
        },
    );
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 8.0, 21.0);
    let viewport = filling([SIZE, SIZE]);
    stores.lights = vec![sun(Vec3::new(1.0, -2.0, 0.0), Some(100.0))];
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let frame = frame_pixels(&mut renderer);
    shut_down(renderer);
    // The floor's pixel at `x`, `z` from the origin, the view's center.
    let at = |x: f32, z: f32| {
        pixel_at(
            &frame,
            SIZE,
            [(64.0 + 16.0 * x) as u32, (64.0 + 16.0 * z) as u32],
        )
    };
    let floor = at(-1.0, 0.0);
    assert!(floor[0] > 100 && floor[0] == floor[2], "{floor:?}");
    let dark = [0, 0, 0, 255];
    let checks = [
        // The cut sprite's shadow, but for its hole.
        ((-1.875, -0.25), dark),
        ((-1.875, 0.25), dark),
        ((-1.625, -0.25), dark),
        ((-1.625, 0.25), floor),
        ((-1.25, 0.0), floor),
        // The lit sprite, in the shadow and past it.
        ((1.25, 2.0), dark),
        ((1.75, 2.0), floor),
        // Past the sprite that blends.
        ((1.25, -2.0), floor),
    ];
    for ((x, z), expected) in checks {
        let found = at(x, z);
        assert!(
            close(found, expected),
            "at ({x}, {z}), {found:?}, not {expected:?}"
        );
    }
    compare("sprite_shadows", SIZE, SIZE, &frame);
}

/// Plates lit as in [`shadows_fall_where_their_casters_put_them`], each culled or kept by view.
///
/// - One plate is in view.
/// - One is past the side, kept by the cascades for its shadow.
/// - One is 200 units off, culled by both.
/// - One is across the other side.
///
/// A square whose sphere is 10 units off its origin draws. GPU counts leave out the culled.
fn culling_keeps_what_each_view_sees() {
    const SIZE: u32 = 128;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let corners = |offset: f32| {
        let corner = |[x, y]: [f32; 2], uv: [f32; 2]| ModelVertex {
            position: Vec3::new(x + offset, y, 0.0),
            uv: Vec2::from(uv),
            color: Vec4::ONE,
            normal: Vec3::Z,
            tangent: Vec4::new(1.0, 0.0, 0.0, 1.0),
        };
        [
            corner([-0.5, -0.5], [0.0, 1.0]),
            corner([0.5, -0.5], [1.0, 1.0]),
            corner([0.5, 0.5], [1.0, 0.0]),
            corner([-0.5, 0.5], [0.0, 0.0]),
        ]
    };
    let indices = [0, 1, 2, 2, 3, 0];
    let floor = model_square(&mut stores.meshes);
    let plate = add_model(&mut stores.meshes, "plate", &corners(0.0), &indices);
    let away = add_model(&mut stores.meshes, "away", &corners(10.0), &indices);
    let white = Material {
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let red = Material {
        base_color: Vec4::new(1.0, 0.0, 0.0, 1.0),
        ..white
    };
    let mut draw = |mesh, material: &Material| {
        let material = stores.materials.add(material);
        MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders)
    };
    let (floor, white_plate, red_plate, away) = (
        draw(floor, &white),
        draw(plate, &white),
        draw(plate, &red),
        draw(away, &red),
    );
    let mut draws = Draws::default();
    draws.push_draw(facing_up(20.0, Vec3::ZERO), &floor, 0);
    draws.push_draw(facing_up(1.0, Vec3::new(-2.0, 2.0, -2.0)), &white_plate, 0);
    draws.push_draw(facing_up(1.0, Vec3::new(-4.75, 2.0, 1.0)), &white_plate, 0);
    draws.push_draw(facing_up(1.0, Vec3::new(200.0, 2.0, 0.0)), &white_plate, 0);
    draws.push_draw(facing_up(1.0, Vec3::new(4.25, 2.0, 3.0)), &red_plate, 0);
    draws.push_draw(facing_up(1.0, Vec3::new(-10.0, 1.0, 2.5)), &away, 0);
    let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 8.0, 21.0);
    let viewport = filling([SIZE, SIZE]);
    stores.lights = vec![sun(Vec3::new(1.0, -2.0, 0.0), Some(100.0))];
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let drawn = drawn_again(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    // The floor, the plates in view and across its side (one run), and the square.
    let kept = DrawCounts {
        draws: 3,
        instances: 4,
        triangles: 8,
    };
    assert_eq!(drawn, kept);
    let frame = frame_pixels(&mut renderer);
    shut_down(renderer);
    // The floor's pixel at `x`, `z` from the origin, the view's center.
    let at = |x: f32, z: f32| {
        pixel_at(
            &frame,
            SIZE,
            [(64.0 + 16.0 * x) as u32, (64.0 + 16.0 * z) as u32],
        )
    };
    let floor = at(2.0, -3.0);
    assert!(floor[0] > 100 && floor[0] == floor[2], "{floor:?}");
    let dark = [0, 0, 0, 255];
    let shadows = [
        ((-1.0, -2.0), "the plate's in the view"),
        ((-3.6, 1.0), "the plate's past it"),
    ];
    for ((x, z), what) in shadows {
        let found = at(x, z);
        assert!(
            close(found, dark),
            "{what} shadow at ({x}, {z}) is {found:?}"
        );
    }
    for ((x, z), what) in [
        ((3.9, 3.0), "the plate across the side"),
        ((0.0, 2.5), "the square"),
    ] {
        let found = at(x, z);
        assert!(
            found[0] > 100 && found[1] < 40 && found[2] < 40,
            "{what} at ({x}, {z}) is {found:?}, not red"
        );
    }
}

/// [`culling_keeps_what_each_view_sees`]'s draws, held by the renderer's scene, draw, cull and
/// count bit for bit as pushed.
///
/// Over two frames, they move, remove and add a plate.
fn the_scene_draws_as_draws_do() {
    const SIZE: u32 = 128;
    // Each frame's instances: slot (its ID less 1), x and z. The floor's slot is 9.
    let frames: [&[(u32, f32, f32)]; 2] = [
        &[
            (0, -2.0, -2.0),
            (1, -4.75, 1.0),
            (2, 200.0, 0.0),
            (3, 4.25, 3.0),
        ],
        &[
            (0, -1.0, -2.0),
            (2, 200.0, 0.0),
            (3, 4.25, 3.0),
            (5, 1.0, 1.5),
        ],
    ];
    let render = |through_scene: bool| {
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores::default();
        let floor = model_square(&mut stores.meshes);
        let corner = |[x, y]: [f32; 2], uv: [f32; 2]| ModelVertex {
            position: Vec3::new(x, y, 0.0),
            uv: Vec2::from(uv),
            color: Vec4::ONE,
            normal: Vec3::Z,
            tangent: Vec4::new(1.0, 0.0, 0.0, 1.0),
        };
        let corners = [
            corner([-0.5, -0.5], [0.0, 1.0]),
            corner([0.5, -0.5], [1.0, 1.0]),
            corner([0.5, 0.5], [1.0, 0.0]),
            corner([-0.5, 0.5], [0.0, 0.0]),
        ];
        let plate = add_model(&mut stores.meshes, "plate", &corners, &[0, 1, 2, 2, 3, 0]);
        let white = Material {
            workflow: metallic(0.0, 1.0),
            ..Material::default()
        };
        let red = Material {
            base_color: Vec4::new(1.0, 0.0, 0.0, 1.0),
            ..white
        };
        let mut draw = |mesh, material: &Material| {
            let material = stores.materials.add(material);
            MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders)
        };
        let (floor, white_plate, red_plate) =
            (draw(floor, &white), draw(plate, &white), draw(plate, &red));
        let viewpoint = looking_down(Vec3::new(0.0, 5.0, 0.0), 8.0, 21.0);
        let viewport = filling([SIZE, SIZE]);
        stores.lights = vec![sun(Vec3::new(1.0, -2.0, 0.0), Some(100.0))];
        let mut drawn = Vec::new();
        for (i, placed) in frames.iter().enumerate() {
            let mut instances = vec![(9, facing_up(20.0, Vec3::ZERO), floor)];
            for &(slot, x, z) in placed.iter() {
                let draw = if slot == 3 { red_plate } else { white_plate };
                instances.push((slot, facing_up(1.0, Vec3::new(x, 2.0, z)), draw));
            }
            let mut draws = Draws::default();
            if through_scene {
                draws.draw_scene();
                if i == 1 {
                    stores.scene.remove(1);
                }
                for &(slot, at, draw) in &instances {
                    stores.scene.set(slot, at, &draw, u64::from(slot) + 1);
                }
            } else {
                for &(slot, at, draw) in &instances {
                    draws.push_draw(at, &draw, u64::from(slot) + 1);
                }
            }
            settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
            let counts = drawn_again(&mut renderer, &mut stores, viewport, viewpoint, &draws);
            drawn.push((counts, frame_pixels(&mut renderer)));
        }
        shut_down(renderer);
        drawn
    };
    let (scene, draws) = (render(true), render(false));
    for (i, ((scene_counts, scene), (draws_counts, draws))) in scene.iter().zip(&draws).enumerate()
    {
        assert_eq!(scene_counts, draws_counts, "frame {i}'s counts");
        assert!(scene == draws, "frame {i}'s pixels differ");
    }
}

/// A frame culls at most 2^19 instances, and 68 MiB of them a view, the scene's runs first. Each
/// cap is warned of once. The culling's buffers stay sized for what it culls.
///
/// A green square of the scene is culled. A run of the draws then passes the budget: a gray square
/// and squares out of view. It draws unculled, after what's culled. Then a run of 2^16 draws, of
/// 1 KiB of parameters each, passes the budget's bytes, and draws likewise.
///
/// A scene past the budget is left to the budget's unit test: its first write would copy 2^19
/// records, which validation checks pairwise for minutes.
fn culling_past_its_budget_draws_unculled(log: &Path) {
    const MOST_CULLED: usize = 1 << 19;
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let huge = (stores.shaders)
        .add::<[f32; 3], [Vec4; 64]>("huge params", &shader("huge_params.slang"), Blend::Opaque)
        .expect("a shader");
    let [green_square, gray_square] = [(); 2].map(|()| square(&mut stores.meshes));
    let place = |x: f32, y: f32| Mat4::from_translation(Vec3::new(x, y, 0.0));
    let green = MeshDraw::new(green_square, flat, Vec4::new(0.0, 1.0, 0.0, 1.0));
    stores.scene.set(0, place(-0.5, -0.5), &green, 1);
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    let mut huge_params = [Vec4::ZERO; 64];
    huge_params[0] = gray;
    let warned = || logged(log, codes::RENDERER_TOO_MANY_DRAWS);
    let before = warned();
    for (caps, wide) in [false, true].into_iter().enumerate() {
        let mut draws = Draws::default();
        draws.draw_scene();
        let count = if wide { 1 << 16 } else { MOST_CULLED };
        for i in 0..count {
            let at = match i {
                0 => place(-0.5, 0.5),
                _ => place(1000.0 + i as f32, 0.0),
            };
            match wide {
                true => draws.push(gray_square, huge, at, huge_params),
                false => draws.push(gray_square, flat, at, gray),
            }
        }
        let (viewport, viewpoint) = (filling([MISFIT_SIDE; 2]), Viewpoint::default());
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        let frame = frame_pixels(&mut renderer);
        let shown = [[16, 16], [48, 16], [16, 48]].map(|at| pixel_at(&frame, MISFIT_SIDE, at));
        let expected = [[188, 188, 188, 255], CLEARED, [0, 255, 0, 255]];
        let alike = shown
            .iter()
            .zip(expected)
            .all(|(&pixel, want)| close(pixel, want));
        assert!(alike, "gray, nothing and green: {shown:?}");
        // Culled, either run would take its frame's buffers past 400 MB.
        let bytes = renderer.transient_bytes();
        assert!(bytes < 16 << 20, "frame buffers of {bytes} bytes");
        assert_eq!(warned() - before, caps + 1, "each cap warned of once");
    }
    shut_down(renderer);
}

/// A frame's draws past the bytes of parameters they keep draw up to them, warned of once.
///
/// 2^17 blending draws of 1 KiB of parameters each fill the 128 MiB: a gray square first, then
/// squares out of view. A red square past them doesn't show, and the frame renders.
fn draws_past_the_cap_of_parameters_draw_up_to_it(log: &Path) {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let huge = (stores.shaders)
        .add::<[f32; 3], [Vec4; 64]>("huge params", &shader("huge_params.slang"), Blend::Alpha)
        .expect("a shader");
    let square = square(&mut stores.meshes);
    let place = |x: f32, y: f32| Mat4::from_translation(Vec3::new(x, y, 0.0));
    let colored = |color| {
        let mut params = [Vec4::ZERO; 64];
        params[0] = color;
        params
    };
    let (gray, red) = (Vec4::new(0.5, 0.5, 0.5, 1.0), Vec4::new(1.0, 0.0, 0.0, 1.0));
    let fit = gg_renderer::MAX_PARAM_BYTES / size_of::<[Vec4; 64]>();
    let mut draws = Draws::default();
    draws.push(square, huge, place(-0.5, 0.5), colored(gray));
    for i in 1..fit {
        draws.push(square, huge, place(1000.0 + i as f32, 0.0), colored(gray));
    }
    draws.push(square, huge, place(0.5, 0.5), colored(red));
    assert_eq!((draws.len(), draws.dropped()), (fit, 1));
    let warned = || {
        let log = fs::read_to_string(log).expect("the JSON log");
        let cap = "\"cap\":\"bytes of draws' parameters\"";
        log.matches(cap).count()
    };
    let before = warned();
    let (viewport, viewpoint) = (filling([MISFIT_SIDE; 2]), Viewpoint::default());
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let frame = frame_pixels(&mut renderer);
    let shown = [[16, 16], [48, 16]].map(|at| pixel_at(&frame, MISFIT_SIDE, at));
    let gray = [188, 188, 188, 255];
    assert!(
        close(shown[0], gray) && close(shown[1], CLEARED),
        "gray, and no red: {shown:?}"
    );
    assert_eq!(warned() - before, 1, "warned once");
    shut_down(renderer);
}

/// A frame of more lights than the renderer keeps shades by the sun and the nearest, warned of
/// once.
///
/// A white square faces a green sun and a red light just in front of it. 40,000 blue lights far
/// off come before the red one, and the sun comes last. All of them would take the lights'
/// clusters past the device's buffer limit, here lowered to 16 MiB. The lights' unit tests check
/// the order they're kept in.
fn lights_past_the_cap_keep_the_sun_and_the_nearest(log: &Path) {
    const SIZE: u32 = 32;
    let mut renderer = renderer(SIZE, SIZE);
    renderer.limit_buffers(16 << 20);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let white = Material {
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let white = stores.materials.add(&white);
    let white = MeshDraw::with_material(square, white, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(Mat4::from_scale(Vec3::splat(4.0)), &white, 0);
    let point = |position, color| RenderLight {
        kind: RenderLightKind::Point,
        position,
        direction: Vec3::NEG_Z,
        color,
        range: Some(0.5),
        shadow_distance: None,
    };
    let far = (0..40_000).map(|i| point(Vec3::new(1000.0 + i as f32, 0.0, 0.0), Vec3::Z));
    let red = RenderLight {
        range: Some(5.0),
        ..point(Vec3::new(0.0, 0.0, 1.0), Vec3::new(2.0, 0.0, 0.0))
    };
    let green_sun = RenderLight {
        color: Vec3::new(0.0, 2.0, 0.0),
        ..sun(Vec3::NEG_Z, Some(20.0))
    };
    stores.lights = far.chain([red, green_sun]).collect();
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 3.0),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.5,
        },
        ..Viewpoint::default()
    };
    let warned = || {
        let log = fs::read_to_string(log).expect("the JSON log");
        log.matches("\"cap\":\"lights\"").count()
    };
    let before = warned();
    let viewport = filling([SIZE; 2]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
    let [red, green, _, _] = pixel_at(&frame_pixels(&mut renderer), SIZE, [SIZE / 2; 2]);
    assert!(
        red > 100 && green > 100,
        "lit red and green: {red}, {green}"
    );
    assert_eq!(warned() - before, 1, "warned once");
    shut_down(renderer);
}

/// A frame whose buffers GPU memory has no room for is skipped, and the next that fits draws.
///
/// Memory runs out 16 MiB past what a frame of a gray square holds. A frame adding 2^19 squares
/// out of view would upload 44 MiB of them. It renders nothing, pausing 16 ms, and warns
/// `renderer.frame_skipped` once while frames go on not fitting. The square alone then draws as
/// before. A later frame that doesn't fit warns again. So does one whose scene's table would grow
/// to 52 MiB, for an instance in slot 2^17. Once that instance is removed, the square draws again.
fn frames_whose_buffers_dont_fit_are_skipped(log: &Path) {
    let render = render_or_skip;
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let flat = (stores.shaders)
        .add::<[f32; 3], Vec4>("flat blended", &shader("flat_color.slang"), Blend::Alpha)
        .expect("a shader");
    let opaque = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let place = |x: f32, y: f32| Mat4::from_translation(Vec3::new(x, y, 0.0));
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    let mut small = Draws::default();
    small.push(square, flat, place(-0.5, 0.5), gray);
    let mut large = Draws::default();
    large.push(square, flat, place(-0.5, 0.5), gray);
    for i in 1..1 << 19 {
        large.push(square, flat, place(1000.0 + i as f32, 0.0), gray);
    }
    let warned = || logged(log, codes::RENDERER_FRAME_SKIPPED);
    let before = warned();
    let (viewport, viewpoint) = (filling([MISFIT_SIDE; 2]), Viewpoint::default());
    settle(&mut renderer, &mut stores, viewport, viewpoint, &small);
    let drawn = frame_pixels(&mut renderer);
    renderer.limit_memory(16 << 20);
    for _ in 0..2 {
        let start = Instant::now();
        assert!(!render(&mut renderer, &mut stores, &large), "skipped");
        assert!(start.elapsed() >= Duration::from_millis(16), "paused");
    }
    assert_eq!(warned() - before, 1, "warned once");
    assert!(render(&mut renderer, &mut stores, &small), "drawn");
    assert!(frame_pixels(&mut renderer) == drawn, "drawn as before");
    assert!(!render(&mut renderer, &mut stores, &large), "skipped again");
    assert_eq!(warned() - before, 2, "warned again");
    assert!(render(&mut renderer, &mut stores, &small), "drawn again");
    let far = MeshDraw::new(square, opaque, gray);
    stores.scene.set(1 << 17, place(1000.0, 0.0), &far, 1);
    assert!(
        !render(&mut renderer, &mut stores, &small),
        "the scene skipped"
    );
    assert_eq!(warned() - before, 3, "the scene warned");
    stores.scene.remove(1 << 17);
    assert!(render(&mut renderer, &mut stores, &small), "drawn again");
    assert!(
        frame_pixels(&mut renderer) == drawn,
        "drawn as before again"
    );
    shut_down(renderer);
}

/// A world that drew under a memory limit draws again as before, the frame after a spike that
/// didn't fit.
///
/// Memory runs out 1 MiB past what a world of 2^16 squares holds, once both frames in flight have
/// settled. A frame of 2^19 squares is skipped. Blended, its squares would grow the frame's arena;
/// opaque, the culling's buffers first. Neither growth lets go of what the 2^16 squares drew with.
fn a_world_that_fit_draws_again_after_a_skipped_spike() {
    for blended in [true, false] {
        let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
        let mut stores = Stores::default();
        let shader = if blended {
            (stores.shaders)
                .add::<[f32; 3], Vec4>("flat blended", &shader("flat_color.slang"), Blend::Alpha)
                .expect("a shader")
        } else {
            flat_shader(&mut stores.shaders)
        };
        let square = square(&mut stores.meshes);
        let place = |x: f32, y: f32| Mat4::from_translation(Vec3::new(x, y, 0.0));
        let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
        let world = |count: u32| {
            let mut draws = Draws::default();
            draws.push(square, shader, place(-0.5, 0.5), gray);
            for i in 1..count {
                draws.push(square, shader, place(1000.0 + i as f32, 0.0), gray);
            }
            draws
        };
        let (medium, large) = (world(1 << 16), world(1 << 19));
        let (viewport, viewpoint) = (filling([MISFIT_SIDE; 2]), Viewpoint::default());
        settle(&mut renderer, &mut stores, viewport, viewpoint, &medium);
        for _ in 0..4 {
            render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &medium));
        }
        let drawn = frame_pixels(&mut renderer);
        renderer.limit_memory(1 << 20);
        for i in 0..4 {
            let rendered = render_or_skip(&mut renderer, &mut stores, &medium);
            assert!(rendered, "blended {blended}: frame {i} within the limit");
        }
        let skipped = !render_or_skip(&mut renderer, &mut stores, &large);
        assert!(skipped, "blended {blended}: the spike skipped");
        let rendered = render_or_skip(&mut renderer, &mut stores, &medium);
        assert!(rendered, "blended {blended}: drawn again");
        let same = frame_pixels(&mut renderer) == drawn;
        assert!(same, "blended {blended}: drawn as before");
        shut_down(renderer);
    }
}

/// A world that fit draws again as before after two different spikes, each skipped.
///
/// The world is a gray square in scene slot 0 and 4,096 point lights far off, whose clusters take
/// 2 MiB. Memory runs out 512 KiB past it.
///
/// - Frames without the lights, of 2^19 blended squares more, are skipped. They keep the clusters.
/// - Frames with an instance in slot 8,191, which would grow the scene's table to 1.6 MiB, are
///   skipped.
///
/// Had the first spike let go of the clusters, the table would take their room, and the world
/// would find none.
fn a_world_that_fit_draws_again_after_two_different_spikes() {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let opaque = flat_shader(&mut stores.shaders);
    let blended = (stores.shaders)
        .add::<[f32; 3], Vec4>("flat blended", &shader("flat_color.slang"), Blend::Alpha)
        .expect("a shader");
    let square = square(&mut stores.meshes);
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    let instance = MeshDraw::new(square, opaque, gray);
    let place = |x: f32, y: f32| Mat4::from_translation(Vec3::new(x, y, 0.0));
    stores.scene.set(0, place(-0.5, 0.5), &instance, 1);
    let mut world = Draws::default();
    world.draw_scene();
    let mut squares = Draws::default();
    squares.draw_scene();
    for i in 0..1 << 19 {
        squares.push(square, blended, place(1000.0 + i as f32, 0.0), gray);
    }
    let point = |i: u32| RenderLight {
        kind: RenderLightKind::Point,
        position: Vec3::new(1000.0 + i as f32, 0.0, 0.0),
        direction: Vec3::NEG_Z,
        color: Vec3::ONE,
        range: Some(0.5),
        shadow_distance: None,
    };
    stores.lights = (0..4096).map(point).collect();
    let (viewport, viewpoint) = (filling([MISFIT_SIDE; 2]), Viewpoint::default());
    settle(&mut renderer, &mut stores, viewport, viewpoint, &world);
    for _ in 0..4 {
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &world));
    }
    let drawn = frame_pixels(&mut renderer);
    renderer.limit_memory(512 << 10);
    let mut render =
        |stores: &mut Stores, draws: &Draws| render_or_skip(&mut renderer, stores, draws);
    for i in 0..4 {
        assert!(render(&mut stores, &world), "frame {i} within the limit");
    }
    let lights = std::mem::take(&mut stores.lights);
    for i in 0..2 {
        assert!(
            !render(&mut stores, &squares),
            "the squares' frame {i} skipped"
        );
    }
    stores.lights = lights;
    stores.scene.set(8191, place(1000.0, 0.0), &instance, 2);
    for i in 0..2 {
        assert!(
            !render(&mut stores, &world),
            "the table's frame {i} skipped"
        );
    }
    stores.scene.remove(8191);
    for i in 0..8 {
        assert!(render(&mut stores, &world), "frame {i} drawn again");
    }
    assert!(frame_pixels(&mut renderer) == drawn, "drawn as before");
    shut_down(renderer);
}

/// A world draws again as before after a skipped frame grew its particle pool.
///
/// The world is a gray square and an emitter of up to 96 particles, none born. Memory runs out
/// 64 KiB past it. A frame adding an emitter of up to 2^19 particles grows the pool past that, so
/// it's skipped. Had the pool kept the name it grew under, the world would declare a new pool
/// beside the one held, which doesn't fit.
fn a_world_draws_again_after_a_skipped_frame_grew_its_particle_pool() {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let opaque = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    let at = Mat4::from_translation(Vec3::new(1000.0, 0.0, 0.0));
    let emission = Emission {
        shape: EmitterShape::Point,
        speed: [0.0; 2],
        lifetime: [1.0, 1.0],
        spin: [0.0; 2],
        acceleration: Vec3::ZERO,
        drag: 0.0,
        size: [0.1, 0.1],
        color: [gray, gray],
        texture: None,
        cells: [1, 1],
        additive: false,
        stretch: 0.0,
        softness: 0.0,
    };
    let emitter = |id: u64, most: u32| Particles {
        id,
        fresh: false,
        most,
        now: 16.0,
        tick: 1.0 / 64.0,
        births: Births::none(at),
        bursts: Bursts::none(at),
        emission,
    };
    let place = Mat4::from_translation(Vec3::new(-0.5, 0.5, 0.0));
    let mut world = Draws::default();
    world.push(square, opaque, place, gray);
    world.push_particles(emitter(1, 96));
    let mut spike = Draws::default();
    spike.push(square, opaque, place, gray);
    spike.push_particles(emitter(1, 96));
    spike.push_particles(emitter(2, 1 << 19));
    let (viewport, viewpoint) = (filling([MISFIT_SIDE; 2]), Viewpoint::default());
    settle(&mut renderer, &mut stores, viewport, viewpoint, &world);
    for _ in 0..4 {
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &world));
    }
    let drawn = frame_pixels(&mut renderer);
    renderer.limit_memory(64 << 10);
    for i in 0..4 {
        let rendered = render_or_skip(&mut renderer, &mut stores, &world);
        assert!(rendered, "frame {i} within the limit");
    }
    let skipped = !render_or_skip(&mut renderer, &mut stores, &spike);
    assert!(skipped, "the spike skipped");
    for i in 0..16 {
        let rendered = render_or_skip(&mut renderer, &mut stores, &world);
        assert!(rendered, "frame {i} drawn again");
    }
    assert!(frame_pixels(&mut renderer) == drawn, "drawn as before");
    shut_down(renderer);
}

/// A world draws again as before after a skipped frame grew its scene's table.
///
/// The world is a scene of 8,192 instances, which fills its table. An instance in slot 8,192
/// grows the tables to 16,384 slots: 3.3 MiB of 208-byte records and 4-byte order. Memory runs
/// out 448 KiB past room for those beside the world, so the frame makes them. It's skipped,
/// because the 1.6 MiB of every record written into the new table doesn't fit beside them. Once
/// that instance is removed, the old table holds the world again, and the next 70 frames draw.
/// Had the skipped frame put the new table in place of the old, the world would need the new
/// table and every record written, which doesn't fit.
///
/// The test catches that only while the room past the new tables is short of what that world
/// would need: about 1 MiB on MoltenVK. That's all buffers, so the test assumes a driver rounds a
/// buffer's memory by at most a few KiB.
fn a_world_draws_again_after_a_skipped_frame_grew_its_scene_table() {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let (draws, gray, _) = scene_of_one(&mut renderer, &mut stores);
    let far = |slot: u32| Mat4::from_translation(Vec3::new(1000.0 + slot as f32, 0.0, 0.0));
    // 512 a frame, so no arena grows to hold all 8,193 records at once.
    for chunk in 0..16 {
        for slot in (chunk * 512).max(1)..(chunk + 1) * 512 {
            stores
                .scene
                .set(slot, far(slot), &gray, u64::from(slot) + 1);
        }
        let rendered = render_or_skip(&mut renderer, &mut stores, &draws);
        assert!(rendered, "chunk {chunk} drawn");
    }
    // Until what the chunks let go of has gone.
    for i in 0..8 {
        let rendered = render_or_skip(&mut renderer, &mut stores, &draws);
        assert!(rendered, "settling frame {i} drawn");
    }
    let drawn = frame_pixels(&mut renderer);
    let grown = 16_384 * (208 + 4);
    renderer.limit_memory(grown + (448 << 10));
    for i in 0..4 {
        let rendered = render_or_skip(&mut renderer, &mut stores, &draws);
        assert!(rendered, "frame {i} within the limit");
    }
    stores.scene.set(8192, far(8192), &gray, 9000);
    let skipped = !render_or_skip(&mut renderer, &mut stores, &draws);
    assert!(skipped, "the table's frame skipped");
    stores.scene.remove(8192);
    let again = (0..70)
        .filter(|_| render_or_skip(&mut renderer, &mut stores, &draws))
        .count();
    assert_eq!(again, 70, "frames drawn again of 70");
    assert!(frame_pixels(&mut renderer) == drawn, "drawn as before");
    shut_down(renderer);
}

/// A view under TAA draws again at its size after a frame at another size was skipped.
///
/// A gray square draws antialiased in a view 32 pixels across, never drawn larger. Memory runs out
/// 64 KiB past it, so a frame of the view 64 pixels across is skipped, after making TAA's history
/// at that size, as a window resized can ask. A skipped frame leaves its number to the next. Had
/// TAA kept the frame before, the next frame at 32 pixels would resolve against history made again
/// and never written, which panics.
fn a_taa_view_draws_again_after_a_skipped_frame_at_another_size() {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let (draws, _) = settled_square(&mut renderer, &mut stores, 32);
    let frame = |renderer: &mut Renderer, stores: &mut Stores, side: u32| {
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            ..stores.data(filling([side; 2]), Viewpoint::default(), &draws)
        };
        rendered(renderer, data)
    };
    for i in 0..8 {
        assert!(frame(&mut renderer, &mut stores, 32), "frame {i} drawn");
    }
    renderer.limit_memory(64 << 10);
    let skipped = !frame(&mut renderer, &mut stores, MISFIT_SIDE);
    assert!(skipped, "the frame at {MISFIT_SIDE} pixels skipped");
    for i in 0..4 {
        let drawn = frame(&mut renderer, &mut stores, 32);
        assert!(drawn, "frame {i} back at 32 pixels drawn");
    }
    shut_down(renderer);
}

/// A view under TAA draws again after a skipped frame without antialiasing let its history go.
///
/// A gray square draws antialiased. Memory runs out 16 MiB past it. A frame without antialiasing,
/// as a server's states can ask, is skipped for an instance in scene slot 2^17, whose table would
/// take 52 MiB. That frame lets TAA's history go, and leaves its number to the next. Once the
/// instance is removed, the view antialiases again. Had TAA kept the frame before, the next frame
/// would resolve against history made again and never written, which panics.
fn a_taa_view_draws_again_after_a_skipped_frame_without_antialiasing() {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let (draws, gray) = settled_square(&mut renderer, &mut stores, MISFIT_SIDE);
    let (viewport, viewpoint) = (filling([MISFIT_SIDE; 2]), Viewpoint::default());
    let frame = |renderer: &mut Renderer, stores: &mut Stores, antialiasing| {
        let data = RenderData {
            antialiasing,
            ..stores.data(viewport, viewpoint, &draws)
        };
        rendered(renderer, data)
    };
    for i in 0..8 {
        assert!(
            frame(&mut renderer, &mut stores, Antialiasing::Taa),
            "frame {i} drawn"
        );
    }
    renderer.limit_memory(16 << 20);
    let far = Mat4::from_translation(Vec3::new(1000.0, 0.0, 0.0));
    stores.scene.set(1 << 17, far, &gray, 1);
    let skipped = !frame(&mut renderer, &mut stores, Antialiasing::None);
    assert!(skipped, "the frame without antialiasing skipped");
    stores.scene.remove(1 << 17);
    for i in 0..4 {
        let drawn = frame(&mut renderer, &mut stores, Antialiasing::Taa);
        assert!(drawn, "frame {i} antialiased again drawn");
    }
    shut_down(renderer);
}

/// Draws of a gray square, settled in a view `side` pixels square, and the square's draw.
fn settled_square(renderer: &mut Renderer, stores: &mut Stores, side: u32) -> (Draws, MeshDraw) {
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    let mut draws = Draws::default();
    draws.push(square, flat, Mat4::IDENTITY, gray);
    settle(
        renderer,
        stores,
        filling([side; 2]),
        Viewpoint::default(),
        &draws,
    );
    (draws, MeshDraw::new(square, flat, gray))
}

/// Frames skipped before they begin free what they let go of.
///
/// Memory runs out 16 MiB past what a frame of a gray square holds. An instance in scene slot 2^17
/// would grow the scene's table to 52 MiB, so 60 frames are skipped before they begin. Under TAA,
/// each sizes the view anew, from 32 to 63 pixels across, which lets go of TAA's history. The
/// memory held stays within 1 MiB of the first skipped frame's. Holding each history took about
/// 11 MB more.
fn skipped_frames_free_what_they_let_go_of() {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let gray = Vec4::new(0.5, 0.5, 0.5, 1.0);
    let mut draws = Draws::default();
    draws.push(square, flat, Mat4::IDENTITY, gray);
    let (viewport, viewpoint) = (filling([MISFIT_SIDE; 2]), Viewpoint::default());
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    renderer.limit_memory(16 << 20);
    let far = Mat4::from_translation(Vec3::new(1000.0, 0.0, 0.0));
    let instance = MeshDraw::new(square, flat, gray);
    stores.scene.set(1 << 17, far, &instance, 1);
    let mut held = Vec::new();
    for i in 0..60 {
        let side = 32 + i % 32;
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            ..stores.data(filling([side; 2]), viewpoint, &draws)
        };
        assert!(!rendered(&mut renderer, data), "frame {i} skipped");
        held.push(renderer.memory_budget().allocated);
    }
    let (first, most) = (held[0], held.iter().max().copied().unwrap_or(0));
    assert!(
        most < first + (1 << 20),
        "{first} bytes held after the first skipped frame, {most} at most after"
    );
    shut_down(renderer);
}

/// Frames skipped past [`Settings::most_skipped`] in a row end the renderer with
/// `gpu.out_of_memory`, and a frame that draws starts the count again.
///
/// The limit is 3. Memory runs out 16 MiB past what a frame of a gray square holds, and an instance
/// in scene slot 2^17 would grow the scene's table to 52 MiB. 3 frames are skipped, the square
/// draws once that instance is removed, and 3 more are skipped. The next frame fails, and so does
/// the one after it, as a renderer that failed does.
fn frames_skipped_past_the_limit_end_the_renderer() {
    const MOST: u32 = 3;
    let settings = Settings {
        most_skipped: Some(MOST),
        ..settings(None)
    };
    let instance = harness::instance();
    let mut renderer =
        Renderer::headless_on(&instance, &settings, MISFIT_SIDE, MISFIT_SIDE).expect("a renderer");
    let mut stores = Stores::default();
    let (draws, gray) = settled_square(&mut renderer, &mut stores, MISFIT_SIDE);
    renderer.limit_memory(16 << 20);
    let far = Mat4::from_translation(Vec3::new(1000.0, 0.0, 0.0));
    for run in 0..2 {
        stores.scene.set(1 << 17, far, &gray, 1);
        for i in 0..MOST {
            let drawn = render_or_skip(&mut renderer, &mut stores, &draws);
            assert!(!drawn, "run {run}'s frame {i} skipped");
        }
        if run == 0 {
            stores.scene.remove(1 << 17);
            assert!(render_or_skip(&mut renderer, &mut stores, &draws), "drawn");
        }
    }
    for code in [gg_gpu::codes::GPU_OUT_OF_MEMORY, codes::RENDERER_FAILED] {
        let (viewport, viewpoint) = (filling([MISFIT_SIDE; 2]), Viewpoint::default());
        let data = stores.data(viewport, viewpoint, &draws);
        let error = renderer.render(data).expect_err(code.as_str());
        assert_eq!(error.code(), code, "{error:#}");
    }
    shut_down(renderer);
}

/// A scene whose records table grows, but whose order's table memory has no room for, keeps its
/// old tables and holds nothing it made.
///
/// A scene of an instance in slot 0 has tables of 1,024 slots. 1,025 instances would grow the
/// records table to 2,048 slots of 208 bytes, and the order's to 8 KiB. Memory runs out 4 KiB past
/// the records table, so the frame is skipped as the order's table fails. Once memory has room,
/// the scene draws as before.
fn a_scene_whose_tables_grow_halfway_holds_nothing_it_made() {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let (draws, gray, drawn) = scene_of_one(&mut renderer, &mut stores);
    // Until what streaming let go of, such as its staging, has gone.
    for _ in 0..4 {
        assert!(
            render_or_skip(&mut renderer, &mut stores, &draws),
            "settled"
        );
    }
    let held = renderer.memory_budget().allocated;
    renderer.limit_memory(2048 * 208 + (4 << 10));
    for slot in 1..=1024 {
        let far = Mat4::from_translation(Vec3::new(1000.0 + slot as f32, 0.0, 0.0));
        stores.scene.set(slot, far, &gray, u64::from(slot) + 1);
    }
    assert!(
        !render_or_skip(&mut renderer, &mut stores, &draws),
        "skipped"
    );
    let allocated = renderer.memory_budget().allocated;
    assert!(
        allocated <= held,
        "{held} bytes held before, {allocated} after"
    );
    renderer.limit_memory(u64::MAX);
    assert!(render_or_skip(&mut renderer, &mut stores, &draws), "drawn");
    assert!(frame_pixels(&mut renderer) == drawn, "drawn as before");
    shut_down(renderer);
}

/// A scene that empties its last slot needs a table only up to the slot held before it.
///
/// Memory runs out 16 MiB past what a scene of an instance in slot 0 holds. An instance in slot
/// 2^17 would grow the scene's table to 52 MiB, so its frame is skipped. Once it's removed, the
/// scene draws as before.
fn a_scene_that_empties_its_last_slot_draws_again() {
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    let mut stores = Stores::default();
    let (draws, gray, drawn) = scene_of_one(&mut renderer, &mut stores);
    renderer.limit_memory(16 << 20);
    let far = Mat4::from_translation(Vec3::new(1000.0, 0.0, 0.0));
    stores.scene.set(1 << 17, far, &gray, 2);
    assert!(
        !render_or_skip(&mut renderer, &mut stores, &draws),
        "skipped"
    );
    stores.scene.remove(1 << 17);
    for i in 0..4 {
        let rendered = render_or_skip(&mut renderer, &mut stores, &draws);
        assert!(rendered, "frame {i} drawn again");
    }
    assert!(frame_pixels(&mut renderer) == drawn, "drawn as before");
    shut_down(renderer);
}

/// Records waiting to be written hold no room once their slots empty, and a table made anew
/// writes only the slots that hold instances.
///
/// - The scene's table holds 2^18 slots, and memory runs out 16 MiB past it. A frame of 2^17
///   instances more is skipped. Once they're removed, their 26 MiB of records go unwritten, and
///   the scene draws as before.
/// - Memory runs out 60 MiB past a scene of an instance in slot 0. An instance in slot 2^17 grows
///   the table to 52 MiB. The frame writes the two instances' records, not 26 MiB for every slot,
///   so it draws. Once that instance is removed, the scene draws as before.
fn records_of_emptied_slots_hold_no_room() {
    const FAR: u32 = 1 << 17;
    let far = |slot: u32| Mat4::from_translation(Vec3::new(1000.0 + slot as f32, 0.0, 0.0));
    for many in [true, false] {
        let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
        let mut stores = Stores::default();
        let (draws, gray, drawn) = scene_of_one(&mut renderer, &mut stores);
        let render =
            |renderer: &mut Renderer, stores: &mut Stores| render_or_skip(renderer, stores, &draws);
        if many {
            stores.scene.set(FAR, far(FAR), &gray, 2);
            assert!(render(&mut renderer, &mut stores), "the table grown");
            stores.scene.remove(FAR);
            assert!(render(&mut renderer, &mut stores), "the instance gone");
            renderer.limit_memory(16 << 20);
            for slot in 1..=FAR {
                stores
                    .scene
                    .set(slot, far(slot), &gray, u64::from(slot) + 1);
            }
            let skipped = !render(&mut renderer, &mut stores);
            assert!(skipped, "2^17 instances skipped");
            for slot in 1..=FAR {
                stores.scene.remove(slot);
            }
        } else {
            renderer.limit_memory(60 << 20);
            stores.scene.set(FAR, far(FAR), &gray, 2);
            let rendered = render(&mut renderer, &mut stores);
            assert!(rendered, "the table grown, and two records written");
            stores.scene.remove(FAR);
        }
        for i in 0..4 {
            let rendered = render(&mut renderer, &mut stores);
            assert!(rendered, "many {many}: frame {i} drawn again");
        }
        let same = frame_pixels(&mut renderer) == drawn;
        assert!(same, "many {many}: drawn as before");
        shut_down(renderer);
    }
}

/// A scene of a gray square in slot 0, settled in a [`MISFIT_SIDE`] square: draws showing the
/// scene, the square's draw, and the frame's pixels.
fn scene_of_one(renderer: &mut Renderer, stores: &mut Stores) -> (Draws, MeshDraw, Vec<u8>) {
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let gray = MeshDraw::new(square, flat, Vec4::new(0.5, 0.5, 0.5, 1.0));
    let mut draws = Draws::default();
    draws.draw_scene();
    let place = Mat4::from_translation(Vec3::new(-0.5, 0.5, 0.0));
    stores.scene.set(0, place, &gray, 1);
    let viewport = filling([MISFIT_SIDE; 2]);
    settle(renderer, stores, viewport, Viewpoint::default(), &draws);
    (draws, gray, frame_pixels(renderer))
}

/// Renders a frame of `draws` into a [`MISFIT_SIDE`] square, or none: `false` if it was skipped.
fn render_or_skip(renderer: &mut Renderer, stores: &mut Stores, draws: &Draws) -> bool {
    let (viewport, viewpoint) = (filling([MISFIT_SIDE; 2]), Viewpoint::default());
    rendered(renderer, stores.data(viewport, viewpoint, draws))
}

/// Renders a frame of `data` without UI, or none: `false` if it was skipped.
fn rendered(renderer: &mut Renderer, data: RenderData<'_>) -> bool {
    renderer.render(data).expect("a frame or none")
}

/// A mesh whose buffer would pass the device's buffer limit, here lowered to 4 MiB, never draws.
///
/// It's refused once for good, warned `renderer.mesh_too_large`, rather than tried again each
/// frame. So the queue empties, and a square beside it draws as ever.
fn meshes_past_the_buffer_limit_are_refused_for_good(log: &Path) {
    const LIMIT: u64 = 4 << 20;
    let mut renderer = renderer(MISFIT_SIDE, MISFIT_SIDE);
    renderer.limit_buffers(LIMIT);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    // A square's corners, then unused ones enough to pass the limit.
    let mut corners = vec![[0.0f32; 3]; (LIMIT / 12) as usize + 1];
    corners[..4].copy_from_slice(&[
        [-0.5, -0.5, 0.0],
        [0.5, -0.5, 0.0],
        [0.5, 0.5, 0.0],
        [-0.5, 0.5, 0.0],
    ]);
    let large = (stores.meshes)
        .add("large square", &corners, &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    let warned = || logged(log, codes::RENDERER_MESH_TOO_LARGE);
    let before = warned();
    let red = Vec4::new(1.0, 0.0, 0.0, 1.0);
    let put = |_: &mut Stores, draws: &mut Draws, at| draws.push(large, flat, at, red);
    let shown = misfit_draws(&mut renderer, &mut stores, (square, flat), put);
    let gray = [188, 188, 188, 255];
    assert!(
        close(shown[0], gray) && close(shown[1], CLEARED),
        "{shown:?}"
    );
    assert_eq!(warned() - before, 1, "warned once");
    shut_down(renderer);
}

/// A never-culled wall hides a plate behind it from the depth pyramid.
///
/// Plates beside the wall, half behind it and in front of it draw. The frame the wall goes draws
/// like a renderer that never saw the wall. Once the wall is back, the plate is hidden and
/// uncounted again.
fn occlusion_culling_draws_what_shows() {
    occlusion_culled(false);
}

/// As [`occlusion_culling_draws_what_shows`] with ambient occlusion: two depth-only passes, then a
/// shaded draw without a visibility buffer.
fn occlusion_culling_draws_what_shows_with_ambient_occlusion() {
    occlusion_culled(true);
}

/// The frames of [`occlusion_culling_draws_what_shows`], under a sky of 0.5 every way, with
/// ambient occlusion, if `occluded`.
fn occlusion_culled(occluded: bool) {
    const SIZE: u32 = 128;
    let viewport = filling([SIZE, SIZE]);
    // 5 in front of the origin, seeing a sixth of a turn across. That gives 22 pixels a unit at
    // z = 0, the wall's, and 14 at z = -3, the plates'.
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    // What a renderer draws with, and the frames with the wall and without.
    let made = || {
        let mut stores = Stores::default();
        if occluded {
            let sky = sky_texture(&mut stores.textures, [64, 32], |_, _| [0.5; 3]);
            stores.sky = Some(SkyImage {
                texture: sky,
                luminance: 1.0,
                rotation: 0.0,
            });
            stores.ambient_occlusion = Some(AmbientOcclusion::default());
        }
        let flat = flat_shader(&mut stores.shaders);
        let wall = square(&mut stores.meshes);
        let corners = [
            [-0.5, -0.5, 0.0],
            [0.5, -0.5, 0.0],
            [0.5, 0.5, 0.0],
            [-0.5, 0.5, 0.0],
        ];
        let whole = Lod {
            start: 0,
            count: 6,
            error: 0.0,
        };
        let sphere = Lods {
            levels: vec![whole],
            center: Vec3::ZERO,
            // Half the square's diagonal, to its corners.
            radius: std::f32::consts::FRAC_1_SQRT_2,
        };
        let plate = (stores.meshes)
            .add_lods("plate", &corners, &[0, 1, 2, 2, 3, 0], sphere)
            .expect("a mesh");
        let scene = |walled: bool| {
            let mut draws = Draws::default();
            if walled {
                // From past the view's left edge to 0.5 along X, and past its bottom and top.
                let across = Mat4::from_scale_rotation_translation(
                    Vec3::new(4.0, 6.0, 1.0),
                    Quat::IDENTITY,
                    Vec3::new(-1.5, 0.0, 0.0),
                );
                draws.push(wall, flat, across, Vec4::new(0.5, 0.5, 0.5, 1.0));
            }
            // Behind the wall; beside it; half behind its edge (the camera's line past x 0.5 at
            // z = 0 meets z = -3 at x 0.8); and in front.
            for (x, z, color) in [
                (-2.0, -3.0, Vec4::new(0.8, 0.1, 0.1, 1.0)),
                (2.5, -3.0, Vec4::new(0.1, 0.7, 0.1, 1.0)),
                (0.8, -3.0, Vec4::new(0.1, 0.2, 0.8, 1.0)),
                (-1.5, 2.0, Vec4::new(0.8, 0.7, 0.1, 1.0)),
            ] {
                draws.push(
                    plate,
                    flat,
                    Mat4::from_translation(Vec3::new(x, 0.0, z)),
                    color,
                );
            }
            draws
        };
        (stores, scene(true), scene(false))
    };
    let (mut fresh, mut renderer) = (renderer(SIZE, SIZE), renderer(SIZE, SIZE));
    let (mut stores, walled, open) = made();
    // The first frame finds nothing shown before, so its second pass draws all. The next frame's
    // second pass finds red hidden. The frame after that draws red in neither pass.
    settle(&mut renderer, &mut stores, viewport, viewpoint, &walled);
    drawn_again(&mut renderer, &mut stores, viewport, viewpoint, &walled);
    let drawn = drawn_again(&mut renderer, &mut stores, viewport, viewpoint, &walled);
    // The wall, and the plates of one run except the red.
    let kept = DrawCounts {
        draws: 2,
        instances: 4,
        triangles: 8,
    };
    assert_eq!(drawn, kept, "what the wall hides is drawn");
    let hidden = frame_pixels(&mut renderer);
    // The red plate's middle, and the blue one's right of the wall's edge.
    let (red, blue) = ([36, 64], [79, 64]);
    let gray = [encoded(0.5), encoded(0.5), encoded(0.5), 255];
    let found = pixel_at(&hidden, SIZE, red);
    assert!(
        close(found, gray),
        "the wall over the red plate is {found:?}"
    );
    let found = pixel_at(&hidden, SIZE, blue);
    let blue_shown = [encoded(0.1), encoded(0.2), encoded(0.8), 255];
    assert!(close(found, blue_shown), "the blue plate is {found:?}");
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &open));
    let shown = frame_pixels(&mut renderer);
    let found = pixel_at(&shown, SIZE, red);
    let red_shown = [encoded(0.8), encoded(0.1), encoded(0.1), 255];
    assert!(close(found, red_shown), "the red plate is {found:?}");
    let (mut fresh_stores, _, open) = made();
    settle(&mut fresh, &mut fresh_stores, viewport, viewpoint, &open);
    if occluded {
        // The sky shows a frame after its texture is drawable.
        render_without_ui(&mut fresh, fresh_stores.data(viewport, viewpoint, &open));
    }
    assert!(
        shown == frame_pixels(&mut fresh),
        "the frame the wall went differs from one that never saw it"
    );
    shut_down(fresh);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &walled);
    drawn_again(&mut renderer, &mut stores, viewport, viewpoint, &walled);
    let drawn = drawn_again(&mut renderer, &mut stores, viewport, viewpoint, &walled);
    assert_eq!(drawn, kept, "what the wall hides once it's back is drawn");
    assert!(
        frame_pixels(&mut renderer) == hidden,
        "the wall back draws otherwise than before it went"
    );
    shut_down(renderer);
}

/// Opaque draws go first, even when blending squares are pushed before them.
///
/// So a blending square in front blends over its opaque square, and one behind is hidden.
fn what_blends_goes_over_what_is_opaque_behind_it_in_any_order() {
    const SIZE: u32 = 64;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    // 16 pixels a unit, seeing from 2 behind the camera to 2 in front.
    let viewpoint = Viewpoint {
        projection: Projection::Orthographic {
            height: 4.0,
            near: -2.0,
            far: 2.0,
        },
        ..Viewpoint::default()
    };
    let at = |x: f32, z: f32| Mat4::from_translation(Vec3::new(x, 0.0, z));
    let veil = Sprite {
        color: Vec4::new(1.0, 1.0, 1.0, 0.5),
        ..Sprite::default()
    };
    let red = Vec4::new(0.8, 0.1, 0.1, 1.0);
    let mut draws = Draws::default();
    draws.push_sprite(at(-1.0, 0.5), veil);
    draws.push(square, flat, at(-1.0, 0.0), red);
    draws.push_sprite(at(1.0, -0.5), veil);
    draws.push(square, flat, at(1.0, 0.0), red);
    settle(
        &mut renderer,
        &mut stores,
        filling([SIZE, SIZE]),
        viewpoint,
        &draws,
    );
    let frame = frame_pixels(&mut renderer);
    shut_down(renderer);
    let veiled = [encoded(0.9), encoded(0.55), encoded(0.55), 255];
    let found = pixel_at(&frame, SIZE, [16, 32]);
    assert!(close(found, veiled), "the square in front is {found:?}");
    let opaque = [encoded(0.8), encoded(0.1), encoded(0.1), 255];
    let found = pixel_at(&frame, SIZE, [48, 32]);
    assert!(close(found, opaque), "the square behind is {found:?}");
}

/// [`floor_and_plates`]'s plate seen from above, with its cascade's texels 2 pixels across.
///
/// Moved a pixel along X, the view shows every pixel a pixel over, shadow edges too, because the
/// texels stay put in the world.
fn shadows_hold_still_as_the_view_moves() {
    const SIZE: u32 = 128;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let draws = floor_and_plates(&mut stores, 1);
    stores.lights = vec![sun(Vec3::new(1.0, -2.0, 0.7), Some(1000.0))];
    let viewport = filling([SIZE, SIZE]);
    let [before, after] = [0.0, 1.0 / 16.0].map(|x| {
        let viewpoint = looking_down(Vec3::new(x, 5.0, 0.0), 8.0, 1001.0);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        frame_pixels(&mut renderer)
    });
    let between = (before.as_chunks::<4>().0.iter())
        .filter(|pixel| pixel[0] > 8 && pixel[0] < 120)
        .count();
    assert!(between > 20, "{between} pixels of the shadow's edges");
    for y in 0..SIZE {
        for x in 0..SIZE - 1 {
            let (was, is) = (
                pixel_at(&before, SIZE, [x + 1, y]),
                pixel_at(&after, SIZE, [x, y]),
            );
            assert!(
                was.iter().zip(is).all(|(&a, b)| a.abs_diff(b) <= 2),
                "({x}, {y}) shows {is:?}, where the frame before showed {was:?} a pixel over"
            );
        }
    }
    shut_down(renderer);
}

/// The kept shadow maps' tests' world: a white floor 80 across under a slanted sun, and plates
/// over it, facing up, which are the scene's or draws.
struct Plated {
    stores: Stores,
    plate: MeshDraw,
    in_scene: bool,
}

impl Plated {
    const SIZE: u32 = 128;

    fn new(in_scene: bool) -> Self {
        let mut stores = Stores::default();
        let square = model_square(&mut stores.meshes);
        let white = Material {
            workflow: metallic(0.0, 1.0),
            ..Material::default()
        };
        let material = stores.materials.add(&white);
        let plate =
            MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
        stores.lights = vec![sun(Vec3::new(0.5, -1.0, 0.3), Some(40.0))];
        Self {
            stores,
            plate,
            in_scene,
        }
    }

    /// Where the twelve plates hang at first: four rows of three, 0.6 to 1.6 over the floor.
    fn places() -> Vec<Option<Vec3>> {
        let place = |i: u32| {
            let (column, row) = ((i % 4) as f32, (i / 4) as f32);
            Vec3::new(
                -6.0 + 5.0 * column,
                0.6 + 0.5 * (i % 3) as f32,
                6.0 - 6.0 * row,
            )
        };
        (0..12).map(|i| Some(place(i))).collect()
    }

    /// Puts each plate at its place of `places`, or takes it away for `None`. Returns the draws of
    /// a frame of the world: the floor, and the plates unless they're the scene's.
    fn place(&mut self, places: &[Option<Vec3>]) -> Draws {
        let mut draws = Draws::default();
        draws.push_draw(facing_up(80.0, Vec3::ZERO), &self.plate, 0);
        for (i, at) in places.iter().enumerate() {
            let slot = 1 + i as u32;
            match (at, self.in_scene) {
                (Some(at), true) => {
                    let id = u64::from(slot) + 1;
                    (self.stores.scene).set(slot, facing_up(1.5, *at), &self.plate, id);
                }
                (Some(at), false) => draws.push_draw(facing_up(1.5, *at), &self.plate, 0),
                (None, true) => self.stores.scene.remove(slot),
                (None, false) => {}
            }
        }
        draws
    }

    /// The view from `step` steps along a walk over the plates, turning as it goes.
    fn walking(step: f32) -> Viewpoint {
        Viewpoint {
            position: DVec3::new(
                -8.0 + 0.5 * f64::from(step),
                2.5,
                10.0 - 0.45 * f64::from(step),
            ),
            rotation: Quat::from_rotation_y(-0.7 + 0.02 * step) * Quat::from_rotation_x(-0.4),
            projection: Projection::Perspective {
                fov: PI / 3.0,
                near: 0.1,
            },
        }
    }

    /// What a renderer that kept nothing shows of `places` from `viewpoint`.
    fn fresh(in_scene: bool, places: &[Option<Vec3>], viewpoint: Viewpoint) -> Vec<u8> {
        let mut world = Self::new(in_scene);
        let draws = world.place(places);
        let mut renderer = renderer(Self::SIZE, Self::SIZE);
        let viewport = filling([Self::SIZE; 2]);
        settle(
            &mut renderer,
            &mut world.stores,
            viewport,
            viewpoint,
            &draws,
        );
        let frame = frame_pixels(&mut renderer);
        shut_down(renderer);
        frame
    }
}

/// What the last frame did with each shadow map of what holds still, for a renderer that cast
/// shadows in it.
fn shadows_drawn(renderer: &Renderer) -> [ShadowDrawn; 4] {
    renderer.shadows_drawn().expect("the frame cast shadows")
}

/// What it did with each shadow map of what moves: the tiles it copied and those it drew over.
/// `None` where nothing moves over a cascade.
fn shadows_moved(renderer: &Renderer) -> [Option<(u32, u32)>; 4] {
    let moved = renderer.shadows_moved().expect("the frame cast shadows");
    moved.map(|moved| moved.map(|ShadowMoved { copied, drawn }| (copied, drawn)))
}

/// The frames a scene's instance holds still for before the shadow maps of what holds still take
/// it in: `STILL_AFTER` in `src/mesh/casters.rs`.
const STILL_AFTER: usize = 32;

/// How many pixels of two frames are more than 2 levels apart in a channel.
fn pixels_apart(a: &[u8], b: &[u8]) -> usize {
    let pixels = a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0);
    pixels
        .filter(|(a, b)| a.iter().zip(*b).any(|(&a, &b)| a.abs_diff(b) > 2))
        .count()
}

/// How many pixels of a frame are darker than the lit floor and the cleared sky: shadows, and
/// what faces away from the light.
fn pixels_shaded(frame: &[u8]) -> usize {
    let pixels = frame.as_chunks::<4>().0.iter();
    pixels.filter(|pixel| pixel[0] < 100).count()
}

/// Checks that `kept`, a frame `size` pixels square of a renderer that keeps its shadow maps,
/// shows what `fresh` does, a frame of one that kept nothing.
///
/// No pixel is more than 8 levels apart in a channel, and at most 8 pixels are more than 2 apart.
/// A shadow missing or left behind is off by a hundred levels over many pixels. A few pixels on
/// shadows' edges differ by 3 levels between any two renderers that drew different frames before,
/// whether they keep their maps or not: through the visibility buffer, on an Apple M5 Max, 1 or 2
/// pixels do.
///
/// A mismatch writes both as `<what>-<process ID>.kept.png` and `.fresh.png` in
/// `CARGO_TARGET_TMPDIR`.
fn shadows_match(what: &str, size: u32, kept: &[u8], fresh: &[u8]) {
    let (apart, most) = (pixels_apart(kept, fresh), self::apart(kept, fresh));
    if apart <= 8 && most <= 8 {
        return;
    }
    let name = what.replace([' ', ',', ':', '.'], "_");
    let written = [("kept", kept), ("fresh", fresh)].map(|(which, pixels)| {
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("{name}-{}.{which}.png", std::process::id()));
        write_png(&path, size, size, pixels);
        path
    });
    panic!(
        "{what}: {apart} pixels of kept shadows differ from fresh ones, by up to {most} levels; \
         the frames are at {} and {}",
        written[0].display(),
        written[1].display()
    );
}

/// A view that walks and turns over [`Plated`]'s plates draws its shadow maps in parts, never
/// afresh, and shows what a renderer that kept nothing shows from the same place.
///
/// The walk takes the nearest cascades' boxes round their maps' edges several times. A view that
/// stands still draws nothing of its maps. A view that creeps draws nothing on most frames: a map
/// is drawn once the view has moved a tile's width, and then a tile past what the view needs.
fn kept_shadows_show_as_fresh_ones_while_the_view_moves() {
    const SIZE: u32 = Plated::SIZE;
    let viewport = filling([SIZE, SIZE]);
    let places = Plated::places();
    for in_scene in [true, false] {
        let mut world = Plated::new(in_scene);
        let draws = world.place(&places);
        let mut renderer = renderer(SIZE, SIZE);
        let start = Plated::walking(0.0);
        settle(&mut renderer, &mut world.stores, viewport, start, &draws);
        // Drawn afresh as its assets came, then whole to keep, then held.
        let mut still = Vec::new();
        for _ in 0..3 {
            render_without_ui(&mut renderer, world.stores.data(viewport, start, &draws));
            still.push(frame_pixels(&mut renderer));
        }
        assert_eq!(renderer.shadows_drawn(), Some([ShadowDrawn::Held; 4]));
        assert!(still[1] == still[2], "a held map shows as the frame before");
        let (mut parts, mut wholes, mut most) = (0, 0, 0);
        for step in 1..=40 {
            let viewpoint = Plated::walking(step as f32);
            render_without_ui(
                &mut renderer,
                world.stores.data(viewport, viewpoint, &draws),
            );
            let drawn = renderer.shadows_drawn().expect("the frame cast shadows");
            for (cascade, drawn) in drawn.into_iter().enumerate() {
                match drawn {
                    ShadowDrawn::Afresh => panic!("step {step} drew map {cascade} afresh"),
                    ShadowDrawn::Whole(_) => wholes += 1,
                    ShadowDrawn::Part(tiles) => {
                        parts += 1;
                        most = most.max(tiles);
                    }
                    ShadowDrawn::Held => {}
                }
            }
            if step % 8 != 0 {
                continue;
            }
            let kept = frame_pixels(&mut renderer);
            let fresh = Plated::fresh(in_scene, &places, viewpoint);
            let shaded = pixels_shaded(&kept);
            assert!(shaded > 200, "step {step} shows {shaded} pixels of shadow");
            let what = format!("walked {step} steps, plates in the scene {in_scene}");
            shadows_match(&what, SIZE, &kept, &fresh);
        }
        // A step moves the nearest box by two or three tiles, of 32 across.
        assert!(
            parts >= 100 && wholes <= 4 && most < 400,
            "{parts} maps drawn in part, of at most {most} tiles, and {wholes} whole"
        );
        // A fiftieth of a step a frame is a tenth of the nearest map's tile.
        let (mut still, mut parts) = (0, 0);
        let creeping = |frame: u32| Plated::walking(40.0 + frame as f32 / 50.0);
        for frame in 1..=40 {
            render_without_ui(
                &mut renderer,
                world.stores.data(viewport, creeping(frame), &draws),
            );
            let drawn = shadows_drawn(&renderer);
            still += usize::from(drawn == [ShadowDrawn::Held; 4]);
            for (cascade, drawn) in drawn.into_iter().enumerate() {
                match drawn {
                    ShadowDrawn::Held => {}
                    ShadowDrawn::Part(_) => parts += 1,
                    other => panic!("creeping, frame {frame} drew map {cascade}: {other:?}"),
                }
            }
        }
        assert!(
            still >= 24 && (1..=40).contains(&parts),
            "creeping, {still} of 40 frames drew no map, and the rest {parts} in part"
        );
        let kept = frame_pixels(&mut renderer);
        let fresh = Plated::fresh(in_scene, &places, creeping(40));
        let what = format!("crept 40 frames, plates in the scene {in_scene}");
        shadows_match(&what, SIZE, &kept, &fresh);
        shut_down(renderer);
    }
}

/// A plate that moves, goes and comes back takes its shadow with it, whether it's the scene's or
/// a draw. Each frame shows what a renderer that kept nothing shows.
///
/// - The scene's plate is drawn over a copy of the tiles under it. The maps of what holds still
///   are drawn only as it leaves them, where it stood, and as it comes to hold still again.
/// - A draw's plate is drawn into the maps of what holds still, a few tiles where it was and
///   where it is: each frame makes the draws anew.
fn kept_shadows_follow_what_moves() {
    const SIZE: u32 = Plated::SIZE;
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Plated::walking(14.0);
    for in_scene in [true, false] {
        let mut world = Plated::new(in_scene);
        let mut places = Plated::places();
        let mut draws = world.place(&places);
        let mut renderer = renderer(SIZE, SIZE);
        settle(
            &mut renderer,
            &mut world.stores,
            viewport,
            viewpoint,
            &draws,
        );
        // Long enough for the scene's plates, set as the world began, to hold still.
        for _ in 0..STILL_AFTER + 3 {
            render_without_ui(
                &mut renderer,
                world.stores.data(viewport, viewpoint, &draws),
            );
        }
        assert_eq!(renderer.shadows_drawn(), Some([ShadowDrawn::Held; 4]));
        assert_eq!(shadows_moved(&renderer), [None; 4]);
        let unmoved = frame_pixels(&mut renderer);
        // The plate ahead of the view, sliding, then gone, then back where it began.
        let first = places[5].expect("every plate hangs at first");
        let moves = (1..=6)
            .map(|frame| Some(first + Vec3::new(0.35, 0.05, 0.2) * frame as f32))
            .chain([None, Some(first)]);
        for (frame, at) in moves.enumerate() {
            places[5] = at;
            draws = world.place(&places);
            render_without_ui(
                &mut renderer,
                world.stores.data(viewport, viewpoint, &draws),
            );
            let drawn = renderer.shadows_drawn().expect("the frame cast shadows");
            let tiles = drawn.map(|drawn| match drawn {
                ShadowDrawn::Held => 0,
                ShadowDrawn::Part(tiles) => tiles,
                other => panic!("frame {frame} drew a map as {other:?}"),
            });
            let moved = shadows_moved(&renderer);
            let what = format!("frame {frame} drew {tiles:?} tiles, and of what moves {moved:?}");
            // The plate's sphere covers a fifth of the nearest map's side.
            let some = tiles.iter().any(|&tiles| tiles > 0);
            assert!(tiles.iter().all(|&tiles| tiles <= 400), "{what}");
            let over = moved.iter().flatten();
            match (in_scene, frame) {
                (false, _) => assert!(some && moved == [None; 4], "{what}"),
                // It leaves the still maps, and every map it's over takes all its still map
                // holds. So does every map as it comes back.
                (true, 0 | 7) => {
                    assert_eq!(some, frame == 0, "{what}");
                    assert!(over.clone().any(|&(_, drawn)| drawn > 0), "{what}");
                    assert!(over.clone().all(|&(copied, _)| copied > 100), "{what}");
                }
                // Gone, nothing moves.
                (true, 6) => assert!(!some && moved == [None; 4], "{what}"),
                (true, _) => {
                    assert!(!some && over.clone().any(|&(_, drawn)| drawn > 0), "{what}");
                    assert!(over.clone().all(|&(copied, _)| copied <= 400), "{what}");
                }
            }
            let kept = frame_pixels(&mut renderer);
            let fresh = Plated::fresh(in_scene, &places, viewpoint);
            let what = format!("moved in frame {frame}, plates in the scene {in_scene}");
            shadows_match(&what, SIZE, &kept, &fresh);
        }
        let back = frame_pixels(&mut renderer);
        shadows_match("the plate back where it began", SIZE, &back, &unmoved);
        // Left where it is, it costs nothing, and comes to hold still: the still maps take it
        // in, once, and then nothing moves.
        let mut taken = 0;
        for frame in 0..STILL_AFTER + 2 {
            render_without_ui(
                &mut renderer,
                world.stores.data(viewport, viewpoint, &draws),
            );
            let drawn = shadows_drawn(&renderer);
            let moved = shadows_moved(&renderer);
            let held = drawn == [ShadowDrawn::Held; 4];
            taken += usize::from(!held);
            assert!(
                held || (in_scene && moved == [None; 4]),
                "left alone, frame {frame}: {drawn:?}, and of what moves {moved:?}"
            );
            let nothing = moved.iter().flatten().all(|&moved| moved == (0, 0));
            assert!(nothing, "left alone, frame {frame}: {moved:?}");
        }
        assert_eq!(taken, usize::from(in_scene));
        assert_eq!(shadows_moved(&renderer), [None; 4]);
        let settled = frame_pixels(&mut renderer);
        shadows_match("the plate holding still again", SIZE, &settled, &unmoved);
        shut_down(renderer);
    }
}

/// A plate that steps aside once comes to hold still while another plate of its run circles over
/// it. The maps of what holds still take the first in, in the frame it has held still for
/// [`STILL_AFTER`] frames, and are drawn in no other frame after the two left them. Every frame
/// round that one shows what a renderer that kept nothing shows.
///
/// The circling plate's sphere is over the first's tiles, so each frame copies them and draws over
/// them what the culling finds moving there. The culling finds what moves by each instance's own
/// record, so it must take the first plate as still from the frame the renderer does, not before
/// and not after.
fn kept_shadows_take_in_what_comes_to_hold_still() {
    const SIZE: u32 = Plated::SIZE;
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Plated::walking(14.0);
    let mut world = Plated::new(true);
    let mut places = Plated::places();
    let draws = world.place(&places);
    let mut renderer = renderer(SIZE, SIZE);
    settle(
        &mut renderer,
        &mut world.stores,
        viewport,
        viewpoint,
        &draws,
    );
    for _ in 0..STILL_AFTER + 3 {
        render_without_ui(
            &mut renderer,
            world.stores.data(viewport, viewpoint, &draws),
        );
    }
    assert_eq!(shadows_moved(&renderer), [None; 4]);
    let first = places[5].expect("every plate hangs at first");
    let stepped = first + Vec3::new(0.35, 0.05, 0.2);
    let circling = |frame: usize| {
        let turn = frame as f32 * 0.4;
        let round = Vec3::new(math::libm::cosf(turn), 0.0, math::libm::sinf(turn));
        stepped + Vec3::new(0.0, 0.7, 0.0) + 0.5 * round
    };
    for frame in 0..=STILL_AFTER + 3 {
        places[5] = Some(stepped);
        places[6] = Some(circling(frame));
        let draws = world.place(&places);
        render_without_ui(
            &mut renderer,
            world.stores.data(viewport, viewpoint, &draws),
        );
        let (drawn, moved) = (shadows_drawn(&renderer), shadows_moved(&renderer));
        let what = format!("frame {frame}: {drawn:?}, and of what moves {moved:?}");
        let part = (drawn.iter()).any(|drawn| matches!(drawn, ShadowDrawn::Part(1..)));
        let rest =
            (drawn.iter()).all(|drawn| matches!(drawn, ShadowDrawn::Held | ShadowDrawn::Part(_)));
        // Both leave the still maps in frame 0, where the first plate is set for the last time.
        assert_eq!(part, frame == 0 || frame == STILL_AFTER, "{what}");
        assert!(rest, "{what}");
        assert!(
            moved.iter().flatten().any(|&(_, drawn)| drawn > 0),
            "{what}"
        );
        if frame + 3 >= STILL_AFTER {
            let kept = frame_pixels(&mut renderer);
            let fresh = Plated::fresh(true, &places, viewpoint);
            let what = format!("a plate held still for {frame} frames beside one that circles");
            shadows_match(&what, SIZE, &kept, &fresh);
        }
    }
    shut_down(renderer);
}

/// A skinned strip standing on a floor bends at its middle joint, its instance staying put. Its
/// shadow bends with it: the frame draws it over a copy of a few tiles of the maps it's over,
/// draws none of what holds still, and shows what a renderer that kept nothing shows. Posed the
/// same again, it draws nothing.
fn kept_shadows_follow_a_skin() {
    const SIZE: u32 = 128;
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 2.0, 6.0),
        rotation: Quat::from_rotation_x(-0.3),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    // A world, and its draws with the strip's top joint turned by `bend`.
    let world = || {
        let mut stores = Stores::default();
        let square = model_square(&mut stores.meshes);
        // The strip of `skinned_meshes_move_with_their_joints`, a unit wide.
        let rows = [-1.0, -0.5, 0.0, 0.5, 1.0];
        let (mut vertices, mut skin) = (Vec::new(), Vec::new());
        for (row, y) in rows.into_iter().enumerate() {
            let weights = match row {
                0 | 1 => [1.0, 0.0, 0.0, 0.0],
                2 => [0.5, 0.5, 0.0, 0.0],
                _ => [0.0, 1.0, 0.0, 0.0],
            };
            for x in [-0.5, 0.5] {
                vertices.push(ModelVertex {
                    position: Vec3::new(x, y, 0.0),
                    uv: Vec2::ZERO,
                    color: Vec4::ONE,
                    normal: Vec3::Z,
                    tangent: Vec4::X,
                });
                skin.push(SkinVertex::new([0, 1, 0, 0], weights));
            }
        }
        let indices: Vec<u32> = (0..4)
            .flat_map(|row| {
                let at = 2 * row;
                [at, at + 1, at + 3, at + 3, at + 2, at]
            })
            .collect();
        let reach = [Vec3::new(-1.5, -1.5, -0.5), Vec3::new(1.5, 1.5, 0.5)];
        let strip = ModelMesh::pack_skinned("strip", &vertices, indices, Vec::new(), skin, reach)
            .expect("a mesh");
        let strip = stores
            .meshes
            .add_model("standing strip", &strip)
            .expect("a mesh");
        let white = Material {
            workflow: metallic(0.0, 1.0),
            double_sided: true,
            ..Material::default()
        };
        let material = stores.materials.add(&white);
        let (materials, shaders) = (&stores.materials, &mut stores.shaders);
        let floor = MeshDraw::with_material(square, material, materials, shaders);
        let strip_draw = MeshDraw::with_material(strip, material, materials, shaders);
        stores.lights = vec![sun(Vec3::new(0.6, -1.0, -0.2), Some(40.0))];
        let draws = move |bend: f32| {
            let mut draws = Draws::default();
            draws.push_draw(facing_up(80.0, Vec3::ZERO), &floor, 0);
            // Standing on the floor, facing the view.
            draws.push_draw(
                Mat4::from_translation(Vec3::new(0.0, 1.0, 0.0)),
                &strip_draw,
                0,
            );
            draws.skin(strip, [Mat4::IDENTITY, Mat4::from_rotation_z(bend)]);
            draws
        };
        (stores, draws)
    };
    let fresh = |bend: f32| {
        let (mut stores, draws) = world();
        let draws = draws(bend);
        let mut renderer = renderer(SIZE, SIZE);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        // A mesh is posed from the frame after it arrives, which draws the maps afresh again.
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        assert_eq!(shadows_drawn(&renderer), [ShadowDrawn::Afresh; 4]);
        let frame = frame_pixels(&mut renderer);
        shut_down(renderer);
        frame
    };
    let (mut stores, draws) = world();
    let mut renderer = renderer(SIZE, SIZE);
    let straight = draws(0.0);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &straight);
    for _ in 0..3 {
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &straight));
    }
    assert_eq!(renderer.shadows_drawn(), Some([ShadowDrawn::Held; 4]));
    // A skinned mesh moves whether or not it's posed anew, so its maps hold it apart.
    let over = shadows_moved(&renderer);
    assert!(over.iter().any(Option::is_some), "{over:?}");
    assert!(
        over.iter().flatten().all(|&moved| moved == (0, 0)),
        "{over:?}"
    );
    let unbent = frame_pixels(&mut renderer);
    for bend in [0.4, 0.9] {
        let bent = draws(bend);
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &bent));
        let (drawn, moved) = (shadows_drawn(&renderer), shadows_moved(&renderer));
        let tiles = moved.iter().flatten();
        assert!(
            drawn == [ShadowDrawn::Held; 4]
                && tiles.clone().any(|&(_, drawn)| drawn > 0)
                && tiles
                    .clone()
                    .all(|&(copied, drawn)| drawn <= copied && copied <= 200),
            "bent by {bend}: {drawn:?}, and of what moves {moved:?}"
        );
        let kept = frame_pixels(&mut renderer);
        let changed = pixels_apart(&kept, &unbent);
        assert!(changed > 50, "bent by {bend}, {changed} pixels changed");
        shadows_match(
            &format!("a strip bent by {bend}"),
            SIZE,
            &kept,
            &fresh(bend),
        );
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &bent));
        assert_eq!(renderer.shadows_drawn(), Some([ShadowDrawn::Held; 4]));
        assert_eq!(shadows_moved(&renderer), over, "posed the same again");
    }
    shut_down(renderer);
}

/// A frame whose light turns, whose maps change size, whose origin moves or that a mesh comes in
/// draws every shadow map afresh, as does each frame while the mesh is on its way to the GPU. The
/// frame after draws them whole to keep, and the next holds them. Each shows what a renderer that
/// kept nothing shows.
fn kept_shadows_are_drawn_afresh_when_all_may_have_changed() {
    const SIZE: u32 = Plated::SIZE;
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Plated::walking(14.0);
    let places = Plated::places();
    let mut world = Plated::new(true);
    let draws = world.place(&places);
    let mut renderer = renderer(SIZE, SIZE);
    settle(
        &mut renderer,
        &mut world.stores,
        viewport,
        viewpoint,
        &draws,
    );
    // The frame its assets arrived in drew the maps afresh.
    assert_eq!(shadows_drawn(&renderer), [ShadowDrawn::Afresh; 4]);
    let first = frame_pixels(&mut renderer);
    let shaded = pixels_shaded(&first);
    assert!(shaded > 200, "{shaded} pixels of shadow");
    // Renders a frame after `change`, and checks that it and the frames after draw the maps afresh
    // while anything streams, then whole, then not at all, the last three showing the same.
    let mut afresh = |world: &mut Plated, what: &str, change: &dyn Fn(&mut RenderData<'_>)| {
        let mut frames = Vec::new();
        let mut expected = "afresh";
        loop {
            let mut data = world.stores.data(viewport, viewpoint, &draws);
            change(&mut data);
            render_without_ui(&mut renderer, data);
            let drawn = renderer.shadows_drawn().expect("the frame cast shadows");
            let all = |is: fn(&ShadowDrawn) -> bool| drawn.iter().all(is);
            let as_expected = match expected {
                "afresh" => all(|drawn| *drawn == ShadowDrawn::Afresh),
                "whole" => all(|drawn| matches!(drawn, ShadowDrawn::Whole(1..))),
                _ => all(|drawn| *drawn == ShadowDrawn::Held),
            };
            assert!(as_expected, "{what}: {drawn:?}, not {expected}");
            frames.push(frame_pixels(&mut renderer));
            // A GPU with a transfer queue copies a mesh over a frame or more after it comes.
            expected = match expected {
                "afresh" if !renderer.streaming().is_empty() => {
                    assert!(
                        frames.len() < 200,
                        "{what}: still streaming after 200 frames"
                    );
                    "afresh"
                }
                "afresh" => "whole",
                "whole" => "held",
                _ => break,
            };
        }
        let [.., fresh, whole, held] = &frames[..] else {
            unreachable!("three frames or more");
        };
        shadows_match(what, SIZE, whole, fresh);
        assert!(
            whole == held,
            "{what}: a held map shows as the frame before"
        );
        fresh.clone()
    };
    let very_high = afresh(&mut world, "larger maps", &|data| {
        data.shadow_quality = ShadowQuality::VeryHigh;
    });
    assert!(pixels_apart(&very_high, &first) > 0, "sharper shadows show");
    // The origin elsewhere: the maps' texels are placed from it.
    let by = DVec3::new(7.5, 0.0, -3.25);
    afresh(&mut world, "another origin", &|data| {
        data.shadow_quality = ShadowQuality::VeryHigh;
        data.origin = by;
    });
    // A light a little turned.
    world.stores.lights = vec![sun(Vec3::new(0.5, -1.0, 0.35), Some(40.0))];
    let turned = afresh(&mut world, "a turned light", &|data| {
        data.shadow_quality = ShadowQuality::VeryHigh;
        data.origin = by;
    });
    assert!(pixels_apart(&turned, &very_high) > 0, "the shadows turned");
    // A mesh nothing draws yet: what casts may change by more than the scene tells.
    square(&mut world.stores.meshes);
    afresh(&mut world, "a mesh came", &|data| {
        data.shadow_quality = ShadowQuality::VeryHigh;
        data.origin = by;
    });
    shut_down(renderer);
}

/// A game's shader may move its vertices by the frame's time, so what it draws casts anew each
/// frame: a still frame draws a square drawn by one over a copy of the tiles under it, in the maps
/// it's over, and draws nothing of what holds still. Without the square, nothing moves.
fn kept_shadows_are_drawn_each_frame_under_a_games_shader() {
    const SIZE: u32 = Plated::SIZE;
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Plated::walking(14.0);
    let mut world = Plated::new(true);
    let plates = world.place(&Plated::places());
    let flat = flat_shader(&mut world.stores.shaders);
    // A unit square with its sphere: one without bounds would cast over every tile.
    let corners = [
        [-0.5, -0.5, 0.0],
        [0.5, -0.5, 0.0],
        [0.5, 0.5, 0.0],
        [-0.5, 0.5, 0.0_f32],
    ];
    let lods = Lods {
        levels: vec![Lod {
            start: 0,
            count: 6,
            error: 0.0,
        }],
        center: Vec3::ZERO,
        radius: 0.75,
    };
    let square = (world.stores.meshes)
        .add_lods("bounded square", &corners, &[0, 1, 2, 2, 3, 0], lods)
        .expect("a mesh");
    let mut with = world.place(&Plated::places());
    let over =
        Mat4::from_translation(Vec3::new(-1.0, 1.2, 3.0)) * Mat4::from_rotation_x(-FRAC_PI_2);
    with.push(square, flat, over, Vec4::ONE);
    let mut renderer = renderer(SIZE, SIZE);
    settle(&mut renderer, &mut world.stores, viewport, viewpoint, &with);
    // Long enough for the scene's plates to hold still, so only the square moves.
    for _ in 0..STILL_AFTER + 2 {
        render_without_ui(&mut renderer, world.stores.data(viewport, viewpoint, &with));
    }
    for frame in 0..3 {
        render_without_ui(&mut renderer, world.stores.data(viewport, viewpoint, &with));
        let (drawn, moved) = (shadows_drawn(&renderer), shadows_moved(&renderer));
        let tiles = moved.iter().flatten();
        assert!(
            drawn == [ShadowDrawn::Held; 4]
                && tiles.clone().any(|&(_, drawn)| drawn > 0)
                && tiles
                    .clone()
                    .all(|&(copied, drawn)| drawn == copied && copied <= 300),
            "frame {frame}: {drawn:?}, and of what moves {moved:?}"
        );
    }
    let shadowed = frame_pixels(&mut renderer);
    // Gone, nothing moves, and the view reads the maps of what holds still.
    render_without_ui(
        &mut renderer,
        world.stores.data(viewport, viewpoint, &plates),
    );
    assert!(pixels_apart(&frame_pixels(&mut renderer), &shadowed) > 20);
    assert_eq!(shadows_drawn(&renderer), [ShadowDrawn::Held; 4]);
    assert_eq!(shadows_moved(&renderer), [None; 4]);
    let fresh = Plated::fresh(true, &Plated::places(), viewpoint);
    let kept = frame_pixels(&mut renderer);
    shadows_match("a game shader's square gone", SIZE, &kept, &fresh);
    shut_down(renderer);
}

/// A view shows a kept shadow map by its name, as a frame lists it, whether the frame draws the
/// map or holds it.
fn a_kept_shadow_map_shows_by_its_name() {
    const SIZE: u32 = Plated::SIZE;
    let viewport = filling([SIZE, SIZE]);
    let viewpoint = Plated::walking(14.0);
    let mut world = Plated::new(true);
    let draws = world.place(&Plated::places());
    let mut renderer = renderer(SIZE, SIZE);
    settle(
        &mut renderer,
        &mut world.stores,
        viewport,
        viewpoint,
        &draws,
    );
    for frame in 0..4 {
        let data = RenderData {
            view_mode: Some(ViewMode::Image("shadow cascade 2")),
            ..world.stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let shown = frame_pixels(&mut renderer);
        let depths = shown.as_chunks::<4>().0.iter();
        let cast = depths.filter(|pixel| pixel[0] > 0).count();
        assert!(
            cast > 100,
            "frame {frame} shows {cast} pixels of the map's depth"
        );
    }
    assert_eq!(shadows_drawn(&renderer), [ShadowDrawn::Held; 4]);
    shut_down(renderer);
}

/// A floor under lights 0°, 40°, 70° and 80° from straight down draws as without shadows, in and
/// past every cascade. It shows no shadow acne.
fn surfaces_cast_no_shadows_on_themselves() {
    const SIZE: u32 = 160;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let white = Material {
        workflow: metallic(0.0, 1.0),
        ..Material::default()
    };
    let material = stores.materials.add(&white);
    let floor = MeshDraw::with_material(square, material, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(400.0, Vec3::ZERO), &floor, 0);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 2.0, 0.0),
        rotation: Quat::from_rotation_x(math::to_radians(-25.0)),
        projection: Projection::Perspective {
            fov: PI / 3.0,
            near: 0.1,
        },
    };
    let viewport = filling([SIZE, SIZE]);
    for degrees in [0.0_f32, 40.0, 70.0, 80.0] {
        let (sin, cos) = math::libm::sincosf(math::to_radians(degrees));
        // Turned a little, so the light's texels don't line up with the floor's edges.
        let direction = Vec3::new(sin * 0.8, -cos, sin * 0.6);
        let [lit, shadowed] = [None, Some(50.0)].map(|distance| {
            stores.lights = vec![sun(direction, distance)];
            settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
            frame_pixels(&mut renderer)
        });
        let differ = (lit.as_chunks::<4>().0.iter())
            .zip(shadowed.as_chunks::<4>().0)
            .filter(|(a, b)| a.iter().zip(*b).any(|(&a, &b)| a.abs_diff(b) > 1))
            .count();
        assert_eq!(
            differ, 0,
            "{differ} pixels under a light {degrees}° from straight down"
        );
    }
    shut_down(renderer);
}

/// [`model_square`] with vertex alpha from opaque at its left edge to transparent at its right.
///
/// Masked, it draws its left half.
fn half_square(meshes: &mut Meshes) -> Mesh<PackedVertex> {
    let corner = |[x, y]: [f32; 2], uv: [f32; 2]| ModelVertex {
        position: Vec3::new(x, y, 0.0),
        uv: Vec2::from(uv),
        color: Vec4::new(1.0, 1.0, 1.0, 0.5 - x),
        normal: Vec3::Z,
        tangent: Vec4::new(1.0, 0.0, 0.0, 1.0),
    };
    let corners = [
        corner([-0.5, -0.5], [0.0, 1.0]),
        corner([0.5, -0.5], [1.0, 1.0]),
        corner([0.5, 0.5], [1.0, 0.0]),
        corner([-0.5, 0.5], [0.0, 0.0]),
    ];
    add_model(meshes, "half square", &corners, &[0, 1, 2, 2, 3, 0])
}

/// Cuts `mesh`'s levels into meshlets like the cooker does, more simply.
///
/// Each meshlet has the sphere round its vertices' box, and a cone as
/// `meshopt_computeClusterBounds` makes it, widened for rounding.
fn cut_meshlets(mesh: &mut ModelMesh) {
    let positions = mesh.positions();
    let mut meshlets = Meshlets::default();
    for lod in &mesh.lods.levels {
        let start = lod.start as usize;
        let triangles = mesh.indices[start..start + lod.count as usize]
            .as_chunks::<3>()
            .0;
        let first = meshlets.meshlets.len() as u32;
        let mut rest = triangles;
        while !rest.is_empty() {
            let mut vertices: Vec<u32> = Vec::new();
            let mut taken = 0;
            for corners in rest {
                let new = corners.iter().filter(|c| !vertices.contains(c)).count();
                let full = vertices.len() + new > MAX_MESHLET_VERTICES as usize;
                if full || taken == MAX_MESHLET_TRIANGLES as usize {
                    break;
                }
                for &corner in corners {
                    if !vertices.contains(&corner) {
                        vertices.push(corner);
                    }
                }
                taken += 1;
            }
            let (cut, after) = rest.split_at(taken);
            rest = after;
            let at = |vertex: u32| positions[vertex as usize];
            let (low, high) = (vertices.iter())
                .fold((Vec3::INFINITY, Vec3::NEG_INFINITY), |(low, high), &v| {
                    (low.min(at(v)), high.max(at(v)))
                });
            let center = (low + high) / 2.0;
            let radius = vertices
                .iter()
                .map(|&v| at(v).distance(center))
                .fold(0.0, f32::max);
            let normals: Vec<Vec3> = (cut.iter())
                .map(|&[a, b, c]| (at(b) - at(a)).cross(at(c) - at(a)).normalize())
                .collect();
            let axis = normals.iter().sum::<Vec3>().normalize_or_zero();
            let least = normals.iter().map(|n| n.dot(axis)).fold(1.0, f32::min);
            let cone = if least <= 0.1 {
                [0, 0, 0, 127]
            } else {
                let cutoff = (1.0 - least * least).sqrt() + 0.03;
                let [x, y, z] = (axis * 127.0).round().to_array().map(|c| c as i8);
                [x, y, z, (cutoff * 127.0).ceil().min(127.0) as i8]
            };
            let place = |vertex: u32| vertices.iter().position(|&v| v == vertex).unwrap() as u8;
            meshlets.meshlets.push(Meshlet {
                vertices: meshlets.vertices.len() as u32,
                vertex_count: vertices.len() as u32,
                triangles: meshlets.triangles.len() as u32,
                triangle_count: cut.len() as u32,
                center,
                radius,
                cone,
            });
            meshlets.vertices.extend_from_slice(&vertices);
            meshlets
                .triangles
                .extend(cut.iter().flatten().map(|&corner| place(corner)));
            // Each meshlet's triangles from a word, as the cooker's are.
            let padded = meshlets.triangles.len().next_multiple_of(4);
            meshlets.triangles.resize(padded, 0);
        }
        meshlets
            .levels
            .push([first, meshlets.meshlets.len() as u32 - first]);
    }
    mesh.meshlets = meshlets;
}

/// Meshlets of two-level spheres draw as by indices, through mesh or vertex shaders.
///
/// The spheres are opaque and masked, mirrored, stretched (which their cones don't turn with) and
/// partly outside. Each channel is within 1 of drawing by indices, with fewer triangles counted.
/// The frames match their reference, via the visibility buffer too. Lavapipe's mesh shaders round
/// a few pixels otherwise, where the normal's change widens roughness.
fn meshlets_draw_as_their_indices_do(mesh_shaders: bool) {
    const WIDTH: u32 = 200;
    const HEIGHT: u32 = 128;
    let render = |meshlets: bool, visibility_buffer: bool| {
        let settings = Settings {
            mesh_shaders: Some(mesh_shaders),
            visibility_buffer,
            ..settings(None)
        };
        let mut renderer = Renderer::headless_on(&harness::instance(), &settings, WIDTH, HEIGHT)
            .expect("a renderer");
        let mut stores = Stores::default();
        let floor = model_square(&mut stores.meshes);
        // Its finest level, then every other ring and segment of it.
        let (vertices, mut indices) = sphere_of(1.0, 24, 48);
        let finest = indices.len() as u32;
        let across = 49;
        for ring in (0..24).step_by(2) {
            for segment in (0..48).step_by(2) {
                let at = ring * across + segment;
                let (below, next) = (at + 2 * across, at + 2);
                indices.extend_from_slice(&[at, below, next, next, below, below + 2]);
            }
        }
        let coarse = indices.len() as u32 - finest;
        let levels = vec![
            Lod {
                start: 0,
                count: finest,
                error: 0.0,
            },
            Lod {
                start: finest,
                count: coarse,
                error: 0.03,
            },
        ];
        let mut ball = ModelMesh::pack("ball", &vertices, indices, levels).expect("a mesh");
        if meshlets {
            cut_meshlets(&mut ball);
        }
        let ball = stores.meshes.add_model("ball", &ball).expect("a mesh");
        let add = |stores: &mut Stores, mesh, material: Material| {
            let material = stores.materials.add(&material);
            MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders)
        };
        let gray = Material {
            base_color: Vec4::new(0.7, 0.7, 0.7, 1.0),
            workflow: metallic(0.0, 0.8),
            ..Material::default()
        };
        let blue = Material {
            base_color: Vec4::new(0.2, 0.4, 0.9, 1.0),
            workflow: metallic(0.0, 0.3),
            ..gray
        };
        let masked = Material {
            base_color: Vec4::new(0.9, 0.4, 0.1, 1.0),
            alpha: AlphaMode::Mask { cutoff: 0.5 },
            ..blue
        };
        let floor = add(&mut stores, floor, gray);
        let opaque = add(&mut stores, ball, blue);
        let masked = add(&mut stores, ball, masked);
        let mut draws = Draws::default();
        draws.push_draw(facing_up(40.0, Vec3::ZERO), &floor, 1);
        let placed = [
            (Vec3::ONE, Vec3::new(0.0, 1.0, 0.0), &opaque),
            (Vec3::ONE, Vec3::new(2.4, 1.0, -1.0), &masked),
            (
                Vec3::new(-1.0, 1.0, 1.0),
                Vec3::new(-2.2, 1.0, 1.0),
                &opaque,
            ),
            (Vec3::new(1.0, 0.5, 1.0), Vec3::new(3.0, 0.5, 2.0), &masked),
            (Vec3::ONE, Vec3::new(-6.0, 1.0, -1.0), &opaque),
            (Vec3::ONE, Vec3::new(-3.0, 1.0, -14.0), &masked),
        ];
        for (i, &(scale, at, draw)) in placed.iter().enumerate() {
            let transform = Mat4::from_scale_rotation_translation(scale, Quat::IDENTITY, at);
            draws.push_draw(transform, draw, 2 + i as u64);
        }
        stores.lights = vec![RenderLight {
            color: Vec3::splat(4.0),
            ..sun(Vec3::new(0.9, -0.8, 0.7), Some(30.0))
        }];
        let viewpoint = Viewpoint {
            position: DVec3::new(0.0, 3.0, 7.0),
            rotation: Quat::from_rotation_x(-0.35),
            projection: Projection::Perspective {
                fov: PI / 4.0,
                near: 0.1,
            },
        };
        let viewport = filling([WIDTH, HEIGHT]);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        // Past the frame the mesh became drawable in. That frame drew it by its indices, with no
        // room planned for its meshlets.
        render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &draws));
        let counts = drawn_again(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        (counts, pixels)
    };
    let (by_indices, indexed) = render(false, false);
    let (by_meshlets, cut) = render(true, false);
    for at in (0..HEIGHT).flat_map(|y| (0..WIDTH).map(move |x| [x, y])) {
        let (got, was) = (pixel_at(&cut, WIDTH, at), pixel_at(&indexed, WIDTH, at));
        assert!(
            close(got, was),
            "meshlets draw {at:?} as {got:?}, indices as {was:?}"
        );
    }
    assert_eq!(
        (by_meshlets.draws, by_meshlets.instances),
        (by_indices.draws, by_indices.instances),
        "the same instances at the same levels"
    );
    assert!(
        by_meshlets.triangles > 0 && by_meshlets.triangles < by_indices.triangles,
        "{by_meshlets:?} against {by_indices:?}"
    );
    compare("meshlets", WIDTH, HEIGHT, &cut);
    let (seen_counts, seen) = render(true, true);
    assert_eq!(seen_counts, by_meshlets, "the same draws");
    compare("meshlets", WIDTH, HEIGHT, &seen);
}

/// Shadowed models against their reference.
///
/// A sphere, a post and a plate masked to its left half are shadowed toward the view. A dim
/// unshadowed front light shows the shade. The sphere shades its own far side.
fn shadowed_models_match_their_reference() {
    const WIDTH: u32 = 240;
    const HEIGHT: u32 = 160;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let square = model_square(&mut stores.meshes);
    let half = half_square(&mut stores.meshes);
    let sphere = sphere(&mut stores.meshes, 0.6, 24, 48);
    let add = |stores: &mut Stores, mesh, material: Material| {
        let material = stores.materials.add(&material);
        MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders)
    };
    let gray = Material {
        base_color: Vec4::new(0.7, 0.7, 0.7, 1.0),
        workflow: metallic(0.0, 0.8),
        ..Material::default()
    };
    let orange = Material {
        base_color: Vec4::new(0.9, 0.4, 0.1, 1.0),
        workflow: metallic(0.0, 0.5),
        ..gray
    };
    let blue = Material {
        base_color: Vec4::new(0.2, 0.4, 0.9, 1.0),
        workflow: metallic(0.0, 0.3),
        ..gray
    };
    let cut = Material {
        alpha: AlphaMode::Mask { cutoff: 0.5 },
        double_sided: true,
        ..orange
    };
    let floor = add(&mut stores, square, gray);
    let ball = add(&mut stores, sphere, blue);
    let post = add(&mut stores, square, orange);
    let plate = add(&mut stores, half, cut);
    let mut draws = Draws::default();
    draws.push_draw(facing_up(20.0, Vec3::ZERO), &floor, 0);
    draws.push_draw(Mat4::from_translation(Vec3::new(0.1, 0.6, 0.2)), &ball, 0);
    // A post 0.4 across and 1.6 tall, of four squares facing out.
    for turn in 0..4 {
        let rotation = Quat::from_rotation_y(turn as f32 * FRAC_PI_2);
        let out = rotation * Vec3::new(0.0, 0.0, 0.2);
        let face = Mat4::from_scale_rotation_translation(
            Vec3::new(0.4, 1.6, 1.0),
            rotation,
            Vec3::new(1.5, 0.8, -1.0) + out,
        );
        draws.push_draw(face, &post, 0);
    }
    let upright = Mat4::from_scale_rotation_translation(
        Vec3::new(1.2, 1.0, 1.0),
        Quat::from_rotation_y(0.3),
        Vec3::new(-1.5, 0.5, -0.9),
    );
    draws.push_draw(upright, &plate, 0);
    // The dim front light, then the shadowing one.
    stores.lights = vec![
        RenderLight {
            color: Vec3::splat(0.6),
            ..sun(Vec3::new(-0.3, -0.6, -1.0), None)
        },
        RenderLight {
            color: Vec3::splat(4.0),
            ..sun(Vec3::new(0.9, -0.8, 0.7), Some(20.0))
        },
    ];
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 2.6, 4.2),
        rotation: Quat::from_rotation_x(-0.5),
        projection: Projection::Perspective {
            fov: PI / 4.0,
            near: 0.1,
        },
    };
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let data = RenderData {
        tonemapper: Tonemapper::PbrNeutral,
        ..stores.data(viewport, viewpoint, &draws)
    };
    render_without_ui(&mut renderer, data);
    check(renderer, "shadowed_models", WIDTH, HEIGHT);
}

/// The antialiasing tests' light, from the upper left, in front.
fn front_light() -> RenderLight {
    RenderLight {
        kind: RenderLightKind::Directional,
        position: Vec3::ZERO,
        direction: Vec3::new(1.0, -1.0, -1.0).normalize(),
        color: Vec3::splat(4.0),
        range: None,
        shadow_distance: None,
    }
}

/// The antialiasing tests' viewpoint, `moved` from 4 in front of the origin, a quarter turn
/// across: about 19 pixels a unit there at 64 a side.
fn seeing_from(moved: Vec3) -> Viewpoint {
    Viewpoint {
        position: DVec3::new(0.0, 0.0, 4.0) + moved.as_dvec3(),
        projection: Projection::Perspective {
            fov: PI / 4.0,
            near: 0.5,
        },
        ..Viewpoint::default()
    }
}

/// The linear light of an sRGB-encoded channel, as a frame reads back.
fn decoded(channel: u8) -> f32 {
    let encoded = f32::from(channel) / 255.0;
    if encoded <= 0.040_45 {
        encoded / 12.92
    } else {
        math::libm::powf((encoded + 0.055) / 1.055, 2.4)
    }
}

/// The mean linear-light difference over every channel of frames `a` and `b`.
fn linear_distance(a: &[u8], b: &[u8]) -> f32 {
    assert_eq!(a.len(), b.len(), "frames of a size");
    let sum: f32 = (a.iter().zip(b))
        .map(|(&a, &b)| (decoded(a) - decoded(b)).abs())
        .sum();
    sum / a.len() as f32
}

/// `pixels`, `size` a side, averaged down `by` each way in linear light, as that many samples a
/// pixel show it.
fn averaged_down(pixels: &[u8], size: u32, by: u32) -> Vec<u8> {
    let small = size / by;
    let mut averaged = Vec::with_capacity((small * small * 4) as usize);
    for y in 0..small {
        for x in 0..small {
            for channel in 0..4 {
                let mut sum = 0.0;
                for dy in 0..by {
                    for dx in 0..by {
                        let at = ((y * by + dy) * size + x * by + dx) * 4 + channel;
                        sum += decoded(pixels[at as usize]);
                    }
                }
                averaged.push(encoded(sum / (by * by) as f32));
            }
        }
    }
    averaged
}

/// The side of the view [`edges_seen`] draws, at its own size.
const EDGES_SIZE: u32 = 64;

/// `frames` frames of a lit sphere and a turned square, [`EDGES_SIZE`] times `scale` a side.
///
/// Their edges are at every angle, under a canvas square 12 pixels a side, 8 from the bottom left
/// at scale 1.
fn edges_seen(scale: u32, antialiasing: Antialiasing, frames: usize) -> Vec<Vec<u8>> {
    edges_seen_at(scale, 1.0, antialiasing, frames)
}

/// [`edges_seen`], rendered at `render_scale`.
fn edges_seen_at(
    scale: u32,
    render_scale: f32,
    antialiasing: Antialiasing,
    frames: usize,
) -> Vec<Vec<u8>> {
    let size = EDGES_SIZE * scale;
    let mut renderer = renderer(size, size);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let sphere = sphere(&mut stores.meshes, 0.6, 24, 48);
    let material = stores.materials.add(&Material {
        base_color: Vec4::new(0.9, 0.45, 0.2, 1.0),
        workflow: metallic(0.0, 0.5),
        ..Material::default()
    });
    let ball = MeshDraw::with_material(sphere, material, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    let turned = Mat4::from_scale_rotation_translation(
        Vec3::splat(1.3),
        Quat::from_rotation_z(0.35),
        Vec3::new(-0.5, 0.35, 0.0),
    );
    draws.push(square, flat, turned, Vec4::new(0.85, 0.85, 0.95, 1.0));
    draws.push_draw(Mat4::from_translation(Vec3::new(0.45, -0.3, 0.6)), &ball, 0);
    let mut canvas = Draws::default();
    let placed = Mat4::from_scale(Vec3::new(scale as f32, scale as f32, 1.0))
        * Mat4::from_translation(Vec3::new(14.0, 14.0, 0.0))
        * Mat4::from_scale(Vec3::new(12.0, 12.0, 1.0));
    let green = Sprite {
        color: Vec4::new(0.1, 0.8, 0.2, 1.0),
        ..Sprite::default()
    };
    canvas.push_sprite(placed, green);
    stores.lights = vec![front_light()];
    let (viewport, viewpoint) = (filling([size, size]), seeing_from(Vec3::ZERO));
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut drawn = Vec::new();
    for _ in 0..frames {
        let data = RenderData {
            antialiasing,
            render_scale,
            canvas: &canvas,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        drawn.push(frame_pixels(&mut renderer));
    }
    shut_down(renderer);
    drawn
}

/// [`edges_seen`] by TAA against its reference of frames 1, 2, 4 and 16.
///
/// By the 16th frame, the view is nearer the 4-times view averaged down than the unaliased view.
/// The canvas is unaliased.
fn antialiasing_smooths_edges_frame_by_frame() {
    const SIZE: u32 = EDGES_SIZE;
    const LARGER: u32 = 4;
    const SHOWN: [usize; 4] = [1, 2, 4, 16];
    let antialiased = edges_seen(1, Antialiasing::Taa, 16);
    let shown = SHOWN.map(|frame| antialiased[frame - 1].as_slice());
    compare(
        "antialiased",
        SIZE * SHOWN.len() as u32,
        SIZE,
        &side_by_side_of(&shown, SIZE, SIZE),
    );
    let aliased = edges_seen(1, Antialiasing::None, 1).remove(0);
    let larger = edges_seen(LARGER, Antialiasing::None, 1).remove(0);
    let truth = averaged_down(&larger, SIZE * LARGER, LARGER);
    let last = &antialiased[15];
    let (resolved, drawn) = (
        linear_distance(last, &truth),
        linear_distance(&aliased, &truth),
    );
    assert!(
        resolved < 0.6 * drawn,
        "the 16th frame is {resolved} from the view averaged down, and the view without \
         antialiasing {drawn}"
    );
    let canvas = |frame: &[u8]| region(frame, SIZE, [8, SIZE - 20], [12, 12]);
    assert!(
        canvas(last) == canvas(&aliased),
        "the canvas shows as it does without antialiasing"
    );
}

/// What the antialiasing tests move.
#[derive(Clone, Copy, Debug)]
enum Moved {
    /// A sphere of the model shader drawn by its indices.
    Indices,
    /// The sphere cut into meshlets, drawn into the visibility buffer and shaded from it.
    Meshlets,
    /// A square of a game's shader that returns its motion, `moving.slang`.
    Game,
}

impl Moved {
    /// Its draw, added to `stores`, and shape: a sphere, or a square 1.3 across turned so its edges
    /// cross the pixels aslant.
    fn draw(self, stores: &mut Stores) -> (MeshDraw, Mat4) {
        let draw = match self {
            Self::Indices | Self::Meshlets => {
                let (vertices, indices) = sphere_of(0.8, 24, 48);
                let packed = ModelMesh::pack("sphere", &vertices, indices, Vec::new());
                let mut packed = packed.expect("a mesh");
                if matches!(self, Self::Meshlets) {
                    cut_meshlets(&mut packed);
                }
                let mesh = stores.meshes.add_model("sphere", &packed).expect("a mesh");
                let material = stores.materials.add(&Material {
                    base_color: Vec4::new(0.9, 0.45, 0.2, 1.0),
                    workflow: metallic(0.0, 0.5),
                    ..Material::default()
                });
                MeshDraw::with_material(mesh, material, &stores.materials, &mut stores.shaders)
            }
            Self::Game => {
                let moving = (stores.shaders)
                    .add::<[f32; 3], Vec4>("moving", &shader("moving.slang"), Blend::Opaque)
                    .expect("a shader");
                let square = square(&mut stores.meshes);
                MeshDraw::new(square, moving, Vec4::new(0.85, 0.85, 0.95, 1.0))
            }
        };
        let shape = match self {
            Self::Indices | Self::Meshlets => Mat4::IDENTITY,
            Self::Game => Mat4::from_scale_rotation_translation(
                Vec3::splat(1.3),
                Quat::from_rotation_z(0.35),
                Vec3::ZERO,
            ),
        };
        (draw, shape)
    }
}

/// A scene instance moving with the camera resolves as though both stood still.
///
/// It is within 0.0015 of the still view on average. Taken as still in the world, it's 0.004 off.
/// This holds for each [`Moved`].
fn antialiasing_follows_what_moves() {
    const SIZE: u32 = 64;
    const FRAMES: u32 = 20;
    let step = Vec3::new(0.21, 0.13, -0.05);
    let render = |moved: Moved, moving: bool| {
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores::default();
        let (draw, shape) = moved.draw(&mut stores);
        stores.lights = vec![front_light()];
        // The frame's camera and instance, from their start; still ones where the moving ones end.
        let at = |frame: u32| step * if moving { frame } else { FRAMES - 1 } as f32;
        let placed = |frame| Mat4::from_translation(at(frame)) * shape;
        let mut draws = Draws::default();
        draws.draw_scene();
        let viewport = filling([SIZE, SIZE]);
        stores.scene.set(0, placed(0), &draw, 1);
        settle(
            &mut renderer,
            &mut stores,
            viewport,
            seeing_from(at(0)),
            &draws,
        );
        for frame in 0..FRAMES {
            stores.scene.set(0, placed(frame), &draw, 1);
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                ..stores.data(viewport, seeing_from(at(frame)), &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        pixels
    };
    for moved in [Moved::Indices, Moved::Meshlets, Moved::Game] {
        let (moving, still) = (render(moved, true), render(moved, false));
        let apart = linear_distance(&moving, &still);
        assert!(
            apart < 0.0015,
            "{moved:?}: the view moving is {apart} from the view standing still"
        );
    }
}

/// A scene 1,000 km out draws each frame as at the world's origin, within rounding.
///
/// It is drawn from a near origin with fog, ambient occlusion, TAA, motion blur and particles. The
/// view and a sphere move. This holds through the origin's move halfway.
fn a_far_scene_draws_as_at_the_origin_through_its_origins_move() {
    const SIZE: u32 = 96;
    const FRAMES: u32 = 12;
    const MOVED_AT: u32 = 6;
    let fire = Emission {
        shape: EmitterShape::Sphere { radius: 0.15 },
        speed: [0.1, 0.4],
        lifetime: [0.5, 0.9],
        spin: [0.0; 2],
        acceleration: Vec3::new(0.0, 3.0, 0.0),
        drag: 1.5,
        size: [0.25, 0.1],
        color: [
            Vec4::new(4.0, 1.6, 0.4, 0.8),
            Vec4::new(1.5, 0.2, 0.05, 0.0),
        ],
        texture: None,
        cells: [1, 1],
        additive: true,
        stretch: 0.0,
        softness: 0.0,
    };
    // Each frame's pixels of the scene at `far`, drawn from `origins[0]` until `MOVED_AT`, then
    // `origins[1]`.
    let render = |far: DVec3, origins: [DVec3; 2]| {
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores::default();
        let (ball, _) = Moved::Indices.draw(&mut stores);
        let plate = model_square(&mut stores.meshes);
        let white = stores.materials.add(&Material {
            workflow: metallic(0.0, 1.0),
            ..Material::default()
        });
        let floor = MeshDraw::with_material(plate, white, &stores.materials, &mut stores.shaders);
        let flat = flat_shader(&mut stores.shaders);
        let square = square(&mut stores.meshes);
        stores.lights = vec![front_light()];
        // A uniform sky, whose light ambient occlusion darkens.
        let sky = sky_texture(&mut stores.textures, [8, 4], |_, _| [1.0; 3]);
        stores.sky = Some(SkyImage {
            texture: sky,
            luminance: 0.6,
            rotation: 0.0,
        });
        stores.ambient_occlusion = Some(AmbientOcclusion::default());
        let viewport = filling([SIZE, SIZE]);
        let origin = |frame: u32| origins[usize::from(frame >= MOVED_AT)];
        // Where `at`, from the scene's own origin, is from the frame's.
        let from_origin = |frame: u32, at: Vec3| (far + at.as_dvec3() - origin(frame)).as_vec3();
        let viewpoint = |frame: u32| Viewpoint {
            position: far
                + DVec3::new(0.0, 1.0, 4.0)
                + DVec3::new(0.03, 0.01, -0.02) * f64::from(frame),
            rotation: Quat::from_rotation_x(-0.2),
            projection: Projection::Perspective {
                fov: FRAC_PI_4,
                near: 0.5,
            },
        };
        let fog = Fog {
            density: 0.08,
            falloff: 0.5,
            height: (far.y + 0.5) as f32,
            luminance: 0.3,
            ..Fog::default()
        };
        let fire_at = |frame| Mat4::from_translation(from_origin(frame, Vec3::new(-0.9, 0.2, 0.0)));
        // The scene, and a wall of pushed stripes behind. Only the camera's motion blurs the wall.
        let stripes = |frame: u32| {
            let mut draws = Draws::default();
            draws.draw_scene();
            for stripe in -12..12 {
                let at = from_origin(frame, Vec3::new(0.1 + 0.2 * stripe as f32, 1.5, -1.5));
                let at = Mat4::from_scale_rotation_translation(
                    Vec3::new(0.2, 3.0, 1.0),
                    Quat::IDENTITY,
                    at,
                );
                let shade = if stripe % 2 == 0 { 0.5 } else { 0.05 };
                draws.push(square, flat, at, Vec4::new(shade, shade, shade * 1.2, 1.0));
            }
            draws
        };
        let draws = |frame: u32| {
            let mut draws = stripes(frame);
            let at = fire_at(frame);
            let births = Births {
                first: u64::from(frame) * 4,
                count: 4,
                time: f64::from(frame) - 0.75,
                every: 0.25,
                from: at,
                to: at,
                along: 0.25,
                step: 0.25,
            };
            draws.push_particles(Particles {
                id: 1,
                fresh: false,
                most: 64,
                now: f64::from(frame),
                tick: 1.0 / 64.0,
                births,
                bursts: Bursts::none(at),
                emission: fire,
            });
            draws
        };
        let mut drawn = Vec::new();
        for frame in 0..FRAMES {
            let ball_at = Vec3::new(0.2 + 0.02 * frame as f32, 0.4, 0.0);
            stores.scene.set(
                0,
                Mat4::from_translation(from_origin(frame, ball_at)),
                &ball,
                1,
            );
            // The floor, still, set as it comes and again as the origin moves.
            if frame == 0 || frame == MOVED_AT {
                let at = facing_up(6.0, from_origin(frame, Vec3::ZERO));
                stores.scene.set(1, at, &floor, 2);
            }
            if frame == 0 {
                // Frames until the meshes are drawable. The count differs between renders, so
                // they keep nothing for the next frame, and the frames compared follow from none.
                let settling = stripes(0);
                let settled = (0..200).any(|_| {
                    let data = RenderData {
                        origin: origin(0),
                        ambient_occlusion: None,
                        ..stores.data(viewport, viewpoint(0), &settling)
                    };
                    render_without_ui(&mut renderer, data);
                    renderer.streaming().is_empty()
                });
                assert!(settled, "still streaming after 200 frames");
            }
            let draws = draws(frame);
            let data = RenderData {
                antialiasing: Antialiasing::Taa,
                motion_blur: Some(MotionBlur { shutter: 0.5 }),
                fog: Some(fog),
                origin: origin(frame),
                ..stores.data(viewport, viewpoint(frame), &draws)
            };
            render_without_ui(&mut renderer, data);
            drawn.push(frame_pixels(&mut renderer));
        }
        shut_down(renderer);
        drawn
    };
    let at_the_origin = render(DVec3::ZERO, [DVec3::ZERO; 2]);
    let far = DVec3::new(1.0e6 + 0.3, 1024.0, -1.0e6 - 0.7);
    let first = DVec3::new(1_000_448.0, 1024.0, -1_000_448.0);
    let moved = first + DVec3::new(1024.0, 0.0, 0.0);
    let far_out = render(far, [first, moved]);
    // Within the rounding of points 1,500 or so from their origin: 0.0005 apart on average, and a
    // few pixels. Leaving one kept state as it was puts the move's frame 0.0038 apart (motion),
    // 0.015 (TAA's history), 0.02 (motion blur's) or 26 pixels (particles).
    for (frame, (near, far)) in at_the_origin.iter().zip(&far_out).enumerate() {
        let apart = linear_distance(near, far);
        let off = (near.chunks(4).zip(far.chunks(4)))
            .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 32))
            .count();
        assert!(
            apart < 0.001 && off <= 12,
            "frame {frame}: {apart} apart, {off} pixels off by more than 32"
        );
    }
}

/// A plate crossing a still view, antialiased, against its reference.
///
/// It leaves no trail 2 pixels from it. No pixel is outside the range of the clear color and the
/// plate, as a filter's undershoot would be.
fn antialiasing_leaves_no_trail() {
    leaves_no_trail(1.0, "antialiased_motion");
}

/// [`antialiasing_leaves_no_trail`]'s plate, drawn at half the view's size and upscaled by TAA,
/// against its reference: no trail 2 pixels from it, and no undershoot.
fn antialiasing_upscaling_leaves_no_trail() {
    leaves_no_trail(0.5, "antialiased_upscaled_motion");
}

/// [`antialiasing_leaves_no_trail`]'s test, TAA drawing at `render_scale`, against reference
/// `reference`. Where the plate is comes from views drawn at their own size.
fn leaves_no_trail(render_scale: f32, reference: &str) {
    const SIZE: u32 = 64;
    const FRAMES: usize = 16;
    const SHOWN: [usize; 4] = [4, 8, 12, 16];
    let render = |antialiasing: Antialiasing, frames: std::ops::Range<usize>| {
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores::default();
        let plate = model_square(&mut stores.meshes);
        let material = stores.materials.add(&Material {
            base_color: Vec4::new(0.95, 0.9, 0.6, 1.0),
            workflow: metallic(0.0, 0.7),
            ..Material::default()
        });
        // No lights, so it's one color wherever it is.
        let draw = MeshDraw::with_material(plate, material, &stores.materials, &mut stores.shaders);
        let placed = |frame: usize| {
            let at = Vec3::new(-1.6 + 0.15 * frame as f32, 0.1, 0.0);
            Mat4::from_scale_rotation_translation(Vec3::ONE, Quat::from_rotation_z(0.2), at)
        };
        let mut draws = Draws::default();
        draws.draw_scene();
        let (viewport, viewpoint) = (filling([SIZE, SIZE]), seeing_from(Vec3::ZERO));
        stores.scene.set(0, placed(frames.start), &draw, 1);
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let mut drawn = Vec::new();
        for frame in frames {
            stores.scene.set(0, placed(frame), &draw, 1);
            let antialiased = antialiasing == Antialiasing::Taa;
            let data = RenderData {
                antialiasing,
                render_scale: if antialiased { render_scale } else { 1.0 },
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
            drawn.push(frame_pixels(&mut renderer));
        }
        shut_down(renderer);
        drawn
    };
    let antialiased = render(Antialiasing::Taa, 1..FRAMES + 1);
    let shown = SHOWN.map(|frame| antialiased[frame - 1].as_slice());
    compare(
        reference,
        SIZE * SHOWN.len() as u32,
        SIZE,
        &side_by_side_of(&shown, SIZE, SIZE),
    );
    // Where the plate is in the last frame, and was in the fourth, unaliased.
    let now = render(Antialiasing::None, FRAMES..FRAMES + 1).remove(0);
    let then = render(Antialiasing::None, 4..5).remove(0);
    let last = &antialiased[FRAMES - 1];
    let clear = |frame: &[u8], [x, y]: [i32; 2]| {
        let inside = (0..SIZE as i32).contains(&x) && (0..SIZE as i32).contains(&y);
        !inside || close(pixel_at(frame, SIZE, [x as u32, y as u32]), CLEARED)
    };
    let (mut left, mut trailing) = (0, Vec::new());
    for y in 0..SIZE as i32 {
        for x in 0..SIZE as i32 {
            // Two or more from where the plate is now.
            let away = (-2..=2).all(|dy| (-2..=2).all(|dx| clear(&now, [x + dx, y + dy])));
            if !away || clear(&then, [x, y]) {
                continue;
            }
            left += 1;
            if !clear(last, [x, y]) {
                trailing.push([x, y]);
            }
        }
    }
    assert!(left > 100, "the plate left {left} pixels");
    assert!(
        trailing.is_empty(),
        "at {render_scale}, the plate trails at {trailing:?}"
    );
    // Each channel's least and most of the plate's color, well inside it, and the clear color.
    let inside = (0..SIZE * SIZE)
        .map(|i| [i % SIZE, i / SIZE])
        .find(|&[x, y]| {
            let at = |dx: i32, dy: i32| [x as i32 + dx, y as i32 + dy];
            (-3..=3).all(|dy| (-3..=3).all(|dx| !clear(&now, at(dx, dy))))
        });
    let plate = pixel_at(
        &now,
        SIZE,
        inside.expect("the plate shows, 7 pixels across"),
    );
    let bounds: [(u8, u8); 4] =
        std::array::from_fn(|c| (plate[c].min(CLEARED[c]), plate[c].max(CLEARED[c])));
    for (i, frame) in antialiased.iter().enumerate() {
        let outside = (frame.as_chunks::<4>().0.iter()).position(|pixel| {
            (pixel.iter().zip(bounds)).any(|(&v, (least, most))| {
                v < least.saturating_sub(2) || v > most.saturating_add(2)
            })
        });
        assert!(
            outside.is_none(),
            "at {render_scale}, frame {}'s pixel {outside:?} is outside the clear color's and the \
             plate's {bounds:?}",
            i + 1
        );
    }
}

/// The antialiasing tests' backdrop: unlit 0.8 in linear light behind the origin, filling the view,
/// drawn by `flat`, `flat_color.slang`.
fn bright_plate(draws: &mut Draws, square: Mesh<[f32; 3]>, flat: Shader<[f32; 3], Vec4>) {
    let behind =
        Mat4::from_translation(Vec3::new(0.0, 0.0, -0.5)) * Mat4::from_scale(Vec3::splat(4.0));
    draws.push(square, flat, behind, Vec4::new(0.8, 0.8, 0.8, 1.0));
}

/// [`bright_plate`], sRGB-encoded, as a frame reads back.
const PLATE: [u8; 4] = [231, 231, 231, 255];

/// Sub-pixel detail from [`seeing_from`], added to `stores`: dark bars aslant across
/// [`bright_plate`].
///
/// The bars are a third of a pixel wide. Each of the 8 offsets draws them over pixels the others
/// don't.
fn thin_bars(stores: &mut Stores) -> Draws {
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let mut draws = Draws::default();
    bright_plate(&mut draws, square, flat);
    // About 19 pixels a unit at the origin.
    for i in 0..5 {
        let bar = Mat4::from_scale_rotation_translation(
            Vec3::new(0.016, 2.6, 1.0),
            Quat::from_rotation_z(0.15 + 0.3 * i as f32),
            Vec3::new(-1.0 + 0.5 * i as f32, 0.0, 0.0),
        );
        draws.push(square, flat, bar, Vec4::new(0.01, 0.01, 0.01, 1.0));
    }
    draws
}

/// [`thin_bars`] still, antialiased: settled, no channel moves more than 2 levels over 16 frames.
///
/// Clipping to the pixels round each pixel moved 24. Those pixels hold the bars only at some
/// offsets.
fn antialiasing_steadies_what_is_thinner_than_a_pixel() {
    steadies_what_is_thinner_than_a_pixel(1.0);
}

/// [`thin_bars`] still, drawn at half the view's size and upscaled by TAA: settled, no channel
/// moves more than 2 levels over 16 frames. The bars are a sixth of a drawn pixel wide.
fn antialiasing_upscaling_steadies_what_is_thinner_than_a_pixel() {
    steadies_what_is_thinner_than_a_pixel(0.5);
}

/// [`antialiasing_steadies_what_is_thinner_than_a_pixel`]'s test, drawn at `render_scale`.
fn steadies_what_is_thinner_than_a_pixel(render_scale: f32) {
    const SIZE: u32 = 64;
    const SETTLE: usize = 160;
    const FRAMES: usize = 16;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let draws = thin_bars(&mut stores);
    let (viewport, viewpoint) = (filling([SIZE, SIZE]), seeing_from(Vec3::ZERO));
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut drawn = Vec::new();
    for frame in 0..SETTLE + FRAMES {
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            render_scale,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        if frame >= SETTLE {
            drawn.push(frame_pixels(&mut renderer));
        }
    }
    shut_down(renderer);
    // Each channel's range over the frames, and where it's widest.
    let (mut worst, mut at, mut moving) = (0, 0, 0);
    for channel in (0..(SIZE * SIZE * 4) as usize).filter(|channel| channel % 4 != 3) {
        let values = drawn.iter().map(|frame| frame[channel]);
        let range = values.clone().max().unwrap_or(0) - values.min().unwrap_or(0);
        if range > 2 {
            moving += 1;
        }
        if range > worst {
            (worst, at) = (range, channel / 4);
        }
    }
    let at = [at as u32 % SIZE, at as u32 / SIZE];
    assert!(
        worst <= 2,
        "at {render_scale}, a pixel at {at:?} moves {worst} levels over {FRAMES} still frames, and \
         {moving} channels more than 2"
    );
}

/// A cut's first frame under TAA resolves without the history of the view before it.
///
/// Eight frames see a sphere and a turned square from the left, then one from the right. Cut to,
/// the last frame matches one after a frame that didn't resolve, which takes no history, at the
/// same offset. Not cut to, it blends in the view from the left. Seen from a tool's viewport,
/// which cuts with every move, it keeps the history.
fn antialiasing_forgets_its_history_at_a_cut() {
    const SIZE: u32 = 64;
    const BEFORE: usize = 8;
    let (left, right) = (Vec3::new(-1.5, 0.3, 0.0), Vec3::new(1.5, -0.3, 0.0));
    // The last frame, cut to or not, after a frame without antialiasing or not, from the viewport
    // or not.
    let seen = |cut: bool, skipped: bool, from_viewport: bool| {
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores::default();
        let flat = flat_shader(&mut stores.shaders);
        let square = square(&mut stores.meshes);
        let sphere = sphere(&mut stores.meshes, 0.6, 24, 48);
        let material = stores.materials.add(&Material {
            base_color: Vec4::new(0.9, 0.45, 0.2, 1.0),
            workflow: metallic(0.0, 0.5),
            ..Material::default()
        });
        let ball =
            MeshDraw::with_material(sphere, material, &stores.materials, &mut stores.shaders);
        let mut draws = Draws::default();
        let turned = Mat4::from_scale_rotation_translation(
            Vec3::splat(1.3),
            Quat::from_rotation_z(0.35),
            Vec3::new(-0.5, 0.35, 0.0),
        );
        draws.push(square, flat, turned, Vec4::new(0.85, 0.85, 0.95, 1.0));
        draws.push_draw(Mat4::from_translation(Vec3::new(0.45, -0.3, 0.6)), &ball, 0);
        stores.lights = vec![front_light()];
        let viewport = filling([SIZE, SIZE]);
        settle(
            &mut renderer,
            &mut stores,
            viewport,
            seeing_from(left),
            &draws,
        );
        let mut frame = |renderer: &mut Renderer, from, antialiasing, cut| {
            let data = RenderData {
                antialiasing,
                cut,
                from_viewport,
                ..stores.data(viewport, seeing_from(from), &draws)
            };
            render_without_ui(renderer, data);
        };
        for _ in 0..BEFORE {
            frame(&mut renderer, left, Antialiasing::Taa, false);
        }
        if skipped {
            frame(&mut renderer, left, Antialiasing::None, false);
        }
        frame(&mut renderer, right, Antialiasing::Taa, cut);
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        pixels
    };
    let without_history = seen(false, true, false);
    assert!(
        seen(true, false, false) == without_history,
        "the cut's frame resolves against a history"
    );
    assert!(
        seen(false, false, false) != without_history,
        "the frame without a cut takes no history, so the test tests nothing"
    );
    assert!(
        seen(true, false, true) == seen(false, false, true),
        "the viewport's cut forgets the history"
    );
}

/// A view that stops antialiasing gives back TAA's six RGBA16F images, 48 bytes a pixel.
///
/// The images retire once the GPU is done with their frames, which VMA's count of the engine's
/// allocations shows. The process's usage may not fall, because VMA keeps the blocks.
fn a_view_that_stops_antialiasing_lets_its_history_go() {
    const SIZE: u32 = 512;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let mut draws = Draws::default();
    draws.push(
        square,
        flat,
        Mat4::IDENTITY,
        Vec4::new(0.85, 0.85, 0.95, 1.0),
    );
    stores.lights = vec![front_light()];
    let (viewport, viewpoint) = (filling([SIZE, SIZE]), seeing_from(Vec3::ZERO));
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut frames = |renderer: &mut Renderer, antialiasing, count| {
        for _ in 0..count {
            let data = RenderData {
                antialiasing,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(renderer, data);
        }
        frame_pixels(renderer);
        renderer.memory_budget().allocated
    };
    let antialiased = frames(&mut renderer, Antialiasing::Taa, 4);
    let after = frames(&mut renderer, Antialiasing::None, 4);
    let history = 6 * 8 * u64::from(SIZE * SIZE);
    assert!(
        antialiased.saturating_sub(after) >= history,
        "allocations went from {antialiased} to {after} bytes, not down by TAA's {history}"
    );
    shut_down(renderer);
}

/// [`thin_bars`] as the view pans and stops: each pixel settles on the offsets' mean gradually.
///
/// Under 1% of pixels land at once from 12 levels off to within 2. The clip's flicker lands 11 by
/// chance. Settling at once jumped 350.
fn antialiasing_settles_without_a_jump_once_the_view_stops() {
    const SIZE: u32 = 64;
    const MOVES: usize = 16;
    const STOPPED: usize = 160;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let draws = thin_bars(&mut stores);
    let viewport = filling([SIZE, SIZE]);
    // Half a pixel a frame at the bars, 4 from the camera, whose view is a quarter turn tall.
    let step = 0.5 * 2.0 * 4.0 * math::libm::tanf(PI / 8.0) / SIZE as f32;
    let at = |frame: usize| {
        let moved = frame.min(MOVES) as f32 - MOVES as f32 / 2.0;
        seeing_from(Vec3::new(step * moved, 0.0, 0.0))
    };
    settle(&mut renderer, &mut stores, viewport, at(0), &draws);
    let mut drawn = Vec::new();
    for frame in 0..=MOVES + STOPPED {
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            ..stores.data(viewport, at(frame), &draws)
        };
        render_without_ui(&mut renderer, data);
        drawn.push(frame_pixels(&mut renderer));
    }
    shut_down(renderer);
    let end = drawn.last().expect("frames");
    // How far each pixel of `frame` is from where it ends: its farthest channel's levels.
    let from_end = |frame: &[u8], at: usize| {
        (0..3)
            .map(|c| frame[at * 4 + c].abs_diff(end[at * 4 + c]))
            .max()
            .unwrap_or(0)
    };
    // How many pixels land in each frame after the view stopped.
    let landed: Vec<usize> = (drawn[MOVES..].windows(2))
        .map(|pair| {
            (0..(SIZE * SIZE) as usize)
                .filter(|&at| from_end(&pair[1], at) <= 2 && from_end(&pair[0], at) >= 12)
                .count()
        })
        .collect();
    let (after, most) = (landed.iter().enumerate())
        .max_by_key(|&(_, count)| *count)
        .map(|(after, count)| (after + 1, *count))
        .expect("frames");
    assert!(
        most <= (SIZE * SIZE / 100) as usize,
        "{most} pixels land at once within 2 levels of where they settle from 12 or more away, \
         {after} frames after the view stops: {landed:?}"
    );
}

/// Still dark squares, antialiased, show their insides as unaliased within a level.
///
/// The squares are a thousandth to a fiftieth in linear light, where an sRGB level spans the least
/// light. Keeping the offsets' draws in thousandths was off by 2.
fn antialiasing_keeps_still_dark_colors_as_drawn() {
    const SIZE: u32 = 64;
    const SETTLE: usize = 64;
    let render = |antialiasing: Antialiasing| {
        let mut renderer = renderer(SIZE, SIZE);
        let mut stores = Stores::default();
        let flat = flat_shader(&mut stores.shaders);
        let square = square(&mut stores.meshes);
        let mut draws = Draws::default();
        // A grid of 4 by 4 squares, each 0.7 across, about 13 pixels.
        for i in 0..16 {
            let at = Vec3::new(
                -1.2 + 0.8 * (i % 4) as f32,
                -1.2 + 0.8 * (i / 4) as f32,
                0.0,
            );
            let placed = Mat4::from_translation(at) * Mat4::from_scale(Vec3::splat(0.7));
            let linear = 0.001 + 0.019 * i as f32 / 15.0;
            draws.push(square, flat, placed, Vec4::new(linear, linear, linear, 1.0));
        }
        let (viewport, viewpoint) = (filling([SIZE, SIZE]), seeing_from(Vec3::ZERO));
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        for _ in 0..SETTLE {
            let data = RenderData {
                antialiasing,
                ..stores.data(viewport, viewpoint, &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        pixels
    };
    let (antialiased, drawn) = (render(Antialiasing::Taa), render(Antialiasing::None));
    let (mut inside, mut apart) = (0, Vec::new());
    for y in 2..SIZE - 2 {
        for x in 2..SIZE - 2 {
            let at = |dx: i32, dy: i32| [(x as i32 + dx) as u32, (y as i32 + dy) as u32];
            let center = pixel_at(&drawn, SIZE, [x, y]);
            let flat =
                (-2..=2).all(|dy| (-2..=2).all(|dx| pixel_at(&drawn, SIZE, at(dx, dy)) == center));
            if !flat || center == CLEARED {
                continue;
            }
            inside += 1;
            let shown = pixel_at(&antialiased, SIZE, [x, y]);
            if !close(shown, center) {
                apart.push(([x, y], shown, center));
            }
        }
    }
    assert!(
        inside > 1000,
        "{inside} pixels are 2 or more inside a square"
    );
    assert!(
        apart.is_empty(),
        "{} pixels inside a square show otherwise than without antialiasing, as {:?}",
        apart.len(),
        apart.first()
    );
}

/// A dark speck crossing a bright plate, antialiased, leaves no trail 3 pixels past its edge.
///
/// The camera is still, and the speck crosses at 0.25, 1 and 3 pixels a frame. It is drawn with its
/// motion (`moving.slang`) and without (`flat_color.slang`, as a shadow crossing what's still).
fn antialiasing_leaves_no_trail_behind_dark_specks() {
    const SIZE: u32 = 64;
    const STILL: usize = 48;
    // Pixels a unit at the speck's depth, 3.9 from the camera, whose view is a quarter turn tall.
    const PIXELS_A_UNIT: f32 = SIZE as f32 / (2.0 * 3.9 * 0.414_213_57);
    const HALF: f32 = 0.08;
    let dark = Vec4::new(0.01, 0.01, 0.01, 1.0);
    for speed in [0.25, 1.0, 3.0] {
        for returns_motion in [true, false] {
            let mut renderer = renderer(SIZE, SIZE);
            let mut stores = Stores::default();
            let flat = flat_shader(&mut stores.shaders);
            let moving = (stores.shaders)
                .add::<[f32; 3], Vec4>("moving", &shader("moving.slang"), Blend::Opaque)
                .expect("a shader");
            let square = square(&mut stores.meshes);
            let speck = MeshDraw::new(square, moving, dark);
            // The speck's middle in the world, in a frame of its crossing from 0.
            let moves = (40.0 / speed) as usize;
            let middle = |frame: usize| {
                let x = -1.2 + speed * frame as f32 / PIXELS_A_UNIT;
                Vec3::new(x, 0.1, 0.1)
            };
            let placed = |frame| {
                Mat4::from_translation(middle(frame)) * Mat4::from_scale(Vec3::splat(2.0 * HALF))
            };
            let drawing = |stores: &mut Stores, frame| {
                let mut draws = Draws::default();
                bright_plate(&mut draws, square, flat);
                if returns_motion {
                    stores.scene.set(0, placed(frame), &speck, 1);
                    draws.draw_scene();
                } else {
                    draws.push(square, flat, placed(frame), dark);
                }
                draws
            };
            let (viewport, viewpoint) = (filling([SIZE, SIZE]), seeing_from(Vec3::ZERO));
            let draws = drawing(&mut stores, 0);
            settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
            for (i, frame) in (0..STILL).map(|_| 0).chain(0..=moves).enumerate() {
                let draws = drawing(&mut stores, frame);
                let data = RenderData {
                    antialiasing: Antialiasing::Taa,
                    ..stores.data(viewport, viewpoint, &draws)
                };
                render_without_ui(&mut renderer, data);
                if i < STILL {
                    continue;
                }
                let pixels = frame_pixels(&mut renderer);
                let seen = middle(frame) * PIXELS_A_UNIT;
                let center = [SIZE as f32 / 2.0 + seen.x, SIZE as f32 / 2.0 - seen.y];
                let reach = HALF * PIXELS_A_UNIT + 3.0;
                let trailing: Vec<[u32; 2]> = (0..SIZE * SIZE)
                    .map(|i| [i % SIZE, i / SIZE])
                    .filter(|&[x, y]| {
                        let away = |at: u32, middle: f32| (at as f32 + 0.5 - middle).abs() > reach;
                        let far = away(x, center[0]) || away(y, center[1]);
                        far && !close(pixel_at(&pixels, SIZE, [x, y]), PLATE)
                    })
                    .collect();
                assert!(
                    trailing.is_empty(),
                    "at {speed} pixels a frame, {}, frame {frame} of its crossing: the speck at \
                     {center:?} trails at {trailing:?}, {:?} the first",
                    if returns_motion {
                        "returning its motion"
                    } else {
                        "without its motion"
                    },
                    trailing.first().map(|&at| pixel_at(&pixels, SIZE, at))
                );
            }
            shut_down(renderer);
        }
    }
}

/// Pixels a unit at the origin from [`seeing_from`], in a `size` view.
fn pixels_a_unit(size: u32) -> f32 {
    size as f32 / (2.0 * 4.0 * math::libm::tanf(PI / 8.0))
}

/// A view panning `across` and `down` whole pixels every `over` frames at the origin's depth, so
/// each pixel's point is at a pixel again then.
#[derive(Clone, Copy, Debug)]
struct Pan {
    across: i32,
    down: i32,
    over: usize,
}

impl Pan {
    /// Where frame `frame` sees from, in a view `size` pixels a side.
    fn seeing(self, frame: usize, size: u32) -> Viewpoint {
        let moved = frame as f32 / (self.over as f32 * pixels_a_unit(size));
        seeing_from(Vec3::new(
            -(self.across as f32) * moved,
            self.down as f32 * moved,
            0.0,
        ))
    }
}

/// [`slats_seen`]'s slats, like a slatted table's sides from 9 m.
///
/// The constants are the slats' height, spacing and rise per pixel, then their light, then the
/// plate's. With these, one sample a pixel shows dashes 5 long every 14.
const SLAT_TALL: f32 = 0.36;
const SLATS_APART: f32 = 2.5;
const SLAT_RISE: f32 = 1.0 / 14.0;
const SLAT_LIGHT: f32 = 0.05;
const SLATS_PLATE: f32 = 0.8;

/// A dark speck crossing [`slats_seen`]'s view at `speed` pixels a frame, from 8 in and 2 above the
/// middle, drawn with its motion or without.
#[derive(Clone, Copy, Debug)]
struct Speck {
    speed: f32,
    returns_motion: bool,
}

/// Half a [`Speck`]'s side, in units, 3.9 from the camera: about 3 pixels across at 64 a side.
const SPECK_HALF: f32 = 0.08;

impl Speck {
    /// Where its middle shows, in pixels, in the `kept`th kept frame of a `size` view.
    fn seen(self, kept: usize, size: u32) -> [f32; 2] {
        [8.0 + self.speed * kept as f32, size as f32 / 2.0 - 2.0]
    }
}

/// Frames `frames` of a `size` view, antialiased, panning by `pan` past dark sub-pixel slats right
/// before a bright plate, with `speck` crossing them.
fn slats_seen(
    size: u32,
    pan: Pan,
    frames: std::ops::Range<usize>,
    speck: Option<Speck>,
) -> Vec<Vec<u8>> {
    let mut renderer = renderer(size, size);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let moving = (stores.shaders)
        .add::<[f32; 3], Vec4>("moving", &shader("moving.slang"), Blend::Opaque)
        .expect("a shader");
    let square = square(&mut stores.meshes);
    let black = Vec4::new(0.01, 0.01, 0.01, 1.0);
    let speck_draw = MeshDraw::new(square, moving, black);
    let unit = pixels_a_unit(size);
    let apart = SLATS_APART / unit;
    let half = size as f32 / (2.0 * unit);
    let start = frames.start;
    let drawing = |stores: &mut Stores, frame: usize| {
        let camera = pan.seeing(frame, size).position.as_vec3();
        let mut draws = Draws::default();
        // Right behind the slats, so the two move alike.
        let behind = Mat4::from_translation(Vec3::new(0.0, 0.0, -0.01))
            * Mat4::from_scale(Vec3::splat(800.0));
        draws.push(square, flat, behind, Vec3::splat(SLATS_PLATE).extend(1.0));
        // The slats across the view, each fixed in the world.
        let middle = ((camera.y - camera.x * SLAT_RISE) / apart).round() as i32;
        let rows = ((half * (1.0 + SLAT_RISE) + 0.2) / apart).ceil() as i32;
        for row in middle - rows..=middle + rows {
            let slat = Mat4::from_scale_rotation_translation(
                Vec3::new(800.0, SLAT_TALL / unit, 1.0),
                Quat::from_rotation_z(math::libm::atanf(SLAT_RISE)),
                Vec3::new(0.0, row as f32 * apart, 0.0),
            );
            draws.push(square, flat, slat, Vec3::splat(SLAT_LIGHT).extend(1.0));
        }
        if let Some(speck) = speck {
            let nearer = size as f32 / (2.0 * 3.9 * math::libm::tanf(PI / 8.0));
            let seen = speck.seen(frame.saturating_sub(start), size);
            let at = Vec3::new(
                camera.x + (seen[0] - size as f32 / 2.0) / nearer,
                camera.y - (seen[1] - size as f32 / 2.0) / nearer,
                0.1,
            );
            let placed =
                Mat4::from_translation(at) * Mat4::from_scale(Vec3::splat(2.0 * SPECK_HALF));
            if speck.returns_motion {
                stores.scene.set(0, placed, &speck_draw, 1);
                draws.draw_scene();
            } else {
                draws.push(square, flat, placed, black);
            }
        }
        draws
    };
    let viewport = filling([size, size]);
    let draws = drawing(&mut stores, 0);
    settle(
        &mut renderer,
        &mut stores,
        viewport,
        pan.seeing(0, size),
        &draws,
    );
    let mut drawn = Vec::new();
    for frame in 0..frames.end {
        let draws = drawing(&mut stores, frame);
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            ..stores.data(viewport, pan.seeing(frame, size), &draws)
        };
        render_without_ui(&mut renderer, data);
        if frame >= start {
            drawn.push(frame_pixels(&mut renderer));
        }
    }
    shut_down(renderer);
    drawn
}

/// Frames a point must have shown for the panning tests to measure it, as one come into view since
/// has a history as young.
const AGED: usize = 48;

/// Whether (`x`, `y`) of a view panning by `pan` has shown for [`AGED`] frames, 2 or more pixels
/// inside a `size` view.
fn aged(pan: Pan, size: u32, [x, y]: [i32; 2]) -> bool {
    let old = |at: i32, moves: i32| at * pan.over as i32 >= AGED as i32 * moves;
    let inside = 2..size as i32 - 2;
    inside.contains(&x) && inside.contains(&y) && old(x, pan.across) && old(y, pan.down)
}

/// How points change as the view pans.
///
/// It takes `samples` of `frames` `pan.over` apart, and compares each [`aged`] pixel of the first
/// with where its point shows later. Returns the points, those whose most-changing channel ranges
/// over 8 levels, and the mean range.
fn wander(frames: &[Vec<u8>], size: u32, pan: Pan, samples: usize) -> (usize, usize, f32) {
    let seen = |x: i32, y: i32, i: usize| [x + i as i32 * pan.across, y + i as i32 * pan.down];
    let (mut points, mut over, mut sum) = (0, 0, 0.0);
    for y in 0..size as i32 {
        for x in 0..size as i32 {
            if !aged(pan, size, [x, y]) || !aged(pan, size, seen(x, y, samples - 1)) {
                continue;
            }
            let range = (0..3)
                .map(|channel| {
                    let values = (0..samples).map(|i| {
                        let at = seen(x, y, i).map(|v| v as u32);
                        pixel_at(&frames[i * pan.over], size, at)[channel]
                    });
                    values.clone().max().unwrap_or(0) - values.min().unwrap_or(0)
                })
                .max()
                .unwrap_or(0);
            points += 1;
            over += usize::from(range > 8);
            sum += f32::from(range);
        }
    }
    (points, over, sum / points as f32)
}

/// [`slats_seen`] panning by two [`Pan`]s: [`aged`] points hold.
///
/// - The mean range is under 5 levels, and under 1 in 20 points range over 8.
/// - The frame is at least the slats' cover darker than the plate (1.5 times still, as the resolve
///   weighs by luminance).
///
/// Clipping only to neighbors gave mean ranges of 8.4 and 12, 46% and 63% over 8, and 0.19 and
/// 0.36 of that darkness.
fn antialiasing_steadies_what_is_thinner_than_a_pixel_as_the_view_moves() {
    const WARM: usize = 96;
    let pans = [
        (
            Pan {
                across: 1,
                down: 1,
                over: 3,
            },
            96,
            8,
        ),
        (
            Pan {
                across: 9,
                down: 3,
                over: 7,
            },
            128,
            4,
        ),
    ];
    for (pan, size, samples) in pans {
        let frames = slats_seen(size, pan, WARM..WARM + samples * pan.over, None);
        let (points, over, mean) = wander(&frames, size, pan, samples);
        assert!(points > 3000, "{pan:?}: {points} points");
        assert!(
            over * 20 <= points && mean <= 5.0,
            "{pan:?}: of {points} points {over} range over more than 8 levels, and their mean \
             range is {mean}"
        );
        // The mean light of the last frame's aged pixels, below the plate's.
        let last = frames.last().expect("frames");
        let lights: Vec<f32> = (0..size * size)
            .map(|i| [i % size, i / size])
            .filter(|at| aged(pan, size, at.map(|v| v as i32)))
            .map(|at| decoded(pixel_at(last, size, at)[1]))
            .collect();
        let darker = SLATS_PLATE - lights.iter().sum::<f32>() / lights.len() as f32;
        // What the slats cover of the plate, as much darker as they are.
        let cover = SLAT_TALL * math::libm::sqrtf(1.0 + SLAT_RISE * SLAT_RISE) / SLATS_APART;
        let covered = cover * (SLATS_PLATE - SLAT_LIGHT);
        assert!(
            darker >= covered,
            "{pan:?}: the frame is {darker} darker than the plate, and the slats cover {covered}"
        );
    }
}

/// A [`Speck`] crossing [`slats_seen`]'s flickering slats leaves no trail.
///
/// Under 10 pixels a frame, 3 past its edge, show over 2 levels darker. That holds because a change
/// ends the flicker evidence. Keeping the evidence left 100. With its motion, the speck's middle is
/// at most 90. Without its motion, the middle is 102 and 193.
fn antialiasing_leaves_no_trail_behind_what_crosses_flickering_pixels() {
    const SIZE: u32 = 64;
    const WARM: usize = 64;
    let pan = Pan {
        across: 1,
        down: 1,
        over: 3,
    };
    // Pixels a unit at the speck's depth, 3.9 from the camera.
    let unit = SIZE as f32 / (2.0 * 3.9 * math::libm::tanf(PI / 8.0));
    let reach = SPECK_HALF * unit + 3.0;
    for speed in [0.25, 1.0] {
        let frames = WARM..WARM + (40.0 / speed) as usize;
        let without = slats_seen(SIZE, pan, frames.clone(), None);
        for returns_motion in [true, false] {
            let speck = Speck {
                speed,
                returns_motion,
            };
            let with = slats_seen(SIZE, pan, frames.clone(), Some(speck));
            let (mut darker, mut faintest) = (0, 0);
            for (kept, (with, without)) in with.iter().zip(&without).enumerate() {
                let center = speck.seen(kept, SIZE);
                let away = |at: u32, middle: f32| (at as f32 + 0.5 - middle).abs() > reach;
                darker += (0..SIZE * SIZE)
                    .map(|i| [i % SIZE, i / SIZE])
                    .filter(|&[x, y]| away(x, center[0]) || away(y, center[1]))
                    .filter(|&at| {
                        let shown = pixel_at(with, SIZE, at)[1];
                        shown.saturating_add(2) < pixel_at(without, SIZE, at)[1]
                    })
                    .count();
                let middle = pixel_at(with, SIZE, center.map(|v| v as u32));
                faintest = faintest.max(middle[1]);
            }
            let how = if returns_motion {
                "returning its motion"
            } else {
                "without its motion"
            };
            assert!(
                darker <= 10 * with.len(),
                "at {speed} pixels a frame, {how}: {darker} pixels over {} frames show darker \
                 behind the speck than without it",
                with.len()
            );
            // The speck's 0.01, sRGB-encoded, is 25.
            assert!(
                !returns_motion || faintest <= 90,
                "at {speed} pixels a frame, {how}: the speck's middle shows as bright as {faintest}"
            );
        }
    }
}

/// A 4-pixel square blinking every 5 frames over a dark plate in a still view leaves no ghost.
///
/// Each last frame off shows the plate within a level. The square's edge looks like flicker. But
/// the edge stood still and changed at an offset, which offsets alone don't do. Taking the edge for
/// flicker kept 135.
fn antialiasing_keeps_no_ghost_of_what_blinks_in_a_still_view() {
    const SIZE: u32 = 64;
    const SHOWS: usize = 5;
    /// The plate's 0.05, sRGB-encoded.
    const DARK: u8 = 63;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let drawing = |frame: usize| {
        let mut draws = Draws::default();
        let behind =
            Mat4::from_translation(Vec3::new(0.0, 0.0, -0.01)) * Mat4::from_scale(Vec3::splat(8.0));
        draws.push(square, flat, behind, Vec4::new(0.05, 0.05, 0.05, 1.0));
        if (frame / SHOWS).is_multiple_of(2) {
            let lit = Mat4::from_scale(Vec3::splat(4.0 / pixels_a_unit(SIZE)));
            draws.push(square, flat, lit, Vec4::new(0.8, 0.8, 0.8, 1.0));
        }
        draws
    };
    let (viewport, viewpoint) = (filling([SIZE, SIZE]), seeing_from(Vec3::ZERO));
    let draws = drawing(0);
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    for frame in 0..160 {
        let draws = drawing(frame);
        let data = RenderData {
            antialiasing: Antialiasing::Taa,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        if frame < 100 || frame % (2 * SHOWS) != 2 * SHOWS - 1 {
            continue;
        }
        let pixels = frame_pixels(&mut renderer);
        let middle = region(&pixels, SIZE, [SIZE / 2 - 1, SIZE / 2 - 1], [3, 3]);
        let brightest = middle.as_chunks::<4>().0.iter().map(|pixel| pixel[1]).max();
        assert!(
            brightest <= Some(DARK + 1),
            "frame {frame}, the last of 5 without the square, shows as bright as {brightest:?} \
             where its middle was"
        );
    }
    shut_down(renderer);
}

/// [`edges_seen`] drawn at half the view's size and upscaled by TAA, against its reference of
/// frames 1, 2, 4 and 16.
///
/// By the 16th frame, the view is nearer the 4-times view averaged down than its first frame, and
/// than the view drawn at half its size without antialiasing, which the spatial filter upscales.
/// The canvas draws at the view's own pixels, as without antialiasing.
fn antialiasing_upscales_edges_frame_by_frame() {
    const SIZE: u32 = EDGES_SIZE;
    const LARGER: u32 = 4;
    const SHOWN: [usize; 4] = [1, 2, 4, 16];
    let antialiased = edges_seen_at(1, 0.5, Antialiasing::Taa, 16);
    let shown = SHOWN.map(|frame| antialiased[frame - 1].as_slice());
    compare(
        "antialiased_upscaled",
        SIZE * SHOWN.len() as u32,
        SIZE,
        &side_by_side_of(&shown, SIZE, SIZE),
    );
    let spatial = edges_seen_at(1, 0.5, Antialiasing::None, 1).remove(0);
    let aliased = edges_seen(1, Antialiasing::None, 1).remove(0);
    let larger = edges_seen(LARGER, Antialiasing::None, 1).remove(0);
    let truth = averaged_down(&larger, SIZE * LARGER, LARGER);
    let last = &antialiased[15];
    let [resolved, first, upscaled] =
        [last, &antialiased[0], &spatial].map(|frame| linear_distance(frame, &truth));
    assert!(
        resolved < 0.8 * upscaled && resolved < 0.8 * first,
        "the 16th frame is {resolved} from the view averaged down, its first {first}, and the view \
         upscaled without antialiasing {upscaled}"
    );
    let canvas = |frame: &[u8]| region(frame, SIZE, [8, SIZE - 20], [12, 12]);
    assert!(
        canvas(last) == canvas(&aliased),
        "the canvas shows as it does without antialiasing"
    );
}

/// TAA drawing at half the view's size keeps its six RGBA16F images at the view's size, 48 bytes
/// a shown pixel. A view that stops antialiasing gives back that much, four times what images of
/// the drawn size would hold.
fn antialiasing_upscaling_keeps_its_history_at_the_views_size() {
    const SIZE: u32 = 512;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let (draws, _) = settled_square(&mut renderer, &mut stores, SIZE);
    let viewport = filling([SIZE, SIZE]);
    let mut frames = |renderer: &mut Renderer, antialiasing, count| {
        for _ in 0..count {
            let data = RenderData {
                antialiasing,
                render_scale: 0.5,
                ..stores.data(viewport, Viewpoint::default(), &draws)
            };
            render_without_ui(renderer, data);
        }
        frame_pixels(renderer);
        renderer.memory_budget().allocated
    };
    let antialiased = frames(&mut renderer, Antialiasing::Taa, 4);
    let after = frames(&mut renderer, Antialiasing::None, 4);
    let history = 6 * 8 * u64::from(SIZE * SIZE);
    assert!(
        antialiased.saturating_sub(after) >= history,
        "allocations went from {antialiased} to {after} bytes, not down by TAA's {history}"
    );
    shut_down(renderer);
}

/// TAA drawing at half the view's size makes no upscaled colors: its resolve writes the view's
/// size. For what reads them, the IDs are upscaled to the view's size. Without antialiasing, the
/// colors are upscaled too.
fn antialiasing_upscaling_makes_no_upscaled_colors() {
    const SIZE: u32 = 64;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let (draws, _) = settled_square(&mut renderer, &mut stores, SIZE);
    let viewport = filling([SIZE, SIZE]);
    let mut listed = |antialiasing| {
        let data = RenderData {
            antialiasing,
            render_scale: 0.5,
            list_images: true,
            ..stores.data(viewport, Viewpoint::default(), &draws)
        };
        render_without_ui(&mut renderer, data);
        frame_pixels(&mut renderer);
        let size_of = |name: &str| {
            (renderer.images().iter())
                .find(|image| image.name == name)
                .map(|image| image.size)
        };
        (size_of("view upscaled"), size_of("view ids upscaled"))
    };
    for _ in 0..2 {
        let (colors, ids) = listed(Antialiasing::Taa);
        assert_eq!(colors, None, "TAA upscaling makes upscaled colors");
        assert_eq!(ids, Some([SIZE; 2]), "TAA upscaling's IDs");
    }
    let (colors, ids) = listed(Antialiasing::None);
    assert_eq!(colors, Some([SIZE; 2]), "the spatial upscale's colors");
    assert_eq!(ids, Some([SIZE; 2]), "the spatial upscale's IDs");
    shut_down(renderer);
}

/// Reflections in [`reflection_scene`], drawn at half the view's size and upscaled by TAA, mirror
/// the red sphere as at the view's own size.
///
/// The kept colors sample the whole of TAA's view at the view's size. Read at the drawn pixels'
/// coordinates, they would hold its top left quarter, and the floor would mirror the sky. Round
/// the sphere's mirror, the mean linear-light difference from the view at its own size is under
/// 0.03, where the mirror without reflections is more than 0.1 off.
fn reflections_mirror_the_whole_view_under_antialiasing_upscaling() {
    const WIDTH: u32 = 192;
    const HEIGHT: u32 = 128;
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let scene = reflection_scene(&mut stores, [0.05, 0.2, 0.4], None);
    let (viewpoint, draws) = (scene.viewpoint, &scene.draws);
    let viewport = filling([WIDTH, HEIGHT]);
    settle(&mut renderer, &mut stores, viewport, viewpoint, draws);
    let mut reflecting = |reflections, render_scale| {
        for _ in 0..16 {
            let data = RenderData {
                reflections,
                antialiasing: Antialiasing::Taa,
                render_scale,
                ..stores.data(viewport, viewpoint, draws)
            };
            render_without_ui(&mut renderer, data);
        }
        frame_pixels(&mut renderer)
    };
    let on = Some(Reflections::default());
    let (full, half, without) = (
        reflecting(on, 1.0),
        reflecting(on, 0.5),
        reflecting(None, 1.0),
    );
    shut_down(renderer);
    let mirrored = pixel_of(viewpoint, [WIDTH, HEIGHT], scene.mirrored);
    let [r, g, b, _] = pixel_at(&half, WIDTH, mirrored).map(i32::from);
    assert!(
        r > g + 40 && r > b + 40,
        "upscaled, the mirrored sphere shows [{r}, {g}, {b}], not red"
    );
    let round = |frame: &[u8]| region(frame, WIDTH, [mirrored[0] - 8, mirrored[1] - 6], [16, 12]);
    let (apart, effect) = (
        linear_distance(&round(&half), &round(&full)),
        linear_distance(&round(&without), &round(&full)),
    );
    assert!(
        apart < 0.03 && effect > 0.1,
        "round the mirrored sphere, the upscaled view is {apart} from the view at its own size, \
         which is {effect} from the view without reflections"
    );
}

/// Depth of field on [`focus_scene`], drawn at half the view's size and upscaled by TAA, blurs as
/// at the view's own size.
///
/// - The square in focus, at the view's middle, keeps its right and bottom edges as sharp as
///   without depth of field, within 4 levels. Depth read at the shown pixels' coordinates would be
///   past the drawn depth there, as far as depth goes, and blur them.
/// - Over the view, the mean linear-light difference from the view at its own size is under a
///   fifth of what depth of field changes there. Circles in drawn pixels would blur half as far.
fn depth_of_field_blurs_alike_under_antialiasing_upscaling() {
    const WIDTH: u32 = 640;
    const HEIGHT: u32 = 360;
    let size = [WIDTH, HEIGHT];
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let scene = focus_scene(&mut stores);
    let viewport = filling(size);
    let viewpoint = scene.viewpoint;
    settle(
        &mut renderer,
        &mut stores,
        viewport,
        viewpoint,
        &scene.draws,
    );
    let focus = DepthOfField {
        focus_distance: 4.0,
        f_number: 1.4,
        tilt_shift: None,
    };
    let mut frames = |depth_of_field, render_scale| {
        for _ in 0..24 {
            let data = RenderData {
                depth_of_field,
                antialiasing: Antialiasing::Taa,
                render_scale,
                ..stores.data(viewport, viewpoint, &scene.draws)
            };
            render_without_ui(&mut renderer, data);
        }
        frame_pixels(&mut renderer)
    };
    let (full, half) = (frames(Some(focus), 1.0), frames(Some(focus), 0.5));
    let (sharp, half_sharp) = (frames(None, 1.0), frames(None, 0.5));
    shut_down(renderer);
    // Within 8 pixels of the focused square's right and bottom edges, over the stripes far behind.
    let [gx, gy] = pixel_of(viewpoint, size, scene.focused);
    let right = (gx + 54..gx + 61).map(|x| [x, gy + 30]);
    for [x, y] in right.chain((gy + 54..gy + 61).map(|y| [gx + 30, y])) {
        let (got, want) = (
            pixel_at(&half, WIDTH, [x, y]),
            pixel_at(&half_sharp, WIDTH, [x, y]),
        );
        let off = (got.iter().zip(want)).map(|(&a, b)| a.abs_diff(b)).max();
        assert!(
            off <= Some(4),
            "upscaled, the square in focus's edge at ({x}, {y}) is {got:?}, not {want:?}"
        );
    }
    let (apart, effect) = (
        linear_distance(&half, &full),
        linear_distance(&sharp, &full),
    );
    assert!(
        apart < effect / 5.0,
        "upscaled, the view is {apart} from the view at its own size, which depth of field moves \
         {effect}"
    );
}

/// Motion blur, drawn at half the view's size and upscaled by TAA, smears as at the view's own
/// size.
///
/// - A plate moving right of the view's middle blurs at its side edges: a pixel past each, over 40
///   rows, differs from the plate unblurred by more than 0.02 on average in linear light: 0.03 and
///   0.1, about half what the view at its own size differs, whose unblurred edge is sharper. Depth
///   and motion read at the shown pixels' coordinates would be past the drawn ones there, and the
///   plate wouldn't blur.
/// - As the camera turns, stripes away from the plate are within a third of their blur from the
///   view blurred at its own size. Velocities in drawn pixels would blur them half as far.
fn motion_blur_smears_alike_under_antialiasing_upscaling() {
    const WIDTH: u32 = 384;
    const HEIGHT: u32 = 216;
    let size = [WIDTH, HEIGHT];
    let mut renderer = renderer(WIDTH, HEIGHT);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let plate = model_square(&mut stores.meshes);
    let material = stores.materials.add(&Material {
        base_color: Vec4::new(0.95, 0.75, 0.2, 1.0),
        workflow: metallic(0.0, 0.7),
        ..Material::default()
    });
    let draw = MeshDraw::with_material(plate, material, &stores.materials, &mut stores.shaders);
    let mut draws = Draws::default();
    draws.draw_scene();
    for stripe in -30..30 {
        let at = Vec3::new(0.1 + 0.2 * stripe as f32, 0.0, -10.0);
        let at =
            Mat4::from_scale_rotation_translation(Vec3::new(0.2, 12.0, 1.0), Quat::IDENTITY, at);
        let shade = if stripe % 2 == 0 { 0.5 } else { 0.05 };
        draws.push(square, flat, at, Vec4::new(shade, shade, shade * 1.2, 1.0));
    }
    let viewport = filling(size);
    let seen = |turn: f32| Viewpoint {
        rotation: Quat::from_rotation_y(math::to_radians(turn)),
        projection: Projection::Perspective {
            fov: FRAC_PI_4,
            near: 0.1,
        },
        ..Viewpoint::default()
    };
    let at = |x: f32| Mat4::from_translation(Vec3::new(x, 0.0, -4.0));
    stores.scene.set(0, at(0.0), &draw, 1);
    settle(&mut renderer, &mut stores, viewport, seen(0.0), &draws);
    // The last of 8 frames: the plate moving right to 0.45 right of the middle, or still there as
    // the camera turns 4 degrees a frame.
    let mut render = |motion_blur, render_scale, turning: bool| {
        for frame in 0..8 {
            let frame = frame as f32;
            let x = if turning { 0.45 } else { 0.3 * frame - 1.65 };
            stores.scene.set(0, at(x), &draw, 1);
            let turn = if turning { 4.0 * frame - 14.0 } else { 0.0 };
            let data = RenderData {
                motion_blur,
                antialiasing: Antialiasing::Taa,
                render_scale,
                ..stores.data(viewport, seen(turn), &draws)
            };
            render_without_ui(&mut renderer, data);
        }
        frame_pixels(&mut renderer)
    };
    let blur = Some(MotionBlur { shutter: 0.5 });
    let (moved, moved_sharp) = (render(blur, 0.5, false), render(None, 0.5, false));
    let (full, full_sharp) = (render(blur, 1.0, true), render(None, 1.0, true));
    let half = render(blur, 0.5, true);
    shut_down(renderer);
    let [px, py] = pixel_of(seen(0.0), size, Vec3::new(0.45, 0.0, -4.0));
    let apart = |a: &[u8], b: &[u8], x: u32| {
        let rows = py - 20..py + 20;
        let sum: f32 = (rows.clone())
            .map(|y| {
                let (a, b) = (pixel_at(a, WIDTH, [x, y]), pixel_at(b, WIDTH, [x, y]));
                (0..3)
                    .map(|c| (decoded(a[c]) - decoded(b[c])).abs())
                    .sum::<f32>()
                    / 3.0
            })
            .sum();
        sum / rows.len() as f32
    };
    for x in [px - 34, px + 34] {
        let blurs = apart(&moved, &moved_sharp, x);
        assert!(
            blurs > 0.02,
            "upscaled, the moving plate's edge blurs {blurs} at {x}"
        );
    }
    let band = |frame: &[u8]| region(frame, WIDTH, [0, 8], [WIDTH, 48]);
    let (off, blurs) = (
        linear_distance(&band(&half), &band(&full)),
        linear_distance(&band(&full_sharp), &band(&full)),
    );
    assert!(
        off < blurs / 3.0,
        "upscaled, the turning view's stripes are {off} from the view blurred at its own size, \
         which blurs them {blurs}"
    );
}

/// [`edges_seen`] by SMAA against its reference beside the unaliased view.
///
/// It is as near the averaged 4-times view as TAA's 16th frame, and alike each frame. The canvas is
/// unaliased.
fn smaa_smooths_edges_in_a_frame() {
    const SIZE: u32 = EDGES_SIZE;
    const LARGER: u32 = 4;
    let antialiased = edges_seen(1, Antialiasing::Smaa, 2);
    let aliased = edges_seen(1, Antialiasing::None, 1).remove(0);
    compare(
        "smaa",
        SIZE * 2,
        SIZE,
        &side_by_side_of(&[&aliased, &antialiased[0]], SIZE, SIZE),
    );
    assert!(
        antialiased[0] == antialiased[1],
        "the second frame is as the first"
    );
    let larger = edges_seen(LARGER, Antialiasing::None, 1).remove(0);
    let truth = averaged_down(&larger, SIZE * LARGER, LARGER);
    let (smaa, drawn) = (
        linear_distance(&antialiased[0], &truth),
        linear_distance(&aliased, &truth),
    );
    assert!(
        smaa < 0.6 * drawn,
        "the view antialiased by SMAA is {smaa} from the view averaged down, and the view \
         without antialiasing {drawn}"
    );
    let canvas = |frame: &[u8]| region(frame, SIZE, [8, SIZE - 20], [12, 12]);
    assert!(
        canvas(&antialiased[0]) == canvas(&aliased),
        "the canvas shows as it does without antialiasing"
    );
}

/// A unit disk of `segments` triangles in the XY plane facing +Z, of only positions, for
/// `flat_color.slang`.
fn disk(meshes: &mut Meshes, segments: u32) -> Mesh<[f32; 3]> {
    use math::libm::{cosf, sinf};
    let rim = (0..segments).map(|i| {
        let around = 2.0 * PI * i as f32 / segments as f32;
        [cosf(around), sinf(around), 0.0]
    });
    let corners: Vec<[f32; 3]> = std::iter::once([0.0, 0.0, 0.0]).chain(rim).collect();
    let indices: Vec<u32> = (0..segments)
        .flat_map(|i| [0, 1 + i, 1 + (i + 1) % segments])
        .collect();
    meshes.add("disk", &corners, &indices).expect("a mesh")
}

/// A disk by SMAA against the view 8 times larger averaged down.
///
/// Edge pixels show the disk's light times their coverage within bounds, per eighth and each pixel
/// (unaliased: 0.2 off). They show it alike every way. The disks are:
///
/// - 0.25;
/// - 0.02, which only a display-encoded luma finds;
/// - 1, which PBR Neutral's shoulder would darken;
/// - 16 under PBR Neutral, which linear blending would brighten;
/// - 2 under PBR Neutral graded by 0.5 after SMAA.
fn smaa_blends_by_how_much_of_each_pixel_the_edge_covers() {
    const SIZE: u32 = 96;
    const LARGER: u32 = 8;
    // Each frame's green in linear light, a frame per `antialiasing` from one renderer, because
    // SMAA keeps nothing between frames.
    let render = |light: f32, tonemapper, slope: f32, scale: u32, antialiasing: &[Antialiasing]| {
        let size = SIZE * scale;
        let mut renderer = renderer(size, size);
        let mut stores = Stores::default();
        let flat = flat_shader(&mut stores.shaders);
        let disk = disk(&mut stores.meshes, 512);
        let mut draws = Draws::default();
        let color = Vec4::new(light, light, light, 1.0);
        draws.push(disk, flat, Mat4::from_scale(Vec3::splat(1.2)), color);
        let (viewport, viewpoint) = (filling([size, size]), seeing_from(Vec3::ZERO));
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let frames: Vec<Vec<f32>> = (antialiasing.iter())
            .map(|&antialiasing| {
                let data = RenderData {
                    clear_color: [0.0, 0.0, 0.0, 1.0],
                    tonemapper,
                    antialiasing,
                    color_grading: ColorGrading {
                        slope: Vec3::splat(slope),
                        ..ColorGrading::IDENTITY
                    },
                    ..stores.data(viewport, viewpoint, &draws)
                };
                render_without_ui(&mut renderer, data);
                let pixels = frame_pixels(&mut renderer);
                let green = pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|pixel| decoded(pixel[1]));
                green.collect()
            })
            .collect();
        shut_down(renderer);
        frames
    };
    // SMAA's and the unaliased frame's mean distance from coverage, per eighth from the right and
    // overall, over pixels 2% to 98% covered in the larger view; and SMAA's worst pixel.
    let distances = |light: f32, tonemapper, slope: f32| {
        let modes = [Antialiasing::Smaa, Antialiasing::None];
        let [smaa, aliased] =
            <[Vec<f32>; 2]>::try_from(render(light, tonemapper, slope, 1, &modes))
                .expect("a frame each");
        let [larger] = <[Vec<f32>; 1]>::try_from(render(
            light,
            tonemapper,
            slope,
            LARGER,
            &[Antialiasing::None],
        ))
        .expect("a frame");
        let averaged = |[x, y]: [u32; 2]| {
            let (width, by) = (SIZE * LARGER, LARGER);
            let at = |(dx, dy)| larger[((y * by + dy) * width + x * by + dx) as usize];
            let under = (0..by).flat_map(|dy| (0..by).map(move |dx| (dx, dy)));
            under.map(at).sum::<f32>() / (by * by) as f32
        };
        let disk = averaged([SIZE / 2, SIZE / 2]);
        let (mut sums, mut counts, mut worst) = ([[0.0f32; 2]; 8], [0u32; 8], 0.0f32);
        for y in 0..SIZE {
            for x in 0..SIZE {
                let covered = averaged([x, y]) / disk;
                if !(0.02..0.98).contains(&covered) {
                    continue;
                }
                let half = SIZE as f32 / 2.0;
                let (dx, dy) = (x as f32 + 0.5 - half, y as f32 + 0.5 - half);
                let eighth = (math::libm::atan2f(dy, dx) / FRAC_PI_4).round() as i32;
                let eighth = eighth.rem_euclid(8) as usize;
                let off = |frame: &[f32]| (frame[(y * SIZE + x) as usize] / disk - covered).abs();
                sums[eighth][0] += off(&smaa);
                sums[eighth][1] += off(&aliased);
                worst = worst.max(off(&smaa));
                counts[eighth] += 1;
            }
        }
        let means: Vec<[f32; 2]> = (sums.iter().zip(counts))
            .map(|(sum, count)| sum.map(|sum| sum / count as f32))
            .collect();
        let all = |i: usize| {
            let total: f32 = sums.iter().map(|sum| sum[i]).sum();
            total / counts.iter().sum::<u32>() as f32
        };
        (means, [all(0), all(1)], worst)
    };
    // SMAA's bounds: more for the dim disk, which 8 bits hold coarsely, and the bright ones under
    // PBR Neutral, whose toe darkens dim partly covered pixels.
    let cases = [
        (0.25, Tonemapper::None, 1.0, [0.1, 0.11, 0.25]),
        (0.02, Tonemapper::None, 1.0, [0.11, 0.12, 0.25]),
        (1.0, Tonemapper::None, 1.0, [0.1, 0.11, 0.25]),
        (16.0, Tonemapper::PbrNeutral, 1.0, [0.12, 0.15, 0.3]),
        (2.0, Tonemapper::PbrNeutral, 0.5, [0.12, 0.15, 0.3]),
    ];
    for (light, tonemapper, slope, [most, most_eighth, most_pixel]) in cases {
        let (means, all, worst) = distances(light, tonemapper, slope);
        assert!(
            all[0] < most && all[1] > 0.2,
            "the disk of {light}'s edge shows its coverage {} off with SMAA, and {} off without \
             antialiasing, on average",
            all[0],
            all[1]
        );
        for (eighth, [antialiased, drawn]) in means.iter().enumerate() {
            assert!(
                *antialiased < most_eighth && *drawn > 0.2,
                "{eighth} eighths round from the right, the disk of {light}'s edge shows its \
                 coverage {antialiased} off with SMAA, and {drawn} off without antialiasing: \
                 {means:?}"
            );
        }
        assert!(
            worst < most_pixel,
            "a pixel of the disk of {light}'s edge shows its coverage {worst} off with SMAA"
        );
        // The disk is symmetric: its edges across and down blend alike, as do both diagonals.
        for first in [0, 1] {
            let alike = (first..8).step_by(2).map(|eighth| means[eighth][0]);
            let (least, most) = alike.fold((f32::MAX, 0.0f32), |(least, most), mean| {
                (least.min(mean), most.max(mean))
            });
            assert!(
                most < 1.2 * least,
                "the disk of {light}'s edges, every other eighth from {first}, blend unalike: \
                 {means:?}"
            );
        }
    }
}

/// A gray square turned 40°, by SMAA, against the view 8 times larger averaged down.
///
/// SMAA's diagonal patterns take the square's stepped diagonal edges. Those edges show their
/// coverage within 0.08 on average (0.11 without those patterns), and within 0.3 away from the
/// corners.
fn smaa_blends_along_diagonals_by_how_much_they_cover() {
    const SIZE: u32 = 96;
    const LARGER: u32 = 8;
    const TURNED: f32 = 40.0;
    const SIDE: f32 = 1.6;
    let gray = 0.25;
    // The square at `scale` times the size: its pixels' green in linear light.
    let render = |scale: u32, antialiasing| {
        let size = SIZE * scale;
        let mut renderer = renderer(size, size);
        let mut stores = Stores::default();
        let flat = flat_shader(&mut stores.shaders);
        let square = square(&mut stores.meshes);
        let mut draws = Draws::default();
        let turned = Mat4::from_scale_rotation_translation(
            Vec3::splat(SIDE),
            Quat::from_rotation_z(math::to_radians(TURNED)),
            Vec3::ZERO,
        );
        draws.push(square, flat, turned, Vec4::new(gray, gray, gray, 1.0));
        let (viewport, viewpoint) = (filling([size, size]), seeing_from(Vec3::ZERO));
        settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
        let data = RenderData {
            clear_color: [0.0, 0.0, 0.0, 1.0],
            antialiasing,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        let green = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| decoded(pixel[1]));
        green.collect::<Vec<f32>>()
    };
    let smaa = render(1, Antialiasing::Smaa);
    let larger = render(LARGER, Antialiasing::None);
    // The corners' distance from the middle, in pixels: half the view is 4 · tan(π/8) units at 4
    // away.
    let half = SIZE as f32 / 2.0;
    let corner = SIDE / SQRT_2 * half / (4.0 * math::libm::tanf(PI / 8.0));
    // Each 2% to 98% covered pixel's distance from its coverage, on the falling edges (outward
    // normals 40° and 220°) and the rising ones.
    let (mut offs, mut worst) = ([Vec::new(), Vec::new()], 0.0f32);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let under = (0..LARGER).flat_map(|dy| (0..LARGER).map(move |dx| (dx, dy)));
            let width = SIZE * LARGER;
            let at = |(dx, dy)| larger[((y * LARGER + dy) * width + x * LARGER + dx) as usize];
            let covered = under.map(at).sum::<f32>() / (LARGER * LARGER) as f32 / gray;
            if !(0.02..0.98).contains(&covered) {
                continue;
            }
            let off = (smaa[(y * SIZE + x) as usize] / gray - covered).abs();
            // From the middle, Y up.
            let at = Vec2::new(x as f32 + 0.5 - half, half - (y as f32 + 0.5));
            let around = math::to_degrees(math::libm::atan2f(at.y, at.x));
            let side = ((around - TURNED) / 90.0).round() as i32;
            offs[side.rem_euclid(2) as usize].push(off);
            let near_corner = (0..4).any(|k| {
                let way = math::to_radians(TURNED + 45.0 + 90.0 * k as f32);
                let corner = corner * Vec2::new(math::libm::cosf(way), math::libm::sinf(way));
                at.distance(corner) < 3.0
            });
            if !near_corner {
                worst = worst.max(off);
            }
        }
    }
    for (offs, edges) in offs.iter().zip(["falling", "rising"]) {
        let mean = offs.iter().sum::<f32>() / offs.len() as f32;
        assert!(
            offs.len() > 50 && mean < 0.08,
            "the square's {edges} edges, {} pixels, show their coverage {mean} off on average",
            offs.len()
        );
    }
    assert!(
        worst < 0.3,
        "a pixel of the square's edges away from its corners shows its coverage {worst} off"
    );
}

/// A turned square of red 65,504 over white as bright, graded so only a half float's two brightest
/// values show as 1.
///
/// Under SMAA all red still shows as 1, because blends reach the brightest within a write's
/// rounding. The square's green edges blend.
fn smaa_blends_light_up_to_a_half_floats_brightest() {
    const SIZE: u32 = 64;
    const BRIGHTEST: f32 = 65504.0;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let mut draws = Draws::default();
    let turned = Mat4::from_scale_rotation_translation(
        Vec3::splat(1.6),
        Quat::from_rotation_z(0.3),
        Vec3::ZERO,
    );
    draws.push(square, flat, turned, Vec4::new(BRIGHTEST, 0.0, 0.0, 1.0));
    let (viewport, viewpoint) = (filling([SIZE, SIZE]), seeing_from(Vec3::ZERO));
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut render = |antialiasing| {
        let data = RenderData {
            clear_color: [BRIGHTEST, BRIGHTEST, BRIGHTEST, 1.0],
            antialiasing,
            color_grading: ColorGrading {
                offset: Vec3::new(-65470.0, 0.0, 0.0),
                ..ColorGrading::IDENTITY
            },
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        frame_pixels(&mut renderer)
    };
    let aliased = render(Antialiasing::None);
    let antialiased = render(Antialiasing::Smaa);
    shut_down(renderer);
    let (aliased, antialiased) = (aliased.as_chunks::<4>().0, antialiased.as_chunks::<4>().0);
    let dim = |frame: &[[u8; 4]]| frame.iter().position(|pixel| pixel[0] != 255);
    assert_eq!(
        dim(aliased),
        None,
        "without antialiasing, every pixel's red shows as 1"
    );
    let dim = dim(antialiased);
    assert!(
        dim.is_none(),
        "pixel {dim:?}'s red, blended by SMAA, is dimmer than either side's: {:?}",
        dim.map(|i| antialiased[i])
    );
    let blended = (aliased.iter().zip(antialiased))
        .filter(|(a, b)| a[1] != b[1])
        .count();
    assert!(blended > 20, "SMAA blended {blended} pixels' green");
}

/// What the view drew of `draws`, which comes back as the frame two later begins.
///
/// Renders the draws twice more, as they were.
fn drawn_again(
    renderer: &mut Renderer,
    stores: &mut Stores,
    viewport: Viewport,
    viewpoint: Viewpoint,
    draws: &Draws,
) -> DrawCounts {
    for _ in 0..2 {
        render_without_ui(renderer, stores.data(viewport, viewpoint, draws));
    }
    renderer.drawn()
}

/// Renders a frame of `data`, without UI.
fn render_without_ui(renderer: &mut Renderer, data: RenderData<'_>) {
    assert!(
        renderer.render(data).expect("a frame"),
        "an offscreen image can always be rendered into"
    );
}

/// The `size` pixels at `origin` of a frame `width` pixels wide, rows of RGBA8, tightly packed.
fn region(frame: &[u8], width: u32, origin: [u32; 2], size: [u32; 2]) -> Vec<u8> {
    let row = |y: u32| {
        let start = ((origin[1] + y) * width + origin[0]) as usize * 4;
        &frame[start..start + size[0] as usize * 4]
    };
    (0..size[1]).flat_map(row).copied().collect()
}

/// The pixels of a headless renderer's last frame.
fn frame_pixels(renderer: &mut Renderer) -> Vec<u8> {
    (renderer.read_back())
        .expect("the frame's pixels")
        .expect("a headless renderer's frame can be read back")
}

/// The view a frame read back, as `renderer` gives it, if it read one.
fn view_read(renderer: &Renderer) -> Option<([u32; 2], Vec<u8>)> {
    let read = renderer.view_read().expect("a wait for the frame")?;
    let [width, height] = read.size();
    let mut pixels = vec![0; (width * height * 4) as usize];
    read.read_into(&mut pixels).expect("the view's pixels");
    Some((read.size(), pixels))
}

/// A frame that asks reads its offset view back as it shows; one that doesn't reads nothing. A
/// frame into an offscreen image of another size fills it with the view.
fn views_read_back_as_they_render() {
    let mut renderer = renderer(64, 48);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let mut draws = Draws::default();
    draws.push(square, flat, Mat4::IDENTITY, Vec4::new(1.0, 0.5, 0.0, 1.0));
    let viewpoint = Viewpoint::default();
    let viewport = Viewport {
        origin: [8, 4],
        size: [40, 30],
    };
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    for read_view in [true, false] {
        let data = RenderData {
            read_view,
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let frame = frame_pixels(&mut renderer);
        let shown = region(&frame, 64, viewport.origin, viewport.size);
        let orange = |&[r, g, b, _]: &[u8; 4]| r > 240 && (150..220).contains(&g) && b < 20;
        assert!(
            shown.as_chunks::<4>().0.iter().any(orange),
            "the square shows"
        );
        let read = view_read(&renderer);
        assert_eq!(read, read_view.then_some((viewport.size, shown)));
    }
    renderer.resize(32, 16);
    let data = RenderData {
        read_view: true,
        ..stores.data(filling([32, 16]), viewpoint, &draws)
    };
    render_without_ui(&mut renderer, data);
    let frame = frame_pixels(&mut renderer);
    assert_eq!(
        frame.len(),
        32 * 16 * 4,
        "the frame's image is the new size"
    );
    assert_eq!(view_read(&renderer), Some(([32, 16], frame)));
    shut_down(renderer);
}

/// Pixels show in the view as far as they reach, and the rest is clear.
///
/// This holds for pixels new, again, larger than the view, and again at a size no frame wrote. The
/// last shows nothing. Draws don't show.
fn pixels_show_in_the_view() {
    let mut renderer = renderer(48, 32);
    let mut stores = Stores::default();
    let flat = flat_shader(&mut stores.shaders);
    let square = square(&mut stores.meshes);
    let mut draws = Draws::default();
    let huge = Mat4::from_scale(Vec3::splat(100.0));
    draws.push(square, flat, huge, Vec4::new(1.0, 1.0, 1.0, 1.0));
    let viewport = filling([48, 32]);
    let viewpoint = Viewpoint::default();
    let nothing = Draws::default();
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &nothing));
    let clear = frame_pixels(&mut renderer);
    // Each pixel its own, so that a pixel out of its place shows.
    let pattern = |[width, height]: [u32; 2]| -> Vec<u8> {
        let pixel = |i: u32| [(i * 7) as u8, (i * 13) as u8, (i * 29) as u8, 255];
        (0..width * height).flat_map(pixel).collect()
    };
    let small = pattern([16, 8]);
    let large = pattern([64, 40]);
    for (size, bytes) in [
        ([16, 8], Some(&small[..])),
        ([16, 8], None),
        ([64, 40], Some(&large[..])),
        ([20, 10], None),
    ] {
        let data = RenderData {
            pixels: Some(Pixels {
                size,
                bytes,
                at: [0, 0],
                shown: size,
            }),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        let frame = frame_pixels(&mut renderer);
        let expected = match size {
            [16, 8] => {
                let mut expected = clear.clone();
                for y in 0..8 {
                    let at = (y * 48 * 4) as usize;
                    let row = (y * 16 * 4) as usize;
                    expected[at..at + 64].copy_from_slice(&small[row..row + 64]);
                }
                expected
            }
            [64, 40] => region(&large, 64, [0, 0], [48, 32]),
            _ => clear.clone(),
        };
        let off = (frame.iter().zip(&expected)).filter(|&(&a, &b)| a.abs_diff(b) > 1);
        assert_eq!(
            off.count(),
            0,
            "{size:?} pixels, {}",
            bytes.map_or("again", |_| "new")
        );
    }
    shut_down(renderer);
}

/// Placed pixels show moved and scaled, cut off at the view's edges, and the rest is clear.
///
/// Moved at their own size, each pixel is its own exactly, also past the view's top left. Scaled,
/// a flat color fills the rect it's placed in.
fn placed_pixels_show_moved_and_scaled() {
    let mut renderer = renderer(48, 32);
    let mut stores = Stores::default();
    let viewport = filling([48, 32]);
    let viewpoint = Viewpoint::default();
    let nothing = Draws::default();
    render_without_ui(&mut renderer, stores.data(viewport, viewpoint, &nothing));
    let clear = frame_pixels(&mut renderer);
    let pixel = |i: u32| [(i * 7) as u8, (i * 13) as u8, (i * 29) as u8, 255];
    let pattern: Vec<u8> = (0..16 * 8).flat_map(pixel).collect();
    let flat: Vec<u8> = [200, 40, 90, 255].repeat(4 * 2);
    // Each case's bytes, size, top left and size shown.
    type Case<'a> = (&'a [u8], [u32; 2], [i32; 2], [u32; 2]);
    let cases: [Case; 3] = [
        (&pattern, [16, 8], [20, 10], [16, 8]),
        (&pattern, [16, 8], [-3, -2], [16, 8]),
        (&flat, [4, 2], [40, 6], [12, 6]),
    ];
    for (bytes, size, at, shown) in cases {
        let data = RenderData {
            pixels: Some(Pixels {
                size,
                bytes: Some(bytes),
                at,
                shown,
            }),
            ..stores.data(viewport, viewpoint, &nothing)
        };
        render_without_ui(&mut renderer, data);
        let frame = frame_pixels(&mut renderer);
        let mut expected = clear.clone();
        for y in 0..32_i32 {
            for x in 0..48_i32 {
                let [u, v] = [x - at[0], y - at[1]];
                if u < 0 || v < 0 || u >= shown[0] as i32 || v >= shown[1] as i32 {
                    continue;
                }
                // At their own size, texel for pixel; scaled, the color is flat.
                let texel = if shown == size {
                    (v as u32 * size[0] + u as u32) as usize * 4
                } else {
                    0
                };
                let at = (y as usize * 48 + x as usize) * 4;
                expected[at..at + 4].copy_from_slice(&bytes[texel..texel + 4]);
            }
        }
        let off = (frame.iter().zip(&expected)).filter(|&(&a, &b)| a.abs_diff(b) > 1);
        assert_eq!(off.count(), 0, "{size:?} pixels at {at:?}, shown {shown:?}");
    }
    shut_down(renderer);
}

/// What [`replaced_shaders_draw_from_the_next_frame`] writes as its shader, in the color `COLOR`
/// stands for, of no entity.
const REPLACED: &str = r#"
struct Vertex {
    float3 position;
};

struct Push {
    float4x4 clip_from_world;
    Vertex* vertices;
    float4x4* transforms;
};
[[vk::push_constant]] ConstantBuffer<Push> push;

[shader("vertex")]
float4 vertex_main(uint index: SV_VulkanVertexID, uint instance: SV_VulkanInstanceID)
    : SV_Position {
    float4 world = mul(push.transforms[instance], float4(push.vertices[index].position, 1.0));
    return mul(push.clip_from_world, world);
}

struct Targets {
    float4 color : SV_Target0;
    uint2 id : SV_Target1;
};

[shader("fragment")]
Targets fragment_main() {
    Targets out;
    out.color = COLOR;
    out.id = uint2(0, 0);
    return out;
}
"#;

/// A shader rewritten from red to green replaces its pipeline.
///
/// Earlier frames may still use the old pipeline. The next frame draws green, and validation sees
/// the old pipeline destroyed only once the GPU is done.
fn replaced_shaders_draw_from_the_next_frame() {
    const SIZE: u32 = 16;
    let mut renderer = renderer(SIZE, SIZE);
    let mut stores = Stores::default();
    let path = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("replaced-{}.slang", std::process::id()));
    let write = |color: &str| fs::write(&path, REPLACED.replace("COLOR", color));
    write("float4(1.0, 0.0, 0.0, 1.0)").expect("the shader's file");
    let shader = (stores.shaders)
        .add::<[f32; 3], ()>("replaced", &path, Blend::Opaque)
        .expect("a shader");
    let corners = [
        [-1.0, -1.0, 0.0],
        [1.0, -1.0, 0.0],
        [1.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0],
    ];
    let square = (stores.meshes)
        .add("square", &corners, &[0, 1, 2, 2, 3, 0])
        .expect("a mesh");
    let mut draws = Draws::default();
    draws.push(square, shader, Mat4::IDENTITY, ());
    let viewpoint = Viewpoint::default();
    let center = |renderer: &mut Renderer| pixel_at(&frame_pixels(renderer), SIZE, [SIZE / 2; 2]);
    // The square drawable first.
    settle(
        &mut renderer,
        &mut stores,
        filling([SIZE, SIZE]),
        viewpoint,
        &draws,
    );
    for frame in 0..6 {
        if frame == 3 {
            write("float4(0.0, 1.0, 0.0, 1.0)").expect("the shader's file");
            let compiled = stores.shaders.sources()[0].compile();
            (stores.shaders).replace(compiled.expect("the shader compiles again"));
        }
        let data = stores.data(filling([SIZE, SIZE]), viewpoint, &draws);
        render_without_ui(&mut renderer, data);
        // Reading back waits for the GPU, so not between the first frame and the replacement.
        match frame {
            0 => assert_eq!(center(&mut renderer), [255, 0, 0, 255], "red"),
            3 | 5 => assert_eq!(center(&mut renderer), [0, 255, 0, 255], "green"),
            _ => {}
        }
    }
    shut_down(renderer);
    let _ = fs::remove_file(&path);
}

/// A frame fills a pipeline cache, and a renderer started from the cache renders alike.
///
/// Validation stays silent. lavapipe's cache is a stub that holds nothing (Mesa's
/// lvp_pipeline_cache.c), so there the cache isn't seen to fill.
fn pipelines_go_through_the_cache() {
    const SIZE: u32 = 16;
    let cached = |data: &[u8]| {
        let settings = Settings {
            pipeline_cache: Some(data),
            ..settings(None)
        };
        Renderer::headless(vulkan(), &settings, SIZE, SIZE).expect("a renderer")
    };
    // A triangle, which takes a pipeline of its own.
    let frame = |renderer: &mut Renderer| {
        let mut stores = Stores::default();
        let flat = flat_shader(&mut stores.shaders);
        let corners = [[-0.5, -0.5, 0.0], [0.5, -0.5, 0.0], [0.0, 0.5, 0.0]];
        let triangle = (stores.meshes)
            .add("triangle", &corners, &[0, 1, 2])
            .expect("a mesh");
        let mut draws = Draws::default();
        let orange = Vec4::new(0.9, 0.4, 0.1, 1.0);
        draws.push(triangle, flat, Mat4::IDENTITY, orange);
        settle(
            renderer,
            &mut stores,
            filling([SIZE, SIZE]),
            Viewpoint::default(),
            &draws,
        );
        frame_pixels(renderer)
    };
    let mut first = cached(&[]);
    let made = first.pipeline_cache().expect("the cache's data");
    let made = made.expect("a cache");
    let pixels = frame(&mut first);
    let filled = first.pipeline_cache().expect("the cache's data");
    let filled = filled.expect("a cache");
    if !first.gpu_name().contains("llvmpipe") {
        assert!(
            filled.len() > made.len(),
            "the cache holds {} bytes once the triangle's pipeline is made, as it did before",
            filled.len()
        );
    }
    let mut second = cached(&filled);
    assert_eq!(frame(&mut second), pixels);
    shut_down(first);
    shut_down(second);
}

/// Engine shaders whose pipelines the renderer makes at its start draw as those a frame makes.
///
/// The frame brings them in another order than the start named them, with a game's shader among
/// them, and one the start made never comes.
fn pipelines_made_at_the_start_draw_alike() {
    const SIZE: u32 = 48;
    let drawn = |shaders: &[&str]| {
        let settings = Settings {
            shaders,
            ..settings(None)
        };
        let mut renderer =
            Renderer::headless_on(&harness::instance(), &settings, SIZE, SIZE).expect("a renderer");
        let mut stores = Stores::default();
        let square = model_square(&mut stores.meshes);
        let flat = flat_shader(&mut stores.shaders);
        let triangle = [[-0.5, -0.5, 0.0], [0.5, -0.5, 0.0], [0.0, 0.5, 0.0]];
        let triangle = (stores.meshes)
            .add("triangle", &triangle, &[0, 1, 2])
            .expect("a mesh");
        let mut draws = Draws::default();
        let at = |x: f32, y: f32| Mat4::from_translation(Vec3::new(x, y, 0.0));
        let modes = [
            AlphaMode::Blend,
            AlphaMode::Opaque,
            AlphaMode::Mask { cutoff: 0.5 },
        ];
        for (alpha, x) in modes.into_iter().zip([-1.0, 0.0, 1.0]) {
            let material = stores.materials.add(&Material {
                base_color: Vec4::new(0.9, 0.5, 0.2, 0.7),
                alpha,
                unlit: true,
                ..Material::default()
            });
            let (materials, shaders) = (&stores.materials, &mut stores.shaders);
            let draw = MeshDraw::with_material(square, material, materials, shaders);
            draws.push_draw(at(x, 0.5), &draw, 0);
        }
        draws.push(
            triangle,
            flat,
            at(-0.5, -0.5),
            Vec4::new(0.1, 0.4, 0.9, 1.0),
        );
        draws.push_sprite(at(0.5, -0.5), Sprite::default());
        let viewpoint = Viewpoint {
            projection: Projection::Orthographic {
                height: 3.0,
                near: -1.0,
                far: 1.0,
            },
            ..Viewpoint::default()
        };
        settle(
            &mut renderer,
            &mut stores,
            filling([SIZE, SIZE]),
            viewpoint,
            &draws,
        );
        let pixels = frame_pixels(&mut renderer);
        shut_down(renderer);
        pixels
    };
    let late = drawn(&[]);
    let (pixels, _) = late.as_chunks::<4>();
    assert!(pixels.iter().any(|&pixel| pixel != pixels[0]), "drawn");
    let early = drawn(&["panel", "model", "model masked", "model blended"]);
    assert!(early == late, "the frames differ");
}

/// A renderer asked to capture doesn't start without RenderDoc's layer.
///
/// The tests turn that layer off with every implicit layer.
fn capturing_needs_renderdoc() {
    let settings = Settings {
        capture: NonZeroU64::new(1),
        ..settings(None)
    };
    let error = (Renderer::headless(vulkan(), &settings, 16, 16).err())
        .expect("a renderer that can't capture doesn't start");
    assert_eq!(error.code(), codes::RENDERER_NO_RENDERDOC, "{error:#}");
}

/// Compares `renderer`'s last frame with reference image `name`, shutting it down as [`shut_down`]
/// does.
fn check(mut renderer: Renderer, name: &str, width: u32, height: u32) {
    let pixels = renderer
        .read_back()
        .expect("the frame's pixels")
        .expect("a headless renderer's frame can be read back");
    shut_down(renderer);
    compare(name, width, height, &pixels);
}

/// Drops `renderer`, and checks that validation reported nothing.
fn shut_down(renderer: Renderer) {
    let validation = renderer.validation();
    drop(renderer);
    harness::check(&validation);
}

/// Compares RGBA8 `pixels` with reference image `name`, allowing for GPUs.
///
/// A pixel matches within 16 a channel, and 1 in 100 may not match. A mismatch writes
/// `<name>-<process ID>.actual.png` in `CARGO_TARGET_TMPDIR`.
fn compare(name: &str, width: u32, height: u32, pixels: &[u8]) {
    let reference = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/references")
        .join(format!("{name}.png"));
    if std::env::var_os("GG_UPDATE_REFERENCES").is_some_and(|value| value == "1") {
        write_png(&reference, width, height, pixels);
        println!("wrote {}", reference.display());
        return;
    }
    let (reference_size, expected) = read_png(&reference);
    assert_eq!(
        reference_size,
        [width, height],
        "{name}'s reference is a different size"
    );
    let mismatched = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(expected.as_chunks::<4>().0)
        .filter(|(got, want)| got.iter().zip(*want).any(|(&a, &b)| a.abs_diff(b) > 16))
        .count();
    let allowed = (width * height) as usize / 100;
    if mismatched > allowed {
        let actual = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("{name}-{}.actual.png", std::process::id()));
        write_png(&actual, width, height, pixels);
        panic!(
            "{mismatched} pixels differ from {name}'s reference, more than the {allowed} allowed; \
             the output is at {}",
            actual.display()
        );
    }
}

fn read_png(path: &Path) -> ([u32; 2], Vec<u8>) {
    let file = File::open(path).unwrap_or_else(|error| {
        panic!(
            "can't open {}: {error}; GG_UPDATE_REFERENCES=1 writes it",
            path.display()
        )
    });
    let mut reader = png::Decoder::new(std::io::BufReader::new(file))
        .read_info()
        .expect("a PNG");
    let mut pixels = vec![
        0;
        reader
            .output_buffer_size()
            .expect("a PNG's size fits in memory")
    ];
    let info = reader.next_frame(&mut pixels).expect("the PNG's pixels");
    assert_eq!(
        (info.color_type, info.bit_depth),
        (png::ColorType::Rgba, png::BitDepth::Eight),
        "references are 8-bit RGBA"
    );
    pixels.truncate(info.buffer_size());
    ([info.width, info.height], pixels)
}

fn write_png(path: &Path, width: u32, height: u32, pixels: &[u8]) {
    let file = File::create(path).expect("a file for the image");
    let mut encoder = png::Encoder::new(BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .and_then(|mut writer| writer.write_image_data(pixels))
        .expect("the image written");
}
