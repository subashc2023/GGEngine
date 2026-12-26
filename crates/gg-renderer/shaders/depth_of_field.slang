// Depth of field, as through a thin lens: each point spread over its circle of confusion, gathered
// at reduced size into a near field and a far one, composited by their circles. Call of Duty:
// Advanced Warfare's (Jimenez, "Next Generation Post Processing in Call of Duty: Advanced Warfare",
// 2014). A circle's radius in pixels is `add + mul * depth` of reversed depth, signed: more than 0
// past the focus, less before it, as src/depth_of_field.rs says, kept within the largest. A
// tilt-shift's adds `per_row` for each row past its band instead, so its rows blur as though past
// the focus: what's blurrier never spreads over what's sharper.
//
// Seven passes (six without temporal CoC resolution):
// - `coc_resolve_main`: under TAA for a lens blur, resolves signed circles of confusion over
//   frames at the view's size into an `r32f` history, reprojected by depth and motion and rejected
//   on disocclusion, so in-focus edges over blur don't shimmer across Halton offsets.
// - `downsample_main`: `scale` by `scale` pixels to a reduced texel, their mean and the nearest's
//   circle, so what's thin and near isn't lost and the largest circle stays within 12 texels.
// - `prefilter_main`: past the gather rings' reach, prefilters each reduced texel with 8 bilinear
//   taps at half its ring step, keeping fields and sharper silhouettes apart so large discs fill
//   evenly without rings or halos.
// - `tiles_main`: each tile's largest circle before the focus.
// - `dilate_main`: each tile's largest of those reaching it, as what's near spreads over what's in
//   focus.
// - `gather_main`: each texel's fields from bilinear taps on a disk of rings as wide as the largest
//   circle that can reach it. Near: what's near scattered toward it, weighed by 1 over its circle's
//   area and by how much of the texel it covers. Far: what's at or past the focus, using the least
//   circle across each tap's bilinear footprint capped to the texel's own, so what's sharper or
//   behind doesn't halo or spread over what's nearer.
// - `composite_main`: each pixel lerped toward the far field by its circle, from `scale / 2` to
//   `scale` pixels, the near field laid over it by its coverage.
//
// `CocResolve` and `Push` match `CocResolve` and `DepthOfFieldPush` in src/depth_of_field.rs field
// for field.

#include "common.slang"

[[vk::binding(0, 0)]] Texture2D textures[];
[[vk::binding(1, 0)]] SamplerState samplers[];
[[vk::binding(2, 0)]] [format("r32f")] RWTexture2DArray<float> scalars[];
[[vk::binding(2, 0)]] [format("rgba16f")] RWTexture2DArray<float4> storage[];

// Texels across and down a workgroup: `GROUP` in src/depth_of_field.rs.
static const uint GROUP = 8;
// Reduced texels a tile spans each way, a workgroup of the tiles' pass: `TILE` in
// src/depth_of_field.rs.
static const uint TILE = 8;

// The most texels apart a gather's rings are, with as many rings as that takes, up to the most.
static const float SPACING = 1.25;
static const uint MOST_RINGS = 5;

// Gaussian weight falloff for scaled CoC samples in shown pixels, matching `taa.slang`'s `FALLOFF`.
static const float COC_FALLOFF = 4.0;

struct CocResolve {
    // From this frame's clip space, offset, to the world, homogeneous.
    float4x4 world_from_clip;
    // From the world to the frame before's clip space, without its offset.
    float4x4 previous_clip_from_world;
    // The view's size, in pixels, and what the frame drew at.
    uint2 size;
    uint2 drawn_size;
    // This frame's and the previous frame's offsets, in drawn normalized coordinates.
    float2 jitter;
    float2 prev_jitter;
    // Bindless textures: drawn depth, world motion, previous drawn depth (0 if none), and previous
    // resolved CoC history (0 if none).
    uint depth;
    uint motion;
    uint prev_depth;
    uint history;
    // Bindless `r32f` storage image written by this frame.
    uint target;
    // Frames in a row the CoC history holds (0 for none), and Halton cycle length (8, 16, or 32).
    uint held;
    uint offsets;
    // Thin-lens circle parameters: `clamp(add + mul * depth, -largest, largest)`.
    float add;
    float mul;
    float largest;
    // The size that the frame before drew at.
    uint2 previous_drawn_size;
};

struct Push {
    // The view's size; its depth's, which may be less; the reduced size (view / scale, rounded
    // up), and its tiles each way.
    uint2 size;
    uint2 depth_size;
    uint2 reduced_size;
    uint2 tiles;
    // The view's colors, which the downsample reads and the composite writes, and its depth.
    uint colors;
    uint depth;
    // Bindless textures: the reduced view, its prefiltered colors, its tiles' circles, and those
    // dilated.
    uint reduced;
    uint prefiltered;
    uint tiled;
    // Written by the gather, sampled by the composite.
    uint far;
    uint near;
    // What the downsample, prefilter, tiles and dilation write: a bindless storage image.
    uint target;
    // A circle's radius in pixels is `add + mul * depth`, within `largest`.
    float add;
    float mul;
    float largest;
    // Tiles a dilation reaches each way, and pixels a reduced texel spans each way.
    uint reach;
    uint scale;
    // A tilt-shift's band: its middle row, half its rows, and the radius per row past it.
    float row;
    float rows;
    float per_row;
    // Bindless `r32f` texture of temporally resolved circles at `size` (0 if computed from depth).
    uint coc;
    uint unused_coc;
    // Parameters for `coc_resolve_main` (0 in other passes).
    CocResolve* resolve;
};
[[vk::push_constant]] ConstantBuffer<Push> push;

// The depth under the center of the view's pixel `at`.
float depth_at(int2 at) {
    float2 under = (float2(at) + 0.5) * float2(push.depth_size) / float2(push.size);
    return textures[push.depth].Load(int3(min(int2(under), int2(push.depth_size) - 1), 0)).r;
}

// The signed circle of confusion's radius at reversed `depth`, in pixels, of the pixel `y` rows
// down to its center.
float circle(float depth, float y) {
    float past = max(abs(y - push.row) - push.rows, 0.0);
    return clamp(push.add + push.mul * depth + push.per_row * past, -push.largest, push.largest);
}

// The signed circle of confusion at view pixel `at`: pre-resolved when TAA temporal CoC ran, else
// from drawn depth (or tilt-shift row).
float coc_at(int2 at) {
    if (push.coc != 0) {
        return textures[push.coc].Load(int3(at, 0)).r;
    }
    return circle(depth_at(at), float(at.y) + 0.5);
}

// Resolves thin-lens circles of confusion temporally at the view's size, a pixel a thread.
[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void coc_resolve_main(uint3 thread: SV_DispatchThreadID) {
    CocResolve u = loadAligned<8>(push.resolve);
    if (any(thread.xy >= u.size)) {
        return;
    }
    int2 at = int2(thread.xy);
    bool scaled = any(u.drawn_size != u.size);
    int2 last = int2(u.drawn_size) - 1;
    float2 size = float2(u.size);
    float2 drawn_size = float2(u.drawn_size);
    float2 per_drawn = size / drawn_size;
    float2 q = (float2(at) + 0.5) * drawn_size / size;
    int2 under = min(int2(q), last);
    float2 drawn_off = -u.jitter * drawn_size * 0.5;

    Texture2D depths = textures[u.depth];
    float c_min = u.largest;
    float c_max = -u.largest;
    float c_center = 0.0;
    float c_sum = 0.0;
    float w_sum = 0.0;
    float d_c = 0.0;
    float d_l = 0.0;
    float d_r = 0.0;
    float d_u = 0.0;
    float d_d = 0.0;
    float nearest = -1.0;
    int2 near = under;
    [ForceUnroll]
    for (int y = -1; y <= 1; y++) {
        [ForceUnroll]
        for (int x = -1; x <= 1; x++) {
            int2 i = under + int2(x, y);
            int2 p = clamp(i, int2(0, 0), last);
            float d = depths.Load(int3(p, 0)).r;
            float c = clamp(u.add + u.mul * d, -u.largest, u.largest);
            c_min = min(c_min, c);
            c_max = max(c_max, c);
            if (x == 0 && y == 0) {
                c_center = c;
                d_c = d;
            }
            if (x == -1 && y == 0) {
                d_l = d;
            }
            if (x == 1 && y == 0) {
                d_r = d;
            }
            if (x == 0 && y == -1) {
                d_u = d;
            }
            if (x == 0 && y == 1) {
                d_d = d;
            }
            if (d > nearest) {
                nearest = d;
                near = p;
            }
            if (scaled) {
                float2 off = (float2(i) + 0.5 + drawn_off - q) * per_drawn;
                float w = exp(-COC_FALLOFF * dot(off, off));
                c_sum += c * w;
                w_sum += w;
            }
        }
    }

    // Native scale point-samples so sharp interior pixels never take neighbor blur; upscaling
    // weighs drawn samples by distance from the shown pixel's center unless the neighborhood
    // straddles a near-over-far silhouette (where opposite-sign CoCs would cancel through zero).
    bool crosses_focus = c_min < -0.5 && c_max > 0.5;
    float c_current = (scaled && !crosses_focus)
        ? (w_sum > 0.0 ? c_sum / w_sum : c_center)
        : c_center;
    float confidence = scaled ? min(w_sum, 1.0) : 1.0;
    float resolved = c_current;

    if (u.held != 0u && u.history != 0u) {
        float2 seen = (float2(near) + 0.5) / drawn_size * 2.0 - 1.0;
        float4 world = mul(u.world_from_clip, float4(seen, nearest, 1.0));
        float3 moved = textures[u.motion].Load(int3(near, 0)).xyz;
        float4 before = mul(u.previous_clip_from_world,
                            float4(world.xyz - moved * world.w, world.w));
        if (before.w > 0.0) {
            float2 motion = (seen - u.jitter) - before.xy / before.w;
            float2 uv = (float2(at) + 0.5) / size - motion * 0.5;
            if (all(uv >= 0.0) && all(uv <= 1.0)) {
                bool disoccluded = false;
                if (u.prev_depth != 0u) {
                    Texture2D prev_depths = textures[u.prev_depth];
                    float expected_z = before.z / before.w;
                    float2 prev_size = float2(u.previous_drawn_size);
                    int2 prev_last = int2(u.previous_drawn_size) - 1;
                    float2 prev_q = uv * prev_size + u.prev_jitter * prev_size * 0.5;
                    int2 p0 = int2(floor(prev_q - 0.5));
                    float d00 = prev_depths.Load(int3(clamp(p0, int2(0, 0), prev_last), 0)).r;
                    float d10 = prev_depths.Load(int3(clamp(p0 + int2(1, 0), int2(0, 0), prev_last), 0)).r;
                    float d01 = prev_depths.Load(int3(clamp(p0 + int2(0, 1), int2(0, 0), prev_last), 0)).r;
                    float d11 = prev_depths.Load(int3(clamp(p0 + int2(1, 1), int2(0, 0), prev_last), 0)).r;
                    float d_min = min(min(d00, d10), min(d01, d11));
                    float dz_x = min(abs(d_r - d_c), abs(d_c - d_l));
                    float dz_y = min(abs(d_d - d_c), abs(d_c - d_u));
                    float tol = max(0.05 * expected_z, 1.0e-3) + 2.0 * (dz_x + dz_y);
                    disoccluded = d_min > expected_z + tol;
                }
                if (!disoccluded) {
                    // Manual 4-tap bilinear load because Vulkan 1.4 core doesn't require linear
                    // filtering on R32_SFLOAT.
                    Texture2D history = textures[u.history];
                    int2 hist_last = int2(u.size) - 1;
                    float2 pos = uv * size - 0.5;
                    int2 h0 = int2(floor(pos));
                    float2 f = pos - float2(h0);
                    float h00 = history.Load(int3(clamp(h0, int2(0, 0), hist_last), 0)).r;
                    float h10 = history.Load(int3(clamp(h0 + int2(1, 0), int2(0, 0), hist_last), 0)).r;
                    float h01 = history.Load(int3(clamp(h0 + int2(0, 1), int2(0, 0), hist_last), 0)).r;
                    float h11 = history.Load(int3(clamp(h0 + int2(1, 1), int2(0, 0), hist_last), 0)).r;
                    float h_min = min(min(h00, h10), min(h01, h11));
                    float h_max = max(max(h00, h10), max(h01, h11));
                    // Never interpolate opposite-sign near/far circles across zero into a fake
                    // in-focus band along a near-over-far silhouette.
                    float c_hist = (h_min < -0.5 && h_max > 0.5)
                        ? history.Load(int3(clamp(int2(round(pos)), int2(0, 0), hist_last), 0)).r
                        : lerp(lerp(h00, h10, f.x), lerp(h01, h11, f.x), f.y);
                    bool opposite_blur =
                        c_hist * c_current < 0.0 && abs(c_hist) > 0.5 && abs(c_current) > 0.5;
                    if (!isnan(c_hist) && !opposite_blur) {
                        c_hist = clamp(c_hist, c_min, c_max);
                        float pixels = length(motion * size * 0.5);
                        bool still = pixels <= 0.01;
                        float base = u.held < u.offsets
                            ? 1.0 / float(u.held + 1u)
                            : (still ? 0.02 : lerp(0.10, 0.25, saturate(pixels / 8.0)));
                        float share = scaled
                            ? (base * confidence) / max(1.0 - base + base * confidence, 1.0e-6)
                            : base;
                        resolved = lerp(c_hist, c_current, share);
                    }
                }
            }
        }
    }
    scalars[u.target][uint3(thread.xy, 0)] = resolved;
}

// Rings of 8k taps needed to cover `radius` reduced texels at most `SPACING` apart, up to
// `MOST_RINGS`.
uint ring_count(float radius) {
    return clamp(uint(ceil(radius / SPACING)), 1u, MOST_RINGS);
}

// Gather radius in reduced texels for a far circle `own`: includes the soft texel past small
// circles, tapering to `own` by the rings' reach so large prefiltered discs keep their true radius.
float gather_radius(float own) {
    return own + saturate(1.0 - own / (float(MOST_RINGS) * SPACING));
}

// Averages `scale` by `scale` pixels into a reduced texel, past the edge where the view isn't a
// multiple of `scale`; circles in reduced texels.
[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void downsample_main(uint3 thread: SV_DispatchThreadID) {
    if (any(thread.xy >= push.reduced_size)) {
        return;
    }
    int s = int(push.scale);
    float inv = 1.0 / float(s);
    int2 last = int2(push.size) - 1;
    int2 origin = int2(thread.xy) * s;
    float3 sum = float3(0.0);
    float nearest = push.largest;
    for (int y = 0; y < s; y++) {
        for (int x = 0; x < s; x++) {
            int3 at = int3(min(origin + int2(x, y), last), 0);
            sum += finite(textures[push.colors].Load(at).rgb);
            nearest = min(nearest, coc_at(at.xy));
        }
    }
    storage[push.target][uint3(thread.xy, 0)] = float4(sum * inv * inv, nearest * inv);
}

// Past the gather rings' reach, prefilters each reduced texel with 8 bilinear taps at half its ring
// step, keeping fields and sharper silhouettes apart so large discs fill without rings or halos.
// The circle stays the texel's own.
[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void prefilter_main(uint3 thread: SV_DispatchThreadID) {
    if (any(thread.xy >= push.reduced_size)) {
        return;
    }
    int2 at = int2(thread.xy);
    uint3 to = uint3(thread.xy, 0);
    Texture2D reduced = textures[push.reduced];
    float4 center = reduced.Load(int3(at, 0));
    float own = abs(center.a);
    if (own <= float(MOST_RINGS) * SPACING) {
        storage[push.target][to] = center;
        return;
    }
    uint rings = ring_count(own);
    float step = own / (float(rings) + 0.5);
    float rho = step * 0.5;
    bool center_near = center.a < 0.0;
    float2 reduced_size = float2(push.reduced_size);
    float2 center_texel = float2(at) + 0.5;
    SamplerState filter = samplers[LINEAR_CLAMP];
    float3 sum = center.rgb;
    float weight = 1.0;
    [ForceUnroll]
    for (uint i = 0; i < 8; i++) {
        float angle = float(i) * (TAU / 8.0);
        float2 offset = float2(cos(angle), sin(angle)) * rho;
        float2 uv = (center_texel + offset) / reduced_size;
        float4 a4 = reduced.GatherAlpha(filter, uv);
        bool same = center_near ? all(a4 < 0.0) : all(a4 >= 0.0);
        if (same) {
            float tap_own = center_near
                ? -max(max(a4.x, a4.y), max(a4.z, a4.w))
                : min(min(a4.x, a4.y), min(a4.z, a4.w));
            float w = saturate(min(tap_own, own) - rho + 0.5);
            if (w > 0.0) {
                sum += reduced.SampleLevel(filter, uv, 0.0).rgb * w;
                weight += w;
            }
        }
    }
    storage[push.target][to] = float4(sum / weight, center.a);
}

// A tile's largest circle before the focus, as a float's bits, which order as unsigned integers do
// for floats of no sign.
groupshared uint nearest_bits;

// A reduced texel a thread.
[shader("compute")]
[numthreads(TILE, TILE, 1)]
void tiles_main(uint3 thread: SV_DispatchThreadID, uint3 group: SV_GroupID, uint index: SV_GroupIndex) {
    if (index == 0) {
        nearest_bits = 0;
    }
    GroupMemoryBarrierWithGroupSync();
    if (all(thread.xy < push.reduced_size)) {
        float c = textures[push.reduced].Load(int3(thread.xy, 0)).a;
        // So -0 counts as 0, whose bits are the least.
        InterlockedMax(nearest_bits, asuint(c < 0.0 ? -c : 0.0));
    }
    GroupMemoryBarrierWithGroupSync();
    if (index == 0) {
        storage[push.target][uint3(group.xy, 0)] = float4(asfloat(nearest_bits), 0.0, 0.0, 1.0);
    }
}

// Reaching it: within `reach` tiles, and past the tiles between.
[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void dilate_main(uint3 thread: SV_DispatchThreadID) {
    if (any(thread.xy >= push.tiles)) {
        return;
    }
    int reach = int(push.reach);
    int2 last = int2(push.tiles) - 1;
    float most = 0.0;
    for (int y = -reach; y <= reach; y++) {
        for (int x = -reach; x <= reach; x++) {
            int2 at = int2(thread.xy) + int2(x, y);
            if (any(at < 0) || any(at > last)) {
                continue;
            }
            float c = textures[push.tiled].Load(int3(at, 0)).r;
            float between = float(max(max(abs(x), abs(y)) - 1, 0) * int(TILE));
            if (c > between) {
                most = max(most, c);
            }
        }
    }
    storage[push.target][uint3(thread.xy, 0)] = float4(most, 0.0, 0.0, 1.0);
}

// Each field's weighed light and weight, and likewise what isn't near, which shows through the
// near field where the gathering texel is near.
struct Gathered {
    float3 far;
    float far_weight;
    float3 near;
    float near_weight;
    float3 behind;
    float behind_weight;
};

// How much of the near field a circle `c` in reduced texels is: from half a texel before the focus
// to one, matching the far-field composite ramp so moderate-CoC near silhouettes never leak full-res
// edges through partial near coverage while in-focus surfaces stay sharp.
float nearness(float c) {
    return saturate(-c * 2.0 - 1.0);
}

// Adds a ring sample `r` reduced texels away; `own` is the gathering texel's circle past the
// focus. `min_c` is the least signed circle across the tap's bilinear footprint, so bilinear taps
// across a silhouette never pull a sharper or nearer foreground into the far field; `near_tap`
// point-samples when the footprint straddles a near silhouette so opposite-sign or mixed circles
// cannot fabricate tiny negative `near_c` weights or leak foreground into `behind`.
void gather(inout Gathered gathered, float4 far_tap, float4 near_tap, float min_c, float r,
            float own) {
    float far_near = nearness(min_c);
    // Past the focus, no larger than the texel's own, which hides what's behind it.
    float far_c = min(max(min_c, 0.0), own);
    float far = (1.0 - far_near) * saturate(far_c - r + 1.0) / max(far_c * far_c, 1.0);
    float near = nearness(near_tap.a);
    float near_c = max(-near_tap.a, 0.0);
    float nearer = near * saturate(near_c - r + 1.0) / max(near_c * near_c, 1.0);
    gathered.far += far_tap.rgb * far;
    gathered.far_weight += far;
    gathered.near += near_tap.rgb * nearer;
    gathered.near_weight += nearer;
    gathered.behind += near_tap.rgb * (1.0 - near);
    gathered.behind_weight += 1.0 - near;
}

// Each ring is a band of the disk as wide, 8 texels per ring out, so each texel stands for an equal
// share, `π radius² / count`; odd rings turn half a texel. The near field is premultiplied by its
// coverage: its texels' shares of the disk over their circles' areas, summed. Where this texel is
// near, its far field is the mean of what's round it that isn't: what its blurred edge shows.
[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void gather_main(uint3 thread: SV_DispatchThreadID) {
    if (any(thread.xy >= push.reduced_size)) {
        return;
    }
    int2 at = int2(thread.xy);
    int2 last = int2(push.reduced_size) - 1;
    Texture2D prefiltered = textures[push.prefiltered];
    float4 center = prefiltered.Load(int3(at, 0));
    float own = max(center.a, 0.0);
    float reaching = textures[push.tiled].Load(int3(at / int(TILE), 0)).r;
    uint3 to = uint3(thread.xy, 0);
    if (max(own, reaching) < 0.5) {
        storage[push.far][to] = float4(center.rgb, 1.0);
        storage[push.near][to] = float4(0.0);
        return;
    }
    // Its own circle plus its tapered soft texel, so small blurs match however far what's near
    // reaches and large prefiltered discs keep their radius; and at least the near reach.
    float radius = max(gather_radius(own), reaching);
    uint rings = ring_count(radius);
    float step = radius / (float(rings) + 0.5);
    float2 reduced_size = float2(push.reduced_size);
    float2 center_texel = float2(at) + 0.5;
    SamplerState filter = samplers[LINEAR_CLAMP];
    Gathered gathered = { float3(0.0), 0.0, float3(0.0), 0.0, float3(0.0), 0.0 };
    gather(gathered, center, center, center.a, 0.0, own);
    for (uint ring = 1; ring <= rings; ring++) {
        uint count = 8 * ring;
        float turned = (ring & 1) != 0 ? 0.5 : 0.0;
        for (uint i = 0; i < count; i++) {
            float angle = (float(i) + turned) * TAU / float(count);
            float2 offset = float2(cos(angle), sin(angle)) * (step * float(ring));
            float2 uv = (center_texel + offset) / reduced_size;
            float4 a4 = prefiltered.GatherAlpha(filter, uv);
            float min_c = min(min(a4.x, a4.y), min(a4.z, a4.w));
            float max_c = max(max(a4.x, a4.y), max(a4.z, a4.w));
            float4 tap = prefiltered.SampleLevel(filter, uv, 0.0);
            float4 near_tap = (min_c < -0.5 && max_c > -0.5)
                ? prefiltered.Load(int3(clamp(int2(floor(center_texel + offset)), int2(0), last), 0))
                : tap;
            gather(gathered, tap, near_tap, min_c, length(offset), own);
        }
    }
    float3 far = gathered.far_weight > 0.0 ? gathered.far / gathered.far_weight : center.rgb;
    if (gathered.behind_weight > 0.0) {
        far = lerp(far, gathered.behind / gathered.behind_weight, nearness(center.a));
    }
    float count = float(1 + 4 * rings * (rings + 1));
    float coverage = saturate(gathered.near_weight * radius * radius / count);
    float3 near = gathered.near_weight > 0.0 ? gathered.near / gathered.near_weight : float3(0.0);
    storage[push.far][to] = float4(far, 1.0);
    storage[push.near][to] = float4(near * coverage, coverage);
}

// In place, alpha kept; before the focus, toward the far field by its nearness.
[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void composite_main(uint3 thread: SV_DispatchThreadID) {
    if (any(thread.xy >= push.size)) {
        return;
    }
    uint3 to = uint3(thread.xy, 0);
    float4 sharp = storage[push.colors][to];
    float c = coc_at(int2(thread.xy));
    float inv = 1.0 / float(push.scale);
    // The pixel's center in reduced texels, each texel `scale` pixels from the top left, past the
    // edge where the view isn't a multiple of `scale`.
    float2 uv = (float2(thread.xy) + 0.5) * inv / float2(push.reduced_size);
    SamplerState filter = samplers[LINEAR_CLAMP];
    float3 far = textures[push.far].SampleLevel(filter, uv, 0.0).rgb;
    float4 near = textures[push.near].SampleLevel(filter, uv, 0.0);
    float3 light = lerp(
        finite(sharp.rgb),
        far,
        max(saturate(c * inv * 2.0 - 1.0), nearness(c * inv))
    );
    light = light * (1.0 - near.a) + near.rgb;
    storage[push.colors][to] = float4(light, sharp.a);
}
