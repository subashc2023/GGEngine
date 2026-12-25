// How glass finds what it reflects, and glass that bends light what shows through it, in the pass
// that draws glass (model.slang's GLASS), from the view as drawn before it (`Frame::behind`,
// behind.slang). Included where used, after shading.slang, never compiled alone.
//
// A point's reflection takes the mirror's way off its shading normal, and steps through the view's
// depth as a way past the glass does (`found_shown`). Where it finds nothing, the point takes what
// its ray found off the view (`with_traced`), or else reflects the sky's light, as `lit` takes it.
//
// A point's ray goes one way through, as paths traced take it (trace.slang's `Glass`):
// - Into a solid's front face, it bends by Snell's law at the shading normal. It leaves where it
//   first passes behind the depth of the solids' back faces, drawn alone, whose normals bend it
//   again. Inside, it falls by Beer and Lambert's law over the way it took. An opaque surface
//   inside the solid stops it there.
// - Past there, a hollow solid's far wall, and any solid behind it, take their share of its light
//   straight along the view's way, unbent (model.slang's `beyond_main`).
// - Through a thin wall, it goes straight on.
// - Past the glass, it steps through the depth of the view as drawn before glass, and takes the
//   colors where it passes behind what's shown, as reflections.slang's rays take theirs. Where it
//   finds nothing, it takes the sky's light its way.
//
// A point on screen is pixels across and down from the view's top left, and Vulkan's depth: 1 at
// the near plane, falling to 0 at the farthest. A ray's steps read depth along its way on screen,
// its depth taken linearly between the ends', as a line's points' depths are.
//
// Where paths traced differ (docs/DEFECTS.md's Rendering):
// - Light reflected inside a solid whose faces aren't parallel leaves it toward the sky
//   (`solid_through`), not toward what the view shows.
// - A ray finds only what the view shows: nothing off its edges or behind what's opaque. Other
//   solids' glass only dims it, and glass that bends light hides other glass behind it by its
//   depth. No glass reflects glass, except that the nearest glass's rays do, where the frame traces
//   reflections (`with_traced`).

#pragma once

// The steps a ray takes on screen, closer together near its start, before halving the last.
static const uint BENT_STEPS = 32;
static const uint BENT_HALVINGS = 12;
// Share of the view's height over which glass reflections fade toward its edges, matching
// reflections.slang's `EDGE_FADE`, and how many pixels past `from` a reflection ray starts so
// grazing glass doesn't false-hit frames or floors immediately behind it.
static const float REFLECT_EDGE_FADE = 0.05;
static const float REFLECT_OFFSET = 1.5;
// How far apart two pipelines may place one triangle's depth, as a share of it, and so of its
// distance: the same glass.
static const float SAME_GLASS = 1e-5;

// The world point at `screen`, a point on screen.
float3 world_at(Frame* frame, float2 view, float3 screen) {
    float2 normalized = screen.xy / view * 2.0 - 1.0;
    float4 world = mul(frame.behind.world_from_clip, float4(normalized, screen.z, 1.0));
    return world.xyz / world.w;
}

// The part of the ray from world point `origin` along `way` that the view shows: where it starts on
// screen, `from`, and where it leaves the view's sides or depth or reaches its vanishing point,
// `to`. False where none of it shows.
//
// Each side of the view's box in clip space, -w <= x, y <= w and 0 <= z <= w, cuts the ray's
// distances along `way`, as Liang and Barsky clip a line. A ray that never leaves, going away under
// a perspective, ends at its vanishing point, of depth 0.
bool ray_on_screen(float4x4 clip_from_world, float2 view, float3 origin, float3 way,
                   out float3 from, out float3 to) {
    float4 start = mul(clip_from_world, float4(origin, 1.0));
    float4 along = mul(clip_from_world, float4(way, 0.0));
    float first = 0.0;
    float last = FARTHEST;
    float4 sides[6] = {
        float4(1.0, 0.0, 0.0, 1.0),
        float4(-1.0, 0.0, 0.0, 1.0),
        float4(0.0, 1.0, 0.0, 1.0),
        float4(0.0, -1.0, 0.0, 1.0),
        float4(0.0, 0.0, 1.0, 0.0),
        float4(0.0, 0.0, -1.0, 1.0),
    };
    for (uint i = 0; i < 6; i++) {
        float inside = dot(sides[i], start);
        float change = dot(sides[i], along);
        if (change == 0.0) {
            if (inside < 0.0) {
                return false;
            }
        } else if (change < 0.0) {
            last = min(last, -inside / change);
        } else {
            first = max(first, -inside / change);
        }
    }
    from = float3(0.0);
    to = float3(0.0);
    if (first > last) {
        return false;
    }
    float4 begun = start + first * along;
    from = float3((begun.xy / begun.w * 0.5 + 0.5) * view, begun.z / begun.w);
    if (last >= 0.5 * FARTHEST) {
        to = float3((along.xy / along.w * 0.5 + 0.5) * view, 0.0);
    } else {
        float4 ended = start + last * along;
        to = float3((ended.xy / ended.w * 0.5 + 0.5) * view, ended.z / ended.w);
    }
    return true;
}

// The depth texture `depths` shows at `screen`'s pixel, kept inside the view.
float depth_shown(uint depths, float2 view, float3 screen) {
    int2 texel = int2(clamp(screen.xy, 0.0, view - 1.0));
    return textures[depths].Load(int3(texel, 0)).r;
}

// Whether a point on screen is behind what depth texture `depths` shows there: as far or farther.
// Nothing is behind a depth of 0, where nothing was drawn.
bool behind_shown(uint depths, float2 view, float3 screen) {
    float shown = depth_shown(depths, view, screen);
    return shown > 0.0 && screen.z <= shown;
}

// Where the way on screen from `from` to `to` first passes behind what depth texture `depths`
// shows, as a share `t` of the way: false where it never does. A step that passes behind what
// another depth texture, `stops`, shows ends the way there too (0 for none), and says so in
// `stopped`. Past what's shown by more than `thickness` in the world, the way goes on behind it.
// `start_ahead` tells whether `from` begins in front of `depths`.
bool march(Frame* frame, float2 view, uint depths, uint stops, float3 from, float3 to,
           float thickness, bool start_ahead, out float t, out bool stopped) {
    t = 1.0;
    stopped = false;
    float before = 0.0;
    bool ahead = start_ahead;
    for (uint i = 1; i <= BENT_STEPS; i++) {
        float share = float(i) / float(BENT_STEPS);
        share *= share;
        float3 at = lerp(from, to, share);
        bool stop = stops != 0 && behind_shown(stops, view, at);
        bool passed = stop || behind_shown(depths, view, at);
        if (passed && ahead) {
            // Halved toward where it passed, by the texture it passed first.
            uint crossed = stop ? stops : depths;
            float near = before;
            float far = share;
            for (uint j = 0; j < BENT_HALVINGS; j++) {
                float middle = 0.5 * (near + far);
                if (behind_shown(crossed, view, lerp(from, to, middle))) {
                    far = middle;
                } else {
                    near = middle;
                }
            }
            float3 found = lerp(from, to, far);
            float shown = depth_shown(crossed, view, found);
            float3 reached = world_at(frame, view, found);
            float behind_by = length(reached - world_at(frame, view, float3(found.xy, shown)));
            // What's shown there is between the halving's ends, which far off are meters apart.
            float apart = length(reached - world_at(frame, view, lerp(from, to, near)));
            if (crossed != depths || behind_by <= thickness + apart) {
                t = far;
                stopped = crossed != depths;
                return true;
            }
        }
        ahead = !passed;
        before = share;
    }
    return false;
}

// The view's colors before glass that bends light at `screen`'s pixel, sampled at level `level` of
// the levels, between levels linearly.
float3 behind_colors(Frame* frame, float2 view, float2 pixel, float level) {
    SamplerState clamp_ = samplers[LINEAR_CLAMP];
    float2 uv = pixel / view;
    if (!(level > 0.0)) {
        return textures[frame.behind.colors[0]].SampleLevel(clamp_, uv, 0.0).rgb;
    }
    float most = float(frame.behind.levels - 1);
    float at = clamp(level, 0.0, most);
    uint finer = uint(at);
    uint coarser = min(finer + 1, frame.behind.levels - 1);
    float3 a = textures[frame.behind.colors[finer]].SampleLevel(clamp_, uv, 0.0).rgb;
    float3 b = textures[frame.behind.colors[coarser]].SampleLevel(clamp_, uv, 0.0).rgb;
    return lerp(a, b, at - float(finer));
}

// The sky's light along `way`, exposed, as the view shows it, blurred as a reflection's of GGX of
// `roughness` is: none without a sky. When bounce light's probes are active, modulates the sky by
// the probes' sky visibility along `way` at `point` (biased along `normal`) and adds their
// geometry bounce so indoor refractions and internal reflections don't leak outdoor sky.
float3 sky_toward(Frame* frame, float3 point, float3 normal, float3 way, float roughness) {
    SamplerState clamp_ = samplers[LINEAR_CLAMP];
    float3 cube_way = sky_way(frame.sky_turn, way);
    float3 light = float3(0.0);
    if (frame.specular_levels > 0 && roughness > 0.0) {
        float level = roughness * float(frame.specular_levels - 1);
        light = cubes[frame.specular].SampleLevel(clamp_, cube_way, level).rgb;
    } else if (frame.radiance != 0) {
        light = cubes[frame.radiance].SampleLevel(clamp_, cube_way, 0.0).rgb;
    } else if (frame.specular_levels > 0) {
        light = cubes[frame.specular].SampleLevel(clamp_, cube_way, 0.0).rgb;
    }
    light *= frame.sky_luminance;
    if (frame.probes.irradiance != 0u) {
        float3 to_eye = frame.eye.xyz - point * frame.eye.w;
        float len2 = dot(to_eye, to_eye);
        Ways ways;
        ways.world = point;
        ways.vertex_normal = normal;
        ways.normal = way;
        ways.view = len2 > 1e-12 ? to_eye * rsqrt(len2) : normal;
        float4 probed = bounce_at(frame, ways);
        light = light * probed.a + probed.rgb;
    }
    return light * frame.exposure;
}

// `sky_toward` as seen from `point`, through the fog.
float3 fogged_sky(Frame* frame, float3 point, float3 normal, float3 way, float roughness) {
    float3 sky = sky_toward(frame, point, normal, way, roughness);
    if (frame.view_mode == VIEW_MODE_LIGHT && frame.fog.density > 0.0) {
        Fog sky_fog_params = fog_from(frame.fog, frame.camera, point);
        float4 sky_fog = fog_along_analytic(sky_fog_params, frame.irradiance,
                                            frame.specular_levels, frame.sky_turn, point, way, 0.0,
                                            true);
        sky = fogged(sky_fog, float4(sky, 1.0)).rgb;
    }
    return sky;
}

// Level `level` of the view's colors before glass that bends light round `pixel`, read smoothly:
// a quadratic B-spline over the 3 by 3 texels nearest it, as shading.slang's `around` reads the
// reflections. Read bilinearly, a level rises across an edge on its texels' bounds faster than
// between them, which no variance tells.
float3 level_colors(Frame* frame, float2 view, float2 pixel, uint level) {
    Texture2D colors = textures[frame.behind.colors[level]];
    uint width;
    uint height;
    colors.GetDimensions(width, height);
    int2 size = int2(width, height);
    // The pixel's middle in the level's texels, from the first texel's middle, and how far it is
    // from the nearest texel's.
    float2 at = pixel / exp2(float(level)) - 0.5;
    float2 nearest = floor(at + 0.5);
    float2 t = at - nearest;
    float2 weights[3] = { 0.5 * (0.5 - t) * (0.5 - t), 0.75 - t * t, 0.5 * (0.5 + t) * (0.5 + t) };
    float3 sum = float3(0.0);
    for (int y = 0; y < 3; y++) {
        for (int x = 0; x < 3; x++) {
            int2 texel = clamp(int2(nearest) + int2(x - 1, y - 1), int2(0), size - 1);
            sum += weights[x].x * weights[y].y * colors.Load(int3(texel, 0)).rgb;
        }
    }
    return sum;
}

// The variance, in pixels squared, of a point read from level `level` of the colors behind
// (`level_colors`): of the binomial means down to it, a quarter of 4^level less 1, and of the
// quadratic B-spline at it, a quarter of 4^level.
float behind_variance(float level) {
    float texels = exp2(2.0 * level);
    return 0.25 * (texels - 1.0) + 0.25 * texels;
}

// The view's colors before glass that bends light round `pixel`, blurred by a lobe of GGX whose
// slopes spread by `variance` pixels squared each way.
//
// GGX's slopes are Student's t of 2 degrees of freedom, whose density in two dimensions, of scale
// alpha, is 1 / (π alpha² (1 + s² / alpha²)²). That's a mixture of Gaussians: each of variance
// `variance` / u each way, for u exponential of mean 1, where `variance` is alpha² / 2. So the
// lobe keeps GGX's long tails, which a single Gaussian would cut. Each level takes the share of
// variances nearer its own than its neighbors', by their geometric mean, from the exponential's
// distribution: a variance below v has a chance of exp(-`variance` / v). The last level takes the
// rest.
float3 lobe_colors(Frame* frame, float2 view, float2 pixel, float variance) {
    uint levels = frame.behind.levels;
    if (!(variance > 0.0)) {
        return behind_colors(frame, view, pixel, 0.0);
    }
    float3 sum = float3(0.0);
    float taken = 0.0;
    for (uint level = 0; level < levels; level++) {
        float upto = 1.0;
        if (level + 1 < levels) {
            float bound = sqrt(behind_variance(float(level)) * behind_variance(float(level + 1)));
            upto = exp(-variance / bound);
        }
        float share = upto - taken;
        taken = upto;
        // Each read only where it adds a visible share.
        if (share > 1.0 / 1024.0) {
            sum += share * level_colors(frame, view, pixel, level);
        }
    }
    return sum;
}

// The pixels a world unit spans across a view `view` pixels down, square to it, at a point of clip W
// `w`.
float pixels_per_unit(float4x4 clip_from_world, float2 view, float w) {
    return 0.5 * view.y * length(clip_from_world[1].xyz) / w;
}

// The roughness of GGX whose reflection's ways spread by `variance` each way, in tangents squared,
// as `lobe_colors` takes a variance: 2 alpha², since a mirror turns a way twice as far as its
// normal.
float spread_roughness(float variance) {
    return sqrt(sqrt(max(variance, 0.0) / 2.0));
}

// The light a ray from world point `origin` along unit `way` finds, as the view's colors hold it,
// exposed, where it first passes behind what the view showed before glass, and its trust in alpha.
// 0 where it finds nothing. Blurred by a lobe of GGX (`lobe_colors`) whose variance in the world,
// each way, is `spread`'s quadratic in the distance from `origin`, x + y d + z d².
//
// When `reflecting`, guards against grazing self-hits by starting `REFLECT_OFFSET` pixels past
// `from`, fades rays turning back toward the view (matching reflections.slang), and fades hits
// smoothly toward the view's edges instead of clipping at 0/1.
float4 found_shown_ray(Frame* frame, float4x4 clip_from_world, float2 view, float3 origin,
                       float3 way, float3 spread, bool reflecting) {
    float away = 1.0;
    if (reflecting) {
        float3 to_eye = frame.eye.xyz - origin * frame.eye.w;
        float len2 = dot(to_eye, to_eye);
        float3 eye_dir = len2 > 1e-12 ? to_eye * rsqrt(len2) : float3(0.0, 0.0, 1.0);
        away = saturate(1.0 - 2.0 * dot(way, eye_dir));
        if (!(away > 0.0)) {
            return float4(0.0);
        }
    }
    float3 from;
    float3 to;
    if (ray_on_screen(clip_from_world, view, origin, way, from, to)) {
        float3 start = from;
        bool start_ahead = true;
        if (reflecting) {
            float span = length(to.xy - from.xy);
            if (!(span > REFLECT_OFFSET)) {
                return float4(0.0);
            }
            start = lerp(from, to, REFLECT_OFFSET / span);
            start_ahead = !behind_shown(frame.behind.depth, view, start);
        }
        float t;
        bool stopped;
        if (march(frame, view, frame.behind.depth, 0, start, to, frame.behind.thickness,
                  start_ahead, t, stopped)) {
            float3 landed = lerp(start, to, t);
            float trust = 1.0;
            if (reflecting) {
                float2 uv = landed.xy / view;
                float2 margin = min(REFLECT_EDGE_FADE * float2(view.y / view.x, 1.0), float2(0.5));
                float2 border = smoothstep(float2(0.0), margin, uv)
                    * (1.0 - smoothstep(1.0 - margin, float2(1.0), uv));
                trust = border.x * border.y * away;
                if (!(trust > 0.0)) {
                    return float4(0.0);
                }
            }
            bool has_medium = frame.view_mode == VIEW_MODE_LIGHT
                && (frame.fog.density > 0.0 || frame.aerial.luminance > 0.0);
            float variance = 0.0;
            float3 hit = float3(0.0);
            float d = 0.0;
            if (any(spread > 0.0) || has_medium) {
                float shown_z = depth_shown(frame.behind.depth, view, landed);
                hit = world_at(frame, view, float3(landed.xy, shown_z > 0.0 ? shown_z : landed.z));
                d = length(hit - origin);
                if (any(spread > 0.0)) {
                    float w = mul(clip_from_world, float4(hit, 1.0)).w;
                    float per_unit = pixels_per_unit(clip_from_world, view, w);
                    variance = (spread.x + d * (spread.y + d * spread.z)) * per_unit * per_unit;
                }
            }
            float3 col = lobe_colors(frame, view, landed.xy, variance);
            if (has_medium) {
                // `frame.behind.colors` already carries eye -> hit fog and aerial haze; strip them
                // and apply origin -> hit aerial haze and analytic height fog.
                float4 hit_fog = fog_at(*frame, hit);
                float4 hit_haze = aerial_at(frame.aerial, frame.camera, frame.exposure, hit);
                float3 raw = unhazed(hit_haze, unfogged(hit_fog, col));
                float4 seg_haze = aerial_between(frame.aerial, frame.exposure, origin, hit);
                float3 seg_col = raw * seg_haze.a + seg_haze.rgb;
                float3 seg_way = d > 1.0e-5 ? (hit - origin) / d : way;
                Fog seg_fog_params = fog_from(frame.fog, frame.camera, origin);
                float4 seg_fog = fog_along_analytic(seg_fog_params, frame.irradiance,
                                                    frame.specular_levels, frame.sky_turn, origin,
                                                    seg_way, d, false);
                col = fogged(seg_fog, float4(seg_col, 1.0)).rgb;
            }
            return float4(col, trust);
        }
    }
    return float4(0.0);
}

// What glass reflects of the view as drawn before it (`model.slang`'s `glass_reflection`).
float4 found_shown(Frame* frame, float4x4 clip_from_world, float2 view, float3 origin, float3 way,
                   float3 spread) {
    return found_shown_ray(frame, clip_from_world, view, origin, way, spread, true);
}

// The roughness from which glass takes no ray's light, one mirror's way standing for too wide a
// lobe, and to which it takes all of it: glass_rays.slang's `TRACED_GLASS_NONE`.
static const float TRACED_GLASS_NONE = 0.3;
static const float TRACED_GLASS_ALL = 0.15;
// How far apart in depth two neighboring pixels may be to show one sheet of glass, as a share of it.
static const float ONE_SHEET = 0.02;

// `shown`, what glass at `position` on screen reflects of the view (`found_shown`), and for the
// rest what its ray found of the scene, where it's the nearest glass and the frame traces rays from
// that (glass_rays.slang). `verified_sky` is the share of the ray that found the sky. Where its
// pixel's ray waits for another frame, it takes the mean of its neighbors' of the same sheet.
float4 with_traced(Frame* frame, float2 view, float3 position, float roughness, float4 shown,
                   out float verified_sky) {
    verified_sky = 0.0;
    float trust = 1.0 - smoothstep(TRACED_GLASS_ALL, TRACED_GLASS_NONE, roughness);
    if (frame.glass.traced == 0 || shown.a >= 1.0 || trust <= 0.0) {
        return shown;
    }
    int3 texel = int3(int2(position.xy), 0);
    float front = textures[frame.glass.front].Load(texel).r;
    if (abs(position.z - front) > SAME_GLASS * front) {
        return shown;
    }
    float4 traced = textures[frame.glass.traced].Load(texel);
    // At least 1 for a ray, and 0 for none.
    float surface = length(textures[frame.glass.traced_surfaces].Load(texel).xyz);
    if (!(surface > 0.0)) {
        static const int2 BESIDE[4] = { int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1) };
        traced = float4(0.0);
        float count = 0.0;
        for (uint i = 0; i < 4; i++) {
            int3 at = int3(clamp(texel.xy + BESIDE[i], int2(0), int2(view) - 1), 0);
            float its = length(textures[frame.glass.traced_surfaces].Load(at).xyz);
            float apart = abs(textures[frame.glass.front].Load(at).r - front);
            if (its > 0.0 && apart < ONE_SHEET * front) {
                traced += textures[frame.glass.traced].Load(at);
                surface += its;
                count += 1.0;
            }
        }
        traced /= max(count, 1.0);
        surface /= max(count, 1.0);
    }
    verified_sky = trust * saturate(surface - 1.0);
    float rest = (1.0 - shown.a) * trust * traced.a;
    if (!(rest > 0.0)) {
        return shown;
    }
    float3 light = reflection_expanded(traced.rgb / traced.a);
    float found = shown.a + rest;
    return float4((shown.rgb * shown.a + light * rest) / found, found);
}

// The light a ray from world point `origin` along unit `way` finds past the glass, as the view's
// colors hold it, exposed: what the view showed before glass (`found_shown_ray`), else the sky's
// (and bounce probes' when active, biased along `normal`).
float3 found_behind(Frame* frame, float4x4 clip_from_world, float2 view, float3 origin,
                    float3 normal, float3 way, float3 spread) {
    float4 shown = found_shown_ray(frame, clip_from_world, view, origin, way, spread, false);
    if (shown.a > 0.0) {
        return shown.rgb;
    }
    // At infinity, the ways' spread alone, as the sky's light prefiltered for GGX's reflection.
    return fogged_sky(frame, origin, normal, way, spread_roughness(spread.z));
}

// What glass that bends light lets through toward the view, per channel, and the light it lets
// through, as the view's colors hold it, exposed. `inner` is the light a solid gives the view of
// what reflected inside it, exposed, which its own light adds. `eye_space` is true when `light`
// already carries full eye-to-background fog and haze (thin walls), and false when `light` is in
// glass-exit space and still needs eye-to-glass attenuation and in-scattering (solids).
struct Through {
    float3 passed;
    float3 light;
    float3 inner;
    bool eye_space;
};

// Nothing let through.
Through none_through() {
    Through out;
    out.passed = float3(0.0);
    out.light = float3(0.0);
    out.inner = float3(0.0);
    out.eye_space = false;
    return out;
}

// What the solids' glass past the nearest back face takes of the light behind it at `pixel`, as
// optical depths (model.slang's `beyond_main`): in all, per channel, and in alpha what its faces
// reflect alone.
float4 beyond_backs(Frame* frame, float2 pixel) {
    if (frame.glass.beyond == 0) {
        return float4(0.0);
    }
    return max(textures[frame.glass.beyond].Load(int3(int2(pixel), 0)), 0.0);
}

// What a point of a solid's glass of `material` lets through toward the view: at `world`, of
// shading normal `normal`, facing the view, which is `to_eye` away, and of base color `base` and
// glass roughness `roughness`. `weight` is its glass's share, (1 - metallic) times its
// transmission. `pixel` is where it shows, and `mirrored` what its reflection finds there of the
// view, its trust in alpha (model.slang's `glass_reflection`).
//
// Each face it crosses passes what the dielectric's face does, tinted by the base color's square
// root, as paths traced cross it. So head-on, a clear solid's two faces pass what Cycles' does.
// What its far face reflects back inside leaves it elsewhere, all of it, as paths traced find it
// leaving a solid that absorbs nothing. It's taken as the sky's light along its way back,
// darkened over the way in again. So a clear solid in a uniform sky shows the sky whole, and past
// total internal reflection, the sky's light that way alone.
//
// Between faces that are nearly parallel, a pane's or a bottle's wall's, that light leaves along
// the front face's mirror's way instead, so it's what `mirrored` found there. There it goes back
// and forth, each time leaving what the face it meets lets out, as `slab` sums it.
//
// The walls past the far face take their share of the light by `beyond_backs`. What they reflect is
// taken as the light along the front face's mirror's way too, through the first wall again: half of
// it by their near faces, and half by their far ones, through their glass there and back.
//
// Rough, it blurs what it lets through by its faces' spread of ways (`lobe_colors`). Its
// microsurface's slopes spread as GGX's do, by alpha² / 2 each way, and each face turns a way by
// its share of Snell's law: 1 - 1 / IOR going in, and IOR - 1 going out, which turns what the
// first spread by IOR too.
Through solid_through(Frame* frame, float4x4 clip_from_world, float2 view, Material material,
                      float3 world, float3 normal, float3 to_eye, float3 base, float weight,
                      float roughness, float2 pixel, float4 mirrored) {
    float ior = material.ior;
    float alpha = roughness * roughness;
    float slopes = 0.5 * alpha * alpha;
    float into_spread = slopes * (1.0 - 1.0 / ior) * (1.0 - 1.0 / ior);
    float out_spread = slopes * (ior - 1.0) * (ior - 1.0);
    float3 tint = sqrt(saturate(base));
    float into = 1.0 - fresnel_dielectric(max(dot(normal, to_eye), 1e-4), ior);
    float3 inside = refract(-to_eye, normal, 1.0 / ior);
    Through out = none_through();
    out.passed = weight * into * tint;
    // Where it leaves: the first back face, or an opaque surface inside, along its way.
    float3 from;
    float3 to;
    float3 left = world;
    float3 way = inside;
    float t = 1.0;
    bool stopped = false;
    bool leaves = frame.behind.backs != 0
        && ray_on_screen(clip_from_world, view, world, inside, from, to)
        && march(frame, view, frame.behind.backs, frame.behind.depth, from, to, FARTHEST, true, t,
                 stopped);
    if (leaves) {
        float3 at = lerp(from, to, t);
        left = world_at(frame, view, at);
        float crossed = length(left - world);
        float3 absorbed = exp(-material.absorption * crossed);
        out.passed *= absorbed;
        if (stopped) {
            float w = mul(clip_from_world, float4(left, 1.0)).w;
            float per_unit = pixels_per_unit(clip_from_world, view, w);
            float variance = into_spread * crossed * crossed * per_unit * per_unit;
            float3 col = lobe_colors(frame, view, at.xy, variance);
            if (frame.view_mode == VIEW_MODE_LIGHT
                && (frame.fog.density > 0.0 || frame.aerial.luminance > 0.0)) {
                // Opaque surface inside the solid: strip eye -> hit air fog and aerial haze; only
                // Beer-Lambert glass absorption applies inside the solid.
                float stop_z = depth_shown(frame.behind.depth, view, at);
                float3 stop_world =
                    world_at(frame, view, float3(at.xy, stop_z > 0.0 ? stop_z : at.z));
                float4 stop_fog = fog_at(*frame, stop_world);
                float4 stop_haze =
                    aerial_at(frame.aerial, frame.camera, frame.exposure, stop_world);
                col = unhazed(stop_haze, unfogged(stop_fog, col));
            }
            out.light = col;
            return out;
        }
        float4 beyond = beyond_backs(frame, pixel);
        float3 mirror = float3(0.0);
        float3 exit_normal = normal;
        int2 texel = int2(clamp(at.xy, 0.0, view - 1.0));
        float3 outward = textures[frame.behind.back_normals].Load(int3(texel, 0)).xyz;
        if (dot(outward, outward) > 0.0) {
            outward = normalize(outward);
            exit_normal = outward;
            float reflected = fresnel_dielectric(max(dot(inside, outward), 1e-4), 1.0 / ior);
            // 1 where the faces are parallel, falling to 0 at 26 degrees apart.
            float parallel = smoothstep(0.9, 0.98, -dot(outward, normal));
            if (parallel > 0.0 || beyond.a > 0.0) {
                mirror = mirrored.rgb * mirrored.a;
                if (mirrored.a < 1.0) {
                    mirror += (1.0 - mirrored.a)
                        * fogged_sky(frame, world, normal, reflect(-to_eye, normal), roughness);
                }
            }
            float3 back = mirror;
            if (parallel < 1.0) {
                float3 elsewhere =
                    fogged_sky(frame, world, normal, reflect(inside, outward), roughness);
                back = lerp(elsewhere, mirror, parallel);
            }
            float3 again = 1.0 / max(1.0 - reflected * reflected * absorbed * absorbed, 1e-4);
            out.inner = out.passed * reflected * absorbed * tint * back
                * lerp(float3(1.0), (1.0 - reflected) * again, parallel);
            out.passed *= (1.0 - reflected) * tint * lerp(float3(1.0), again, parallel);
            if (reflected >= 1.0) {
                return out;
            }
            way = normalize(refract(inside, -outward, ior));
        }
        // What spread going in reaches the far face apart by its distance, d_in, and on by IOR
        // times the distance past it, d: into (d_in + IOR d)², plus out d².
        float3 quadratic = float3(into_spread * crossed * crossed,
                                  2.0 * into_spread * ior * crossed,
                                  into_spread * ior * ior + out_spread);
        out.light = found_behind(frame, clip_from_world, view, left, exit_normal, way, quadratic);
        float3 through = exp(beyond.a - beyond.rgb);
        out.inner += out.passed * (1.0 - exp(-beyond.a)) * 0.5 * (1.0 + through * through)
            * absorbed * tint * tint * mirror;
        out.passed *= exp(-beyond.rgb);
        return out;
    }
    float4 beyond = beyond_backs(frame, pixel);
    out.passed *= exp(beyond.a - beyond.rgb);
    float3 quadratic = float3(0.0, 0.0, into_spread);
    out.light = found_behind(frame, clip_from_world, view, left, normal, way, quadratic);
    return out;
}

// What a point of a solid's smooth glass lets through toward a view inside the solid, through its
// back face: what leaves at shading normal `normal`, which faces the view `to_eye` away, darkened
// over the way from the view and by the solids past there, whose faces count as reflecting nothing.
// None past total internal reflection.
Through solid_from_inside(Frame* frame, float4x4 clip_from_world, float2 view, Material material,
                          float3 world, float3 normal, float3 to_eye, float3 base, float weight,
                          float2 pixel) {
    float ior = material.ior;
    Through out = none_through();
    float3 way = refract(-to_eye, normal, ior);
    if (dot(way, way) == 0.0) {
        return out;
    }
    float c = max(dot(normal, to_eye), 1e-4);
    float crossed = length(frame.camera - world);
    out.passed = weight * (1.0 - fresnel_dielectric(c, 1.0 / ior)) * sqrt(saturate(base))
        * exp(-material.absorption * crossed);
    float4 beyond = beyond_backs(frame, pixel);
    out.passed *= exp(beyond.a - beyond.rgb);
    out.light =
        found_behind(frame, clip_from_world, view, world, -normal, normalize(way), float3(0.0));
    return out;
}

// What a point of a thin wall of `material`'s glass lets through toward the view: what its slab
// passes at the view's cosine, `weight` of it, of the view's colors straight behind it at `pixel`.
// Rough, it blurs them by its transmission's lobe, GGX's reflection of `through_alpha` turned
// through the wall, whose ways spread by 2 alpha² each way (`lobe_colors`), over the distance to
// what the view shows there; or it takes the sky's light that lobe prefilters, at infinity.
Through wall_through(Frame* frame, float4x4 clip_from_world, float2 view, Material material,
                     float3 world, float3 normal, float3 to_eye, float3 base, float weight,
                     float roughness, float2 pixel) {
    float3 reflected;
    float3 passed;
    slab(max(dot(normal, to_eye), 1e-4), material.ior, base, reflected, passed);
    Through out = none_through();
    out.passed = weight * passed;
    out.eye_space = true;
    float alpha = through_alpha(roughness * roughness, material.ior);
    float variance = 0.0;
    if (alpha > 0.0) {
        float depth = depth_shown(frame.behind.depth, view, float3(pixel, 0.0));
        if (!(depth > 0.0)) {
            float3 sky = sky_toward(frame, world, -normal, -to_eye, sqrt(alpha));
            if (frame.view_mode == VIEW_MODE_LIGHT && frame.fog.density > 0.0) {
                ViewRay ray = view_ray(*frame, world);
                float4 sky_fog = fog_along(*frame, ray.origin, ray.way, 0.0, true);
                sky = fogged(sky_fog, float4(sky, 1.0)).rgb;
            }
            out.light = sky;
            return out;
        }
        float3 hit = world_at(frame, view, float3(pixel, depth));
        float w = mul(clip_from_world, float4(hit, 1.0)).w;
        float apart = length(hit - world) * pixels_per_unit(clip_from_world, view, w);
        variance = 2.0 * alpha * alpha * apart * apart;
    }
    out.light = lobe_colors(frame, view, pixel, variance);
    return out;
}
