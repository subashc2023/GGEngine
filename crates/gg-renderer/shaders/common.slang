// Helpers shaders share. Included where they're used, never compiled alone.

#pragma once

static const float PI = 3.14159265358979;
static const float HALF_PI = 1.57079632679490;
static const float TAU = 6.28318530717959;

// The largest finite half float: the view's colors are half floats.
static const float BRIGHTEST = 65504.0;

// The view-space depth of what's infinitely far, as the sky: past any sample's reach, and far
// enough short of a float's largest that its points and their differences stay finite.
static const float FARTHEST = 1.0e30;

// The alpha beside a normal for the reflections' trace, where the surface shows no reflection: it's
// unlit, a dielectric whose specular is off, or rougher than reflections reach. It's 1 where the
// surface may show one, and 0 where there's no normal.
static const float UNREFLECTING = 0.5;

// Sampler indices in the bindless set: `Sampler::LinearClamp`, `Sampler::NearestClamp`,
// `Sampler::LinearRepeat`, `Sampler::NearestRepeat` and `COMPARISON_SAMPLER` in gg-gpu's bindless.rs.
static const uint LINEAR_CLAMP = 0;
static const uint NEAREST_CLAMP = 1;
static const uint LINEAR_REPEAT = 2;
static const uint NEAREST_REPEAT = 3;
static const uint COMPARISON_SAMPLER = 9;

// Luminance weights: Rec. 709's, the sRGB primaries' own, as ASC CDL's saturation weighs them.
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);

float luminance(float3 color) {
    return dot(color, LUMA);
}

// `color` kept to what the view's colors hold as light: 0 where NaN or below 0, `BRIGHTEST` above
// it, which a shader's float can exceed and round-to-nearest writes as infinity. NaN is told by its
// bits: a driver may fold `isnan` away, as Vulkan lets it assume no float is NaN or infinite.
float3 finite(float3 color) {
    bool3 nan = (asuint(color) & 0x7FFFFFFF) > 0x7F800000;
    return clamp(select(nan, float3(0.0), color), 0.0, BRIGHTEST);
}

// sRGB transfer function for unclamped values in 0 to 1: decoded to linear, and encoded back.
float srgb_to_linear(float c) {
    return c <= 0.04045 ? c / 12.92 : pow((c + 0.055) / 1.055, 2.4);
}

float3 srgb_to_linear(float3 c) {
    return select(c <= 0.04045, c / 12.92, pow((c + 0.055) / 1.055, 2.4));
}

float3 linear_to_srgb(float3 c) {
    return select(c <= 0.0031308, c * 12.92, 1.055 * pow(c, 1.0 / 2.4) - 0.055);
}

// `value`, each channel 0 to 1, as the view's colors hold it for its sRGB image, which the tonemap
// pass writes clamped, to store it as its byte over 255: decoded from sRGB, which the image
// encodes again.
float3 stored_as(float3 value) {
    return srgb_to_linear(saturate(value));
}

// `t` eased from 0 to 1, with no change of slope at either end that an eye finds as a line.
float eased(float t) {
    t = saturate(t);
    return t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
}

// PCG2D, a hash of two numbers into two (Jarzynski and Olano, "Hash Functions for GPU Rendering",
// 2020).
uint2 pcg2d(uint2 v) {
    v = v * 1664525u + 1013904223u;
    v.x += v.y * 1664525u;
    v.y += v.x * 1664525u;
    v = v ^ (v >> 16u);
    v.x += v.y * 1664525u;
    v.y += v.x * 1664525u;
    return v ^ (v >> 16u);
}

// XeGTAO's `HilbertIndex`: pixel `x`, `y`'s place along a Hilbert curve through a 64 by 64 tile.
uint hilbert_index(uint x, uint y) {
    uint index = 0;
    for (uint level = 32; level > 0; level /= 2) {
        uint region_x = (x & level) > 0 ? 1 : 0;
        uint region_y = (y & level) > 0 ? 1 : 0;
        index += level * level * ((3 * region_x) ^ region_y);
        if (region_y == 0) {
            if (region_x == 1) {
                x = 63 - x;
                y = 63 - y;
            }
            uint swapped = x;
            x = y;
            y = swapped;
        }
    }
    return index;
}

// XeGTAO's `SpatioTemporalNoise`: the R2 sequence (Roberts, "The Unreasonable Effectiveness of
// Quasirandom Sequences", 2018) at `pixel`'s place along the Hilbert curve, 288 on for each of the
// 64 frames' noise, `frame`.
float2 noise_at(uint2 pixel, uint frame) {
    uint index = hilbert_index(pixel.x % 64, pixel.y % 64) + 288 * (frame % 64);
    return frac(0.5 + float(index) * float2(0.75487766624669276005, 0.5698402909980532659114));
}

// Turns world direction `way` back into the unturned sky cube's space by `turn = (cos, sin)` of
// `SkyImage::rotation` about +Y (R_y(-theta)).
float3 sky_way(float2 turn, float3 way) {
    return float3(turn.x * way.x - turn.y * way.z, way.y, turn.y * way.x + turn.x * way.z);
}

// `value` as a half float's bits, rounded to nearest, ties to even. Too small for a normal half is
// 0; too large, infinite or NaN is infinite. By 32-bit integers, not `f32tof16`: slangc makes that
// of 16-bit types, which take device features the engine doesn't enable, and it rounds as the
// device likes.
uint half_bits(float value) {
    uint bits = asuint(value);
    uint sign = (bits >> 16) & 0x8000u;
    int exponent = int((bits >> 23) & 0xFFu) - 112;
    if (exponent <= 0) {
        return sign;
    }
    if (exponent >= 31) {
        return sign | 0x7C00u;
    }
    uint mantissa = bits & 0x7FFFFFu;
    uint half = sign | (uint(exponent) << 10) | (mantissa >> 13);
    // Rounding up carries into the exponent, to infinity at the largest.
    uint rest = mantissa & 0x1FFFu;
    if (rest > 0x1000u || (rest == 0x1000u && (half & 1u) != 0u)) {
        half += 1u;
    }
    return half;
}

// The float of `half_bits`' output, in the low 16 bits of `bits`.
float from_half(uint bits) {
    uint sign = (bits & 0x8000u) << 16;
    uint exponent = (bits >> 10) & 0x1Fu;
    uint mantissa = (bits & 0x3FFu) << 13;
    if (exponent == 0) {
        return asfloat(sign);
    }
    if (exponent == 31) {
        return asfloat(sign | 0x7F800000u | mantissa);
    }
    return asfloat(sign | ((exponent + 112) << 23) | mantissa);
}

// How near_light.slang's image holds two numbers in alpha, as a whole number a half holds exactly:
// `toward`, 0 to 3, over 32 times `open`, 0 to 1. `u`, 0 to 1, rounds them up or down.
float gathered_alpha(float toward, float open, float u) {
    return 32.0 * floor(saturate(toward / 3.0) * 62.0 + u) + floor(saturate(open) * 30.0 + u);
}

float2 from_gathered_alpha(float alpha) {
    float toward = floor(alpha / 32.0);
    return float2(toward * (3.0 / 62.0), saturate((alpha - 32.0 * toward) / 30.0));
}

// Two halves in a word, and back.
uint halves(float low, float high) {
    return half_bits(low) | (half_bits(high) << 16);
}

float2 from_halves(uint packed) {
    return float2(from_half(packed & 0xFFFFu), from_half(packed >> 16));
}
