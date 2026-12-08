// The game's view, placed where it shows in the frame. At its own size it's copied pixel for
// pixel. At another size, each pixel blends the four texels round it. The loads decode sRGB, so
// the blend is of linear colors, which are then written as the target takes them. HDR10's steps are
// dithered here, because the image holds floats.

#include "output.slang"

[[vk::binding(0, 0)]] Texture2D textures[];

struct Push {
    // The image's top left in the target, in pixels. Negative where the image is cut off.
    float2 origin;
    // The image's texels per target pixel, across and down.
    float2 scale;
    // The image's size, in texels.
    uint2 size;
    // The view's image in the bindless set.
    uint image;
    // The target's color space, and what it shows SDR's white at, as output.slang takes them.
    uint space;
    float white;
};
[[vk::push_constant]] ConstantBuffer<Push> push;

// A triangle over the viewport from three vertices, no buffer: (-1, -1), (3, -1), (-1, 3) in clip.
[shader("vertex")]
float4 vertex_main(uint index: SV_VulkanVertexID) : SV_Position {
    float2 corner = float2((index << 1) & 2, index & 2);
    return float4(corner * 2.0 - 1.0, 0.0, 1.0);
}

float4 texel(int2 at) {
    int2 within = clamp(at, int2(0, 0), int2(push.size) - 1);
    return textures[push.image].Load(int3(within, 0));
}

[shader("fragment")]
float4 fragment_main(float4 position: SV_Position) : SV_Target {
    // Positions are pixels' centers, and so are texels' at a half. At a scale of 1 from a whole
    // origin, `at` is whole: the weights are 0 and the pixel is its texel's, exactly.
    float2 at = (position.xy - push.origin) * push.scale - 0.5;
    int2 low = int2(floor(at));
    float2 weight = at - float2(low);
    float4 top = lerp(texel(low), texel(low + int2(1, 0)), weight.x);
    float4 bottom = lerp(texel(low + int2(0, 1)), texel(low + int2(1, 1)), weight.x);
    float4 color = lerp(top, bottom, weight.y);
    float3 shown = output_encoded(color.rgb, push.space, push.white);
    if (push.space == OUTPUT_HDR10) {
        shown = dithered(shown, uint2(position.xy), 1023.0, false);
    }
    return float4(shown, color.a);
}
