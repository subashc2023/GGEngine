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
// next to nothing. Fogged by the frame's fog at its corners, as fog.slang says, over the
// atmosphere's haze. `DrawPush` matches the one in src/particles.rs byte for byte.
//
// A soft one, in a pass with the view's distances (view_distances.slang), fades out in front of
// what's opaque behind it. It shows by smoothstep of the gap along the view, over its softness:
// linear would show a faint line at each end of the fade.
//
// A lit one shows its color times the light that reaches it, as air.slang finds it. It scatters
// light alike every way, as a puff of smoke does, so it has no normal, and the vertex shader finds
// its light, once a corner. This compiles twice. Lit ones draw by the one with LIGHTS_AIR, so the
// shader of the others stays small.

#if defined(LIGHTS_AIR)
#include "shading.slang"
#include "fog.slang"
#include "air.slang"
#else
#include "mesh.slang"
#include "aerial.slang"
#include "fog.slang"
#endif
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
    // The frame's data, for its fog and haze.
    Frame* frame;
};
[[vk::push_constant]] ConstantBuffer<DrawPush> push;

struct Varyings {
    float4 position : SV_Position;
    // What the frame's fog and haze do to it, at its corners, as fog.slang's `fog_at` gives the fog's.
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
#if defined(LIGHTS_AIR)
    // The light it shows of a color of 1, exposed.
    float3 light;
#endif
};

// The quad's corners in index order, counterclockwise from its bottom left.
static const float2 CORNERS[4] = {
    float2(-0.5, -0.5),
    float2(0.5, -0.5),
    float2(0.5, 0.5),
    float2(-0.5, 0.5),
};

#if defined(LIGHTS_AIR)
// Whether a particle at `position`, whose corners are within `reach` of it, is past a side of the
// view. Its quad faces the view, so its corners are all as far ahead.
bool off_view(float3 position, float reach) {
    float4 middle = mul(push.clip_from_world, float4(position, 1.0));
    float2 right = mul(push.clip_from_world, float4(push.right, 0.0)).xy;
    float2 up = mul(push.clip_from_world, float4(push.up, 0.0)).xy;
    return any(abs(middle.xy) - reach * (abs(right) + abs(up)) > middle.w);
}

// Whether nothing lights the frame, so what's lit shows its color unlit, as shading.slang's `lit`
// has it.
bool unlit_frame(Frame* frame) {
    return frame.light_count == 0 && frame.specular_levels == 0 && frame.probes.irradiance == 0;
}

// The light that a particle `size` across of color 1 scatters toward the eye at `world`, exposed:
// the mean of what reaches it from every way.
float3 light_at(Frame* frame, float3 world, float size) {
    if (unlit_frame(frame)) {
        return float3(1.0);
    }
    float3 way = view_ray(*frame, world).way;
    // A lamp in the middle of a ball of radius r lights it by 3 / r^2 in the mean, a third as far
    // off squared. At a point, a puff that a lamp passes through would flash.
    float nearest2 = size * size / 12.0;
    float3 light = air_light_all_around(frame, world, -way)
        + lamps<true>(frame, world, way, 0.0, nearest2);
    return min(light * frame.exposure, BRIGHTEST);
}
#endif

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
#if defined(LIGHTS_AIR)
    out.light = float3(0.0);
#endif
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
#if defined(LIGHTS_AIR)
    // What no pixel shows isn't lit: off the view, no cluster says which lights reach it, and it
    // would take them all.
    if (off_view(position, 0.75 * size + max(streak, 0.0))) {
        out.position = float4(0.0, 0.0, -1.0, 1.0);
        return out;
    }
    // The quad's middle, from the particle.
    float2 middle = float2(0.0);
#endif
    // False for no stretch, one that isn't a number, and a particle at rest as seen.
    if (streak > 0.0) {
        float2 along = seen / length(seen);
        float2 across = float2(-along.y, along.x);
        placed = along * (corner.x * (size + streak) - streak * 0.5) + across * corner.y * size;
#if defined(LIGHTS_AIR)
        middle = along * (streak * -0.5);
#endif
    } else {
        float turn = particle.angle + spin * age;
        placed = float2(cos(turn) * corner.x - sin(turn) * corner.y,
                        sin(turn) * corner.x + cos(turn) * corner.y) * size;
    }
    float3 world = position + push.right * placed.x + push.up * placed.y;
    out.position = mul(push.clip_from_world, float4(world, 1.0));
    Frame frame = *push.frame;
    // Even unlit, hazed: the light of a fire far off is dimmed on its way as its smoke's is. The haze
    // is past the fog.
    float4 fog = fog_at(frame, world);
    float4 haze = aerial_at(frame.aerial, frame.camera, frame.exposure, world);
    out.fog = float4(haze.rgb * fog.a + fog.rgb, haze.a * fog.a);
#if defined(LIGHTS_AIR)
    // Halfway from the middle to the corner. A pixel of a puff shows light from all through its
    // depth there, which changes less over the puff than the light at its face does. And corners
    // reach into the ground and walls it stands by.
    float2 lit = 0.5 * (middle + placed);
    out.light = light_at(push.frame, position + push.right * lit.x + push.up * lit.y, size);
#endif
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
#if defined(LIGHTS_AIR)
    premultiplied *= input.light;
#endif
    // What adds or covers next to nothing changes no pixel, but its ID would hide what's behind it
    // from picks. It writes no depth, so it keeps early depth testing.
    float shown = input.additive != 0 ? max(premultiplied.r, max(premultiplied.g, premultiplied.b))
                                      : alpha;
    if (!(shown >= 1.0 / 1024.0) || split_away(push.frame.split, input.position)) {
        discard;
    }
    Drawn out;
    // Fogged, even unlit: one far off in fog fades into it as what's behind does, and one that
    // adds its light adds less.
    float4 color_out = float4(premultiplied, input.additive != 0 ? 0.0 : alpha);
    out.color = fogged_premultiplied(input.fog, color_out);
    out.id = input.id;
    out.motion = float4(0.0, 0.0, 0.0, saturate(shown));
#if defined(LIGHTS_AIR)
    float v = unlit_frame(push.frame) ? 0.0 : out.color.a;
    out.lit = float4(v, v, v, out.color.a);
#else
    out.lit = float4(0.0, 0.0, 0.0, out.color.a);
#endif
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
