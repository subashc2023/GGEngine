// Particles: the engine's quad facing the view, an instance per slot of an emitter's ring, from its
// oldest. Its birth record and age place it in closed form: moved by velocity, constant
// acceleration and linear drag; sized, colored, turned and on its texture's cell by its share of
// its life. So it draws alike whatever the frames. A slot not yet born, or dead, draws nothing.
//
// A stretched one lies along its velocity as seen instead of turning. It reaches back over the
// ground its velocity covers in `stretch` seconds, besides its size, so it streaks behind where it
// is.
//
// Each shows its texture or a soft disc, tinted, over what's behind by premultiplied alpha, or
// adding its light, writing no alpha. Its emitter's ID goes where it shows, but not where it adds
// next to nothing. Fogged by the frame's fog at its corners, as fog.slang says. `DrawPush` matches
// the one in src/particles.rs byte for byte.
//
// A soft one, in a pass with the view's distances (view_distances.slang), fades out in front of
// what's opaque behind it. It shows by smoothstep of the gap along the view, over its softness:
// linear would show a faint line at each end of the fade.

#include "mesh.slang"
#include "fog.slang"
#include "particle.slang"

[[vk::binding(0, 0)]] Texture2D<float> floats[];

struct DrawPush {
    float4x4 clip_from_world;
    // The pool holding its emitter's ring, and its emitter's look.
    Particle* pool;
    Look* look;
    // The view's right and up, in the world, which a particle's quad faces along.
    float3 right;
    // The view's distances, a bindless texture, which soft particles fade by: 0 for none.
    uint distances;
    float3 up;
    float unused_up;
    // The frame's data, for its fog.
    Frame* frame;
};
[[vk::push_constant]] ConstantBuffer<DrawPush> push;

struct Varyings {
    float4 position : SV_Position;
    // What the frame's fog does to it, at its corners, as fog.slang's `fog_at` gives it.
    float4 fog;
    // In texture coordinates.
    float2 uv;
    // Where on its quad, -1 to 1 each way, for the disc.
    float2 disc;
    // Linear RGBA, alpha not multiplied in.
    nointerpolation float4 color;
    // Where its texture may be sampled, in texture coordinates: the least corner, then the most, so
    // a linear sampler reaches no texel of the next cell.
    nointerpolation float4 inside;
    nointerpolation uint2 id;
    nointerpolation uint texture;
    nointerpolation uint sampler;
    nointerpolation uint additive;
    // 1 for a trimmed sheet's texture, whose deeper mips blend its cells.
    nointerpolation uint boxed;
    // How far ahead of the viewpoint along the view, alike over its quad, which faces the view.
    nointerpolation float ahead;
    // Over how far it fades in front of what's opaque: 0 for not at all, as without distances.
    nointerpolation float softness;
};

// The quad's corners in index order, counterclockwise from its bottom left.
static const float2 CORNERS[4] = {
    float2(-0.5, -0.5),
    float2(0.5, -0.5),
    float2(0.5, 0.5),
    float2(-0.5, 0.5),
};

[shader("vertex")]
Varyings vertex_main(uint vertex: SV_VulkanVertexID, uint instance: SV_VulkanInstanceID) {
    Look look = push.look[0];
    Particle particle = push.pool[look.offset + (look.drawn_from + instance) % look.capacity];
    float born = float(particle.velocity_z_fraction >> 16) / 65535.0;
    // Whole ticks by wrapping 32-bit integers, then the fractions: exact however long the world has
    // run.
    float ticks = float(look.now_tick - particle.tick) + (look.now_fraction - born);
    float age = ticks * look.tick_seconds;
    float lifetime = from_half(particle.lifetime_spin);
    Varyings out;
    out.fog = float4(0.0, 0.0, 0.0, 1.0);
    out.uv = float2(0.0);
    out.disc = float2(0.0);
    out.color = float4(0.0);
    out.inside = float4(0.0);
    out.id = look.id;
    out.texture = look.texture;
    out.sampler = look.sampler;
    out.additive = look.additive;
    out.boxed = look.boxed;
    out.ahead = 0.0;
    out.softness = 0.0;
    // Not born yet, or dead: every corner at one point past the far plane, drawing nothing.
    if (!(age >= 0.0 && age < lifetime)) {
        out.position = float4(0.0, 0.0, -1.0, 1.0);
        return out;
    }
    float3 velocity = float3(from_half(particle.velocity_xy), from_half(particle.velocity_xy >> 16),
                             from_half(particle.velocity_z_fraction));
    float spin = from_half(particle.lifetime_spin >> 16);
    float share = age / lifetime;
    float3 position = particle.position + moved(velocity, look.acceleration, look.drag, age);
    float size = lerp(look.size.x, look.size.y, share);
    float2 corner = CORNERS[vertex];
    // The cell for its share of its life, row by row from the top left.
    uint cells = look.cells.x * look.cells.y;
    uint cell = min(uint(share * float(cells)), cells - 1);
    float2 across = 1.0 / float2(look.cells);
    float2 first = float2(cell % look.cells.x, cell / look.cells.x) * across;
    float2 on_cell = float2(corner.x + 0.5, 0.5 - corner.y);
    if (look.boxed != 0) {
        Boxed boxed = look.boxes[cell];
        corner = boxed.part.xy + corner * boxed.part.zw;
        first = boxed.rect.xy;
        across = boxed.rect.zw - boxed.rect.xy;
    }
    // Its velocity now as seen, along the view's right and up.
    float3 now = moving(velocity, look.acceleration, look.drag, age);
    float2 seen = float2(dot(now, push.right), dot(now, push.up));
    float streak = look.stretch * length(seen);
    float2 placed;
    // False for no stretch, one that isn't a number, and a particle at rest as seen.
    if (streak > 0.0) {
        float2 along = seen / length(seen);
        float2 across = float2(-along.y, along.x);
        placed = along * (corner.x * (size + streak) - streak * 0.5) + across * corner.y * size;
    } else {
        float turn = particle.angle + spin * age;
        placed = float2(cos(turn) * corner.x - sin(turn) * corner.y,
                        sin(turn) * corner.x + cos(turn) * corner.y) * size;
    }
    float3 world = position + push.right * placed.x + push.up * placed.y;
    out.position = mul(push.clip_from_world, float4(world, 1.0));
    Frame frame = *push.frame;
    out.fog = fog_at(frame, world);
    // Up across right is the way the view looks.
    out.ahead = dot(world - frame.camera, cross(push.up, push.right));
    out.softness = push.distances != 0 ? look.softness : 0.0;
    out.disc = corner * 2.0;
    out.color = lerp(look.color_birth, look.color_death, share);
    out.uv = first + on_cell * across;
    if (look.texture != DISC) {
        // Half a texel inside the cell's edges: a linear sampler reads the 2 by 2 texels round a
        // point.
        uint width, height;
        textures[NonUniformResourceIndex(texture_slot(look.texture))].GetDimensions(width, height);
        float2 texel = 0.5 / float2(width, height);
        // A box ends in clear pixels, which its filter's fade reaches past.
        texel = look.boxed != 0 ? -texel : texel;
        float2 least = min(first + texel, first + across * 0.5);
        float2 most = max(first + across - texel, first + across * 0.5);
        out.inside = float4(least, most);
    }
    return out;
}

// The color and the emitter's ID, and how much the particle covers the pixel, as mesh.slang's
// `MarkedTargets` has them. So TAA trusts the history less where particles move.
struct Drawn {
    float4 color : SV_Target0;
    uint2 id : SV_Target1;
    float4 motion : SV_Target2;
    float4 lit : SV_Target3;
};

[shader("fragment")]
Drawn fragment_main(Varyings input) {
    float4 color = input.color;
    if (input.texture == DISC) {
        // Brightest at the middle, falling smoothly to nothing at the edge.
        float near = saturate(1.0 - dot(input.disc, input.disc));
        color.a *= near * near;
    } else {
        // Decoded from sRGB to linear as sampled, as the view's colors are.
        Texture2D texture = textures[NonUniformResourceIndex(texture_slot(input.texture))];
        SamplerState sampler = samplers[NonUniformResourceIndex(input.sampler)];
        float2 uv = clamp(input.uv, input.inside.xy, input.inside.zw);
        if (input.boxed != 0) {
            float lod = texture.CalculateLevelOfDetailUnclamped(sampler, input.uv);
            color *= texture.SampleLevel(sampler, uv, clamp(lod + push.frame.mip_bias, 0.0, 1.0));
        } else {
            color *= texture.SampleBias(sampler, uv, push.frame.mip_bias);
        }
    }
    float alpha = saturate(color.a);
    // Read only where it shows. Where nothing opaque is, the distance is the largest float.
    if (input.softness > 0.0 && alpha > 0.0) {
        float behind = floats[push.distances].Load(int3(int2(input.position.xy), 0));
        alpha *= smoothstep(0.0, input.softness, behind - input.ahead);
    }
    float3 premultiplied = max(color.rgb, float3(0.0)) * alpha;
    // What adds or covers next to nothing changes no pixel, but its ID would hide what's behind it
    // from picks. It writes no depth, so it keeps early depth testing.
    float shown = input.additive != 0 ? max(premultiplied.r, max(premultiplied.g, premultiplied.b))
                                      : alpha;
    if (!(shown >= 1.0 / 1024.0) || split_away(push.frame.split, input.position)) {
        discard;
    }
    Drawn out;
    // Unlit, but fogged: one far off in fog fades into it as what's behind does, and one that adds
    // its light adds less.
    float4 color_out = float4(premultiplied, input.additive != 0 ? 0.0 : alpha);
    out.color = fogged_premultiplied(input.fog, color_out);
    out.id = input.id;
    out.motion = float4(0.0, 0.0, 0.0, saturate(shown));
    out.lit = float4(0.0, 0.0, 0.0, out.color.a);
    return out;
}

// How far a particle of birth velocity `v` has gone `t` seconds on, under constant acceleration `a`
// and linear drag `k` of at least 0. Of dv/dt = a - kv, v's integral is
// v(1 - e^-kt)/k + a(t - (1 - e^-kt)/k)/k. Small kt takes the series, as the divisions would
// cancel; it tends to vt + at²/2 as k does to 0.
float3 moved(float3 v, float3 a, float k, float t) {
    float kt = k * t;
    float carried;
    float pulled;
    if (kt < 0.01) {
        carried = t * (1.0 - kt * (0.5 - kt / 6.0));
        pulled = t * t * (0.5 - kt * (1.0 / 6.0 - kt / 24.0));
    } else {
        carried = (1.0 - exp(-kt)) / k;
        pulled = (t - carried) / k;
    }
    return v * carried + a * pulled;
}

// The velocity `moved`'s particle has `t` seconds on, its derivative: ve^-kt + a(1 - e^-kt)/k.
// Small kt takes the series, as `moved` does.
float3 moving(float3 v, float3 a, float k, float t) {
    float kt = k * t;
    float kept;
    float gained;
    if (kt < 0.01) {
        kept = 1.0 - kt * (1.0 - kt * 0.5);
        gained = t * (1.0 - kt * (0.5 - kt / 6.0));
    } else {
        kept = exp(-kt);
        gained = (1.0 - kept) / k;
    }
    return v * kept + a * gained;
}
