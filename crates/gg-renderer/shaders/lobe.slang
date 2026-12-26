// The GGX lobes that the view's reflections sample: what reflections.slang traces under TAA,
// trace.slang fills in where the screen shows nothing, and resolve.slang averages.
//
// Each pixel's surface is kept as four half floats, for the next frame's history too: its world
// normal, octahedral, in XY; what `normal_alpha` (shading.slang) made of its roughness and head-on
// reflectance in Z, 0 for a surface that shows no reflection; and how far ahead it is in W, below 0
// where the pixel is one in 4 of a lobe that shares its surface with a sharper one (layers.slang).
//
// Each pixel's ray is kept as two words: its world way, octahedral, 16 bits a coordinate; then its
// density by solid angle and how far it went, 16 bits and 15, by their logarithms; and in the last
// bit, whether what it hit moves about the surface.

#pragma once

#include "common.slang"

// The head-on reflectances `lobe_alpha` tells apart: the squares of 0 to 14 fifteenths, a
// dielectric's 0.04 the 3rd.
static const float REFLECTANCE_STEPS = 15.0;
// Below this roughness squared a lobe is the mirror's way alone.
static const float MIRROR_ALPHA = 1.0e-4;
// How far a ray that left the scene went, as resolve.slang takes it: past everything.
static const float RAY_ESCAPED = 65504.0;

// A pixel that the last frame didn't show traces its own ray every frame below this roughness, as a
// narrow lobe takes little from its neighbors' hits. Above it, every other frame, or every fourth
// where the surface shows less than `FAINT` of what it reflects, whose grain is as faint. One that
// it did show traces as often, or as seldom as resolve.slang found that its neighbors' rays let it.
static const float ALWAYS_BELOW = 0.2;
static const float FAINT = 0.25;
// The most frames a pixel's ray waits.
static const uint SLOWEST = 16;

// Which of the 64 frames' noise turns a surface of `roughness`'s rays in frame `frame`. Below
// `NARROW`, 8 of them in turn, as antialiasing's offsets come round: a lobe a pixel or so wide
// needs no more, and what's thinner than a pixel then repeats as antialiasing's still pixels must.
static const float NARROW = 0.08;

uint ray_noise(float roughness, uint frame) {
    return roughness < NARROW ? frame & 7u : frame;
}

// A lobe that shares its surface with a sharper one has the pixels odd across and down, one in 4,
// whose normals its passes write this many times as long, against 1.
static const float ONE_IN_4 = 2.0;

bool one_in_4(uint2 pixel) {
    return all((pixel & 1u) == 1u);
}

// How much of what `lobe` reflects from the mirror's way it shows.
float lobe_shown(Lobe lobe) {
    float c = 1.0 - lobe.v.z;
    return lobe.reflectance + (1.0 - lobe.reflectance) * c * c * c * c * c;
}

// Every how many frames a pixel of `lobe` and `roughness` traces its ray, going by them alone: 1, 2
// or 4.
uint ray_every(Lobe lobe, float roughness) {
    if (roughness < ALWAYS_BELOW) {
        return 1u;
    }
    return lobe_shown(lobe) < FAINT ? 4u : 2u;
}

// Whether frame `frame` is one in which `pixel` traces, `every` how many, a power of 2 up to
// `SLOWEST`: in turn over a square of 2 by 2, across it first, and past that over the 2 by 2 such
// squares of one of 4 by 4, another each frame. So a pixel tracing seldom does where every one that
// traces more often would.
bool ray_due(uint2 pixel, uint frame, uint every) {
    uint2 low = pixel & 1u;
    uint2 high = (pixel >> 1u) & 1u;
    uint turn = (low.x ^ low.y) + 2u * low.y + frame;
    uint far = (high.x ^ high.y) + 2u * high.y + frame + frame / 4u;
    return (turn & (every - 1u) & 3u) == 0u && (far & ((every - 1u) >> 2u)) == 0u;
}

// The place that `pixel`'s noise goes by: where it is among the pixels that `ray_due` has trace in one
// frame at that rate. Those beside each other then take ways far apart, as every pixel's neighbors
// do. By their pixels, 1 in 16's rays clump, and squares of 8 pixels stray by 1.6 times as much.
// 1 in 2's gain nothing by it, and find a small bright lamp less often together, which dims it.
uint2 ray_cell(uint2 pixel, uint every) {
    return uint2(pixel.x >> (uint(every > 2u) + uint(every > 4u)),
                 pixel.y >> (uint(every > 2u) + uint(every > 8u)));
}

// `pixel`, or one beside it in its square whose ray is due, as `ray_due` says.
int2 ray_near(int2 pixel, uint frame, uint every) {
    uint2 low = uint2(pixel) & 1u;
    uint2 high = (uint2(pixel) >> 1u) & 1u;
    uint turn = 0u - frame;
    uint far = 0u - (frame + frame / 4u);
    if (every > 1u) {
        low.y = every > 2u ? (turn >> 1u) & 1u : low.y;
        low.x = (turn & 1u) ^ low.y;
    }
    if (every > 4u) {
        high.y = every > 8u ? (far >> 1u) & 1u : high.y;
        high.x = (far & 1u) ^ high.y;
    }
    return (pixel & ~3) | int2(low + 2u * high);
}

// The `frames` a history holds, 1 to 128, and how seldom its pixel's next ray is due, every 2 to the
// power of `step` frames, in one number: a half float holds the frames to 2%.
float held_packed(float frames, uint step) {
    return 8.0 * float(step) + log2(max(frames, 1.0));
}

float held_frames(float packed) {
    return exp2(packed - 8.0 * floor(packed / 8.0));
}

uint held_every(float packed) {
    return 1u << uint(packed / 8.0);
}

// The alpha a normals' image holds where a surface may show a reflection: 1 more than its
// `roughness`, times 2 to the power of its head-on `reflectance`'s step.
float lobe_alpha(float roughness, float reflectance) {
    float step = min(round(sqrt(saturate(reflectance)) * REFLECTANCE_STEPS), 14.0);
    return (1.0 + min(roughness, 0.999)) * exp2(step);
}

// The roughness and head-on reflectance that `lobe_alpha` made `alpha`, 1 or more, of.
float2 lobe_surface(float alpha) {
    float step = floor(log2(max(alpha, 1.0)) + 1.0e-4);
    float root = step / REFLECTANCE_STEPS;
    return float2(saturate(alpha * exp2(-step) - 1.0), root * root);
}

float2 lobe_octahedral(float3 w) {
    w /= abs(w.x) + abs(w.y) + abs(w.z);
    float2 folded = (1.0 - abs(w.yx)) * select(w.xy >= 0.0, float2(1.0), float2(-1.0));
    return w.z >= 0.0 ? w.xy : folded;
}

float3 lobe_from_octahedral(float2 p) {
    float3 w = float3(p, 1.0 - abs(p.x) - abs(p.y));
    float under = max(-w.z, 0.0);
    w.xy -= select(w.xy >= 0.0, float2(under), float2(-under));
    return normalize(w);
}

// A ray's words, from its unit world `way`, how far it went, its `density` by solid angle and
// whether what it hit `moves` about the surface.
uint2 ray_packed(float3 way, float distance, float density, bool moves) {
    uint2 p = uint2(round((lobe_octahedral(way) * 0.5 + 0.5) * 65535.0));
    uint d = uint(clamp((log2(max(density, 1.0e-6)) + 16.0) * 1600.0 + 1.0, 1.0, 65535.0));
    uint far = uint(clamp((log2(max(distance, 1.0e-6)) + 14.0) * 1050.0, 0.0, 32767.0));
    return uint2(p.x | (p.y << 16u), d | (far << 16u) | (moves ? 0x80000000u : 0u));
}

// The way of the ray `packed` holds, how far it went and its density: 0 for no ray.
float3 ray_unpacked(uint2 packed, out float distance, out float density) {
    uint d = packed.y & 0xFFFFu;
    density = d == 0u ? 0.0 : exp2((float(d) - 1.0) / 1600.0 - 16.0);
    distance = exp2(float((packed.y >> 16u) & 0x7FFFu) / 1050.0 - 14.0);
    float2 p = float2(float(packed.x & 0xFFFFu), float(packed.x >> 16u)) / 65535.0;
    return lobe_from_octahedral(p * 2.0 - 1.0);
}

// Whether what the ray `packed` holds hit moves about the surface.
bool ray_moves(uint2 packed) {
    return (packed.y >> 31u) != 0u;
}

// A GGX lobe about a normal, toward a view: what its rays and their weights share.
struct Lobe {
    float3 t;
    float3 b;
    float3 n;
    // The view about the normal, in its XZ plane.
    float3 v;
    float alpha;
    float alpha2;
    float lambda_v;
    float reflectance;
};

float lobe_lambda(float z, float alpha2) {
    float z2 = max(z * z, 1.0e-8);
    return 0.5 * (sqrt(1.0 + alpha2 * (1.0 - z2) / z2) - 1.0);
}

// The lobe of a surface of `roughness` and head-on `reflectance` about unit `n`, toward unit
// `view`.
Lobe lobe_of(float3 n, float3 view, float roughness, float reflectance) {
    Lobe lobe;
    lobe.n = n;
    float cosine = dot(view, n);
    float3 across = view - n * cosine;
    float sideways = dot(across, across);
    if (sideways > 1.0e-8) {
        lobe.t = across * rsqrt(sideways);
    } else {
        lobe.t = normalize(cross(n, abs(n.x) < 0.9 ? float3(1.0, 0.0, 0.0) : float3(0.0, 1.0, 0.0)));
    }
    lobe.b = cross(n, lobe.t);
    // As shading floors it, for normals turned from the view by their map.
    float z = clamp(cosine, 1.0e-4, 1.0);
    lobe.v = float3(sqrt(saturate(1.0 - z * z)), 0.0, z);
    lobe.alpha = roughness * roughness;
    lobe.alpha2 = lobe.alpha * lobe.alpha;
    lobe.lambda_v = lobe_lambda(z, lobe.alpha2);
    lobe.reflectance = reflectance;
    return lobe;
}

// GGX's distribution of normals at unit `h`, about +Z, by its sine, which keeps a narrow lobe's
// digits.
float lobe_distribution(float3 h, float alpha2) {
    float spread = alpha2 * h.z * h.z + dot(h.xy, h.xy);
    return alpha2 / (PI * spread * spread);
}

// The way that `lobe` reflects its view off a normal visible from it, drawn by `u`, and its density
// by solid angle, 0 for none: Eto and Tokuyoshi's bounded cap, as shading.slang's `sky_lobe` draws
// its taps.
float3 lobe_way(Lobe lobe, float2 u, out float density) {
    float3 v = lobe.v;
    float alpha = lobe.alpha;
    float3 lengthened = float3(alpha * v.x, 0.0, v.z);
    float stretched = length(lengthened);
    float3 toward = lengthened / stretched;
    float s = 1.0 + v.x;
    float k = (1.0 - lobe.alpha2) * s * s / (s * s + lobe.alpha2 * v.z * v.z);
    float bound = k * toward.z;
    float phi = 2.0 * PI * u.x;
    float z = (1.0 - u.y) * (1.0 + bound) - bound;
    float sine = sqrt(saturate(1.0 - z * z));
    float3 h = float3(sine * cos(phi), sine * sin(phi), z) + toward;
    float3 m = normalize(float3(alpha * h.x, alpha * h.y, max(h.z, 0.0)));
    float3 l = 2.0 * dot(v, m) * m - v;
    density = l.z > 0.0
        ? lobe_distribution(m, lobe.alpha2) / (2.0 * (k * v.z + stretched)) : 0.0;
    return l.x * lobe.t + l.y * lobe.b + l.z * lobe.n;
}

// What `lobe` reflects toward its view of light from unit world way `way`, by GGX's specular times
// the cosine, its Fresnel Schlick's: 0 below its horizon.
float lobe_reflects(Lobe lobe, float3 way) {
    float3 l = float3(dot(way, lobe.t), dot(way, lobe.b), dot(way, lobe.n));
    if (l.z <= 0.0) {
        return 0.0;
    }
    float3 h = normalize(lobe.v + l);
    float c = 1.0 - saturate(dot(lobe.v, h));
    float c2 = c * c;
    float fresnel = lobe.reflectance + (1.0 - lobe.reflectance) * c2 * c2 * c;
    float smith = 1.0 / (1.0 + lobe.lambda_v + lobe_lambda(l.z, lobe.alpha2));
    return fresnel * smith * lobe_distribution(h, lobe.alpha2) / (4.0 * lobe.v.z);
}
