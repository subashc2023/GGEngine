// The light that reaches air, for fog in its volume (fog_volume.slang) and along the ways of rays
// off the view, those that the screen's reflections step and glass's, and for lit particles
// (particles.slang). Included after shading.slang, with LIGHTS_AIR defined before it, and
// fog.slang.

#pragma once

// Of the light `fog` scatters toward the eye from all around, the share that comes as irradiance
// over π from ahead, along the eye's way; the rest comes as that from behind. Such a pair has the
// mean and the slope along the way of Henyey-Greenstein's phase function, up to a g of 2/3, past
// which no pair is as steep.
float fog_ahead(Fog fog) {
    return min(0.5 + 0.75 * fog.anisotropy, 1.0);
}

// The light from all around that the frame's fog scatters along `way` from `world`, exposed, per
// unit of light it takes out: the sky's, in the shares of it that bounce light's probes find open
// there, and what the world's surfaces send. Where no probe stands, or without them, it's the open
// sky's.
//
// Each is taken from ahead and from behind, `fog_ahead` of it from ahead. So where walls hide the
// sky ahead, the light is the wall's, however open the sky is overhead.
float3 air_light(Frame* frame, float3 world, float3 way) {
    Fog fog = frame.fog;
    Ways ways;
    ways.world = world;
    ways.vertex_normal = float3(0.0);
    ways.normal = way;
    ways.view = -way;
    float4 ahead;
    float4 behind;
    bounce_diffuse_specular(frame, ways, -way, ahead, behind);
    float3 sky_ahead = fog.ambient * ahead.a;
    float3 sky_behind = fog.ambient * behind.a;
    if (frame.specular_levels > 0) {
        SamplerState clamp_ = samplers[LINEAR_CLAMP];
        float3 toward = sky_way(frame.sky_turn, way);
        sky_ahead *= cubes[frame.irradiance].SampleLevel(clamp_, toward, 0.0).rgb;
        sky_behind *= cubes[frame.irradiance].SampleLevel(clamp_, -toward, 0.0).rgb;
    }
    return lerp(sky_behind + fog.scattered * behind.rgb, sky_ahead + fog.scattered * ahead.rgb,
                fog_ahead(fog));
}

// Four ways, to the corners of a regular tetrahedron. Whichever way a light comes from, its clamped
// cosines to them add up to 0.82 to 1.15, and to 1 in the mean over all ways. So irradiance over π
// from the four finds the mean light from all around with four lookups.
static const float3 ALL_AROUND[4] = {
    float3(0.57735027, 0.57735027, 0.57735027),
    float3(-0.57735027, -0.57735027, 0.57735027),
    float3(-0.57735027, 0.57735027, -0.57735027),
    float3(0.57735027, -0.57735027, -0.57735027),
};

// The mean light that reaches `world` from all around, before the exposure: `air_light`'s, for what
// scatters light alike every way. `view` is the unit way to the eye.
float3 air_light_all_around(Frame* frame, float3 world, float3 view) {
    Ways ways;
    ways.world = world;
    ways.vertex_normal = float3(0.0);
    ways.view = view;
    float3 sum = float3(0.0);
    [ForceUnroll]
    for (uint i = 0; i < 4; i += 2) {
        ways.normal = ALL_AROUND[i];
        float4 one;
        float4 other;
        bounce_diffuse_specular(frame, ways, ALL_AROUND[i + 1], one, other);
        sum += one.rgb + other.rgb;
        if (frame.specular_levels > 0) {
            TextureCube sky = cubes[frame.irradiance];
            SamplerState clamp_ = samplers[LINEAR_CLAMP];
            float3 toward_one = sky_way(frame.sky_turn, ALL_AROUND[i]);
            float3 toward_other = sky_way(frame.sky_turn, ALL_AROUND[i + 1]);
            sum += frame.sky_luminance
                * (one.a * sky.SampleLevel(clamp_, toward_one, 0.0).rgb
                   + other.a * sky.SampleLevel(clamp_, toward_other, 0.0).rgb);
        }
    }
    return 0.25 * sum;
}

// No light casts the frame's shadows: `Shadows::light`.
static const uint NO_LIGHT = 0xFFFFFFFF;

// How much of the sun's light reaches `world` past what shadows it and through glass, a channel
// each: all of it without shadows.
float3 air_sunlit(Frame* frame, float3 world) {
    // Toward the light, so the shadows' normal offset is none.
    float3 to_sun = frame.fog.to_sun;
    return frame.shadows.light == NO_LIGHT ? float3(1.0) : shadowed(frame, world, to_sun, to_sun);
}

// What `lights`' `i`th sends to `point` that air scatters toward the eye, seen along `way`, by a
// phase function of `g`, before the exposure. A directional light sends nothing unless `SUNS`: the
// fog's sun stands for it. With `SUNS`, a lamp nearer than the root of `nearest2` sends what it would
// from there.
float3 lamp<let SUNS : bool>(LampMaps maps, Light* lights, uint i, float3 point, float3 way,
                             float g, float nearest2) {
    bool directional = lights[i].kind == 0;
    if (directional && !SUNS) {
        return float3(0.0);
    }
    float3 to_light;
    float3 arrived = arriving(lights, i, point, to_light);
    if (SUNS && !directional) {
        float3 between = lights[i].position - point;
        // From `arriving`'s own least distance.
        arrived *= min(max(dot(between, between), 1e-4) / max(nearest2, 1e-4), 1.0);
    }
    if (any(arrived > 0.0)) {
        if (SUNS && directional) {
            if (i == maps.frame.shadows.light) {
                arrived *= shadowed(maps.frame, point, to_light, to_light);
            }
        } else if (lights[i].shadow != NO_LAMP_SHADOW) {
            arrived *= lamp_shadow_in_air(maps, lights, i, point, to_light);
        }
    }
    return arrived * fog_phase(g, way, to_light);
}

// `lamp` of all the frame's lights: those that light everywhere, then `point`'s cluster's, as
// shading.slang's `lit` walks them.
float3 lamps<let SUNS : bool>(Frame* frame, float3 point, float3 way, float g, float nearest2) {
    Light* lights = frame.lights;
    LampMaps maps = lamp_maps(frame, frame.lamps);
    float3 sum = float3(0.0);
    uint found = cluster(frame, point);
    uint everywhere = frame.clusters.everywhere;
    for (uint i = 0; i < everywhere; i++) {
        sum += lamp<SUNS>(maps, lights, i, point, way, g, nearest2);
    }
    if (found == NO_CLUSTER) {
        for (uint i = everywhere; i < MOST_LIGHTS && i < frame.light_count; i++) {
            sum += lamp<SUNS>(maps, lights, i, point, way, g, nearest2);
        }
        return sum;
    }
    // Through a pointer made once, as `lit` does for AMD's driver.
    uint* at = (uint*)lights + frame.clusters.bits;
    uint count = min(at[found], MOST_IN_CLUSTER);
    uint base = frame.clusters.across * frame.clusters.down * frame.clusters.slices
        + found * frame.clusters.words;
    for (uint k = 0; k < count; k++) {
        sum += lamp<SUNS>(maps, lights, at[base + k], point, way, g, nearest2);
    }
    return sum;
}

// How far along `way` from `origin` `fog` has taken half of the light it takes in all, when it lets
// `through` of it through, less than 1: where one point stands best for all that it scatters.
float fog_middle(Fog fog, float3 origin, float3 way, float through) {
    // From far above the fog, where it's thinner than a float holds, a falling way takes light only
    // from e^-60 of its density on.
    float rising = fog.falloff * way.y;
    float above = fog.falloff * (origin.y + way.y * fog.start - fog.height);
    float start = fog.start + (rising < 0.0 ? max(above - DENSEST, 0.0) / -rising : 0.0);
    // The optical depth to there over the density at that start, and the share by which the density
    // has changed over that at `falloff`.
    float density = fog.density * exp(clamp(-above, -DENSEST, DENSEST));
    float along = -log(0.5 + 0.5 * through) / density;
    float changed = rising * along;
    // `density * (1 - exp(-falloff * way.y * t)) / (falloff * way.y)` is the depth at `t`: its
    // inverse, by its series where the division would cancel.
    return start + (abs(changed) < 0.01 ? along * (1.0 + 0.5 * changed)
                                        : -log(max(1.0 - changed, 1e-6)) / rising);
}

// `fog_along` for a ray off the view from `origin`, which the fog's volume doesn't hold, `start` of
// it from there on as `fog_from` says. Where the fog has a volume, all of the way is lit as the air
// is in its middle (`fog_middle`): from all around by `air_light`, and by the sun past its shadows.
float4 fog_off_view(Frame* frame, float3 origin, float3 way, float distance, bool endless) {
    Fog fog = fog_from(frame.fog, frame.camera, origin);
    fog.sums = 0;
    if (!(fog.reach > 0.0)) {
        return fog_along_with(fog, frame.irradiance, frame.specular_levels, frame.sky_turn, origin,
                              way, distance, endless);
    }
    float through = transmittance(fog, origin, way, 0.0, distance, endless);
    if (!(through < 0.9999)) {
        return float4(0.0, 0.0, 0.0, 1.0);
    }
    float3 middle = origin + way * fog_middle(fog, origin, way, through);
    float3 sunlit = length(middle - frame.camera) < fog.reach ? air_sunlit(frame, middle)
                                                             : float3(fog.sun_share);
    float3 light = air_light(frame, middle, way)
        + fog_light_of(fog, 0, 0, frame.sky_turn, way, sunlit, 0.0);
    through = max(through, fog.least);
    return float4(light * (1.0 - through), through);
}
