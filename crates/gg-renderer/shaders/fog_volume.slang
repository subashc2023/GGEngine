// The fog's volume, as src/fog.rs's `FogPass` records it: froxels across and down the view's ways,
// and in slices from the eye that thicken with distance (fog.slang's `volume_depth`).
//
// - `light_main`, a thread a froxel: at a point in it, the fog's density and the light it scatters
//   toward the eye, per unit of density: the sun's shadowed, and the point and spot lights' that
//   light everywhere or in its cluster, unshadowed, by the same phase function. The point moves
//   through the froxel frame by frame, and each frame's light is blended into the last frame's
//   where the point was then, so slices don't band and shadows' edges don't step.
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

[[vk::binding(2, 0)]] [format("rgba16f")] RWTexture3D<float4> written[];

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
    uint unused;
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
    uint unused;
};
[[vk::push_constant]] ConstantBuffer<VolumePush> push;

// No light casts the frame's shadows: `Shadows::light`.
static const uint NO_LIGHT = 0xFFFFFFFF;

// What `lights`' `i`th scatters toward the eye at `point` seen along `way`, exposed: nothing for
// a directional light, which the fog's sun stands for.
float3 lamp(Fog fog, Light* lights, uint i, float3 point, float3 way) {
    if (lights[i].kind == 0) {
        return float3(0.0, 0.0, 0.0);
    }
    float3 to_light;
    float3 arrived = arriving(lights, i, point, to_light);
    return arrived * (fog.scattered * fog_phase(fog.anisotropy, way, to_light));
}

// What the frame's point and spot lights scatter toward the eye at `point` seen along `way`: those
// that light everywhere, then its cluster's, as shading.slang's `lit` walks them.
float3 lamps(Frame* frame, float3 point, float3 way) {
    Fog fog = frame.fog;
    Light* lights = frame.lights;
    float3 sum = float3(0.0, 0.0, 0.0);
    uint found = cluster(frame, point);
    uint everywhere = frame.clusters.everywhere;
    for (uint i = 0; i < everywhere; i++) {
        sum += lamp(fog, lights, i, point, way);
    }
    if (found == NO_CLUSTER) {
        for (uint i = everywhere; i < frame.light_count; i++) {
            sum += lamp(fog, lights, i, point, way);
        }
        return sum;
    }
    // Through a pointer made once, as `lit` does for AMD's driver.
    uint* at = (uint*)lights + frame.clusters.bits;
    uint first = at[2 * found];
    uint end = at[2 * found + 1];
    uint words = 2 * frame.clusters.across * frame.clusters.down * frame.clusters.slices
        + found * frame.clusters.words;
    for (uint word = first; word < end; word++) {
        uint bits = at[words + word];
        while (bits != 0) {
            uint bit = firstbitlow(bits);
            bits &= bits - 1;
            sum += lamp(fog, lights, everywhere + word * 32 + bit, point, way);
        }
    }
    return sum;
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
    // A frame with nothing to blend into samples the froxels' middles. Others turn the frame's
    // place by each froxel's own hash (Cranley and Patterson's rotation), so neighbors, and the
    // slices along a way, don't move alike and brighten and darken together.
    float3 place = float3(0.5, 0.5, 0.5);
    if (push.history != 0) {
        uint2 turn = pcg2d(uint2(froxel.x | (froxel.y << 16), froxel.z));
        float3 turned = float3(turn, pcg2d(turn).x) * (1.0 / 4294967296.0);
        place = frac(volume.jitter + turned);
    }
    float3 at = (float3(froxel) + place) / float3(float2(push.size), FOG_SLICES);
    // Through the point's way at the near plane, reversed depth 1.
    float4 near = mul(volume.world_from_clip, float4(at.xy * 2.0 - 1.0, 1.0, 1.0));
    float3 eye = frame.eye.xyz;
    float3 way = normalize(near.xyz / near.w - eye);
    float3 point = eye + way * volume_distance(fog, at.z);
    float density = fog.density * exp(min(fog.falloff * (fog.height - point.y), DENSEST));
    // Toward the light, so the shadows' normal offset is none.
    float sunlit = frame.shadows.light == NO_LIGHT
        ? 1.0
        : shadowed(frame, point, fog.to_sun, fog.to_sun);
    float4 lit = float4(fog_light(*frame, way, sunlit) + lamps(frame, point, way), density);
    if (push.history != 0) {
        // Where the point was among the frame before's froxels, by their middles.
        float4 clip = mul(volume.last_clip_from_world, float4(point, 1.0));
        float3 then = float3(clip.xy / clip.w * 0.5 + 0.5,
                             volume_depth(fog, length(point - volume.last_eye)));
        if (clip.w > 0.0 && all(then >= 0.0) && all(then <= 1.0)) {
            SamplerState clamp_ = samplers[LINEAR_CLAMP];
            float4 last = volumes[push.history].SampleLevel(clamp_, then, 0.0);
            lit = lerp(last, lit, volume.blend);
        }
    }
    written[push.light][froxel] = lit;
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
