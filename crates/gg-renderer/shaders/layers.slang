// What lies over a material as the raster shades it: a clearcoat (clearcoat.slang) and a cloth's
// sheen over all of it (cloth.slang), layered as paths traced layer them. Included by shading.slang
// where `LAYERED` is defined, never compiled alone.
//
// - Materials with either, or a dielectric's specular color that isn't white, or that let diffuse
//   light through, draw through shaders of their own (`Entry::is_layered` in src/model.rs):
//   model.slang's and visibility.slang's again, with `LAYERED` defined. So every other material's
//   shaders hold none of it.
// - A light reflects off the clearcoat about its own normal, and off what's below by `T` of its way
//   and the view's (`clearcoat_through`), as a point or by its size (`layered_light`). A sheen's
//   lobe is wide, so it takes a light of a size from its middle.
// - The sky's and bounce light reflect off each layer by its own lobe (`sky_light` twice). What's
//   below keeps what the clearcoat passes toward the view, T's mean over a white lobe.
// - The view's reflections hold one lobe a pixel. Where both layers' have rays, they share the
//   pixels, and each reads its own from those nearest (`layered_reflection`).
// - A sheen spreads the sky's light over the ways by its own cosine (`sheen_sky`), and takes bounce
//   light as the diffuse does.

#pragma once

// What a layered material's maps hold at a point, sampled before anything branches or discards.
struct LayerMaps {
    // The share its clearcoat covers, its roughness, floored as `roughness_of` floors the
    // material's, and that widened by `filtered_roughness`.
    float clearcoat;
    float clearcoat_roughness;
    float clearcoat_filtered;
    // Its normal map's X and Y, -1 to 1.
    float2 clearcoat_mapped;
    // The view's reflection that it shows, and how much of the sky that verified, as `reflection` has
    // them (`layered_reflection`).
    float4 clearcoat_reflection;
    float clearcoat_verified;
    // Its sheen's color and roughness.
    float3 sheen;
    float sheen_roughness;
    // The diffuse light it lets through, as shading.slang's `translucency_at` has it.
    float4 translucency;
};

// `packed`, a texture's index in 28 bits and its sampler's in the top 4, at `uv`, its level biased
// by `bias`, as `sampled` samples the material's others.
float4 layer_sampled(uint packed, float2 uv, float bias) {
    Texture2D texture = textures[NonUniformResourceIndex(texture_slot(packed & 0x0FFFFFFF))];
    SamplerState sampler = samplers[NonUniformResourceIndex(packed >> 28)];
    if (SCALED) {
        float scale = exp2(bias);
        return texture.SampleGrad(sampler, uv, ddx(uv) * scale, ddy(uv) * scale);
    }
    return texture.SampleBias(sampler, uv, bias);
}

// `layer_sampled` where nothing finds derivatives, as `sampled_by`.
float4 layer_sampled_by(uint packed, float2 uv, float2 across, float2 down) {
    Texture2D texture = textures[NonUniformResourceIndex(texture_slot(packed & 0x0FFFFFFF))];
    return texture.SampleGrad(samplers[NonUniformResourceIndex(packed >> 28)], uv, across, down);
}

// `material`'s maps' values of its clearcoat's factor, `covered`, and roughness, `rough`, its normal
// map's `mapped`, and its sheen's color and roughness, `sheen`, where the interpolated normal turns by
// `across` and `down` a pixel.
LayerMaps layer_maps(Material material, float covered, float rough, float2 mapped, float4 sheen,
                     float3 across, float3 down) {
    LayerMaps maps = {};
    maps.clearcoat = saturate(material.clearcoat * covered);
    maps.clearcoat_roughness =
        clamp(material.clearcoat_roughness * rough, LEAST_ROUGHNESS, 1.0);
    maps.clearcoat_filtered = filtered_roughness(maps.clearcoat_roughness, across, down);
    maps.clearcoat_mapped = mapped * 2.0 - 1.0;
    maps.sheen = saturate(material.sheen * sheen.rgb);
    maps.sheen_roughness = clamp(material.sheen_roughness * sheen.a, LEAST_SHEEN_ROUGHNESS, 1.0);
    return maps;
}

// `layer_maps` of a fragment at `uv`.
LayerMaps layer_maps_at(Material material, float2 uv, float bias, float3 across, float3 down) {
    uint maps[3] = material.clearcoat_textures;
    LayerMaps out =
        layer_maps(material, layer_sampled(maps[0], uv, bias).r,
                   layer_sampled(maps[1], uv, bias).g, layer_sampled(maps[2], uv, bias).xy,
                   float4(layer_sampled(material.sheen_textures[0], uv, bias).rgb,
                          layer_sampled(material.sheen_textures[1], uv, bias).a),
                   across, down);
    float scale = exp2(bias);
    out.translucency = translucency_at(material, uv, ddx(uv) * scale, ddy(uv) * scale);
    return out;
}

// `layer_maps` at `uv`, which changes by `uv_across` and `uv_down` a pixel.
LayerMaps layer_maps_by(Material material, float2 uv, float2 uv_across, float2 uv_down,
                        float3 across, float3 down) {
    uint maps[3] = material.clearcoat_textures;
    LayerMaps out =
        layer_maps(material, layer_sampled_by(maps[0], uv, uv_across, uv_down).r,
                   layer_sampled_by(maps[1], uv, uv_across, uv_down).g,
                   layer_sampled_by(maps[2], uv, uv_across, uv_down).xy,
                   float4(layer_sampled_by(material.sheen_textures[0], uv, uv_across, uv_down).rgb,
                          layer_sampled_by(material.sheen_textures[1], uv, uv_across, uv_down).a),
                   across, down);
    out.translucency = translucency_at(material, uv, uv_across, uv_down);
    return out;
}

// Which way the clearcoat of `material` faces: its interpolated normal, or that bent by its own
// normal map, whatever the material's, adapted as `adapted_shading_normal` adapts it.
float3 clearcoat_normal(Material material, LayerMaps maps, float3 geometric, float3 view,
                        float3 interpolated, float4 tangent, bool front, bool solid) {
    float facing = front ? 1.0 : -1.0;
    float3 normal = normalize(interpolated) * facing;
    if ((material.flags & CLEARCOAT_NORMAL_MAPPED) != 0) {
        normal = bent_by_map(normal, tangent, facing, maps.clearcoat_mapped,
                             material.clearcoat_normal_scale);
    }
    float strength = solid ? lobe_adaptation(maps.clearcoat_roughness) : 0.0;
    return adapt_normal(geometric, view, normal, strength);
}

// How far apart the roughnesses of a clearcoat and of what's below it are, at least, for each to have
// rays of its own: nearer, one's rays find what both reflect, and resolve.slang takes them for one
// lobe's.
static const float LOBES_APART = 0.1;

// The roughness of what's below a clearcoat, `roughness` widened by its normal map's spread, as
// `clearcoat_traced` takes it: past any that reflects where `material` is `matte`.
float below_clearcoat(Material material, float4 surface, float roughness) {
    return matte(material, surface) ? 2.0 : roughness;
}

// Whether the view's reflections follow the clearcoat of `maps` rather than what's below it, of
// `below_clearcoat`'s roughness `below`, at `pixel`, as `normal_alpha` marks it. `most` is
// `Reflected::max_roughness`. Rays follow one lobe a pixel. So where both layers reflect sharply
// enough, the rougher's take one pixel in 4, whose light changes slowest across the view, and
// `layered_reflection` reads each layer's from the pixels beside those of the other.
bool clearcoat_traced(LayerMaps maps, float below, float most, uint2 pixel) {
    float over = maps.clearcoat_roughness;
    if (!(maps.clearcoat > 0.0) || over >= most) {
        return false;
    }
    if (below >= most) {
        return true;
    }
    // A mirror's rays without lobes find what both reflect.
    bool apart = abs(over - below) > LOBES_APART;
    bool in_4 = apart && one_in_4(pixel);
    return in_4 != (over <= below);
}

// The normal of the lobe that the view's reflections follow at `pixel`, and its `lobe_alpha`: the
// clearcoat's, or `below`, the normal and `normal_alpha` of what's below it, whose roughness
// `unfiltered` is as `clearcoat_traced` takes it. `ONE_IN_4` times as long where it's a rougher
// lobe's pixel among a sharper one's.
float4 layered_normal(Frame* frame, Material material, LayerMaps maps, float unfiltered,
                      uint2 pixel, float3 geometric, float3 view, float3 interpolated,
                      float4 tangent, bool front, float4 below) {
    // Without lobes, every ray is a mirror's, and the levels blur alike normals' together.
    uint2 at = frame.reflections.surfaces != 0 ? pixel : uint2(0);
    float most = frame.reflections.max_roughness;
    bool over = clearcoat_traced(maps, unfiltered, most, at);
    float4 lobe = below;
    if (over) {
        lobe.xyz = clearcoat_normal(material, maps, geometric, view, interpolated, tangent, front,
                                    true);
        lobe.w = lobe_alpha(maps.clearcoat_roughness, clearcoat_dielectric().f0_real);
    }
    if (over != clearcoat_traced(maps, unfiltered, most, uint2(0))) {
        lobe.xyz *= ONE_IN_4;
    }
    return lobe;
}

// The view's reflection over the lobe of `roughness` of a layer whose rays the pixels beside `pixel`
// have, where its own have those of `own`: the mean of what resolve.slang averaged at the nearest of
// them that show the same surface. As `reflection` has it, fading as `filtered` nears the
// roughest that reflects.
float4 reflection_beside(Frame* frame, int2 pixel, float roughness, float own, float filtered) {
    Texture2D lobes = textures[frame.reflections.surfaces];
    Texture2D colors = textures[frame.reflections.colors];
    float4 here = lobes.Load(int3(pixel, 0));
    float most = frame.reflections.max_roughness;
    float fade = saturate((most - filtered) / (most * LOBE_FADE));
    bool2 odd = (pixel & 1) == 1;
    bool crossed = one_in_4(uint2(pixel));
    // Two pairs, and how much each's two part.
    float4 sums[2] = { float4(0.0), float4(0.0) };
    float2 counts = float2(0.0);
    float2 apart = float2(0.0);
    [ForceUnroll]
    for (int i = 0; i < 4; i++) {
        int pair = i >> 1;
        int side = (i & 1) * 2 - 1;
        // From one of the rougher's, the 4 pixels that share a side with it: a pair across, then a
        // pair down. From another, the nearest of the rougher's, twice where only two are.
        int2 step = crossed ? (pair == 0 ? int2(side, 0) : int2(0, side))
                            : select(odd, int2(0), int2(side, pair * 2 - 1));
        int3 at = int3(pixel + step, 0);
        float4 there = lobes.Load(at);
        float found = lobe_surface(there.z).x;
        bool same = there.z >= 1.0 && abs(abs(there.w) - abs(here.w)) < 0.02 * abs(here.w)
            && dot(lobe_from_octahedral(there.xy), lobe_from_octahedral(here.xy)) > 0.8
            && abs(found - roughness) < abs(found - own);
        if (same) {
            float4 light = colors.Load(at);
            sums[pair] += light;
            counts[pair] += 1.0;
            apart[pair] += float(side) * luminance(light.rgb);
        }
    }
    // Along an edge of what a sharp lobe shows, not across it.
    float2 along = float2(1.0);
    if (crossed && all(counts == 2.0)) {
        apart *= apart;
        along = (apart.yx + 1.0e-8) / (apart.x + apart.y + 2.0e-8);
    }
    float4 sum = along.x * sums[0] + along.y * sums[1];
    float count = dot(along, counts);
    return sum.a > 0.0 ? float4(sum.rgb / sum.a, saturate(sum.a / count) * fade) : float4(0.0);
}

// The view's reflection of what's below `maps`' clearcoat, of `roughness` as filtered and
// `unfiltered` as `clearcoat_traced` takes it, and in `maps` the clearcoat's own: each as
// `reflection` has it, `verified_sky` too.
float4 layered_reflection(Frame* frame, uint2 pixel, inout LayerMaps maps, float unfiltered,
                          float roughness, out float verified_sky) {
    maps.clearcoat_reflection = float4(0.0);
    maps.clearcoat_verified = 0.0;
    float over = maps.clearcoat_filtered;
    // What shows the rays shows the pixel's own.
    bool rays_shown = frame.view_mode > VIEW_MODE_BOUNCE_LIGHT;
    if (!(maps.clearcoat > 0.0) || rays_shown || frame.reflections.colors == 0) {
        return reflection(frame, pixel, roughness, verified_sky);
    }
    if (frame.reflection_planes.planes != 0) {
        maps.clearcoat_reflection = reflection(frame, pixel, over, maps.clearcoat_verified);
        return reflection(frame, pixel, roughness, verified_sky);
    }
    verified_sky = 0.0;
    float most = frame.reflections.max_roughness;
    bool own_over = clearcoat_traced(maps, unfiltered, most, pixel);
    bool both = max(maps.clearcoat_roughness, unfiltered) < most;
    float unused;
    float4 own = reflection(frame, pixel, own_over ? over : roughness, unused);
    float4 other = float4(0.0);
    if (both && abs(maps.clearcoat_roughness - unfiltered) > LOBES_APART) {
        float2 roughnesses = float2(maps.clearcoat_roughness, unfiltered);
        roughnesses = own_over ? roughnesses.yx : roughnesses;
        other = reflection_beside(frame, int2(pixel), roughnesses.x, roughnesses.y,
                                  own_over ? roughness : over);
    } else if (both) {
        other = own;
    }
    maps.clearcoat_reflection = own_over ? own : other;
    return own_over ? other : own;
}

// What lies over a point.
struct Layers {
    // Weight 0 for none.
    Clearcoat coat;
    // What the clearcoat's GGX takes of its Fresnel: its weight, times 1 more than its
    // `dielectric_again`; 0 where the view shows diffuse light alone.
    float coat_scale;
    // A sheen over the clearcoat too, of `strongest` 0 for none.
    Sheen sheen;
    // What both pass toward the view of what's below them, the clearcoat by its weight: 1 for none.
    float passed;
    // The part of `clearcoat_through` that a way sets, of GGX below, p(l) / H(l), where the root of
    // its cosine is 0, a third, two thirds and 1: what `way_through` reads.
    float4 ways;
};

Layers no_layers() {
    Layers layers = {};
    layers.passed = 1.0;
    layers.sheen = no_sheen();
    return layers;
}

// The layers of `maps` over `below`, a point of `material`, about `normal` (`clearcoat_normal`), from
// GGX's tables `tables`.
Layers layers_of(LayerMaps maps, Surface below, float3 normal, float* tables) {
    Layers layers = no_layers();
    if (any(maps.sheen > 0.0)) {
        // About a normal between the two, as paths traced have it (trace.slang's `sheen_at`).
        float3 between = below.normal;
        if (maps.clearcoat > 0.0) {
            between = normalize(lerp(between, normal, maps.clearcoat));
        }
        layers.sheen = sheen_of(maps.sheen, maps.sheen_roughness, between, below.view,
                                below.dielectric.eta, below.roughness, tables);
        layers.passed = layers.sheen.passed;
    }
    if (!(maps.clearcoat > 0.0)) {
        return layers;
    }
    float n_dot_v = max(dot(normal, below.view), 1e-4);
    layers.coat = clearcoat_of(maps.clearcoat, normal, n_dot_v, maps.clearcoat_filtered,
                               below.n_dot_v, below.roughness, below.dielectric.eta, tables);
    float unused;
    layers.coat_scale = maps.clearcoat
        * (1.0
           + dielectric_again(clearcoat_dielectric(), n_dot_v, maps.clearcoat_filtered, tables,
                              unused)
                 .x);
    layers.passed *= lerp(1.0, layers.coat.passed, maps.clearcoat);
    layers.ways = float4(1.0);
    if (below.roughness > NARROW_BELOW) {
        [ForceUnroll]
        for (uint i = 0; i < 4; i++) {
            float mu = float(i * i) / 9.0;
            layers.ways[i] = clearcoat_passed(mu, layers.coat.roughness, tables)
                / layer_specular(mu, below.roughness, layers.coat.roughness, tables);
        }
    }
    return layers;
}

// The roughness of GGX below a clearcoat under which its ways are too much alike for what the
// clearcoat passes of each to matter.
static const float NARROW_BELOW = 0.2;

// How much `layers`' clearcoat passes of light on GGX below it from a way at a cosine of `mu` to its
// normal, as shares of its lobe's: each way's `clearcoat_through`, but for a scale all share.
float way_through(Layers layers, float mu) {
    if (!(layers.coat.weight > 0.0)) {
        return 1.0;
    }
    float x = 3.0 * sqrt(saturate(mu));
    float kept = layers.ways.x + (layers.ways.y - layers.ways.x) * saturate(x)
        + (layers.ways.z - layers.ways.y) * saturate(x - 1.0)
        + (layers.ways.w - layers.ways.z) * saturate(x - 2.0);
    return lerp(1.0, layers.coat.toward_view.x * kept, layers.coat.weight);
}

// What a sheen over GGX keeps of light on it from unit `way`, as a share of what it passes toward the
// view: `sheen_through` over `Sheen::passed`.
float way_under_sheen(Layers layers, float3 way, float* tables) {
    Sheen sheen = layers.sheen;
    if (!(sheen.strongest > 0.0)) {
        return 1.0;
    }
    float passed =
        1.0 - sheen.strongest * sheen_albedo(dot(sheen.normal, way), sheen.roughness, tables);
    return min(passed / sheen.passed, 1.0);
}

// What the layers of `maps` pass of light given off below them toward a view at a cosine of `mu` to
// the interpolated normal, as paths traced have it (trace.slang's `layers_pass`).
float layers_pass(LayerMaps maps, float mu, float* tables) {
    float passed = 1.0;
    if (maps.clearcoat > 0.0) {
        passed = lerp(1.0, clearcoat_passed(mu, maps.clearcoat_filtered, tables), maps.clearcoat);
    }
    float strongest = max(maps.sheen.r, max(maps.sheen.g, maps.sheen.b));
    if (strongest > 0.0) {
        passed *= 1.0 - strongest * sheen_albedo(mu, maps.sheen_roughness, tables);
    }
    return passed;
}

// How many taps of the sky a sheen takes: enough for a lobe that wide. Each stands for a share of
// `SKY_TAPS_AVERAGED` where TAA's frames turn them, else for one of these, so that they don't show.
static const uint SHEEN_TAPS = 8;

// The mean of the sky's light over `surface`'s sheen's lobe, a white one's: by taps that `pixel`
// turns each frame where `taps`, else the same each time and blurred wider. On a `solid`, none from
// below the interpolated normal's horizon.
float3 sheen_sky(Frame* frame, Surface surface, uint2 pixel, bool taps, bool solid) {
    if (frame.radiance == 0) {
        return float3(0.0);
    }
    Sheen sheen = surface.layers.sheen;
    bool turns = taps && frame.sky_noise != 0;
    float2 turned = turns ? noise_at(pixel + uint2(29, 11), frame.sky_noise - 1) : float2(0.5);
    float averaged = turns ? SKY_TAPS_AVERAGED : float(SHEEN_TAPS);
    float size = float(frame.radiance_size);
    float texel = 4.0 * PI / (6.0 * size * size);
    float width = sqrt(texel);
    float3 sum = float3(0.0);
    [ForceUnroll]
    for (uint i = 0; i < SHEEN_TAPS; i++) {
        float2 u = frac(float2(float(i), float(i * SKY_LATTICE)) / float(SHEEN_TAPS) + turned);
        float3 way = sheen_way(sheen, u);
        float above = dot(way, solid ? surface.vertex_normal : sheen.normal);
        if (above <= 0.0) {
            continue;
        }
        float span = 1.0 / (averaged * max(sheen_density(sheen, way), 1.0e-6));
        float level = min(0.5 * log2(span / texel), log2(above / width) - 1.0);
        sum += cubes[frame.radiance]
            .SampleLevel(samplers[LINEAR_CLAMP], sky_way(frame.sky_turn, way),
                         clamp(level, 0.0, log2(size)))
            .rgb;
    }
    return sum / float(SHEEN_TAPS);
}

// The clearcoat over `below` as a surface of its own, for `sky_light` and `specular_reflectance`: its
// dielectric's coat with no base.
Surface clearcoat_surface(Surface below) {
    Clearcoat coat = below.layers.coat;
    Surface out = below;
    out.normal = coat.normal;
    out.n_dot_v = coat.n_dot_v;
    out.diffuse_color = float3(0.0);
    out.roughness = coat.roughness;
    out.alpha2 = clearcoat_alpha2(coat);
    out.specular_weight = float3(coat.weight);
    out.metal = float3(0.0);
    out.metal_weight = float3(0.0);
    out.dielectric = clearcoat_dielectric();
    out.dielectric_weight = CoatColor(1.0);
    out.coat = CoatColor(1.0 - coat.passed);
    out.through_coat = CoatColor(1.0);
    out.glossy = false;
    out.glass = float3(0.0);
    out.layers = no_layers();
    out.layers.sheen = below.layers.sheen;
    return out;
}

// What `surface`'s layers pass, from unit `way` behind it and toward its view, of the diffuse light
// it lets through, `way` at a cosine of `mu` to its normal turned over: the same layers cover both of
// its sides.
float layers_through(Surface surface, float3 way, float mu, float* tables) {
    Layers layers = surface.layers;
    float kept = 1.0;
    if (layers.coat.weight > 0.0) {
        kept = clearcoat_through(layers.coat, mu, surface.roughness, tables).y;
    }
    if (layers.sheen.strongest > 0.0) {
        bool bare = !surface.glossy && !(layers.coat.weight > 0.0);
        kept *= sheen_through(layers.sheen, -dot(layers.sheen.normal, way), bare, tables).y;
    }
    return kept;
}

// What of a light spanning a cone of sine `sine` about unit `to_light`, a point's if 0, `surface`
// and its layers reflect toward its view, per unit of the light's irradiance on what faces it, GGX's
// tables `tables`: as `reflected` has it, off each layer above its own horizon and, on a `solid`,
// the interpolated normal's.
float3 layered_light(Surface surface, float3 to_light, float sine, bool solid, float* tables) {
    Layers layers = surface.layers;
    float3 light = float3(0.0);
    float up = dot(surface.vertex_normal, to_light);
    // What a sheen keeps of what's below it, and what it reflects itself.
    float2 kept = float2(1.0);
    if (layers.sheen.strongest > 0.0) {
        Sheen sheen = layers.sheen;
        bool bare = !surface.glossy && !(layers.coat.weight > 0.0);
        float over = dot(sheen.normal, to_light);
        bool hidden = solid && up < over;
        float3 way = to_light;
        float above = 1.0;
        if ((hidden ? up : over) < sine) {
            Shining seen = shining(to_light, sine, hidden ? surface.vertex_normal : sheen.normal);
            way = seen.to_light;
            above = seen.above;
        }
        kept = sheen_through(sheen, dot(sheen.normal, way), bare, tables);
        light = sheen.color * (sheen_density(sheen, way) * above);
    }
    float n_dot_l = dot(surface.normal, to_light);
    if (n_dot_l > -sine) {
        float3 specular = float3(0.0);
        float3 diffuse = float3(0.0);
        float mu = n_dot_l;
        float above = 1.0;
        bool hidden = solid && up < n_dot_l;
        if (as_sized(sine, surface.alpha2, hidden ? up : n_dot_l)) {
            Shining seen =
                shining(to_light, sine, hidden ? surface.vertex_normal : surface.normal);
            mu = dot(surface.normal, seen.to_light);
            above = seen.above;
            if (mu > 0.0) {
                sized_parts(surface, seen, mu, tables, specular, diffuse);
            }
        } else if (mu > 0.0) {
            brdf_parts(surface, to_light, mu, tables, specular, diffuse);
            specular *= mu;
            diffuse *= mu;
        }
        if (mu > 0.0 && above > 0.0) {
            if (layers.coat.weight > 0.0) {
                float2 through = clearcoat_through(layers.coat, mu, surface.roughness, tables);
                specular *= through.x;
                diffuse *= through.y;
            }
            light += above * (diffuse * kept.y + specular * kept.x);
        }
    }
    if (!(layers.coat_scale > 0.0)) {
        return light;
    }
    Clearcoat coat = layers.coat;
    float alpha2 = clearcoat_alpha2(coat);
    float mu = dot(coat.normal, to_light);
    if (mu <= -sine) {
        return light;
    }
    float v_dot_h;
    float own;
    bool hidden = solid && up < mu;
    if (as_sized(sine, alpha2, hidden ? up : mu)) {
        Shining seen = shining(to_light, sine, hidden ? surface.vertex_normal : coat.normal);
        if (dot(coat.normal, seen.to_light) <= 0.0) {
            return light;
        }
        own = seen.above
            * sized_specular(coat.normal, surface.view, coat.n_dot_v, alpha2, seen.to_light,
                             seen.sine, v_dot_h);
    } else {
        if (mu <= 0.0) {
            return light;
        }
        own = mu
            * ggx_reflected(coat.normal, surface.view, coat.n_dot_v, alpha2, to_light, mu,
                            v_dot_h);
    }
    return light
        + (kept.x * layers.coat_scale * own) * dielectric_fresnel(clearcoat_dielectric(), v_dot_h);
}
