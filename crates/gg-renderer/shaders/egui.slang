// egui's meshes over the frame: egui-wgpu's shader for egui 0.37 (`fs_main_linear_framebuffer`),
// without dithering. Colors and textures are sRGB, premultiplied: multiplied encoded, as egui
// expects, then decoded, and written as the target takes them. An HDR target shows egui's white at
// SDR's.

#include "output.slang"

[[vk::binding(0, 0)]] Texture2D textures[];
[[vk::binding(1, 0)]] SamplerState samplers[];

struct Push {
    // Five words each: position and UV in points, two floats each, then the color's four bytes.
    uint* vertices;
    // In points.
    float2 screen_size;
    uint texture;
    uint sampler;
    // The target's color space, and what it shows SDR's white at, as output.slang takes them.
    uint space;
    float white;
};
[[vk::push_constant]] ConstantBuffer<Push> push;

struct Varyings {
    float4 position : SV_Position;
    float2 uv;
    float4 color;
};

[shader("vertex")]
Varyings vertex_main(uint index: SV_VulkanVertexID) {
    uint* vertex = push.vertices + index * 5;
    float2 position = float2(asfloat(vertex[0]), asfloat(vertex[1]));
    uint color = vertex[4];
    Varyings out;
    // Points from the top left to clip space, whose y points down too.
    out.position = float4(2.0 * position / push.screen_size - 1.0, 0.0, 1.0);
    out.uv = float2(asfloat(vertex[2]), asfloat(vertex[3]));
    out.color = float4(color & 255, (color >> 8) & 255, (color >> 16) & 255, color >> 24) / 255.0;
    return out;
}

float3 linear_from_srgb(float3 srgb) {
    float3 lower = srgb / 12.92;
    float3 higher = pow((srgb + 0.055) / 1.055, 2.4);
    return select(srgb < 0.04045, lower, higher);
}

[shader("fragment")]
float4 fragment_main(Varyings input) : SV_Target {
    float4 texel = textures[push.texture].Sample(samplers[push.sampler], input.uv);
    float4 color = input.color * texel;
    if (push.space == OUTPUT_HDR10 && color.a > 0.0) {
        // The target blends encoded values, so the color is encoded as it is uncovered, then
        // multiplied by its alpha again.
        float3 uncovered = linear_from_srgb(saturate(color.rgb / color.a));
        return float4(output_encoded(uncovered, push.space, push.white) * color.a, color.a);
    }
    return float4(output_encoded(linear_from_srgb(color.rgb), push.space, push.white), color.a);
}
