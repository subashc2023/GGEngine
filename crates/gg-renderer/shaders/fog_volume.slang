// The fog's volume, as src/fog.rs's `FogPass` records it: froxels across and down the view's ways,
// and in slices from the eye that thicken with distance (fog.slang's `volume_depth`).
//
// - `light_main`, a thread a froxel: the fog's density and the light it scatters toward the eye,
//   per unit of density: the sky's in the share the cover lets reach it (`sky_seen`), the sun's
//   shadowed, and the point and spot lights' that light everywhere or in its cluster, shadowed,
//   by the same phase function. A frame without history lights the froxel's middle; others light an
//   antithetic pair mirrored through the middle, averaging the density, shadow and sky share across
//   both points (half the sky's ways at each) while taking phase, irradiance and lamps at the
//   first. Each frame's light is blended into the last frame's where the froxel's middle was then,
//   so a still view holds still without blurring neighbors together, slices don't band and shadows'
//   edges don't step.
// - `sum_main`, a thread a column: from the eye out, the light scattered toward the eye and the
//   share let through, to each slice's far side. A slice's step is Hillaire's energy-conserving one
//   ("Physically Based and Unified Volumetric Rendering in Frostbite", 2015): over a thickness `d`
//   of density `σ` lit by `L`, it scatters `L * (1 - e^(-σd))` and lets `e^(-σd)` through. Fog
//   nearer than its start counts for nothing.
//
// fog.slang's `fog_along` reads the sums. `VolumePush` matches `VolumePush` in src/fog.rs field for
// field.

#include "shading.slang"
#include "fog.slang"

[[vk::binding(0, 0)]] Texture2D<float> depths[];
[[vk::binding(2, 0)]] [format("rgba16f")] RWTexture3D<float4> written[];
[[vk::binding(2, 0)]] [format("rgba16f")] RWTexture2DArray<float4> written_2d[];

// Ways a frame that blends into the last looks across its pair (half at each point), and a frame
// without history.
static const uint WAYS = 6;
static const uint FRESH_WAYS = 16;
// Distances each way looks at, and how far: `MARCH` in src/fog/cover.rs.
static const uint STEPS = 8;
static const float MARCH = 16.0;

// The fog's cover: `CoverData` in src/fog/cover.rs, which says how its texels lie.
struct Cover {
    float2 corner;
    float per_unit;
    float bottom;
    float rise;
    uint size;
    uint texture;
    uint unused;
};

// What the frame's light takes of the frame and the one before: `VolumeFrame` in src/fog.rs.
struct VolumeFrame {
    // From clip space to the world, unjittered: each froxel's ways.
    float4x4 world_from_clip;
    // The frame before's world to clip space, unjittered, and its eye: where a point was among its
    // froxels.
    float4x4 last_clip_from_world;
    float3 last_eye;
    // The share of the frame's light kept, blended into the frame before's.
    float blend;
    // Where in its froxel the frame samples, 0 to 1 each way, before each froxel's own turn.
    float3 jitter;
    // How far round the frame turns the ways a point looks for the sky, 0 to 1, before each
    // froxel's own turn.
    float turn;
    // Its texture slot is 0 where nothing covers the fog.
    Cover cover;
};

struct VolumePush {
    Frame* frame;
    VolumeFrame* volume;
    // The froxels across and down.
    uint2 size;
    // Lighting: the light's storage slot. Summing: its texture slot.
    uint light;
    // Summing: the sums' storage slot.
    uint sums;
    // Lighting: the light the frame before lit, a texture slot, or 0 for none to blend into.
    uint history;
    // Lighting: the far-slice sky-visibility 2D storage slot.
    uint far_sky;
    // Lighting: the frame before's far-slice sky-visibility 2D texture slot, or 0 for none.
    uint far_sky_history;
    uint unused;
};
[[vk::push_constant]] ConstantBuffer<VolumePush> push;

// No light casts the frame's shadows: `Shadows::light`.
static const uint NO_LIGHT = 0xFFFFFFFF;

// What `lights`' `i`th scatters toward the eye at `point` seen along `way`, exposed: nothing for
// a directional light, which the fog's sun stands for.
float3 lamp(Fog fog, Light* lights, LampMaps maps, uint i, float3 point, float3 way) {
    if (lights[i].kind == 0) {
        return float3(0.0, 0.0, 0.0);
    }
    float3 to_light;
    float3 arrived = arriving(lights, i, point, to_light);
    if (lights[i].shadow != NO_LAMP_SHADOW && any(arrived > 0.0)) {
        arrived *= lamp_shadow_in_air(maps, lights, i, point, to_light);
    }
    return arrived * (fog.scattered * fog_phase(fog.anisotropy, way, to_light));
}

// What the frame's point and spot lights scatter toward the eye at `point` seen along `way`: those
// that light everywhere, then its cluster's, as shading.slang's `lit` walks them.
float3 lamps(Frame* frame, float3 point, float3 way) {
    Fog fog = frame.fog;
    Light* lights = frame.lights;
    LampMaps maps = lamp_maps(frame, frame.lamps);
    float3 sum = float3(0.0, 0.0, 0.0);
    uint found = cluster(frame, point);
    uint everywhere = frame.clusters.everywhere;
    for (uint i = 0; i < everywhere; i++) {
        sum += lamp(fog, lights, maps, i, point, way);
    }
    if (found == NO_CLUSTER) {
        for (uint i = everywhere; i < MOST_LIGHTS && i < frame.light_count; i++) {
            sum += lamp(fog, lights, maps, i, point, way);
        }
        return sum;
    }
    // Through a pointer made once, as `lit` does for AMD's driver.
    uint* at = (uint*)lights + frame.clusters.bits;
    uint count = min(at[found], MOST_IN_CLUSTER);
    uint base = frame.clusters.across * frame.clusters.down * frame.clusters.slices
        + found * frame.clusters.words;
    for (uint k = 0; k < count; k++) {
        sum += lamp(fog, lights, maps, at[base + k], point, way);
    }
    return sum;
}

// The cover's height over `xz`, from its texel there: its highest opaque surface, or its bottom
// where there's none. Past its edges, its edges' texels.
float cover_height(Cover cover, float2 xz) {
    int2 texel = clamp(int2(floor((xz - cover.corner) * cover.per_unit)), 0, int(cover.size) - 1);
    return cover.bottom + depths[cover.texture].Load(int3(texel, 0)) * cover.rise;
}

// The share of the sky's light from all around that reaches `point`, 0 to 1, as the cover hides
// it: none under cover; else the mean over `ways` azimuths, turned by `turn` (0 to 1), of 1 less
// the sine of the horizon's elevation that way. The horizon is sought at `STEPS` distances from a
// texel to `MARCH`, a geometric series moved along by `along` (0 to 1) of a step.
//
// Fog scatters the light from all round alike, so each way's slice of the upper sky counts by its
// solid angle above the horizon: 1 - sin(elevation). What's under an overhang sees no sky past the
// overhang's side, and a narrow gap seen past its edge lets in a little more than it should: the
// first distance past an edge is up to a step's ratio beyond it.
float sky_seen(Cover cover, float3 point, uint ways, float turn, float along) {
    float texel = 1.0 / cover.per_unit;
    if (cover_height(cover, point.xz) > point.y + texel) {
        return 0.0;
    }
    // Each step's distance is `ratio` times the last's, from a texel to `MARCH` over the steps.
    float ratio = pow(MARCH * cover.per_unit, 1.0 / float(STEPS));
    float first = texel * pow(ratio, along);
    float seen = 0.0;
    for (uint i = 0; i < ways; i++) {
        float angle = 2.0 * PI * (float(i) + turn) / float(ways);
        float2 way = float2(cos(angle), sin(angle));
        // The sine of the horizon's elevation that way, at least 0.
        float horizon = 0.0;
        float distance = first;
        for (uint step = 0; step < STEPS; step++) {
            float above = cover_height(cover, point.xz + way * distance) - point.y;
            if (above > 0.0) {
                horizon = max(horizon, above * rsqrt(above * above + distance * distance));
            }
            distance *= ratio;
        }
        seen += 1.0 - horizon;
    }
    return seen / float(ways);
}

// The point at `place`, 0 to 1 each way, in `froxel`, and in `way` the unit way to it from the
// eye.
float3 froxel_point(VolumeFrame volume, Fog fog, float3 eye, uint3 froxel, float3 place,
                    out float3 way) {
    float3 at = (float3(froxel) + place) / float3(float2(push.size), FOG_SLICES);
    // Through the point's way at the near plane, reversed depth 1.
    float4 near = mul(volume.world_from_clip, float4(at.xy * 2.0 - 1.0, 1.0, 1.0));
    way = normalize(near.xyz / near.w - eye);
    return eye + way * volume_distance(fog, at.z);
}

// The fog's density at `point`, as fog.slang's height fog has it, before its start.
float fog_density(Fog fog, float3 point) {
    return fog.density * exp(min(fog.falloff * (fog.height - point.y), DENSEST));
}

[shader("compute")]
[numthreads(4, 4, 4)]
void light_main(uint3 froxel: SV_DispatchThreadID) {
    if (froxel.x >= push.size.x || froxel.y >= push.size.y) {
        return;
    }
    Frame* frame = push.frame;
    VolumeFrame volume = *push.volume;
    Fog fog = frame.fog;
    float3 eye = frame.eye.xyz;
    float3 way;
    float3 p;
    float density;
    float3 sunlit;
    float sky;
    if (push.history == 0) {
        // A frame with nothing to blend into samples the froxels' middles, and looks for the sky
        // fixed ways at the steps' middles.
        p = froxel_point(volume, fog, eye, froxel, float3(0.5, 0.5, 0.5), way);
        density = fog_density(fog, p);
        // Toward the light, so the shadows' normal offset is none.
        sunlit = frame.shadows.light == NO_LIGHT
            ? float3(1.0)
            : shadowed(frame, p, fog.to_sun, fog.to_sun);
        sky = volume.cover.texture == 0
            ? 1.0
            : sky_seen(volume.cover, p, FRESH_WAYS, 0.5, 0.5);
    } else {
        // Turn the frame's place, and its ways and steps, by each froxel's own hash (Cranley and
        // Patterson's rotation), so neighbors, and the slices along a way, don't move alike and
        // brighten and darken together. Pair each point with its mirror through the middle so
        // straight edges and linear density changes cancel across the froxel.
        uint2 turn = pcg2d(uint2(froxel.x | (froxel.y << 16), froxel.z));
        uint2 next = pcg2d(turn);
        float3 turned = float3(turn, next.x) * (1.0 / 4294967296.0);
        float3 place = frac(volume.jitter + turned);
        float2 spun = float2(next.y, pcg2d(next).x) * (1.0 / 4294967296.0);
        float2 looks = frac(volume.turn + spun);
        p = froxel_point(volume, fog, eye, froxel, place, way);
        float3 q_way;
        float3 q = froxel_point(volume, fog, eye, froxel, 1.0 - place, q_way);
        density = 0.5 * (fog_density(fog, p) + fog_density(fog, q));
        // Toward the light, so the shadows' normal offset is none.
        sunlit = frame.shadows.light == NO_LIGHT
            ? float3(1.0)
            : 0.5 * (shadowed(frame, p, fog.to_sun, fog.to_sun)
                     + shadowed(frame, q, fog.to_sun, fog.to_sun));
        sky = volume.cover.texture == 0
            ? 1.0
            : 0.5 * (sky_seen(volume.cover, p, WAYS / 2, looks.x, looks.y)
                     + sky_seen(volume.cover, q, WAYS / 2, frac(looks.x + 0.5), 1.0 - looks.y));
    }
    float4 lit = float4(fog_light(*frame, way, sunlit, sky) + lamps(frame, p, way), density);
    float far_sky = sky;
    if (push.history != 0) {
        // Where the froxel's middle was among the frame before's froxels, so a still view reads
        // its own texel without mixing neighbors in.
        float3 mid_way;
        float3 middle = froxel_point(volume, fog, eye, froxel, float3(0.5, 0.5, 0.5), mid_way);
        float4 clip = mul(volume.last_clip_from_world, float4(middle, 1.0));
        float3 then = float3(clip.xy / clip.w * 0.5 + 0.5,
                             volume_depth(fog, length(middle - volume.last_eye)));
        if (clip.w > 0.0 && all(then >= 0.0) && all(then <= 1.0)) {
            SamplerState clamp_ = samplers[LINEAR_CLAMP];
            float4 last = volumes[push.history].SampleLevel(clamp_, then, 0.0);
            lit = lerp(last, lit, volume.blend);
            if (froxel.z == uint(FOG_SLICES) - 1 && push.far_sky_history != 0) {
                float last_sky = textures[push.far_sky_history].SampleLevel(clamp_, then.xy, 0.0).r;
                far_sky = lerp(last_sky, far_sky, volume.blend);
            }
        }
    }
    written[push.light][froxel] = lit;
    if (froxel.z == uint(FOG_SLICES) - 1) {
        written_2d[push.far_sky][uint3(froxel.xy, 0)] = float4(far_sky, 0.0, 0.0, 1.0);
    }
}

[shader("compute")]
[numthreads(8, 8, 1)]
void sum_main(uint3 column: SV_DispatchThreadID) {
    if (column.x >= push.size.x || column.y >= push.size.y) {
        return;
    }
    Fog fog = push.frame.fog;
    Texture3D light = volumes[push.light];
    float3 scattered = float3(0.0, 0.0, 0.0);
    float through = 1.0;
    float from = 0.0;
    for (uint slice = 0; slice < uint(FOG_SLICES); slice++) {
        float to = volume_distance(fog, float(slice + 1) / FOG_SLICES);
        float4 lit = light.Load(int4(int2(column.xy), int(slice), 0));
        float passed = exp(-lit.a * max(to - max(from, fog.start), 0.0));
        scattered += through * lit.rgb * (1.0 - passed);
        through *= passed;
        written[push.sums][uint3(column.xy, slice)] = float4(scattered, through);
        from = to;
    }
}
