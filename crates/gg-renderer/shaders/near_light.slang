// The light that reaches each point the view shows from all around, but for the lights': the mean of
// the rays near_rays.slang traces, one a pixel a frame, over frames and neighbors.
//
// Passes, a pixel a thread:
// - `points_main`: where each pixel's point is and how its plane lies, by the view's depth, for its
//   ray, which near_rays.slang traces next.
// - `accumulate_main`: each pixel's rays averaged over frames, by a history that's found where the
//   point showed and dropped where another did, as ao.slang's. A point that comes into view starts
//   from the probes' light, which counts as `PRIOR` rays.
// - `blur_main`: that mean over neighbors on the same plane, farther each time, and less where many
//   frames averaged it already (Dammertz et al., "Edge-Avoiding À-Trous Wavelet Transform for fast
//   Global Illumination Filtering", 2010). The history keeps what no blur touched, so a contact's
//   shadow stays sharp once a view holds still.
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
    // The most frames a pixel holds.
    float most;
    // Not 0 where the probes hold the light as it is, so that a new point may start from it.
    uint starts;
    // The frame's data, whose probes a new point starts from.
    Frame* frame;
};

struct NearPush {
    Near* near;
    // The frame's rays, `NEAR_RAY` words each.
    uint* found;
    // What a pass reads and writes, as `Held` packs it.
    uint4* from;
    uint4* to;
    // How far apart a blur's neighbors are, in pixels.
    uint apart;
    uint unused;
};
[[vk::push_constant]] ConstantBuffer<NearPush> push;

static const uint GROUP = 8;
// How far, relative, a history's depth may be from its point's, as ao.slang's `DEPTH_SLACK`.
static const float DEPTH_SLACK = 0.02;
// The rays the probes' light counts as.
static const float PRIOR = 4.0;
// The frames past which a blur weighs neighbors less: where a pixel's rays all go past what's near,
// so its light changes slowly over the surface, and where none does.
static const float BLURRED_UNTIL = 256.0;
static const float BLURRED_NEAR = 64.0;

// A pixel's mean: `light` over π, exposed; `way`; the share of its rays that went past what's near,
// `open`; and the frames it holds.
struct Held {
    float3 light;
    float3 way;
    float open;
    float frames;
};

uint4 packed_held(Held held) {
    return uint4(halves(held.light.r, held.light.g), halves(held.light.b, held.open),
                 halves(held.way.x, held.way.y), halves(held.way.z, held.frames));
}

Held unpacked_held(uint4 packed) {
    float2 b = from_halves(packed.y);
    float2 d = from_halves(packed.w);
    Held held;
    held.light = float3(from_halves(packed.x), b.x);
    held.open = b.y;
    held.way = float3(from_halves(packed.z), d.x);
    held.frames = d.y;
    return held;
}

float luminance_of(float3 color) {
    return dot(color, float3(0.2126, 0.7152, 0.0722));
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

void take(Near near, int2 texel, float weight, float depth, float slack, inout float4 light,
          inout float4 way, inout float weights) {
    if (any(texel < 0) || any(texel >= int2(near.size)) || !(weight > 0.0)) {
        return;
    }
    float4 kept = textures[near.previous.x].Load(int3(texel, 0));
    if (abs(kept.a - depth) <= slack) {
        light += weight * kept;
        way += weight * textures[near.previous.y].Load(int3(texel, 0));
        weights += weight;
    }
}

// The view-space point the view shows at `pixel`, clamped, and 0 ahead where nothing opaque is.
float3 near_point(Near near, int2 pixel) {
    int2 at = clamp(pixel, int2(0), int2(near.view) - 1);
    float depth = max(depths[near.depths.x].Load(int3(at, 0)),
                      depths[near.depths.y].Load(int3(at, 0)));
    if (!(depth > 0.0)) {
        return float3(0.0);
    }
    float z = min(near.depth_mul / (near.depth_add + depth), FARTHEST);
    float2 uv = (float2(at) + 0.5) / float2(near.view);
    return float3((near.view_mul * uv + near.view_add) * z, z);
}

// The way along the surface from `center`, toward whichever of its neighbors is nearer in depth.
float3 near_along(float3 center, float3 before, float3 after) {
    bool ahead = after.z > 0.0
        && (!(before.z > 0.0) || abs(after.z - center.z) < abs(center.z - before.z));
    return ahead ? after - center : center - before;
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
        float3 across = near_along(center, near_point(near, at - int2(1, 0)),
                                   near_point(near, at + int2(1, 0)));
        float3 down = near_along(center, near_point(near, at - int2(0, 1)),
                                 near_point(near, at + int2(0, 1)));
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
        push.to[index] = uint4(0u);
        storage[near.kept.x][to] = float4(0.0);
        storage[near.kept.y][to] = float4(0.0);
        return;
    }
    Held held;
    held.light = ray.light;
    held.way = ray.way * luminance_of(held.light);
    held.open = smoothstep(0.3 * near.radius, near.radius, ray.went);
    // A pixel whose ray waits for another frame goes on with what it held.
    bool traced = ray.went > 0.0;
    held.frames = traced ? 1.0 : 0.0;
    bool found = false;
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
            float4 light = float4(0.0);
            float4 way = float4(0.0);
            float weights = 0.0;
            float depth = min(clip.w, BRIGHTEST);
            take(near, corner, g.x * g.y, depth, slack, light, way, weights);
            take(near, corner + int2(1, 0), f.x * g.y, depth, slack, light, way, weights);
            take(near, corner + int2(0, 1), g.x * f.y, depth, slack, light, way, weights);
            take(near, corner + int2(1, 1), f.x * f.y, depth, slack, light, way, weights);
            if (weights > 0.01) {
                found = true;
                light /= weights;
                way /= weights;
                // Its frames are whole, and its opening what's past them, halved.
                float frames = floor(way.a);
                float open = saturate((way.a - frames) * 2.0);
                float share = traced ? 1.0 / (min(frames, near.most - 1.0) + 1.0) : 0.0;
                held.light = lerp(light.rgb * near.scale, held.light, share);
                held.way = lerp(way.rgb * near.scale, held.way, share);
                held.open = lerp(open, held.open, share);
                held.frames = min(frames + (traced ? 1.0 : 0.0), near.most);
            }
        }
    }
    if (!found && near.starts != 0u) {
        Held prior = probed(near, world, ray.normal);
        float share = traced ? 1.0 / (PRIOR + 1.0) : 0.0;
        held.light = lerp(prior.light, held.light, share);
        held.way = lerp(prior.way, held.way, share);
        held.open = lerp(prior.open, held.open, share);
        held.frames = PRIOR + (traced ? 1.0 : 0.0);
    }
    push.to[index] = packed_held(held);
    float u = noise_at(pixel, near.noise + 31u).x;
    storage[near.kept.x][to] = dithered(float4(held.light, min(z, BRIGHTEST)), u);
    storage[near.kept.y][to] =
        dithered(float4(held.way, held.frames + 0.499 * saturate(held.open)), u);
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
    Held held = unpacked_held(push.from[index]);
    if (!(z > 0.0)) {
        push.to[index] = push.from[index];
        return;
    }
    float3 normal = ray.normal;
    float3 at = mul(near.world_from_ahead, float4(position(near, float2(pixel), z), 1.0)).xyz;
    // A gathered pixel's width there.
    float width = z * abs(near.view_mul.y) * float(near.step) / float(near.view.y);
    float reach = 1.0 / (width * (0.5 + float(push.apart)));
    float past = held.frames / lerp(BLURRED_NEAR, BLURRED_UNTIL, smoothstep(0.5, 1.0, held.open));
    float every = 1.0 / (1.0 + past * past);
    // Without a ray yet, it's its neighbors'.
    float weights = held.frames > 0.0 ? 1.0 : 1.0e-4;
    Held sum = held;
    sum.light *= weights;
    sum.way *= weights;
    sum.open *= weights;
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
            float weight = (x == 0 || y == 0 ? 0.5 : 0.25) * alike * alike * exp(-off * off)
                * every;
            Held neighbor = unpacked_held(push.from[there]);
            // One that averaged more frames says more.
            weight *= neighbor.frames > 0.0
                ? clamp(neighbor.frames / max(held.frames, 1.0), 0.1, 4.0) : 0.0;
            sum.light += weight * neighbor.light;
            sum.way += weight * neighbor.way;
            sum.open += weight * neighbor.open;
            weights += weight;
        }
    }
    sum.light /= weights;
    sum.way /= weights;
    sum.open /= weights;
    // What neighbors gave it, farther ones may take.
    sum.frames = held.frames > 0.0 ? held.frames : (weights > 1.0e-3 ? 0.5 : 0.0);
    push.to[index] = packed_held(sum);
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
    float width = z * abs(near.view_mul.y) * float(near.step) / float(near.view.y);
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
        Held held = unpacked_held(push.from[there]);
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
