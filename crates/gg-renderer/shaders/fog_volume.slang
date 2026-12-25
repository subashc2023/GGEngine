// The fog's volume, as src/fog.rs's `FogPass` records it: froxels across and down the view's ways,
// and in slices from the eye that thicken with distance (fog.slang's `volume_depth`).
//
// - `air_main`, a group a column, where the view has bounce light: the light from all around that
//   the probes bring to the air and it scatters toward the eye (air.slang's `air_light`), in cells
//   of 2 froxels each way, since probes stand far apart. In alpha, how far away the farthest that
//   the column shows is.
// - `light_main`, a thread a froxel: the fog's density and the light it scatters toward the eye,
//   per unit of density: from all around by those cells, or else the sky's in the share the cover
//   lets reach it (`sky_seen`), the sun's shadowed, and the point and spot lights' that light
//   everywhere or in its cluster, shadowed, by the same phase function. A frame without history
//   lights the froxel's middle; others light an antithetic pair mirrored through the middle,
//   averaging the density, shadow and sky share across both points (half the sky's ways at each)
//   while taking phase, irradiance and lamps at the first. Each frame's light is blended into the
//   last frame's where the froxel's middle was then, so a still view holds still without blurring
//   neighbors together, slices don't band and shadows' edges don't step.
//
//   What's lit behind all that its column shows would shine through a thin wall, as the slice that
//   the wall crosses is lit whole. So nothing is lit farther than that. A cell isn't lit farther
//   than what its middle shows, since cells are wide, and what's past a side wall would blend in.
//   Once what hid a froxel leaves, it starts over from its own light (`lit_itself`).
// - `sum_main`, a thread a column: from the eye out, the light scattered toward the eye and the
//   share let through, to each slice's far side. A slice's step is Hillaire's energy-conserving one
//   ("Physically Based and Unified Volumetric Rendering in Frostbite", 2015): over a thickness `d`
//   of density `σ` lit by `L`, it scatters `L * (1 - e^(-σd))` and lets `e^(-σd)` through. Fog
//   nearer than its start counts for nothing.
//
// fog.slang's `fog_along` reads the sums. `VolumePush` matches `VolumePush` in src/fog.rs field for
// field.

#define LIGHTS_AIR
#include "shading.slang"
#include "fog.slang"
#include "air.slang"

[[vk::binding(0, 0)]] Texture2D<float> depths[];
[[vk::binding(2, 0)]] [format("rgba16f")] RWTexture3D<float4> written[];
[[vk::binding(2, 0)]] [format("rgba16f")] RWTexture2DArray<float4> written_2d[];

// Ways a frame that blends into the last looks across its pair (half at each point), and a frame
// without history.
static const uint WAYS = 6;
static const uint FRESH_WAYS = 16;
// Distances each way looks at, and how far: `MARCH` in src/fog/cover.rs.
static const uint STEPS = 8;
static const float MARCH = 16.0;

// The fog's cover: `CoverData` in src/fog/cover.rs, which says how its texels lie.
struct Cover {
    float2 corner;
    float per_unit;
    float bottom;
    float rise;
    uint size;
    uint texture;
    uint unused;
};

// What the frame's light takes of the frame and the one before: `VolumeFrame` in src/fog.rs.
struct VolumeFrame {
    // From clip space to the world, unjittered: each froxel's ways.
    float4x4 world_from_clip;
    // The frame before's world to clip space, unjittered, and its eye: where a point was among its
    // froxels.
    float4x4 last_clip_from_world;
    float3 last_eye;
    // The share of the frame's light kept, blended into the frame before's.
    float blend;
    // Where in its froxel the frame samples, 0 to 1 each way, before each froxel's own turn.
    float3 jitter;
    // How far round the frame turns the ways a point looks for the sky, 0 to 1, before each
    // froxel's own turn.
    float turn;
    // Its texture slot is 0 where nothing covers the fog, or the probes say what does.
    Cover cover;
    // Takes the light the frame before kept to this one's exposure.
    float rescale;
    uint unused[3];
};

struct VolumePush {
    Frame* frame;
    VolumeFrame* volume;
    // The froxels across and down.
    uint2 size;
    // Lighting: the light's storage slot. Summing: its texture slot.
    uint light;
    // Summing: the sums' storage slot.
    uint sums;
    // Lighting: the light the frame before lit, a texture slot, or 0 for none to blend into.
    uint history;
    // Lighting: a 2D storage slot: in red, the light from all around at the far slice over the open
    // sky's; in green, how many slices away what the column shows ends.
    uint far_sky;
    // Lighting: the frame before's, a texture slot, or 0 for none.
    uint far_sky_history;
    // The light from all around that the probes bring: its storage slot as it's found, its texture
    // slot for lighting, or 0 without bounce light.
    uint air;
    // Finding that: the view's depth, a texture slot, and its size.
    uint depth;
    uint unused;
    uint2 view;
};
[[vk::push_constant]] ConstantBuffer<VolumePush> push;

// The cover's height over `xz`, from its texel there: its highest opaque surface, or its bottom
// where there's none. Past its edges, its edges' texels.
float cover_height(Cover cover, float2 xz) {
    int2 texel = clamp(int2(floor((xz - cover.corner) * cover.per_unit)), 0, int(cover.size) - 1);
    return cover.bottom + depths[cover.texture].Load(int3(texel, 0)) * cover.rise;
}

// The share of the sky's light that fog of phase function `g` at `point` would scatter along the
// eye's `eye_way`, 0 to 1, that reaches it, as the cover hides it: none under cover; else the share
// above the horizon over `ways` azimuths, turned by `turn` (0 to 1). The horizon is sought at
// `STEPS` distances from a texel to `MARCH`, a geometric series moved along by `along` (0 to 1) of
// a step.
//
// Each azimuth's slice of the upper sky is two, above and below its horizon. They count by their
// solid angles, 1 - sin(elevation) and sin(elevation), times the phase function toward their
// middles. So between walls, where the sky shows overhead alone, a view along the ground gets
// little of it. What's under an overhang sees no sky past the overhang's side, and a narrow gap
// seen past its edge lets in a little more than it should: the first distance past an edge is up to
// a step's ratio beyond it.
float sky_seen(Cover cover, float g, float3 point, float3 eye_way, uint ways, float turn,
               float along) {
    float texel = 1.0 / cover.per_unit;
    if (cover_height(cover, point.xz) > point.y + texel) {
        return 0.0;
    }
    // Each step's distance is `ratio` times the last's, from a texel to `MARCH` over the steps.
    float ratio = pow(MARCH * cover.per_unit, 1.0 / float(STEPS));
    float first = texel * pow(ratio, along);
    float seen = 0.0;
    float whole = 0.0;
    for (uint i = 0; i < ways; i++) {
        float angle = 2.0 * PI * (float(i) + turn) / float(ways);
        float2 way = float2(cos(angle), sin(angle));
        // The sine of the horizon's elevation that way, at least 0.
        float horizon = 0.0;
        float distance = first;
        for (uint step = 0; step < STEPS; step++) {
            float above = cover_height(cover, point.xz + way * distance) - point.y;
            if (above > 0.0) {
                horizon = max(horizon, above * rsqrt(above * above + distance * distance));
            }
            distance *= ratio;
        }
        float2 middles = float2(0.5 + 0.5 * horizon, 0.5 * horizon);
        float2 level = sqrt(1.0 - middles * middles);
        float open = (1.0 - horizon)
            * fog_phase(g, eye_way, float3(way.x * level.x, middles.x, way.y * level.x));
        seen += open;
        whole += open
            + horizon * fog_phase(g, eye_way, float3(way.x * level.y, middles.y, way.y * level.y));
    }
    return seen / whole;
}

// The unit way from the eye to where `at`, 0 to 1 across and down, is in the view.
float3 way_to(VolumeFrame volume, float3 eye, float2 at) {
    // Through the near plane, reversed depth 1.
    float4 near = mul(volume.world_from_clip, float4(at * 2.0 - 1.0, 1.0, 1.0));
    return normalize(near.xyz / near.w - eye);
}

// How far from the eye what the view shows at `at` is, by its depth `depth`: as far as a half float
// goes where nothing opaque does.
float distance_shown(VolumeFrame volume, float3 eye, float2 at, float depth) {
    if (!(depth > 0.0)) {
        return 65504.0;
    }
    float4 shown = mul(volume.world_from_clip, float4(at * 2.0 - 1.0, depth, 1.0));
    return min(length(shown.xyz / shown.w - eye), 65504.0);
}

// The point at `place`, 0 to 1 each way, in `froxel`, and in `way` the unit way to it from the
// eye. In depth, `place` is within what of the froxel is nearer than `farthest` slices, or there.
float3 froxel_point(VolumeFrame volume, Fog fog, float3 eye, uint3 froxel, float3 place,
                    float farthest, out float3 way) {
    way = way_to(volume, eye, (float2(froxel.xy) + place.xy) / float2(push.size));
    float slices = min(float(froxel.z), farthest)
        + place.z * saturate(farthest - float(froxel.z));
    return eye + way * volume_distance(fog, slices / FOG_SLICES);
}

// Whether the frame before lit what's at `then` among its froxels, 0 to 1 each way, where it is. What
// its column hid, it lit where the column ended, which would trail behind whatever moves away.
bool lit_itself(float3 then) {
    Texture2D far = textures[push.far_sky_history];
    float2 at = then.xy * float2(push.size) - 0.5;
    float2 part = frac(at);
    // The share of the four columns blended there that hid it: next to none in a still view, which
    // reads one.
    float hidden = 0.0;
    for (uint i = 0; i < 4; i++) {
        uint2 step = uint2(i & 1, i >> 1);
        int2 column = clamp(int2(floor(at)) + int2(step), 0, int2(push.size) - 1);
        float2 share = select(step != 0, part, 1.0 - part);
        if (then.z * FOG_SLICES - 0.5 >= far.Load(int3(column, 0)).g) {
            hidden += share.x * share.y;
        }
    }
    return hidden < 0.01;
}

// The fog's density at `point`, as fog.slang's height fog has it, before its start.
float fog_density(Fog fog, float3 point) {
    return fog.density * exp(min(fog.falloff * (fog.height - point.y), DENSEST));
}

// Froxels to a cell of the probes' light, each way: `CELL` in src/fog.rs. And the cells deep, which
// `FOG_SLICES` fill.
static const uint CELL = 2;
static const uint CELL_SLICES = 32;

// How many cells across and down the froxels take.
uint2 cells() {
    return (push.size + CELL - 1) / CELL;
}

// The farthest depth that a column of cells shows, as bits, which sort as reversed depths do.
groupshared uint shown;

[shader("compute")]
[numthreads(1, 1, CELL_SLICES)]
void air_main(uint3 cell: SV_DispatchThreadID) {
    if (cell.z == 0) {
        shown = asuint(1.0);
    }
    GroupMemoryBarrierWithGroupSync();
    // Every other pixel across and down of the column's and of a froxel's round it, since what's
    // seen past a column blends with it. The column's cells share them out.
    uint2 first = (max(cell.xy * CELL, 1) - 1) * push.view / push.size;
    uint2 last = min(((cell.xy + 1) * CELL + 1) * push.view / push.size, push.view);
    uint2 sides = (last - first + 1) / 2;
    float farthest = 1.0;
    for (uint i = cell.z; i < sides.x * sides.y; i += CELL_SLICES) {
        int2 pixel = int2(first + 2 * uint2(i % sides.x, i / sides.x));
        farthest = min(farthest, depths[push.depth].Load(int3(pixel, 0)));
    }
    InterlockedMin(shown, asuint(farthest));
    GroupMemoryBarrierWithGroupSync();
    Frame* frame = push.frame;
    VolumeFrame volume = *push.volume;
    float3 eye = frame.eye.xyz;
    float2 at = (float2(cell.xy) + 0.5) * float(CELL) / float2(push.size);
    float3 way = way_to(volume, eye, at);
    int2 middle = int2(min(at * float2(push.view), float2(push.view) - 1.0));
    float seen = depths[push.depth].Load(int3(middle, 0));
    float distance = min(volume_distance(frame.fog, (float(cell.z) + 0.5) / float(CELL_SLICES)),
                         distance_shown(volume, eye, at, seen));
    written[push.air][cell] = float4(air_light(frame, eye + way * distance, way),
                                     distance_shown(volume, eye, at, asfloat(shown)));
}

[shader("compute")]
[numthreads(4, 4, 4)]
void light_main(uint3 froxel: SV_DispatchThreadID) {
    if (froxel.x >= push.size.x || froxel.y >= push.size.y) {
        return;
    }
    Frame* frame = push.frame;
    VolumeFrame volume = *push.volume;
    Fog fog = frame.fog;
    float3 eye = frame.eye.xyz;
    float3 way;
    float3 p;
    float density;
    float3 sunlit;
    // How many slices away what the froxel's column shows ends.
    float farthest = FOG_SLICES;
    if (push.air != 0) {
        // The cells' alpha is alike all down a column.
        farthest = volume_depth(fog, volumes[push.air].Load(int4(int3(froxel / CELL), 0)).a)
            * FOG_SLICES;
    }
    float sky = 1.0;
    if (push.history == 0) {
        // A frame with nothing to blend into samples the froxels' middles, and looks for the sky
        // fixed ways at the steps' middles.
        p = froxel_point(volume, fog, eye, froxel, float3(0.5, 0.5, 0.5), farthest, way);
        density = fog_density(fog, p);
        sunlit = air_sunlit(frame, p);
        if (volume.cover.texture != 0) {
            sky = sky_seen(volume.cover, fog.anisotropy, p, way, FRESH_WAYS, 0.5, 0.5);
        }
    } else {
        // Turn the frame's place, and its ways and steps, by each froxel's own hash (Cranley and
        // Patterson's rotation), so neighbors, and the slices along a way, don't move alike and
        // brighten and darken together. Pair each point with its mirror through the middle so
        // straight edges and linear density changes cancel across the froxel.
        uint2 turn = pcg2d(uint2(froxel.x | (froxel.y << 16), froxel.z));
        uint2 next = pcg2d(turn);
        float3 turned = float3(turn, next.x) * (1.0 / 4294967296.0);
        float3 place = frac(volume.jitter + turned);
        float2 spun = float2(next.y, pcg2d(next).x) * (1.0 / 4294967296.0);
        float2 looks = frac(volume.turn + spun);
        p = froxel_point(volume, fog, eye, froxel, place, farthest, way);
        float3 q_way;
        float3 q = froxel_point(volume, fog, eye, froxel, 1.0 - place, farthest, q_way);
        density = 0.5 * (fog_density(fog, p) + fog_density(fog, q));
        sunlit = 0.5 * (air_sunlit(frame, p) + air_sunlit(frame, q));
        if (volume.cover.texture != 0) {
            float g = fog.anisotropy;
            sky = 0.5 * (sky_seen(volume.cover, g, p, way, WAYS / 2, looks.x, looks.y)
                         + sky_seen(volume.cover, g, q, q_way, WAYS / 2, frac(looks.x + 0.5),
                                    1.0 - looks.y));
        }
    }
    float3 light = fog_light(*frame, way, sunlit, push.air == 0 ? sky : 0.0);
    if (push.air != 0) {
        float3 at = (float3(froxel) + 0.5) / float3(float2(cells() * CELL), FOG_SLICES);
        float3 around = volumes[push.air].SampleLevel(samplers[LINEAR_CLAMP], at, 0.0).rgb;
        light += around;
        if (froxel.z == uint(FOG_SLICES) - 1) {
            // Past here the closed form scales the open sky's light by one number.
            float open = luminance(fog_light(*frame, way, float3(0.0), 1.0));
            sky = open > 0.0 ? min(luminance(around) / open, 65504.0) : 0.0;
        }
    }
    float3 lamplight = lamps<false>(frame, p, way, fog.anisotropy, 0.0) * fog.scattered;
    float4 lit = float4(light + lamplight, density);
    float far_sky = sky;
    if (push.history != 0) {
        // Where the froxel's middle was among the frame before's froxels, so a still view reads
        // its own texel without mixing neighbors in.
        float3 mid_way;
        float3 middle = froxel_point(volume, fog, eye, froxel, float3(0.5, 0.5, 0.5), FOG_SLICES,
                                     mid_way);
        float4 clip = mul(volume.last_clip_from_world, float4(middle, 1.0));
        float3 then = float3(clip.xy / clip.w * 0.5 + 0.5,
                             volume_depth(fog, length(middle - volume.last_eye)));
        if (clip.w > 0.0 && all(then >= 0.0) && all(then <= 1.0) && lit_itself(then)) {
            SamplerState clamp_ = samplers[LINEAR_CLAMP];
            float4 last = volumes[push.history].SampleLevel(clamp_, then, 0.0);
            last.rgb *= volume.rescale;
            lit = lerp(last, lit, volume.blend);
            if (froxel.z == uint(FOG_SLICES) - 1) {
                float last_sky = textures[push.far_sky_history].SampleLevel(clamp_, then.xy, 0.0).r;
                far_sky = lerp(last_sky, far_sky, volume.blend);
            }
        }
    }
    written[push.light][froxel] = lit;
    if (froxel.z == uint(FOG_SLICES) - 1) {
        written_2d[push.far_sky][uint3(froxel.xy, 0)] = float4(far_sky, farthest, 0.0, 1.0);
    }
}

[shader("compute")]
[numthreads(8, 8, 1)]
void sum_main(uint3 column: SV_DispatchThreadID) {
    if (column.x >= push.size.x || column.y >= push.size.y) {
        return;
    }
    Fog fog = push.frame.fog;
    Texture3D light = volumes[push.light];
    float3 scattered = float3(0.0, 0.0, 0.0);
    float through = 1.0;
    float from = 0.0;
    for (uint slice = 0; slice < uint(FOG_SLICES); slice++) {
        float to = volume_distance(fog, float(slice + 1) / FOG_SLICES);
        float4 lit = light.Load(int4(int2(column.xy), int(slice), 0));
        float passed = exp(-lit.a * max(to - max(from, fog.start), 0.0));
        scattered += through * lit.rgb * (1.0 - passed);
        through *= passed;
        written[push.sums][uint3(column.xy, slice)] = float4(scattered, through);
        from = to;
    }
}
