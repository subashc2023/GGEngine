// The view rendered below its size, upscaled to it before the canvas draws over it, where TAA
// doesn't resolve it at its size. Under TAA, only the IDs are upscaled here (`ids_main`).
//
// - Colors: a Catmull-Rom filter of the 4 by 4 texels round each pixel, less the corners, in four
//   loads and four bilinear samples (after Jimenez, "Filmic SMAA", 2016). It's clamped to the 2 by 2
//   nearest texels' least and most, so a bright edge leaves no dark ring. Light past white is squeezed
//   as it's filtered (`squeezed`), so an edge that SMAA smoothed beside a lamp stays smooth.
// - Alpha: bilinear.
// - IDs: the nearest texel's, as they don't blend.
//
// The tonemapping then sharpens the colors (tonemap.slang's `sharpened`).
//
// `Push` matches `UpscalePush` in src/upscale.rs.

#include "common.slang"
#include "fullscreen.slang"

[[vk::binding(0, 0)]] Texture2D textures[];
[[vk::binding(0, 0)]] Texture2D<uint2> pairs[];
[[vk::binding(1, 0)]] SamplerState samplers[];

struct Push {
    // Bindless textures: the rendered colors, and the IDs if they're drawn.
    uint colors;
    uint ids;
    // Their size, and the view's, in pixels.
    uint2 rendered;
    uint2 size;
};
[[vk::push_constant]] ConstantBuffer<Push> push;

struct Targets {
    float4 color : SV_Target0;
    uint2 id : SV_Target1;
};

// `light` past 1, SDR's white, rolled off toward 2 by its brightest channel, so its hue holds;
// `let_out` takes it back. Filtered as it is, a sliver of a lamp in a pixel shows as white as a whole
// one. Rolled off toward 1, as a tonemapper shows it, edges beside a sky of 1.5 to 4 come out softer.
float3 squeezed(float3 light) {
    float peak = max(light.r, max(light.g, light.b));
    return peak > 1.0 ? light * ((2.0 - 1.0 / peak) / peak) : light;
}

float3 let_out(float3 color) {
    float peak = max(color.r, max(color.g, color.b));
    return peak > 1.0 ? color / max((2.0 - peak) * peak, 1.0 / BRIGHTEST) : color;
}

// The rendered colors at the pixel round `position`.
float4 upscaled(float2 position) {
    Texture2D colors = textures[push.colors];
    SamplerState filter = samplers[LINEAR_CLAMP];
    float2 texels = float2(push.rendered);
    float2 uv = position / float2(push.size);
    // The Catmull-Rom weights along each axis at the pixel's position among the texels' centers.
    float2 at = uv * texels;
    float2 center = floor(at - 0.5) + 0.5;
    float2 f = at - center;
    float2 f2 = f * f;
    float2 f3 = f2 * f;
    float2 w0 = f2 - 0.5 * (f3 + f);
    float2 w1 = 1.5 * f3 - 2.5 * f2 + 1.0;
    float2 w3 = 0.5 * (f3 - f2);
    float2 w2 = 1.0 - w0 - w1 - w3;
    float2 w12 = w1 + w2;
    float2 at0 = (center - 1.0) / texels;
    float2 at12 = (center + w2 / w12) / texels;
    float2 at3 = (center + 2.0) / texels;
    // The 2 by 2 texels round the pixel, whose centers `center` and `center + 1` are, one by one, so
    // that none mixes before it's squeezed. Those round them weigh little, so they mix in pairs.
    int2 first = int2(center - 0.5);
    int2 last = int2(push.rendered) - 1;
    float2 near[2] = { w1, w2 };
    float3 sum = float3(0.0);
    float3 least = float3(1.0e9);
    float3 most = float3(-1.0e9);
    for (int y = 0; y <= 1; y++) {
        for (int x = 0; x <= 1; x++) {
            int2 texel = clamp(first + int2(x, y), int2(0, 0), last);
            float3 c = squeezed(finite(colors.Load(int3(texel, 0)).rgb));
            sum += c * (near[x].x * near[y].y);
            least = min(least, c);
            most = max(most, c);
        }
    }
    sum += squeezed(finite(colors.SampleLevel(filter, float2(at12.x, at0.y), 0.0).rgb))
            * (w12.x * w0.y)
        + squeezed(finite(colors.SampleLevel(filter, float2(at0.x, at12.y), 0.0).rgb))
            * (w0.x * w12.y)
        + squeezed(finite(colors.SampleLevel(filter, float2(at3.x, at12.y), 0.0).rgb))
            * (w3.x * w12.y)
        + squeezed(finite(colors.SampleLevel(filter, float2(at12.x, at3.y), 0.0).rgb))
            * (w12.x * w3.y);
    float weights = w12.x * w0.y + w0.x * w12.y + w12.x * w12.y + w3.x * w12.y + w12.x * w3.y;
    float3 color = let_out(clamp(sum / weights, least, most));
    return float4(finite(color), colors.SampleLevel(filter, uv, 0.0).a);
}

// The rendered IDs at the texel nearest `position`.
uint2 nearest_id(float2 position) {
    float2 at = position / float2(push.size) * float2(push.rendered);
    int2 nearest = min(int2(at), int2(push.rendered) - 1);
    return pairs[push.ids].Load(int3(nearest, 0));
}

[shader("fragment")]
Targets fragment_main(float4 position: SV_Position) {
    Targets out;
    out.color = upscaled(position.xy);
    out.id = nearest_id(position.xy);
    return out;
}

// The IDs alone, for a frame whose colors TAA resolved at the view's size.
[shader("fragment")]
uint2 ids_main(float4 position: SV_Position) : SV_Target0 {
    return nearest_id(position.xy);
}

// The colors alone, for a frame that reads no IDs.
[shader("fragment")]
float4 colors_main(float4 position: SV_Position) : SV_Target0 {
    return upscaled(position.xy);
}
