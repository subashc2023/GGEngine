// How a pass writes linear colors into a target, SDR's or HDR's, and dithers them in its steps.
// Included where it's used, never compiled alone.

#pragma once

#include "common.slang"

// How a target's pixels stand for light: `OutputLight::space` in src/display.rs.
// Linear from 0 to 1, which the target encodes as sRGB.
static const uint OUTPUT_SRGB = 0;
// scRGB: linear, past 1 too, in floats.
static const uint OUTPUT_SCRGB = 1;
// HDR10: PQ in Rec. 2020's primaries, in 10 bits.
static const uint OUTPUT_HDR10 = 2;

// Rec. 709's primaries, sRGB's, to Rec. 2020's, as ITU-R BT.2087 gives it.
static const float3x3 REC709_TO_REC2020 = float3x3(
    0.627404, 0.329283, 0.043313,
    0.069097, 0.919541, 0.011362,
    0.016391, 0.088013, 0.895595);

// SMPTE ST 2084's encoding (PQ) of light whose 1 is 10,000 nits, and its constants.
static const float PQ_M1 = 0.1593017578125;
static const float PQ_M2 = 78.84375;
static const float PQ_C1 = 0.8359375;
static const float PQ_C2 = 18.8515625;
static const float PQ_C3 = 18.6875;

float3 pq(float3 light) {
    float3 p = pow(light, PQ_M1);
    return pow((PQ_C1 + PQ_C2 * p) / (1.0 + PQ_C3 * p), PQ_M2);
}

// `pq` as a target takes it. It takes 0 to about 7e-7, so 0 is kept apart: black is 0 exactly.
float3 pq_encoded(float3 light) {
    return select(light <= 0.0, float3(0.0), pq(saturate(light)));
}

// `color`, linear with SDR's white at 1, as a target of `space` takes it. `white` is what the
// target shows SDR's white at: the value it holds in scRGB, and 10,000 nits' share in HDR10.
float3 output_encoded(float3 color, uint space, float white) {
    if (space == OUTPUT_SCRGB) {
        return color * white;
    }
    if (space == OUTPUT_HDR10) {
        return pq_encoded(mul(REC709_TO_REC2020, color) * white);
    }
    return color;
}

// `shown`, encoded as a target of `steps` steps from 0 to 1 holds it, moved to one of the two or
// three steps round it by noise. So what's round it averages to it, and a gradient has no bands.
//
// - The noise is triangular, a step either way, which is as strong on a step as between two. Within
//   half a step of 0 or 1, some of it would clamp, and shift the mean. There it's even noise: up a
//   step as often as `shown` is part of one. The two agree where they meet, and 0 and 1 stay.
// - With `keeps`, it's all even noise, which leaves a color that's on a step as it is.
// - It comes from the pixel alone, so the same colors write the same each frame.
// - It ends on a step, for the target to write exactly. GPUs encode sRGB up to 0.6 of a step off,
//   which is bands again in the dark.
float3 dithered(float3 shown, uint2 pixel, float steps, bool keeps) {
    // Above 0 and below 1.
    float2 noise = (float2(pcg2d(pixel) >> 9u) + 0.5) / 8388608.0;
    float3 level = saturate(shown) * steps;
    float3 below = floor(level);
    // How near a step counts as on it: past what half floats and their encoding round off.
    float slack = keeps ? 1.0 / 16.0 : 1.0 / 256.0;
    float3 part = (level - below - slack) / (1.0 - 2.0 * slack);
    float3 even = below + select(noise.x < part, float3(1.0), float3(0.0));
    float3 triangular = floor(level + noise.x + noise.y - 0.5);
    bool3 ends = min(level, steps - level) < 0.5;
    return (keeps ? even : select(ends, even, triangular)) / steps;
}
