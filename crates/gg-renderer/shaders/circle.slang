// Circles: discs and rings on the engine's quad, each the largest that fits, a unit across, drawn
// by its alpha. An instance per circle, with its own transform, ID and parameters; fully
// transparent fragments write no ID, so picks find what's behind. Edges are smoothed over a pixel
// at any size, then faded inward by `fade`, and the quad goes a pixel past them. Less than a pixel
// across, one way or both, draws a pixel across, as much fainter, so what shrinks, turns or moves
// neither flickers nor leaves a speck. Fogged at its corners, as fog.slang says. `Circle` matches
// `Params` in src/circle.rs byte for byte.

#include "mesh.slang"
#include "fog.slang"

struct Circle {
    // Linear RGBA, alpha not multiplied in.
    float4 color;
    // How far in from its edge it's filled, a fraction of its radius: 1 or more fills it.
    float thickness;
    // How far in from each edge it fades, a fraction of its radius.
    float fade;
};

[[vk::push_constant]] ConstantBuffer<Push<Corner, Circle>> push;

// The faintest it draws, as a disc a hundredth of a pixel across is.
static const float NOTHING = 1e-4;

struct Varyings {
    float4 position : SV_Position;
    // The fog at its corners, from fog.slang's `fog_at`.
    float4 fog;
    // From the middle, along the longest and the shortest way across that the view shows, in radii:
    // the edge is 1 from it.
    float2 local;
    // How much fainter it draws for drawing larger than it is, 0 to 1.
    nointerpolation float fainter;
    nointerpolation uint instance;
    nointerpolation uint2 id;
};

[shader("vertex")]
Varyings vertex_main(uint index: SV_VulkanVertexID, uint instance: SV_VulkanInstanceID) {
    Corner corner = push.vertices[index];
    float4x4 placed = mul(push.clip_from_world, push.transforms[instance]);
    // The view shows it as an ellipse, by its axes at its middle. The quad lies along the ellipse's
    // own, `longest` and `shortest` in the circle's space, so it fits however the circle's turned.
    float4 middle = mul(placed, float4(0.0, 0.0, 0.0, 1.0));
    float2 x = shown_along(middle, mul(placed, float4(1.0, 0.0, 0.0, 0.0)), push.view);
    float2 y = shown_along(middle, mul(placed, float4(0.0, 1.0, 0.0, 0.0)), push.view);
    float room = room_to_grow(middle, placed[3].xy);
    if (room <= 1.0) {
        // It draws at its own size, along its own axes. Its middle can be beside the camera, where
        // the view shows no ellipse to fit.
        x = float2(1.0, 0.0);
        y = float2(0.0, 1.0);
    }
    float2 twice = float2(dot(x, x) - dot(y, y), 2.0 * dot(x, y));
    float sum = dot(x, x) + dot(y, y);
    float apart = length(twice);
    float turned = apart > 1e-6 * sum ? twice.x / apart : 1.0;
    float2 longest = float2(sqrt(saturate(0.5 + 0.5 * turned)),
                            sqrt(saturate(0.5 - 0.5 * turned)) * (twice.y < 0.0 ? -1.0 : 1.0));
    float2 shortest = float2(-longest.y, longest.x);
    // How many times its own size it draws, along each.
    float long_side = max(sqrt(0.5 * (sum + apart)), 1e-9);
    float short_side = max(abs(x.x * y.y - x.y * y.x) / long_side, 1e-9);
    float2 larger = max(min(1.0 / float2(long_side, short_side), room), 1.0);
    Varyings out;
    out.fainter = 1.0 / (larger.x * larger.y);
    float2 side = sign(corner.position.xy);
    float2 end = 0.5 * larger * side;
    float4 at = mul(placed, float4(end.x * longest + end.y * shortest, 0.0, 1.0));
    float2 past = pixel_past(shown_along(at, mul(placed, float4(longest, 0.0, 0.0)), push.view),
                             shown_along(at, mul(placed, float4(shortest, 0.0, 0.0)), push.view));
    end += past * side;
    float4 world = mul(push.transforms[instance],
                       float4(end.x * longest + end.y * shortest, 0.0, 1.0));
    out.position = mul(push.clip_from_world, world);
    Frame frame = *push.frame;
    out.fog = fog_at(frame, world.xyz);
    out.local = end * 2.0 / larger;
    out.instance = instance;
    out.id = push.ids[instance];
    if (out.fainter < NOTHING) {
        out.position = float4(2.0, 2.0, 2.0, 1.0);
    }
    return out;
}

// How much of a pixel is within an edge `inside` it, both in radii as the pixel's width `pixel` is,
// for a circle that fades over `fade` past the edge.
float within(float inside, float pixel, float fade) {
    return smoothstep(-0.5 * pixel, fade + 0.5 * pixel, inside);
}

MarkedTargets shown(Varyings input) {
    Circle circle = push.params[input.instance];
    // How far in from the edge, a fraction of the radius: 0 on the edge, 1 in the middle.
    float from_middle = length(input.local);
    float inside = 1.0 - from_middle;
    // Its change per pixel, which edges are smoothed over. Never 0, a step of no width. By the
    // place's own derivatives, which hold across the middle, where `inside` turns.
    float2 way = from_middle > 0.0 ? input.local / from_middle : float2(1.0, 0.0);
    float2 along = float2(dot(way, ddx(input.local)), dot(way, ddy(input.local)));
    float pixel = max(length(along), 1e-6);
    float alpha = within(inside, pixel, circle.fade);
    if (circle.thickness < 1.0) {
        // Less what's within the ring's inner edge, so a ring thinner than a pixel is as much
        // fainter.
        alpha -= within(inside - circle.thickness, pixel, circle.fade);
    }
    float4 color = circle.color;
    color.a *= max(alpha, 0.0) * input.fainter;
    // Its ID would hide what's behind from picks, as at the quad's corners.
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
