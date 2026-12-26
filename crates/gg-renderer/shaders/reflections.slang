// Screen-space reflections: what each opaque pixel's mirror shows, traced through the view's depth
// before the view shades. Shading takes a found reflection in place of the sky's specular light,
// blurred by roughness. Rays find the colors the frame before showed, antialiased, before its
// bloom, color grading and canvas.
//
// Passes, a pixel a thread:
// - `depth_main` and `reduce_main`: a pyramid of the nearest front depth and the farthest back,
//   each level's sides half the last's, rounded up, so texel `c` of level `n` covers pixels
//   `c * 2^n` to `(c + 1) * 2^n`. A pixel's back is its back faces' depth where that bounds what
//   shows there, a closed mesh's far side; else its front moved `thickness` farther.
// - `deal_main`, under temporal antialiasing: each pixel's surface, and the pixels whose rays are due
//   in this frame, each a way over its surface's GGX lobe (lobe.slang).
// - `trace_main`: each pixel's ray through the pyramid. Under temporal antialiasing it's of those
//   due alone, which resolve.slang averages: no blurs run, and what it found is kept linear. Else
//   it's the mirror's, into the first level of the reflections and of
//   their surfaces, which shading tells apart by. Their images are the view's
//   padded to whole texels of their last level, so each level's texel `c` covers pixels `c * 2^n`
//   to `(c + 1) * 2^n`, where shading samples it.
// - `blur_main`: the coarser levels of both, which shading samples to blur a reflection.
// - `keep_main`: the drawn, resolved view's colors and how far ahead they are, for the next
//   frame's rays.
//
// The trace is AMD's FidelityFX SSSR's, under the MIT license; functions follow its
// `FFX_SSSR_HierarchicalRaymarch` and `FFX_SSSR_ValidateHit`:
// https://github.com/GPUOpen-Effects/FidelityFX-SSSR/blob/master/ffx-sssr/ffx_sssr.h
// It finds a pixel's interval from front to back, not all that's behind the front, so a ray goes
// on past what it passes behind, as Voxagon's "A better depth buffer for raymarching" says:
// https://blog.voxagon.se/2017/11/22/a-better-depth-buffer-for-raymarching.html
// Within a closed mesh's interval it takes the front's colors, which stand in for its hidden side;
// past the outline it came in by, as the outline mixes them with what's behind it.
// Positions are in pixels across and down, and the view's depth. View space is ao.slang's: X right,
// Y up and Z ahead, so depth is positive.
//
// Normals are the shading's, bumps included, where a pass found them: visibility.slang's
// `normal_main` for the visibility buffer, and model.slang where the opaque and masked model
// shaders drew depth alone. Elsewhere, as under a game's shader, they come from the depth: a
// curved mesh's flat facets, whose rays step at their edges.
//
// Those passes mark the surfaces that show no reflection (`UNREFLECTING`): too rough, unlit, or
// dielectrics whose specular is off. The trace casts no ray from them, and leaves them out of the
// surfaces' image, so the blur of what's round them leaves them out too. Rays still hit them.
//
// The pyramid is a pointer the push constants hold, indexed, and each entry point reads through
// functions of its own, as pyramid.slang says why. `Push` and `Trace` match `Push` and `Trace` in
// src/reflections.rs field for field.
//
// `trace_main` compiles twice. The one with LIGHTS_AIR runs where the fog has a volume, and lights
// the air that rays cross as the volume does.

#if defined(LIGHTS_AIR)
#include "shading.slang"
#include "fog.slang"
#include "air.slang"
#else
#include "mesh.slang"
#include "fog.slang"
#include "aerial.slang"
#include "lobe.slang"
#endif

[[vk::binding(0, 0)]] Texture2D<float> depths[];
[[vk::binding(2, 0)]] [format("rgba16f")] RWTexture2DArray<float4> storage[];
[[vk::binding(2, 0)]] [format("rg32f")] RWTexture2DArray<float2> storage_rg32f[];

// The most levels the pyramid has: `MOST_LEVELS` in src/reflections.rs.
static const uint MOST_LEVELS = 12;

// What the trace reads.
struct Trace {
    // To the frame before's clip space, without its offset, as the kept colors were drawn.
    float4x4 previous_clip_from_view;
    // Turns the shading's normals.
    float4x4 view_from_world;
    // As ao.slang's `Push` has them: from a point's texture coordinates, from the view's top left,
    // to its view-space X and Y over its depth, `(view_mul * uv + view_add) * depth`; and from the
    // view's depth `z` to view-space depth, `depth_mul / (depth_add + z)`.
    float2 view_mul;
    float2 view_add;
    float depth_mul;
    float depth_add;
    // In pixels.
    uint2 size;
    // The colors the frame before kept, how far ahead of it they were in alpha, a bindless texture,
    // or 0 for none, and then no ray looks for its hit in the view; the storage slots of the first
    // level of the reflections and of their surfaces.
    uint colors;
    uint target;
    uint surfaces;
    // The pyramid's levels.
    uint levels;
    // A ray's reach, in world units, and how far behind what the depth shows it may pass and still
    // find it where no back face bounds it.
    float distance;
    float thickness;
    // Where each level starts in the pyramid, in texels.
    uint starts[MOST_LEVELS];
    // Takes the kept colors to this frame's light: this frame's exposure over theirs.
    float scale;
    // Bindless textures, or 0 for none: world-space normals of what drew each of `Push`'s two
    // depths, alpha `lobe_alpha`'s or `UNREFLECTING` where there's one.
    uint normals[2];
    // Not 0: the first level holds each ray's outcome, `trace_main` says how, for
    // `Channel::ReflectionRays`.
    uint rays;
    // The storage slot of the first level of the plane-distance pyramid (`rg32f`).
    uint planes;
    // Bindless textures, or 0 for none: world-space motion of what drew each of `Push`'s two
    // depths.
    uint motions[2];
    // Bit 0: ray-traced fallback active (compacts SSR misses into `missed_pixels`).
    // Bit 1: medium transfer active (`push.medium` points to `MediumTrace`).
    // Bit 2: each pixel traces its ray, which `ray_due` spreads over frames else.
    uint rt_flags;
    // Maximum roughness eligible for ray-traced fallback (`Reflections::max_roughness`).
    float rt_max_roughness;
    // 1 more than which of 64 frames' noise turns the rays over their lobes, for resolve.slang to
    // average; 0 for mirrors' rays, which the blurs widen.
    uint noise;
    // `deal_main`'s: to the clip space of the last frame that averaged its rays, without its offset;
    // that frame's surfaces and what it kept, bindless textures, or 0 for none; and this frame's
    // offset, in pixels.
    float4x4 averaged_clip_from_view;
    uint averaged_surfaces;
    uint averaged_kept;
    float2 offset;
    // There too, how much slower than each pixel's rate rays are dealt, in powers of 2: a bindless
    // texture of one texel, or 0 for none.
    uint paced;
    uint unused;
    // The size that the last frame was drawn at, which `size` may not be, and the size of the images
    // that hold what it kept, from their first texel on.
    uint2 kept_size;
    uint2 kept_room;
    uint2 unused_too;
};

// Medium parameters for un-fogging / un-hazing kept frame N-1 colors and re-applying frame N
// aerial haze and height fog along each SSR ray (`MediumTrace` in src/reflections.rs).
struct MediumTrace {
    float4x4 world_from_ahead;
    Fog prev_fog;
    Fog curr_fog;
    Aerial curr_aerial;
    float prev_aerial_luminance;
    float prev_exposure;
    float3 prev_camera;
    float curr_exposure;
    float3 curr_camera;
    uint irradiance;
    uint prev_specular_levels;
    uint curr_specular_levels;
    float2 prev_sky_turn;
    float2 curr_sky_turn;
    uint2 _pad;
};

struct ReflectionPush {
    // Every level of the pyramid, end to end, each row by row: the nearest front, then the farthest
    // back.
    float2* pyramid;
    // What `trace_main` reads.
    Trace* trace;
    // Bindless textures, the view's two depths; the nearer is what's opaque. `keep_main`'s first is
    // the view's whole depth, once drawn.
    uint2 depths;
    // What's written, in texels.
    uint2 size;
    // What's read, in texels. Or in `prepare_dispatch_main`, the rays that a frame may trace through
    // the scene, 0 for any, and not 0 if a frame before wrote the pace at `target`.
    uint2 source_size;
    // What's read: the pyramid level's start; the reflections' level's storage slot; the view's
    // colors, a bindless texture; or in `depth_main`, what it empties: bit 0 `dispatch_args`, bit 1
    // `due`.
    uint source;
    // What's written: the pyramid level's start, or a storage slot.
    uint target;
    // The blurs': the storage slots of the surfaces' level read and level written.
    uint2 surfaces;
    // The depth of the nearest back faces, a bindless texture.
    uint back;
    // The first level's: `Trace`'s, to move a front `thickness` farther. `keep_main` takes the first
    // two, the drawn view's.
    float depth_mul;
    float depth_add;
    float thickness;
    // The blurs': the storage slots of the planes' level read and level written.
    uint2 planes;
    // Packed missed-pixel coordinates (`x | (y << 16)`), compacted by `trace_main`.
    uint* missed_pixels;
    // Indirect dispatch arguments `{ x, y, z, miss_count }` for `rt_reflections_main`.
    uint* dispatch_args;
    // Medium transfer parameters when `Trace::rt_flags` bit 1 is set.
    MediumTrace* medium;
    // Each pixel's ray where `Trace::noise` asks, as `ray_packed` has it, row by row.
    uint2* found;
    // There too, the rays due: indirect dispatch arguments for `trace_main`, their count, and their
    // pixels, packed as `missed_pixels` are.
    uint* due;
#if defined(LIGHTS_AIR)
    // The frame, for the light that reaches the air rays cross.
    Frame* frame;
#endif
};
[[vk::push_constant]] ConstantBuffer<ReflectionPush> push;

// Pixels across and down a workgroup: `GROUP` in src/reflections.rs.
static const uint GROUP = 8;
// The most steps a ray takes, texel to texel at any level. Between one surface's back and another's
// front, as along an outline, a ray steps at the finest level, two steps a pixel: 128 left 8% of
// Bistro's rays short, in streaks of the sky's light; 1,024 almost none, for 0.7 ms more on an RTX
// 4090 at 2465 by 1410.
static const uint MOST_STEPS = 1024;
// The largest float short of infinity, FidelityFX's FFX_SSSR_FLOAT_MAX.
static const float FLOAT_MAX = 3.402823466e38;
// How far past a texel's edge a ray steps into the next, in pixels, as FidelityFX's `uv_offset`.
static const float STEP_PAST = 0.005;
// The share of the view's height over which hits fade toward its edges, as FidelityFX's; and of a
// ray's reach over which they fade toward its end.
static const float EDGE_FADE = 0.05;
static const float DISTANCE_FADE = 0.25;
// How far behind the front, as a share of its depth, a back face must be to bound it: nearer, it's
// the front drawn again, as a double-sided mesh draws both its sides.
static const float SAME_SURFACE = 1.0e-4;
// How many pixels past a closed mesh's outline a ray that came in there takes its colors.
static const uint INSET = 2;
// How far, as a share of its depth, a surface of the last averaged frame may be from a point, and how
// unlike in roughness, and still be the point's: as resolve.slang takes its history's roughness.
static const float SAME_DEPTH = 0.02;
static const float SAME_ROUGHNESS = 0.1;
// How much nearer than a point, as a share of its depth, the kept colors may be and still show it:
// as taa.slang takes its history's.
static const float KEPT_SLACK = 0.05;

// The back depth at `pixel` that bounds what shows there, of front depth `front`: the nearest back
// faces', where they're behind it, a closed mesh's far side; else 0, none. A back face nearer than
// the front is an open mesh's, or one the camera is inside.
float closed_back(int2 pixel, float front) {
    float back = depths[push.back].Load(int3(pixel, 0));
    return back < front * (1.0 - SAME_SURFACE) ? back : 0.0;
}

// The first level's texel `at`: the nearer of the view's two depths, and its back. Where nothing
// opaque is, the back is above every depth, so it bounds no coarser texel. By `push.source`, thread
// `(0, 0)` also empties the lists that later passes fill.
[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void depth_main(uint3 thread: SV_DispatchThreadID) {
    uint2 at = thread.xy;
    if (all(at == uint2(0, 0))) {
        if ((push.source & 1u) != 0u) {
            push.dispatch_args[0] = 0u;
            push.dispatch_args[1] = 1u;
            push.dispatch_args[2] = 1u;
            push.dispatch_args[3] = 0u;
        }
        if ((push.source & 2u) != 0u) {
            push.due[3] = 0u;
        }
    }
    if (at.x >= push.size.x || at.y >= push.size.y) {
        return;
    }
    float a = depths[push.depths.x].Load(int3(int2(at), 0));
    float b = depths[push.depths.y].Load(int3(int2(at), 0));
    // Reversed: the nearer is the greater, and 0, where nothing opaque drew, infinitely far.
    float front = max(a, b);
    float back = closed_back(int2(at), front);
    if (front == 0.0) {
        back = FLOAT_MAX;
    } else if (back == 0.0) {
        float farther = push.depth_mul / (push.depth_add + front) + push.thickness;
        back = push.depth_mul / farther - push.depth_add;
    }
    push.pyramid[push.target + at.y * push.size.x + at.x] = float2(front, back);
}

// The level read's texel at `at`, clamped.
float2 below_at(uint2 at) {
    at = min(at, push.source_size - 1);
    return push.pyramid[push.source + at.y * push.source_size.x + at.x];
}

// A level after the first, each texel the nearest front and farthest back of the 2 by 2 under it.
[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void reduce_main(uint3 thread: SV_DispatchThreadID) {
    uint2 at = thread.xy;
    if (at.x >= push.size.x || at.y >= push.size.y) {
        return;
    }
    uint2 under = at * 2;
    float2 a = below_at(under);
    float2 b = below_at(under + uint2(1, 0));
    float2 c = below_at(under + uint2(0, 1));
    float2 d = below_at(under + uint2(1, 1));
    float2 bounds = float2(max(max(a.x, b.x), max(c.x, d.x)), min(min(a.y, b.y), min(c.y, d.y)));
    push.pyramid[push.target + at.y * push.size.x + at.x] = bounds;
}

// Level `level`'s size: the view's halved that many times, rounded up.
uint2 level_size(Trace trace, uint level) {
    return (trace.size + (1u << level) - 1) >> level;
}

// The nearest front and farthest back over level `level`'s texel `texel`, clamped.
float2 bounds_at(Trace trace, uint level, int2 texel) {
    uint2 size = level_size(trace, level);
    uint2 at = uint2(clamp(texel, int2(0), int2(size) - 1));
    return push.pyramid[trace.starts[level] + at.y * size.x + at.x];
}

// The nearest depth over level `level`'s texel `texel`, clamped.
float nearest_at(Trace trace, uint level, int2 texel) {
    return bounds_at(trace, level, texel).x;
}

float view_depth(Trace trace, float z) {
    return min(trace.depth_mul / (trace.depth_add + z), FARTHEST);
}

float3 position(Trace trace, float2 uv, float depth) {
    return float3((trace.view_mul * uv + trace.view_add) * depth, depth);
}

// Where `p`, in view space ahead of the view, shows: its pixel across and down, and its depth.
float3 screen(Trace trace, float3 p) {
    float2 uv = (p.xy / p.z - trace.view_add) / trace.view_mul;
    return float3(uv * float2(trace.size), trace.depth_mul / p.z - trace.depth_add);
}

// The nearest point the view shows at `pixel`, clamped.
float3 point_at(Trace trace, int2 pixel) {
    int2 at = clamp(pixel, int2(0), int2(trace.size) - 1);
    float z = nearest_at(trace, 0, at);
    return position(trace, (float2(at) + 0.5) / float2(trace.size), view_depth(trace, z));
}

// The way along the surface from `center`: toward the pixel after or from the one before,
// whichever the depth runs to more smoothly, of those in the view.
float3 along(float3 center, float3 before, float3 after, bool has_before, bool has_after) {
    float3 forward = after - center;
    float3 backward = center - before;
    if (!has_before) {
        return forward;
    }
    if (!has_after) {
        return backward;
    }
    return abs(forward.z) < abs(backward.z) ? forward : backward;
}

// The normal at `pixel`, whose point is `center`, from the points round it: toward the view, as
// the pixel below is down view space.
float3 normal_at(Trace trace, int2 pixel, float3 center) {
    int2 last = int2(trace.size) - 1;
    float3 across = along(center, point_at(trace, pixel + int2(-1, 0)),
                          point_at(trace, pixel + int2(1, 0)), pixel.x > 0, pixel.x < last.x);
    float3 down = along(center, point_at(trace, pixel + int2(0, -1)),
                        point_at(trace, pixel + int2(0, 1)), pixel.y > 0, pixel.y < last.y);
    float3 normal = cross(across, down);
    float length2 = dot(normal, normal);
    return length2 > 1.0e-30 ? normal * rsqrt(length2) : -normalize(center);
}

// The normal at `pixel`, in the view, whose point is `center` and nearer depth `z`: the shading's,
// where what drew that depth has normals and drew one there; else `normal_at`'s. `reflects`:
// whether the surface there may show a reflection, as one of unknown roughness may. `roughness`:
// unfiltered roughness decoded by `lobe_surface` when `shaded.a > UNREFLECTING`, or 0 when
// falling back to depth normals. `reflectance`: how much it reflects head-on. `in_4`: whether it's a
// lobe's pixel among a sharper one's (`ONE_IN_4`).
float3 surface_normal(Trace trace, int2 pixel, float3 center, float z, out bool reflects,
                      out float roughness, out float reflectance, out bool in_4) {
    in_4 = false;
    reflects = true;
    roughness = 0.0;
    reflectance = 0.04;
    int3 at = int3(pixel, 0);
    [unroll]
    for (uint i = 0; i < 2; i++) {
        if (trace.normals[i] != 0 && depths[push.depths[i]].Load(at) == z) {
            float4 shaded = textures[trace.normals[i]].Load(at);
            if (shaded.a > 0.0) {
                reflects = shaded.a > UNREFLECTING;
                float2 surface = lobe_surface(shaded.a);
                roughness = reflects ? surface.x : 1.0;
                reflectance = surface.y;
                in_4 = dot(shaded.xyz, shaded.xyz) > ONE_IN_4;
                return normalize(mul(trace.view_from_world, float4(shaded.xyz, 0.0)).xyz);
            }
        }
    }
    return normal_at(trace, pixel, center);
}

// FFX_SSSR_HierarchicalRaymarch, from the pyramid's first level: whether the ray from `origin`
// along `way`, in pixels and depth, comes between a pixel's front and back before it leaves the
// view, passes its end or takes its last step. `t`, where it stops, runs from 0 at the origin to 1
// at the end. Texels it's in front of or behind, it skips.
bool march(Trace trace, float3 origin, float3 way, out float t) {
    float3 inverse = float3(way.x != 0.0 ? 1.0 / way.x : FLOAT_MAX,
                            way.y != 0.0 ? 1.0 / way.y : FLOAT_MAX,
                            way.z != 0.0 ? 1.0 / way.z : FLOAT_MAX);
    // The side of each texel it leaves by, and its step past that side, each way.
    float2 side = float2(way.x < 0.0 ? 0.0 : 1.0, way.y < 0.0 ? 0.0 : 1.0);
    float2 nudge = float2(way.x < 0.0 ? -STEP_PAST : STEP_PAST,
                          way.y < 0.0 ? -STEP_PAST : STEP_PAST);
    // Out of its own pixel first, which it would otherwise find itself in.
    float2 leaving = (floor(origin.xy) + side + nudge - origin.xy) * inverse.xy;
    t = min(leaving.x, leaving.y);
    float t_prev = t;
    bool had_above = false;
    bool exact_front = false;
    float2 size = float2(trace.size);
    int top = int(trace.levels) - 1;
    int level = 0;
    for (uint step = 0; step < MOST_STEPS && level >= 0; step++) {
        float3 at = origin + t * way;
        if (t > 1.0 || any(at.xy < 0.0) || any(at.xy >= size)) {
            return false;
        }
        float texel = float(1u << uint(level));
        float2 cell = floor(at.xy / texel);
        float2 bounds = bounds_at(trace, uint(level), int2(cell));
        bool above = bounds.x < at.z;
        bool beneath = at.z < bounds.y;
        // Where it leaves the texel's sides, and reaches its nearest front or farthest back, which,
        // the depth reversed, only a ray going away from the view can from above, and one coming
        // toward it from beneath.
        float3 planes = float3((cell + side) * texel + nudge, above ? bounds.x : bounds.y);
        float3 ts = (planes - origin) * inverse;
        ts.z = (above ? way.z < 0.0 : way.z > 0.0) ? ts.z : FLOAT_MAX;
        float least = min(min(ts.x, ts.y), ts.z);
        bool outside = above || beneath;
        // Compared by their bits, as FidelityFX does: whether the least is the depth's.
        bool skipped = asuint(least) != asuint(ts.z) && outside;
        if (above) {
            t_prev = t;
            had_above = true;
        } else if (beneath) {
            // Rays passing behind a nearer occluder must not bisect back into that occluder.
            had_above = false;
        }
        exact_front = level == 0 && above && !skipped;
        t = outside ? least : t;
        level = skipped ? min(level + 1, top) : level - 1;
    }
    if (!(level < 0 && t <= 1.0)) {
        return false;
    }
    // Refine crossings entered from above that weren't already solved analytically against level
    // 0's front plane, tightening cell-step overshoots against level 0 depth bounds.
    if (had_above && !exact_front && t_prev < t) {
        float lo = t_prev;
        float hi = t;
        [unroll]
        for (uint i = 0; i < 4; i++) {
            float mid = 0.5 * (lo + hi);
            float3 at = origin + mid * way;
            float2 bounds = bounds_at(trace, 0, int2(at.xy));
            if (at.z <= bounds.x && at.z >= bounds.y) {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        // On a continuous sloped surface (matching closed-mesh state and overlapping depth
        // intervals across `lo` and `hi`), secant-interpolate the ray crossing instead of snapping
        // to the discrete pixel boundary.
        float3 at_lo = origin + lo * way;
        float3 at_hi = origin + hi * way;
        int2 p_lo = int2(at_lo.xy);
        int2 p_hi = int2(at_hi.xy);
        float2 b_lo = bounds_at(trace, 0, p_lo);
        float2 b_hi = bounds_at(trace, 0, p_hi);
        float h_lo = at_lo.z - b_lo.x;
        float h_hi = at_hi.z - b_hi.x;
        bool same_closed = (closed_back(p_lo, b_lo.x) > 0.0) == (closed_back(p_hi, b_hi.x) > 0.0);
        bool continuous = same_closed && b_lo.x > 0.0 && b_hi.x > 0.0
            && b_lo.x >= b_hi.y && b_hi.x >= b_lo.y;
        if (continuous && h_lo > 0.0 && h_hi <= 0.0) {
            t = lerp(lo, hi, saturate(h_lo / max(h_lo - h_hi, 1.0e-12)));
        } else {
            t = hi;
        }
    }
    return true;
}

// Where the view's `uv` is in the kept colors' image, `within` texels from the last that the frame
// before kept there at least: 0.5 for a sample, and 1 for a gather, take nothing past it.
float2 kept_at(Trace trace, float2 uv, float within) {
    float2 size = float2(trace.kept_size);
    float2 room = float2(trace.kept_room);
    return min(uv * (size / room), (size - within) / room);
}

// Whether something nearer hid what was `depth` ahead of the kept colors' view at `uv`: whether
// the 4 texels round it all show what's nearer, as taa.slang's history is told. Antialiasing drew
// the kept depths up to half a pixel off, so they may miss a point by as much as they span. What's
// farther isn't told: a mesh thinner than a pixel is in one frame's depth and not the next's.
bool was_hidden(Trace trace, float2 uv, float depth) {
    float4 shown =
        textures[trace.colors].GatherAlpha(samplers[LINEAR_CLAMP], kept_at(trace, uv, 1.0));
    float nearest = min(min(shown.x, shown.y), min(shown.z, shown.w));
    float farthest = max(max(shown.x, shown.y), max(shown.z, shown.w));
    // As far as the alpha holds.
    depth = min(depth, BRIGHTEST);
    return farthest < depth - KEPT_SLACK * depth - (farthest - nearest);
}

// Whether the kept colors show what was `depth` ahead at `uv` with nothing nearer within about a
// pixel, whose color antialiasing would have mixed in. Else `uv` moves up to a pixel away from what's
// nearer, or `hidden` says that it's on every side.
bool kept_alone(Trace trace, inout float2 uv, float depth, out bool hidden) {
    // As far as the alpha holds.
    depth = min(depth, BRIGHTEST) * (1.0 - KEPT_SLACK);
    float2 away = float2(0.0);
    float count = 0.0;
    [unroll]
    for (uint i = 0; i < 4; i++) {
        float2 corner = float2(i & 1u, i >> 1u) * 2.0 - 1.0;
        float4 shown = textures[trace.colors].GatherAlpha(
            samplers[LINEAR_CLAMP], kept_at(trace, uv + corner / float2(trace.kept_size), 1.0));
        if (min(min(shown.x, shown.y), min(shown.z, shown.w)) >= depth) {
            away += corner;
            count += 1.0;
        }
    }
    hidden = count == 0.0;
    uv += away / (max(count, 1.0) * float2(trace.kept_size));
    return count == 4.0;
}

// Whether every component of `v` is a finite number, told by its bits, as `finite` tells NaN.
// The world motion, since the last frame, of what's drawn at `pixel`.
float3 motion_at(Trace trace, int2 pixel) {
    if (trace.motions[0] == 0 && trace.motions[1] == 0) {
        return float3(0.0);
    }
    float a = depths[push.depths.x].Load(int3(pixel, 0));
    float b = depths[push.depths.y].Load(int3(pixel, 0));
    uint motion = a >= b ? trace.motions[0] : trace.motions[1];
    return motion != 0 ? textures[motion].Load(int3(pixel, 0)).xyz : float3(0.0);
}

bool all_finite(float3 v) {
    return all((asuint(v) & 0x7F800000) != 0x7F800000);
}

// The most of a glossy surface's kept color, as luminance over white, that isn't its highlight.
static const float HIGHLIGHT = 1.5;
// The least motion of a hit about the surface that counts, as a share of the surface's depth.
static const float MOVING_LEAST = 1.0e-4;
// The least roughness of a lobe, `LEAST_ROUGHNESS` in shading.slang.
static const float LEAST_LOBE = 0.045;

// Workgroup counters for compacting pixels into a list without subgroup operations.
groupshared uint wg_miss_count;
groupshared uint wg_miss_base;

// The slot that `thread` of the workgroup takes in the list that `counts[3]` counts, if it `wants`
// one. Each thread of the group calls it, outside any branch, as it waits for them all.
uint compacted(bool wants, uint thread, uint* counts) {
    if (thread == 0u) {
        wg_miss_count = 0u;
    }
    GroupMemoryBarrierWithGroupSync();
    uint slot = 0u;
    if (wants) {
        InterlockedAdd(wg_miss_count, 1u, slot);
    }
    GroupMemoryBarrierWithGroupSync();
    if (thread == 0u && wg_miss_count > 0u) {
        InterlockedAdd(counts[3], wg_miss_count, wg_miss_base);
    }
    GroupMemoryBarrierWithGroupSync();
    return wg_miss_base + slot;
}

// Threads per workgroup and max X workgroups for `rt_reflections_main`'s 2D indirect dispatch
// (matching `RT_REFLECTION_GROUP` and `RT_REFLECTION_MAX_GROUPS_X` in `trace.slang`).
static const uint RT_GROUP = 64u;
static const uint RT_MAX_GROUPS_X = 4096u;

// Every how many frames the last averaged frame found that a ray is due where this one shows the
// point `center` of `pixel`, of `roughness`; 1 where that frame didn't show it.
uint asked_every(Trace trace, uint2 pixel, float3 center, float roughness) {
    if (trace.averaged_kept == 0u) {
        return 1u;
    }
    float3 before =
        center - mul((float3x3)trace.view_from_world, motion_at(trace, int2(pixel)));
    float4 then = mul(trace.averaged_clip_from_view, float4(before, 1.0));
    float2 at = (then.xy / then.w * 0.5 + 0.5) * float2(trace.kept_size) + trace.offset;
    if (!(then.w > 0.0 && all(at >= 0.0) && all(at < float2(trace.kept_size)))) {
        return 1u;
    }
    int3 texel = int3(int2(at), 0);
    float4 surface = textures[trace.averaged_surfaces].Load(texel);
    bool same = surface.z >= 1.0 && abs(abs(surface.w) - then.w) <= SAME_DEPTH * then.w
        && abs(lobe_surface(surface.z).x - roughness) <= SAME_ROUGHNESS;
    return same ? held_every(textures[trace.averaged_kept].Load(texel).x) : 1u;
}

// Under temporal antialiasing, each pixel's surface, and its way over the lobe there and a place in
// `due` if its ray is due. Marching those alone takes half as long as marching each group's pixels
// together, where few are due.
[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void deal_main(uint3 thread: SV_DispatchThreadID, uint3 local: SV_GroupThreadID) {
    Trace trace = *push.trace;
    uint2 pixel = thread.xy;
    float2 size = float2(trace.size);
    bool due = false;
    if (all(pixel < trace.size)) {
        uint3 to = uint3(pixel, 0);
        float z = nearest_at(trace, 0, int2(pixel));
        float3 center = position(trace, (float2(pixel) + 0.5) / size, view_depth(trace, z));
        bool reflects = false;
        float roughness;
        float reflectance;
        bool in_4;
        float3 normal = float3(0.0);
        if (z > 0.0) {
            normal = surface_normal(trace, int2(pixel), center, z, reflects, roughness,
                                    reflectance, in_4);
        }
        float4 surface = float4(0.0);
        uint2 ray = uint2(0u);
        // Nothing where nothing opaque that reflects is, or its normal isn't finite, as with sky on
        // both sides.
        if (reflects && all_finite(normal)) {
            // A normal of the depth's alone tells no roughness, so its lobe is the narrowest.
            Lobe lobe =
                lobe_of(normal, -normalize(center), max(roughness, LEAST_LOBE), reflectance);
            uint every = 1u;
            if (!in_4) {
                every = max(ray_every(lobe, roughness),
                            asked_every(trace, pixel, center, roughness));
                float pace = trace.paced != 0u ? textures[trace.paced].Load(int3(0)).x : 0.0;
                if (pace > 0.0) {
                    // Between powers of 2, by chance.
                    float chance = noise_at(pixel + uint2(41, 7), trace.noise - 1u).x;
                    every = min(every << uint(pace + chance), SLOWEST);
                }
            }
            surface = float4(lobe_octahedral(mul(float4(normal, 0.0), trace.view_from_world).xyz),
                             lobe_alpha(max(roughness, LEAST_LOBE), reflectance),
                             min(center.z, BRIGHTEST) * (in_4 ? -1.0 : 1.0));
            ray = uint2(every, 0u);
            // The channels that show rays show each pixel's.
            bool whole = (trace.rt_flags & 4u) != 0u;
            if (whole || ray_due(pixel, trace.noise - 1u, every)) {
                float density;
                float2 u = noise_at(ray_cell(pixel, whole ? 1u : every),
                                    ray_noise(roughness, trace.noise - 1u));
                float3 way = lobe_way(lobe, u, density);
                ray = uint2(0u);
                if (density > 0.0) {
                    due = true;
                    ray = ray_packed(mul(float4(way, 0.0), trace.view_from_world).xyz, RAY_ESCAPED,
                                     density, false);
                }
            }
        }
        storage[trace.surfaces][to] = surface;
        // What's read only by its ray, unless a channel shows it.
        if ((trace.rt_flags & 4u) != 0u) {
            storage[trace.target][to] = float4(0.0);
        }
        push.found[pixel.y * trace.size.x + pixel.x] = ray;
    }
    uint slot = compacted(due, local.y * GROUP + local.x, push.due);
    if (due) {
        push.due[4u + slot] = pixel.x | (pixel.y << 16u);
    }
}

// Each pixel's mirror ray, into the reflections' first level: the colors found, compressed
// (`reflection_compressed`), times their trust, and that trust; 0 where nothing was found, or
// nothing opaque that reflects is. And into their surfaces' first level: the pixel's normal in the
// view, and its ray's spread times that trust, 0 where nothing opaque that reflects is. The spread
// is in pixels per unit of a lobe's angle's tangent: `t / (d + t)` of the pixels a unit spans a
// unit ahead, for a point `d` from the eye and its hit `t` from the point, as a flat mirror shows
// what it reflects `d + t` away; shading narrows it where the surface curves.
//
// Where `Trace::rays` asks, the first level holds each ray's outcome instead, by `stored_as`, as
// `Channel::ReflectionRays` lists them: red how far behind what's there it passed, green its trust,
// where it found something trusted; flat colors where it found nothing, or nothing it trusts.
//
// When `Trace::rt_flags` bit 0 is set, all 64 workgroup threads execute uniformly through the
// workgroup compaction barriers (no early returns) to append low-trust pixels to `missed_pixels`.
[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void trace_main(uint3 thread: SV_DispatchThreadID, uint3 local: SV_GroupThreadID,
                uint3 group: SV_GroupID) {
    // Loaded whole, as the model shaders load the frame's data.
    Trace trace = *push.trace;
    uint2 pixel = thread.xy;
    bool in_bounds = all(pixel < trace.size);
    bool lobes = trace.noise != 0u;
    if (lobes) {
        uint i = (group.y * RT_MAX_GROUPS_X + group.x) * RT_GROUP + local.y * GROUP + local.x;
        in_bounds = i < push.due[3];
        uint packed = in_bounds ? push.due[4u + i] : 0u;
        pixel = uint2(packed & 0xFFFFu, packed >> 16u);
    }
    uint3 to = uint3(pixel, 0);
    bool rt_enabled = (trace.rt_flags & 1u) != 0u;
    bool has_medium = (trace.rt_flags & 2u) != 0u;
    float2 size = float2(trace.size);
    float3 center = float3(0.0);
    bool reflects = false;
    float roughness = 1.0;
    float3 normal = float3(0.0);
    if (in_bounds) {
        float z = nearest_at(trace, 0, int2(pixel));
        center = position(trace, (float2(pixel) + 0.5) / size, view_depth(trace, z));
        if (lobes) {
            // A ray due is one of a surface that reflects.
            reflects = true;
            roughness = lobe_surface(storage[trace.surfaces][to].z).x;
        } else if (z > 0.0) {
            float reflectance;
            bool in_4;
            normal = surface_normal(trace, int2(pixel), center, z, reflects, roughness,
                                    reflectance, in_4);
        }
    }
    // Nothing where padding past the view, nothing opaque, unreflecting, or non-finite normal
    // (as with sky on both sides).
    bool valid = in_bounds && reflects && all_finite(normal);
    float trust = 0.0;
    uint found_at = pixel.y * trace.size.x + pixel.x;
    if (!valid) {
        if (!lobes) {
            storage[trace.target][to] = float4(0.0);
            storage[trace.surfaces][to] = float4(0.0);
            storage_rg32f[trace.planes][to] = float2(0.0, 0.0);
        }
    } else {
        float3 view = normalize(center);
        float3 ray = reflect(view, normal);
        float3 world_ray = float3(0.0);
        // How likely the ray was, by solid angle: a way over the surface's lobe, where one's drawn.
        float density = 1.0;
        if (lobes) {
            float went;
            world_ray = ray_unpacked(push.found[found_at], went, density);
            ray = mul(trace.view_from_world, float4(world_ray, 0.0)).xyz;
        }
        // Rays back toward the view find what's behind it, which it doesn't show: faded out from
        // across the view to halfway toward it.
        float away = saturate(1.0 - 2.0 * dot(ray, -view));
        // As far as its reach, but short of the near plane, toward which the depth stops.
        float near = trace.depth_mul / (trace.depth_add + 1.0);
        float reach = trace.distance;
        if (ray.z < 0.0) {
            reach = min(reach, 0.99 * (center.z - near) / -ray.z);
        }
        float3 origin = screen(trace, center);
        float3 way = screen(trace, center + ray * reach) - origin;
        float t = 0.0;
        bool found = away > 0.0 && trace.colors != 0 && march(trace, origin, way, t);
        float3 stopped = origin + clamp(t, 0.0, 1.0) * way;
        float3 reached = position(trace, stopped.xy / size, view_depth(trace, stopped.z));
        float3 color = float3(0.0);
        // Whether what the ray hit moves about the surface.
        bool moves = false;
        // FFX_SSSR_ValidateHit: what's found as far as two pixels from where the ray set out is the
        // surface itself; the sky isn't found. Inside a closed mesh, the ray found it wherever it
        // came in. Elsewhere, it isn't found from behind, and is trusted less the farther behind
        // the ray passed.
        int2 hit = int2(stopped.xy);
        float surface = nearest_at(trace, 0, hit);
        bool closed = closed_back(hit, surface) > 0.0;
        bool apart = any(abs(stopped.xy - origin.xy) >= 2.0);
        // A ray that came into a closed mesh behind its front came in from the side, at its
        // outline, whose colors mix the mesh's with what's behind it, by the antialiasing and the
        // colors' filter. So they're taken at the middle of a pixel as far as `INSET` on, while the
        // ray is still inside, and in the same mesh, as far as its intervals overlap. One that came
        // in through the front takes them where it did.
        float2 from = stopped.xy;
        // Beside an outline, the kept colors mix what's either side of it, as antialiasing weighs
        // them: a small bright lamp's outline darker than its share, and what's behind it brighter.
        // A lobe's rays that hit there are traced through the scene instead, where they can be.
        bool mixed = false;
        bool at_outline = false;
        if (found && apart && (closed || lobes)) {
            // Only inset when `hit` sits on a closed mesh's silhouette outline (any 3x3 neighbor
            // across a depth discontinuity), where TAA and bilinear sampling mix foreground and
            // background colors. Interior front faces keep secant-refined `stopped.xy` so curved
            // reflections stay free of concentric rings.
            float2 last = bounds_at(trace, 0, hit);
            [unroll]
            for (int dy = -1; dy <= 1; dy++) {
                [unroll]
                for (int dx = -1; dx <= 1; dx++) {
                    if (dx == 0 && dy == 0) {
                        continue;
                    }
                    float2 nb = bounds_at(trace, 0, hit + int2(dx, dy));
                    if (nb.x == 0.0 || nb.x < last.y || last.x < nb.y) {
                        at_outline = true;
                    }
                }
            }
            mixed = lobes && rt_enabled && at_outline;
            if (closed && at_outline && !mixed) {
                // A pixel a step. Apart, the ray moved 2 pixels at least, so its whole way spans 2
                // or more.
                float3 per_pixel = way / max(abs(way.x), abs(way.y));
                for (uint i = 1; i <= INSET; i++) {
                    float3 on = stopped + float(i) * per_pixel;
                    if (any(on.xy < 0.0) || any(on.xy >= size)) {
                        break;
                    }
                    int2 next = int2(on.xy);
                    float2 bounds = bounds_at(trace, 0, next);
                    bool inside = on.z <= bounds.x && on.z >= bounds.y;
                    bool overlaps = bounds.y <= last.x && last.y <= bounds.x;
                    if (!inside || !overlaps || !(closed_back(next, bounds.x) > 0.0)) {
                        break;
                    }
                    hit = next;
                    surface = bounds.x;
                    last = bounds;
                }
                from = float2(hit) + 0.5;
            }
        }
        // Turned back. Or why `march` found nothing, as its checks tell: the end passed, the view
        // left, or else its steps taken. Or what it found: the surface itself, or nothing opaque.
        float3 outcome = float3(0.0, 1.0, 1.0);
        if (away > 0.0) {
            float3 at = origin + t * way;
            bool left = any(at.xy < 0.0) || any(at.xy >= size);
            outcome = found ? (apart ? float3(0.5) : float3(1.0, 1.0, 0.0))
                : t > 1.0 ? float3(0.0, 0.0, 0.5)
                : left ? float3(0.0, 0.0, 1.0)
                : float3(1.0);
        }
        float3 world_moved = float3(0.0);
        // Within two pixels too, as at a mover's foot: the floor there kept its light for a second.
        if (found && surface > 0.0) {
            world_moved = motion_at(trace, hit);
            if (lobes) {
                float3 about = world_moved - motion_at(trace, int2(pixel));
                moves = length(about) > MOVING_LEAST * center.z;
            }
        }
        if (found && apart && surface > 0.0) {
            float3 seen = position(trace, from / size, view_depth(trace, surface));
            bool hit_reflects;
            float hit_roughness;
            float hit_reflectance;
            bool hit_in_4;
            float3 facing = surface_normal(
                trace, hit,
                position(trace, (float2(hit) + 0.5) / size, view_depth(trace, surface)), surface,
                hit_reflects, hit_roughness, hit_reflectance, hit_in_4);
            outcome = float3(1.0, 0.0, 1.0);
            // When RT fallback is active, drop closed-mesh hidden back-side hits so RT shades the
            // true back face instead of proxying front-face colors.
            bool closed_back_side = rt_enabled && closed && dot(facing, ray) > 0.0;
            if (!closed_back_side && !mixed && (closed || dot(facing, ray) <= 0.0)) {
                // Trusted less toward the view's edges and toward the ray's reach. Where no back
                // face bounds it, it found the front, the less the farther behind it in view-Z the
                // ray passed, matching `depth_main`'s thickness interval.
                float behind = closed ? 1.0
                    : 1.0 - smoothstep(0.0, trace.thickness, abs(reached.z - seen.z));
                reached = closed ? reached : seen;
                float2 uv = stopped.xy / size;
                float2 margin = min(EDGE_FADE * float2(size.y / size.x, 1.0), float2(0.5));
                float2 border = smoothstep(float2(0.0), margin, uv)
                    * (1.0 - smoothstep(1.0 - margin, float2(1.0), uv));
                float traveled = length(reached - center);
                // Rays through the scene reach any distance, so what's far doesn't fade for them.
                float far = rt_enabled ? 1.0
                    : saturate((trace.distance - traveled) / (trace.distance * DISTANCE_FADE));
                // What the frame before kept where the hit showed then, at this frame's exposure;
                // faded smoothly toward that view's edges too, and nothing where it was out of
                // view or hidden. Subtract per-pixel world motion at the hit so moving reflectors
                // track without lag.
                float3 seen_prev = seen - mul((float3x3)trace.view_from_world, world_moved);
                float4 then = mul(trace.previous_clip_from_view, float4(seen_prev, 1.0));
                float2 kept = then.xy / then.w * 0.5 + 0.5;
                // A perspective's W is how far ahead.
                bool shows = then.w > 0.0 && all(kept >= 0.0) && all(kept <= 1.0);
                // Without rays through the scene, an outline that still stands there keeps its mixed
                // colors: over a lobe's rays, what one side gains is what the other loses.
                if (shows && lobes && (rt_enabled || !at_outline)) {
                    bool hidden;
                    bool alone = kept_alone(trace, kept, then.w, hidden);
                    shows = rt_enabled ? alone : !hidden;
                } else if (shows) {
                    shows = !was_hidden(trace, kept, then.w);
                }
                if (shows) {
                    float2 prev_border = smoothstep(float2(0.0), margin, kept)
                        * (1.0 - smoothstep(1.0 - margin, float2(1.0), kept));
                    float2 edge = min(border, prev_border);
                    trust = behind * behind * edge.x * edge.y * far * away;
                    SamplerState clamp_ = samplers[LINEAR_CLAMP];
                    float3 found = textures[trace.colors]
                        .SampleLevel(clamp_, kept_at(trace, kept, 0.5), 0.0).rgb;
                    if (has_medium) {
                        MediumTrace medium = *push.medium;
                        float3 refl_world = mul(medium.world_from_ahead, float4(center, 1.0)).xyz;
                        float3 hit_world = mul(medium.world_from_ahead, float4(seen, 1.0)).xyz;
                        float3 hit_prev = hit_world - world_moved;
                        float3 prev_delta = hit_prev - medium.prev_camera;
                        float prev_dist = length(prev_delta);
                        float3 prev_way =
                            prev_dist > 1.0e-5 ? prev_delta / prev_dist : float3(0.0, 1.0, 0.0);
                        float4 prev_fog_val = fog_along_with(
                            medium.prev_fog, medium.irradiance, medium.prev_specular_levels,
                            medium.prev_sky_turn, medium.prev_camera, prev_way, prev_dist, false);
                        Aerial prev_aerial = medium.curr_aerial;
                        prev_aerial.luminance = medium.prev_aerial_luminance;
                        float4 prev_haze = aerial_between(prev_aerial, medium.prev_exposure,
                                                          medium.prev_camera, hit_prev);
                        float3 raw_prev = unhazed(prev_haze, unfogged(prev_fog_val, found));
                        float3 raw_curr = finite(raw_prev * trace.scale);
                        float4 refl_haze = aerial_between(medium.curr_aerial, medium.curr_exposure,
                                                          refl_world, hit_world);
                        float3 hazed_refl = raw_curr * refl_haze.a + refl_haze.rgb;
                        float3 refl_delta = hit_world - refl_world;
                        float refl_dist = length(refl_delta);
                        float3 refl_way =
                            refl_dist > 1.0e-5 ? refl_delta / refl_dist : float3(0.0, 1.0, 0.0);
#if defined(LIGHTS_AIR)
                        float4 refl_fog =
                            fog_off_view(push.frame, refl_world, refl_way, refl_dist, false);
#else
                        Fog refl_fog_params =
                            fog_from(medium.curr_fog, medium.curr_camera, refl_world);
                        float4 refl_fog = fog_along_analytic(
                            refl_fog_params, medium.irradiance, medium.curr_specular_levels,
                            medium.curr_sky_turn, refl_world, refl_way, refl_dist, false);
#endif
                        color = fogged(refl_fog, float4(hazed_refl, 1.0)).rgb;
                        if (rt_enabled) {
                            trust *= smoothstep(0.05, 0.20, prev_fog_val.a * prev_haze.a);
                        }
                    } else {
                        color = finite(found * trace.scale);
                    }
                    // A glossy surface's highlight is where the view sees it, not where the ray
                    // does. So what's past `HIGHLIGHT` is the traced scene's to find, by a share
                    // that leaves no edge.
                    if (lobes && rt_enabled && hit_reflects) {
                        trust *= HIGHLIGHT / max(luminance(color), HIGHLIGHT);
                    }
                    outcome = float3(1.0 - behind * behind, trust, 0.0);
                } else {
                    trust = 0.0;
                    outcome = float3(1.0, 0.5, 0.0);
                }
            }
        }
        float distance = length(reached - center);
        float per_unit = size.y / abs(trace.view_mul.y);
        float spread = min(distance / (length(center) + distance), 1.0) * per_unit;
        // Kept a number, which shading picks a level by, as `min` keeps no NaN on every device.
        bool kept = all_finite(float3(spread, trust, 0.0));
        trust = kept ? trust : 0.0;
        if (lobes) {
            // Linear, so what resolve.slang averages keeps its mean.
            storage[trace.target][to] = trace.rays != 0 ? float4(stored_as(outcome), 1.0)
                                                        : float4(color * trust, trust);
            // One that hit too near to tell from its own surface says nothing of the sky, so where
            // none is traced through the scene, those round it stand for it.
            bool blind = found && !apart && !rt_enabled;
            push.found[found_at] = !blind
                ? ray_packed(world_ray, trust > 0.0 ? distance : RAY_ESCAPED, density, moves)
                : uint2(0u);
        } else {
            storage[trace.target][to] = trace.rays != 0 ? float4(stored_as(outcome), 1.0)
                : kept ? float4(reflection_compressed(color) * trust, trust)
                : float4(0.0);
            storage[trace.surfaces][to] =
                float4(normal, kept ? min(spread * trust, BRIGHTEST) : 0.0);
            storage_rg32f[trace.planes][to] = float2(1.0, 1.0 / max(center.z, 1.0e-6));
        }
    }
    if (rt_enabled) {
        bool need_rt = valid && roughness < trace.rt_max_roughness && trust < 0.99;
        uint slot = compacted(need_rt, local.y * GROUP + local.x, push.dispatch_args);
        if (need_rt) {
            push.missed_pixels[slot] = pixel.x | (pixel.y << 16u);
        }
    }
}

// Converts the compacted missed-pixel count in `push.dispatch_args[3]` into a 2D indirect
// dispatch command `{ x, y, 1 }` within `maxComputeWorkGroupCount`.
[shader("compute")]
[numthreads(1, 1, 1)]
void prepare_dispatch_main() {
    // At most every pixel, whatever the word reads as: more groups than that would trace for minutes.
    uint count = min(push.dispatch_args[3], push.size.x * push.size.y);
    uint groups = (count + RT_GROUP - 1u) / RT_GROUP;
    push.dispatch_args[0] = min(groups, RT_MAX_GROUPS_X);
    push.dispatch_args[1] = groups > 0u ? (groups + RT_MAX_GROUPS_X - 1u) / RT_MAX_GROUPS_X : 1u;
    push.dispatch_args[2] = 1u;
    // The next frame's pace, for as many rays as the budget: twice as many now are dealt half as
    // often then. So no frame's rays wait to be counted first.
    if (push.source_size.x != 0u) {
        float pace = push.source_size.y != 0u ? storage[push.target][uint3(0, 0, 0)].x : 0.0;
        pace += log2(max(float(count), 1.0) / float(push.source_size.x));
        storage[push.target][uint3(0, 0, 0)] = float4(clamp(pace, 0.0, log2(float(SLOWEST))));
    }
}

// Storage slot `slot`'s texel at `at`, of the level read; nothing past its sides.
float4 finer_at(uint slot, int2 at) {
    if (any(at < 0) || any(at >= int2(push.source_size))) {
        return float4(0.0);
    }
    return storage[slot][uint3(uint2(at), 0)];
}

// Storage slot `slot`'s `rg32f` texel at `at`, of the level read; nothing past its sides.
float2 finer_plane_at(uint slot, int2 at) {
    if (any(at < 0) || any(at >= int2(push.source_size))) {
        return float2(0.0);
    }
    return storage_rg32f[slot][uint3(uint2(at), 0)];
}

// A later level of the reflections, their surfaces and their planes, each texel the binomial mean
// of the 4 by 4 under it, weighed 1, 3, 3, 1 each way: of the reflections' colors times their
// trust, and their trust; of the surfaces' normals, as long as the share covered where they're
// alike, and their spreads times their trust; and of the planes' `(coverage, coverage / depth)`.
// Each keeps the middle of what it averages, which a 2 by 2 mean moves to its texel's, so a
// reflection read from it slides with the view rather than jumping a texel at a time.
[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void blur_main(uint3 thread: SV_DispatchThreadID) {
    uint2 at = thread.xy;
    if (any(at >= push.size)) {
        return;
    }
    static const float WEIGHTS[4] = { 1.0, 3.0, 3.0, 1.0 };
    int2 first = int2(at) * 2 - 1;
    float4 colors = float4(0.0);
    float4 surfaces = float4(0.0);
    float2 planes = float2(0.0);
    for (int y = 0; y < 4; y++) {
        for (int x = 0; x < 4; x++) {
            float weight = WEIGHTS[x] * WEIGHTS[y];
            int2 under = first + int2(x, y);
            colors += weight * finer_at(push.source, under);
            surfaces += weight * finer_at(push.surfaces.x, under);
            planes += weight * finer_plane_at(push.planes.x, under);
        }
    }
    storage[push.target][uint3(at, 0)] = colors / 64.0;
    storage[push.surfaces.y][uint3(at, 0)] = surfaces / 64.0;
    storage_rg32f[push.planes.y][uint3(at, 0)] = planes / 64.0;
}

// The view's colors, as the frame drew and resolved them, kept for the next frame's rays: each
// texel as is, or sampled at its center where TAA resolved them at another size. In alpha, how far
// ahead what's drawn there is, by which `was_hidden` and `kept_alone` tell whose colors they are.
[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void keep_main(uint3 thread: SV_DispatchThreadID) {
    uint2 at = thread.xy;
    if (at.x >= push.size.x || at.y >= push.size.y) {
        return;
    }
    Texture2D source = textures[push.source];
    float3 color;
    if (all(push.source_size == push.size)) {
        color = source.Load(int3(int2(at), 0)).rgb;
    } else {
        float2 uv = (float2(at) + 0.5) / float2(push.size);
        color = source.SampleLevel(samplers[LINEAR_CLAMP], uv, 0.0).rgb;
    }
    float depth = depths[push.depths.x].Load(int3(int2(at), 0));
    float ahead = min(push.depth_mul / (push.depth_add + depth), BRIGHTEST);
    storage[push.target][uint3(at, 0)] = float4(finite(color), ahead);
}
