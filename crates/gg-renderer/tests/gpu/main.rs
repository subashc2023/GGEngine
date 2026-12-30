//! GPU tests against reference images, on the loader's GPU (lavapipe in Linux CI).
//!
//! The tests' main turns off the loader's implicit layers before any thread exists. It then runs
//! the tests whose names contain a non-flag argument, or all of them if there is none. Renderers
//! share an instance, except in tests of how one is made. `GG_UPDATE_REFERENCES=1` writes each
//! output as its new reference.

// For setting the environment; see the SAFETY comment.
#![allow(unsafe_code)]
#![allow(clippy::let_underscore_must_use, reason = "tests discard freely")]

// For the code `#[derive(ShaderData)]` writes, which names `::gg_engine`.
extern crate gg_renderer as gg_engine;

mod antialiasing;
mod bounce_light;
mod canvas_ui;
mod cycles;
mod fog_glass;
mod lamps;
mod layers;
mod lighting_sky;
mod occlusion_reflections;
mod path_tracing;
mod post;
mod retrace;
mod shadows;
mod soft_lights;
mod streaming;
mod support;
mod views_misc;

use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::Ordering;

use gg_gpu::harness::{self, Tests};
use support::on_lavapipe;

/// Tests that lavapipe skips, by how their names start: whole, each takes from one to twelve minutes
/// on one of its threads, and shorter ones run the same shaders there. The gates run them on a GPU.
const TOO_LONG_ON_LAVAPIPE: &[&str] = &[
    "a_dielectrics_specular_color_matches_paths_traced walking",
    "a_kept_view_is_drawn_again_once_it_would_differ",
    "a_still_blurred_view_is_kept_and_goes_on_as_if_drawn by meshlets",
    "bounce_light_cornell_box_color_bleed_and_energy",
    "bounce_light_covered_glossy_floor_and_open_mirror_specular",
    "bounce_light_emissive_only_cornell_box_lights_without_direct_lights",
    "bounce_light_extreme_spacing_fp16_no_nan_or_inf walking",
    "bounce_light_fills_a_sunlit_room_as_paths_do",
    "bounce_light_fogs_at_once_what_something_hid walking",
    "bounce_light_follows_a_light_that_turns_on",
    "bounce_light_hides_fog_in_a_room_as_bright_all_round",
    "bounce_light_normal_mapped_wall_no_dark_bias_artifacts walking",
    "bounce_light_of_a_finely_textured_glow_is_even walking",
    "bounce_light_of_a_lamp_passes_its_own_bulb",
    "bounce_light_of_a_room_comes_back_with_it",
    "bounce_light_scrolled_in_probes_fade_in",
    "bounce_light_single_sided_slab_neither_blots_nor_leaks",
    "bounce_light_solid_glass_transmits_without_blackout",
    "bounce_light_static_scene_pixel_percentile_stability",
    "bounce_light_takes_the_sky_a_court_sees",
    "clearcoats_match_paths_traced walking",
    "lit_particles_show_the_light_that_reaches_them walking",
    "metal_in_a_mirror_reflects_what_stands_before_it walking",
    "occlusion_keeps_an_even_rooms_edges_and_darkens_a_black_boxs_foot walking",
    "rough_reflections_follow_what_moves",
    "rough_reflections_match_paths_traced",
    "sheens_match_paths_traced walking",
];

/// Runs `test` as `name`, unless it's one of [`TOO_LONG_ON_LAVAPIPE`] there.
fn run(tests: &mut Tests, name: &str, test: fn()) {
    tests.run(name, || {
        let long = TOO_LONG_ON_LAVAPIPE
            .iter()
            .any(|long| name.starts_with(long));
        if long && on_lavapipe() {
            harness::skip("it takes minutes on lavapipe, and shorter tests run its shaders");
        } else {
            test();
        }
    });
}

/// Runs each test by name, keeping the bare function name without its module prefix.
macro_rules! run {
    ($tests:ident $(, $module:ident :: $test:ident)+ $(,)?) => {
        $(run(&mut $tests, stringify!($test), $module::$test);)+
    };
    ($tests:ident by meshlets $(, $module:ident :: $test:ident)+ $(,)?) => {
        $(run(&mut $tests, &format!("{} by meshlets", stringify!($test)), $module::$test);)+
    };
    ($tests:ident walking hierarchies $(, $module:ident :: $test:ident)+ $(,)?) => {
        $(run(&mut $tests, &format!("{} walking hierarchies", stringify!($test)), $module::$test);)+
    };
}

/// Probes the GPU's upload path and runs the upload tests only when the filters can match one.
macro_rules! run_uploading {
    ($tests:ident $(, $module:ident :: $test:ident)+ $(,)?) => {
        const UPLOAD_TEST_NAMES: &[&str] = &[$(
            concat!(stringify!($test), " uploading by transfer queue"),
            concat!(stringify!($test), " uploading by host image copy"),
            concat!(stringify!($test), " uploading by graphics queue")
        ),+];
        if $tests.matches_any(UPLOAD_TEST_NAMES) {
            let path = support::renderer(1, 1).upload_path();
            $(
                $tests.run(&format!("{} uploading by {}", stringify!($test), path), || {
                    $module::$test(path);
                });
            )+
        }
    };
}

fn main() -> ExitCode {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("logs");
    // SAFETY: no other thread exists yet.
    let log = unsafe { harness::begin("renderer-gpu-tests", &dir) };

    let mut tests = Tests::from_args();
    run!(
        tests,
        canvas_ui::ui_matches_its_reference,
        canvas_ui::sprites_match_their_reference,
        canvas_ui::kept_sprites_draw_as_sprites_between_ticks,
        canvas_ui::lit_sprites_shade_by_their_normals_and_surfaces,
        canvas_ui::lit_sprite_bevels_stay_steady_and_subrects_do_not_bleed,
        canvas_ui::soft_edges_over_black_pixels_draw_without_rims,
        canvas_ui::a_settling_camera_filters_shared_tile_edges,
        canvas_ui::glowing_tile_edges_fade_without_flashing,
        canvas_ui::minified_cells_filter_the_drawn_pixel_inside_each,
        canvas_ui::cut_sprites_write_depth_and_cut_out,
        canvas_ui::batches_match_their_reference,
        canvas_ui::circles_match_their_reference,
        canvas_ui::small_shapes_keep_their_light_as_they_move,
        canvas_ui::panels_match_their_reference,
        canvas_ui::a_panel_shows_through_its_mask_once_that_has_streamed,
        canvas_ui::r8_mask_texture_renders_with_mipmaps_and_quarter_memory,
        canvas_ui::text_matches_its_reference,
        canvas_ui::text_effects_match_their_reference,
        canvas_ui::the_canvas_matches_its_reference,
        canvas_ui::the_canvas_shows_its_colors_under_any_tonemapper,
        canvas_ui::outlines_match_their_reference,
        canvas_ui::an_outline_rings_its_whole_shape_whatever_is_in_front,
        post::tonemappers_match_their_reference,
        post::colors_past_a_half_float_show_as_its_brightest,
        post::bloom_spreads_light_round_what_is_bright_and_no_further,
        post::a_lone_bright_pixel_blooms_less_than_a_square_of_its_light,
        post::color_grading_transforms_as_it_says,
        post::dithering_keeps_a_gradients_mean_and_breaks_its_bands,
        post::a_translucent_canvas_is_dithered_without_a_tonemapper,
        post::dark_shades_have_no_bands,
        post::black_stays_0_whatever_the_display_is_set_to,
        post::hdr_keeps_sdrs_mid_tones_and_rolls_highlights_off_to_its_peak,
        post::color_visions_part_confused_colors_and_keep_grays,
        post::brightness_bends_the_mid_tones_alone,
        post::a_view_blur_is_a_soft_defocus,
        post::a_still_blurred_view_is_kept_and_goes_on_as_if_drawn,
        post::a_kept_view_is_drawn_again_once_it_would_differ,
        post::an_hdr_output_shows_outlines_and_ui_and_reads_back_sdr,
        post::exposure_adapts_frame_by_frame_from_a_bright_view_to_a_dark_one,
        post::exposure_meters_between_its_percentiles,
        post::a_viewports_exposure_adapts_apart_from_the_games_own,
        post::an_exposure_jump_under_antialiasing_leaves_no_ghost,
        post::a_sprites_new_frame_under_antialiasing_leaves_no_ghost,
        post::a_still_cut_sprite_settles_under_antialiasing,
        post::a_hopping_cut_sprite_lands_without_a_ghost,
        post::a_cut_sprites_new_cell_under_antialiasing_leaves_no_ghost,
        post::a_moving_pixel_art_cut_sprite_glides_without_flicker_under_taa,
        post::auto_exposed_frames_match_their_reference,
        post::auto_exposure_does_not_cycle_on_a_histogram_bin_boundary,
        post::auto_exposure_meters_only_lit_pixels,
        post::depth_of_field_blurs_what_is_off_its_focus,
        post::tilt_shift_blurs_the_rows_past_its_band,
        post::depth_of_field_spreads_bright_points_into_even_discs,
        post::motion_blur_smears_what_moves_and_the_turning_camera,
        post::lenses_vignette_fringe_and_grain_the_view,
        views_misc::shaders_read_the_frames_data,
        lighting_sky::lights_shade_as_the_brdf_defines,
        lighting_sky::back_faces_flip_their_normal_maps,
        lighting_sky::lit_spheres_match_their_reference,
        lighting_sky::many_lights_match_their_reference,
        lighting_sky::cluster_cap_keeps_brightest_lights_deterministically,
        lighting_sky::a_uniform_sky_lights_white_as_itself,
        lighting_sky::the_sky_shows_each_way_behind_the_world,
        lighting_sky::sky_lit_spheres_match_their_reference,
        lighting_sky::coarse_smooth_spheres_pass_the_white_furnace,
    );
    cycles::run_cornell_boxes(&mut tests, "");
    run!(
        tests,
        cycles::paths_traced_under_the_sky_match_cycles,
        cycles::paths_traced_find_the_sun_of_a_bright_sky,
        cycles::the_rasters_lights_match_cycles_in_the_cornell_box,
        path_tracing::path_traced_ground_shades_as_its_brdf,
        path_tracing::path_traced_sky_light_is_drawn_toward_a_bright_patch,
        path_tracing::path_traced_sunlight_matches_the_rasters,
        lamps::a_point_lights_shadows_match_paths_on_every_face,
        lamps::a_spots_shadow_matches_paths,
        soft_lights::a_lamps_penumbrae_match_paths,
        soft_lights::a_suns_penumbrae_match_paths,
        soft_lights::a_lamps_highlights_match_paths,
        path_tracing::the_rasters_sky_light_matches_paths_traced,
        path_tracing::the_rasters_sky_light_matches_paths_traced_at_grazing,
        path_tracing::the_rasters_sky_reflections_of_a_hazy_horizon_match_paths_traced,
        path_tracing::the_rasters_sky_light_under_taa_matches_paths_traced,
        path_tracing::a_windows_reflection_under_taa_streaks_as_the_paths_do,
        fog_glass::the_rasters_glass_matches_paths_traced,
        fog_glass::the_rasters_solid_glass_bends_light_as_paths_traced_do,
        fog_glass::the_rasters_frosted_glass_blurs_as_paths_traced_do,
        fog_glass::the_rasters_glass_passes_sunlight_as_paths_traced_do,
        path_tracing::path_traced_light_leaves_the_rasters_passes_alone,
        path_tracing::path_traced_light_accumulates_until_the_view_moves,
        path_tracing::path_traced_light_outlives_its_buffers_shrinking,
        path_tracing::path_traced_block_summation_matches_across_frame_splits,
        path_tracing::path_traced_scene_follows_a_floating_origin_rebase,
        path_tracing::path_traced_masks_cover_as_the_raster_draws_them,
        path_tracing::path_traced_micromaps_change_no_pixel,
        fog_glass::path_traced_glass_passes_its_share_of_whats_behind,
        fog_glass::path_traced_sunlight_passes_through_glass,
        fog_glass::rough_glass_vanishes_in_a_uniform_sky,
        fog_glass::clearcoats_vanish_in_a_uniform_sky,
        fog_glass::cloth_vanishes_in_a_uniform_sky,
        fog_glass::a_sheen_shares_light_alike_either_way,
        fog_glass::clearcoats_and_normal_maps_vanish_in_a_uniform_sky,
        fog_glass::clearcoats_dim_the_light_from_below_them,
        fog_glass::sheens_dim_the_light_from_below_them,
        fog_glass::a_clearcoat_over_black_shows_black_plastics_own_coat,
        fog_glass::rough_solid_glass_at_ior_one_vanishes_without_nan,
        fog_glass::normal_mapped_rough_glass_does_not_leak_front_light,
        fog_glass::nested_solid_glass_preserves_outer_absorption_and_relative_ior,
        fog_glass::glass_dims_a_lamp_inside_it_once,
        fog_glass::path_traced_fog_scatters_as_its_integral_says,
        fog_glass::path_traced_blends_cover_as_their_alpha,
        views_misc::path_traced_tints_show_as_the_rasters,
        views_misc::emissive_draws_add_to_their_emission_when_drawn_and_traced,
        path_tracing::path_traced_emitters_in_rough_reflections_converge,
        path_tracing::a_lamp_gives_its_intensity_whatever_its_bulb,
        path_tracing::a_lamps_sphere_stays_hidden_behind_clear_glass,
        path_tracing::coincident_light_and_emitter_produce_no_nan,
        path_tracing::path_traced_keeps_picks_and_outline_working,
        path_tracing::unified_nee_matches_lights_emitters_and_sky_together,
        path_tracing::many_emitters_build_deterministically_and_refit,
        path_tracing::path_traced_skinned_mesh_follows_animated_pose,
        path_tracing::walked_skinned_mesh_follows_animated_pose,
        path_tracing::path_traced_light_is_even_where_a_normal_map_turns_from_the_view,
        path_tracing::metal_turned_from_the_view_reflects_no_sky,
        path_tracing::the_rasters_sky_light_on_bumps_matches_paths_traced,
        path_tracing::the_rasters_sky_reflections_on_bumps_under_taa_match_paths_traced,
        path_tracing::the_rasters_sky_reflections_on_bumps_match_paths_traced,
        bounce_light::bounce_light_cornell_box_color_bleed_and_energy,
        bounce_light::gathered_bounce_light_in_the_cornell_box_matches_paths,
        bounce_light::bounce_light_emissive_only_cornell_box_lights_without_direct_lights,
        bounce_light::bounce_light_static_scene_pixel_percentile_stability,
        bounce_light::bounce_light_extreme_spacing_fp16_no_nan_or_inf,
        bounce_light::bounce_light_bright_specular_and_emissive_firefly_resistance,
        bounce_light::bounce_light_of_a_lamp_passes_its_own_bulb,
        bounce_light::bounce_light_solid_glass_transmits_without_blackout,
        bounce_light::bounce_light_follows_floating_origin_rebase,
        bounce_light::bounce_light_of_a_room_comes_back_with_it,
        bounce_light::bounce_light_fills_a_sunlit_room_as_paths_do,
        bounce_light::occlusion_keeps_an_even_rooms_edges_and_darkens_a_black_boxs_foot,
        bounce_light::bounce_light_takes_the_sky_a_court_sees,
        bounce_light::bounce_light_hides_fog_in_a_room_as_bright_all_round,
        bounce_light::bounce_light_fogs_at_once_what_something_hid,
        bounce_light::lit_particles_show_the_light_that_reaches_them,
        bounce_light::bounce_light_follows_a_light_that_turns_on,
        bounce_light::bounce_light_scrolled_in_probes_fade_in,
        bounce_light::bounce_light_single_sided_slab_neither_blots_nor_leaks,
        bounce_light::bounce_light_normal_mapped_wall_no_dark_bias_artifacts,
        bounce_light::bounce_light_of_a_finely_textured_glow_is_even,
        bounce_light::bounce_light_covered_glossy_floor_and_open_mirror_specular,
        bounce_light::metal_in_a_mirror_reflects_what_stands_before_it,
        bounce_light::bounce_light_skyless_rough_metal_receives_specular_bounce,
        lighting_sky::specular_glossiness_shades_as_its_metallic_roughness_equal,
        lighting_sky::a_skys_sun_lights_once,
        lighting_sky::image_sky_sun_lights_on_its_first_showing_frame,
        lighting_sky::a_skys_bright_cloud_isnt_its_sun,
        lighting_sky::a_starry_sky_has_no_sun,
        lighting_sky::a_turned_sky_shows_and_lights_as_its_image_turned,
        lighting_sky::a_sky_turned_every_frame_lights_by_its_sun,
        lighting_sky::rotated_sky_matches_prerotated_across_spheres_fog_and_refraction,
        lighting_sky::sky_none_sky_transition_releases_and_rebuilds_cleanly,
        lighting_sky::multi_wg_sun_search_handles_tiny_seam_and_pole_skies,
        lighting_sky::atmospheres_match_their_references,
        lighting_sky::the_suns_disk_shows_the_transmittance,
        lighting_sky::the_haze_dims_and_lights_what_is_far,
        lighting_sky::the_skys_light_falls_smoothly_through_dusk,
        lighting_sky::an_image_sky_renders_as_it_did_before_an_atmosphere,
        occlusion_reflections::ambient_occlusion_darkens_the_skys_light_near_what_hides_it,
        occlusion_reflections::ambient_occlusion_leaves_the_lights_alone,
        occlusion_reflections::ambient_occlusion_darkens_what_comes_into_view_in_the_second_pass,
        occlusion_reflections::ambient_occlusion_averages_its_noise_away,
        occlusion_reflections::ambient_occlusion_holds_to_the_world_as_the_view_pans,
        occlusion_reflections::ambient_occlusion_leaves_no_trail_behind_what_moves,
        occlusion_reflections::ambient_occlusion_at_half_size_darkens_the_skys_light_near_what_hides_it,
        occlusion_reflections::ambient_occlusion_at_half_size_holds_to_the_world_as_the_view_pans,
        occlusion_reflections::specular_occlusion_dims_the_skys_reflection_by_the_way_to_the_eye,
        occlusion_reflections::reflections_mirror_what_the_view_shows,
        occlusion_reflections::reflections_follow_an_exposures_jump,
        occlusion_reflections::reflections_mirror_what_lights_light_under_a_dark_sky,
        occlusion_reflections::reflections_leave_what_they_dont_take_as_it_is,
        occlusion_reflections::reflections_mirror_about_the_shading_normal,
        occlusion_reflections::reflections_blur_in_place_at_any_view_size,
        occlusion_reflections::a_rough_reflection_slides_with_the_view,
        occlusion_reflections::a_rough_balls_reflection_holds_still_as_the_view_turns,
        occlusion_reflections::a_rough_reflection_takes_in_its_own_surface_alone,
        occlusion_reflections::a_rough_reflection_of_a_bright_light_spreads_little_wider,
        occlusion_reflections::a_reflection_keeps_its_light_beside_what_is_too_rough,
        occlusion_reflections::normals_images_show_as_normals,
        occlusion_reflections::the_back_depth_holds_closed_meshes_far_sides,
        occlusion_reflections::a_balls_hidden_side_shows_in_the_floor,
        occlusion_reflections::rays_go_on_past_what_they_pass_behind,
        occlusion_reflections::a_ray_into_a_balls_outline_takes_its_colors,
        occlusion_reflections::the_traced_reflection_is_unblurred,
        occlusion_reflections::reflection_rays_tell_why_a_ray_misses,
        occlusion_reflections::reflections_forget_kept_colors_at_a_cut,
        occlusion_reflections::reflections_drop_the_colors_of_what_has_gone,
        occlusion_reflections::reflections_trace_in_a_skyless_bounce_lit_room,
        occlusion_reflections::rough_normal_mapped_curved_reflections_stay_finite_and_bounded,
        occlusion_reflections::rough_reflections_do_not_bleed_across_parallel_heights,
        occlusion_reflections::reflections_and_ao_follow_moving_scene_objects,
        layers::clearcoats_match_paths_traced,
        layers::a_dielectrics_specular_color_matches_paths_traced,
        layers::sheens_match_paths_traced,
        layers::leaves_match_paths_traced,
        occlusion_reflections::rough_reflections_match_paths_traced,
        occlusion_reflections::rough_reflections_follow_what_moves,
        occlusion_reflections::rt_reflections_show_geometry_behind_the_camera,
        occlusion_reflections::rt_reflections_fill_disocclusion_behind_foreground_occluder,
        occlusion_reflections::rt_reflections_show_whats_past_the_screens_reach,
        occlusion_reflections::rt_reflections_shadow_what_the_shadow_maps_dont_hold,
        occlusion_reflections::rt_reflections_through_many_panes_find_no_sky,
        occlusion_reflections::rt_reflections_leave_matte_surfaces_unchanged,
        occlusion_reflections::rt_reflections_mirror_floor_has_no_ao_contact_halo,
        occlusion_reflections::reflections_in_fog_are_not_double_fogged_and_match_rt,
        occlusion_reflections::rt_reflections_use_ray_cone_mip_lod_and_regularize_hit_roughness,
        occlusion_reflections::rt_reflections_shade_more_than_256_off_frustum_point_lights,
        lighting_sky::views_show_parts_of_shading_and_images_in_place_of_light,
        lighting_sky::a_part_of_shading_shows_no_particles_and_unlit_draws_as_unlit_materials,
        lighting_sky::the_light_shows_as_what_surfaces_diffuse_and_what_they_reflect,
        lighting_sky::a_small_smooth_balls_highlight_holds_as_it_moves_within_a_pixel,
        lighting_sky::a_masked_textures_coverage_holds_as_it_shrinks,
        lighting_sky::a_bumpy_planes_highlight_holds_as_it_shrinks,
        fog_glass::fog_dims_and_lights_as_its_integral_says,
        fog_glass::fog_of_no_density_or_opacity_changes_nothing,
        fog_glass::fogged_scenes_match_their_reference,
        fog_glass::fog_takes_the_suns_shadows,
        fog_glass::fog_under_a_roof_takes_none_of_the_skys_light,
        fog_glass::far_fog_past_volume_reach_carries_covered_sky_share,
        fog_glass::a_slot_lets_in_less_of_the_sky_than_the_open,
        fog_glass::volumetric_fog_settles_in_a_still_view,
        fog_glass::volumetric_fog_holds_a_shadows_edge_in_a_still_view,
        fog_glass::the_viewport_turning_keeps_the_fog_and_occlusion_histories,
        fog_glass::lamps_light_the_fog_round_them,
        fog_glass::a_sprite_fogs_as_what_is_behind_it,
        shadows::shadows_fall_where_their_casters_put_them,
        fog_glass::the_rasters_solid_glass_absorbs_the_sunlight_it_passes,
        fog_glass::the_rasters_glass_reflects_what_the_view_shows,
        fog_glass::the_rasters_glass_reflects_whats_behind_the_camera,
        fog_glass::smooth_glass_reflection_stays_sharp_and_respects_indoor_probes,
        fog_glass::glass_reflections_and_refracted_sky_in_fog_match_single_fog,
        fog_glass::what_blends_splits_at_the_rasters_nearest_glass,
        streaming::culling_keeps_what_each_view_sees,
        streaming::the_scene_draws_as_draws_do,
        streaming::occlusion_culling_draws_what_shows,
        streaming::occlusion_culling_draws_what_shows_with_ambient_occlusion,
        streaming::what_blends_goes_over_what_is_opaque_behind_it_in_any_order,
        shadows::shadows_hold_still_as_the_view_moves,
        shadows::surfaces_cast_no_shadows_on_themselves,
        shadows::thin_walls_let_no_sun_through_their_joints,
        shadows::multi_lod_spheres_cast_no_shadows_on_themselves,
        shadows::shadowed_models_match_their_reference,
        shadows::sprites_cast_and_take_shadows,
        shadows::shadow_maps_wait_for_a_caster,
        lamps::a_lamp_leaks_no_light_past_a_thin_wall,
        lamps::a_lamp_shines_through_the_bulb_inside_its_sphere,
        lamps::lamps_keep_their_shadows_until_a_caster_moves,
        lamps::lamps_past_the_atlass_room_cast_no_shadows,
        lamps::a_lamps_tiles_follow_the_pixels_that_cut_a_caster,
        lamps::lamps_that_wait_their_turn_read_their_own_tiles,
        lamps::a_shadows_edge_crosses_a_lamps_faces_unbroken,
        lamps::a_lamps_shadow_falls_through_the_fog,
        shadows::large_things_cast_past_the_shadows_reach,
        shadows::low_shadows_leave_out_what_is_too_small_to_show,
        shadows::kept_shadows_show_as_fresh_ones_while_the_view_moves,
        shadows::kept_shadows_follow_what_moves,
        shadows::kept_shadows_take_in_what_comes_to_hold_still,
        shadows::kept_shadows_follow_a_skin,
        shadows::kept_shadows_are_drawn_afresh_when_all_may_have_changed,
        shadows::kept_shadows_are_drawn_each_frame_under_a_games_shader,
        shadows::a_kept_shadow_map_shows_by_its_name,
        shadows::a_cut_sprites_shadow_is_the_same_at_any_render_scale,
        canvas_ui::lines_match_their_reference,
        canvas_ui::lines_show_whole_over_faces_they_lie_on,
        canvas_ui::lines_keep_their_width_at_any_render_scale,
        canvas_ui::grids_match_their_reference,
        views_misc::views_match_their_reference,
        views_misc::views_read_back_as_they_render,
        views_misc::pixels_show_in_the_view,
        views_misc::placed_pixels_show_moved_and_scaled,
        views_misc::a_view_in_the_ui_matches_its_reference,
        views_misc::replaced_shaders_draw_from_the_next_frame,
        views_misc::pipelines_go_through_the_cache,
        views_misc::what_shows_next_has_its_pipelines_made,
        views_misc::pipelines_made_at_the_start_draw_alike,
        views_misc::layers_draw_plain_until_their_pipelines_are_made,
        views_misc::capturing_needs_renderdoc,
        views_misc::forward_equal_depth_reuse_shares_depth_and_handles_discards,
        views_misc::interleaved_mirrored_opaque_draws_coalesce_into_two_draws,
        shadows::large_triangle_quad_routes_forward_beside_dense_meshlet_sphere,
        fog_glass::behind_glass_mip_pyramid_builds_only_for_rough_glass,
        views_misc::depth_matches_its_reference,
        views_misc::levels_of_detail_match_their_reference,
        views_misc::models_match_their_reference,
        views_misc::tinted_models_match_their_reference,
        views_misc::skinned_meshes_move_with_their_joints,
        views_misc::skinned_limbs_write_per_vertex_motion,
        views_misc::particles_match_their_reference,
        views_misc::particles_stretch_along_their_motion,
        views_misc::particles_fade_where_they_meet_what_is_opaque,
        views_misc::mixed_textures_match_their_reference,
        views_misc::picks_answer_what_their_frame_drew,
        views_misc::picks_wait_through_frames_that_read_none,
        views_misc::picks_see_through_the_grid,
        views_misc::a_scaled_view_upscales_under_its_canvas,
        views_misc::a_scaled_view_samples_textures_as_at_its_own_size,
        views_misc::a_scaled_view_is_sharpened_within_its_neighbors,
        streaming::removed_assets_draw_nothing_or_their_stand_in,
        streaming::removed_materials_fall_back_to_default_and_reuse_rows,
        streaming::removed_and_replaced_meshlet_meshes_reuse_table_slots,
        streaming::removed_textures_reuse_bindless_slots_and_keep_kind_stand_ins,
        streaming::a_reserved_written_texture_shows_its_stand_in_until_its_first_write,
        streaming::a_sky_streams_before_what_queued_ahead_of_it,
        streaming::frame_draws_that_dont_fit_draw_nothing,
        streaming::scene_instances_that_dont_fit_draw_nothing,
        streaming::indices_past_the_bindless_set_read_its_first_slot,
        antialiasing::antialiasing_smooths_edges_frame_by_frame,
        antialiasing::antialiasing_follows_what_moves,
        antialiasing::antialiasing_keeps_a_rounded_edge_smooth_as_the_view_circles_it,
        antialiasing::a_far_scene_draws_as_at_the_origin_through_its_origins_move,
        antialiasing::antialiasing_leaves_no_trail,
        antialiasing::antialiasing_steadies_what_is_thinner_than_a_pixel,
        antialiasing::antialiasing_settles_without_a_jump_once_the_view_stops,
        antialiasing::antialiasing_forgets_its_history_at_a_cut,
        antialiasing::a_view_that_stops_antialiasing_lets_its_history_go,
        antialiasing::antialiasing_keeps_still_dark_colors_as_drawn,
        antialiasing::antialiasing_leaves_no_trail_behind_dark_specks,
        antialiasing::antialiasing_steadies_what_is_thinner_than_a_pixel_as_the_view_moves,
        antialiasing::antialiasing_leaves_no_trail_behind_what_crosses_flickering_pixels,
        antialiasing::antialiasing_keeps_no_ghost_of_what_blinks_in_a_still_view,
        antialiasing::antialiasing_upscales_edges_frame_by_frame,
        antialiasing::antialiasing_upscaling_steadies_what_is_thinner_than_a_pixel,
        antialiasing::antialiasing_upscaling_leaves_no_trail,
        antialiasing::antialiasing_upscaling_keeps_its_history_at_the_views_size,
        antialiasing::antialiasing_upscaling_makes_no_upscaled_colors,
        antialiasing::a_view_drawn_smaller_to_keep_to_its_time_keeps_its_history,
        antialiasing::reflections_mirror_the_whole_view_under_antialiasing_upscaling,
        antialiasing::depth_of_field_blurs_alike_under_antialiasing_upscaling,
        antialiasing::motion_blur_smears_alike_under_antialiasing_upscaling,
        antialiasing::antialiasing_keeps_hdr_blue_and_thin_bars_steady_under_exposure_ramp,
        antialiasing::antialiasing_steadies_glossy_thin_edges_under_a_non_uniform_sky,
        antialiasing::antialiasing_steadies_bounce_lit_thin_bars,
        antialiasing::antialiasing_leaves_no_trail_behind_blended_models_and_lines,
        antialiasing::antialiasing_steadies_still_glass_and_blended_detail,
        antialiasing::antialiasing_settles_smoothly_after_camera_stops_on_scene_glass_and_highlights,
        antialiasing::antialiasing_upscaling_cut_frame_is_smooth,
        antialiasing::antialiasing_upscaling_rejects_disoccluded_history_over_stripes,
        antialiasing::antialiasing_biases_texture_mips_under_taa,
        antialiasing::antialiasing_steadies_colored_thin_slats_without_hue_flicker,
        antialiasing::antialiasing_clears_flicker_wake_quickly_behind_crossing_speck,
        antialiasing::smaa_smooths_edges_in_a_frame,
        antialiasing::smaa_smooths_edges_over_a_texture,
        antialiasing::smaa_resolves_weak_crossings_and_tied_directions,
        antialiasing::smaa_keeps_other_channels_when_one_clips,
        antialiasing::smaa_does_not_flash_as_contrast_crosses_its_threshold,
        antialiasing::smaa_blends_by_how_much_of_each_pixel_the_edge_covers,
        antialiasing::smaa_blends_along_diagonals_by_how_much_they_cover,
        antialiasing::smaa_blends_light_up_to_a_half_floats_brightest,
        canvas_ui::sprites_lit_at_their_corners_blend_smoothly,
    );
    // The path tracer again, walking the renderer's own hierarchies as a GPU without ray queries
    // has it, against the same numbers and references.
    support::WALKED.store(true, Ordering::Relaxed);
    cycles::run_cornell_boxes(&mut tests, " walking hierarchies");
    run!(
        tests walking hierarchies,
        cycles::paths_traced_under_the_sky_match_cycles,
        cycles::paths_traced_find_the_sun_of_a_bright_sky,
        path_tracing::path_traced_ground_shades_as_its_brdf,
        path_tracing::path_traced_sky_light_is_drawn_toward_a_bright_patch,
        path_tracing::path_traced_sunlight_matches_the_rasters,
        lamps::a_point_lights_shadows_match_paths_on_every_face,
        lamps::a_spots_shadow_matches_paths,
        soft_lights::a_lamps_penumbrae_match_paths,
        soft_lights::a_suns_penumbrae_match_paths,
        soft_lights::a_lamps_highlights_match_paths,
        path_tracing::the_rasters_sky_light_matches_paths_traced,
        path_tracing::the_rasters_sky_light_matches_paths_traced_at_grazing,
        path_tracing::the_rasters_sky_reflections_of_a_hazy_horizon_match_paths_traced,
        path_tracing::the_rasters_sky_light_under_taa_matches_paths_traced,
        path_tracing::a_windows_reflection_under_taa_streaks_as_the_paths_do,
        fog_glass::the_rasters_glass_matches_paths_traced,
        fog_glass::the_rasters_solid_glass_bends_light_as_paths_traced_do,
        fog_glass::the_rasters_frosted_glass_blurs_as_paths_traced_do,
        fog_glass::the_rasters_glass_passes_sunlight_as_paths_traced_do,
        path_tracing::path_traced_light_leaves_the_rasters_passes_alone,
        path_tracing::path_traced_light_accumulates_until_the_view_moves,
        path_tracing::path_traced_light_outlives_its_buffers_shrinking,
        path_tracing::path_traced_block_summation_matches_across_frame_splits,
        path_tracing::path_traced_scene_follows_a_floating_origin_rebase,
        path_tracing::path_traced_masks_cover_as_the_raster_draws_them,
        fog_glass::path_traced_glass_passes_its_share_of_whats_behind,
        fog_glass::path_traced_sunlight_passes_through_glass,
        fog_glass::rough_glass_vanishes_in_a_uniform_sky,
        fog_glass::clearcoats_vanish_in_a_uniform_sky,
        fog_glass::cloth_vanishes_in_a_uniform_sky,
        fog_glass::a_sheen_shares_light_alike_either_way,
        fog_glass::clearcoats_and_normal_maps_vanish_in_a_uniform_sky,
        fog_glass::clearcoats_dim_the_light_from_below_them,
        fog_glass::sheens_dim_the_light_from_below_them,
        fog_glass::a_clearcoat_over_black_shows_black_plastics_own_coat,
        fog_glass::rough_solid_glass_at_ior_one_vanishes_without_nan,
        fog_glass::normal_mapped_rough_glass_does_not_leak_front_light,
        fog_glass::nested_solid_glass_preserves_outer_absorption_and_relative_ior,
        fog_glass::glass_dims_a_lamp_inside_it_once,
        fog_glass::path_traced_fog_scatters_as_its_integral_says,
        fog_glass::path_traced_blends_cover_as_their_alpha,
        views_misc::path_traced_tints_show_as_the_rasters,
        views_misc::emissive_draws_add_to_their_emission_when_drawn_and_traced,
        path_tracing::path_traced_emitters_in_rough_reflections_converge,
        path_tracing::a_lamp_gives_its_intensity_whatever_its_bulb,
        path_tracing::a_lamps_sphere_stays_hidden_behind_clear_glass,
        path_tracing::coincident_light_and_emitter_produce_no_nan,
        path_tracing::path_traced_keeps_picks_and_outline_working,
        path_tracing::unified_nee_matches_lights_emitters_and_sky_together,
        path_tracing::many_emitters_build_deterministically_and_refit,
        path_tracing::path_traced_light_is_even_where_a_normal_map_turns_from_the_view,
        path_tracing::metal_turned_from_the_view_reflects_no_sky,
        path_tracing::the_rasters_sky_light_on_bumps_matches_paths_traced,
        path_tracing::the_rasters_sky_reflections_on_bumps_under_taa_match_paths_traced,
        path_tracing::the_rasters_sky_reflections_on_bumps_match_paths_traced,
        bounce_light::bounce_light_cornell_box_color_bleed_and_energy,
        bounce_light::gathered_bounce_light_in_the_cornell_box_matches_paths,
        bounce_light::bounce_light_emissive_only_cornell_box_lights_without_direct_lights,
        bounce_light::bounce_light_static_scene_pixel_percentile_stability,
        bounce_light::bounce_light_extreme_spacing_fp16_no_nan_or_inf,
        bounce_light::bounce_light_bright_specular_and_emissive_firefly_resistance,
        bounce_light::bounce_light_of_a_lamp_passes_its_own_bulb,
        bounce_light::bounce_light_solid_glass_transmits_without_blackout,
        bounce_light::bounce_light_follows_floating_origin_rebase,
        bounce_light::bounce_light_of_a_room_comes_back_with_it,
        bounce_light::bounce_light_fills_a_sunlit_room_as_paths_do,
        bounce_light::occlusion_keeps_an_even_rooms_edges_and_darkens_a_black_boxs_foot,
        bounce_light::bounce_light_takes_the_sky_a_court_sees,
        bounce_light::bounce_light_hides_fog_in_a_room_as_bright_all_round,
        bounce_light::bounce_light_fogs_at_once_what_something_hid,
        bounce_light::lit_particles_show_the_light_that_reaches_them,
        bounce_light::bounce_light_follows_a_light_that_turns_on,
        bounce_light::bounce_light_scrolled_in_probes_fade_in,
        bounce_light::bounce_light_single_sided_slab_neither_blots_nor_leaks,
        bounce_light::bounce_light_normal_mapped_wall_no_dark_bias_artifacts,
        bounce_light::bounce_light_of_a_finely_textured_glow_is_even,
        bounce_light::bounce_light_covered_glossy_floor_and_open_mirror_specular,
        bounce_light::metal_in_a_mirror_reflects_what_stands_before_it,
        bounce_light::bounce_light_skyless_rough_metal_receives_specular_bounce,
        layers::clearcoats_match_paths_traced,
        layers::a_dielectrics_specular_color_matches_paths_traced,
        layers::sheens_match_paths_traced,
        layers::leaves_match_paths_traced,
        occlusion_reflections::rough_reflections_match_paths_traced,
        occlusion_reflections::rough_reflections_follow_what_moves,
        fog_glass::the_rasters_glass_reflects_whats_behind_the_camera,
        occlusion_reflections::rt_reflections_show_geometry_behind_the_camera,
        occlusion_reflections::rt_reflections_fill_disocclusion_behind_foreground_occluder,
        occlusion_reflections::rt_reflections_show_whats_past_the_screens_reach,
        occlusion_reflections::rt_reflections_shadow_what_the_shadow_maps_dont_hold,
        occlusion_reflections::rt_reflections_through_many_panes_find_no_sky,
        occlusion_reflections::rt_reflections_leave_matte_surfaces_unchanged,
        occlusion_reflections::rt_reflections_mirror_floor_has_no_ao_contact_halo,
        occlusion_reflections::reflections_in_fog_are_not_double_fogged_and_match_rt,
        occlusion_reflections::rt_reflections_use_ray_cone_mip_lod_and_regularize_hit_roughness,
        occlusion_reflections::rt_reflections_shade_more_than_256_off_frustum_point_lights,
    );
    support::WALKED.store(false, Ordering::Relaxed);
    retrace::run(&mut tests);
    run!(
        tests,
        path_tracing::walked_paths_find_what_ray_queries_find,
        path_tracing::tlas_oom_after_scene_change_pauses_tracing_and_recovers,
        bounce_light::walked_bounce_light_matches_queried,
        occlusion_reflections::rt_reflections_match_between_queried_and_walked,
    );
    tests.run("a_renderer_tracing_nothing_shows_black", || {
        path_tracing::a_renderer_tracing_nothing_shows_black(&log);
    });
    tests.run("culling_past_its_budget_draws_unculled", || {
        streaming::culling_past_its_budget_draws_unculled(&log);
    });
    tests.run("meshes_past_the_buffer_limit_are_refused_for_good", || {
        streaming::meshes_past_the_buffer_limit_are_refused_for_good(&log);
    });
    tests.run("draws_past_the_cap_of_parameters_draw_up_to_it", || {
        streaming::draws_past_the_cap_of_parameters_draw_up_to_it(&log);
    });
    tests.run("lights_past_the_cap_keep_the_sun_and_the_nearest", || {
        streaming::lights_past_the_cap_keep_the_sun_and_the_nearest(&log);
    });
    tests.run("frames_whose_buffers_dont_fit_are_skipped", || {
        streaming::frames_whose_buffers_dont_fit_are_skipped(&log);
    });
    run!(
        tests,
        streaming::a_world_that_fit_draws_again_after_a_skipped_spike,
        streaming::a_world_that_fit_draws_again_after_two_different_spikes,
        streaming::a_world_draws_again_after_a_skipped_frame_grew_its_particle_pool,
        streaming::a_world_draws_again_after_a_skipped_frame_grew_its_scene_table,
        streaming::a_taa_view_draws_again_after_a_skipped_frame_at_another_size,
        streaming::a_taa_view_draws_again_after_a_skipped_frame_without_antialiasing,
        streaming::skipped_frames_free_what_they_let_go_of,
        streaming::frames_skipped_past_the_limit_end_the_renderer,
        streaming::a_scene_whose_tables_grow_halfway_holds_nothing_it_made,
        streaming::a_scene_that_empties_its_last_slot_draws_again,
        streaming::records_of_emptied_slots_hold_no_room,
        streaming::carried_images_sky_and_pixels_oom_skip_without_ending_run,
        streaming::scene_and_sprite_tables_shrink_after_window_half_empty,
        streaming::streaming_oom_defers_assets_and_resumes_when_memory_frees,
        streaming::world_oom_draws_canvas_without_world_and_retries_when_world_shrinks,
        streaming::world_oom_still_ends_when_canvas_fallback_cannot_fit,
    );
    // Models' shading again, by meshlets through the visibility buffer, against the same
    // references.
    support::CUT_MESHLETS.store(true, Ordering::Relaxed);
    run!(
        tests by meshlets,
        lighting_sky::lights_shade_as_the_brdf_defines,
        cycles::the_rasters_lights_match_cycles_in_the_cornell_box,
        lighting_sky::back_faces_flip_their_normal_maps,
        lighting_sky::lit_spheres_match_their_reference,
        lighting_sky::many_lights_match_their_reference,
        lighting_sky::cluster_cap_keeps_brightest_lights_deterministically,
        lighting_sky::a_uniform_sky_lights_white_as_itself,
        lighting_sky::sky_lit_spheres_match_their_reference,
        lighting_sky::coarse_smooth_spheres_pass_the_white_furnace,
        lighting_sky::specular_glossiness_shades_as_its_metallic_roughness_equal,
        lighting_sky::a_skys_sun_lights_once,
        lighting_sky::image_sky_sun_lights_on_its_first_showing_frame,
        lighting_sky::atmospheres_match_their_references,
        occlusion_reflections::ambient_occlusion_darkens_the_skys_light_near_what_hides_it,
        occlusion_reflections::ambient_occlusion_leaves_the_lights_alone,
        occlusion_reflections::ambient_occlusion_darkens_what_comes_into_view_in_the_second_pass,
        occlusion_reflections::specular_occlusion_dims_the_skys_reflection_by_the_way_to_the_eye,
        occlusion_reflections::reflections_mirror_what_the_view_shows,
        occlusion_reflections::reflections_mirror_what_lights_light_under_a_dark_sky,
        occlusion_reflections::reflections_leave_what_they_dont_take_as_it_is,
        occlusion_reflections::reflections_mirror_about_the_shading_normal,
        occlusion_reflections::a_reflection_keeps_its_light_beside_what_is_too_rough,
        occlusion_reflections::normals_images_show_as_normals,
        occlusion_reflections::the_back_depth_holds_closed_meshes_far_sides,
        occlusion_reflections::rough_reflections_do_not_bleed_across_parallel_heights,
        occlusion_reflections::reflections_and_ao_follow_moving_scene_objects,
        occlusion_reflections::rt_reflections_show_geometry_behind_the_camera,
        occlusion_reflections::rt_reflections_fill_disocclusion_behind_foreground_occluder,
        occlusion_reflections::rt_reflections_show_whats_past_the_screens_reach,
        occlusion_reflections::rt_reflections_shadow_what_the_shadow_maps_dont_hold,
        occlusion_reflections::rt_reflections_through_many_panes_find_no_sky,
        occlusion_reflections::rt_reflections_leave_matte_surfaces_unchanged,
        occlusion_reflections::rt_reflections_mirror_floor_has_no_ao_contact_halo,
        occlusion_reflections::reflections_in_fog_are_not_double_fogged_and_match_rt,
        occlusion_reflections::rt_reflections_use_ray_cone_mip_lod_and_regularize_hit_roughness,
        occlusion_reflections::rt_reflections_shade_more_than_256_off_frustum_point_lights,
        lighting_sky::views_show_parts_of_shading_and_images_in_place_of_light,
        lighting_sky::the_light_shows_as_what_surfaces_diffuse_and_what_they_reflect,
        lighting_sky::a_small_smooth_balls_highlight_holds_as_it_moves_within_a_pixel,
        lighting_sky::a_bumpy_planes_highlight_holds_as_it_shrinks,
        fog_glass::fog_dims_and_lights_as_its_integral_says,
        fog_glass::fog_of_no_density_or_opacity_changes_nothing,
        fog_glass::fogged_scenes_match_their_reference,
        post::a_still_blurred_view_is_kept_and_goes_on_as_if_drawn,
        post::auto_exposed_frames_match_their_reference,
        shadows::surfaces_cast_no_shadows_on_themselves,
        shadows::thin_walls_let_no_sun_through_their_joints,
        shadows::multi_lod_spheres_cast_no_shadows_on_themselves,
        shadows::shadowed_models_match_their_reference,
        shadows::kept_shadows_show_as_fresh_ones_while_the_view_moves,
        shadows::kept_shadows_follow_what_moves,
        shadows::kept_shadows_take_in_what_comes_to_hold_still,
        shadows::kept_shadows_are_drawn_afresh_when_all_may_have_changed,
        views_misc::models_match_their_reference,
        views_misc::tinted_models_match_their_reference,
        views_misc::path_traced_tints_show_as_the_rasters,
        views_misc::emissive_draws_add_to_their_emission_when_drawn_and_traced,
        views_misc::mixed_textures_match_their_reference,
        views_misc::picks_answer_what_their_frame_drew,
        streaming::the_scene_draws_as_draws_do,
        views_misc::a_scaled_view_samples_textures_as_at_its_own_size,
        antialiasing::antialiasing_biases_texture_mips_under_taa,
    );
    support::CUT_MESHLETS.store(false, Ordering::Relaxed);
    // The rest take their names from what the GPU answers, and runners that skip have no driver.
    if tests.skips() {
        return tests.finish();
    }
    // Through mesh shaders where the GPU has them, and through vertex shaders.
    for mesh_shaders in [true, false] {
        let through = if mesh_shaders { "mesh" } else { "vertex" };
        let name = format!("meshlets_draw_as_their_indices_do through {through} shaders");
        tests.run(&name, || {
            shadows::meshlets_draw_as_their_indices_do(mesh_shaders);
        });
    }
    // Only by the GPU's own upload path: the renderer streams through the same calls on every
    // path, and gg-gpu's tests make those calls on each path. Skip probing the upload path when
    // filters exclude every upload test.
    run_uploading!(
        tests,
        streaming::meshes_match_their_reference,
        streaming::textures_match_their_reference,
        streaming::sheets_match_their_reference,
        streaming::a_large_texture_draws_once_streamed,
        streaming::large_assets_stream_over_frames_within_the_budget,
        streaming::a_reload_draws_the_old_until_the_new_is_drawable,
        streaming::bc7_textures_sample_as_their_blocks,
        streaming::replaced_meshes_and_textures_draw_once_they_are_there,
        streaming::mipmaps_match_their_reference,
    );
    tests.finish()
}
