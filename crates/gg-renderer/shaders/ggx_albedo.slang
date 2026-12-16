// GGX's albedo as Cycles tabulates it for its Multiscatter GGX, read as Cycles reads it, and the
// factor that scales a metal's GGX by it (`scattered_again`). The raster and paths traced share it.
//
// Its tables, Cycles' `ggx_E` and `ggx_Eavg`, are src/ggx_coat.rs's `GGX_E` and `GGX_E_AVG`. They
// open the buffer of GGX's tables that `Frame::coat` and `TracePush::coat` point at. Shaders read
// tables there, never as arrays of their own: slangc, unoptimized, copies such an array into a new
// variable at each read, and llvmpipe took seconds to compile a lit pipeline's copies
// (`no_shader_copies_a_large_array` in src/shader/mod.rs).

#pragma once

// Where `GGX_E_AVG` starts in the buffer of GGX's tables, after `GGX_E`, and where the coat's
// tables start after it (dielectric.slang).
static const uint GGX_E_AVG_FIRST = 1024;
static const uint GGX_TABLES_END = GGX_E_AVG_FIRST + 32;

// `table`'s `rows` rows of 32 entries from `first`, at `x` across and `y` down, 0 to 1 each, linear
// between its entries: Cycles' `lookup_table_read_2D`.
float read_table(float* table, uint first, uint rows, float x, float y) {
    float down = saturate(y) * float(rows - 1);
    uint row = min(uint(down), rows - 1);
    uint next_row = min(row + 1, rows - 1);
    float across = saturate(x) * 31.0;
    uint column = min(uint(across), 31);
    uint next_column = min(column + 1, 31);
    float t = across - float(column);
    float low = lerp(table[first + row * 32 + column], table[first + row * 32 + next_column], t);
    float high = lerp(table[first + next_row * 32 + column],
                      table[first + next_row * 32 + next_column], t);
    return lerp(low, high, down - float(row));
}

// `GGX_E` from GGX's tables `tables` at a cosine of `mu` and `roughness`, linear in mu's square root
// and in roughness between its entries: Cycles' `lookup_table_read_2D` at `mu_to_y_index` and
// `alpha_to_roughness_index`.
float ggx_albedo(float mu, float roughness, float* tables) {
    return read_table(tables, 0, 32, roughness, sqrt(saturate(mu)));
}

// `GGX_E_AVG` from GGX's tables `tables` at `roughness`, linear between its entries: Cycles'
// `lookup_table_read`.
float ggx_mean_albedo(float roughness, float* tables) {
    return read_table(tables, GGX_E_AVG_FIRST, 1, roughness, 0.0);
}

// What a metal of head-on color `f0` scatters past its first scattering, over what it scatters
// once, seen at a cosine of `mu` to its normal, of `roughness`, from GGX's tables `tables`: Cycles'
// Multiscatter GGX, as its `microfacet_ggx_preserve_energy` scales a metal's GGX.
// - Of white light, 1 over its albedo (`ggx_albedo`) less 1: the lobe scaled by 1 more than this
//   reflects all of a white sky.
// - Of a metal's color, that times Kulla and Conty's F_ms over F ("Revisiting Physically Based
//   Shading at Imageworks", 2017, its appendix), F being Fresnel's mean, f0 + (1 - f0) / 21 for
//   Schlick's: the lobe takes Fresnel once already, and each scattering more takes it again.
// It's the same for each way out, so it scales the lobe and leaves its shape, as Cycles' does.
float3 scattered_again(float3 f0, float mu, float roughness, float* tables) {
    float albedo = ggx_albedo(mu, roughness, tables);
    float mean = ggx_mean_albedo(roughness, tables);
    float3 fresnel = f0 + (1.0 - f0) / 21.0;
    float3 tinted = fresnel * mean / (1.0 - fresnel * (1.0 - mean));
    return tinted * ((1.0 - albedo) / albedo);
}
