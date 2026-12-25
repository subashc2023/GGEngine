// The light that reaches each point the view shows from all around, but for the lights': the mean of
// the rays near_rays.slang traces, one a pixel a frame, over frames and neighbors.
//
// Passes, a pixel a thread:
// - `points_main`: where each pixel's point is and how its plane lies, by the view's depth, for its
//   ray, which near_rays.slang traces next.
// - `accumulate_main`: each pixel's rays averaged over frames, by a history that's found where the
//   point showed and dropped where another did, as ao.slang's. A point that comes into view starts
//   from the probes' light, which counts as `PRIOR` rays. Where the light changed, and there alone, it
//   goes on from its last `LATELY` rays (`gone_of`), or holds few while its probes warm (`relit_at`).
// - `blur_main`: that mean over neighbors on the same plane, farther each time (Dammertz et al.,
//   "Edge-Avoiding À-Trous Wavelet Transform for fast Global Illumination Filtering", 2010), but only
//   as far as what the rays found is near, the more rays it holds. So a contact's shadow sharpens as
//   a view holds still. The history keeps what no blur touched. The blurs carry how far the last
//   rays are off their mean too, by which the last tells where the light changed.
// - `spread_main`: the view's own pixels from the four nearest of the gather's, by how near they are
//   to each one's plane, tilted to the shading's normal.
//
// A pixel holds its light, over π and exposed, and `way`: the mean of its rays' ways, each times its
// light's luminance. Where the shading's normal leans, more light arrives from that side: `tilted`.
//
// `Near` and `NearPush` match `Near` and `Push` in src/near.rs field for field.

#include "mesh.slang"
#include "bounce.slang"
#include "near_rays.slang"

[[vk::binding(0, 0)]] Texture2D<float> depths[];
[[vk::binding(2, 0)]] [format("rgba16f")] RWTexture2DArray<float4> storage[];
[[vk::binding(2, 0)]] [format("r32f")] RWTexture2DArray<float> scalars[];

struct Near {
    // From view space, X right, Y up and Z ahead, to the world; and from the world to the frame
    // before's clip space and this one's, both without antialiasing's offset.
    float4x4 world_from_ahead;
    float4x4 previous_clip_from_world;
    float4x4 clip_from_world;
    // As ao.slang's `Push` has them.
    float2 view_mul;
    float2 view_add;
    float depth_mul;
    float depth_add;
    // The gather's size and the view's, in pixels.
    uint2 size;
    uint2 view;
    // Bindless textures: two depths whose nearer is what's opaque, and of what drew each, or 0 for
    // none, its motion in the world and its shading normals.
    uint2 depths;
    uint2 motions;
    uint2 normals;
    // Bindless textures of what the frame before kept, and storage slots for what this one does: the
    // light, with how far ahead its point is; and `way`, with the frames it holds and its opening.
    uint2 previous;
    uint2 kept;
    // The storage slot of the view's image: the light, and in alpha, by `gathered_alpha`, how much
    // more of it comes from about the mirror's way, and its opening.
    uint target;
    // Not 0 if there's a frame before to take from.
    uint taken;
    // Takes the light it kept to this frame's exposure.
    float scale;
    // How near something hides a point, for its opening.
    float radius;
    // View pixels across and down per pixel of the gather.
    uint step;
    uint noise;
    // The most rays a pixel holds.
    float most;
    // Not 0 where the probes hold the light as it is, so that a new point may start from it.
    uint starts;
    // As `previous` and `kept`: `Held::nearness`.
    uint previous_nearness;
    uint kept_nearness;
    // As those: the light of its last `LATELY` rays, and in alpha how far a ray's is from the mean.
    uint previous_lately;
    uint kept_lately;
    // As those: how surely the light each held is gone, `gone_of`.
    uint previous_gone;
    uint kept_gone;
    // Not 0 while probes look for light that changed, and warm anew where it did.
    uint relit;
    uint unused;
    // The frame's data, whose probes a new point starts from.
    Frame* frame;
};

struct NearPush {
    Near* near;
    // The frame's rays, `NEAR_RAY` words each.
    uint* found;
    // What a pass reads and writes, `HELD` words a pixel, as `packed_held` packs them.
    uint* from;
    uint* to;
    // How far apart a blur's neighbors are, in pixels.
    uint apart;
    // Not 0 in the last blur.
    uint last;
};
[[vk::push_constant]] ConstantBuffer<NearPush> push;

static const uint GROUP = 8;
// How far, relative, a history's depth may be from its point's, as ao.slang's `DEPTH_SLACK`.
static const float DEPTH_SLACK = 0.02;
// The rays the probes' light counts as. In a corner they don't see into it can be several times too
// bright, and a turning view shows new ones all the time.
static const float PRIOR = 0.5;
// The rays up to which each weighs more than those before it, so that what a point started from, the
// probes' light or a light that changed, fades by the square of their count.
static const float SOON = 16.0;
// The rays whose light a pixel keeps apart from its mean, to tell where light changes. Blurred, they're
// off the mean by more than `ERRORS` times what their spread makes likely there. The blurs past the
// first take the same rays more than once, which `SHARED` makes up for in that likely error's square.
//
// NRD holds the long mean within the short one's spread, https://github.com/NVIDIA-RTX/NRD. In a model
// that took 10 to 13% off the light wherever part of it comes by one ray in hundreds.
static const float LATELY = 4.0;
static const float ERRORS = 3.0;
static const float SHARED = 1.7;
// The most rays a pixel holds while it moves over the view: each frame reads its mean from between
// texels, which wears away creases.
static const float MOVING = 12.0;
// The most rays a pixel holds while the probes round it warm to other light: `CHANGING_RAYS` in
// src/near.rs.
static const float CHANGING = 3.0;
// How far a blur reaches, over how far a pixel's rays go before they find something, once it holds
// `SETTLED` rays: light changes over a surface about as fast as what it comes from is near. What's
// nearer than `NEAREST` pixels of the gather counts as that far, so some neighbors always help.
static const float BLUR_REACH = 0.2;
static const float SETTLED = 64.0;
static const float NEAREST = 16.0;

// A pixel's mean: `light` over π, exposed; `way`; the share of its rays that went past what's near,
// `open`; how near what they found is, `nearness`, the mean of 1 over how far they went; the frames it
// holds; and how far its last rays' luminance is off, and the error of that.
struct Held {
    float3 light;
    float3 way;
    float open;
    float nearness;
    float frames;
    float off;
    float error;
};

// The words a pixel's mean takes: `HELD` in src/near.rs.
static const uint HELD = 5u;

// Its opening and frames in a byte each, frames by halves.
void packed_held(uint* to, uint index, Held held) {
    uint bytes = uint(round(saturate(held.open) * 255.0))
        | (uint(round(min(held.frames * 2.0, 255.0))) << 8u);
    uint* words = to + index * HELD;
    words[0] = halves(held.light.r, held.light.g);
    words[1] = halves(held.light.b, held.nearness);
    words[2] = halves(held.way.x, held.way.y);
    words[3] = half_bits(held.way.z) | (bytes << 16u);
    words[4] = halves(held.off, held.error);
}

Held unpacked_held(uint* from, uint index) {
    uint* words = from + index * HELD;
    uint last = words[3];
    float2 b = from_halves(words[1]);
    float2 off = from_halves(words[4]);
    Held held;
    held.light = float3(from_halves(words[0]), b.x);
    held.nearness = b.y;
    held.way = float3(from_halves(words[2]), from_halves(last).x);
    held.open = float((last >> 16u) & 0xFFu) / 255.0;
    held.frames = float(last >> 24u) * 0.5;
    held.off = off.x;
    held.error = off.y;
    return held;
}

float luminance_of(float3 color) {
    return dot(color, float3(0.2126, 0.7152, 0.0722));
}

// How surely the light a pixel holds is gone, 0 to 1: by how far the last rays round it are off their
// means, over the error of that. A pixel's own are too few to tell.
float gone_of(Held blurred) {
    float off = abs(blurred.off);
    float error = ERRORS * blurred.error;
    float share = error / max(off, 1.0e-6);
    return off > max(error, 1.0e-6) ? 1.0 - share * share : 0.0;
}

// `v` as a half float, rounded up or down by `u`, 0 to 1, so that what's kept each frame keeps its
// mean.
float4 dithered(float4 v, float u) {
    return asfloat((asuint(v) + uint(saturate(u) * 8191.0)) & ~0x1FFFu);
}

float3 position(Near near, float2 pixel, float z) {
    float2 uv = (pixel * float(near.step) + 0.5) / float2(near.view);
    return float3((near.view_mul * uv + near.view_add) * z, z);
}

// How wide a pixel of the gather is `z` ahead.
float width_at(Near near, float z) {
    return z * abs(near.view_mul.y) * float(near.step) / float(near.view.y);
}

// Catmull and Rom's weights of the four texels in a row round a point `f` past the second. They keep
// creases that linear ones blur a little more each frame.
float4 cubic(float f) {
    return float4(((1.0 - 0.5 * f) * f - 0.5) * f, (1.5 * f - 2.5) * f * f + 1.0,
                  ((2.0 - 1.5 * f) * f + 0.5) * f, 0.5 * (f - 1.0) * f * f);
}

// Adds what the frame before kept at `texel` to `sum` by `weight`, if its depth is within `slack` of
// `depth` and it found any light yet. Its frames and opening come apart first: neighbors trace by
// turns, so the fraction of their blended counts would read as an opening.
void take(Near near, int2 texel, float weight, float depth, float slack, inout Held sum,
          inout float4 lately, inout float weights) {
    if (any(texel < 0) || any(texel >= int2(near.size)) || weight == 0.0) {
        return;
    }
    float4 kept = textures[near.previous.x].Load(int3(texel, 0));
    if (!(abs(kept.a - depth) <= slack)) {
        return;
    }
    float4 way = textures[near.previous.y].Load(int3(texel, 0));
    float frames = floor(way.a);
    if (frames > 0.0) {
        sum.light += weight * kept.rgb;
        sum.way += weight * way.xyz;
        sum.open += weight * (way.a - frames) * 2.0;
        sum.nearness += weight * textures[near.previous_nearness].Load(int3(texel, 0)).x;
        sum.frames += weight * frames;
        lately += weight * textures[near.previous_lately].Load(int3(texel, 0));
        weights += weight;
    }
}

// How much of the light at a face of normal `normal` at `world` is of probes that found it changed and
// warm by it, 0 to 1.
float relit_at(Near near, float3 world, float3 normal) {
    Probes probes = near.frame->probes;
    for (uint c = 0u; c < PROBE_CASCADES; c++) {
        float4 corner = probes.corners[c];
        float3 local = (world + normal * (NORMAL_BIAS * corner.w) - corner.xyz) / max(corner.w, 1.0e-6);
        if (!(corner.w > 0.0) || any(local < 0.0) || any(local > float3(PROBES) - 1.001)) {
            continue;
        }
        float3 base = floor(local);
        float3 part = local - base;
        float on = 0.0;
        float warming = 0.0;
        for (uint k = 0u; k < 8u; k++) {
            uint3 step = uint3(k & 1u, (k >> 1u) & 1u, k >> 2u);
            uint there = probe_index((probes.wraps[c].xyz + uint3(base) + step) % PROBES);
            float4 state =
                textures[probes.states].Load(int3(int2(probe_texel(probes.wraps[c].w, there)), 0));
            float3 to_probe = corner.xyz - world + (base + float3(step) + state.xyz) * corner.w;
            if (state.w >= 1.0 && dot(to_probe, normal) > 0.0) {
                float3 along = select(step != 0u, part, 1.0 - part);
                float weight = along.x * along.y * along.z;
                on += weight;
                warming += state.w < WARM_AGE ? weight : 0.0;
            }
        }
        if (on > 0.0) {
            return warming / on;
        }
    }
    return 0.0;
}

// The view-space point the view shows at `at`, and 0 ahead past its edges or where nothing opaque is.
float3 near_point(Near near, int2 at) {
    if (any(at < 0) || any(at >= int2(near.view))) {
        return float3(0.0);
    }
    float depth = max(depths[near.depths.x].Load(int3(at, 0)),
                      depths[near.depths.y].Load(int3(at, 0)));
    if (!(depth > 0.0)) {
        return float3(0.0);
    }
    float z = min(near.depth_mul / (near.depth_add + depth), FARTHEST);
    float2 uv = (float2(at) + 0.5) / float2(near.view);
    return float3((near.view_mul * uv + near.view_add) * z, z);
}

// How far a point `z` ahead is from being in line with the next two pixels' to one side, `one` and
// `two` ahead, or 0 for none. Over a plane, 1 over the distance ahead changes evenly from pixel to
// pixel. The first step counts a little, for what's two pixels wide.
float near_bend(float z, float one, float two) {
    if (!(one > 0.0)) {
        return 3.4e38;
    }
    float step = 1.0 / one - 1.0 / z;
    return abs(step - ((two > 0.0 ? 1.0 / two : 0.0) - 1.0 / one)) + 0.02 * abs(step);
}

// The way along the surface from `center`, which the view shows at `at`, over `by`, a pixel across or
// down: to the side whose points it's in line with, or 0 for neither. Where two walls meet, the
// neighbor nearer in depth is often the other wall's.
float3 near_along(Near near, float3 center, int2 at, int2 by) {
    float3 before = near_point(near, at - by);
    float3 after = near_point(near, at + by);
    if (!(max(before.z, after.z) > 0.0)) {
        return float3(0.0);
    }
    return near_bend(center.z, after.z, near_point(near, at + 2 * by).z)
            < near_bend(center.z, before.z, near_point(near, at - 2 * by).z)
        ? after - center : center - before;
}

[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void points_main(uint3 thread: SV_DispatchThreadID) {
    Near near = loadAligned<16>(push.near);
    uint2 pixel = thread.xy;
    if (any(pixel >= near.size)) {
        return;
    }
    uint* out = push.found + (pixel.y * near.size.x + pixel.x) * NEAR_RAY;
    int2 at = int2(pixel * near.step);
    float3 center = near_point(near, at);
    float3 normal = float3(0.0, 1.0, 0.0);
    if (center.z > 0.0) {
        float3 across = near_along(near, center, at, int2(1, 0));
        float3 down = near_along(near, center, at, int2(0, 1));
        normal = cross(across, down);
        float length2 = dot(normal, normal);
        normal = length2 > 1.0e-30 ? normal * rsqrt(length2) : -normalize(center);
        normal = dot(normal, center) > 0.0 ? -normal : normal;
        normal = normalize(mul(near.world_from_ahead, float4(normal, 0.0)).xyz);
    }
    out[0] = 0u;
    out[1] = 0u;
    out[2] = near_normal_packed(normal);
    out[3] = asuint(center.z);
    out[4] = 0u;
}

// How far ahead the pixel's point is, 0 for none.
float ahead_at(Near near, int2 pixel) {
    int2 at = clamp(pixel, int2(0), int2(near.size) - 1);
    return asfloat(push.found[(at.y * near.size.x + at.x) * NEAR_RAY + 3u]);
}

// What the probes say comes to a face of normal `normal` at `world`, as a mean of `PRIOR` rays.
Held probed(Near near, float3 world, float3 normal) {
    Frame* frame = near.frame;
    Ways ways;
    ways.world = world;
    ways.vertex_normal = normal;
    ways.normal = normal;
    ways.view = normalize(frame->eye.xyz - world * frame->eye.w);
    float4 found = bounce_at(frame, ways);
    Held held;
    held.light = found.rgb;
    if (frame->specular_levels > 0u) {
        held.light += cubes[frame->irradiance]
                          .SampleLevel(samplers[LINEAR_CLAMP], sky_way(frame->sky_turn, normal), 0.0)
                          .rgb * (found.a * frame->sky_luminance);
    }
    held.light = min(finite(held.light * frame->exposure), BRIGHTEST);
    held.way = normal * (luminance_of(held.light) * (2.0 / 3.0));
    held.open = 1.0;
    held.nearness = 0.0;
    held.frames = PRIOR;
    return held;
}

[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void accumulate_main(uint3 thread: SV_DispatchThreadID) {
    Near near = loadAligned<16>(push.near);
    uint2 pixel = thread.xy;
    if (any(pixel >= near.size)) {
        return;
    }
    uint index = pixel.y * near.size.x + pixel.x;
    NearRay ray = near_ray(push.found, index);
    float z = ray.ahead;
    uint3 to = uint3(pixel, 0);
    if (!(z > 0.0)) {
        Held none = {};
        packed_held(push.to, index, none);
        storage[near.kept.x][to] = float4(0.0);
        storage[near.kept.y][to] = float4(0.0);
        scalars[near.kept_nearness][to] = 0.0;
        storage[near.kept_lately][to] = float4(0.0);
        return;
    }
    Held held;
    held.light = ray.light;
    held.way = ray.way * luminance_of(held.light);
    held.open = smoothstep(0.3 * near.radius, near.radius, ray.went);
    held.nearness = ray.went > 0.0 ? 1.0 / max(ray.went, NEAREST * width_at(near, z)) : 0.0;
    // A pixel whose ray waits for another frame goes on with what it held.
    bool traced = ray.went > 0.0;
    held.frames = traced ? 1.0 : 0.0;
    // What it held before, over no frames if nothing.
    Held past;
    past.frames = 0.0;
    // The last rays' light and spread, as `Near::previous_lately` has them, and how much of the light
    // that `past` holds is gone.
    float4 lately = float4(0.0);
    float gone = 0.0;
    bool moves = false;
    float3 world = mul(near.world_from_ahead, float4(position(near, float2(pixel), z), 1.0)).xyz;
    if (near.taken != 0u) {
        int2 view_pixel = min(int2(pixel * near.step), int2(near.view) - 1);
        float a = depths[near.depths.x].Load(int3(view_pixel, 0));
        float b = depths[near.depths.y].Load(int3(view_pixel, 0));
        uint motion = a >= b ? near.motions.x : near.motions.y;
        float3 moved = motion != 0u ? textures[motion].Load(int3(view_pixel, 0)).xyz : float3(0.0);
        float4 clip = mul(near.previous_clip_from_world, float4(world - moved, 1.0));
        float4 now = mul(near.clip_from_world, float4(world, 1.0));
        if (clip.w > 0.0) {
            int2 at = int2(pixel);
            float across = min(abs(ahead_at(near, at + int2(1, 0)) - z),
                               abs(z - ahead_at(near, at - int2(1, 0))));
            float down = min(abs(ahead_at(near, at + int2(0, 1)) - z),
                             abs(z - ahead_at(near, at - int2(0, 1))));
            float slack = DEPTH_SLACK * clip.w + across + down;
            // As far as the point moved over the view, so a still view's pixels keep to their own
            // texels, whose light then covers what antialiasing's offsets do.
            float2 moved_by = (clip.xy / clip.w - now.xy / now.w) * 0.5 * float2(near.view);
            float2 texel = float2(pixel) + moved_by / float(near.step);
            float2 nearest = round(texel);
            texel = all(abs(texel - nearest) < 0.01) ? nearest : texel;
            float2 floored = floor(texel);
            float2 f = texel - floored;
            float2 g = 1.0 - f;
            int2 corner = int2(floored);
            Held sum = {};
            float weights = 0.0;
            float depth = min(clip.w, BRIGHTEST);
            moves = any(f > 0.0);
            if (moves) {
                float4 by_x = cubic(f.x);
                float4 by_y = cubic(f.y);
                for (int i = 0; i < 16; i++) {
                    int2 step = int2(i & 3, i >> 2);
                    take(near, corner + step - 1, by_x[step.x] * by_y[step.y], depth,
                         slack + across + down, sum, lately, weights);
                }
                sum.light = clamp(sum.light, 0.0, BRIGHTEST);
                sum.nearness = max(sum.nearness, 0.0);
                sum.frames = max(sum.frames, 1.0);
                lately = max(lately, 0.0);
            }
            // The weights come to 1 where all sixteen are the point's surface.
            if (abs(weights - 1.0) > 1.0e-3) {
                sum = {};
                lately = float4(0.0);
                weights = 0.0;
                take(near, corner, g.x * g.y, depth, slack, sum, lately, weights);
                take(near, corner + int2(1, 0), f.x * g.y, depth, slack, sum, lately, weights);
                take(near, corner + int2(0, 1), g.x * f.y, depth, slack, sum, lately, weights);
                take(near, corner + int2(1, 1), f.x * f.y, depth, slack, sum, lately, weights);
            }
            if (weights > 0.01) {
                past.light = sum.light * (near.scale / weights);
                past.way = sum.way * (near.scale / weights);
                past.open = sum.open / weights;
                past.nearness = sum.nearness / weights;
                past.frames = sum.frames / weights;
                lately *= near.scale / weights;
                int2 there = clamp(int2(nearest), int2(0), int2(near.size) - 1);
                gone = traced ? textures[near.previous_gone].Load(int3(there, 0)).x : 0.0;
            }
        }
    }
    if (!(past.frames > 0.0) && near.starts != 0u) {
        past = probed(near, world, ray.normal);
        lately = float4(past.light, luminance_of(past.light));
    }
    float most = moves ? min(near.most, MOVING) : near.most;
    if (traced && near.relit != 0u) {
        most = lerp(most, min(most, CHANGING), saturate(4.0 * relit_at(near, world, ray.normal)));
    }
    float bright = luminance_of(held.light);
    if (past.frames > 0.0) {
        float share = 0.0;
        float before = luminance_of(past.light);
        past.light = lerp(past.light, lately.rgb, gone);
        // `way` is never longer than its light's luminance, but read by weights below 0 it can come out so.
        past.way *= luminance_of(past.light) / max(max(before, length(past.way)), 1.0e-20);
        past.frames = lerp(past.frames, min(past.frames, LATELY), gone);
        if (traced) {
            share = 1.0 / (min(past.frames, most - 1.0) + 1.0);
            if (near.starts != 0u && past.frames < min(SOON, most)) {
                share = max(share, 2.0 / (past.frames + 2.0));
            }
            float off = bright - luminance_of(past.light);
            lately = float4(lerp(lately.rgb, held.light, max(share, 1.0 / LATELY)),
                            sqrt(lerp(lately.a * lately.a, off * off, max(share, 1.0 / SOON))));
        }
        held.light = lerp(past.light, held.light, share);
        held.way = lerp(past.way, held.way, share);
        // By what the ray counts for: it went by where light comes from, as through an opening.
        float weighed = share * ray.over / (1.0 - share + share * ray.over);
        held.open = lerp(past.open, held.open, weighed);
        held.nearness = lerp(past.nearness, held.nearness, weighed);
        held.frames = min(past.frames + (traced ? 1.0 : 0.0), most);
    } else {
        lately = float4(held.light, bright);
    }
    held.off = luminance_of(lately.rgb) - luminance_of(held.light);
    // Of a running mean that takes 1 / n of each ray, whose noise is as 2n - 1 rays' mean's, but for
    // what the long mean shares of it.
    held.error = lately.a * sqrt(saturate(1.0 - LATELY / max(held.frames, 1.0)) / (2.0 * LATELY - 1.0));
    packed_held(push.to, index, held);
    float2 u = noise_at(pixel, near.noise + 31u);
    storage[near.kept.x][to] = dithered(float4(held.light, min(z, BRIGHTEST)), u.x);
    // Whole frames, up or down so that their mean stays, and past them half the opening.
    float alpha = floor(held.frames + u.y) + 0.5 * saturate(held.open);
    storage[near.kept.y][to] = dithered(float4(held.way, alpha), u.x);
    scalars[near.kept_nearness][to] = held.nearness;
    storage[near.kept_lately][to] = dithered(min(lately, BRIGHTEST), u.x);
}

[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void blur_main(uint3 thread: SV_DispatchThreadID) {
    Near near = loadAligned<16>(push.near);
    uint2 pixel = thread.xy;
    if (any(pixel >= near.size)) {
        return;
    }
    uint index = pixel.y * near.size.x + pixel.x;
    NearRay ray = near_ray(push.found, index);
    float z = ray.ahead;
    Held held = unpacked_held(push.from, index);
    if (!(z > 0.0)) {
        packed_held(push.to, index, held);
        if (push.last != 0u) {
            scalars[near.kept_gone][uint3(pixel, 0)] = 0.0;
        }
        return;
    }
    float3 normal = ray.normal;
    float3 at = mul(near.world_from_ahead, float4(position(near, float2(pixel), z), 1.0)).xyz;
    float reach = 1.0 / (width_at(near, z) * (0.5 + float(push.apart)));
    float narrows = sqrt(saturate(held.frames / SETTLED)) / BLUR_REACH;
    // Without a ray yet, it's its neighbors'.
    float weights = clamp(held.frames, 1.0e-4, 1.0);
    Held sum = held;
    sum.light *= weights;
    sum.way *= weights;
    sum.open *= weights;
    sum.nearness *= weights;
    sum.off *= weights;
    float error2 = weights * weights * held.error * held.error;
    for (int y = -1; y <= 1; y++) {
        for (int x = -1; x <= 1; x++) {
            int2 beside = int2(pixel) + int2(x, y) * int(push.apart);
            if ((x == 0 && y == 0) || any(beside < 0) || any(beside >= int2(near.size))) {
                continue;
            }
            uint there = uint(beside.y) * near.size.x + uint(beside.x);
            NearRay other = near_ray(push.found, there);
            float other_z = other.ahead;
            if (!(other_z > 0.0)) {
                continue;
            }
            float3 q = mul(near.world_from_ahead,
                           float4(position(near, float2(beside), other_z), 1.0)).xyz;
            float alike = saturate(dot(normal, other.normal));
            alike *= alike;
            alike *= alike;
            alike *= alike;
            float off = abs(dot(normal, q - at)) * reach;
            float weight = (x == 0 || y == 0 ? 0.5 : 0.25) * alike * alike * exp(-off * off);
            Held neighbor = unpacked_held(push.from, there);
            float within = length(q - at) * max(held.nearness, neighbor.nearness) * narrows;
            weight *= exp(-within * within);
            // One that averaged more frames says more.
            weight *= neighbor.frames > 0.0
                ? clamp(neighbor.frames / max(held.frames, 1.0), 0.1, 4.0) : 0.0;
            sum.light += weight * neighbor.light;
            sum.way += weight * neighbor.way;
            sum.open += weight * neighbor.open;
            sum.nearness += weight * neighbor.nearness;
            sum.off += weight * neighbor.off;
            error2 += weight * weight * neighbor.error * neighbor.error;
            weights += weight;
        }
    }
    sum.light /= weights;
    sum.way /= weights;
    sum.open /= weights;
    sum.nearness /= weights;
    sum.off /= weights;
    sum.error = sqrt(error2 * (push.apart > 1u ? SHARED : 1.0)) / weights;
    // What neighbors gave it, farther ones may take.
    sum.frames = held.frames > 0.0 ? held.frames : (weights > 1.0e-3 ? 0.5 : 0.0);
    packed_held(push.to, index, sum);
    if (push.last != 0u) {
        scalars[near.kept_gone][uint3(pixel, 0)] = gone_of(sum);
    }
}

// What a face of normal `leaned` takes of the light `held` found over a plane of normal `normal`,
// over what the plane takes. The light is taken to change across the hemisphere at an even slope,
// which a light from one side does more than: so it's held to twice.
float tilted(Held held, float3 normal, float3 leaned) {
    float light = luminance_of(held.light);
    if (!(light > 0.0)) {
        return 1.0;
    }
    float3 aside = held.way - normal * dot(held.way, normal);
    return clamp(0.5 + 0.5 * dot(normal, leaned) + (8.0 / 3.0) * dot(aside, leaned) / light, 0.0,
                 2.0);
}

// The light that comes to a face of normal `normal` from about `toward`, over a lobe as wide as the
// cosine's, over the mean of what `held` found. Rough GGX's lobes are about as wide.
float lobed(Held held, float3 normal, float3 toward) {
    float light = luminance_of(held.light);
    if (!(light > 0.0)) {
        return 1.0;
    }
    float3 aside = held.way - normal * dot(held.way, normal);
    float above = max(0.5 + 0.5 * dot(normal, toward), 0.25);
    return clamp(1.0 + (8.0 / 3.0) * dot(aside, toward) / (light * above), 0.0, 3.0);
}

[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void spread_main(uint3 thread: SV_DispatchThreadID) {
    Near near = loadAligned<16>(push.near);
    uint2 pixel = thread.xy;
    if (any(pixel >= near.view)) {
        return;
    }
    int3 here = int3(int2(pixel), 0);
    float a = depths[near.depths.x].Load(here);
    float b = depths[near.depths.y].Load(here);
    float depth = max(a, b);
    uint3 to = uint3(pixel, 0);
    if (!(depth > 0.0)) {
        storage[near.target][to] = float4(0.0, 0.0, 0.0, gathered_alpha(1.0, 1.0, 0.0));
        return;
    }
    float z = min(near.depth_mul / (near.depth_add + depth), FARTHEST);
    float2 at = float2(pixel) / float(near.step);
    float3 p = mul(near.world_from_ahead, float4(position(near, at, z), 1.0)).xyz;
    // The shading's normal, where what drew the nearer depth has one.
    float3 leaned = float3(0.0);
    uint normals = a >= b ? near.normals.x : near.normals.y;
    if (normals != 0u) {
        float4 shaded = textures[normals].Load(here);
        leaned = shaded.a > 0.0 ? shaded.xyz : leaned;
    }
    bool leans = dot(leaned, leaned) > 0.0;
    leaned = leans ? normalize(leaned) : leaned;
    float3 eye = mul(near.world_from_ahead, float4(0.0, 0.0, 0.0, 1.0)).xyz;
    float3 along_view = normalize(p - eye);
    float width = width_at(near, z);
    float2 floored = floor(at);
    float2 f = at - floored;
    int2 corner = int2(floored);
    float3 sum = float3(0.0);
    float2 shape = float2(0.0);
    float weights = 0.0;
    uint taps = near.step == 1u ? 1u : 4u;
    for (uint i = 0u; i < taps; i++) {
        int2 offset = int2(int(i & 1u), int(i >> 1u));
        float2 along = lerp(1.0 - f, f, float2(offset));
        int2 texel = min(corner + offset, int2(near.size) - 1);
        uint there = uint(texel.y) * near.size.x + uint(texel.x);
        NearRay ray = near_ray(push.found, there);
        float other_z = ray.ahead;
        if (!(other_z > 0.0)) {
            continue;
        }
        float3 normal = ray.normal;
        float3 q = mul(near.world_from_ahead, float4(position(near, float2(texel), other_z), 1.0)).xyz;
        float off = dot(normal, p - q) / width;
        // Where all four lie on other planes, the nearest one's light stands in.
        float weight = (along.x * along.y + 1.0e-3)
            * max(exp(-off * off), 1.0e-4 / (1.0 + off * off));
        weight *= leans ? max(dot(normal, leaned), 0.05) : 1.0;
        Held held = unpacked_held(push.from, there);
        float lean = leans ? tilted(held, normal, leaned) : 1.0;
        float3 facing = leans ? leaned : normal;
        sum += weight * held.light * lean;
        shape += weight * float2(lobed(held, normal, reflect(along_view, facing)), held.open);
        weights += weight;
    }
    storage[near.target][to] = weights > 0.0
        ? float4(min(sum / weights, BRIGHTEST),
                 gathered_alpha(shape.x / weights, shape.y / weights,
                                noise_at(pixel, near.noise + 11u).y))
        : float4(0.0, 0.0, 0.0, gathered_alpha(1.0, 1.0, 0.0));
}
