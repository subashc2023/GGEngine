// SMAA 1x (Jimenez, Echevarria, Sousa and Gutierrez, "SMAA: Enhanced Subpixel Morphological
// Antialiasing", 2012) at the reference's HIGH preset, from the view's colors alone, a pixel a
// thread. Functions follow the reference's, by name, under the MIT license:
// https://github.com/iryoku/smaa/blob/master/SMAA.hlsl
//
// - `edges_main`: left and top edges by luma, with local contrast adaptation. The searches need
//   binary edges. Store how strongly to blend them separately, in BA.
// - `weights_main`: what each pixel and its neighbor across an edge take of each other, by the line
//   of edges they're on, through the search and area textures.
// - `blend_main`: each pixel blended across its strongest edges.
//
// The view's colors are HDR; the reference's are as a display shows them. So SMAA sees light as
// color grading and the tonemapper will show it, about: times color grading's slope, then rolled
// off invertibly toward 1 above a shoulder (Khronos PBR Neutral's 0.76 or the photographic curve's
// 0.444; under no tonemapper, which clamps, the last 256th below 1). Edges are found on its
// sRGB-encoded luma, which the reference's threshold is for; the blend mixes it and takes it back.
// So a pixel half covered by a bright sky shows half of it once tonemapped, and an edge below the
// shoulder blends exactly as after color grading and the tonemapper.
//
// `Push` matches `SmaaPush` in src/smaa.rs field for field.

#include "common.slang"

[[vk::binding(0, 0)]] Texture2D textures[];
[[vk::binding(1, 0)]] SamplerState samplers[];
[[vk::binding(2, 0)]] [format("rgba16f")] RWTexture2DArray<float4> storage[];

// Pixels across and down a workgroup: `GROUP` in src/smaa.rs.
static const uint GROUP = 8;

// The reference's HIGH preset: SMAA_THRESHOLD, SMAA_MAX_SEARCH_STEPS, SMAA_MAX_SEARCH_STEPS_DIAG,
// SMAA_CORNER_ROUNDING as a fraction, and SMAA_LOCAL_CONTRAST_ADAPTATION_FACTOR.
static const float THRESHOLD = 0.1;
static const int MAX_SEARCH_STEPS = 16;
static const float MAX_SEARCH_STEPS_DIAG = 8.0;
static const float CORNER_ROUNDING = 0.25;
static const float LOCAL_CONTRAST_ADAPTATION = 2.0;

// The area texture, 160 by 80, as src/smaa/lookup.rs makes it: the texels each orthogonal and
// diagonal pattern's square of distances takes each way, and a texel's size.
static const float AREA_MAX_DISTANCE = 16.0;
static const float AREA_MAX_DISTANCE_DIAG = 20.0;
static const float2 AREA_PIXEL_SIZE = float2(1.0 / 160.0, 1.0 / 80.0);
// The search texture's size before it was cropped, and as it's packed.
static const float2 SEARCH_SIZE = float2(66.0, 33.0);
static const float2 SEARCH_PACKED_SIZE = float2(64.0, 16.0);

struct Push {
    // In pixels.
    uint2 size;
    // Bindless textures: the view's colors, edges, weights and the lookup textures.
    uint colors;
    uint edges;
    uint weights;
    uint area;
    uint search;
    // What a pass writes: a bindless storage image.
    uint target;
    // How `seen` sees light: color grading's slope per channel, then where the shoulder starts.
    float4 curve;
};
[[vk::push_constant]] ConstantBuffer<Push> push;

// `shoulder` in src/smaa.rs sets this for a view without a tonemapper.
static const float CLAMP_SHOULDER = 255.0 / 256.0;

// Light as `seen` shows it, from 0 to 1, and each channel's distance below 1, which keeps the
// precision `shown` loses near 1, up to a half float's largest light.
struct Seen {
    float3 shown;
    float3 below;
};

// Color grading's slope per channel, kept from 0, which takes nothing back.
float3 gain() {
    return max(push.curve.xyz, 1.0 / BRIGHTEST);
}

// `light` as SMAA sees it: times the gain, then, past the shoulder, scaled so its brightest channel
// rolls off toward 1 as PBR Neutral's shoulder does: `1 - roll² / (peak - shoulder + roll)`, `roll`
// being 1 less the shoulder. `unseen` takes it back. PBR Neutral's toe and desaturation, which
// change dark and bright colors a little, are left out.
Seen seen(float3 light) {
    float3 color = light * gain();
    float shoulder = push.curve.w;
    float roll = 1.0 - shoulder;
    float peak = max(color.r, max(color.g, color.b));
    Seen result;
    if (peak <= shoulder) {
        result.shown = color;
        result.below = 1.0 - color;
        return result;
    }
    if (shoulder == CLAMP_SHOULDER) {
        // Without a tonemapper each channel clips independently. Rolling all three off
        // together lets a trace of a dark neighbor dim green when only red clips.
        result.below = select(color > shoulder, roll * roll / (max(color - shoulder, 0.0) + roll),
                              1.0 - color);
        result.shown = select(color > shoulder, 1.0 - result.below, color);
        return result;
    }
    // The brightest channel's distance below 1 once rolled off; each channel's, a share of the way
    // from what its ratio to that channel leaves to 1, without subtracting from 1.
    float left = roll * roll / (peak - shoulder + roll);
    result.shown = color * ((1.0 - left) / peak);
    result.below = (peak - color) / peak + color / peak * left;
    return result;
}

// The light `seen` shows as `shown` and `below`, or as a mix of its results.
float3 unseen(float3 shown, float3 below) {
    float shoulder = push.curve.w;
    float roll = 1.0 - shoulder;
    float least = min(below.r, min(below.g, below.b));
    if (least >= roll) {
        return shown / gain();
    }
    if (shoulder == CLAMP_SHOULDER) {
        return select(below < roll, roll * roll / max(below, 1.0e-30) + shoulder - roll,
                      shown) / gain();
    }
    // Past a half float's largest light, finite clamps the recovered peak.
    float peak = roll * roll / max(least, 1.0e-30) + shoulder - roll;
    return shown * (peak / (1.0 - least)) / gain();
}

// The Rec. 709 luma of `color` as `seen` shows it, sRGB-encoded as the reference's colors are.
float perceptual(float3 color) {
    float3 encoded = linear_to_srgb(seen(finite(color)).shown);
    return luminance(encoded);
}

// The perceptual luma at `at`, clamped to the view as the reference's point sampler clamps.
float luma_at(Texture2D colors, int2 at, int2 last) {
    return perceptual(colors.Load(int3(clamp(at, int2(0, 0), last), 0)).rgb);
}

// How far the luma past a step's `near` side goes on the way the step goes from its `far` side.
float2 run_on(float2 past, float2 near, float2 far) {
    return max((past - near) * sign(near - far), 0.0);
}

// How far each neighbor's luma lies from the closer side of the step, where it's between them.
float2 between(float2 neighbors, float center, float2 other) {
    float2 off = min(abs(neighbors - center), abs(neighbors - other));
    return select((neighbors - center) * (neighbors - other) < 0.0, off, float2(0.0));
}

[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void edges_main(uint3 pixel: SV_DispatchThreadID) {
    if (pixel.x >= push.size.x || pixel.y >= push.size.y) {
        return;
    }
    Texture2D colors = textures[push.colors];
    int2 at = int2(pixel.xy);
    int2 last = int2(push.size) - 1;
    float l = luma_at(colors, at, last);
    float left = luma_at(colors, at + int2(-1, 0), last);
    float top = luma_at(colors, at + int2(0, -1), last);
    float4 delta;
    delta.xy = abs(l - float2(left, top));
    float2 edges = step(THRESHOLD, delta.xy);
    float2 strength = float2(0.0);
    if (edges.x + edges.y > 0.0) {
        // The most any edge round the pixel differs by.
        float right = luma_at(colors, at + int2(1, 0), last);
        float bottom = luma_at(colors, at + int2(0, 1), last);
        delta.zw = abs(l - float2(right, bottom));
        float2 most = max(delta.xy, delta.zw);
        float left_left = luma_at(colors, at + int2(-2, 0), last);
        float top_top = luma_at(colors, at + int2(0, -2), last);
        delta.zw = abs(float2(left, top) - float2(left_left, top_top));
        most = max(most, delta.zw);
        float strongest = max(most.x, most.y);
        edges *= step(strongest, LOCAL_CONTRAST_ADAPTATION * delta.xy);
        // A filtered edge can cross either threshold as the camera eases to a stop. Fade the
        // blend in above both. A hard step has two colors, even on a line just a pixel wide.
        // Fade out on an already filtered slope: where the step runs on past either side, or
        // shades between the two sides lie along the edge. Other shades are a surface's texture,
        // which must not take the blend.
        float2 a = float2(left, top);
        float2 slope = max(run_on(float2(left_left, top_top), a, l),
                           run_on(float2(right, bottom), l, a));
        // Check along the edge on both sides. The two searches must agree about a
        // weak crossing whichever side of the line the camera is moving toward.
        float diagonal = luma_at(colors, at + int2(-1, -1), last);
        float2 side = float2(luma_at(colors, at + int2(-1, 1), last),
                             luma_at(colors, at + int2(1, -1), last));
        float2 beside = max(max(between(a.yx, l, a), between(float2(bottom, right), l, a)),
                            max(between(float2(diagonal), l, a), between(side, l, a)));
        float2 contrast = max(delta.xy, THRESHOLD);
        strength = smoothstep(THRESHOLD, 1.5 * THRESHOLD, delta.xy)
            * smoothstep(1.0 / LOCAL_CONTRAST_ADAPTATION, 0.8, delta.xy / strongest)
            * (1.0 - smoothstep(0.0, 0.25, slope / contrast))
            * (1.0 - smoothstep(0.1, 0.35, beside / contrast));
    }
    storage[push.target][uint3(pixel.xy, 0)] = float4(edges, strength);
}

// The view's edges at `uv`, filtered: red where a pixel has an edge on its left, green on its top.
float2 edges_at(float2 uv) {
    return textures[push.edges].SampleLevel(samplers[LINEAR_CLAMP], uv, 0.0).rg;
}

float4 area_at(float2 uv) {
    return textures[push.area].SampleLevel(samplers[LINEAR_CLAMP], uv, 0.0);
}

// SMAASearchDiag1: the steps along `way` a diagonal of left and top edges goes from `uv`, a
// pixel's middle, and whether its last pixel had both; `end` its edges.
float2 search_diag1(float2 uv, float2 way, float4 metrics, out float2 end) {
    float4 coord = float4(uv, -1.0, 1.0);
    float3 t = float3(metrics.xy, 1.0);
    end = float2(0.0);
    while (coord.z < MAX_SEARCH_STEPS_DIAG - 1.0 && coord.w > 0.9) {
        coord.xyz = mad(t, float3(way, 1.0), coord.xyz);
        end = edges_at(coord.xy);
        coord.w = dot(end, float2(0.5, 0.5));
    }
    return coord.zw;
}

// SMAASearchDiag2, for top and right edges, read a pixel at a time: the reference's version that
// doesn't decode two from one bilinear fetch.
float2 search_diag2(float2 uv, float2 way, float4 metrics, out float2 end) {
    float4 coord = float4(uv, -1.0, 1.0);
    float3 t = float3(metrics.xy, 1.0);
    end = float2(0.0);
    while (coord.z < MAX_SEARCH_STEPS_DIAG - 1.0 && coord.w > 0.9) {
        coord.xyz = mad(t, float3(way, 1.0), coord.xyz);
        end.y = edges_at(coord.xy).g;
        end.x = edges_at(coord.xy + float2(metrics.x, 0.0)).r;
        coord.w = dot(end, float2(0.5, 0.5));
    }
    return coord.zw;
}

// SMAAAreaDiag, from the area texture's right half.
float2 area_diag(float2 dist, float2 crossing) {
    float2 uv = mad(float2(AREA_MAX_DISTANCE_DIAG), crossing, dist);
    uv = AREA_PIXEL_SIZE * (uv + 0.5);
    uv.x += 0.5;
    return area_at(uv).rg;
}

// SMAACalculateDiagWeights: the weights on a diagonal four pixels long or more, none off one.
// Crossing edges are read a pixel at a time, as in `search_diag2`.
float2 calculate_diag_weights(float2 uv, float2 e, float4 metrics) {
    float2 weights = float2(0.0);
    float4 d;
    float2 end;
    // Rising to the right: left and top edges; the lower end takes a last top edge alone.
    if (e.r > 0.0) {
        d.xz = search_diag1(uv, float2(-1.0, 1.0), metrics, end);
        d.x += float(end.y > 0.9);
    } else {
        d.xz = float2(0.0);
    }
    d.yw = search_diag1(uv, float2(1.0, -1.0), metrics, end);
    if (d.x + d.y > 2.0) {
        float4 coords = mad(float4(-d.x, d.x, d.y, -d.y), metrics.xyxy, uv.xyxy);
        float4 c;
        c.x = edges_at(coords.xy + float2(-metrics.x, 0.0)).g;
        c.y = edges_at(coords.xy).r;
        c.z = edges_at(coords.zw + float2(metrics.x, 0.0)).g;
        c.w = edges_at(coords.zw + float2(metrics.x, -metrics.y)).r;
        // Each end's crossing edges as one value, none where the search ran out before it.
        float2 crossing = mad(float2(2.0), c.xz, c.yw);
        crossing = select(d.zw >= 0.9, float2(0.0), crossing);
        weights += area_diag(d.xy, crossing);
    }
    // Falling to the right: top and right edges, likewise. Its areas are the flipped rising
    // diagonal's right of it, which the pixel is above, so they swap.
    d.xz = search_diag2(uv, float2(-1.0, -1.0), metrics, end);
    if (edges_at(uv + float2(metrics.x, 0.0)).r > 0.0) {
        d.yw = search_diag2(uv, float2(1.0, 1.0), metrics, end);
        d.y += float(end.y > 0.9);
    } else {
        d.yw = float2(0.0);
    }
    if (d.x + d.y > 2.0) {
        float4 coords = mad(float4(-d.x, -d.x, d.y, d.y), metrics.xyxy, uv.xyxy);
        float4 c;
        c.x = edges_at(coords.xy + float2(-metrics.x, 0.0)).g;
        c.y = edges_at(coords.xy + float2(0.0, -metrics.y)).r;
        c.zw = edges_at(coords.zw + float2(metrics.x, 0.0)).gr;
        float2 crossing = mad(float2(2.0), c.xz, c.yw);
        crossing = select(d.zw >= 0.9, float2(0.0), crossing);
        weights += area_diag(d.xy, crossing).gr;
    }
    return weights;
}

// SMAASearchLength: how far past a search's last fetch the line goes, 0, 1 or 2 pixels times
// 127 / 255. `offset` 0 for searches left, the texture's left half; 0.5 for right.
float search_length(float2 e, float offset) {
    float2 scale = SEARCH_SIZE * float2(0.5, -1.0);
    float2 bias = SEARCH_SIZE * float2(offset, 1.0);
    // To the texels' middles, then to texture coordinates of the packed texture.
    scale += float2(-1.0, 1.0);
    bias += float2(0.5, -0.5);
    scale *= 1.0 / SEARCH_PACKED_SIZE;
    bias *= 1.0 / SEARCH_PACKED_SIZE;
    return textures[push.search].SampleLevel(samplers[LINEAR_CLAMP], mad(scale, e, bias), 0.0).r;
}

// Each filtered fetch tests two pixels. The search texture decodes the final pair.
// axis is (1, 0) for a row of top edges, (0, 1) for a column of left edges.
int search_distance(int2 at, int2 axis, int direction, int start, float2 pixel) {
    int forward = max(direction, 0);
    float2 offset = float2(axis) * (start * direction + (forward == 1 ? 1.25 : -0.25));
    float2 uv = (float2(at) + 0.5 + offset - 0.125 * float2(axis.yx)) * pixel;
    float2 e = float2(0.0, 1.0);
    int span = start;
    while (span < 2 * MAX_SEARCH_STEPS && e.y > 0.8281 && e.x == 0.0) {
        e = edges_at(uv);
        e = axis.x == 1 ? e : e.yx;
        uv += 2.0 * direction * float2(axis) * pixel;
        span += 2;
    }
    // The backward search counts the starting pixel in its first pair.
    float last = (255.0 / 127.0) * search_length(e, 0.5 * forward);
    return clamp(span - 3 + forward + int(round(last)), start, 2 * MAX_SEARCH_STEPS);
}

// At a pixel center the search needs the exact flag and confidence.
float2 crossing_at(int2 at, int2 axis) {
    at = clamp(at, int2(0, 0), int2(push.size) - 1);
    float4 value = textures[push.edges].Load(int3(at, 0));
    return axis.x == 1 ? value.rb : value.ga;
}

struct LineEnd {
    float distance;
    float pattern;
    float2 corner;
};

// The two edges meeting an end count 3 toward the pixel and 1 away from it.
// Where a crossing continues past a corner, round that corner less.
LineEnd line_end(int distance, int2 at, int2 axis, out float2 confidence) {
    float2 a = crossing_at(at, axis);
    float2 b = crossing_at(at - axis.yx, axis);
    confidence = float2(a.y, b.y);
    LineEnd result;
    result.distance = float(distance);
    result.pattern = 3.0 * a.x + b.x;
    result.corner = float2(crossing_at(at + axis.yx, axis).y,
                           crossing_at(at - 2 * axis.yx, axis).y);
    return result;
}

struct Ends {
    LineEnd first;
    LineEnd other;
    float weight;
    float other_weight;
};

// A weak crossing may end the line or let it run on. Keep one alternative per end,
// within the original search radius. A solid crossing needs just the first search.
Ends search_ends(int2 at, int2 axis, int direction, float2 pixel) {
    int2 way = direction * axis;
    int d = search_distance(at, axis, direction, 0, pixel);
    int2 crossing = at + way * d + max(direction, 0) * axis;
    float2 confidence;
    Ends result;
    result.first = line_end(d, crossing, axis, confidence);
    result.other = result.first;
    result.weight = 1.0;
    result.other_weight = 1.0;
    if (result.first.pattern == 4.0) {
        // Equal confidence keeps a through crossing. Its stronger half can stand alone.
        result.weight = 1.0 - abs(confidence.x - confidence.y);
        result.other.pattern = confidence.x > confidence.y ? 3.0 : 1.0;
    } else if (result.first.pattern > 0.0) {
        result.weight = max(confidence.x, confidence.y);
        result.other.pattern = 0.0;
        int start = d + 1;
        if (result.weight < 1.0 && start < 2 * MAX_SEARCH_STEPS
            && crossing_at(at + start * way, axis.yx).x > 0.0) {
            int farther = search_distance(at, axis, direction, start, pixel);
            int2 next = crossing + (farther - d) * way;
            result.other = line_end(farther, next, axis, confidence);
            // A second uncertain crossing must not apply a full blend either.
            if (result.other.pattern > 0.0) {
                result.other_weight = max(confidence.x, confidence.y);
            }
        }
    }
    return result;
}

// SMAAArea and corner detection. Each pair of crossings selects its own region in
// the area texture. Interpolate coverage, never coordinates between those regions.
float2 line_area(LineEnd a, LineEnd b) {
    float2 d = float2(a.distance, b.distance);
    float2 uv = mad(float2(AREA_MAX_DISTANCE), float2(a.pattern, b.pattern), sqrt(d));
    float2 areas = area_at(AREA_PIXEL_SIZE * (uv + 0.5)).rg;
    float2 nearer = step(d.xy, d.yx);
    float2 rounding = (1.0 - CORNER_ROUNDING) * nearer / (nearer.x + nearer.y);
    return areas * saturate(1.0 - rounding.x * a.corner - rounding.y * b.corner);
}

float2 ortho_weights(int2 at, int2 axis, float2 pixel) {
    Ends a = search_ends(at, axis, -1, pixel);
    Ends b = search_ends(at, axis, 1, pixel);
    float2 areas = line_area(a.first, b.first);
    if (a.weight < 1.0) {
        areas = lerp(a.other_weight * line_area(a.other, b.first), areas, a.weight);
    }
    if (b.weight < 1.0) {
        float2 alternate = line_area(a.first, b.other);
        if (a.weight < 1.0) {
            alternate = lerp(a.other_weight * line_area(a.other, b.other), alternate, a.weight);
        }
        areas = lerp(b.other_weight * alternate, areas, b.weight);
    }
    return areas;
}

// SMAABlendingWeightCalculationPS: by its top edge, what the pixel takes of its upper neighbor,
// red, and that of it, green; by its left edge, of its left neighbor, blue, and that of it, alpha.
[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void weights_main(uint3 pixel: SV_DispatchThreadID) {
    if (pixel.x >= push.size.x || pixel.y >= push.size.y) {
        return;
    }
    // A pixel's size in texture coordinates, then the view's in pixels.
    float4 metrics = float4(1.0 / float2(push.size), float2(push.size));
    float2 uv = (float2(pixel.xy) + 0.5) * metrics.xy;
    float4 weights = float4(0.0);
    float4 detected = textures[push.edges].Load(int3(pixel.xy, 0));
    bool left = detected.b > 0.0;
    if (detected.a > 0.0) {
        weights.rg = calculate_diag_weights(uv, detected.rg, metrics);
        if (weights.r + weights.g == 0.0) {
            weights.rg = ortho_weights(int2(pixel.xy), int2(1, 0), metrics.xy);
        } else {
            // On a diagonal, its left edge is the diagonal's too.
            left = false;
        }
    }
    if (left) {
        weights.ba = ortho_weights(int2(pixel.xy), int2(0, 1), metrics.xy);
    }
    storage[push.target][uint3(pixel.xy, 0)] = weights * detected.aabb;
}

// The weights at `at`; none outside the view, which has no edges past its sides.
float4 weights_at(int2 at) {
    bool inside = all(at >= int2(0, 0)) && all(at < int2(push.size));
    return inside ? textures[push.weights].Load(int3(at, 0)) : float4(0.0);
}

// Blend along one axis, as two bilinear fetches weighted by their shares. The caller
// omits axes with no weight. Mix both parts of Seen before inverting the shoulder.
Seen along(Texture2D colors, int2 at, int2 way, float2 shares, Seen center) {
    int2 last = int2(push.size) - 1;
    Seen next = seen(finite(colors.Load(int3(clamp(at + way, int2(0, 0), last), 0)).rgb));
    Seen previous = seen(finite(colors.Load(int3(clamp(at - way, int2(0, 0), last), 0)).rgb));
    float total = shares.x + shares.y;
    Seen result;
    result.shown = (lerp(center.shown, next.shown, shares.x) * shares.x
                    + lerp(center.shown, previous.shown, shares.y) * shares.y) / total;
    result.below = (lerp(center.below, next.below, shares.x) * shares.x
                    + lerp(center.below, previous.below, shares.y) * shares.y) / total;
    return result;
}

// SMAANeighborhoodBlendingPS: each pixel blended across its stronger edges, across or down, by its
// own weights above and left and theirs below and right.
[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void blend_main(uint3 pixel: SV_DispatchThreadID) {
    if (pixel.x >= push.size.x || pixel.y >= push.size.y) {
        return;
    }
    int2 at = int2(pixel.xy);
    Texture2D colors = textures[push.colors];
    float4 drawn = colors.Load(int3(at, 0));
    float3 color = finite(drawn.rgb);
    // Its shares of its right, lower, left and upper neighbors.
    float4 own = weights_at(at);
    float4 a = float4(weights_at(at + int2(1, 0)).a, weights_at(at + int2(0, 1)).g, own.b, own.r);
    if (dot(a, float4(1.0)) >= 1.0e-5) {
        // Near a tie, a small change in either weight must not swap the entire blend.
        float2 strongest = max(a.xy, a.zw);
        float across = smoothstep(0.35, 0.65, strongest.x / (strongest.x + strongest.y));
        Seen center = seen(color);
        Seen horizontal = center;
        Seen vertical = center;
        if (across > 0.0) {
            horizontal = along(colors, at, int2(1, 0), a.xz, center);
        }
        if (across < 1.0) {
            vertical = along(colors, at, int2(0, 1), a.yw, center);
        }
        color = finite(unseen(lerp(vertical.shown, horizontal.shown, across),
                              lerp(vertical.below, horizontal.below, across)));
    }
    storage[push.target][uint3(pixel.xy, 0)] = float4(color, drawn.a);
}
