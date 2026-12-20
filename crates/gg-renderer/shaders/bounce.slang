// Bounce light's probes as shading reads them: geometry-only indirect irradiance and linear sky
// visibility (`bounce_at`, `bounce_diffuse_specular`), plus the shared atlas layout and update
// structs (`ProbeUpdate`, `ProbesPush`). src/bounce_light.rs places the probes and plans their
// passes; probes.slang and trace.slang's `probes_main` update them.
//
// - Each cascade holds `PROBES` probes spaced by `Probes::corners[c].w`, with toroidal wrapping
//   (`Probes::wraps[c].xyz`) and a stable image slot (`Probes::wraps[c].w` in 0..2).
// - Irradiance tiles are `IRRADIANCE_SIDE` (6x6) inside a 1-texel octahedral border (`8x8` tile,
//   `768 x 1728` atlas). RGB stores sqrt-encoded (`GAMMA = 2.0`) geometry-only irradiance over π;
//   A stores linear cosine-weighted sky visibility in [0, 1].
// - Distance tiles are `DISTANCES_SIDE` (14x14) inside a 1-texel border (`16x16` tile,
//   `768 x 3456` atlas), pair-packed with even probe moments in RG and odd probe moments in BA.
//   Moments are cell-normalized (divided by cascade spacing) and clamped to `MOST_NORM`.
// - States (`96 x 216` atlas) store cell-normalized probe offset in XYZ and state/age in W:
//   `0` entering/uninitialized, `1..64` active age, `-1` inside geometry (OFF), `-2` open air
//   (OFF).

#pragma once

// Irradiance tile and atlas dimensions (`768 x 1728`).
static const uint IRRADIANCE_SIDE = 6;
static const uint IRRADIANCE_TILE = IRRADIANCE_SIDE + 2;

// Distance tile and atlas dimensions (`768 x 3456`, pair-packed: even rg, odd ba).
static const uint DISTANCES_SIDE = 14;
static const uint DISTANCES_TILE = DISTANCES_SIDE + 2;

// Probes per row/column in a cascade slice (`96 x 72 = 6912`; states atlas `96 x 216`).
static const uint PROBE_COLUMNS = 96;
static const uint PAIR_COLUMNS = 48;
static const uint PROBE_ROWS = 72;
static const float2 IRRADIANCE_SIZE =
    float2(PROBE_COLUMNS * IRRADIANCE_TILE, PROBE_ROWS * PROBE_CASCADES * IRRADIANCE_TILE);
static const float2 DISTANCES_SIZE =
    float2(PAIR_COLUMNS * DISTANCES_TILE, PROBE_ROWS * PROBE_CASCADES * DISTANCES_TILE);

// Ray counts and pair counts per cascade and total.
static const uint RAYS = 64;
static const uint NEE_RAYS = 16;
static const uint PROBE_PAIRS = PROBES.x * PROBES.y * PROBES.z / 2;
static const uint TOTAL_PROBE_PAIRS = PROBE_PAIRS * PROBE_CASCADES;

// Cell-normalized distance bound: 1.5 * sqrt(3.0).
static const float MOST_NORM = 2.5980762;

// Finite FP32 sentinel for sky misses.
static const float SKY_MISS = 1.0e30;
static const float SKY_MISS_THRESHOLD = 1.0e29;

// Sampling bias, placement push-out, and cascade edge-fade span in cell units.
static const float NORMAL_BIAS = 0.12;
static const float VIEW_BIAS = 0.08;
static const float NEAREST_FACE = 0.05;
static const float EDGE_FADE_CELLS = 1.0;

// Cosine knee for the flat-top front-hemisphere weight: probes strictly behind the geometric
// surface plane (`dot <= 0`) stay at the 0.0001 floor to prevent thin/double-sided wall bleed,
// while coplanar interior probes (`dot >= WRAP_KNEE`) receive full 1.0 weight so trilinear
// interpolation does not collapse into probe-grid Mach bands.
static const float WRAP_KNEE = 0.20;

float front_hemisphere_weight(float3 dir_world, float3 vertex_normal) {
    return smoothstep(0.0, WRAP_KNEE, dot(dir_world, vertex_normal)) + 0.0001;
}

// Settling age target: probes warm with priority until reaching `WARM_AGE` updates (`age = 1`
// direct cold-start, `age = 2..=6` fast Jacobi multi-bounce propagation, `age = 7..=10` equal-weight
// Monte Carlo averaging) so multi-bounce feedback converges in high-albedo interiors.
static const float WARM_AGE = 10.0;
// Last age left out of view shading: through it, each update replaces 90% or more of what the probe
// held (probes.slang's `irradiance_main`), so one noisy update would show as a splotch.
static const float MATURE_FROM = 6.0;

// Maturity weight for view shading of a probe at `age` (`States`' W): 0 through `MATURE_FROM`,
// rising linearly to 1 at `WARM_AGE`. Warming cascades hand their share down to coarser settled
// cascades (or the fallback past cascade 2); probe multi-bounce feedback reads all active probes.
float probe_maturity(float age) {
    return saturate((age - MATURE_FROM) / (WARM_AGE - MATURE_FROM));
}

// Square-root storage encoding for irradiance atlas RGB (`sqrt` on store, `x * x` on sample);
// temporal EMA blends in linear space to avoid Jensen energy loss and avoids transcendental `pow`.
float3 encode_irradiance(float3 linear_rgb) {
    return sqrt(max(linear_rgb, 0.0));
}

float3 decode_irradiance(float3 encoded_rgb) {
    float3 s = max(encoded_rgb, 0.0);
    return min(s * s, BRIGHTEST);
}

// `Probes::flags` bit 0: scene has a sky; bit 1: initial settle finished, hide warming probes.
static const uint PROBE_FLAG_HAS_SKY = 1u;
static const uint PROBE_FLAG_MATURE_ONLY = 2u;

// Packed per-half flags in `ProbesPush::selected[u].y` (low 16 bits = half 0, high 16 = half 1).
static const uint HALF_FLAG_ACTIVE = 1u;
static const uint HALF_FLAG_RESET_AGE = 2u;
static const uint HALF_AGE_SHIFT = 2u;
static const uint HALF_AGE_MASK = 0x3FFFu;

// Per-frame probe update parameters: `ProbesUpdate` in src/bounce_light.rs (256 bytes).
struct ProbeUpdate {
    // 0..48: 3x3 orthogonal ray rotation rows (w = 0).
    float4 turn[3];
    // 48..96: delta cells per cascade; w = 1 if full cascade reset.
    int4 moved[PROBE_CASCADES];
    // 96..144: xyz = toroidal wrap origin, w = image cascade slot (0..2).
    uint4 wraps[PROBE_CASCADES];
    // 144..160: xyz = cascade spacings [0, 1, 2], w = base_exposure.
    float4 spacings;
    // 160: 1 if previous-frame probes hold valid light, else 0.
    uint bouncing;
    // 164: deterministic RNG seed.
    uint seed;
    // 168: max pairs scheduled this frame.
    uint pair_budget;
    // 172: round-robin start pair index in 0..TOTAL_PROBE_PAIRS.
    uint cursor;
    // 176: periodic recheck phase in 0..8.
    uint recheck_phase;
    // 180..204: storage and sampled bindless texture slots.
    uint irradiance_storage;
    uint distances_storage;
    uint states_storage;
    uint irradiance_sampled;
    uint distances_sampled;
    uint states_sampled;
    // 204: emitter triangle count for probe NEE.
    uint emitter_count;
    // 208..256: xyz = cascade corner in frame space, w = spacing (0 = inactive).
    float4 corners[PROBE_CASCADES];
};

// Push constants for probes.slang passes and indirect target of `TracePush::probes` (48 bytes).
struct ProbesPush {
    // 0: per-frame update parameters.
    ProbeUpdate* update;
    // 8: traced probe ray results (`max_pairs * 2 * RAYS`).
    float4* rays;
    // 16: emitter NEE samples (`max_pairs * 2 * NEE_RAYS * 2`: `[2*i]=dir`, `[2*i+1]=flux`).
    float4* nee;
    // 24: scheduled pairs (`x = (cascade << 16) | pair_in_cascade`, `y = packed half flags`).
    uint2* selected;
    // 32: `{ selected_pairs, unsettled_pairs, active_probes, entering_pairs }`.
    uint4* control;
    // 40: bitmask of cascades needing `entering_main`.
    uint cascade_mask;
    // 44: padding to 48 bytes.
    uint _pad;
};

// Ray `ray` of a probe's update: spherical Fibonacci of `RAYS` directions rotated by `update.turn`.
float3 ray_way(ProbeUpdate update, uint ray) {
    float y = 1.0 - (2.0 * float(ray) + 1.0) / float(RAYS);
    float r = sqrt(saturate(1.0 - y * y));
    // The golden angle's turns, 2 - φ.
    float phi = 2.0 * PI * frac(float(ray) * 0.381966011250105);
    float3 w = float3(r * cos(phi), y, r * sin(phi));
    return float3(dot(update.turn[0].xyz, w), dot(update.turn[1].xyz, w),
                  dot(update.turn[2].xyz, w));
}

// The octahedral coordinates of unit direction `w` in [-1, 1]^2 (Y-up octahedron).
float2 octahedral(float3 w) {
    float denom = abs(w.x) + abs(w.y) + abs(w.z);
    float3 n = denom > 0.0 ? w / denom : float3(0.0, 1.0, 0.0);
    float2 p = n.xz;
    if (n.y < 0.0) {
        p = (1.0 - abs(p.yx)) * select(p >= 0.0, float2(1.0), float2(-1.0));
    }
    return p;
}

// The unit direction corresponding to octahedral coordinates `p` in [-1, 1]^2.
float3 from_octahedral(float2 p) {
    float3 n = float3(p.x, 1.0 - abs(p.x) - abs(p.y), p.y);
    if (n.y < 0.0) {
        n.xz = (1.0 - abs(n.zx)) * select(n.xz >= 0.0, float2(1.0), float2(-1.0));
    }
    return normalize(n);
}

// The interior texel of a `side`-wide tile that border texel `texel` mirrors across the
// octahedron's folds, or `texel` itself inside.
uint2 repeated(uint2 texel, uint side) {
    uint last = side + 1u;
    bool left = texel.x == 0u;
    bool right = texel.x == last;
    bool top = texel.y == 0u;
    bool bottom = texel.y == last;
    if ((left || right) && (top || bottom)) {
        return uint2(left ? side : 1u, top ? side : 1u);
    }
    if (top || bottom) {
        return uint2(last - texel.x, top ? 1u : side);
    }
    if (left || right) {
        return uint2(left ? 1u : side, last - texel.y);
    }
    return texel;
}

// The unit direction at the center of interior texel `texel` (in `1..=side`) of a `side`-wide tile.
float3 texel_way(uint2 texel, uint side) {
    float2 p = (float2(texel) - 0.5) / float(side) * 2.0 - 1.0;
    return from_octahedral(p);
}

// Probe linear index in a cascade from toroidal 3D slot: across (X), up (Y), deep (Z).
uint probe_index(uint3 slot) {
    return slot.x + PROBES.x * (slot.y + PROBES.y * slot.z);
}

// Probe 3D toroidal slot from its linear index in a cascade.
uint3 probe_slot(uint index) {
    return uint3(index % PROBES.x, (index / PROBES.x) % PROBES.y, index / (PROBES.x * PROBES.y));
}

// Texel in the states atlas (and tile in the irradiance atlas) for probe `index` in image `slot`.
uint2 probe_texel(uint slot, uint index) {
    return uint2(index % PROBE_COLUMNS, index / PROBE_COLUMNS + slot * PROBE_ROWS);
}

// Tile in the distances atlas for the pair containing probe `index` in image `slot`.
uint2 pair_tile(uint slot, uint index) {
    uint pair = index / 2u;
    return uint2(pair % PAIR_COLUMNS, pair / PAIR_COLUMNS + slot * PROBE_ROWS);
}

// Atlas UV for direction `w` inside `tile` of an atlas of `size` texels and `side` interior side.
float2 tile_uv(uint2 tile, uint side, float3 w, float2 size) {
    float2 inside = (octahedral(w) * 0.5 + 0.5) * float(side) + 1.0;
    return (float2(tile * (side + 2u)) + inside) / size;
}

// Geometric and shading inputs for sampling bounce light at a surface point.
struct Ways {
    float3 world;
    // Geometric/interpolated normal: drives NORMAL_BIAS and backface wrap weight.
    float3 vertex_normal;
    // Shaded normal (or reflection direction): drives octahedral irradiance lookup only.
    float3 normal;
    // Unit vector toward eye or ray origin: drives VIEW_BIAS.
    float3 view;
};

// Evaluates one cascade at `ways` for a single lookup direction (`ways.normal`), returning
// `float4(geom_irradiance, sky_vis)` and smooth `blend`. When `mature_only` is true, warming probes
// (`age <= MATURE_FROM`) hand their weight down to coarser cascades instead of showing 1-pass noise.
bool cascade_bounce_single(Frame* frame, uint cascade, Ways ways, bool mature_only,
                           out float4 value, out float blend) {
    value = float4(0.0);
    blend = 0.0;
    float4 corner = frame.probes.corners[cascade];
    float spacing = corner.w;
    if (!(spacing > 0.0)) {
        return false;
    }
    float3 biased =
        ways.world + (ways.vertex_normal * NORMAL_BIAS + ways.view * VIEW_BIAS) * spacing;
    float3 local = (biased - corner.xyz) / spacing;
    float3 base = floor(local);
    if (!(all(base >= 0.0) && all(base <= float3(PROBES) - 2.0))) {
        return false;
    }
    float3 from_edges = min(local, float3(PROBES) - 1.0 - local);
    float edge_fade =
        smoothstep(0.0, EDGE_FADE_CELLS, min(min(from_edges.x, from_edges.y), from_edges.z));
    if (!(edge_fade > 0.0)) {
        return false;
    }
    float3 alpha = local - base;
    uint3 wraps = frame.probes.wraps[cascade].xyz;
    uint slot = frame.probes.wraps[cascade].w;
    Texture2D irradiance = textures[frame.probes.irradiance];
    Texture2D distances = textures[frame.probes.distances];
    Texture2D states = textures[frame.probes.states];
    SamplerState clamp_ = samplers[LINEAR_CLAMP];
    float3 geom_sum = float3(0.0);
    float sky_sum = 0.0;
    float weight_sum = 0.0;
    float mature_sum = 0.0;
    for (uint i = 0u; i < 8u; i++) {
        uint3 step = uint3(i & 1u, (i >> 1u) & 1u, i >> 2u);
        uint3 p = uint3(base) + step;
        uint index = probe_index((wraps + p) % PROBES);
        float4 state = states.Load(int3(probe_texel(slot, index), 0));
        if (!(state.w > 0.0)) {
            continue;
        }
        float3 probe = corner.xyz + (float3(p) + state.xyz) * spacing;
        float3 to_probe = probe - biased;
        float dist = length(to_probe);
        float3 toward = dist > 1e-6 ? to_probe / dist : ways.vertex_normal;
        float3 from_world = probe - ways.world;
        float len2 = dot(from_world, from_world);
        float3 dir_world = len2 > 1e-12 ? from_world * rsqrt(len2) : ways.vertex_normal;
        float weight = front_hemisphere_weight(dir_world, ways.vertex_normal);
        float d_norm = dist / spacing;
        float4 both = distances.SampleLevel(
            clamp_, tile_uv(pair_tile(slot, index), DISTANCES_SIDE, -toward, DISTANCES_SIZE), 0.0);
        float2 moments = (index & 1u) != 0u ? both.ba : both.rg;
        float chebyshev = 1.0;
        if (d_norm > moments.x) {
            float variance = max(moments.y - moments.x * moments.x, 0.0);
            float delta = d_norm - moments.x;
            chebyshev = max(variance / max(variance + delta * delta, 1e-12), 0.0);
            chebyshev = chebyshev * chebyshev * chebyshev;
        }
        weight *= chebyshev;
        float3 trilinear = select(step != 0u, alpha, 1.0 - alpha);
        weight *= trilinear.x * trilinear.y * trilinear.z;
        if (!(weight > 0.0)) {
            continue;
        }
        weight_sum += weight;
        float mature = mature_only ? (weight * probe_maturity(state.w)) : weight;
        if (!(mature > 0.0)) {
            continue;
        }
        uint2 tile = probe_texel(slot, index);
        float4 sample = irradiance.SampleLevel(
            clamp_, tile_uv(tile, IRRADIANCE_SIDE, ways.normal, IRRADIANCE_SIZE), 0.0);
        // Decode sqrt-encoded irradiance per probe before weighted sum; alpha stays linear sky_vis.
        float3 geom = decode_irradiance(sample.rgb);
        geom_sum += mature * geom;
        sky_sum += mature * saturate(sample.a);
        mature_sum += mature;
    }
    if (!(weight_sum > 1e-6) || !(mature_sum > 1e-12)) {
        return false;
    }
    // Only blend down to coarser cascades when almost all 8 probes are occluded/off; near walls or
    // corners 1-4 valid interior probes have small `weight_sum` (~0.01-0.08) and must NOT be diluted
    // by coarser cascades that straddle the wall. Warming probes hand their share down too.
    float coverage = saturate(weight_sum / 0.002);
    blend = coverage * edge_fade * saturate(mature_sum / weight_sum);
    if (!(blend > 0.0)) {
        return false;
    }
    value = float4(geom_sum, sky_sum) / mature_sum;
    return true;
}

// Evaluates one cascade at `ways` for both diffuse (`ways.normal`) and specular (`reflect_dir`),
// sharing the geometric Chebyshev and backface weights across both octahedral lookups.
bool cascade_bounce_pair(Frame* frame, uint cascade, Ways ways, float3 reflect_dir,
                         out float4 diff_value, out float4 spec_value, out float blend) {
    diff_value = float4(0.0);
    spec_value = float4(0.0);
    blend = 0.0;
    float4 corner = frame.probes.corners[cascade];
    float spacing = corner.w;
    if (!(spacing > 0.0)) {
        return false;
    }
    float3 biased =
        ways.world + (ways.vertex_normal * NORMAL_BIAS + ways.view * VIEW_BIAS) * spacing;
    float3 local = (biased - corner.xyz) / spacing;
    float3 base = floor(local);
    if (!(all(base >= 0.0) && all(base <= float3(PROBES) - 2.0))) {
        return false;
    }
    float3 from_edges = min(local, float3(PROBES) - 1.0 - local);
    float edge_fade =
        smoothstep(0.0, EDGE_FADE_CELLS, min(min(from_edges.x, from_edges.y), from_edges.z));
    if (!(edge_fade > 0.0)) {
        return false;
    }
    float3 alpha = local - base;
    uint3 wraps = frame.probes.wraps[cascade].xyz;
    uint slot = frame.probes.wraps[cascade].w;
    Texture2D irradiance = textures[frame.probes.irradiance];
    Texture2D distances = textures[frame.probes.distances];
    Texture2D states = textures[frame.probes.states];
    SamplerState clamp_ = samplers[LINEAR_CLAMP];
    float3 diff_geom_sum = float3(0.0);
    float diff_sky_sum = 0.0;
    float3 spec_geom_sum = float3(0.0);
    float spec_sky_sum = 0.0;
    float weight_sum = 0.0;
    float mature_sum = 0.0;
    bool mature_only = (frame.probes.flags & PROBE_FLAG_MATURE_ONLY) != 0u;
    for (uint i = 0u; i < 8u; i++) {
        uint3 step = uint3(i & 1u, (i >> 1u) & 1u, i >> 2u);
        uint3 p = uint3(base) + step;
        uint index = probe_index((wraps + p) % PROBES);
        float4 state = states.Load(int3(probe_texel(slot, index), 0));
        if (!(state.w > 0.0)) {
            continue;
        }
        float3 probe = corner.xyz + (float3(p) + state.xyz) * spacing;
        float3 to_probe = probe - biased;
        float dist = length(to_probe);
        float3 toward = dist > 1e-6 ? to_probe / dist : ways.vertex_normal;
        float3 from_world = probe - ways.world;
        float len2 = dot(from_world, from_world);
        float3 dir_world = len2 > 1e-12 ? from_world * rsqrt(len2) : ways.vertex_normal;
        float weight = front_hemisphere_weight(dir_world, ways.vertex_normal);
        float d_norm = dist / spacing;
        float4 both = distances.SampleLevel(
            clamp_, tile_uv(pair_tile(slot, index), DISTANCES_SIDE, -toward, DISTANCES_SIZE), 0.0);
        float2 moments = (index & 1u) != 0u ? both.ba : both.rg;
        float chebyshev = 1.0;
        if (d_norm > moments.x) {
            float variance = max(moments.y - moments.x * moments.x, 0.0);
            float delta = d_norm - moments.x;
            chebyshev = max(variance / max(variance + delta * delta, 1e-12), 0.0);
            chebyshev = chebyshev * chebyshev * chebyshev;
        }
        weight *= chebyshev;
        float3 trilinear = select(step != 0u, alpha, 1.0 - alpha);
        weight *= trilinear.x * trilinear.y * trilinear.z;
        if (!(weight > 0.0)) {
            continue;
        }
        weight_sum += weight;
        float mature = mature_only ? (weight * probe_maturity(state.w)) : weight;
        if (!(mature > 0.0)) {
            continue;
        }
        uint2 tile = probe_texel(slot, index);
        float4 diff_sample = irradiance.SampleLevel(
            clamp_, tile_uv(tile, IRRADIANCE_SIDE, ways.normal, IRRADIANCE_SIZE), 0.0);
        float3 diff_geom = decode_irradiance(diff_sample.rgb);
        diff_geom_sum += mature * diff_geom;
        diff_sky_sum += mature * saturate(diff_sample.a);

        float4 spec_sample = irradiance.SampleLevel(
            clamp_, tile_uv(tile, IRRADIANCE_SIDE, reflect_dir, IRRADIANCE_SIZE), 0.0);
        float3 spec_geom = decode_irradiance(spec_sample.rgb);
        spec_geom_sum += mature * spec_geom;
        spec_sky_sum += mature * saturate(spec_sample.a);
        mature_sum += mature;
    }
    if (!(weight_sum > 1e-6) || !(mature_sum > 1e-12)) {
        return false;
    }
    float coverage = saturate(weight_sum / 0.002);
    blend = coverage * edge_fade * saturate(mature_sum / weight_sum);
    if (!(blend > 0.0)) {
        return false;
    }
    float inv = 1.0 / mature_sum;
    diff_value = float4(diff_geom_sum, diff_sky_sum) * inv;
    spec_value = float4(spec_geom_sum, spec_sky_sum) * inv;
    return true;
}

// Samples bounce light across all active cascades for `ways`, returning
// `float4(geom_irradiance, sky_vis)` blended from finest to coarsest and fading to `(0, 0, 0, 1)`.
float4 bounce_at_with(Frame* frame, Ways ways, bool mature_only) {
    if (frame.probes.irradiance == 0u) {
        return float4(0.0, 0.0, 0.0, 1.0);
    }
    float4 result = float4(0.0);
    float remaining = 1.0;
    [ForceUnroll]
    for (uint c = 0u; c < PROBE_CASCADES; c++) {
        float4 cascade_val;
        float blend;
        if (cascade_bounce_single(frame, c, ways, mature_only, cascade_val, blend)) {
            float w = remaining * blend;
            result += w * cascade_val;
            remaining -= w;
            if (remaining <= 1e-4) {
                break;
            }
        }
    }
    result += remaining * float4(0.0, 0.0, 0.0, 1.0);
    return result;
}

// Samples bounce light for view shading (glass and ray-traced reflections), fading newly scrolled
// probes in only after their Jacobi sweeps finish (`probe_maturity`) once initial settle is done.
float4 bounce_at(Frame* frame, Ways ways) {
    bool mature_only = (frame.probes.flags & PROBE_FLAG_MATURE_ONLY) != 0u;
    return bounce_at_with(frame, ways, mature_only);
}

// Samples bounce light for probe multi-bounce ray feedback, reading all active probes (`age >= 1`)
// so cold-start Jacobi sweeps (`age = 2..=6`) propagate energy and sky visibility without delay.
float4 bounce_for_probe(Frame* frame, Ways ways) {
    return bounce_at_with(frame, ways, false);
}

// Samples bounce light across all active cascades for both diffuse (`ways.normal`) and specular
// (`reflect_dir`), sharing geometric weights and smooth cascade blending.
void bounce_diffuse_specular(Frame* frame, Ways ways, float3 reflect_dir,
                             out float4 diffuse_bounce, out float4 specular_bounce) {
    if (frame.probes.irradiance == 0u) {
        diffuse_bounce = float4(0.0, 0.0, 0.0, 1.0);
        specular_bounce = float4(0.0, 0.0, 0.0, 1.0);
        return;
    }
    float4 diff_res = float4(0.0);
    float4 spec_res = float4(0.0);
    float remaining = 1.0;
    [ForceUnroll]
    for (uint c = 0u; c < PROBE_CASCADES; c++) {
        float4 diff_val;
        float4 spec_val;
        float blend;
        if (cascade_bounce_pair(frame, c, ways, reflect_dir, diff_val, spec_val, blend)) {
            float w = remaining * blend;
            diff_res += w * diff_val;
            spec_res += w * spec_val;
            remaining -= w;
            if (remaining <= 1e-4) {
                break;
            }
        }
    }
    float4 fallback = float4(0.0, 0.0, 0.0, 1.0);
    diffuse_bounce = diff_res + remaining * fallback;
    specular_bounce = spec_res + remaining * fallback;
}
