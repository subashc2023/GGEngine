// Temporal antialiasing's resolve, a pixel a thread. Each frame draws the view at another
// sub-pixel offset and blends it with the history, so each pixel averages what's drawn across it.
//
// A view drawn below its size resolves at its size (`resolve_scaled_main`): each shown pixel gathers
// the drawn pixels' samples that land near it over the offsets.
// - The 3 by 3 drawn pixels round the drawn pixel under the shown pixel's center give the clip box,
//   the coverage, the alpha, and the nearest depth for velocity dilation so moving silhouettes stay
//   aligned with their clip box.
// - This frame's color weighs each sample by its distance from the shown pixel's center in shown
//   pixels (`FALLOFF`). The weights' sum, up to 1, is the frame's confidence: how near a sample
//   landed. The frame weighs that against what the frames in the history weighed. The history's
//   longest weighs what as many frames do at the view's size, by the mean confidence at the view's
//   scale. So it's as many frames long at each scale, and moving views are as sharp.
// - Without a history, this frame's colors are sampled by weighed 12-tap Catmull-Rom clamped to
//   the 2 by 2 drawn pixels bracketing the shown sample, so a cut isn't blocky and doesn't ring or
//   bleed HDR highlights.
// - A pixel that flickers keeps a history of as many samples as at the view's size, which takes more
//   frames: fewer strobe.
// - A pixel that repeats settles on the offsets' mean weighed by each offset's confidence, and the
//   flicker test's pull is weighed by this frame's, so far samples read as neither.
// At the view's size, none of this runs: the resolve takes the arithmetic and loads it takes
// without scaling.
//
// - History: reprojected by depth and motion, without the frame before's offset, at the nearest of
//   the 3 by 3 pixels, so a moving edge takes its own motion (Karis, "High Quality Temporal
//   Supersampling", 2014); sampled by Catmull-Rom in five bilinear taps (Jimenez, "Filmic SMAA",
//   2016).
// - Rims: a rounded surface turns under its rim, as a character's does under a camera circling it.
//   Its rim stays where it is on screen, and the surface just inside doesn't. Following that surface
//   drags what's inside out over the edge, or what's outside in. That shows worse than no
//   antialiasing. The motion runs in from the rim as depth does, so what two pixels of the surface
//   say, carried on past the one nearer the rim, is about the rim's own.
// - Clamped in YCoCg luminance and clipped in chroma toward the box's chroma middle of the 3 by 3
//   pixels, their mean give or take their deviation (Salvi, "An Excursion in Temporal
//   Supersampling", 2016), including this frame's sample within their least and most, and bounded
//   to the 3 by 3 linear RGB min and max: no ghosts, no dark fringe, and no chroma-driven luma
//   midpoint flashes beside bright highlights.
// - Colors are weighed by 1 / (1 + ycocg_luma) as they're clipped and blended, so a lone bright
//   pixel doesn't flicker and YCoCg's Y stays strictly in [0, 1) for any HDR color.
// - This frame's color: the 3 by 3 pixels, weighed by distance from the pixel's center at this
//   offset.
// - A still pixel takes less of this frame (Karis), or it follows each offset and never settles.
// - Each pixel's history says how much its frames weighed (the kept alpha past 1), and a short one
//   gives each frame an equal share. So what a moving view uncovers averages as fast as a cut does.
//   So does a pixel come to rest, beside what it kept as it moved: it settles in a cycle of the
//   offsets.
// - The history is scaled by the exposure's change.
// - What blends marks the motion's W by how much it covers (mesh.slang's `MarkedTargets`). The
//   history follows what's opaque behind it, which doesn't move with it. So a covered pixel takes
//   up to `CURRENT_COVERED` of this frame and isn't taken to flicker (FSR 2's reactive mask).
//   Reactive coverage dilates across the 3 by 3 only from neighbors at or nearer than the center
//   depth so background glass never poisons nearer opaque edges. Tracked static glass omits
//   reactive coverage on still frames (`model.slang`); untracked still covered pixels ease
//   `CURRENT_COVERED` down across Cycle 2 as `seen` offsets confirm within `TOLD`, then settle on
//   their mean, while any change resets matched offsets to 0 and restores full `CURRENT_COVERED`.
// - No history, off the frame before, behind its camera, or disoccluded against the previous
//   frame's depth: this frame's color alone (or clamped 12-tap Catmull-Rom when scaled), as drawn
//   only at a cut.
// - What's kept is rounded to its half float up or down by noise.
//
// Still views: the clip throws out what's thinner than a pixel, or masked near its cutoff, at each
// offset that misses it, so it flickers. So each pixel keeps the luminance each offset last drew
// (packed as IEEE-FP16, 8 per `rgba32ui` image across 1, 2, or 4 images for 8, 16, or 32 offsets),
// and whether it matched the cycle before. A still pixel every offset matched isn't clipped: its
// luminance settles on their mean, by a still pixel's share a frame (at once, hundreds of pixels
// jumped together). Any other change breaks the match for two cycles, so it leaves no trail. FSR 2
// skips the clip where luminance returns (`ffx_fsr2_accumulate.h`, `RectifyHistory`), Unreal's TSR
// where it flickers within a bound; this asks for the same luminance at the same offset. It also
// asks that the hue leans to the same side (`LEAN`), so what turns from red to blue doesn't match.
//
// Moving views: what's thinner than a pixel shows as dashes running along it, each clipped the
// frame after. So each pixel also tries a luminance-only resolve, clamped to the 3 by 3 pixels,
// then `TRIED` of the way to this frame's. Where that clamp keeps taking back what the frames put
// in, the pixel flickers. Pushes that aren't flicker:
// - A change pushes the way the frames pull, or where they pulled nothing, and ends the evidence.
// - An edge isn't pushed: the pixels round it hold both its sides.
// - A still pixel an offset draws otherwise than a cycle before scales evidence down in proportion
//   to `delta / (CHANGE * swing)`, wiping it on real changes while keeping flicker protection
//   through small reflection or bounce settling ripples.
//
// A flickering pixel keeps its history's luminance past the 3 by 3 pixels, on the side the clamp
// pushed from and as far as the frames drew, widens chroma symmetrically within the non-negative
// RGB cone, and lowers this frame's share by its swing magnitude so thin color and luma settle on
// their mean (as Unreal's TSR, `r.TSR.ShadingRejection.Flickering`). Axial same-surface flickering
// neighbors prime cold or disoccluded pixels up to `FLICKERS_FROM` and boost confirmed reversals.
// Costs: what's drawn and gone faster than every 20 frames, while it or the view moves, shows its
// mean. Nothing a pixel wide or more is taken to flicker.
//
// `Resolve` and `Push` match `Resolve` and `ResolvePush` in src/taa.rs, field for field.

#include "common.slang"

[[vk::binding(0, 0)]] Texture2D textures[];
[[vk::binding(1, 0)]] SamplerState samplers[];
[[vk::binding(2, 0)]] [format("rgba16f")] RWTexture2DArray<float4> storage[];
[[vk::binding(2, 0)]] [format("rgba32ui")] RWTexture2DArray<uint4> storage_u32[];

// Pixels across and down a workgroup: `GROUP` in src/taa.rs.
static const uint GROUP = 16;

// This frame's share once the history is that long. A still pixel: about the last 25 frames',
// three cycles of the offsets. One moved a pixel or more, whose history blurs between pixels: the
// last 10's.
static const float CURRENT_STILL = 0.04;
static const float CURRENT_MOVED = 0.1;
// This frame's least share of the hue of a pixel all 8 offsets repeat, whose luminance settles by
// `CURRENT_STILL`. Hue takes that share too, so it follows light that drifts, where the offsets'
// draws and the pixels round it lie within `HUE_APART` of its luminance. Farther apart, each offset
// draws another hue, which would ripple, so the share falls with the distance. It doesn't go by how
// far this frame's hue is from the history's: a red line that one offset in 8 draws would weigh less
// than what's beside it, and fade.
static const float CURRENT_REPEATS = 0.01;
static const float HUE_APART = 0.0625;
// This frame's least share of a pixel wholly covered by what blends: its history halves each
// frame. More keeps the offsets' shimmer.
static const float CURRENT_COVERED = 0.5;

// The falloff of a pixel's weight in this frame's color with its squared distance in pixels: a
// Gaussian of deviation 0.35, about a pixel box's.
static const float FALLOFF = 4.0;

// The mean confidence of a frame in a view drawn below its size, over its drawn pixels a shown one:
// the integral of `FALLOFF`'s Gaussian, pi / 4.
static const float CONFIDENCE = 0.7853982;

// What a history weighs that doesn't say: past any limit.
static const float LONG = 1.0e4;

// The neighborhood's deviations from its mean the history may stray, each way.
static const float SPREAD = 1.25;

// Maximum offsets the view cycles through: `MAX_OFFSETS` in src/taa.rs.
static const uint MAX_OFFSETS = 32;

// Each offset in drawn pixels, -0.5 to 0.5 each way: `offset` in src/taa.rs, whose test reads these.
static const float2 OFFSET_TABLE[MAX_OFFSETS] = {
    float2(0.0, -0.16666667),
    float2(-0.25, 0.16666667),
    float2(0.25, -0.38888889),
    float2(-0.375, -0.05555556),
    float2(0.125, 0.27777778),
    float2(-0.125, -0.27777778),
    float2(0.375, 0.05555556),
    float2(-0.4375, 0.38888889),
    float2(0.0625, -0.46296296),
    float2(-0.1875, -0.12962963),
    float2(0.3125, 0.20370370),
    float2(-0.3125, -0.35185185),
    float2(0.1875, -0.01851852),
    float2(-0.0625, 0.31481481),
    float2(0.4375, -0.24074074),
    float2(-0.46875, 0.09259259),
    float2(0.03125, 0.42592593),
    float2(-0.21875, -0.42592593),
    float2(0.28125, -0.09259259),
    float2(-0.34375, 0.24074074),
    float2(0.15625, -0.31481481),
    float2(-0.09375, 0.01851852),
    float2(0.40625, 0.35185185),
    float2(-0.40625, -0.20370370),
    float2(0.09375, 0.12962963),
    float2(-0.15625, 0.46296296),
    float2(0.34375, -0.48765432),
    float2(-0.28125, -0.15432099),
    float2(0.21875, 0.17901235),
    float2(-0.03125, -0.37654321),
    float2(0.46875, -0.04320988),
    float2(-0.484375, 0.29012346),
};

// Which way a hue leans, in YCoCg's Co and Cg: above 0 to red, green and yellow, below it to blue,
// magenta and cyan. YCoCg's luminance is the same for red as for blue, for green as for magenta and
// for yellow as for cyan, so without it a pixel that turns from one to the other seems to repeat. Its
// size is how much luminance such a turn counts as.
static const float2 LEAN = float2(0.2, 0.1);

// The bits of a pair of kept luminances that say their hues leaned above 0. Below 2, a half float
// leaves them clear.
static const uint LEANS = 0x40004000u;

// Added to a kept luminance: the least normal half float, so black isn't 0, which marks none kept.
static const float KEPT_BLACK = 1.0 / 16384.0;

// The most a still pixel may move between frames, in pixels: a still view's reprojection rounding.
static const float STILL = 0.01;

// This frame's share of the flicker test's resolve: more than the real one's, so what a frame puts
// in is plain to measure as the next frame's clamp takes it back.
static const float TRIED = 0.25;

// The least relative luminance change that tells anything (2%): smaller counts as neither flicker
// nor change, and still-view `seen` cycles match within `TOLD * max(drew, 0.01)`.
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

// This frame's share of a flickering pixel once the evidence reaches `SETTLED_BY`: from about the
// last 33 frames' (`CURRENT_FLICKERS`) down to 67 frames' (`CURRENT_FLICKERS_MIN`) as the evidence
// matures past `MATURE_BY` and the relative swing reaches `SWING_STRONG`. Before `SETTLED_BY`, its
// usual share brings the history to what the frames draw in a few frames. `EVIDENCE_MOST` sits
// well past `MATURE_BY`, so a lasting flicker keeps one constant share across hit/miss cycles; one
// following the evidence, which rises on misses, would weigh hits more and darken it.
static const float CURRENT_FLICKERS = 0.03;
static const float CURRENT_FLICKERS_MIN = 0.015;
static const float SWING_STRONG = 0.15;
static const float SETTLED_BY = 1.2;
static const float MATURE_BY = 1.6;
// Axial same-surface neighbor priming and consensus boost. Priming caps at `FLICKERS_FROM` so
// neighbors alone never activate `flickers` without a local reversal.
static const float NEIGHBOR_PRIME_CAP = FLICKERS_FROM; // 0.35: never activates flickers alone
static const float NEIGHBOR_BOOST = 0.25;
// A history is short where it weighs less than this, in frames: the view uncovered the pixel
// lately, or it just came to rest, or it follows a turning rim.
static const float SHORT = 8.0;

// How a pixel by a rounded surface's rim follows it:
// - `RIM_REACH`: how far behind its nearest pixel a surface goes on, as a share of the depth.
// - `RIM_DROP`: how much farther what's past the rim is than the rim, in what the surface's own pixels
//   differ by. A plane's pixels are 1 apart, and a sphere's at most 1.5.
// - `RIM_AHEAD`: how far past the pixel nearest the rim the motion is carried on, in steps from the
//   nearest pixel's to that one's. A sphere's rim is 0.8 to 1.4 of them on.
// - `BENT_SHARE`: this frame's share for each pixel that the two motions lie apart, because the
//   rim's motion is off by some of that, up to `BENT_MOST`, about 5 frames.
// - `BENT_LEAST`, `BENT_FARTHEST`: the least that bends a surface, and the most, in pixels. Motions
//   farther apart are two things' that overlap, and the nearest's counts.
static const float RIM_REACH = 0.05;
static const float RIM_DROP = 2.0;
static const float RIM_AHEAD = 1.0;
static const float BENT_SHARE = 1.2;
static const float BENT_MOST = 0.33;
static const float BENT_LEAST = 0.002;
static const float BENT_FARTHEST = 2.0;

// The frames that the history of a pixel come to rest counts as: it was blurred and clipped as it
// moved.
static const float RESTED = 1.0;

struct Resolve {
    // From this frame's clip space to the frame before's, both without their offsets: what's still in
    // the world. Not through the world, whose `f32`s far from its origin move what's still.
    float4x4 previous_from_clip;
    // From the world to the frame before's clip space, without its offset: for motions.
    float4x4 previous_clip_from_world;
    // The world's homogeneous W of this frame's clip space, without its offset.
    float4 weight_from_clip;
    // This frame's offset, in the drawn image's normalized coordinates.
    float2 jitter;
    // The frame before's offset, in the drawn image's normalized coordinates.
    float2 prev_jitter;
    // What the resolve writes, the view's size, in pixels.
    uint2 size;
    // What the frame drew, in pixels: `size`, or less for a view drawn below its size.
    uint2 drawn_size;
    // Bindless textures: this frame's colors, depth, previous frame's depth (0 if none), motion,
    // and what the frame before resolved (0 if none).
    uint colors;
    uint depth;
    uint prev_depth;
    uint motion;
    uint history;
    // Bindless storage images: what this frame resolves into, for the next, and the view's resolved
    // colors, if written apart.
    uint target;
    uint resolved;
    // Whether the resolved colors are written apart.
    uint writes_resolved;
    // What the history is multiplied by: this frame's exposure over the frame before's.
    float history_scale;
    // Bindless `rgba32ui` storage images, read and written in place: what each offset last drew of
    // each pixel, packed as 8 IEEE-FP16 values per image (2 per uint channel). Active count is
    // `offsets / 8` (1, 2, or 4). Each value is this frame's luminance as `weighed` has it, plus
    // `KEPT_BLACK`; negative where it differed from a cycle before; 0 where none was kept. The top
    // bit of its exponent, clear below 2, says that its hue leaned above 0 (`LEAN`).
    uint seen[4];
    // Which offset this frame draws at, from 0, and how many offsets the cycle holds (8, 16, 32).
    uint phase;
    uint offsets;
    // What the flicker test keeps of each pixel: the frame before's, a bindless texture sampled
    // bilinearly where the history is, and this frame's, a storage image.
    // - Red: its tried resolve's luminance, as `weighed` has it.
    // - Green: how far the frames' own colors moved it, which no clamp has taken back yet.
    // - Blue: the swing, the largest recent push that took such a move back, signed as the push.
    // - Alpha: the evidence.
    uint flicker;
    uint flickers;
    // Frames in a row the camera has stood still, this one included; 0 as it moves.
    uint stopped;
    // Which frame's noise rounds what's kept.
    uint noise;
    // Frames since the view was last drawn at another size, 0 in the first at this one, and the size
    // that the frame before drew at.
    uint resized;
    uint2 previous_drawn_size;
    uint2 _pad;
};

struct Push {
    Resolve* resolve;
};
[[vk::push_constant]] ConstantBuffer<Push> push;

// YCoCg's luminance weights. Weighing RGB by these keeps YCoCg's Y strictly in [0, 1) for any
// non-negative HDR color, so `relit` and `unweighed` stay exact even for saturated HDR blues and
// reds.
static const float3 YCOCG_LUMA = float3(0.25, 0.5, 0.25);

// `color` weighed by 1 / (1 + ycocg_luma), in YCoCg, where the clip and blend work; `unweighed`
// undoes it.
float3 weighed(float3 color) {
    float3 clamped = max(color, 0.0);
    float3 c = clamped / (1.0 + dot(clamped, YCOCG_LUMA));
    float y = dot(c, YCOCG_LUMA);
    float co = dot(c, float3(0.5, 0.0, -0.5));
    float cg = dot(c, float3(-0.25, 0.5, -0.25));
    return float3(y, co, cg);
}

float3 unweighed(float3 ycocg) {
    float t = ycocg.x - ycocg.z;
    float3 c = max(float3(t + ycocg.y, ycocg.x + ycocg.z, t - ycocg.y), 0.0);
    return c / max(1.0 - dot(c, YCOCG_LUMA), 1.0 / BRIGHTEST);
}

// A color's weighed YCoCg luma under light `scale` times as bright: pole-free at `w = 1`.
float relit(float w, float scale) {
    float cw = clamp(w, 0.0, 1.0);
    if (scale == 1.0) {
        return cw;
    }
    return (scale * cw) / max(1.0 + (scale - 1.0) * cw, 1.0e-30);
}

// Rescales a sampled flicker state into this frame's light (`s = history_scale`): `left.x` by
// `relit` and the signed `unsettled`/`swing` deltas (`y`/`z`) by `relit`'s exact derivative at
// `left.x` so negative deltas on dark thin features aren't truncated at 0.
float4 rescale_flicker(float4 left, float s) {
    if (s == 1.0) {
        return left;
    }
    float x = clamp(left.x, 0.0, 1.0);
    float denom = max(1.0 + (s - 1.0) * x, 1.0e-15);
    float d = s / (denom * denom);
    return float4(relit(x, s), clamp(left.y * d, -1.0, 1.0), clamp(left.z * d, -1.0, 1.0), left.w);
}

float2 unpack_seen(uint word) {
    word &= ~LEANS;
    return unpackHalf2x16ToFloat(word);
}

uint pack_seen(float2 v) {
    return (half_bits(v.x) & 0xFFFFu) | (half_bits(v.y) << 16u);
}

// Rescales each non-zero lane of an unpacked `seen` pair by `scale`, preserving its sign (`< 0`
// where an offset disagreed a cycle ago) and `KEPT_BLACK` bias. Rounds to nearest IEEE-FP16 so
// repeated rescaling matches the stored half-float bits without drift.
float2 relit_seen(float2 kept, float scale) {
    float2 w = max(abs(kept) - KEPT_BLACK, 0.0);
    float2 rescaled = float2(relit(w.x, scale), relit(w.y, scale)) + KEPT_BLACK;
    float2 mag = float2(from_half(half_bits(rescaled.x)), from_half(half_bits(rescaled.y)));
    return select(kept == 0.0, float2(0.0), select(kept < 0.0, -mag, mag));
}

// `history`, if outside `[least, most]`, ray-clipped toward the box middle, while keeping
// luminance at `clamp(history.x, least.x, most.x)` as far as the 3 by 3 linear RGB bounds
// `[rgb_least, rgb_most]` allow at the clipped chroma `c3d.yz`. Since `rgb = (y + d) / (1 - y)`
// is monotone in `y`, the RGB-safe luminance interval `[y_lo, y_hi]` has an exact closed form.
// Bounding `y` to `[min(c3d.x, y_lo), max(c3d.x, y_hi)]` is C0-continuous everywhere, leaves
// in-box history, luma-driven clips, and chroma identical to 3D ray clipping, prevents narrow
// chroma boxes beside bright highlights from dragging dark history to the box midpoint, and
// guarantees decoupling never pushes any RGB channel outside `[rgb_least, rgb_most]`.
float3 clipped(float3 history, float3 least, float3 most, float3 rgb_least, float3 rgb_most) {
    float3 mid = (least + most) * 0.5;
    float3 off = history - mid;
    float3 units = abs(off / max((most - least) * 0.5, 1.0e-6));
    float farthest = max(units.x, max(units.y, units.z));
    float3 c3d = farthest > 1.0 ? mid + off / farthest : history;
    float y_raw = clamp(history.x, least.x, most.x);
    if (y_raw == c3d.x) {
        return c3d;
    }
    float3 d = float3(c3d.y - c3d.z, c3d.z, -c3d.y - c3d.z);
    float3 lo3 = (rgb_least - d) / (1.0 + rgb_least);
    float3 hi3 = (rgb_most - d) / (1.0 + rgb_most);
    float y_lo = max(least.x, max(lo3.x, max(lo3.y, lo3.z)));
    float y_hi = min(most.x, min(hi3.x, min(hi3.y, hi3.z)));
    float y = clamp(y_raw, min(c3d.x, y_lo), max(c3d.x, y_hi));
    return float3(y, c3d.yz);
}

// `history`, of `size` texels, at `uv`: a Catmull-Rom filter of the 4 by 4 texels round it, less
// the corners, in five bilinear samples. Its alpha is the middle sample's.
float4 catmull_rom(Texture2D history, float2 uv, float2 size) {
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
    float4 middle = history.SampleLevel(filter, at12, 0.0);
    float4 sum = float4(history.SampleLevel(filter, float2(at12.x, at0.y), 0.0).rgb, 1.0)
            * (w12.x * w0.y)
        + float4(history.SampleLevel(filter, float2(at0.x, at12.y), 0.0).rgb, 1.0) * (w0.x * w12.y)
        + float4(middle.rgb, 1.0) * (w12.x * w12.y)
        + float4(history.SampleLevel(filter, float2(at3.x, at12.y), 0.0).rgb, 1.0) * (w3.x * w12.y)
        + float4(history.SampleLevel(filter, float2(at12.x, at3.y), 0.0).rgb, 1.0) * (w12.x * w3.y);
    return float4(max(sum.rgb / sum.w, 0.0), middle.a);
}

// A workgroup's pixels and a pixel round them: their colors and coverage, and depths. Each is loaded
// once for the workgroup, not by each of up to 9 pixels: on an M3, that took a sixth off the
// resolve, most of it the depths' loads. 16 by 16 pixels load a fifth fewer round them than 8 by 8
// did. Scaled, 16 by 16 shown pixels lie over at most 17 drawn pixels each way, and the tile holds
// those and one round them. A pixel reads it once a neighbor, which took 5 to 10% off the resolve on
// an M5 Max: the coverage rides with the color, and `depths` holds a pixel's 3 by 3.
//
// A color and its coverage are the four half floats their images hold, in two words, so none loses
// a bit. As floats they took the resolve 5% longer there.
static const uint TILE = GROUP + 2;
static const uint TILE_SCALED = GROUP + 3;
groupshared uint2 tile_colors[TILE_SCALED * TILE_SCALED];
groupshared float tile_depths[TILE_SCALED * TILE_SCALED];

// The color and coverage of the tile's pixel `t`.
float4 tile_color(uint t) {
    uint2 packed = tile_colors[t];
    return float4(unpackHalf2x16ToFloat(packed.x), unpackHalf2x16ToFloat(packed.y));
}

// What the resolve takes of the 3 by 3 drawn pixels round a pixel: their weighed sum, sum of
// squares, least and most; this frame's color, unnormalized, and its weights' sum; the nearest,
// of the most depth, as depth runs from 1 at the near plane; and the most reactive coverage.
struct Neighborhood {
    float3 sum;
    float3 squares;
    float3 least;
    float3 most;
    float3 rgb_least;
    float3 rgb_most;
    float3 current;
    float weights;
    float nearest;
    int2 near;
    // The nearest surface's farthest pixel, the one nearest its rim, and its depth.
    float rim;
    int2 at_rim;
    float covered;
};

// Finds `n`'s rim among the 3 by 3 drawn pixels round `at`, whose depths are `depths`, by rows. The
// nearest surface is what's within `RIM_REACH` of the nearest pixel, and nearer than halfway to the
// `farthest`. Where it goes on through all of them, it has no rim there.
void find_rim(inout Neighborhood n, float depths[9], int2 at, int2 last, float farthest) {
    float behind = max(0.5 * (n.nearest + farthest), n.nearest * (1.0 - RIM_REACH));
    n.rim = n.nearest;
    n.at_rim = n.near;
    [ForceUnroll]
    for (int y = -1; y <= 1; y++) {
        [ForceUnroll]
        for (int x = -1; x <= 1; x++) {
            float depth = depths[(y + 1) * 3 + x + 1];
            if (depth > behind && depth < n.rim) {
                n.rim = depth;
                n.at_rim = clamp(at + int2(x, y), int2(0, 0), last);
            }
        }
    }
    if (n.rim - farthest < RIM_DROP * (n.nearest - n.rim)) {
        n.at_rim = n.near;
    }
}

// The neighborhood of pixel `at`, tile pixel `t`, drawn at its own size, each pixel weighed by how far
// from `at`'s center the offset `drawn_off` drew it. `depths` are its pixels', by rows. `last` is the
// last pixel. Reactive coverage only dilates from neighbors at or nearer than `min_cov_depth`
// (reversed-Z) so far background glass cannot poison nearer opaque silhouettes.
Neighborhood around(int2 at, uint t, float depths[9], int2 last, float2 drawn_off,
                    float min_cov_depth) {
    Neighborhood n;
    n.current = float3(0.0);
    n.weights = 0.0;
    n.sum = float3(0.0);
    n.squares = float3(0.0);
    n.least = float3(1.0e9);
    n.most = float3(-1.0e9);
    n.rgb_least = float3(1.0e9);
    n.rgb_most = float3(0.0);
    n.nearest = -1.0;
    n.near = at;
    n.covered = 0.0;
    float farthest = 1.0e9;
    [ForceUnroll]
    for (int y = -1; y <= 1; y++) {
        [ForceUnroll]
        for (int x = -1; x <= 1; x++) {
            int2 p = clamp(at + int2(x, y), int2(0, 0), last);
            float4 drawn = tile_color(uint(int(t) + y * int(TILE) + x));
            float3 c = weighed(drawn.rgb);
            n.sum += c;
            n.squares += c * c;
            n.least = min(n.least, c);
            n.most = max(n.most, c);
            n.rgb_least = min(n.rgb_least, drawn.rgb);
            n.rgb_most = max(n.rgb_most, drawn.rgb);
            float2 off = float2(x, y) + drawn_off;
            float weight = exp(-FALLOFF * dot(off, off));
            n.current += c * weight;
            n.weights += weight;
            float depth = depths[(y + 1) * 3 + x + 1];
            farthest = min(farthest, depth);
            if (depth > n.nearest) {
                n.nearest = depth;
                n.near = p;
            }
            if (depth >= min_cov_depth) {
                n.covered = max(n.covered, drawn.a);
            }
        }
    }
    find_rim(n, depths, at, last, farthest);
    return n;
}

// The neighborhood round drawn pixel `under`, tile pixel `t`, which lies under a shown pixel whose
// center is `q` in drawn pixels, of a view drawn below its size. `depths` are its pixels', by rows.
// `per_drawn` is shown pixels per drawn pixel each way. This frame's color weighs each sample by
// its distance from `q` in shown pixels. Reactive coverage only dilates from neighbors at or nearer
// than `min_cov_depth` (reversed-Z).
Neighborhood around_scaled(int2 under, uint t, float depths[9], float2 q, float2 per_drawn,
                           int2 last, float2 drawn_off, float min_cov_depth) {
    // The Gaussian's weights by column and by row, whose products weigh the samples.
    float2 middle = float2(under) + 0.5 + drawn_off - q;
    float3 across = (middle.x + float3(-1.0, 0.0, 1.0)) * per_drawn.x;
    float3 down = (middle.y + float3(-1.0, 0.0, 1.0)) * per_drawn.y;
    across = exp(-FALLOFF * across * across);
    down = exp(-FALLOFF * down * down);
    Neighborhood n;
    n.current = float3(0.0);
    n.weights = 0.0;
    n.sum = float3(0.0);
    n.squares = float3(0.0);
    n.least = float3(1.0e9);
    n.most = float3(-1.0e9);
    n.rgb_least = float3(1.0e9);
    n.rgb_most = float3(0.0);
    n.nearest = -1.0;
    n.near = under;
    n.covered = 0.0;
    float farthest = 1.0e9;
    [ForceUnroll]
    for (int y = -1; y <= 1; y++) {
        [ForceUnroll]
        for (int x = -1; x <= 1; x++) {
            int2 i = under + int2(x, y);
            int2 p = clamp(i, int2(0, 0), last);
            float4 drawn = tile_color(uint(int(t) + y * int(TILE_SCALED) + x));
            float3 c = weighed(drawn.rgb);
            n.sum += c;
            n.squares += c * c;
            n.least = min(n.least, c);
            n.most = max(n.most, c);
            n.rgb_least = min(n.rgb_least, drawn.rgb);
            n.rgb_most = max(n.rgb_most, drawn.rgb);
            float weight = across[x + 1] * down[y + 1];
            n.current += c * weight;
            n.weights += weight;
            float depth = depths[(y + 1) * 3 + x + 1];
            farthest = min(farthest, depth);
            if (depth > n.nearest) {
                n.nearest = depth;
                n.near = p;
            }
            if (depth >= min_cov_depth) {
                n.covered = max(n.covered, drawn.a);
            }
        }
    }
    find_rim(n, depths, under, last, farthest);
    return n;
}

// How near offset `k`'s nearest sample lands to a shown pixel whose center is `q` in drawn pixels,
// as a weight of this frame's color takes it. Drawn pixel `i` samples at `i + 0.5 - offset`.
float offset_confidence(float2 q, uint k, float2 per_drawn) {
    float2 f = frac(q - 0.5 + OFFSET_TABLE[k]);
    float2 shown = min(f, 1.0 - f) * per_drawn;
    return exp(-FALLOFF * dot(shown, shown));
}

// The history's weight at which a frame of the `usual` confidence takes `share`, below 1.
float weight_at(float share, float usual) {
    return (1.0 - share) / share * usual;
}

// The motion on screen of drawn pixel `at`, whose depth is `depth`, from the frame before to this one
// without its offset, in normalized coordinates, and where it was then in clip space.
float2 moved_on_screen(Resolve* resolve, int2 at, float depth, out float4 before) {
    // Homogeneous, at infinity for depth 0 under perspective.
    float2 seen = (float2(at) + 0.5) / float2(resolve->drawn_size) * 2.0 - 1.0 - resolve->jitter;
    float4 clip = float4(seen, depth, 1.0);
    float3 moved = textures[resolve->motion].Load(int3(at, 0)).xyz;
    before = mul(resolve->previous_from_clip, clip)
        - mul(resolve->previous_clip_from_world,
              float4(moved * dot(resolve->weight_from_clip, clip), 0.0));
    return seen - before.xy / before.w;
}

// `light` rounded to a half float up or down by `pixel`'s noise in frame `frame`, as often as keeps
// its mean. An image may round what's written toward 0, and a history gathers that: it settled 1%
// too dark.
float3 rounded(float3 light, uint2 pixel, uint frame) {
    float2 at = float2(pixel) + 5.588238 * float(frame);
    float u = frac(52.9829189 * frac(dot(at, float2(0.06711056, 0.00583715))));
    float3 step = max(asfloat(asuint(light) & 0x7F800000u), 6.1035e-5) / 1024.0;
    return min(floor(light / step + u) * step, BRIGHTEST);
}

// The resolve of a view drawn at its size.
[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void resolve_main(uint3 pixel: SV_DispatchThreadID, uint3 local: SV_GroupThreadID) {
    resolve_view<false>(pixel, local);
}

// The resolve of a view drawn below its size. In one kernel, each kind held registers for the other.
[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void resolve_scaled_main(uint3 pixel: SV_DispatchThreadID, uint3 local: SV_GroupThreadID) {
    resolve_view<true>(pixel, local);
}

void resolve_view<let SCALED : bool>(uint3 pixel, uint3 local) {
    // Read through, each field where it's used, as shading.slang's `lit` reads the frame. Loaded
    // whole, it held registers through the resolve: 0.1 ms more at 3024×1890 on an M5 Max. It holds
    // no address, which AMD's driver miscompiles read through an address.
    Resolve* resolve = push.resolve;
    int2 at = int2(pixel.xy);
    int2 last = int2(resolve->drawn_size) - 1;
    Texture2D colors = textures[resolve->colors];
    Texture2D motions = textures[resolve->motion];
    // Drawn pixels per shown pixel, and shown per drawn, each way.
    float2 per_shown = float2(resolve->drawn_size) / float2(resolve->size);
    float2 per_drawn = float2(resolve->size) / float2(resolve->drawn_size);
    // The tile, clamped to the view, filled before any thread leaves. Scaled, it starts a pixel
    // before the drawn pixel under the workgroup's corner.
    int2 group = at - int2(local.xy);
    uint side = SCALED ? TILE_SCALED : TILE;
    int2 corner = SCALED ? int2(floor(float2(group) * per_shown)) - 1 : group - 1;
    for (uint i = local.y * GROUP + local.x; i < side * side; i += GROUP * GROUP) {
        int2 p = clamp(corner + int2(i % side, i / side), int2(0, 0), last);
        float3 color = finite(colors.Load(int3(p, 0)).rgb);
        float covers = saturate(motions.Load(int3(p, 0)).w);
        tile_colors[i] = uint2(packHalf2x16(color.rg), packHalf2x16(float2(color.b, covers)));
        tile_depths[i] = textures[resolve->depth].Load(int3(p, 0)).r;
    }
    GroupMemoryBarrierWithGroupSync();
    if (pixel.x >= resolve->size.x || pixel.y >= resolve->size.y) {
        return;
    }
    // The pixel's center in drawn pixels, and the drawn pixel under it.
    float2 q = (float2(at) + 0.5) * per_shown;
    int2 under = SCALED ? min(int2(q), last) : at;
    float4 drawn = colors.Load(int3(under, 0));
    // Axial neighbor depths from the shared tile: reused for depth-aware reactive dilation,
    // disocclusion rejection, and same-surface neighbor flicker consensus so depth discontinuities
    // never bleed reactive coverage from background glass onto nearer opaque edges or share
    // flicker evidence across surfaces.
    int2 center_tile = clamp(under - corner, int2(1, 1),
                             int2(int(side) - 2, int(side) - 2));
    uint tc = uint(center_tile.y) * side + uint(center_tile.x);
    float depths[9];
    [ForceUnroll]
    for (uint i = 0u; i < 9u; i++) {
        depths[i] = tile_depths[tc + (i / 3u) * side + i % 3u - side - 1u];
    }
    float d_c = depths[4];
    float d_l = depths[3];
    float d_r = depths[5];
    float d_u = depths[1];
    float d_d = depths[7];
    float dz_x = min(abs(d_r - d_c), abs(d_c - d_l));
    float dz_y = min(abs(d_d - d_c), abs(d_c - d_u));
    float nb_depth_tol = max(0.015 * d_c, 1.0e-4) + 2.0 * (dz_x + dz_y);
    float min_cov_depth = d_c - nb_depth_tol;
    // The 3 by 3 pixels: their weighed mean, deviation, least and most; this frame's color, each
    // weighed by how far from the pixel's center the offset drew it; the nearest; and the
    // depth-aware 3 by 3 dilated reactive coverage so moving blended silhouettes leave no 1-pixel
    // fringe trails without letting far background glass poison nearer opaque silhouettes.
    float2 drawn_off = -resolve->jitter * float2(resolve->drawn_size) * 0.5;
    Neighborhood n;
    // How near this frame's samples landed, and how near a frame's do on average: 1 at the view's
    // size.
    float confidence = 1.0;
    float usual = 1.0;
    if (SCALED) {
        n = around_scaled(under, tc, depths, q, per_drawn, last, drawn_off, min_cov_depth);
        confidence = min(n.weights, 1.0);
        usual = CONFIDENCE * per_shown.x * per_shown.y;
    } else {
        n = around(at, tc, depths, last, drawn_off, min_cov_depth);
    }
    float covered = n.covered;
    float3 mean = n.sum / 9.0;
    float3 deviation = sqrt(max(n.squares / 9.0 - mean * mean, 0.0));
    float3 current = n.current / n.weights;
    // Always include this frame's own filtered sample `current` (which lies strictly inside
    // `[n.least, n.most]`) so a 1-pixel thin bar or specular point (> 1.25 sigma from its 3x3
    // mean) is not clipped away and made to strobe against its neighbors.
    float3 least = min(max(n.least, mean - SPREAD * deviation), current);
    float3 most = max(min(n.most, mean + SPREAD * deviation), current);
    float nearest = n.nearest;
    int2 near = n.near;
    // A cut's first frame as drawn; what a view uncovers later, filtered, as the frames after it are
    // (scaled, both refine via Catmull-Rom below).
    float3 resolved = resolve->history == 0u ? weighed(finite(drawn.rgb)) : current;
    // The history, where taken, and what it weighs beside this frame's confidence; this frame's
    // share once the history is as long as it gets; and whether the pixel stood still.
    bool taken = false;
    float3 history = float3(0.0);
    float weight = 0.0;
    float share = 1.0;
    bool still = false;
    float4 flicker = float4(current.x, 0.0, 0.0, 0.0);
    float2 from = float2(0.0);
    uint nb_count = 0u;
    float ev1 = 0.0;
    float ev2 = 0.0;
    float nb_swing = 0.0;
    float nb_tried = 0.0;
    if (resolve->history != 0u) {
        // The nearest pixel's motion, back to where the history is, at the view's size.
        float4 before;
        float2 motion = moved_on_screen(resolve, near, nearest, before);
        float2 size = float2(resolve->size);
        float2 pixel_uv = (float2(at) + 0.5) / size;
        // How far apart in pixels the motions inside a rim are, and the rim's in place of them.
        float bent = 0.0;
        if (any(n.at_rim != near)) {
            float4 before_rim;
            float2 at_rim = moved_on_screen(resolve, n.at_rim, n.rim, before_rim);
            float2 apart = at_rim - motion;
            float pixels = length(apart * size * 0.5);
            if (pixels > BENT_LEAST && pixels < BENT_FARTHEST) {
                bent = pixels;
                motion = at_rim + apart * RIM_AHEAD;
                before = before_rim;
            }
        }
        float2 uv = pixel_uv - motion * 0.5;
        bool in_bounds = before.w > 0.0 && all(uv >= 0.0) && all(uv <= 1.0);
        if (in_bounds) {
            bool disoccluded = false;
            if (resolve->prev_depth != 0u) {
                Texture2D prev_depths = textures[resolve->prev_depth];
                float expected_z = before.z / before.w;
                float2 prev_size = float2(resolve->previous_drawn_size);
                float2 prev_drawn_off = -resolve->prev_jitter * prev_size * 0.5;
                float2 prev_q = uv * prev_size - prev_drawn_off;
                // The 2 by 2 pixels round it, gathered from the corner they share. The image is as big
                // as the most the view is drawn at, and what's past `prev_size` in it is older.
                float2 shared = floor(prev_q + 0.5);
                float2 corner = clamp(shared, float2(0.0), prev_size - 1.0);
                uint2 held;
                prev_depths.GetDimensions(held.x, held.y);
                // Not every device filters depth, so by a sampler that doesn't.
                float4 behind = prev_depths.GatherRed(samplers[NEAREST_CLAMP], corner / float2(held));
                // Past the far edges, only the last column or row is round it.
                if (shared.x >= prev_size.x) {
                    behind.wx = behind.zy;
                }
                if (shared.y >= prev_size.y) {
                    behind.wz = behind.xy;
                }
                float d_min = min(min(behind.x, behind.y), min(behind.z, behind.w));
                float tol = max(0.05 * expected_z, 1.0e-3) + 2.0 * (dz_x + dz_y);
                disoccluded = d_min > expected_z + tol;
            }
            if (!disoccluded) {
                float4 sampled = catmull_rom(textures[resolve->history], uv, size);
                history = weighed(sampled.rgb * resolve->history_scale);
                if (!any(isnan(history))) {
                    float pixels = length(motion * size * 0.5);
                    taken = true;
                    still = max(pixels, bent) <= STILL;
                    weight = sampled.a >= 1.0 ? sampled.a - 1.0 : LONG;
                    share = lerp(CURRENT_STILL, CURRENT_MOVED, saturate(pixels));
                    share = max(share, min(bent * BENT_SHARE, BENT_MOST));
                    from = uv;
                    float4 left =
                        textures[resolve->flicker].SampleLevel(samplers[LINEAR_CLAMP], uv, 0.0);
                    if (all(isfinite(left))) {
                        flicker = rescale_flicker(left, resolve->history_scale);
                    }
                }
            }
        }
        if (covered == 0.0) {
            Texture2D flicker_tex = textures[resolve->flicker];
            SamplerState clamp_ = samplers[LINEAR_CLAMP];
            float2 nb_center = in_bounds ? uv : pixel_uv;
            float2 inv_size = 1.0 / size;
            float2 nb_offs[4] = {
                float2(-inv_size.x, 0.0),
                float2(inv_size.x, 0.0),
                float2(0.0, -inv_size.y),
                float2(0.0, inv_size.y),
            };
            float nb_depths[4] = { d_l, d_r, d_u, d_d };
            float nb_swing_sum = 0.0;
            float nb_tried_sum = 0.0;
            float nb_weight_sum = 0.0;
            float4 nbs[4];
            [ForceUnroll]
            for (uint k = 0u; k < 4u; k++) {
                nbs[k] = flicker_tex.SampleLevel(clamp_, nb_center + nb_offs[k], 0.0);
            }
            // Few pixels have a neighbor that flickers.
            if (max(max(nbs[0].w, nbs[1].w), max(nbs[2].w, nbs[3].w)) >= FLICKERS_FROM) {
                [ForceUnroll]
                for (uint k = 0u; k < 4u; k++) {
                    float2 nb_uv = nb_center + nb_offs[k];
                    if (all(nb_uv >= 0.0) && all(nb_uv <= 1.0)
                        && abs(nb_depths[k] - d_c) <= nb_depth_tol) {
                        float4 nb = nbs[k];
                        if (all(isfinite(nb)) && nb.w >= FLICKERS_FROM) {
                            nb = rescale_flicker(nb, resolve->history_scale);
                            float ev = nb.w;
                            if (ev >= ev1) {
                                ev2 = ev1;
                                ev1 = ev;
                            } else if (ev > ev2) {
                                ev2 = ev;
                            }
                            nb_swing_sum += nb.z * ev;
                            nb_tried_sum += nb.x * ev;
                            nb_weight_sum += ev;
                            nb_count += 1u;
                        }
                    }
                }
            }
            // Where the view uncovered the pixel in the last few frames, its neighbors may be cold
            // too, so it reaches 2-3 pixels along the same depth surface for strongly confirmed
            // flickering ones (`ev >= FLICKERS_BY`). Looking round every calm pixel took a quarter
            // of the resolve.
            if (nb_count < 2u && !SCALED && weight < SHORT) {
                int2 view_max = int2(resolve->size) - 1;
                int2 ext_dirs[4] = { int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1) };
                [ForceUnroll]
                for (uint step = 2u; step <= 3u; step++) {
                    if (nb_count >= 2u) {
                        break;
                    }
                    [ForceUnroll]
                    for (uint k = 0u; k < 4u; k++) {
                        int2 at = int2(pixel.xy) + ext_dirs[k] * int(step);
                        if (any(at < 0) || any(at > view_max)) {
                            continue;
                        }
                        float d_ext = textures[resolve->depth].Load(int3(at, 0)).r;
                        if (abs(d_ext - d_c) > nb_depth_tol) {
                            continue;
                        }
                        float2 ext_uv = nb_center + nb_offs[k] * float(step);
                        if (any(ext_uv < 0.0) || any(ext_uv > 1.0)) {
                            continue;
                        }
                        float4 nb = flicker_tex.SampleLevel(clamp_, ext_uv, 0.0);
                        if (all(isfinite(nb)) && nb.w >= FLICKERS_BY) {
                            nb = rescale_flicker(nb, resolve->history_scale);
                            float ev = nb.w;
                            if (ev >= ev1) {
                                ev2 = ev1;
                                ev1 = ev;
                            } else if (ev > ev2) {
                                ev2 = ev;
                            }
                            nb_swing_sum += nb.z * ev;
                            nb_tried_sum += nb.x * ev;
                            nb_weight_sum += ev;
                            nb_count += 1u;
                        }
                    }
                }
            }
            if (nb_weight_sum > 0.0) {
                nb_swing = nb_swing_sum / nb_weight_sum;
                nb_tried = nb_tried_sum / nb_weight_sum;
            }
        }
    }
    // What each offset drew: this one's, against the cycle before, where the pixel stood still;
    // where it moved, none of the others', which drew another point. A still pixel this offset
    // draws otherwise changed. Each `rgba32ui` image packs 8 phases (2 half-floats per channel);
    // `seen_images` is 1, 2, or 4 for 8, 16, or 32 offsets. A still pixel reads all active images
    // and writes only the image holding this offset (or all images when exposure changed); a moving
    // or disoccluded pixel reads none and clears all active images while storing `-drew` at `phase`.
    // So does each pixel of a view that's drawn at another size, whose offsets draw other points.
    uint3 to = uint3(pixel.xy, 0);
    uint seen_images = resolve->offsets / 8u;
    uint phase = resolve->phase;
    uint phase_img = phase >> 3u;
    uint phase_ch = (phase >> 1u) & 3u;
    uint phase_hi = phase & 1u;
    float drew = max(current.x, 0.0) + KEPT_BLACK;
    float lean = dot(LEAN, current.yz);
    uint lean_bit = phase_hi == 0u ? 0x4000u : 0x40000000u;
    bool changed = false;
    float changed_delta = 0.0;
    float changed_tol = 0.0;
    // Whether every offset drew it as a cycle before, how many matched, how many drew it since it
    // came to rest, their mean, and how far apart the least and most of them lie.
    bool repeats = false;
    uint matched = 0u;
    uint known = 0u;
    float mean_drawn = 0.0;
    float apart_drawn = 0.0;
    if (still && resolve->resized != 0u) {
        bool rescaled = resolve->history_scale != 1.0;
        // Evaluate this frame's phase slot first so any change negates other positive slots across
        // all `seen_images` in the same pass, preserving their magnitudes while resetting `matched`
        // cleanly to 0.
        uint4 phase_raw = storage_u32[resolve->seen[phase_img]][to];
        uint phase_word = phase_ch == 0u ? phase_raw.x
            : (phase_ch == 1u ? phase_raw.y : (phase_ch == 2u ? phase_raw.z : phase_raw.w));
        float2 phase_pair = unpack_seen(phase_word);
        if (rescaled) {
            phase_pair = relit_seen(phase_pair, resolve->history_scale);
        }
        float before = abs(phase_hi == 0u ? phase_pair.x : phase_pair.y);
        float delta = abs(before - drew);
        if (((phase_word & lean_bit) != 0u) != (lean > 0.0)) {
            delta = max(delta, abs(lean));
        }
        float tol = TOLD * max(drew, 0.01);
        bool same = before != 0.0 && delta <= tol;
        changed = before != 0.0 && delta > tol;
        changed_delta = delta;
        changed_tol = tol;
        // Allow `TOLD` (2%, floored at 0.01 weighed luma) between cycles so continuous exposure
        // ramps (fp16 rescaling + Jensen gap) and SSR reading converging history keep `repeats`
        // locked while real scene changes still break it immediately.
        float weighted_sum = 0.0;
        float weight_total = 0.0;
        float least_drawn = drew;
        float most_drawn = drew;
        for (uint img = 0u; img < seen_images; img++) {
            uint seen_slot = resolve->seen[img];
            uint4 raw = (img == phase_img) ? phase_raw : storage_u32[seen_slot][to];
            uint4 packed_out = raw;
            uint base = img << 3u;
            [ForceUnroll]
            for (uint ch = 0u; ch < 4u; ch++) {
                uint word = ch == 0u ? raw.x : (ch == 1u ? raw.y : (ch == 2u ? raw.z : raw.w));
                float2 pair = unpack_seen(word);
                uint leans = word & LEANS;
                if (rescaled) {
                    pair = relit_seen(pair, resolve->history_scale);
                }
                if (changed) {
                    pair = -abs(pair);
                }
                if (img == phase_img && ch == phase_ch) {
                    float now = same ? drew : -drew;
                    leans = (leans & ~lean_bit) | (lean > 0.0 ? lean_bit : 0u);
                    if (phase_hi == 0u) {
                        pair.x = now;
                    } else {
                        pair.y = now;
                    }
                }
                if (rescaled || changed || (img == phase_img && ch == phase_ch)) {
                    uint packed = pack_seen(pair) | leans;
                    if (ch == 0u) {
                        packed_out.x = packed;
                    } else if (ch == 1u) {
                        packed_out.y = packed;
                    } else if (ch == 2u) {
                        packed_out.z = packed;
                    } else {
                        packed_out.w = packed;
                    }
                }
                matched += uint(pair.x > 0.0) + uint(pair.y > 0.0);
                known += uint(pair.x != 0.0) + uint(pair.y != 0.0);
                least_drawn = min(least_drawn, min(abs(pair.x), abs(pair.y)));
                most_drawn = max(most_drawn, max(abs(pair.x), abs(pair.y)));
                if (SCALED) {
                    // Only a pixel whose offsets are all known shows their mean.
                    if (known == base + 2u * ch + 2u) {
                        // Each offset weighed by how near its samples land, or the mean blurs to
                        // the drawn pixels' sharpness.
                        uint k0 = base + (ch << 1u);
                        float c0 = offset_confidence(q, k0, per_drawn);
                        float c1 = offset_confidence(q, k0 + 1u, per_drawn);
                        weighted_sum += abs(pair.x) * c0 + abs(pair.y) * c1;
                        weight_total += c0 + c1;
                    }
                } else {
                    weighted_sum += abs(pair.x) + abs(pair.y);
                }
            }
            if (rescaled || changed || img == phase_img) {
                storage_u32[seen_slot][to] = packed_out;
            }
        }
        // An offset matches a cycle after it first drew the pixel at rest. So once the camera has
        // stood still for a cycle, a pixel that matched each time it could hasn't changed since, and
        // counts as repeating already. Waiting for the last match, the clip would throw out what's
        // thinner than a pixel for that cycle.
        uint could_match = resolve->offsets;
        if (resolve->stopped + 1u >= resolve->offsets) {
            could_match = min(resolve->stopped + 1u - resolve->offsets, resolve->offsets);
        }
        repeats = !changed && known == resolve->offsets && matched >= could_match;
        if (SCALED) {
            mean_drawn = weighted_sum / max(weight_total, 1.0e-30) - KEPT_BLACK;
        } else {
            mean_drawn = (weighted_sum - float(resolve->offsets) * KEPT_BLACK)
                / float(resolve->offsets);
        }
        apart_drawn = most_drawn - least_drawn;
    } else {
        uint word_here = pack_seen(phase_hi == 0u ? float2(-drew, 0.0) : float2(0.0, -drew))
            | (lean > 0.0 ? lean_bit : 0u);
        uint4 cleared = uint4(0u, 0u, 0u, 0u);
        uint4 drawn_here = uint4(
            phase_ch == 0u ? word_here : 0u,
            phase_ch == 1u ? word_here : 0u,
            phase_ch == 2u ? word_here : 0u,
            phase_ch == 3u ? word_here : 0u
        );
        for (uint img = 0u; img < seen_images; img++) {
            storage_u32[resolve->seen[img]][to] = img == phase_img ? drawn_here : cleared;
        }
    }
    if (taken && covered > 0.0) {
        // Ease untracked reactive coverage down smoothly across Cycle 2 as offsets confirm instead
        // of dropping abruptly when the last offset locks; any change resets `matched` to 0 so
        // moving blended objects and animating sprites stay at full `CURRENT_COVERED`.
        float reactive_covered =
            (still && !changed) ? covered * (1.0 - float(matched) / float(resolve->offsets)) : covered;
        share = max(share, CURRENT_COVERED * reactive_covered);
    }
    // The flicker test's luminance resolve: what it held, clamped to the 3 by 3 pixels, then
    // `TRIED` of the way to this frame's, as far as this frame's samples landed near.
    if (!taken && covered == 0.0 && nb_count >= 2u) {
        // Seed `tried` near the same-surface flickering neighbors' mean (clamped to the current
        // 3x3 luminance range) so a newly uncovered pixel doesn't start on a 1-frame outlier and
        // wait 10+ frames for `unsettled` to flip sign.
        flicker.x = clamp(nb_tried, least.x, most.x);
    }
    float tried = clamp(flicker.x, least.x, most.x);
    float push = tried - flicker.x;
    float pull = confidence / (confidence + weight_at(TRIED, usual)) * (current.x - tried);
    // How much of the push takes back what the frames' colors put in, which is flicker, and how
    // much doesn't, which is change; neither under `TOLD`. A still pixel that changed doesn't
    // flicker, whatever the clamp does.
    float told = TOLD * (tried + KEPT_BLACK);
    float undone = push * flicker.y < 0.0 ? min(abs(push), abs(flicker.y)) : 0.0;
    float unexplained = abs(push) - undone;
    float evidence = flicker.w * EVIDENCE_FADES;
    float cold_ref_swing =
        (flicker.w <= NEIGHBOR_PRIME_CAP && nb_count >= 2u) ? abs(nb_swing) : 0.0;
    float ref_swing = max(abs(flicker.z), cold_ref_swing);
    if (unexplained > told) {
        evidence *= saturate(1.0 - unexplained / (CHANGE * ref_swing + told));
    }
    if (undone > told) {
        evidence = min(evidence + EVIDENCE_GAIN * undone / abs(flicker.y), EVIDENCE_MOST);
    }
    if (changed) {
        // Scale flicker evidence down by how large the cycle-to-cycle change is relative to the
        // tracked sub-pixel swing: real scene changes (such as blinking geometry or passing
        // objects, whose delta is ~4x `swing`) wipe evidence to 0, while tiny SSR or bounce
        // settling ripples keep existing flicker protection intact instead of causing 1-frame clip
        // crashes.
        evidence *= saturate(1.0 - changed_delta / (CHANGE * abs(flicker.z) + changed_tol));
    }
    if (covered > 0.0) {
        evidence = 0.0;
    }
    float swing = flicker.z * SWING_FADES;
    if (undone > abs(swing)) {
        swing = sign(push) * undone;
    }
    if (!changed && covered == 0.0 && nb_count >= 2u) {
        // Cold / disoccluded priming: pre-charge up to `FLICKERS_FROM` without activating alone,
        // letting the initial half-cycle push explained by flickering same-surface neighbors
        // survive until a local reversal confirms flicker.
        if (unexplained <= told || (flicker.w <= NEIGHBOR_PRIME_CAP && unexplained <= CHANGE * abs(nb_swing) + told)) {
            evidence = max(evidence, min(ev2 * 0.5, NEIGHBOR_PRIME_CAP));
        }
        // Confirmed-flicker consensus boost once a local reversal confirms ongoing flicker.
        if (taken && !still && unexplained <= told && undone > told) {
            float consensus = saturate((ev2 - FLICKERS_FROM) / (FLICKERS_BY - FLICKERS_FROM));
            evidence = min(evidence + NEIGHBOR_BOOST * consensus, EVIDENCE_MOST);
            if (push != 0.0 && abs(swing) < abs(nb_swing) && sign(push) == sign(nb_swing)) {
                swing = lerp(swing, nb_swing, 0.5);
            }
        }
    }
    float unsettled = (flicker.y + sign(push) * undone) * UNSETTLED_FADES + pull;
    storage[resolve->flickers][to] = float4(tried + pull, unsettled, swing, evidence);
    // How far the pixel is taken to flicker, from 0 to 1.
    float flickers = saturate((evidence - FLICKERS_FROM) / (FLICKERS_BY - FLICKERS_FROM));
    if (still && known < resolve->offsets && resolve->resized >= resolve->offsets) {
        // A pixel come to rest takes an equal share of each frame of its first cycle since, which
        // the offsets it knows count. One with evidence of flicker holds its mean already, and the
        // clip would strobe what a large share put in. One that knows few because the view's drawn
        // size changed holds a mean too.
        float steady = 1.0 - saturate(evidence / FLICKERS_FROM);
        share = max(share, steady / (float(known) + RESTED));
    }
    if (taken) {
        // What flickers keeps as many samples as at the view's size, not as many frames.
        float lasting = lerp(usual, 1.0, flickers);
        weight = min(weight, weight_at(share, lasting));
        if (repeats) {
            float2 beside = n.most.yz - n.least.yz;
            float apart = max(apart_drawn, max(beside.x, beside.y));
            float following = clamp(CURRENT_STILL * HUE_APART * history.x / max(apart, 1.0e-6),
                                    CURRENT_REPEATS, CURRENT_STILL);
            float2 hue = lerp(history.yz, current.yz,
                              confidence / (confidence + weight_at(following, usual)));
            resolved = float3(lerp(history.x, mean_drawn, CURRENT_STILL), hue);
        } else {
            float3 kept = clipped(history, least, most, n.rgb_least, n.rgb_most);
            if (flickers > 0.0) {
                // Luminance past the 3 by 3 pixels on the side the clamp pushed from, no further
                // than the frames drew, with symmetric chroma widening clamped to the exact
                // non-negative RGB cone (`-Y <= Cg <= Y`, `|Co| <= Y - Cg`). Half Catmull-Rom,
                // half bilinear: unclipped, the sharp filter alone darkens a lone line frame by
                // frame, and bilinear fades it.
                float3 plain = textures[resolve->history]
                    .SampleLevel(samplers[LINEAR_CLAMP], from, 0.0).rgb;
                float3 smooth = weighed(plain * resolve->history_scale);
                float3 mixed = 0.5 * (history + smooth);
                // What they drew: the swing, over the most of a frame that the test takes.
                float past = abs(swing) * (1.0 + weight_at(TRIED, usual));
                float wide_y = clamp(mixed.x, least.x - (swing > 0.0 ? past : 0.0),
                                     most.x + (swing < 0.0 ? past : 0.0));
                float wide_cg =
                    clamp(clamp(mixed.z, least.z - past, most.z + past), -wide_y, wide_y);
                float co_lim = max(wide_y - wide_cg, 0.0);
                float wide_co = clamp(clamp(mixed.y, least.y - 2.0 * past, most.y + 2.0 * past),
                                      -co_lim, co_lim);
                kept = lerp(kept, float3(wide_y, wide_co, wide_cg), flickers);
            }
            float settled = saturate((evidence - FLICKERS_BY) / (SETTLED_BY - FLICKERS_BY));
            float mature = saturate((evidence - SETTLED_BY) / (MATURE_BY - SETTLED_BY));
            float swing_rel =
                saturate(abs(swing) / max(SWING_STRONG * (tried + KEPT_BLACK), 1.0e-4));
            float flicker_floor = lerp(CURRENT_FLICKERS, CURRENT_FLICKERS_MIN, swing_rel * mature);
            float taking = confidence / (confidence + weight);
            float flickering = confidence / (confidence + weight_at(flicker_floor, lasting));
            taking = lerp(taking, min(taking, flickering), settled);
            resolved = lerp(kept, current, taking);
        }
    } else if (SCALED) {
        // Cut or disoccluded pixel under TAAU: filter the drawn colors in `weighed` space by the
        // 12-tap (4x4 less corners) Catmull-Rom kernel at the jittered sample position, clamped to
        // the 2 by 2 nearest drawn texels so cuts aren't blocky and HDR edges don't bloom or ring.
        float2 sample_pos = q - drawn_off;
        float2 base = floor(sample_pos - 0.5);
        float2 f = sample_pos - (base + 0.5);
        float2 f2 = f * f;
        float2 f3 = f2 * f;
        float2 w0 = f2 - 0.5 * (f3 + f);
        float2 w1 = 1.5 * f3 - 2.5 * f2 + 1.0;
        float2 w3 = 0.5 * (f3 - f2);
        float2 w2 = 1.0 - w0 - w1 - w3;
        float wx[4] = { w0.x, w1.x, w2.x, w3.x };
        float wy[4] = { w0.y, w1.y, w2.y, w3.y };
        int2 origin = int2(base) - 1;
        float3 sum = float3(0.0);
        float total = 0.0;
        float3 least2 = float3(1.0e9);
        float3 most2 = float3(-1.0e9);
        [ForceUnroll]
        for (int iy = 0; iy < 4; iy++) {
            [ForceUnroll]
            for (int ix = 0; ix < 4; ix++) {
                if ((ix == 0 || ix == 3) && (iy == 0 || iy == 3)) {
                    continue;
                }
                int2 texel = clamp(origin + int2(ix, iy), int2(0, 0), last);
                float3 wcol = weighed(finite(colors.Load(int3(texel, 0)).rgb));
                float w = wx[ix] * wy[iy];
                sum += wcol * w;
                total += w;
                if (ix >= 1 && ix <= 2 && iy >= 1 && iy <= 2) {
                    least2 = min(least2, wcol);
                    most2 = max(most2, wcol);
                }
            }
        }
        resolved = clamp(sum / total, least2, most2);
    }
    // Within a half float: unweighing a saturated color near the weighing's limit can pass it.
    float3 light = rounded(finite(unweighed(resolved)), pixel.xy, resolve->noise);
    // An opaque pixel keeps its history's weight in alpha, past 1. What shows the view takes no more
    // than 1 of it. Blending over what's opaque can leave a few half floats' steps under 1.
    float4 color = float4(light, drawn.a >= 0.99 ? 1.0 + weight + confidence : drawn.a);
    storage[resolve->target][to] = color;
    if (resolve->writes_resolved != 0) {
        storage[resolve->resolved][to] = color;
    }
}
