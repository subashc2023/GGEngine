// Temporal antialiasing's resolve, a pixel a thread. Each frame draws the view at another
// sub-pixel offset and blends it with the history, so each pixel averages what's drawn across it.
//
// A view drawn below its size resolves at its size (`scaled`): each shown pixel gathers the drawn
// pixels' samples that land near it over the offsets.
// - The 3 by 3 drawn pixels round the drawn pixel under the shown pixel's center give the clip box,
//   the nearest depth, the coverage and alpha.
// - This frame's color weighs each sample by its distance from the shown pixel's center in shown
//   pixels (`FALLOFF`). The weights' sum, up to 1, is the frame's confidence: how near a sample
//   landed. The frame weighs its usual share times its confidence against the history's rest.
// - Without a history, this frame's color weighs by distance in drawn pixels instead, so a cut
//   isn't blocky.
// - A pixel that repeats settles on the offsets' mean weighed by each offset's confidence, and the
//   flicker test's pull is scaled by this frame's, so far samples read as neither.
// At the view's size, none of this runs: the resolve takes the arithmetic and loads it takes
// without scaling.
//
// - History: reprojected by depth and motion, without the frame before's offset, at the nearest of
//   the 3 by 3 pixels, so a moving edge takes its own motion (Karis, "High Quality Temporal
//   Supersampling", 2014); sampled by Catmull-Rom in five bilinear taps (Jimenez, "Filmic SMAA",
//   2016).
// - Clipped toward the middle of a YCoCg box of the 3 by 3 pixels, their mean give or take their
//   deviation (Salvi, "An Excursion in Temporal Supersampling", 2016), within their least and
//   most: no ghosts, and no dark fringe from the filter's undershoot.
// - Colors are weighed by 1 / (1 + luminance) as they're clipped and blended, so a lone bright
//   pixel doesn't flicker.
// - This frame's color: the 3 by 3 pixels, weighed by distance from the pixel's center at this
//   offset.
// - A still pixel takes less of this frame (Karis), or it follows each offset and never settles.
// - A short history gives each frame an equal share, so the first frames average fast.
// - The history is scaled by the exposure's change.
// - What blends marks the motion's W by how much it covers (mesh.slang's `MarkedTargets`). The
//   history follows what's opaque behind it, which doesn't move with it. So a covered pixel takes
//   up to `CURRENT_COVERED` of this frame, isn't still, and isn't taken to flicker (FSR 2's
//   reactive mask).
// - No history, or the point off the frame before or behind its camera: this frame's color alone.
//
// Still views: the clip throws out what's thinner than a pixel, or masked near its cutoff, at each
// offset that misses it, so it flickers. So each pixel keeps the luminance each offset last drew,
// and whether it matched the cycle before. A still pixel all 8 offsets matched isn't clipped: its
// luminance settles on their mean, by a still pixel's share a frame (at once, hundreds of pixels
// jumped together). Any other change breaks the match for two cycles, so it leaves no trail. FSR 2
// skips the clip where luminance returns (`ffx_fsr2_accumulate.h`, `RectifyHistory`), Unreal's TSR
// where it flickers within a bound; this asks for the same luminance at the same offset.
//
// Moving views: what's thinner than a pixel shows as dashes running along it, each clipped the
// frame after. So each pixel also tries a luminance-only resolve, clamped to the 3 by 3 pixels,
// then `TRIED` of the way to this frame's. Where that clamp keeps taking back what the frames put
// in, the pixel flickers. Pushes that aren't flicker:
// - A change pushes the way the frames pull, or where they pulled nothing, and ends the evidence.
// - An edge isn't pushed: the pixels round it hold both its sides.
// - A still pixel an offset draws otherwise than a cycle before changed, whatever the clamp does.
//
// A flickering pixel keeps its history's luminance past the 3 by 3 pixels, on the side the clamp
// pushed from and as far as the frames drew, and takes less of each frame, so it shows their mean
// (as Unreal's TSR, `r.TSR.ShadingRejection.Flickering`). Chroma is clipped as usual. Costs:
// behind what crosses such pixels, they show untested for tens of frames; what's drawn and gone
// faster than every 20 frames, while it or the view moves, shows its mean. Nothing a pixel wide or
// more is taken to flicker.
//
// `Resolve` and `Push` match `Resolve` and `ResolvePush` in src/taa.rs, field for field.

#include "common.slang"

[[vk::binding(0, 0)]] Texture2D textures[];
[[vk::binding(1, 0)]] SamplerState samplers[];
[[vk::binding(2, 0)]] [format("rgba16f")] RWTexture2DArray<float4> storage[];

// Pixels across and down a workgroup: `GROUP` in src/taa.rs.
static const uint GROUP = 16;

// This frame's share once the history is that long. A still pixel: about the last 25 frames',
// three cycles of the offsets. One moved a pixel or more, whose history blurs between pixels: the
// last 10's.
static const float CURRENT_STILL = 0.04;
static const float CURRENT_MOVED = 0.1;
// This frame's share of the color of a pixel all 8 offsets repeat; its luminance settles by
// `CURRENT_STILL`. A quarter of the still share's ripple, settling over a few hundred frames.
static const float CURRENT_REPEATS = 0.01;
// This frame's least share of a pixel wholly covered by what blends: its history halves each
// frame. More keeps the offsets' shimmer.
static const float CURRENT_COVERED = 0.5;

// The falloff of a pixel's weight in this frame's color with its squared distance in pixels: a
// Gaussian of deviation 0.35, about a pixel box's.
static const float FALLOFF = 4.0;

// The neighborhood's deviations from its mean the history may stray, each way.
static const float SPREAD = 1.25;

// Offsets the view cycles through: `OFFSETS` in src/taa.rs.
static const uint OFFSETS = 8;

// Each offset in drawn pixels, -0.5 to 0.5 each way: `offset` in src/taa.rs, whose test reads these.
static const float2 OFFSET_TABLE[OFFSETS] = {
    float2(0.0, -0.16666667),
    float2(-0.25, 0.16666667),
    float2(0.25, -0.38888889),
    float2(-0.375, -0.05555556),
    float2(0.125, 0.27777778),
    float2(-0.125, -0.27777778),
    float2(0.375, 0.05555556),
    float2(-0.4375, 0.38888889),
};

// Added to a kept luminance: the least normal half float, so black isn't 0, which marks none kept.
static const float KEPT_BLACK = 1.0 / 16384.0;

// How near, relative, an offset's luminance must come to a cycle before's to match: two half-float
// steps, as a still view's offsets draw exactly as they did.
static const float SAME = 2.0 / 1024.0;

// The most a still pixel may move between frames, in pixels: a still view's reprojection rounding.
static const float STILL = 0.01;

// This frame's share of the flicker test's resolve: more than the real one's, so what a frame puts
// in is plain to measure as the next frame's clamp takes it back.
static const float TRIED = 0.25;

// The least push that tells anything, relative to the luminance pushed: smaller counts as neither
// flicker nor change.
static const float TOLD = 0.02;

// The evidence that a pixel flickers:
// - `EVIDENCE_GAIN`: what a push that takes back all the frames put in adds.
// - `EVIDENCE_FADES`: what's left a frame later, halving in 23 frames.
// - `EVIDENCE_MOST`: the most it comes to.
// - `FLICKERS_FROM`: where a pixel starts to flicker, past one push, so what passes once changes
//   nothing.
// - `FLICKERS_BY`: where it wholly is, three pushes close together.
//
// What's drawn and gone every 20 frames or more stays under that. Fading by 0.95 does every 10,
// but slats 2.5 pixels apart then flicker half as much as without the test at some pans, not a
// quarter. By 0.985, what blinks every 20 frames is taken to flicker.
static const float EVIDENCE_GAIN = 0.3;
static const float EVIDENCE_FADES = 0.97;
static const float EVIDENCE_MOST = 2.0;
static const float FLICKERS_FROM = 0.35;
static const float FLICKERS_BY = 0.75;

// The push the frames' colors don't explain, in swings, that ends the evidence; a smaller one cuts
// it in proportion.
static const float CHANGE = 1.5;

// What's left a frame later of the swing, the largest push that took back what the frames put in,
// halving in 23 frames; and of what they put in that no push took back yet, halving in 34. Where
// the pixels round a line mostly hold it, the push comes many frames after.
static const float SWING_FADES = 0.97;
static const float UNSETTLED_FADES = 0.98;

// This frame's share of a flickering pixel once the evidence reaches `SETTLED_BY`: about the last
// 33 frames', a third of a moving pixel's ripple. Before, its usual share brings the history to
// what the frames draw in a few frames. `EVIDENCE_MOST` is well past `SETTLED_BY`, so a lasting
// flicker keeps one share; one following the evidence, which rises on misses, would weigh hits
// more and darken it.
static const float CURRENT_FLICKERS = 0.03;
static const float SETTLED_BY = 1.2;

struct Resolve {
    // From this frame's clip space, offset, to the world, homogeneous.
    float4x4 world_from_clip;
    // From the world to the frame before's clip space, without its offset.
    float4x4 previous_clip_from_world;
    // This frame's offset, in the view's normalized coordinates.
    float2 jitter;
    // What the resolve writes, the view's size, in pixels.
    uint2 size;
    // Bindless textures: this frame's colors, depth and motion, and what the frame before resolved.
    uint colors;
    uint depth;
    uint motion;
    uint history;
    // Bindless storage images: what this frame resolves into, for the next, and the view's resolved
    // colors, if written apart.
    uint target;
    uint resolved;
    // Frames in a row the history holds, 0 for none; whether the resolved colors are written apart.
    uint held;
    uint writes_resolved;
    // What the history is multiplied by: this frame's exposure over the frame before's.
    float history_scale;
    // Bindless storage images, read and written in place: what each offset last drew of each pixel,
    // offsets 0 to 3 in the first, 4 to 7 in the second. Each is this frame's luminance as
    // `weighed` has it, plus `KEPT_BLACK`; negative where it differed from a cycle before; 0 where
    // none was kept.
    uint seen_first;
    uint seen_second;
    // Which offset this frame draws at, from 0.
    uint phase;
    // What the flicker test keeps of each pixel: the frame before's, a bindless texture sampled
    // bilinearly where the history is, and this frame's, a storage image.
    // - Red: its tried resolve's luminance, as `weighed` has it.
    // - Green: how far the frames' own colors moved it, which no clamp has taken back yet.
    // - Blue: the swing, the largest recent push that took such a move back, signed as the push.
    // - Alpha: the evidence.
    uint flicker;
    uint flickers;
    // What the frame drew, in pixels: `size`, or less for a view drawn below its size.
    uint2 drawn_size;
};

struct Push {
    Resolve* resolve;
};
[[vk::push_constant]] ConstantBuffer<Push> push;

// `color` weighed by 1 / (1 + luminance), in YCoCg, where the clip and blend work; `unweighed`
// undoes it.
float3 weighed(float3 color) {
    float3 c = max(color, 0.0) / (1.0 + luminance(max(color, 0.0)));
    float y = dot(c, float3(0.25, 0.5, 0.25));
    float co = dot(c, float3(0.5, 0.0, -0.5));
    float cg = dot(c, float3(-0.25, 0.5, -0.25));
    return float3(y, co, cg);
}

float3 unweighed(float3 ycocg) {
    float t = ycocg.x - ycocg.z;
    float3 c = max(float3(t + ycocg.y, ycocg.x + ycocg.z, t - ycocg.y), 0.0);
    return c / max(1.0 - luminance(c), 1.0 / BRIGHTEST);
}

// A gray's luminance as `weighed` has it, of light `scale` times as bright.
float relit(float weighed, float scale) {
    float light = max(weighed, 0.0) / max(1.0 - weighed, 1.0 / BRIGHTEST) * scale;
    return light / (1.0 + light);
}

// `history`, if outside the box from `least` to `most`, clipped toward its middle onto it.
float3 clipped(float3 history, float3 least, float3 most) {
    float3 middle = (least + most) * 0.5;
    float3 offset = history - middle;
    float3 units = abs(offset / max((most - least) * 0.5, 1.0e-6));
    float farthest = max(units.x, max(units.y, units.z));
    return farthest > 1.0 ? middle + offset / farthest : history;
}

// `history`, of `size` texels, at `uv`: a Catmull-Rom filter of the 4 by 4 texels round it, less
// the corners, in five bilinear samples.
float3 catmull_rom(Texture2D history, float2 uv, float2 size) {
    SamplerState filter = samplers[LINEAR_CLAMP];
    float2 position = uv * size;
    float2 center = floor(position - 0.5) + 0.5;
    float2 f = position - center;
    float2 f2 = f * f;
    float2 f3 = f2 * f;
    float2 w0 = f2 - 0.5 * (f3 + f);
    float2 w1 = 1.5 * f3 - 2.5 * f2 + 1.0;
    float2 w3 = 0.5 * (f3 - f2);
    float2 w2 = 1.0 - w0 - w1 - w3;
    float2 w12 = w1 + w2;
    float2 at0 = (center - 1.0) / size;
    float2 at12 = (center + w2 / w12) / size;
    float2 at3 = (center + 2.0) / size;
    float4 sum = float4(history.SampleLevel(filter, float2(at12.x, at0.y), 0.0).rgb, 1.0)
            * (w12.x * w0.y)
        + float4(history.SampleLevel(filter, float2(at0.x, at12.y), 0.0).rgb, 1.0) * (w0.x * w12.y)
        + float4(history.SampleLevel(filter, at12, 0.0).rgb, 1.0) * (w12.x * w12.y)
        + float4(history.SampleLevel(filter, float2(at3.x, at12.y), 0.0).rgb, 1.0) * (w3.x * w12.y)
        + float4(history.SampleLevel(filter, float2(at12.x, at3.y), 0.0).rgb, 1.0) * (w12.x * w3.y);
    return max(sum.rgb / sum.w, 0.0);
}

// A workgroup's pixels and a pixel round them: their colors as `weighed` has them, and depths. Each
// is loaded once for the workgroup, not by each of up to 9 pixels: on an M3, that took a sixth off
// the resolve, most of it the depths' loads. 16 by 16 pixels load a fifth fewer round them than 8
// by 8 did. Scaled, 16 by 16 shown pixels lie over at most 17 drawn pixels each way, and the tile
// holds those and one round them.
static const uint TILE = GROUP + 2;
static const uint TILE_SCALED = GROUP + 3;
groupshared float3 tile_colors[TILE_SCALED * TILE_SCALED];
groupshared float tile_depths[TILE_SCALED * TILE_SCALED];

// What the resolve takes of the 3 by 3 drawn pixels round a pixel: their weighed sum, sum of
// squares, least and most; this frame's color, unnormalized, and its weights' sum; and the nearest,
// of the most depth, as depth runs from 1 at the near plane.
struct Neighborhood {
    float3 sum;
    float3 squares;
    float3 least;
    float3 most;
    float3 current;
    float weights;
    float nearest;
    int2 near;
};

// The neighborhood of pixel `at`, the `local`th of its workgroup, drawn at its own size, each pixel
// weighed by how far from `at`'s center the offset `drawn_off` drew it. `last` is the last pixel.
Neighborhood around(int2 at, uint3 local, int2 last, float2 drawn_off) {
    Neighborhood n;
    n.current = float3(0.0);
    n.weights = 0.0;
    n.sum = float3(0.0);
    n.squares = float3(0.0);
    n.least = float3(1.0e9);
    n.most = float3(-1.0e9);
    n.nearest = -1.0;
    n.near = at;
    [ForceUnroll]
    for (int y = -1; y <= 1; y++) {
        [ForceUnroll]
        for (int x = -1; x <= 1; x++) {
            int2 p = clamp(at + int2(x, y), int2(0, 0), last);
            uint t = (local.y + 1 + y) * TILE + local.x + 1 + x;
            float3 c = tile_colors[t];
            n.sum += c;
            n.squares += c * c;
            n.least = min(n.least, c);
            n.most = max(n.most, c);
            float2 off = float2(x, y) + drawn_off;
            float weight = exp(-FALLOFF * dot(off, off));
            n.current += c * weight;
            n.weights += weight;
            float depth = tile_depths[t];
            if (depth > n.nearest) {
                n.nearest = depth;
                n.near = p;
            }
        }
    }
    return n;
}

// The neighborhood round drawn pixel `under`, which lies under a shown pixel whose center is `q` in
// drawn pixels, of a view drawn below its size. The tile starts at drawn pixel `corner`.
// `per_drawn` is shown pixels per drawn pixel each way. This frame's color weighs each sample by
// its distance from `q` in shown pixels; `wide`, normalized, by its distance in drawn pixels.
Neighborhood around_scaled(int2 under, int2 corner, float2 q, float2 per_drawn, int2 last,
                           float2 drawn_off, out float3 wide) {
    Neighborhood n;
    n.current = float3(0.0);
    n.weights = 0.0;
    n.sum = float3(0.0);
    n.squares = float3(0.0);
    n.least = float3(1.0e9);
    n.most = float3(-1.0e9);
    n.nearest = -1.0;
    n.near = under;
    wide = float3(0.0);
    float spreads = 0.0;
    [ForceUnroll]
    for (int y = -1; y <= 1; y++) {
        [ForceUnroll]
        for (int x = -1; x <= 1; x++) {
            int2 i = under + int2(x, y);
            int2 p = clamp(i, int2(0, 0), last);
            // The tile holds the clamped pixel there.
            int2 in_tile = clamp(i - corner, int2(0, 0), int2(TILE_SCALED - 1, TILE_SCALED - 1));
            uint t = uint(in_tile.y) * TILE_SCALED + uint(in_tile.x);
            float3 c = tile_colors[t];
            n.sum += c;
            n.squares += c * c;
            n.least = min(n.least, c);
            n.most = max(n.most, c);
            float2 off = float2(i) + 0.5 + drawn_off - q;
            float2 shown = off * per_drawn;
            float weight = exp(-FALLOFF * dot(shown, shown));
            n.current += c * weight;
            n.weights += weight;
            float spread = exp(-FALLOFF * dot(off, off));
            wide += c * spread;
            spreads += spread;
            float depth = tile_depths[t];
            if (depth > n.nearest) {
                n.nearest = depth;
                n.near = p;
            }
        }
    }
    wide /= max(spreads, 1.0e-30);
    return n;
}

// How near offset `k`'s nearest sample lands to a shown pixel whose center is `q` in drawn pixels,
// as a weight of this frame's color takes it. Drawn pixel `i` samples at `i + 0.5 - offset`.
float offset_confidence(float2 q, uint k, float2 per_drawn) {
    float2 f = frac(q - 0.5 + OFFSET_TABLE[k]);
    float2 shown = min(f, 1.0 - f) * per_drawn;
    return exp(-FALLOFF * dot(shown, shown));
}

// This frame's share of a pixel scaled by `confidence`: a weighed mean in which this frame weighs
// `share × confidence` and the history `1 - share`. All of it at a share of 1.
float confident(float share, float confidence) {
    float taken = share * confidence;
    return taken / max(taken + 1.0 - share, 1.0e-30);
}

[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void resolve_main(uint3 pixel: SV_DispatchThreadID, uint3 local: SV_GroupThreadID) {
    // Read through, each field where it's used, as shading.slang's `lit` reads the frame. Loaded
    // whole, its 208 bytes held registers through the resolve: 0.1 ms more at 3024×1890 on an M5
    // Max. It holds no address, which AMD's driver miscompiles read through an address.
    Resolve* resolve = push.resolve;
    int2 at = int2(pixel.xy);
    // Whether the view was drawn below its size, the same for every thread.
    bool scaled = any(resolve->drawn_size != resolve->size);
    int2 last = int2(resolve->drawn_size) - 1;
    Texture2D colors = textures[resolve->colors];
    Texture2D depths = textures[resolve->depth];
    // Drawn pixels per shown pixel, and shown per drawn, each way.
    float2 per_shown = float2(resolve->drawn_size) / float2(resolve->size);
    float2 per_drawn = float2(resolve->size) / float2(resolve->drawn_size);
    // The tile, clamped to the view, filled before any thread leaves. Scaled, it starts a pixel
    // before the drawn pixel under the workgroup's corner.
    int2 group = at - int2(local.xy);
    uint side = scaled ? TILE_SCALED : TILE;
    int2 corner = scaled ? int2(floor(float2(group) * per_shown)) - 1 : group - 1;
    for (uint i = local.y * GROUP + local.x; i < side * side; i += GROUP * GROUP) {
        int2 p = clamp(corner + int2(i % side, i / side), int2(0, 0), last);
        tile_colors[i] = weighed(finite(colors.Load(int3(p, 0)).rgb));
        tile_depths[i] = depths.Load(int3(p, 0)).r;
    }
    GroupMemoryBarrierWithGroupSync();
    if (pixel.x >= resolve->size.x || pixel.y >= resolve->size.y) {
        return;
    }
    // The pixel's center in drawn pixels, and the drawn pixel under it.
    float2 q = (float2(at) + 0.5) * per_shown;
    int2 under = scaled ? min(int2(q), last) : at;
    float4 drawn = colors.Load(int3(under, 0));
    // How much what blends covers the pixel.
    float covered = saturate(textures[resolve->motion].Load(int3(under, 0)).w);
    // The 3 by 3 pixels: their weighed mean, deviation, least and most; this frame's color, each
    // weighed by how far from the pixel's center the offset drew it; and the nearest.
    float2 drawn_off = -resolve->jitter * float2(resolve->drawn_size) * 0.5;
    Neighborhood n;
    // Without a history, scaled: the drawn pixels round it, weighed by distance in drawn pixels.
    float3 fresh = float3(0.0);
    // How near this frame's samples landed, 1 at the view's size.
    float confidence = 1.0;
    if (scaled) {
        n = around_scaled(under, corner, q, per_drawn, last, drawn_off, fresh);
        confidence = min(n.weights, 1.0);
    } else {
        n = around(at, local, last, drawn_off);
    }
    float3 mean = n.sum / 9.0;
    float3 deviation = sqrt(max(n.squares / 9.0 - mean * mean, 0.0));
    float3 least = max(n.least, mean - SPREAD * deviation);
    float3 most = min(n.most, mean + SPREAD * deviation);
    float3 current = n.current / n.weights;
    float nearest = n.nearest;
    int2 near = n.near;
    // Without a history, the pixel's own, as drawn.
    float3 resolved = scaled ? fresh : weighed(finite(drawn.rgb));
    // The history, where taken, this frame's share then, and whether the pixel stood still.
    bool taken = false;
    float3 history = float3(0.0);
    float share = 1.0;
    bool still = false;
    float4 flicker = float4(current.x, 0.0, 0.0, 0.0);
    float2 from = float2(0.0);
    if (resolve->held != 0) {
        // The nearest pixel's point, homogeneous, at infinity for depth 0 under perspective, and
        // where it was before it moved.
        float2 seen = (float2(near) + 0.5) / float2(resolve->drawn_size) * 2.0 - 1.0;
        float4 world = mul(resolve->world_from_clip, float4(seen, nearest, 1.0));
        float3 moved = textures[resolve->motion].Load(int3(near, 0)).xyz;
        float4 before = mul(resolve->previous_clip_from_world,
                            float4(world.xyz - moved * world.w, world.w));
        // Its motion on screen, from the frame before to this one without its offset: back to
        // where its history is, at the view's size.
        float2 motion = (seen - resolve->jitter) - before.xy / before.w;
        float2 size = float2(resolve->size);
        float2 uv = (float2(at) + 0.5) / size - motion * 0.5;
        bool inside = all(uv >= 0.0) && all(uv <= 1.0);
        if (before.w > 0.0 && inside) {
            float3 sampled = catmull_rom(textures[resolve->history], uv, size);
            history = weighed(sampled * resolve->history_scale);
            if (!any(isnan(history))) {
                float pixels = length(motion * size * 0.5);
                taken = true;
                still = pixels <= STILL && covered == 0.0;
                share = max(lerp(CURRENT_STILL, CURRENT_MOVED, saturate(pixels)),
                            max(1.0 / (float(resolve->held) + 1.0), CURRENT_COVERED * covered));
                from = uv;
                float4 left = textures[resolve->flicker].SampleLevel(samplers[LINEAR_CLAMP], uv, 0.0);
                if (!any(isnan(left))) {
                    flicker = left;
                    if (resolve->history_scale != 1.0) {
                        // In this frame's light, as the history: what it tried, and what's
                        // measured from that.
                        float lit = relit(left.x, resolve->history_scale);
                        flicker.x = lit;
                        flicker.y = relit(left.x + left.y, resolve->history_scale) - lit;
                        flicker.z = relit(left.x + left.z, resolve->history_scale) - lit;
                    }
                }
            }
        }
    }
    // What each offset drew: this one's, against the cycle before, where the pixel stood still;
    // where it moved, none of the others', which drew another point. A still pixel this offset
    // draws otherwise changed. A still pixel reads both images and writes only the one holding
    // this offset; a moving one reads neither and writes both.
    uint3 to = uint3(pixel.xy, 0);
    uint lane = resolve->phase % 4;
    bool in_second = resolve->phase >= 4;
    bool4 here = uint4(0, 1, 2, 3) == lane;
    float drew = max(current.x, 0.0) + KEPT_BLACK;
    bool changed = false;
    // Whether every offset drew it as a cycle before, and their mean.
    bool repeats = false;
    float mean_drawn = 0.0;
    if (still) {
        float4 first = storage[resolve->seen_first][to];
        float4 second = storage[resolve->seen_second][to];
        float4 held = in_second ? second : first;
        // This offset's, as `here` picks it.
        float before = abs(dot(held, float4(here)));
        bool same = abs(before - drew) <= SAME * drew;
        changed = before != 0.0 && !same;
        float now = same ? drew : -drew;
        float4 updated = select(here, now, held);
        storage[in_second ? resolve->seen_second : resolve->seen_first][to] = updated;
        first = in_second ? first : updated;
        second = in_second ? updated : second;
        repeats = all(first > 0.0) && all(second > 0.0);
        if (scaled) {
            // Each offset weighed by how near its samples land, or the mean blurs to the drawn
            // pixels' sharpness.
            float4 near_first = float4(offset_confidence(q, 0, per_drawn),
                                       offset_confidence(q, 1, per_drawn),
                                       offset_confidence(q, 2, per_drawn),
                                       offset_confidence(q, 3, per_drawn));
            float4 near_second = float4(offset_confidence(q, 4, per_drawn),
                                        offset_confidence(q, 5, per_drawn),
                                        offset_confidence(q, 6, per_drawn),
                                        offset_confidence(q, 7, per_drawn));
            float weights = dot(near_first + near_second, float4(1.0));
            mean_drawn = (dot(first, near_first) + dot(second, near_second))
                / max(weights, 1.0e-30) - KEPT_BLACK;
        } else {
            mean_drawn = (dot(first + second, float4(1.0)) - float(OFFSETS) * KEPT_BLACK)
                / float(OFFSETS);
        }
    } else {
        float4 drawn_here = select(here, -drew, float4(0.0));
        storage[resolve->seen_first][to] = in_second ? float4(0.0) : drawn_here;
        storage[resolve->seen_second][to] = in_second ? drawn_here : float4(0.0);
    }
    // The flicker test's luminance resolve: what it held, clamped to the 3 by 3 pixels, then
    // `TRIED` of the way to this frame's, as far as this frame's samples landed near.
    float tried = clamp(flicker.x, least.x, most.x);
    float push = tried - flicker.x;
    float pull = TRIED * (current.x - tried);
    if (scaled) {
        pull *= confidence;
    }
    // How much of the push takes back what the frames' colors put in, which is flicker, and how
    // much doesn't, which is change; neither under `TOLD`. A still pixel that changed doesn't
    // flicker, whatever the clamp does.
    float told = TOLD * (tried + KEPT_BLACK);
    float undone = push * flicker.y < 0.0 ? min(abs(push), abs(flicker.y)) : 0.0;
    float unexplained = abs(push) - undone;
    float evidence = flicker.w * EVIDENCE_FADES;
    if (unexplained > told) {
        evidence *= saturate(1.0 - unexplained / (CHANGE * abs(flicker.z) + told));
    }
    if (undone > told) {
        evidence = min(evidence + EVIDENCE_GAIN * undone / abs(flicker.y), EVIDENCE_MOST);
    }
    if (changed || covered > 0.0) {
        evidence = 0.0;
    }
    float swing = flicker.z * SWING_FADES;
    if (undone > abs(swing)) {
        swing = sign(push) * undone;
    }
    float unsettled = (flicker.y + sign(push) * undone) * UNSETTLED_FADES + pull;
    storage[resolve->flickers][to] = float4(tried + pull, unsettled, swing, evidence);
    // How far the pixel is taken to flicker, from 0 to 1.
    float flickers = saturate((evidence - FLICKERS_FROM) / (FLICKERS_BY - FLICKERS_FROM));
    if (taken) {
        if (repeats) {
            if (scaled) {
                resolved = float3(lerp(history.x, mean_drawn, CURRENT_STILL),
                                  lerp(history.yz, current.yz,
                                       confident(CURRENT_REPEATS, confidence)));
            } else {
                resolved = float3(lerp(history.x, mean_drawn, CURRENT_STILL),
                                  lerp(history.yz, current.yz, CURRENT_REPEATS));
            }
        } else {
            float3 kept = clipped(history, least, most);
            if (flickers > 0.0) {
                // Its luminance, past the 3 by 3 pixels on the side the clamp pushed from, no
                // further than the frames drew. Half Catmull-Rom, half bilinear: unclipped, the
                // sharp filter alone darkens a lone line frame by frame, and bilinear fades it.
                float3 plain = textures[resolve->history]
                    .SampleLevel(samplers[LINEAR_CLAMP], from, 0.0).rgb;
                float smooth = weighed(plain * resolve->history_scale).x;
                float past = abs(swing) / TRIED;
                float wide = clamp(0.5 * (history.x + smooth), least.x - (swing > 0.0 ? past : 0.0),
                                   most.x + (swing < 0.0 ? past : 0.0));
                kept.x = lerp(kept.x, wide, flickers);
            }
            float settled = saturate((evidence - FLICKERS_BY) / (SETTLED_BY - FLICKERS_BY));
            float taking = lerp(share, min(share, CURRENT_FLICKERS), settled);
            if (scaled) {
                taking = confident(taking, confidence);
            }
            resolved = lerp(kept, current, taking);
        }
    }
    // Within a half float: unweighing a saturated color near the weighing's limit can pass it.
    float4 color = float4(finite(unweighed(resolved)), drawn.a);
    storage[resolve->target][to] = color;
    if (resolve->writes_resolved != 0) {
        storage[resolve->resolved][to] = color;
    }
}
