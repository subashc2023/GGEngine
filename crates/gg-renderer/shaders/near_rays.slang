// The gather's rays: what each pixel of `near light` finds along one way of the hemisphere over its
// surface, drawn by the cosine. trace.slang includes it, and near_light.slang averages the rays.
//
// - A ray finds the lit surface it hits, or the sky. So its mean over the hemisphere is the light
//   paths find, but for what's wrong with the light that bounces on at the hit.
// - That light is the probes', where the ray went a cell of theirs or more. Nearer, as inside a shelf,
//   probes see out over what hides the hit, and so they do round a lamp, as inside its shade. There
//   it's the gather's own of the last frame where the view shows the hit (`shown_light`), and else the
//   ray goes on over the hit as a path does, up to `NEAR_BOUNCES` times.
// - It goes more often where a probe near it has found much light (`guided_way`), as at a lampshade's
//   inside or a sunlit sill. Drawn by the cosine alone, few rays of a pixel's find those.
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
// waits for another frame; what the ray counts for, `guided_way`'s `over`; the plane it left, by its
// unit normal in the world; and how far ahead of the view that is, 0 where nothing is.
struct NearRay {
    float3 light;
    float3 way;
    float went;
    float over;
    float3 normal;
    float ahead;
};

// The words a pixel's ray takes: `RAY` in src/near.rs.
static const uint NEAR_RAY = 5u;
// What a ray's `over` is kept in steps of, in a byte: it's under 5.
static const float OVER_STEPS = 51.0;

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
    return turned_from(normal, sqrt(u.x), sqrt(max(1.0 - u.x, 1.0e-6)), TAU * u.y);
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
    uint3 steps = uint3(words[4], words[4] >> 8u, words[4] >> 16u) & 0xFFu;
    ray.way = (float3(steps) - 127.0) / 127.0;
    ray.over = float(words[4] >> 24u) / OVER_STEPS;
    return ray;
}

#if defined(NEAR_TRACES)

// The most a ray goes on over surfaces it finds nearer than a probe sees, and the least share of the
// way between probes that's far enough.
static const uint NEAR_BOUNCES = 3u;
// The least roughness of what a ray lights where it ends. A lamp's glare off its own brass comes to
// few of a thousand rays, each far brighter than all others, so it shows as sparks. A wider lobe sends
// as much light to more of them.
static const float NEAR_LEAST_ROUGHNESS = 0.6;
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

// How many ways a ray is picked from, how many of those go round a lamp, and the least a way counts
// there, of their mean: a probe stands off the point, so it can miss what the point sees.
static const uint GUIDE_PICKS = 12u;
static const uint LAMP_PICKS = 3u;
static const float GUIDE_LEAST = 0.3;
// The light that comes by `way` to the probe whose guide starts at `origin`, up to a scale.
float guide_light(Texture2D guides, uint2 origin, float3 way) {
    uint2 cell = guide_cell(way);
    float4 cells = guides.Load(int3(int2(origin + cell / 2u), 0));
    return guide_density(way, max(cells[(cell.y & 1u) * 2u + (cell.x & 1u)], 0.0));
}

// A way over `normal` at `world`, picked from `GUIDE_PICKS`, most drawn by the cosine and the rest
// round the lamps, by how much light one of the probes round the point found that way; and in `over`,
// what its light counts for, so that the mean is what the cosine's ways give (Talbot et al.,
// "Importance Resampling for Global Illumination", 2005). `first` is the first of them, and the rest
// stand round it in a lattice. By steps of `noise_at`'s own sequence, the pixels beside this one
// would pick from the same ways, find or miss a bright spot together, and blur into patches.
float3 guided_way(float3 world, float3 normal, float2 first, inout Random random, out float over) {
    over = 1.0;
    Probes probes = push.frame->probes;
    float3 plain = near_way_by(normal, first);
    uint c = 0u;
    float3 local = float3(0.0);
    for (; c < PROBE_CASCADES; c++) {
        float4 corner = probes.corners[c];
        local = (world + normal * (NORMAL_BIAS * corner.w) - corner.xyz) / max(corner.w, 1.0e-6);
        if (corner.w > 0.0 && all(local >= 0.0) && all(local <= float3(PROBES) - 1.001)) {
            break;
        }
    }
    if (c == PROBE_CASCADES) {
        return plain;
    }
    // One of the eight round the point, by how near it is, of those before the surface that are on.
    // Beside a wall half of them are in it or past it: they're off, or saw another room.
    float3 base = floor(local);
    float3 part = local - base;
    uint slot = probes.wraps[c].w;
    uint index = 0u;
    float near = 0.0;
    for (uint k = 0u; k < 8u; k++) {
        uint3 step = uint3(k & 1u, (k >> 1u) & 1u, k >> 2u);
        uint there = probe_index((probes.wraps[c].xyz + uint3(base) + step) % PROBES);
        float4 state = textures[probes.states].Load(int3(int2(probe_texel(slot, there)), 0));
        float3 to_probe = probes.corners[c].xyz - world
            + (base + float3(step) + state.xyz) * probes.corners[c].w;
        if (state.w >= 1.0 && dot(to_probe, normal) > 0.0) {
            float3 along = select(step != 0u, part, 1.0 - part);
            float weight = along.x * along.y * along.z;
            near += weight;
            index = next(random) * near < weight ? there : index;
        }
    }
    if (!(near > 0.0)) {
        return plain;
    }
    Texture2D guides = textures[probes.irradiance];
    uint2 origin = guide_origin(slot, index);
    Lamps lamps = lamps_round(push.frame, world);
    float3 ways[GUIDE_PICKS];
    float light[GUIDE_PICKS];
    float drawn[GUIDE_PICKS];
    float mean = 0.0;
    uint round = 0u;
    for (uint i = 0u; i < GUIDE_PICKS; i++) {
        float2 v = frac(first + float2(float(i), float(5u * i % GUIDE_PICKS)) / float(GUIDE_PICKS));
        float3 way;
        if (i < GUIDE_PICKS - LAMP_PICKS || !round_lamp(lamps, float3(v, next(random)), way)) {
            way = near_way_by(normal, v);
        } else {
            round++;
        }
        ways[i] = way;
    }
    float of_cosine = float(GUIDE_PICKS - round) / float(GUIDE_PICKS);
    for (uint i = 0u; i < GUIDE_PICKS; i++) {
        float cosine = max(dot(ways[i], normal), 0.0) / PI;
        float by_lamps;
        float peak = lamp_peak(lamps, ways[i], by_lamps);
        light[i] = cosine > 0.0 ? guide_light(guides, origin, ways[i]) * max(peak, 1.0) : 0.0;
        // What a way drawn by the cosine alone would count for.
        drawn[i] = cosine > 0.0
            ? cosine / (of_cosine * cosine + (1.0 - of_cosine) * by_lamps) : 0.0;
        mean += light[i] * drawn[i] / float(GUIDE_PICKS);
    }
    if (!(mean > 0.0)) {
        return plain;
    }
    float least = GUIDE_LEAST * mean;
    float total = 0.0;
    for (uint i = 0u; i < GUIDE_PICKS; i++) {
        total += (light[i] + least) * drawn[i];
    }
    float left = next(random) * total;
    uint picked = 0u;
    for (; picked < GUIDE_PICKS - 1u; picked++) {
        left -= (light[picked] + least) * drawn[picked];
        if (left < 0.0) {
            break;
        }
    }
    if (!(drawn[picked] > 0.0)) {
        return plain;
    }
    over = total / float(GUIDE_PICKS) / (light[picked] + least);
    return ways[picked];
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

// The lights' light that `lit`, where a ray ended, sends on: one light's, by a ray. The sun too:
// its maps draw only the tiles the view reads, so they show points off the view as lit.
float3 near_direct<S : IScene>(S scene, Surface lit, float3 reflectance, Origin from,
                               inout Random random) {
    Frame frame = loadAligned<8>(push.frame);
    if (frame.light_count == 0u) {
        return float3(0.0);
    }
    return probe_direct_light(frame, scene, lit, reflectance, from, 0xFFFFFFFFu, random);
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
        float far = distance(start, at.world);
        float apart = texels_apart(at.uv_area, at.area, far);
        float4 color = sampled_wide(material, 0, at.uv, apart) * material.base_color * at.color;
        if (blended && next(random) >= saturate(color.a)) {
            origin = offset_ray(at.world, -geometric);
            continue;
        }
        went = first ? far : went;
        first = false;
        float exposure = push.frame->exposure;
        float3 given = emitted_wide(material, color, at.uv, apart, at.emissive);
        if (bounce == 0u && any(given > 0.0)) {
            given *= found_share(hit, at, start, way);
        }
        light += throughput * given * push.frame->emission_shown;
        if ((material.flags & UNLIT) != 0u) {
            break;
        }
        float4 surface = sampled_wide(material, 1, at.uv, apart);
        float roughness = max(roughness_of(material, surface), NEAR_LEAST_ROUGHNESS);
        float metallic;
        // Without its normal map, as a probe's ray does.
        Surface lit = surface_of(material, at.world, -way, geometric, at.normal, at.tangent,
                                 at.front, color.rgb, surface, roughness, float2(0.0), push.coat,
                                 true, metallic);
        if (at.flat) {
            lit.vertex_normal = geometric;
        }
        if (material.translucency > 0.0) {
            let_through(lit, material, metallic,
                        translucency_at(material, at.uv, float2(apart, 0.0), float2(0.0, apart)));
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
        bool probed = far >= FAR_ENOUGH * probe_spacing(at.world)
            && !beside_lamp(loadAligned<8>(push.frame), at.world);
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
            if (any(lit.translucent > 0.0)) {
                float3 unused;
                bounced += light_behind(push.frame, lit, 1.0, false, false, unused);
            }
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
        // On over the surface, as if all it reflects were diffuse.
        bounce++;
        float over;
        float2 u = float2(next(random), next(random));
        way = guided_way(at.world, lit.vertex_normal, u, random, over);
        throughput *= (diffuse + reflectance) * over;
        if (dot(way, geometric) <= 0.0) {
            break;
        }
        density = max(dot(way, lit.vertex_normal), 1.0e-3) / (PI * over);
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
    float3 world = mul(rays.world_from_ahead, float4(center, 1.0)).xyz;
    // The view may draw a coarser level of the mesh than rays find.
    float lift = max(1.0e-3, 2.0e-3 * length(center));
    float3 origin = offset_ray(world + normal * lift, normal);

    Random random = seeded(pixel, rays.seed);
    float over;
    float3 way = guided_way(world, normal, noise_at(pixel, rays.noise), random, over);
    float went;
    float3 light = over
        * near_light(rays, scene, origin, way, max(dot(way, normal), 1.0e-3) / (PI * over), random,
                     went);
    light = min(finite(max(light, 0.0)), BRIGHTEST);
    float3 ways = way * luminance(light);
    // One word across the walks below.
    uint far = halves(clamp(went, 1.0e-3, BRIGHTEST), over);
    if (push.emitter_count > 0u) {
        // An emitter drawn by its light, which a ray in thousands would find.
        float3 toward;
        float3 flux;
        float2 u = noise_at(pixel, rays.noise + 23u);
        Frame frame = loadAligned<8>(push.frame);
        probe_nee(frame, scene, origin, 1.0 / frame.emission_shown, u, random, toward, flux);
        float3 lit = finite(flux * max(dot(toward, near_normal(packed)), 0.0) / PI);
        light = min(light + lit, BRIGHTEST);
        ways += toward * luminance(lit);
    }
    ways /= max(luminance(light), 1.0e-20);
    // Where it's written, worked out again now that no walk is left to hold it: a lost address would
    // write anywhere.
    NearRays again = loadAligned<16>((NearRays*)push.probes);
    pixel = thread * again.every + near_turn(again.every, again.seed);
    if (any(pixel >= again.size)) {
        return;
    }
    out = again.found + (pixel.y * again.size.x + pixel.x) * NEAR_RAY;
    out[0] = halves(light.r, light.g);
    float2 kept = from_halves(far);
    out[1] = halves(light.b, kept.x);
    uint3 steps = uint3(round(clamp(ways, -1.0, 1.0) * 127.0 + 127.0));
    out[4] = steps.x | (steps.y << 8u) | (steps.z << 16u)
        | (uint(round(min(kept.y * OVER_STEPS, 255.0))) << 24u);
}

[shader("compute")]
[numthreads(8, 8, 1)]
void near_main(uint3 thread: SV_DispatchThreadID) {
#if defined(PROBES_USE_WALKED)
    Rewalked<true> scene;
#else
    Queried scene;
    scene.address = push.trace->scene;
#endif
    near_pixel(scene, thread.xy);
}

#endif
