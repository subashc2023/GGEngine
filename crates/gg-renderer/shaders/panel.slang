// Panels: rounded rectangles on the engine's quad, shaded between their corners' colors, with a
// border, soft edges, a mask, a band of light across them and a reveal from the left, drawn by
// their alpha. An instance per panel, with its own transform, ID and parameters; fully transparent
// fragments write no ID, so picks find what's behind. Edges are smoothed over a pixel at any size,
// and the quad goes a pixel past them. Narrower than a pixel draws a pixel wide, as much fainter.
// Fogged at its corners, as fog.slang says. `Panel` matches `Params` in src/panel.rs byte for byte.

#include "common.slang"
#include "mesh.slang"
#include "fog.slang"

struct Panel {
    // Top left, top right, bottom left, bottom right, in linear RGBA, alpha not multiplied in.
    float4 colors[4];
    float4 border_color;
    // RGB added at the band's middle; alpha, how far the panel's own rises to whole there.
    float4 shine_color;
    // In the panel's units, as the lengths below are.
    float2 size;
    // The band's middle across, 0 to 1, and its half width, in shares of the width: 0 for none.
    float2 shine;
    float radius;
    float softness;
    float border;
    // How much shows from the left, 0 to 1.
    float reveal;
    // The texture whose alpha it shows through: WHITE for none.
    uint mask;
};

// The engine's white texture.
static const uint WHITE = 0;

[[vk::push_constant]] ConstantBuffer<Push<Corner, Panel>> push;

// How far the shine's and the reveal's edges lean, across over up, in the panel's units.
static const float LEAN = 0.35;

// The reveal's soft edge, in shares of the panel's width.
static const float REVEAL_EDGE = 0.18;

// The faintest it draws: a ten thousandth of a pixel wide.
static const float NOTHING = 1e-4;

struct Varyings {
    float4 position : SV_Position;
    // The fog at its corners, from fog.slang's `fog_at`.
    float4 fog;
    // From its middle, across and up, in the panel's units.
    float2 local;
    // The size it draws at, a pixel each way at least, and how much fainter it draws for that, 0 to
    // 1.
    nointerpolation float2 size;
    nointerpolation float fainter;
    nointerpolation uint instance;
    nointerpolation uint2 id;
};

[shader("vertex")]
Varyings vertex_main(uint index: SV_VulkanVertexID, uint instance: SV_VulkanInstanceID) {
    Corner corner = push.vertices[index];
    Panel panel = push.params[instance];
    float4x4 placed = mul(push.clip_from_world, push.transforms[instance]);
    float4 middle = mul(placed, float4(0.0, 0.0, 0.0, 1.0));
    float4 x = mul(placed, float4(panel.size.x, 0.0, 0.0, 0.0));
    float4 y = mul(placed, float4(0.0, panel.size.y, 0.0, 0.0));
    // How many times its own size it draws, alike at every corner.
    float2 sides = float2(length(shown_along(middle, x, push.view)),
                          length(shown_along(middle, y, push.view)));
    float2 larger = max(min(1.0 / max(sides, 1e-9), room_to_grow(middle, float2(x.w, y.w))), 1.0);
    float4 at = middle + corner.position.x * x + corner.position.y * y;
    float2 past = pixel_past(shown_along(at, x, push.view), shown_along(at, y, push.view));
    Varyings out;
    out.fainter = 1.0 / (larger.x * larger.y);
    out.size = panel.size * larger;
    out.local = sign(corner.position.xy) * (0.5 * larger + past) * panel.size;
    float4 world = mul(push.transforms[instance], float4(out.local, 0.0, 1.0));
    out.position = mul(push.clip_from_world, world);
    Frame frame = *push.frame;
    out.fog = fog_at(frame, world.xyz);
    out.instance = instance;
    out.id = push.ids[instance];
    if (out.fainter < NOTHING) {
        out.position = float4(2.0, 2.0, 2.0, 1.0);
    }
    return out;
}

MarkedTargets shown(Varyings input) {
    Panel* panel = push.params + input.instance;
    float2 local = input.local;
    // On the panel, (0, 0) top left to (1, 1) bottom right.
    float2 uv = local / input.size * float2(1.0, -1.0) + 0.5;
    float covered = input.fainter;
    // Before any branch, as they're the change across neighboring fragments.
    float2 uv_dx = ddx(uv), uv_dy = ddy(uv);
    // The pixel past the panel shades as its edge does.
    uv = saturate(uv);
    if (panel->mask != WHITE) {
        Texture2D mask = textures[NonUniformResourceIndex(texture_slot(panel->mask))];
        // A mask still on its way has a pixel of white standing in, which would show the whole
        // panel.
        uint2 texels;
        mask.GetDimensions(texels.x, texels.y);
        covered *= all(texels == 1) ? 0.0
                                    : mask.SampleGrad(samplers[LINEAR_CLAMP], uv, uv_dx, uv_dy).a;
    }
    float2 half_size = input.size * 0.5;
    // How far in from the rounded edge, in the panel's units: Inigo Quilez's rounded box, negated.
    float radius = min(panel->radius, min(half_size.x, half_size.y));
    float2 corner = abs(local) - half_size + radius;
    float inside = radius - length(max(corner, 0.0)) - min(max(corner.x, corner.y), 0.0);
    // Its change per pixel, which edges are smoothed over. Never 0, a step of no width.
    float pixel = max(length(float2(ddx(local.x), ddy(local.x)))
                          + length(float2(ddx(local.y), ddy(local.y))),
                      1e-6) * 0.5;

    // Premultiplied as it blends, so a corner of no alpha lends no color.
    float4 shades[4];
    [ForceUnroll]
    for (uint i = 0; i < 4; i++) {
        shades[i] = float4(panel->colors[i].rgb * panel->colors[i].a, panel->colors[i].a);
    }
    float2 along = float2(eased(uv.x), eased(uv.y));
    float4 color = lerp(lerp(shades[0], shades[1], along.x), lerp(shades[2], shades[3], along.x),
                        along.y);
    if (panel->border > 0.0) {
        // At least a pixel wide, and fainter by as much where it's thinner, so it never breaks up.
        float width = max(panel->border, pixel);
        float edge = 1.0 - smoothstep(width - pixel, width, inside);
        float alpha = panel->border_color.a * edge * (panel->border / width);
        color = color * (1.0 - alpha) + float4(panel->border_color.rgb * alpha, alpha);
    }
    // Across the panel, leaning: the same share at the bottom is further left than at the top.
    float across = uv.x + (uv.y - 0.5) * LEAN * panel->size.y / max(panel->size.x, 1e-6);
    if (panel->shine.y > 0.0) {
        float off = (across - panel->shine.x) / panel->shine.y;
        float band = exp(-4.0 * off * off);
        color.rgb += panel->shine_color.rgb * band;
        color.a = lerp(color.a, 1.0, saturate(panel->shine_color.a * band));
    }
    float alpha = covered;
    alpha *= panel->softness > 0.0 ? eased(inside / panel->softness)
                                  : saturate(inside / pixel + 0.5);
    if (panel->reveal < 1.0) {
        // From wholly hidden at 0 to wholly shown at 1, the lean and the soft edge included.
        float lean = 0.5 * LEAN * panel->size.y / max(panel->size.x, 1e-6);
        float edge = lerp(-lean - REVEAL_EDGE, 1.0 + lean, panel->reveal);
        alpha *= 1.0 - eased((across - edge) / REVEAL_EDGE);
    }
    color *= alpha;
    // Its ID would hide what's behind from picks.
    if (color.a <= 0.0 || split_away(push.frame.split, input.position)) {
        discard;
    }
    // Back to straight alpha, as the pass blends.
    color.rgb /= color.a;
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
