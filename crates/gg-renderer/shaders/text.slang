// Glyphs: a font's letters on the engine's quad, each a rectangle of its font's multi-channel
// distance field, whose RGB median keeps corners sharp. Filled by how far inside each pixel is,
// smoothed over a pixel at any size. Outlines and shadows are glyphs drawn under the text's own,
// grown and softened by the field's alpha, the true distance. An instance per glyph, with its own
// transform, ID and parameters; fully transparent fragments write no ID, so picks between strokes
// find what's behind. Fogged at its corners, as fog.slang says. `Glyph` matches `Params` in
// src/text.rs byte for byte, `rect` as `top_left` then `bottom_right`.

#include "common.slang"
#include "mesh.slang"
#include "fog.slang"

struct Glyph {
    // Linear RGBA, alpha not multiplied in.
    float4 color;
    // In texture coordinates.
    float2 top_left;
    float2 bottom_right;
    uint field;
    // The distances' reach in field texels: -range / 2 at 0 to range / 2 at 1.
    float range;
    // How far past its edge it's filled, and how far that edge fades each way, in field texels.
    float grow;
    float softness;
    // The alpha of the same glyph drawn over it, which it leaves out. Below 0 for none.
    float under;
};

[[vk::push_constant]] ConstantBuffer<Push<Corner, Glyph>> push;

struct Varyings {
    float4 position : SV_Position;
    // The fog at its corners, from fog.slang's `fog_at`.
    float4 fog;
    float2 uv;
    // The distances' reach in texture coordinates, across and down.
    nointerpolation float2 range;
    nointerpolation uint instance;
    nointerpolation uint2 id;
};

[shader("vertex")]
Varyings vertex_main(uint index: SV_VulkanVertexID, uint instance: SV_VulkanInstanceID) {
    Corner corner = push.vertices[index];
    Glyph glyph = push.params[instance];
    float4 world = mul(push.transforms[instance], float4(corner.position, 1.0));
    Varyings out;
    out.position = mul(push.clip_from_world, world);
    Frame frame = *push.frame;
    out.fog = fog_at(frame, world.xyz);
    out.uv = lerp(glyph.top_left, glyph.bottom_right, corner.uv);
    uint width, height;
    textures[NonUniformResourceIndex(texture_slot(glyph.field))].GetDimensions(width, height);
    out.range = glyph.range / float2(width, height);
    out.instance = instance;
    out.id = push.ids[instance];
    return out;
}

float median(float3 v) {
    return max(min(v.r, v.g), min(max(v.r, v.g), v.b));
}

MarkedTargets shown(Varyings input) {
    Glyph glyph = push.params[input.instance];
    // A draw's glyphs can be of their own fonts, so the index can differ across it. Read as
    // stored: the field is data.
    Texture2D field = textures[NonUniformResourceIndex(texture_slot(glyph.field))];
    float4 distances = field.Sample(samplers[LINEAR_CLAMP], input.uv);
    // The view's pixels the range spans here, at least one: glyphs smaller than the field blur
    // rather than alias.
    float2 texels_per_pixel = fwidth(input.uv);
    float2 pixels = input.range / max(texels_per_pixel, 1e-9);
    float range = max(0.5 * (pixels.x + pixels.y), 1.0);
    // In pixels, inward from the glyph's edge.
    float inside = (median(distances.rgb) - 0.5) * range;
    float covered = clamp(inside + 0.5, 0.0, 1.0);
    float4 color = glyph.color;
    if (glyph.grow > 0.0 || glyph.softness > 0.0) {
        // Held to what the field reaches, or the cell's edge would cut it square.
        float pixels_per_texel = range / glyph.range;
        float most = max(0.5 * range - 0.5, 0.0);
        float grow = min(glyph.grow * pixels_per_texel, most);
        float softness = min(glyph.softness * pixels_per_texel, 0.5 * range - grow);
        float edge = (distances.a - 0.5) * range + grow;
        float grown = softness > 0.5 ? eased(0.5 + 0.5 * edge / softness)
                                     : clamp(edge + 0.5, 0.0, 1.0);
        if (glyph.under >= 0.0) {
            // What's left for it beside the glyph over it, over the share that glyph lets through.
            grown = max(grown - covered, 0.0) / max(1.0 - covered * glyph.under, 1e-3);
        }
        covered = min(grown, 1.0);
    }
    color.a *= covered;
    // Its ID would hide what's behind from picks. With no depth written, discarding keeps early
    // depth tests.
    if (color.a == 0.0 || split_away(push.frame.split, input.position)) {
        discard;
    }
    // Marked by its alpha, so TAA follows what it shows as it moves or animates.
    return marked(unlit_in_mode(push.frame.view_mode, fogged(input.fog, color)), input.id);
}

[shader("fragment")]
MarkedTargets fragment_main(Varyings input) {
    return shown(input);
}

[shader("fragment")]
Targets canvas_main(Varyings input) {
    return through(shown(input));
}
