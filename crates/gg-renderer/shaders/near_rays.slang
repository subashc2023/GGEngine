// The gather's rays: what each pixel of `near light` finds along one way of the hemisphere over its
// surface, drawn by the cosine. trace.slang includes it, and near_light.slang averages the rays.
//
// - A ray finds the lit surface it hits, or the sky. So its mean over the hemisphere is the light
//   paths find, but for what's wrong with the light that bounces on at the hit.
// - That light is the gather's own of the last frame where the view shows the hit (`shown_light`).
//   Else it's the probes', where the ray went a cell of theirs or more. Nearer, as inside a shelf,
//   probes see out over what hides the hit, so the ray goes on over it as a path does, up to
//   `NEAR_BOUNCES` times.
// - It starts over the depth's own plane, not the interpolated or bumped normal's, so a coarse
//   mesh's facets don't darken themselves. near_light.slang tilts the light toward the shading's.
//
// `NearRays` matches `Rays` in src/near.rs field for field.

#pragma once

#include "lobe.slang"

// The rays a pixel's mean holds, over which each one's share of the sky is chosen.
static const float NEAR_RAYS_AVERAGED = 1024.0;

struct NearRays {
    // From view space, X right, Y up and Z ahead, to the world.
    float4x4 world_from_ahead;
    // From the world to the clip space of the frame before, without its offset.
    float4x4 previous_clip_from_world;
    // As ao.slang's `Push` has them.
    float2 view_mul;
    float2 view_add;
    // The gather's size and the view's, in pixels.
    uint2 size;
    uint2 view;
    // View pixels across and down per pixel of the gather.
    uint step;
    // Which frame's noise to take, and the frame's number, a seed of its own.
    uint noise;
    uint seed;
    // One of this many pixels each way traces a ray this frame, `near_turn`'s.
    uint every;
    // Not 0 if there's a frame before whose light a hit takes.
    uint taken;
    // Each pixel's ray, `NEAR_RAY` words each.
    uint* found;
    // Bindless textures of what the frame before kept, near_light.slang's `Near::previous`.
    uint2 previous;
    // Takes its light to this frame's exposure.
    float scale;
    uint unused;
};

// What a pixel's rays found: their light over π, exposed; `way`, the mean of the ways it came, each
// weighed by its luminance, over that of `light`; how far the ray went, 0 where the pixel's ray
// waits for another frame; the plane it left, by its unit normal in the world; and how far ahead of
// the view that is, 0 where nothing is.
struct NearRay {
    float3 light;
    float3 way;
    float went;
    float3 normal;
    float ahead;
};

// The words a pixel's ray takes: `RAY` in src/near.rs.
static const uint NEAR_RAY = 5u;

uint near_normal_packed(float3 normal) {
    int2 octahedral = int2(round(clamp(lobe_octahedral(normal), -1.0, 1.0) * 32767.0));
    return (uint(octahedral.x) & 0xFFFFu) | (uint(octahedral.y) << 16u);
}

float3 near_normal(uint packed) {
    int2 octahedral = int2(int(packed << 16u) >> 16, int(packed) >> 16);
    return lobe_from_octahedral(float2(octahedral) / 32767.0);
}

// The way pixel `pixel`'s ray of noise `noise` takes over `normal`, drawn by its cosine.
float3 near_way(float3 normal, uint2 pixel, uint noise) {
    return near_way_by(normal, noise_at(pixel, noise));
}

// The way over `normal` that `u`, in a unit square, draws by its cosine.
float3 near_way_by(float3 normal, float2 u) {
    float r = sqrt(u.x);
    float phi = TAU * u.y;
    // A basis round the normal (Duff et al., "Building an Orthonormal Basis, Revisited", 2017).
    float s = normal.z >= 0.0 ? 1.0 : -1.0;
    float a = -1.0 / (s + normal.z);
    float b = normal.x * normal.y * a;
    float3 across = float3(1.0 + s * normal.x * normal.x * a, s * b, -s * normal.x);
    float3 along = float3(b, s + normal.y * normal.y * a, -normal.y);
    return normalize(r * cos(phi) * across + r * sin(phi) * along
                     + sqrt(max(1.0 - u.x, 1.0e-6)) * normal);
}

NearRay near_ray(uint* found, uint index) {
    uint* words = found + index * NEAR_RAY;
    float2 rg = from_halves(words[0]);
    float2 bw = from_halves(words[1]);
    NearRay ray;
    ray.light = float3(rg, bw.x);
    ray.went = bw.y;
    ray.normal = near_normal(words[2]);
    ray.ahead = asfloat(words[3]);
    uint3 steps = uint3(words[4], words[4] >> 10u, words[4] >> 20u) & 0x3FFu;
    ray.way = (float3(steps) - 511.0) / 511.0;
    return ray;
}

#if defined(NEAR_TRACES)

// The most a ray goes on over surfaces it finds nearer than a probe sees, and the least share of the
// way between probes that's far enough.
static const uint NEAR_BOUNCES = 3u;
static const float FAR_ENOUGH = 1.0;
// How far, relative, the depth the last frame kept may be from a hit's to be the hit's own, and the
// frames its light is the mean of at least.
static const float SHOWN_SLACK = 0.01;
static const float SHOWN_FRAMES = 4.0;

// The light the last frame gathered at `world`, over π and exposed, where the view showed it from
// its front, `normal`'s side.
bool shown_light(NearRays rays, float3 world, float3 normal, out float3 light) {
    light = float3(0.0);
    if (rays.taken == 0u) {
        return false;
    }
    float4 clip = mul(rays.previous_clip_from_world, float4(world, 1.0));
    if (!(clip.w > 0.0) || any(abs(clip.xy) >= clip.w)) {
        return false;
    }
    float2 at = ((clip.xy / clip.w * 0.5 + 0.5) * float2(rays.view) - 0.5) / float(rays.step);
    int2 texel = clamp(int2(round(at)), int2(0), int2(rays.size) - 1);
    float4 kept = textures[rays.previous.x].Load(int3(texel, 0));
    if (!(abs(kept.a - clip.w) <= SHOWN_SLACK * clip.w)) {
        return false;
    }
    if (textures[rays.previous.y].Load(int3(texel, 0)).a < SHOWN_FRAMES) {
        return false;
    }
    float3 to_eye = push.frame->eye.xyz - world * push.frame->eye.w;
    if (dot(to_eye, normal) <= 0.0) {
        return false;
    }
    light = kept.rgb * rays.scale;
    return true;
}

// The distance between the finest probes round `world`, or 0 past them all.
float probe_spacing(float3 world) {
    for (uint c = 0u; c < PROBE_CASCADES; c++) {
        float4 corner = push.frame->probes.corners[c];
        float3 local = (world - corner.xyz) / max(corner.w, 1.0e-6);
        if (corner.w > 0.0 && all(local >= 0.0) && all(local <= float3(PROBES) - 1.0)) {
            return corner.w;
        }
    }
    return 0.0;
}

// The sky's light along `way`, drawn at `density` by solid angle, exposed.
float3 near_sky(float3 way, float density) {
    Frame frame = loadAligned<8>(push.frame);
    if (frame.specular_levels == 0u) {
        return float3(0.0);
    }
    SamplerState clamp_ = samplers[LINEAR_CLAMP];
    float3 toward = sky_way(frame.sky_turn, way);
    float3 light;
    if (frame.radiance != 0u) {
        // The texels that span the way's share of the hemisphere, as `sky_tap` reads them.
        float size = float(frame.radiance_size);
        float texel = 4.0 * PI / (6.0 * size * size);
        float level = 0.5 * log2(1.0 / (NEAR_RAYS_AVERAGED * density) / texel);
        light = cubes[frame.radiance].SampleLevel(clamp_, toward, clamp(level, 0.0, log2(size))).rgb;
    } else {
        light = cubes[frame.specular].SampleLevel(clamp_, toward, 0.0).rgb;
    }
    return light * (frame.sky_luminance * frame.exposure);
}

// The share of an emitter's light that a ray from `start` along `way` counts, which found it at
// `at`: `probe_nee` counts the rest.
float found_share(Hit hit, Found at, float3 start, float3 way) {
    uint first = push.traced[hit.instance].emitters;
    if (push.emitter_count == 0u || first == NO_EMITTERS) {
        return 1.0;
    }
    float3 to = at.world - start;
    float solid = min(at.area * abs(dot(at.geometric, way)) / max(dot(to, to), 1.0e-6), TAU);
    float chance = emitter_chance(first + hit.primitive, start, float3(0.0), true);
    float drawn = solid > 1.0e-12 ? chance / solid : 0.0;
    float found = 1.0 / (4.0 * PI);
    return found / (found + (float(NEE_RAYS) / float(RAYS)) * drawn);
}

// The lights' light that `lit`, where a ray ended, sends on: the shadows' caster's by its maps, and
// where they don't reach by a ray, and one of the others' by a ray.
float3 near_direct<S : IScene>(S scene, Surface lit, float3 reflectance, Origin from,
                               inout Random random) {
    Frame frame = loadAligned<8>(push.frame);
    uint sun = 0xFFFFFFFFu;
    float3 light = float3(0.0);
    if (sun < frame.light_count) {
        float3 toward;
        float3 arrived = arriving(frame.lights, sun, from.x, toward);
        float n_dot_l = dot(lit.normal, toward);
        if (n_dot_l > 0.0 && dot(lit.vertex_normal, toward) > 0.0) {
            light = brdf(lit, toward, n_dot_l, push.coat) * arrived * n_dot_l
                * shadow_found(frame, scene, lit, from);
        }
    }
    if (frame.light_count > (sun < frame.light_count ? 1u : 0u)) {
        light += probe_direct_light(frame, scene, lit, reflectance, from, sun, random);
    }
    return light;
}

// The light coming to `origin` along `way`, exposed, and in `went` how far off it left something,
// `BRIGHTEST` for the sky.
float3 near_light<S : IScene>(NearRays rays, S scene, float3 origin, float3 way, float density,
                              inout Random random, out float went) {
    went = BRIGHTEST;
    float3 start = origin;
    float3 throughput = float3(1.0);
    float3 light = float3(0.0);
    uint bounce = 0u;
    bool first = true;
    Material* materials = loadAligned<8>(push.frame).materials;
    // What's blended or glass takes a turn too, as it lets the ray through.
    for (uint turn = 0u; turn <= PROBE_PASSES; turn++) {
        Hit hit = scene.nearest_face(materials, origin, way);
        if (!hit.found) {
            light += throughput * near_sky(way, density);
            break;
        }
        Found at = found(materials, hit, way);
        Material material = at.material;
        float3 geometric = at.front ? at.geometric : -at.geometric;
        bool two_sided = (push.traced[hit.instance].flags & TRACED_BOTH_FACES) != 0u;
        bool blended = (material.flags & BLENDED) != 0u;
        bool glass = material.transmission > 0.0;
        if (!at.front && !two_sided) {
            if (blended || glass) {
                // Glass's far side: what it takes, its near side took.
                origin = offset_ray(at.world, -geometric);
                continue;
            }
            went = first ? distance(start, at.world) : went;
            break;
        }
        float4 color = sampled_at(material, 0, at.uv) * material.base_color * at.color;
        if (blended && next(random) >= saturate(color.a)) {
            origin = offset_ray(at.world, -geometric);
            continue;
        }
        float far = distance(start, at.world);
        went = first ? far : went;
        first = false;
        float exposure = push.frame->exposure;
        float3 given = emitted(material, color, at.uv, at.emissive);
        if (bounce == 0u && any(given > 0.0)) {
            given *= found_share(hit, at, start, way);
        }
        light += throughput * given;
        if ((material.flags & UNLIT) != 0u) {
            break;
        }
        float4 surface = sampled_at(material, 1, at.uv);
        float2 mapped = sampled_at(material, 2, at.uv).xy * 2.0 - 1.0;
        float roughness = max(roughness_of(material, surface), PROBE_LEAST_ROUGHNESS);
        float metallic;
        Surface lit = surface_of(material, at.world, -way, geometric, at.normal, at.tangent,
                                 at.front, color.rgb, surface, roughness, mapped, push.coat, true,
                                 metallic);
        if (at.flat) {
            lit.vertex_normal = geometric;
        }
        if (glass) {
            float3 reflected;
            float3 through;
            glass_faces(material, color.rgb, max(abs(dot(lit.normal, way)), 1.0e-4), reflected,
                        through);
            float3 passed = (1.0 - metallic) * material.transmission * through;
            float share = saturate(luminance(passed));
            if (next(random) < share) {
                throughput *= passed / share;
                origin = offset_ray(at.world, -geometric);
                continue;
            }
            throughput /= max(1.0 - share, 1.0e-3);
        }
        float dielectric = lit.glossy ? 0.0 : (1.0 - metallic) * (1.0 - material.transmission);
        float3 reflectance = specular_reflectance(push.frame, push.coat, lit, dielectric);
        float3 diffuse = lit.diffuse_color * diffuse_kept(lit);
        Origin from;
        from.x = at.world;
        from.geometric = geometric;
        from.normal = lit.vertex_normal;
        from.lifted = at.lifted;
        from.lifted_far = at.lifted_far;
        light += throughput * exposure * near_direct(scene, lit, reflectance, from, random);
        float3 shown;
        bool probed = far >= FAR_ENOUGH * probe_spacing(at.world);
        if (!probed && shown_light(rays, at.world, geometric, shown)) {
            light += throughput * (diffuse + reflectance) * shown;
            break;
        }
        if (probed || bounce == NEAR_BOUNCES) {
            Ways ways;
            ways.world = at.world;
            ways.vertex_normal = lit.vertex_normal;
            ways.normal = lit.normal;
            ways.view = -way;
            float smooth = 1.0 - roughness;
            float3 toward = normalize(lerp(lit.normal, reflect(way, lit.normal),
                                           smooth * (sqrt(smooth) + roughness)));
            float4 diffused;
            float4 mirrored;
            bounce_for_probe(push.frame, ways, toward, diffused, mirrored);
            float3 bounced = diffused.rgb * diffuse + mirrored.rgb * reflectance;
            Frame frame = loadAligned<8>(push.frame);
            if (frame.specular_levels > 0u) {
                SamplerState clamp_ = samplers[LINEAR_CLAMP];
                bounced += frame.sky_luminance
                    * (cubes[frame.irradiance]
                               .SampleLevel(clamp_, sky_way(frame.sky_turn, lit.normal), 0.0)
                               .rgb * diffused.a * diffuse
                       + cubes[frame.specular]
                               .SampleLevel(clamp_, sky_way(frame.sky_turn, toward),
                                            roughness * float(frame.specular_levels - 1))
                               .rgb * mirrored.a * reflectance);
            }
            light += throughput * exposure * bounced;
            break;
        }
        // On over the surface, by the cosine, as if all it reflects were diffuse.
        bounce++;
        throughput *= diffuse + reflectance;
        float2 u = float2(next(random), next(random));
        way = near_way_by(lit.vertex_normal, u);
        if (dot(way, geometric) <= 0.0) {
            break;
        }
        density = max(dot(way, lit.vertex_normal), 1.0e-3) / PI;
        origin = offset_ray(at.world + geometric * at.lifted, geometric);
        start = origin;
    }
    return light;
}

// Which pixel of each `every` by `every` traces in frame `frame`, so that all do by turns.
uint2 near_turn(uint every, uint frame) {
    static const uint2 TURNS[4] = { uint2(0, 0), uint2(1, 1), uint2(1, 0), uint2(0, 1) };
    return every == 1u ? uint2(0u) : TURNS[frame & 3u];
}

[ForceInline]
void near_pixel<S : IScene>(S scene, uint2 thread) {
    NearRays rays = loadAligned<16>((NearRays*)push.probes);
    uint2 pixel = thread * rays.every + near_turn(rays.every, rays.seed);
    if (any(pixel >= rays.size)) {
        return;
    }
    uint* out = rays.found + (pixel.y * rays.size.x + pixel.x) * NEAR_RAY;
    float z = asfloat(out[3]);
    if (!(z > 0.0)) {
        return;
    }
    // Kept across the walks as a word.
    uint packed = out[2];
    float3 normal = near_normal(packed);
    float2 uv = (float2(pixel * rays.step) + 0.5) / float2(rays.view);
    float3 center = float3((rays.view_mul * uv + rays.view_add) * z, z);
    float3 way = near_way(normal, pixel, rays.noise);
    float3 world = mul(rays.world_from_ahead, float4(center, 1.0)).xyz;
    // The view may draw a coarser level of the mesh than rays find.
    float lift = max(1.0e-3, 2.0e-3 * length(center));
    float3 origin = offset_ray(world + normal * lift, normal);

    Random random = seeded(pixel, rays.seed);
    float went;
    float3 light = near_light(rays, scene, origin, way, max(dot(way, normal), 1.0e-3) / PI, random,
                              went);
    light = min(finite(max(light, 0.0)), BRIGHTEST);
    float3 ways = way * luminance(light);
    if (push.emitter_count > 0u) {
        // An emitter drawn by its light, which a ray in thousands would find.
        float3 toward;
        float3 flux;
        float2 u = noise_at(pixel, rays.noise + 23u);
        probe_nee(loadAligned<8>(push.frame), scene, origin, 1.0, u, random, toward, flux);
        float3 lit = finite(flux * max(dot(toward, near_normal(packed)), 0.0) / PI);
        light = min(light + lit, BRIGHTEST);
        ways += toward * luminance(lit);
    }
    ways /= max(luminance(light), 1.0e-20);
    out[0] = halves(light.r, light.g);
    out[1] = halves(light.b, clamp(went, 1.0e-3, BRIGHTEST));
    uint3 steps = uint3(round(clamp(ways, -1.0, 1.0) * 511.0 + 511.0));
    out[4] = steps.x | (steps.y << 10u) | (steps.z << 20u);
}

[shader("compute")]
[numthreads(8, 8, 1)]
void near_main(uint3 thread: SV_DispatchThreadID) {
#if defined(PROBES_USE_WALKED)
    Rewalked scene;
#else
    Queried scene;
    scene.address = push.trace->scene;
#endif
    near_pixel(scene, thread.xy);
}

#endif
