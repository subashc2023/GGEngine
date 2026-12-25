// Height fog, included after mesh.slang: what the frame's fog does to light from a point on its
// way to the eye. fogging.slang's pass applies it to what's opaque, the sky included. What blends
// applies it to itself: per fragment, or, on the engine's quad (sprites, glyphs, particles), at
// its corners, between which the fog changes too little to tell.
//
// Density at height y is `density * exp(-falloff * (y - height))`. Along a ray from `origin` the
// unit way `way`, from `start` along it to a point `length` further, the optical depth is
// `density * length * exp(-falloff * (y_low - height)) * (1 - exp(-z)) / z`, where
// `z = falloff * |way.y| * length` and y_low is the lower end's height, where the fog's densest.
// Taken from there, nothing grows past the ends' density, as a form from the eye would where the
// ray falls far below it. To the sky, a rising ray takes `density * exp(-falloff * (y_start -
// height)) / (falloff * way.y)`; any other takes all the light.
//
// Each point of the ray gets the same light, so in-scattering plus what's let through,
// `exp(-depth)`, is `light * (1 - exp(-depth))` (single scattering, no shadows). The light:
// - ambient: the sky's diffuse light the way the eye looks, from its irradiance cube, as the sky's
//   light from round that way would scatter; without a sky, the fog's color alone.
// - the sun's: Henyey-Greenstein's phase function, a lobe toward the sun as narrow as `anisotropy`
//   makes it, normalized over the sphere so it scatters no more than reaches it (Henyey and
//   Greenstein, "Diffuse Radiation in the Galaxy", 1941). It's scaled by `sun_share`.
//
// Within the fog's volume (`sums` not 0), the way to a point is read from the sums that
// fog_volume.slang adds up front to back, where the sun's light is shadowed instead of scaled, and
// the light from all around is what reaches the air. Past the volume's reach, the closed form goes
// on from its far side, carrying the final slice's temporally blended share of it (`far_sky`).
//
// air.slang's `fog_off_view` lights the ways of rays off the view as the volume lights the air.
//
// What's let through is `least` or more, the opacity's cap, over the whole way.

#pragma once

#include "common.slang"

#if !defined(GG_MEDIUM_T_EPS)
#define GG_MEDIUM_T_EPS
// Transmittance floor when inverting medium attenuation (`unhazed`, `unfogged`), preventing
// division blow-up and fp16 quantization noise in opaque fog or distant haze.
static const float MEDIUM_T_EPS = 0.05;
#endif

// 1 over a sphere's 4π steradians: an isotropic phase function's value.
static const float PER_STERADIAN = 0.0795774715;
// The most the density's exponent below the fog's height grows, e^60, so the optical depth stays
// finite. Past it, no light gets through at any density anyway.
static const float DENSEST = 60.0;
// The most optical depth taken: e^-80 lets through less than a half float holds.
static const float DEEPEST = 80.0;
// The volume's slices from the eye: `SLICES` in src/fog.rs.
static const float FOG_SLICES = 64.0;

// The share of the light, 0 to 1, the fog lets through between `from` and `to` along `way` from
// `origin`, or from `from` to infinitely far if `endless`. Neither end is nearer than its start.
float transmittance(Fog fog, float3 origin, float3 way, float from, float to, bool endless) {
    from = max(from, fog.start);
    float along = to - from;
    if (!endless && !(along > 0.0)) {
        return 1.0;
    }
    float y = origin.y + way.y * from;
    float k = fog.falloff;
    float rising = k * way.y;
    float depth;
    if (endless) {
        // Rising, it thins forever; otherwise it never ends.
        if (!(rising > 1e-6)) {
            return 0.0;
        }
        depth = fog.density * exp(min(k * (fog.height - y), DENSEST)) / rising;
    } else {
        float low = min(y, y + way.y * along);
        float z = abs(rising) * along;
        // The series for small z, where the division would cancel.
        float spread =
            z < 0.01 ? along * (1.0 - z * (0.5 - z / 6.0)) : (1.0 - exp(-z)) / abs(rising);
        depth = fog.density * exp(min(k * (fog.height - low), DENSEST)) * spread;
    }
    return exp(-min(depth, DEEPEST));
}

// Henyey-Greenstein's phase function of `g`, per steradian, for light coming from `to_light` seen
// along `way`, both unit vectors.
float fog_phase(float g, float3 way, float3 to_light) {
    float spread = 1.0 + g * g - 2.0 * g * dot(way, to_light);
    return PER_STERADIAN * (1.0 - g * g) / (spread * sqrt(spread));
}

// The light `fog` scatters toward the eye, exposed, per unit of light it takes out, seen along
// `way`: the ambient light times `sky` (modulated by sky `irradiance` when `specular_levels > 0`),
// and the sun's times its phase and `sunlit`, a channel each.
float3 fog_light_of(Fog fog, uint irradiance, uint specular_levels, float2 sky_turn, float3 way,
                    float3 sunlit, float sky) {
    float3 light = fog.ambient * sky;
    if (specular_levels > 0) {
        SamplerState clamp_ = samplers[LINEAR_CLAMP];
        light *= cubes[irradiance].SampleLevel(clamp_, sky_way(sky_turn, way), 0.0).rgb;
    }
    return light + fog.sun * (sunlit * fog_phase(fog.anisotropy, way, fog.to_sun));
}

// The light the fog scatters toward the eye, exposed, per unit of light it takes out, seen along
// `way`: the ambient light times `sky`, the share of the sky's light reaching the point, and the
// sun's times its phase and `sunlit`, a channel each.
float3 fog_light(Frame frame, float3 way, float3 sunlit, float sky) {
    return fog_light_of(frame.fog, frame.irradiance, frame.specular_levels, frame.sky_turn, way,
                        sunlit, sky);
}

// How deep among the volume's slices `distance` from the eye is: 0 at the eye, 1 at its reach. The
// slices thicken with distance, like the clusters' do.
float volume_depth(Fog fog, float distance) {
    return log2(1.0 + distance / fog.near) * fog.depth_scale;
}

// The distance from the eye `depth` among the volume's slices is: `volume_depth` undone.
float volume_distance(Fog fog, float depth) {
    return fog.near * (exp2(depth / fog.depth_scale) - 1.0);
}

// The volume's sums to `distance` along `way` from `origin`, within its reach: rgb, the light
// scattered toward the eye; a, the share let through. Outputs the projected froxel `uv`. Each
// slice's sum is at its far side, and the first slice's starts from nothing at the eye.
float4 volume_sums(Fog fog, float3 origin, float3 way, float distance, out float2 uv) {
    float4 clip = mul(fog.clip_from_world, float4(origin + way * distance, 1.0));
    uv = clip.xy / clip.w * 0.5 + 0.5;
    float slices = volume_depth(fog, distance) * FOG_SLICES;
    float3 at = float3(uv, (max(slices, 1.0) - 0.5) / FOG_SLICES);
    float4 sums = volumes[fog.sums].SampleLevel(samplers[LINEAR_CLAMP], at, 0.0);
    float near = saturate(slices);
    return float4(sums.rgb * near, lerp(1.0, sums.a, near));
}

// Adjusts `fog.start` for a secondary ray starting at `origin` so total optical path length from
// `camera` respects `fog.start` without skipping fog on reflections or refractions past it.
Fog fog_from(Fog fog, float3 camera, float3 origin) {
    fog.start = max(fog.start - length(origin - camera), 0.0);
    return fog;
}

// What `fog` does to light from `distance` along unit `way` from `origin`, or from infinitely far
// if `endless`: rgb, the light it scatters toward the eye, exposed; a, the share it lets through.
// Uses the volume's sums when `fog.sums != 0`, and closed-form height fog beyond or without it.
float4 fog_along_with(Fog fog, uint irradiance, uint specular_levels, float2 sky_turn,
                      float3 origin, float3 way, float distance, bool endless) {
    if (!(fog.density > 0.0)) {
        return float4(0.0, 0.0, 0.0, 1.0);
    }
    if (fog.sums == 0) {
        float3 light = fog_light_of(fog, irradiance, specular_levels, sky_turn, way,
                                    float3(fog.sun_share), 1.0);
        float through = max(transmittance(fog, origin, way, 0.0, distance, endless), fog.least);
        return float4(light * (1.0 - through), through);
    }
    bool past = endless || distance > fog.reach;
    float2 uv;
    float4 sums = volume_sums(fog, origin, way, past ? fog.reach : distance, uv);
    if (past) {
        float sky = fog.far_sky != 0
            ? textures[fog.far_sky].SampleLevel(samplers[LINEAR_CLAMP], uv, 0.0).r
            : 1.0;
        float3 light = fog_light_of(fog, irradiance, specular_levels, sky_turn, way,
                                    float3(fog.sun_share), sky);
        float rest = transmittance(fog, origin, way, fog.reach, distance, endless);
        sums = float4(sums.rgb + sums.a * light * (1.0 - rest), sums.a * rest);
    }
    // The opacity's cap on the whole way. Where the light is alike all along, this is the closed
    // form's `light * (1 - through)`.
    float through = max(sums.a, fog.least);
    float lost = 1.0 - sums.a;
    return float4(lost > 1e-6 ? sums.rgb * ((1.0 - through) / lost) : sums.rgb, through);
}

// Closed-form analytic height fog (`sums == 0`) along a secondary ray from `origin` along unit
// `way` for `distance` (or to infinity if `endless`).
float4 fog_along_analytic(Fog fog, uint irradiance, uint specular_levels, float2 sky_turn,
                          float3 origin, float3 way, float distance, bool endless) {
    fog.sums = 0;
    return fog_along_with(fog, irradiance, specular_levels, sky_turn, origin, way, distance,
                          endless);
}

// What the frame's fog does to light from `distance` along `way`, a unit vector, from `origin`, or
// from infinitely far if `endless`: rgb, the light it scatters toward the eye, exposed; a, the
// share it lets through.
float4 fog_along(Frame frame, float3 origin, float3 way, float distance, bool endless) {
    return fog_along_with(frame.fog, frame.irradiance, frame.specular_levels, frame.sky_turn,
                          origin, way, distance, endless);
}

// The ray the view sees a point along, and the point's distance on it.
struct ViewRay {
    float3 origin;
    float3 way;
    float distance;
};

// The view's ray to `point`: from the camera, with perspective; without, the view's one way, from
// the camera's plane.
ViewRay view_ray(Frame frame, float3 point) {
    ViewRay ray;
    if (frame.eye.w != 0.0) {
        ray.origin = frame.eye.xyz;
        float3 to = point - ray.origin;
        ray.distance = length(to);
        ray.way = ray.distance > 0.0 ? to / ray.distance : float3(0.0, 1.0, 0.0);
    } else {
        ray.way = -frame.eye.xyz;
        ray.distance = dot(point - frame.camera, ray.way);
        ray.origin = point - ray.way * ray.distance;
    }
    return ray;
}

// `fog_along` for `world`, along the view's ray to it.
float4 fog_at(Frame frame, float3 world) {
    ViewRay ray = view_ray(frame, world);
    return fog_along(frame, ray.origin, ray.way, ray.distance, false);
}

// `color`, alpha not multiplied in, fogged by `fog` from `fog_at` where it is. Blended by its
// alpha, it trades the fog behind it, which the fog's pass applied, for the fog in front. Kept to
// `BRIGHTEST`: a sharp lobe toward a bright sun scatters more.
float4 fogged(float4 fog, float4 color) {
    return float4(min(color.rgb * fog.a + fog.rgb, BRIGHTEST), color.a);
}

// Removes height fog `fog` (from `fog_at` or `fog_along_with`) from `color`, clamping
// transmittance at `MEDIUM_T_EPS`.
float3 unfogged(float4 fog, float3 color) {
    if (fog.a >= 1.0 && all(fog.rgb == float3(0.0))) {
        return color;
    }
    return max((color - fog.rgb) / max(fog.a, MEDIUM_T_EPS), 0.0);
}

// `fogged` for alpha multiplied in: of an additive color, alpha 0, the fog lets its share through
// and adds none of its own.
float4 fogged_premultiplied(float4 fog, float4 color) {
    return float4(min(color.rgb * fog.a + fog.rgb * color.a, BRIGHTEST), color.a);
}
