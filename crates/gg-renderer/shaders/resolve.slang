// The view's rough reflections, averaged from a ray a pixel: what each surface's GGX lobe shows,
// before its Fresnel and albedo, which shading multiplies by.
//
// reflections.slang and trace.slang trace each pixel's ray along a way of its own lobe, a wide one's
// as seldom as every 16th frame. `resolve_main` averages them twice, a pixel a thread, and says how
// seldom the next is due:
//
// - Over the pixels round it, whose rays' hits it takes as its own. Each is weighed by what this
//   pixel's lobe reflects from the hit over the density the ray was drawn by: a ratio estimator
//   (Stachowiak, "Stochastic Screen-Space Reflections", 2015). The density is by solid angle seen
//   from here, which grows with the hit's distance squared from here over that from its own pixel.
//   So neighbors add rays without widening the lobe.
// - Over the frames before, found where the reflection was then: at the image of what's reflected,
//   as far behind the surface as the rays went, and else where the surface was.
//
// Neighbors come from an ellipse as wide as the lobe's image: long toward the surface's normal on
// screen, narrower across at a glance, as GGX's lobe is, and as much smaller on a curve as its
// normals turn. Bumps don't count as curves: a few pixels' rays find too few of a street's lamps,
// and leave specks.
//
// A lobe under `THIN` takes no neighbors, and few frames while nothing moves: antialiasing
// averages what a pixel spans, and what's averaged before it blurs twice. Where one stray ray is
// far brighter than white, it does take both, because antialiasing would dim it.
//
// The history is long only while it's right:
//
// - A lobe shows things at many distances, whose images part as the view steps, and one place of
//   the last frame holds the light of one. So the faster they part, beside how wide the lobe blurs
//   them, the fewer frames it holds, and fewest where rays lately hit what moves.
// - Changes in place are found by the light. The history is held to a mean of the last `FAST` or
//   so, and each of its channels to this frame's, give or take the deviations the rays' own spread
//   says such means stray by. What's past that is dropped, and counts as far fewer frames.
//
// `Resolve` and `Push` match `Resolve` and `ResolvePush` in src/reflections.rs, field for field.
// Positions are in the world, from the eye.

#include "common.slang"
#include "lobe.slang"

[[vk::binding(0, 0)]] Texture2D textures[];
[[vk::binding(1, 0)]] SamplerState samplers[];
[[vk::binding(2, 0)]] [format("rgba16f")] RWTexture2DArray<float4> storage[];

struct Resolve {
    // From the world, from this frame's eye, to this frame's and the last's clip space, without
    // antialiasing's offsets.
    float4x4 clip_from_here;
    float4x4 previous_clip_from_here;
    // The way through texture coordinates `uv`, a unit ahead of the view: `across * uv.x +
    // down * uv.y + corner`. This frame's as it's drawn, then the last's, as it was.
    float4 across;
    float4 down;
    float4 corner;
    float4 previous_across;
    float4 previous_down;
    // In W, not 0 if there's a last frame to take from.
    float4 previous_corner;
    // The last frame's eye, from this one's, and what the last frame's light is multiplied by.
    float3 previous_eye;
    float scale;
    // View-space depth from the view's: `depth_mul / (depth_add + z)`.
    float depth_mul;
    float depth_add;
    uint2 size;
    // Bindless textures: each pixel's light times its trust, and its trust; its surface; and the
    // last frame's surfaces, light and `kept`.
    uint light;
    uint surfaces;
    uint previous_surfaces;
    uint previous_light;
    uint previous_kept;
    // Storage slots: this frame's light, and `kept`: the frames it holds and how seldom the next ray
    // is due, as `held_packed` has them; the variance of one frame's mean; how far the rays went, as
    // `with_motion` has it; and the last few frames' mean luminance.
    uint target;
    uint kept;
    // As `Trace::noise` in reflections.slang.
    uint noise;
    // Bindless textures, or 0: world-space motion of what drew each of `depths`.
    uint2 motions;
    uint2 depths;
    // Pixels a unit spans a unit ahead.
    float per_unit;
    uint unused;
    // The last frame's size, which `size` may not be.
    uint2 previous_size;
};

struct Push {
    Resolve* resolve;
    // Reflections' depth pyramid: its first level is the view's nearest front and farthest back.
    float2* pyramid;
    // Each pixel's ray, as `ray_packed` has it.
    uint2* found;
};
[[vk::push_constant]] ConstantBuffer<Push> push;

// Pixels across and down a workgroup: `GROUP` in src/reflections.rs.
static const uint GROUP = 8;

// The pixels each takes rays from, beside its own; and more where its history is short, or where
// one frame's mean strays by more than `GRAINY` of the light, as where a small bright light is
// reflected.
static const uint NEIGHBORS = 8;
static const uint NEIGHBORS_UNSETTLED = 24;
static const float YOUNG = 8.0;
static const float GRAINY = 0.25;
// The rays that a pixel's ellipse holds for each it may take, where they're due as seldom as they may
// be. Pixels beside each other then share few of them. With fewer, their light strays alike, in
// blotches that antialiasing leaves.
static const float POOLED = 3.0;
// The ellipse's radius over the lobe's blur (`BLUR_PER_ALPHA`), its least, and its most as a share
// of the view's height.
static const float RADIUS_PER_BLUR = 1.5;
static const float RADIUS_LEAST = 1.5;
static const float RADIUS_MOST = 0.02;
// As shading.slang's: a reflection's blur in pixels, per pixel its lobe spreads and unit of alpha.
static const float BLUR_PER_ALPHA = 1.093;
// The most a neighbor's ray weighs, over what the lobe shows of what's its mirror's way, about what
// a ray of the pixel's own weighs: 4 for a metal.
static const float WEIGHT_MOST = 4.0 / 0.75;
// The widest lobe, in pixels of blur, that antialiasing averages; the frames it holds where nothing
// moves, a round of antialiasing's offsets; and the most its light may stray from frame to frame,
// as luminance over white squared.
static const float THIN = 0.5;
static const float THIN_HELD = 8.0;
static const float THIN_STRAYS = 1.0;
// The most frames a history holds.
static const float HELD_MOST = 128.0;
// The frames held as the view moves: this times the lobe's blur over how far the images of what's
// near and far part a frame, to the power of 2/3; and the fewest. What H frames hold lags by H
// steps, and strays by chance as 1 / sqrt(H): their squares' sum is least at that power. This fits
// floors of roughness 0.1 to 0.45 to the paths as the view moves, at 3 speeds.
static const float HELD_PER_BLUR = 1.3;
static const float HELD_LEAST = 2.0;
// The most those images may part a frame for a lobe under `THIN` to hold any, as a share of the
// view's height.
static const float THIN_APART = 0.0002;
// The frames the short mean holds, as a share of each new one, and the variance left in it then.
static const float FAST = 1.0 / 4.0;
static const float FAST_VARIANCE = FAST / (2.0 - FAST);
// The deviations of the short mean the history may stray from it by, and the share of its light
// beside.
static const float STRAY = 2.0;
static const float STRAY_LEAST = 0.02;
// The deviations of one frame's mean each of the history's channels may stray from it by.
static const float STRAY_ONCE = 3.0;
// How many times as far where nothing moves: neither the view, the surface, nor lately what its
// rays hit. Chance alone passes the least of these a few times a second somewhere in a view, which
// drops a part of a history that was right.
static const float STRAY_STILL = 1.6;
// The most a history holds where the rays round it lately hit what moves; what's left of that a
// frame later, rounded down to one of the steps it's kept in, so that none is after 15 frames; and
// those steps.
static const float HELD_MOVING = 2.0;
static const float MOVING_FADES = 0.95;
static const float MOVING_STEPS = 15.0;
// The most one ray may add to a mean of so many frames past its share of the rest, as a share of
// what the frame's others and the last few frames found, and of white beside. A ray that meets a
// lamp from a bumpy street is a speck until frames enough hold its like. So a short history shows
// less of small bright lights than a long one.
static const float SPECK = 0.5;
static const float SPECK_LEAST = 0.004;
// How far a surface kept may lie off this one's plane and still be it, as a share of its depth.
static const float PLANE_SLACK = 0.01;
// The least cosine between two normals of one surface.
static const float ALIKE = 0.9;

float view_depth(float z) {
    return min(push.resolve->depth_mul / (push.resolve->depth_add + z), FARTHEST);
}

// A distance `d` past a point `from` ahead as the share of the whole way, which the reflection's
// place on screen moves by evenly: 1 for the sky.
float parallax_of(float d, float from) {
    return d >= RAY_ESCAPED * 0.99 ? 1.0 : d / (d + from);
}

// `parallax`, and in whole numbers above it, how lately a ray hit what moves: `moving`, from 1, in
// this frame, to 0.
float with_motion(float parallax, float moving) {
    return floor(moving * MOVING_STEPS + 0.5) + saturate(parallax) * 0.98;
}

float without_motion(float packed) {
    return saturate(frac(packed) / 0.98);
}

struct Sums {
    float4 light;
    float weight;
    float squares;
    // Of the light's squares, a channel at a time.
    float3 light2;
    float parallax;
    // The ray that adds the most light, times its weight, its luminance alike, and its weight.
    float3 top;
    float top_lit;
    float top_weight;
    // Whether any hit what moves about its surface.
    bool moves;
};

struct Here {
    float3 at;
    float ahead;
    Lobe lobe;
    float roughness;
    // `lobe_shown` of its lobe.
    float shown;
};

// Adds pixel `pixel`'s ray to `sums`, as `here`'s lobe takes it.
void take_ray(Resolve resolve, Here here, int2 pixel, bool own, inout Sums sums) {
    uint at = uint(pixel.y) * resolve.size.x + uint(pixel.x);
    float went;
    float density;
    uint2 packed = push.found[at];
    float3 way = ray_unpacked(packed, went, density);
    if (!(density > 0.0)) {
        return;
    }
    float weight = 1.0;
    float from_here = went;
    if (!own) {
        float4 surface = textures[resolve.surfaces].Load(int3(pixel, 0));
        float2 traits = lobe_surface(surface.z);
        float3 normal = lobe_from_octahedral(surface.xy);
        float2 uv = (float2(pixel) + 0.5) / float2(resolve.size);
        float3 there =
            (resolve.across.xyz * uv.x + resolve.down.xyz * uv.y + resolve.corner.xyz)
            * abs(surface.w);
        float3 between = there - here.at;
        if (surface.z < 1.0 || abs(dot(between, here.lobe.n)) > PLANE_SLACK * here.ahead
            || dot(normal, here.lobe.n) < ALIKE || abs(traits.x - here.roughness) > 0.1) {
            return;
        }
        if (went < RAY_ESCAPED * 0.99) {
            float3 hit = between + way * went;
            float far2 = max(dot(hit, hit), 1.0e-12);
            from_here = sqrt(far2);
            way = hit / from_here;
            density *= far2 / (went * went);
        }
    }
    weight = lobe_reflects(here.lobe, way) / density;
    if (!own) {
        weight = min(weight, WEIGHT_MOST * here.shown);
    }
    if (!(weight > 0.0)) {
        return;
    }
    float4 light = textures[resolve.light].Load(int3(pixel, 0));
    float lit = luminance(light.rgb);
    sums.light += weight * light;
    sums.weight += weight;
    sums.squares += weight * weight;
    sums.light2 += weight * light.rgb * light.rgb;
    if (weight * lit > sums.top_lit) {
        sums.top = weight * light.rgb;
        sums.top_lit = weight * lit;
        sums.top_weight = weight;
    }
    sums.parallax += weight * parallax_of(from_here, here.ahead);
    sums.moves = sums.moves || ray_moves(packed);
}

bool inside(Resolve resolve, int2 pixel) {
    return all(pixel >= 0) && all(pixel < int2(resolve.size));
}

// The pixel nearest `pixel` whose ray stands for its own in this frame, or `pixel`. `every`: how
// seldom the rays round it are likely due, looked at first.
int2 ray_beside(Resolve resolve, int2 pixel, uint every) {
    uint frame = resolve.noise - 1u;
    int2 likely = ray_near(pixel, frame, every);
    if (inside(resolve, likely)
        && push.found[uint(likely.y) * resolve.size.x + uint(likely.x)].y != 0u) {
        return likely;
    }
    if (!inside(resolve, pixel)) {
        return pixel;
    }
    // Where it waits, how seldom it's due.
    uint2 packed = push.found[uint(pixel.y) * resolve.size.x + uint(pixel.x)];
    return packed.y == 0u ? ray_near(pixel, frame, max(packed.x, 1u)) : pixel;
}

struct Past {
    float4 light;
    // `parallax_of`'s share alone in Z.
    float4 kept;
    float weight;
    // How lately its rays hit what moves, as `with_motion` has it.
    float moving;
};

// Whether the last frame's texel `texel` showed the surface at `at` then, from this frame's eye, of
// normal `n`: not where it's outside the view.
bool showed(Resolve resolve, int2 texel, float3 at, float ahead, float3 n, float roughness) {
    if (any(texel < 0) || any(texel >= int2(resolve.previous_size))) {
        return false;
    }
    float4 surface = textures[resolve.previous_surfaces].Load(int3(texel, 0));
    if (surface.z < 1.0) {
        return false;
    }
    float2 uv = (float2(texel) + 0.5) / float2(resolve.previous_size);
    float3 there = resolve.previous_eye
        + (resolve.previous_across.xyz * uv.x + resolve.previous_down.xyz * uv.y
           + resolve.previous_corner.xyz) * abs(surface.w);
    return abs(dot(there - at, n)) <= PLANE_SLACK * ahead
        && dot(lobe_from_octahedral(surface.xy), n) >= ALIKE
        && abs(lobe_surface(surface.z).x - roughness) <= 0.1;
}

// Adds the last frame's texel `texel` to `past` by `weight`, if it `showed` this surface.
void take_past(Resolve resolve, int2 texel, float weight, float3 at, float ahead, float3 n,
               float roughness, inout Past past) {
    if (weight <= 0.0 || !showed(resolve, texel, at, ahead, n, roughness)) {
        return;
    }
    past.light += weight * textures[resolve.previous_light].Load(int3(texel, 0));
    float4 kept = textures[resolve.previous_kept].Load(int3(texel, 0));
    past.moving = max(past.moving, floor(kept.z) / MOVING_STEPS);
    kept.x = held_frames(kept.x);
    kept.z = without_motion(kept.z);
    past.kept += weight * kept;
    past.weight += weight;
}

// What the last frame held round `texel`, a place in its pixels from the first's middle, of the
// surface at `at` then: bilinear, or where none of the 4 is that surface, any of those round them.
// `in_4`: of a lobe with one in 4 of its surface's pixels, bilinear between those.
Past past_at(Resolve resolve, float2 texel, float3 at, float ahead, float3 n, float roughness,
             bool in_4) {
    Past past = { float4(0.0), float4(0.0), 0.0, 0.0 };
    int apart = in_4 ? 2 : 1;
    texel = in_4 ? (texel - 1.0) * 0.5 : texel;
    float2 corner = floor(texel);
    float2 f = texel - corner;
    // A still view's rounding.
    f = select(f < 0.01, float2(0.0), select(f > 0.99, float2(1.0), f));
    int2 first = in_4 ? int2(corner) * 2 + 1 : int2(corner);
    for (int y = 0; y < 2; y++) {
        for (int x = 0; x < 2; x++) {
            float weight = (x == 0 ? 1.0 - f.x : f.x) * (y == 0 ? 1.0 - f.y : f.y);
            take_past(resolve, first + int2(x, y) * apart, weight, at, ahead, n, roughness, past);
        }
    }
    if (past.weight < 0.05 && !in_4) {
        int2 nearest = int2(floor(texel + 0.5));
        static const int2 ROUND[4] = { int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1) };
        for (uint i = 0; i < 4; i++) {
            take_past(resolve, nearest + ROUND[i], 1.0, at, ahead, n, roughness, past);
        }
    }
    return past;
}

// Where `pixel` was in the last frame if it `moved` so far over the view since, in that frame's texels
// from the first's middle.
float2 texel_then(Resolve resolve, uint2 pixel, float2 moved) {
    float2 size = float2(resolve.previous_size);
    return (float2(pixel) + 0.5) * (size / float2(resolve.size)) - 0.5 + moved * size;
}

// Where the last frame showed `then`, by where this one shows `now`, both from this frame's eye, in
// its texels from the first's middle, for `pixel`; false if behind it.
bool shown_then(Resolve resolve, uint2 pixel, float3 now, float3 then, out float2 texel) {
    float4 here = mul(resolve.clip_from_here, float4(now, 1.0));
    float4 there = mul(resolve.previous_clip_from_here, float4(then, 1.0));
    float2 moved = there.xy / there.w - here.xy / here.w;
    texel = texel_then(resolve, pixel, moved * 0.5);
    return there.w > 0.0;
}

// How far what's reflected round `pixel` is, as `parallax_of` has it from `ahead`: the mean of 5
// rays there, as the pixel's own may wait for a later frame. 0 where none went.
float parallax_round(Resolve resolve, int2 pixel, float ahead, bool in_4) {
    static const int2 ROUND[5] = { int2(0, 0), int2(-3, -1), int2(1, -3), int2(3, 1), int2(-1, 3) };
    float sum = 0.0;
    float count = 0.0;
    for (uint i = 0; i < 5; i++) {
        int2 near = pixel + ROUND[i];
        near = in_4 ? near | 1 : ray_beside(resolve, near, 1u);
        if (any(near < 0) || any(near >= int2(resolve.size))) {
            continue;
        }
        float went;
        float density;
        ray_unpacked(push.found[uint(near.y) * resolve.size.x + uint(near.x)], went, density);
        if (density > 0.0) {
            sum += parallax_of(went, ahead);
            count += 1.0;
        }
    }
    return count > 0.0 ? sum / count : 0.0;
}

// How the surface at a pixel curves: how far its normal turns a pixel across the screen and down
// it, and how fast it bulges, in radians a world unit, the mean of both, 0 where it's flat or
// hollow.
struct Curve {
    float3 across;
    float3 down;
    float bulge;
};

// How far a normal turns a pixel that turned by `before` over the 2 pixels before it and by `after`
// over the 2 after: their mean where they agree, as on a curve, and 0 where they're less than three
// quarters alike, as on bumps.
float3 steady_turn(float3 before, float3 after) {
    float sum = dot(before, before) + dot(after, after);
    float agree = sum > 1.0e-12 ? 2.0 * dot(before, after) / sum : 0.0;
    return 0.25 * (before + after) * saturate(4.0 * agree - 3.0);
}

// How the surface at `pixel` curves, from the normals and places 2 pixels to either side, where
// they're this surface's.
Curve curve_at(Resolve resolve, Here here, int2 pixel) {
    static const int2 SIDES[4] = { int2(-2, 0), int2(2, 0), int2(0, -2), int2(0, 2) };
    float3 turns[4] = { float3(0.0), float3(0.0), float3(0.0), float3(0.0) };
    float sum = 0.0;
    float count = 0.0;
    [ForceUnroll]
    for (uint i = 0; i < 4; i++) {
        int2 near = pixel + SIDES[i];
        if (any(near < 0) || any(near >= int2(resolve.size))) {
            continue;
        }
        float4 surface = textures[resolve.surfaces].Load(int3(near, 0));
        if (surface.z < 1.0) {
            continue;
        }
        float2 uv = (float2(near) + 0.5) / float2(resolve.size);
        float ahead = view_depth(push.pyramid[uint(near.y) * resolve.size.x + uint(near.x)].x);
        float3 between =
            (resolve.across.xyz * uv.x + resolve.down.xyz * uv.y + resolve.corner.xyz) * ahead
            - here.at;
        float far2 = dot(between, between);
        if (far2 > 0.01 * here.ahead * here.ahead || !(far2 > 0.0)) {
            continue;
        }
        float3 turn = lobe_from_octahedral(surface.xy) - here.lobe.n;
        sum += dot(turn, between) / far2;
        count += 1.0;
        turns[i] = (i & 1u) == 0u ? -turn : turn;
    }
    Curve curve;
    curve.across = steady_turn(turns[0], turns[1]);
    curve.down = steady_turn(turns[2], turns[3]);
    curve.bulge = count > 0.0 ? max(sum / count, 0.0) : 0.0;
    return curve;
}

// The world motion, since the last frame, of what's drawn at `pixel`.
float3 motion_at(Resolve resolve, int2 pixel) {
    if (all(resolve.motions == 0u)) {
        return float3(0.0);
    }
    float a = textures[resolve.depths.x].Load(int3(pixel, 0)).x;
    float b = textures[resolve.depths.y].Load(int3(pixel, 0)).x;
    uint motion = a >= b ? resolve.motions.x : resolve.motions.y;
    return motion != 0u ? textures[motion].Load(int3(pixel, 0)).xyz : float3(0.0);
}

// `v`, 0 or more, rounded to a half float up or down by `u`, 0 to 1, as often as keeps its mean. An
// image may round what's written toward 0, and a mean of `HELD_MOST` frames written each frame
// gathers that: it settled 2.5% too dark.
float4 rounded(float4 v, float4 u) {
    v = clamp(v, 0.0, BRIGHTEST);
    float4 step = max(asfloat(asuint(v) & 0x7F800000u), 6.1035e-5) / 1024.0;
    return floor(v / step + u) * step;
}

[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void resolve_main(uint3 thread: SV_DispatchThreadID) {
    Resolve resolve = *push.resolve;
    uint2 pixel = thread.xy;
    if (any(pixel >= resolve.size)) {
        return;
    }
    uint3 to = uint3(pixel, 0);
    float4 surface = textures[resolve.surfaces].Load(int3(int2(pixel), 0));
    if (surface.z < 1.0) {
        storage[resolve.target][to] = float4(0.0);
        storage[resolve.kept][to] = float4(0.0);
        return;
    }
    // A lobe that has one in 4 of its surface's pixels traces each every frame, and takes only those.
    bool in_4 = surface.w < 0.0;
    float2 traits = lobe_surface(surface.z);
    Here here;
    here.roughness = traits.x;
    float z = push.pyramid[pixel.y * resolve.size.x + pixel.x].x;
    here.ahead = view_depth(z);
    float2 uv = (float2(pixel) + 0.5) / float2(resolve.size);
    here.at =
        (resolve.across.xyz * uv.x + resolve.down.xyz * uv.y + resolve.corner.xyz) * here.ahead;
    float3 n = lobe_from_octahedral(surface.xy);
    float3 view = -normalize(here.at);
    here.lobe = lobe_of(n, view, traits.x, traits.y);
    here.shown = lobe_shown(here.lobe);

    float3 moved = motion_at(resolve, int2(pixel));
    bool remembers = resolve.previous_corner.w != 0.0;
    float2 surface_texel;
    Past past = { float4(0.0), float4(0.0), 0.0, 0.0 };
    remembers = shown_then(resolve, pixel, here.at, here.at - moved, surface_texel) && remembers;

    // Its own ray's density, 0 for none.
    float went;
    float density;
    ray_unpacked(push.found[pixel.y * resolve.size.x + pixel.x], went, density);
    // How far the reflection is: as the history had it where the surface was, or as this frame's
    // rays have it where the last didn't show the surface. Another's history says nothing of it,
    // nor of the frames it holds.
    float parallax;
    bool settled = false;
    float frames = 1.0;
    float lately = 0.0;
    // The square of how far this ray's light strays from the last frames', and theirs did.
    float strays = 0.0;
    uint every = in_4 ? 1u : ray_every(here.lobe, here.roughness);
    uint likely = every;
    int2 then = in_4 ? int2(floor(surface_texel)) | 1 : int2(floor(surface_texel + 0.5));
    if (remembers && showed(resolve, then, here.at - moved, here.ahead, n, here.roughness)) {
        float4 kept = textures[resolve.previous_kept].Load(int3(then, 0));
        parallax = without_motion(kept.z);
        likely = max(every, held_every(kept.x));
        kept.x = held_frames(kept.x);
        frames = kept.x + 1.0;
        lately = kept.w * resolve.scale;
        strays = kept.y * resolve.scale * resolve.scale;
        settled = kept.x >= YOUNG && kept.y <= GRAINY * GRAINY * kept.w * kept.w;
    } else {
        parallax = parallax_round(resolve, int2(pixel), here.ahead, in_4);
    }

    // This frame's rays round it.
    Sums sums = { float4(0.0), 0.0, 0.0, float3(0.0), 0.0, float3(0.0), 0.0, 0.0, false };
    take_ray(resolve, here, int2(pixel), true, sums);
    if (frames > 1.0 && sums.weight > 0.0) {
        float off = luminance(sums.light.rgb) / sums.weight - lately;
        strays = max(strays, off * off);
    }
    float most = RADIUS_MOST * float(resolve.size.y);
    // Up the screen the way the surface's normal points.
    float4 foot = mul(resolve.clip_from_here, float4(here.at, 1.0));
    float4 tip = mul(resolve.clip_from_here, float4(here.at + n * (0.01 * here.ahead), 1.0));
    float2 up = (tip.xy / tip.w - foot.xy / foot.w) * float2(resolve.size);
    float up2 = dot(up, up);
    up = up2 > 1.0e-6 ? up * rsqrt(up2) : float2(0.0, 1.0);
    float2 side = float2(up.y, -up.x);
    // The pixels a flat mirror's image spans per unit of its rays' tangent. Where the normal turns,
    // the rays of a pixel turn by twice as much more, so the lobe spans fewer.
    Curve curve = curve_at(resolve, here, int2(pixel));
    float span = parallax * resolve.per_unit;
    float2 turn = float2(length(curve.across * up.x + curve.down * up.y),
                         length(curve.across * side.x + curve.down * side.y));
    float2 blurs = BLUR_PER_ALPHA * here.lobe.alpha * span * float2(1.0, here.lobe.v.z)
        / (1.0 + 2.0 * span * turn);
    float2 radii = clamp(blurs * RADIUS_PER_BLUR, RADIUS_LEAST, most);
    // Another turn than the rays', of the same noise.
    uint noise = ray_noise(here.roughness, resolve.noise - 1u);
    float2 turned = noise_at(pixel + uint2(17, 43), noise);
    bool thin = every == 1u && density > 0.0 && max(blurs.x, blurs.y) < THIN
        && strays < THIN_STRAYS;
    uint count = thin ? 0u : settled ? NEIGHBORS : NEIGHBORS_UNSETTLED;
    // No more than there are in the ellipse, or some count twice.
    count = min(count, uint(PI * radii.x * radii.y * (in_4 ? 0.25 : 1.0)));
    for (uint i = 0; i < count; i++) {
        // A sunflower's seeds, evenly over the disk.
        float r = sqrt((float(i) + turned.y) / float(count));
        float angle = 2.0 * PI * (float(i) * 0.61803399 + turned.x);
        float2 spot = float2(cos(angle), sin(angle)) * r * radii;
        int2 near = int2(floor(float2(pixel) + 0.5 + side * spot.y + up * spot.x));
        near = in_4 ? near | 1 : ray_beside(resolve, near, likely);
        if (all(near >= 0) && all(near < int2(resolve.size)) && any(near != int2(pixel))) {
            take_ray(resolve, here, near, false, sums);
        }
    }
    bool any_now = sums.weight > 0.0;
    float4 now = any_now ? sums.light / sums.weight : float4(0.0);
    // One ray adds no more to the frames' mean than `SPECK` says. A thin lobe's own ray is no
    // speck.
    if (any_now && !thin) {
        float top = sums.top_lit / sums.weight;
        float share = sums.top_weight / sums.weight;
        float others = share < 0.99 ? (luminance(now.rgb) - top) / (1.0 - share) : 0.0;
        float rest = max(others, lately);
        float added = top - share * rest;
        float bound = (SPECK * rest + SPECK_LEAST) * frames;
        if (added > bound) {
            now.rgb = max(now.rgb - sums.top / sums.weight * ((added - bound) / top), 0.0);
        }
    }
    float now_lit = luminance(now.rgb);
    // The variances of the mean's channels, and of its luminance as if they rose and fell as one.
    float3 variances = any_now ? max(sums.light2 / sums.weight - now.rgb * now.rgb, 0.0)
        * sums.squares / (sums.weight * sums.weight) : float3(0.0);
    float deviation = luminance(sqrt(variances));
    float variance = deviation * deviation;
    // One ray has no spread but over the frames.
    if (thin && frames > 1.0) {
        variance = (now_lit - lately) * (now_lit - lately);
    }
    float parallax_now = any_now ? sums.parallax / sums.weight : parallax;

    float moving = sums.moves ? 1.0 : 0.0;
    // How far the last step took the image of what touches the surface from that of what's farthest
    // off, as a share of the view's height.
    float apart = 0.0;
    if (remembers) {
        float4 far = mul(resolve.clip_from_here, float4(here.at, 0.0));
        float4 far_then = mul(resolve.previous_clip_from_here, float4(here.at, 0.0));
        float2 far_moved = 0.5 * (far_then.xy / far_then.w - far.xy / far.w);
        apart = length(texel_then(resolve, pixel, far_moved) - surface_texel)
            / float(resolve.previous_size.y);
        // The image of what's reflected, on this pixel's way, as far past the surface as the rays
        // went from it. A surface that bulges draws it nearer, as a convex mirror does.
        float share = min(parallax_now, 0.9999);
        float behind = here.ahead * share / (1.0 - share);
        behind /= 1.0 + 2.0 * behind * curve.bulge;
        float3 image = here.at * (1.0 + behind / here.ahead);
        float2 texel;
        if (shown_then(resolve, pixel, image, image - moved, texel)) {
            past = past_at(resolve, texel, here.at - moved, here.ahead, n, here.roughness, in_4);
        }
        if (past.weight < 0.05) {
            past = past_at(resolve, surface_texel, here.at - moved, here.ahead, n, here.roughness,
                           in_4);
        }
    }
    float held = 0.0;
    float4 result = now;
    float parallax_kept = parallax_now;
    float variance_kept = variance;
    float fast = now_lit;
    if (past.weight > 0.0) {
        float4 light = past.light / past.weight;
        float4 kept = past.kept / past.weight;
        light.rgb *= resolve.scale;
        held = kept.x;
        result = light;
        fast = kept.w * resolve.scale;
        variance_kept = kept.y * resolve.scale * resolve.scale;
        parallax_kept = kept.z;
        if (any_now) {
            float few = min(held, 1.0 / FAST - 1.0);
            fast = lerp(fast, now_lit, 1.0 / (few + 1.0));
            moving = max(moving, floor(past.moving * MOVING_FADES * MOVING_STEPS) / MOVING_STEPS);
            // Of a flat mirror's image, as a curve narrows the blur and the step alike. At a
            // contact it would be none, so it's a thin lobe's at least.
            float blur = max(BLUR_PER_ALPHA * here.lobe.alpha * span * here.lobe.v.z, THIN);
            // Less a still view's rounding.
            float step = max(apart * float(resolve.size.y) - 0.01, 1.0e-4);
            float most_held =
                clamp(HELD_PER_BLUR * pow(blur / step, 2.0 / 3.0), HELD_LEAST, HELD_MOST);
            most_held = lerp(most_held, HELD_MOVING, saturate(2.0 * moving));
            if (thin) {
                most_held = apart > THIN_APART || moving > 0.0 ? 0.0 : THIN_HELD - 1.0;
            }
            held = min(held, most_held);
            // Up as fast as the short mean, so that a rare bright ray that moves it widens its
            // slack, and down slowly, so that the frames without one don't.
            float slow = min(held, variance > variance_kept ? 1.0 / FAST - 1.0 : 15.0);
            variance_kept = lerp(variance_kept, variance, 1.0 / (slow + 1.0));
            float lit = luminance(light.rgb);
            float2 here_then = texel_then(resolve, pixel, float2(0.0));
            bool still = moving == 0.0 && all(abs(surface_texel - here_then) < 0.01);
            float stray = still ? STRAY_STILL : 1.0;
            float left = max(FAST_VARIANCE, 1.0 / (held + 1.0));
            float allowed =
                stray * STRAY * sqrt(variance_kept * left) + STRAY_LEAST * lit + 1.0e-5;
            float off = abs(lit - fast);
            float kept_share = off > allowed ? allowed / off : 1.0;
            // And to this frame's own, where its rays agree that it's elsewhere: a channel at a
            // time, as a change of hue may leave the luminance as it was. The variance kept is the
            // luminance's, so a channel's is as much more as the history's hue holds of it.
            float3 hue = light.rgb / max(lit, 1.0e-5);
            float3 once = stray * STRAY_ONCE * max(sqrt(variances), sqrt(variance_kept) * hue)
                + STRAY_LEAST * lit + 1.0e-5;
            float3 shares = once / max(abs(light.rgb - now.rgb), once);
            kept_share = min(kept_share, min(shares.r, min(shares.g, shares.b)));
            light = lerp(now, light, kept_share);
            // By its fourth power, so that chance costs little and what's far off is soon gone.
            held *= kept_share * kept_share * kept_share * kept_share;
            float before = min(held, HELD_MOST - 1.0);
            result = lerp(light, now, 1.0 / (before + 1.0));
            parallax_kept = lerp(parallax_kept, parallax_now, max(1.0 / (before + 1.0), 0.1));
        }
    }
    // How seldom the next ray is due: as the ellipse still holds rays enough, but twice as often where
    // the surface shows more of them.
    float seldom = PI * radii.x * radii.y / (POOLED * float(NEIGHBORS_UNSETTLED));
    float slowest = float(here.shown < FAINT ? SLOWEST : SLOWEST / 2u);
    // A lobe that shares its surface with one of 1 in 4 of its pixels has none of its own where all
    // that are due every fourth frame are the other's.
    int2 other = min(int2(pixel) | 1, int2(resolve.size) - 1);
    if (textures[resolve.surfaces].Load(int3(other, 0)).w < 0.0) {
        slowest = in_4 ? 1.0 : 2.0;
    }
    uint step = any_now ? firstbithigh(uint(clamp(seldom, 1.0, slowest))) : 0u;
    float4 u = float4(turned, noise_at(pixel + uint2(5, 29), resolve.noise - 1u));
    storage[resolve.target][to] =
        min(rounded(float4(finite(result.rgb), saturate(result.a)), u), BRIGHTEST);
    storage[resolve.kept][to] =
        min(rounded(float4(held_packed(min(held + 1.0, HELD_MOST), step), variance_kept,
                           with_motion(parallax_kept, moving), fast),
                    u.zwxy),
            BRIGHTEST);
}
