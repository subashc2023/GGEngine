// The view's high dynamic range colors, mapped by a tonemapper, a pixel each, with the canvas laid
// over them, onto the view's image, or the frame's output where the view shows. The canvas isn't
// tonemapped, so a game's UI shows its colors as given.
//
// - Sharpening first, where the upscale pass drew the view's colors (`sharpened`).
// - Then bloom, where bloom.slang's last pass doesn't run: the view's light lerps toward the
//   bloom's first level, as that pass would lerp it.
// - Then color grading, where `grading` isn't zero: loaded from the frame's arena and applied
//   before tonemapping so the canvas isn't graded (`color_grading.slang`).
// - Light: 1 is SDR's white. An SDR target ends there. An HDR one ends at `headroom`, which the
//   tonemappers roll highlights off to instead. Below that roll-off, both show the same light.
// - The canvas's light past 1 shows in an HDR target, past `headroom` too: up to 10,000 nits, where
//   the display clips it. A picture to set the peak by needs light brighter than the peak.
// - Then what the player set, for view and canvas alike: colors shifted for color blindness, and
//   brightness. Each keeps black at 0 exactly, and changes nothing unset.
// - Then dithering against banding in the target's bits. Any tonemapper but none dithers the whole
//   view. Under none, the view is dithered only where the canvas covers it partly or it's blurred.
//   Where the canvas covers it whole, the dither leaves colors of the target's own steps alone. So
//   pixel art and flat UI keep their exact colors, and a page's own shades have no bands.

#include "common.slang"
#include "color_grading.slang"
#include "fullscreen.slang"
#include "output.slang"

[[vk::binding(0, 0)]] Texture2D textures[];
[[vk::binding(1, 0)]] SamplerState samplers[];

struct Push {
    // The view's top left in the target, in pixels.
    uint2 origin;
    // The view's colors in the bindless set, or `NO_IMAGE` when drawing the canvas without a world.
    uint image;
    // `Tonemapper::index` in src/tonemap.rs.
    uint tonemapper;
    // The canvas's colors in the bindless set, or `NO_CANVAS`. Their alpha is the share of the view
    // that shows through them.
    uint canvas;
    // Whether the view is blurred, which makes gradients under any tonemapper.
    uint blurred;
    // The target's color space, and what it shows SDR's white at, as output.slang takes them.
    uint space;
    float white;
    // The target's brightest light, with SDR's white at 1: 1 for an SDR target.
    float headroom;
    // What the player's brightness raises each color's brightest channel to the power of.
    float exponent;
    // `ColorVision::index` in src/display.rs.
    uint color_vision;
    // The bloom's first level in the bindless set, or `NO_BLOOM`; its size; and how far the view's
    // light goes toward it.
    uint bloom;
    uint2 bloom_size;
    float bloom_share;
    // How far the view's colors are sharpened, from 0 to 1 of RCAS's most. 0 leaves them as drawn.
    float sharpness;
    // 16-byte-aligned device address of `ColorGrading` (low, high), or `uint2(0, 0)` when
    // ungraded.
    uint2 grading;
};
[[vk::push_constant]] ConstantBuffer<Push> push;

static const uint PBR_NEUTRAL = 0;
static const uint ACES = 1;
static const uint AGX = 2;
static const uint PHOTOGRAPHIC = 3;
static const uint NONE = 4;

// No view image: `NO_IMAGE` in src/tonemap.rs.
static const uint NO_IMAGE = 0xFFFFFFFFu;

// No canvas: `NO_CANVAS` in src/tonemap.rs.
static const uint NO_CANVAS = 0xFFFFFFFFu;

// No bloom to blend in: `NO_BLOOM` in src/tonemap.rs.
static const uint NO_BLOOM = 0xFFFFFFFFu;

// The bloom's first level's bilinear tap at `at`, in its texels from its top left: what
// tent.slang's `tent` reads.
float3 sampled(float2 at) {
    float2 uv = at / float2(push.bloom_size);
    return textures[push.bloom].SampleLevel(samplers[LINEAR_CLAMP], uv, 0.0).rgb;
}

#include "tent.slang"

// A tonemapper's curve past its knee, for an HDR target, and for SDR's too in `photographic`: from
// the curve's value there, `at`, along its `slope` there, rolling off to `headroom` as light grows
// without end. `past` is how far the light is past the knee.
float3 shoulder(float3 past, float at, float slope) {
    float3 risen = slope * past;
    return at + risen / (1.0 + risen / (push.headroom - at));
}

// Khronos PBR Neutral, as Khronos's reference gives it, for colors not negative:
// https://github.com/KhronosGroup/ToneMapping/blob/main/PBR_Neutral/pbrNeutral.glsl
// Its roll-off ends at `headroom` in place of 1, from the same start.
float3 pbr_neutral(float3 color) {
    const float START_COMPRESSION = 0.8 - 0.04;
    const float DESATURATION = 0.15;
    float x = min(color.r, min(color.g, color.b));
    float offset = x < 0.08 ? x - 6.25 * x * x : 0.04;
    color -= offset;
    float peak = max(color.r, max(color.g, color.b));
    if (peak < START_COMPRESSION) {
        return color;
    }
    float d = push.headroom - START_COMPRESSION;
    float new_peak = push.headroom - d * d / (peak + d - START_COMPRESSION);
    color *= new_peak / peak;
    float g = 1.0 - 1.0 / (DESATURATION * (peak - new_peak) + 1.0);
    return lerp(color, float3(new_peak), g);
}

// ACES, as Stephen Hill fitted it, from MJP's and David Neubelt's Baking Lab, under the MIT
// license: https://github.com/TheRealMJP/BakingLab/blob/master/BakingLab/ACES.hlsl
// sRGB to XYZ, D65 to D60, to AP1, and the RRT's saturation.
static const float3x3 ACES_INPUT = float3x3(
    0.59719, 0.35458, 0.04823,
    0.07600, 0.90834, 0.01566,
    0.02840, 0.13383, 0.83777);
// The ODT's saturation, to XYZ, D60 to D65, and to sRGB.
static const float3x3 ACES_OUTPUT = float3x3(
    1.60475, -0.53108, -0.07367,
    -0.10208, 1.10813, -0.00605,
    -0.00327, -0.07276, 1.07602);

// What light is brightened by first, as three.js does for the same fit: 0.18 then shows as 0.21, as
// AgX shows it, where the fit alone shows it as 0.11.
static const float ACES_LIFT = 1.0 / 0.6;

// The fit at 1, its knee in HDR, and its slope there.
static const float ACES_AT_KNEE = 0.6191154;
static const float ACES_KNEE_SLOPE = 0.3253934;

float3 aces(float3 color) {
    color = mul(ACES_INPUT, color * ACES_LIFT);
    // The RRT and ODT, fitted.
    float3 a = color * (color + 0.0245786) - 0.000090537;
    float3 b = color * (0.983729 * color + 0.4329510) + 0.238081;
    float3 mapped = a / b;
    if (push.headroom > 1.0) {
        mapped = select(color > 1.0, shoulder(color - 1.0, ACES_AT_KNEE, ACES_KNEE_SLOPE), mapped);
    }
    return clamp(mul(ACES_OUTPUT, mapped), 0.0, push.headroom);
}

// AgX, as three.js has it, under the MIT license, after Filament's, which follows Blender's, in
// Rec. 2020's primaries:
// https://github.com/mrdoob/three.js/blob/dev/src/renderers/shaders/ShaderChunk/tonemapping_pars_fragment.glsl.js
// GLSL builds matrices from columns, which `mul(color, m)` takes these rows as.
static const float3x3 SRGB_TO_REC2020 = float3x3(
    0.6274, 0.0691, 0.0164,
    0.3293, 0.9195, 0.0880,
    0.0433, 0.0113, 0.8956);
static const float3x3 REC2020_TO_SRGB = float3x3(
    1.6605, -0.1246, -0.0182,
    -0.5876, 1.1329, -0.1006,
    -0.0728, -0.0083, 1.1187);
static const float3x3 AGX_INSET = float3x3(
    0.856627153315983, 0.137318972929847, 0.11189821299995,
    0.0951212405381588, 0.761241990602591, 0.0767994186031903,
    0.0482516061458583, 0.101439036467562, 0.811302368396859);
static const float3x3 AGX_OUTSET = float3x3(
    1.1271005818144368, -0.1413297634984383, -0.14132976349843826,
    -0.11060664309660323, 1.157823702216272, -0.11060664309660294,
    -0.016493938717834573, -0.016493938717834257, 1.2519364065950405);
// The log2 of middle gray, 0.18, times 2 to the -10 and to the 6.5.
static const float AGX_MIN_EV = -12.47393;
static const float AGX_MAX_EV = 4.026069;
// The light the sigmoid gives at 1, its knee in HDR, and its slope there, in light.
static const float AGX_AT_KNEE = 0.5901593;
static const float AGX_KNEE_SLOPE = 0.2362235;

float3 agx(float3 color) {
    color = mul(color, SRGB_TO_REC2020);
    color = mul(color, AGX_INSET);
    float3 light = color;
    // In log2, from 1e-10, as 0 has none.
    color = log2(max(color, 1e-10));
    float3 x = saturate((color - AGX_MIN_EV) / (AGX_MAX_EV - AGX_MIN_EV));
    // The sigmoid, as Benjamin Wrensch approximated it:
    // https://iolite-engine.com/blog_posts/minimal_agx_implementation
    float3 x2 = x * x;
    float3 x4 = x2 * x2;
    color = 15.5 * x4 * x2 - 40.14 * x4 * x + 31.96 * x4 - 6.868 * x2 * x + 0.4298 * x2
        + 0.1191 * x - 0.00232;
    if (push.headroom > 1.0) {
        // Rolled off as light, then encoded again for the outset, which takes encoded colors.
        float3 rolled = shoulder(max(light - 1.0, 0.0), AGX_AT_KNEE, AGX_KNEE_SLOPE);
        color = select(light > 1.0, pow(rolled, 1.0 / 2.2), color);
    }
    color = mul(color, AGX_OUTSET);
    color = pow(max(color, 0.0), 2.2);
    return clamp(mul(color, REC2020_TO_SRGB), 0.0, push.headroom);
}

// A photograph's look, after Gran Turismo 7's tonemapping, which Polyphony Digital published under
// the MIT license, Copyright (c) 2025 Polyphony Digital Inc.:
// https://blog.selfshadow.com/publications/s2025-shading-course/pdi/supplemental/gt7_tone_mapping.cpp
//
// - Shade darkens by a power of 1.28, eased into light as it is by `PHOTO_TOE`. So middle gray shows
//   as it is, and shade keeps its detail.
// - Past `PHOTO_KNEE` light rolls off by `shoulder`. Theirs reaches white at 1.5 times white, and
//   what's brighter loses its detail.
// - A curve on each channel turns hues and grays bright colors. A curve on ICtCp's intensity keeps
//   hues, but bright colors never whiten. So colors are `PHOTO_HUE` of the second, faded to gray as
//   its light passes the peak, and the rest of the first.
//
// Theirs are in units of 100 nits with white at 250, so these are over 2.5.
static const float PHOTO_TOE = 0.2152;
static const float PHOTO_KNEE = 0.444;
static const float PHOTO_HUE = 0.6;
// The share of PQ's 10,000 nits that light of 1 is seen at.
static const float PHOTO_WHITE = 0.025;
// Rec. 2020's primaries to the eye's cones and back, and their light in PQ to ICtCp and back, as
// ITU-R BT.2100 gives them.
static const float3x3 REC2020_TO_LMS = float3x3(
    0.412109375, 0.523925781, 0.063964844,
    0.166748047, 0.720458984, 0.112792969,
    0.024169922, 0.075439453, 0.900390625);
static const float3x3 LMS_TO_REC2020 = float3x3(
    3.436606694, -2.506452119, 0.069845424,
    -0.791329556, 1.983600452, -0.192270896,
    -0.025949900, -0.098913715, 1.124863614);
static const float3x3 LMS_TO_ICTCP = float3x3(
    0.5, 0.5, 0.0,
    1.613769531, -3.323486328, 1.709716797,
    4.378173828, -4.245605469, -0.132568359);
static const float3x3 ICTCP_TO_LMS = float3x3(
    1.0, 0.008609037, 0.111029625,
    1.0, -0.008609037, -0.111029625,
    1.0, 0.560031336, -0.320627175);

float3 ictcp(float3 rec2020) {
    return mul(LMS_TO_ICTCP, pq(mul(REC2020_TO_LMS, rec2020) * PHOTO_WHITE));
}

float3 photographic(float3 color) {
    color = mul(color, SRGB_TO_REC2020);
    float3 toe = PHOTO_TOE * pow(color / PHOTO_TOE, 1.28);
    float3 curved = lerp(toe, color, smoothstep(0.0, PHOTO_TOE, color));
    float3 rolled = shoulder(max(color - PHOTO_KNEE, 0.0), PHOTO_KNEE, 1.0);
    curved = select(color > PHOTO_KNEE, rolled, curved);
    float3 seen = ictcp(color);
    // The peak is gray, so its intensity is any channel's.
    float peak = pq(float3(push.headroom * PHOTO_WHITE)).x;
    float chroma = 1.0 - smoothstep(0.98, 1.16, seen.x / peak);
    float3 encoded = mul(ICTCP_TO_LMS, float3(ictcp(curved).x, seen.yz * chroma));
    float3 p = pow(max(encoded, 0.0), 1.0 / PQ_M2);
    float3 lms = pow(max(p - PQ_C1, 0.0) / (PQ_C2 - PQ_C3 * p), 1.0 / PQ_M1) / PHOTO_WHITE;
    color = lerp(curved, mul(LMS_TO_REC2020, lms), PHOTO_HUE);
    return clamp(mul(color, REC2020_TO_SRGB), 0.0, push.headroom);
}

// How each kind of color blindness sees linear sRGB, all of it: severity 1.0's matrices of Machado,
// Oliveira and Fernandes, "A Physiologically-based Model for Simulation of Color Vision
// Deficiency", 2009.
static const float3x3 PROTANOPIA_SEES = float3x3(
    0.152286, 1.052583, -0.204868,
    0.114503, 0.786281, 0.099216,
    -0.003882, -0.048116, 1.051998);
static const float3x3 DEUTERANOPIA_SEES = float3x3(
    0.367322, 0.860646, -0.227968,
    0.280085, 0.672501, 0.047413,
    -0.011820, 0.042940, 0.968881);
static const float3x3 TRITANOPIA_SEES = float3x3(
    1.255528, -0.076749, -0.178779,
    -0.078411, 0.930809, 0.147602,
    0.004733, 0.691367, 0.303900);

// Where what's lost goes, to channels the eye still tells apart. Red's and green's is Fidaner, Lin
// and Ozguven's, "Analysis of Color Blindness", 2005. Blue's is the same, with its loss going to
// red and green.
static const float3x3 RED_GREEN_SHIFT = float3x3(
    0.0, 0.0, 0.0,
    0.7, 1.0, 0.0,
    0.7, 0.0, 1.0);
static const float3x3 BLUE_SHIFT = float3x3(
    1.0, 0.0, 0.7,
    0.0, 1.0, 0.7,
    0.0, 0.0, 0.0);

// `ColorVision::index` in src/display.rs.
static const uint VISION_OFF = 0;
static const uint PROTANOPIA = 1;
static const uint DEUTERANOPIA = 2;

float most(float3 color) {
    return max(color.r, max(color.g, color.b));
}

// The most negative lobe of AMD's RCAS, `FSR_RCAS_LIMIT` in ffx_fsr1.h: sharpening past it looks
// unnatural.
static const float RCAS_LIMIT = 0.25 - 1.0 / 16.0;

// Light from 0 up, compressed into 0 to 1 for RCAS, which takes colors there: scaled by
// 1 / (1 + its brightest channel), as TAA weighs colors. `expanded` takes it back.
float3 compressed(float3 color) {
    return color / (1.0 + most(color));
}

float3 expanded(float3 color) {
    return color / (1.0 - most(color));
}

// The view's color at `pixel`, compressed. Pixels past its edges take the edge's.
float3 compressed_at(Texture2D view, int2 pixel, int2 last) {
    return compressed(finite(view.Load(int3(clamp(pixel, int2(0, 0), last), 0)).rgb));
}

// `center`, the view's color at `pixel`, sharpened from the four pixels beside it by AMD's RCAS
// (`FsrRcasF` in FidelityFX Super Resolution 1's ffx_fsr1.h, under the MIT license):
// https://github.com/GPUOpen-Effects/FidelityFX-FSR/blob/master/ffx-fsr/ffx_fsr1.h
//
// - Each channel's lobe goes only as far as keeps the channel within 0 to 1. So high contrast
//   sharpens less, and a dark side beside a bright one hardly at all. The channels take the
//   weakest of their lobes, so hues hold.
// - Then each channel is clamped to the five pixels' least and most, so an edge gets no halo.
float3 sharpened(int2 pixel, float3 center) {
    Texture2D view = textures[push.image];
    uint2 size;
    view.GetDimensions(size.x, size.y);
    int2 last = int2(size) - 1;
    float3 e = compressed(center);
    float3 b = compressed_at(view, pixel + int2(0, -1), last);
    float3 d = compressed_at(view, pixel + int2(-1, 0), last);
    float3 f = compressed_at(view, pixel + int2(1, 0), last);
    float3 h = compressed_at(view, pixel + int2(0, 1), last);
    float3 ring_low = min(min(b, d), min(f, h));
    float3 ring_high = max(max(b, d), max(f, h));
    float3 low = min(ring_low, e);
    float3 high = max(ring_high, e);
    // RCAS's `hitMin` and `hitMax`: the lobes at which a channel would reach 0 or 1.
    float3 to_black = low / max(4.0 * ring_high, 1.0e-6);
    float3 to_white = (1.0 - high) / (4.0 * ring_low - 4.0);
    float3 lobes = max(-to_black, to_white);
    float lobe = max(-RCAS_LIMIT, min(max(lobes.r, max(lobes.g, lobes.b)), 0.0)) * push.sharpness;
    float3 sharp = (lobe * (b + d + f + h) + e) / (4.0 * lobe + 1.0);
    return finite(expanded(clamp(sharp, low, high)));
}

// `color` daltonized: what the eye loses of it, shifted to channels it tells apart.
float3 told_apart(float3 color) {
    // The matrices keep gray as it is, to within their digits. Taking the gray off first keeps it
    // exactly.
    float3 hue = color - min(color.r, min(color.g, color.b));
    float3 shift;
    if (push.color_vision == PROTANOPIA) {
        shift = mul(RED_GREEN_SHIFT, hue - mul(PROTANOPIA_SEES, hue));
    } else if (push.color_vision == DEUTERANOPIA) {
        shift = mul(RED_GREEN_SHIFT, hue - mul(DEUTERANOPIA_SEES, hue));
    } else {
        shift = mul(BLUE_SHIFT, hue - mul(TRITANOPIA_SEES, hue));
    }
    // No brighter than white, or than it was, so HDR shifts colors as SDR does.
    return clamp(color + shift, 0.0, max(1.0, most(color)));
}

// `color` by the player's brightness: scaled so that its brightest channel is raised to `exponent`.
// 0 and 1 stay, and so does its hue. What's past SDR's white stays too.
float3 brightened(float3 color) {
    float brightest = most(color);
    if (brightest <= 0.0 || brightest >= 1.0) {
        return color;
    }
    return color * pow(brightest, push.exponent - 1.0);
}

[shader("fragment")]
float4 fragment_main(float4 position: SV_Position) : SV_Target {
    // A pixel's position is its center, so its whole part is the pixel's. Pixels count from the
    // view's top left, so the noise is the same in the view's image and in the output.
    int2 pixel = int2(position.xy) - int2(push.origin);
    float4 drawn = push.image == NO_IMAGE
        ? float4(0.0, 0.0, 0.0, 1.0)
        : textures[push.image].Load(int3(pixel, 0));
    // What blends can leave below 0, and the tonemappers would make infinity NaN.
    float3 color = finite(drawn.rgb);
    if (push.sharpness > 0.0 && push.image != NO_IMAGE) {
        color = sharpened(pixel, color);
    }
    if (push.bloom != NO_BLOOM) {
        color = lerp(color, tent(uint2(pixel)), push.bloom_share);
    }
    if (any(push.grading != uint2(0, 0))) {
        ColorGrading g = loadAligned<16>(bit_cast<ColorGrading*>(push.grading));
        color = graded(color, g);
    }
    switch (push.tonemapper) {
    case PBR_NEUTRAL:
        color = pbr_neutral(color);
        break;
    case ACES:
        color = aces(color);
        break;
    case AGX:
        color = agx(color);
        break;
    case PHOTOGRAPHIC:
        color = photographic(color);
        break;
    default:
        // As drawn, as far as the target's light goes: 1 in SDR. HDR shows what's past 1 too.
        color = min(color, push.headroom);
        break;
    }
    float alpha = saturate(drawn.a);
    float through = 1.0;
    if (push.canvas != NO_CANVAS) {
        // In SDR, what's past 1 clamps. In HDR, the canvas's own light past 1 shows, whatever the
        // headroom: scRGB holds it, and PQ ends at 10,000 nits.
        float4 over = textures[push.canvas].Load(int3(pixel, 0));
        through = saturate(over.a);
        float3 laid = max(finite(over.rgb), 0.0);
        color = color * through + laid;
        if (push.space == OUTPUT_SRGB) {
            color = min(color, 1.0);
        }
        alpha = 1.0 - (1.0 - alpha) * through;
    }
    if (push.color_vision != VISION_OFF) {
        color = told_apart(color);
    }
    if (push.exponent != 1.0) {
        color = brightened(color);
    }
    bool dithers = push.tonemapper != NONE || through < 1.0 || push.blurred != 0;
    bool keeps = push.tonemapper == NONE && through == 0.0;
    if (push.space == OUTPUT_SRGB) {
        // Encoded to dither, then decoded for the target to encode again.
        if (dithers) {
            color = srgb_to_linear(dithered(linear_to_srgb(color), uint2(pixel), 255.0, keeps));
        }
        return float4(color, alpha);
    }
    color = output_encoded(color, push.space, push.white);
    // scRGB's floats are finer than a display's steps.
    if (dithers && push.space == OUTPUT_HDR10) {
        color = dithered(color, uint2(pixel), 1023.0, keeps);
    }
    return float4(color, alpha);
}
