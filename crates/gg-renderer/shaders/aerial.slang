// Aerial perspective, included by shading.slang, reflections.slang and particles.slang: the
// atmosphere's haze before what it lights, from the froxels atmosphere.slang's `aerial_main` writes,
// sampled as the reference's RenderRayMarchingPS samples its volume
// (github.com/sebh/UnrealEngineSkyAtmosphere, MIT licensed, Copyright (c) 2020 Epic Games, Inc.).

#pragma once

#if !defined(GG_MEDIUM_T_EPS)
#define GG_MEDIUM_T_EPS
// Transmittance floor when inverting medium attenuation (`unhazed`, `unfogged`), preventing
// division blow-up and fp16 quantization noise in opaque fog or distant haze.
static const float MEDIUM_T_EPS = 0.05;
#endif

// The froxels' slices and each one's reach, in meters: `SLICES` and `SLICE_KM` in atmosphere.slang.
static const float AERIAL_SLICES = 32.0;
static const float AERIAL_SLICE = 4000.0;

// Samples the aerial perspective froxels along direction UV `uv` at `distance` (meters): returns
// `float4(inscatter_exposed, transmittance)`. Blends the two slices round `distance`, fading to
// none within the first half slice. Identity `float4(0, 0, 0, 1)` without an atmosphere.
float4 aerial_sample(Aerial aerial, float exposure, float2 uv, float distance) {
    if (aerial.luminance <= 0.0 || !(distance > 0.0)) {
        return float4(0.0, 0.0, 0.0, 1.0);
    }
    float slice = distance / AERIAL_SLICE;
    float weight = 1.0;
    if (slice < 0.5) {
        weight = saturate(slice * 2.0);
        slice = 0.5;
    }
    // Between the slices' middles, which go as the square root of the distance through their reach.
    float between = sqrt(slice / AERIAL_SLICES) * AERIAL_SLICES - 0.5;
    between = clamp(between, 0.0, AERIAL_SLICES - 1.0);
    float below = floor(between);
    float above = min(below + 1.0, AERIAL_SLICES - 1.0);
    // Half a froxel in from a tile's sides, so a sample reads its own slice alone.
    float across = clamp(uv.x * AERIAL_SLICES, 0.5, AERIAL_SLICES - 0.5);
    Texture2D froxels = textures[aerial.texture];
    SamplerState clamp_ = samplers[LINEAR_CLAMP];
    float tiles = AERIAL_SLICES * AERIAL_SLICES;
    float2 at_near = float2((across + below * AERIAL_SLICES) / tiles, uv.y);
    float2 at_far = float2((across + above * AERIAL_SLICES) / tiles, uv.y);
    float4 near = froxels.SampleLevel(clamp_, at_near, 0.0);
    float4 far = froxels.SampleLevel(clamp_, at_far, 0.0);
    float4 haze = lerp(near, far, between - below) * weight;
    return float4(haze.rgb * (aerial.luminance * exposure), saturate(1.0 - haze.a));
}

// Aerial perspective from `camera` to `world`: `float4(inscatter_exposed, transmittance)`.
float4 aerial_at(Aerial aerial, float3 camera, float exposure, float3 world) {
    if (aerial.luminance <= 0.0) {
        return float4(0.0, 0.0, 0.0, 1.0);
    }
    float4 clip = mul(aerial.clip_from_world, float4(world, 1.0));
    float2 uv = clip.w > 0.0 ? saturate(clip.xy / clip.w * 0.5 + 0.5) : float2(0.5, 0.5);
    return aerial_sample(aerial, exposure, uv, length(world - camera));
}

// Aerial perspective along a secondary ray from `from` to `to`: `float4(inscatter_exposed,
// transmittance)`. Projects the ray direction through `aerial.clip_from_world`, falling back to a
// horizon-elevation lookup when the ray points behind the camera.
float4 aerial_between(Aerial aerial, float exposure, float3 from, float3 to) {
    if (aerial.luminance <= 0.0) {
        return float4(0.0, 0.0, 0.0, 1.0);
    }
    float3 delta = to - from;
    float distance = length(delta);
    if (!(distance > 0.0)) {
        return float4(0.0, 0.0, 0.0, 1.0);
    }
    float3 dir = delta / distance;
    float4 clip = mul(aerial.clip_from_world, float4(dir, 0.0));
    float2 uv = clip.w > 1.0e-5
        ? saturate(clip.xy / clip.w * 0.5 + 0.5)
        : float2(0.5, saturate(0.5 - 0.5 * dir.y));
    return aerial_sample(aerial, exposure, uv, distance);
}

// Removes aerial perspective `haze` (from `aerial_at` or `aerial_between`) from `color`, clamping
// transmittance at `MEDIUM_T_EPS`.
float3 unhazed(float4 haze, float3 color) {
    if (haze.a >= 1.0 && all(haze.rgb == float3(0.0))) {
        return color;
    }
    return max((color - haze.rgb) / max(haze.a, MEDIUM_T_EPS), 0.0);
}

// `color`, lit at `world`, seen through the haze: dimmed by the transmittance, plus the light
// scattered toward the viewer times the sun's illuminance and the exposure. Unchanged without an
// atmosphere.
float3 hazed(Frame* frame, float3 world, float3 color) {
    Aerial aerial = frame.aerial;
    if (aerial.luminance <= 0.0) {
        return color;
    }
    float4 haze = aerial_at(aerial, frame.camera, frame.exposure, world);
    return color * haze.a + haze.rgb;
}
