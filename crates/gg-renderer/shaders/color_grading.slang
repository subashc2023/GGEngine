// Color grading, as src/color_grading.rs's `ColorGrading` says and its `graded` computes on the
// CPU, in order: white balance, contrast round mid gray, ASC CDL's slope, offset and power, then
// saturation. Each step keeps light within a half float's largest, so no color grading makes a
// color infinite or NaN.
//
// `ColorGrading` matches `ColorGradingData` in src/color_grading.rs field for field.

#include "common.slang"

struct ColorGrading {
    // The white balance's rows, in linear sRGB; their fourth components, the contrast and the
    // saturation.
    float4 balance[3];
    // ASC CDL's, per channel.
    float4 slope;
    float4 offset;
    float4 power;
};

static const float MID_GRAY = 0.18;

// `light` to `power`, per channel: 0 to any power, 0 included, is a number, not NaN.
float3 raised(float3 light, float3 power) {
    return exp2(power * log2(max(light, 1.0e-10)));
}

// `light`, not negative, graded by `color_grading`.
float3 graded(float3 light, ColorGrading color_grading) {
    float contrast = color_grading.balance[0].w;
    float saturation = color_grading.balance[1].w;
    light = float3(dot(color_grading.balance[0].xyz, light),
                   dot(color_grading.balance[1].xyz, light),
                   dot(color_grading.balance[2].xyz, light));
    light = clamp(light, 0.0, BRIGHTEST);
    light = min(MID_GRAY * raised(light / MID_GRAY, float3(contrast)), BRIGHTEST);
    light = max(light * color_grading.slope.rgb + color_grading.offset.rgb, 0.0);
    light = min(raised(light, color_grading.power.rgb), BRIGHTEST);
    float luma = dot(light, LUMA);
    return clamp(luma + saturation * (light - luma), 0.0, BRIGHTEST);
}
