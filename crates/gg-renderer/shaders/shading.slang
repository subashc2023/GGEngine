// How models' meshes are shaded, shared by model.slang's fragments, visibility.slang's pixels and
// trace.slang's paths. Unlit (KHR_materials_unlit) where the frame has no lights or sky, or the
// material is unlit: base color times its texture's times the vertices' color.
//
// Lit by the BRDF paths traced take (`brdf`):
// - A metallic-roughness material mixes a metal and a dielectric by how metallic it is. The metal
//   is GGX of Schlick's Fresnel of its color. The dielectric is a coat over a Lambertian base of
//   the base color, the light between them summed (dielectric.slang): GGX of the dielectric's own
//   Fresnel, as Cycles' Principled BSDF's specular.
// - Each GGX takes the light it scatters more than once, as Cycles' Multiscatter GGX adds it: the
//   metal's scaled by ggx_albedo.slang's `scattered_again`, the coat's by dielectric.slang's
//   `dielectric_again`. The coat's albedo is read from its tables (`Frame::coat`) toward the view
//   once a pixel, and toward each light.
// - KHR_materials_pbrSpecularGlossiness by glTF 2.0's Appendix B, as Khronos's sample viewer has
//   it: GGX of Schlick's Fresnel of the specular color, and Lambertian diffuse of the diffuse
//   color, 1 less that color's strongest channel, less Fresnel at v.h. Roughness is 1 less
//   glossiness.
// - Smith's height-correlated visibility, and light falloff by KHR_lights_punctual's reference.
// - Grazing interpolated normals are pulled toward the geometric normal (`adapt_normal`) by
//   unfiltered roughness so smooth reflections stay above the face without black rims, except
//   paths traced's, which take normals as Cycles does (`surface_about`).
// - A normal map's normal as paths traced and Cycles take it: GGX reflects nothing where it turns
//   from the view (`Surface::specular_weight`), and a model's lights and sky light it from nowhere
//   below its interpolated normal (`reflected`, `hidden_sky`, `sky_tap`, `split_sum_light`).
// - Roughness widened by how far the normal turns across the pixel (`filtered_roughness`) and by the
//   normals under a normal map's texels (`mapped_spread`, or the metallic-roughness map's levels),
//   so a highlight narrower than a pixel spreads over it rather than flickering as it moves.
// - The sky's prefiltered light by the split sum, looked up along GGX's lobe and weighed by its
//   shares of the sky above the horizon and the ground below, as linearly transformed cosines
//   (`split_sum_light`). Under TAA, what's opaque or masked and shows enough of it takes the sky's
//   specular by taps along its own lobe instead, turned each frame (`sky_lobe`). The coat's base
//   takes the sky's irradiance as a uniform sky's (`sky_light`).
// - Occlusion, the map's and the view's, darkens only the sky's light (`ambient`).
// - The view's reflections replace the sky's specular light where found (`reflection`).
// - The shadow-casting light lights only what its shadow maps see, and through glass only what the
//   glass lets through (`passed_through`).
// - Light times exposure, plus emission as `Frame::emission_shown` scales it, then an atmosphere's
//   haze (aerial.slang).
// - Where `LAYERED` is defined, for the materials that have them, a clearcoat over all of it, a
//   cloth's sheen over that, and a dielectric's specular color (layers.slang).
// - Where `TRANSLUCENT` is, for those and for what rays find, the diffuse light a material lets
//   through from behind it (`let_through`): lights by `light_through`, and the sky and bounce light
//   by `light_behind`.
//
// A point shades by the lights that light everywhere, then its cluster's (clusters.slang), in the
// frame's order; in no cluster, or without clusters, by every light.

#if defined(LAYERED)
#define COLORED_COATS
#define TRANSLUCENT
#endif

#include "common.slang"
#include "mesh.slang"
#include "bounce.slang"
#include "aerial.slang"
#include "ggx_albedo.slang"
#include "dielectric.slang"
#include "lobe.slang"
#include "clearcoat.slang"
#if defined(LAYERED)
#include "cloth.slang"
#include "layers.slang"
#endif

// `PackedVertex` in src/packed.rs, as words; `position_z_sign` holds Z and the bitangent's sign.
struct PackedVertex {
    uint position_xy;
    uint position_z_sign;
    uint normal;
    uint tangent;
    uint uv;
    uint color;
};

// `Header` in src/packed.rs, in `HEADER` vertices' room at a mesh buffer's start: how vertices
// unpack, and where meshlets' parts and the skin (skin.slang) start, in words. When `meshlets` is
// 0 (skinned output), `triangles` holds the word offset to packed 8-byte previous-frame local
// positions, or 0 when no previous pose exists.
struct Header {
    float3 offset;
    float step;
    float2 uv_offset;
    float2 uv_scale;
    uint meshlets;
    uint meshlet_vertices;
    uint triangles;
    uint skin;
};

// `HEADER_VERTICES` in src/packed.rs.
static const uint HEADER = 2;

// Each corner's place among its meshlet's vertices, of a meshlet's triangle `word`:
// `triangle_words` in src/packed.rs.
uint3 triangle_corners(uint word) {
    return uint3(word, word >> 6, word >> 12) & 0x3F;
}

struct Vertex {
    float3 position;
    float2 uv;
    // Linear RGBA.
    float4 color;
    float3 normal;
    // W: the bitangent's sign, cross(normal, tangent) * W.
    float4 tangent;
};

// `word`'s low and high halves, each a signed 16-bit fraction of 1.
float2 snorm_halves(uint word) {
    int2 halves = int2(int(word << 16) >> 16, int(word) >> 16);
    return max(float2(halves) / 32767.0, -1.0);
}

// The unit vector `word` holds, folded onto an octahedron by `octahedral` in src/packed.rs.
float3 unfolded(uint word) {
    float2 e = snorm_halves(word);
    float3 v = float3(e, 1.0 - abs(e.x) - abs(e.y));
    float t = max(-v.z, 0.0);
    v.x += v.x >= 0.0 ? -t : t;
    v.y += v.y >= 0.0 ? -t : t;
    return normalize(v);
}

// `packed`, unpacked as its mesh's `header` says.
Vertex unpack(Header header, PackedVertex packed) {
    float3 steps = float3(packed.position_xy & 0xFFFF, packed.position_xy >> 16,
                          packed.position_z_sign & 0xFFFF);
    float2 uv = float2(packed.uv & 0xFFFF, packed.uv >> 16);
    float4 color = float4(packed.color & 0xFF, (packed.color >> 8) & 0xFF,
                          (packed.color >> 16) & 0xFF, packed.color >> 24) / 255.0;
    Vertex vertex;
    vertex.position = header.offset + steps * header.step;
    vertex.uv = header.uv_offset + uv * header.uv_scale;
    vertex.color = float4(srgb_to_linear(color.r), srgb_to_linear(color.g),
                          srgb_to_linear(color.b), color.a);
    vertex.normal = unfolded(packed.normal);
    float sign = int(packed.position_z_sign) < 0 ? -1.0 : 1.0;
    vertex.tangent = float4(unfolded(packed.tangent), sign);
    return vertex;
}

// Previous-frame local position for skinned meshes (`meshlets == 0 && triangles != 0`), else
// `fallback`.
float3 previous_position(Header header, PackedVertex* vertices, uint index, float3 fallback) {
    if (header.meshlets != 0 || header.triangles == 0) {
        return fallback;
    }
    uint at = header.triangles + index * 2;
    uint xy = ((uint*)vertices)[at];
    uint z = ((uint*)vertices)[at + 1];
    float3 steps = float3(float(xy & 0xFFFF), float(xy >> 16), float(z & 0xFFFF));
    return header.offset + steps * header.step;
}

// A vertex's normal and tangent in the world; `side` -1 where its transform mirrors it, else 1.
struct Turned {
    float3 normal;
    float4 tangent;
    float side;
};

// `vertex`'s normal and tangent in the world: the normal unnormalized, as interpolation
// denormalizes it anyway, and the tangent unit, as `shading_normal` takes it.
Turned turned(Vertex vertex, float4x4 transform) {
    float3x3 linear = (float3x3)transform;
    // Normals go by the inverse transpose: up to the determinant, the cofactor matrix, whose
    // columns are cross products of the transform's. Times the determinant's sign, so mirrored
    // normals still face out; the tangent's W flips with the bitangent.
    float3x3 columns = transpose(linear);
    float3 a = columns[0];
    float3 b = columns[1];
    float3 c = columns[2];
    float side = dot(a, cross(b, c)) < 0.0 ? -1.0 : 1.0;
    float3 normal = vertex.normal.x * cross(b, c) + vertex.normal.y * cross(c, a)
        + vertex.normal.z * cross(a, b);
    Turned out;
    out.normal = normal * side;
    out.tangent = float4(normalize(mul(linear, vertex.tangent.xyz)), vertex.tangent.w * side);
    out.side = side;
    return out;
}

// The least roughness shading takes, Filament's: below it the specular lobe is too narrow to
// filter; at 0 its peak divides by 0.
static const float LEAST_ROUGHNESS = 0.045;
static const uint UNLIT = 1;
static const uint NORMAL_MAPPED = 2;
static const uint SPECULAR_GLOSSINESS = 4;
static const uint BLENDED = 8;
static const uint CLEARCOAT_NORMAL_MAPPED = 32;
static const uint SOLID = 16;
// `MARGIN` in src/shadow.rs: the texels inside its sphere's sides a cascade keeps its points to.
static const float MARGIN = 8.0;
// `BORDER` in src/shadow.rs: the last share of a map's way ahead of the view, and of its box, where
// its shadows give way to the next map's.
static const float BORDER = 0.1;
// The share of its map's side that a cascade's sphere spans: a tile of the map's 32 less than all
// of it, as `Cascades::span` in src/shadow.rs has it. The map's box is that tile wider, so it moves
// a tile at a time.
static const float SPAN = 31.0 / 32.0;
// The normal offset against self-shadowing (Holbert, "Saying Goodbye to Shadow Acne", GDC 2011),
// in texels of the cascade times the sine of the light's angle to the normal. On a sloped plane
// the filter's texels, up to 3 away, are up to 3 tangents nearer the light: 3 sines along the
// normal are 3 tangents nearer.
static const float NORMAL_OFFSET = 3.0;
// The offset toward the light too, in texels of the cascade. Facing the light, the normal offset is
// 0, and the rasterizer's and shader's depths differ by rounding alone, which would self-shadow.
static const float LIGHT_OFFSET = 1.0;
// What `at_a_joint` tells a surface's own texels from others' by, in texels of depth:
// - How much nearer the light than its plane a texel is that shades it.
// - How much nearer at most, for what stands against it, and at most in the world's units: far off, a
//   texel is wide, and a crown's leaves would all be taken to touch. Half of what shades it must.
// - How much farther a texel is where the surface isn't, past what the filter and the maps' own push
//   (`DEPTH_BIAS` in src/shadow.rs) make of the plane's slope.
static const float SHADES = 0.1;
static const float TOUCHES = 6.0;
static const float TOUCHES_MOST = 0.06;
static const float ENDS = 1.0;
// The share of the filter that lies past the surface's end from which it's all told so, over 1.
static const float ENDED = 200.0;
// The same for the surface's own texels. What casts no shadow, such as glass, has none in the map.
static const float OWNED = 100.0;
// Of its own texels and those that shade it, the share that must be its own for any light to reach it. By
// a joint up to two thirds that look so are the ceiling's first, too near it to tell.
static const float OWN_LEAST = 0.75;
// `Shadows::passing` where glass doesn't cast: `NO_PASSING` in src/shadow.rs.
static const uint NO_PASSING = 0xFFFFFFFF;
// How much nearer the light than a point the nearest glass must be, in a map's depth, to pass the
// point its light: two steps of a half float's depth near 1, where the map keeps it.
static const float PASSING_MARGIN = 1.0 / 1024.0;

// Whether `sampled` picks levels by derivatives scaled as its bias would, in place of the bias.
// Apple's GPUs ignore a bias under the materials' anisotropic samplers, so there the model
// pipelines for a view rendered below its size specialize it to true (`Scaled` in src/mesh.rs).
[vk::constant_id(0)] const bool SCALED = false;

// `material`'s texture `which` at `uv`, its level biased by `bias` (`Frame::mip_bias`).
// Non-uniform: one draw's instances can carry different materials.
float4 sampled(Material material, uint which, float2 uv, float bias) {
    uint2 at = material.textures[which];
    Texture2D texture = textures[NonUniformResourceIndex(texture_slot(at.x))];
    SamplerState sampler = samplers[NonUniformResourceIndex(at.y)];
    if (SCALED) {
        float scale = exp2(bias);
        return texture.SampleGrad(sampler, uv, ddx(uv) * scale, ddy(uv) * scale);
    }
    return texture.SampleBias(sampler, uv, bias);
}

// `sampled`, its level picked by `uv`'s change a pixel `across` and `down`, where nothing finds
// derivatives.
float4 sampled_by(Material material, uint which, float2 uv, float2 across, float2 down) {
    uint2 at = material.textures[which];
    Texture2D texture = textures[NonUniformResourceIndex(texture_slot(at.x))];
    return texture.SampleGrad(samplers[NonUniformResourceIndex(at.y)], uv, across, down);
}

// What the normals under the texels that `material`'s normal map is sampled over add to GGX's alpha
// squared, at `uv`, which changes by `across` and `down` a pixel: 0 where the material has no
// texture of it, as where its metallic-roughness map's levels hold it (src/texture.rs's
// `normal_spread`).
float mapped_spread(Material material, float2 uv, float2 across, float2 down) {
    if (material.normal_spread == 0) {
        return 0.0;
    }
    uint packed = material.normal_spread;
    Texture2D texture = textures[NonUniformResourceIndex(texture_slot(packed & 0x0FFFFFFF))];
    float root =
        texture.SampleGrad(samplers[NonUniformResourceIndex(packed >> 28)], uv, across, down).a;
    // Its first level is the normal map's third. Nearer, the spread falls with the level, to none
    // at the normal map's first: a level picked as the samplers pick theirs, of 16 samples at most.
    float2 size;
    texture.GetDimensions(size.x, size.y);
    float2 lengths = float2(dot(across * size, across * size), dot(down * size, down * size));
    float finest = max(min(lengths.x, lengths.y), max(lengths.x, lengths.y) / 256.0);
    return root * root * saturate(1.0 + 0.25 * log2(max(finest, 1e-9)));
}

float pow5(float x) {
    float x2 = x * x;
    return x2 * x2 * x;
}

// Schlick's Fresnel of head-on color `f0` and grazing color `f90` at cosine `c` to the normal.
float3 schlick(float3 f0, float f90, float c) {
    return f0 + (f90 - f0) * pow5(1.0 - saturate(c));
}

// What Fresnel takes of glTF's diffuse, (1 - F(v.h)) c / pi, past F0, from a uniform sky seen at a
// cosine of `n_dot`, over 1 - F0: the cosine-weighted mean of (1 - v.h)^5 over the ways in. A
// quartic fitted to it, within 1e-4; 0.028 at grazing, 0 head-on.
float diffuse_fresnel(float n_dot) {
    return 0.0282312 + n_dot * (-0.0800283 + n_dot * (0.0865912 + n_dot * (-0.0436652
        + n_dot * 0.00895321)));
}

// Lagarde and de Rousiers' specular occlusion ("Moving Frostbite to Physically Based Rendering",
// 2014, listing 26), of GGX's alpha, as Filament takes it: a rough lobe takes `occlusion`, as
// diffuse does; a smooth one less at grazing angles, more head-on.
float specular_occlusion(float n_dot_v, float occlusion, float roughness) {
    float alpha = roughness * roughness;
    return saturate(pow(n_dot_v + occlusion, exp2(-16.0 * alpha - 1.0)) - 1.0 + occlusion);
}

// An orthonormal basis about unit `n` (Duff et al., "Building an Orthonormal Basis, Revisited",
// 2017).
void basis(float3 n, out float3 t, out float3 b) {
    float s = n.z >= 0.0 ? 1.0 : -1.0;
    float a = -1.0 / (s + n.z);
    float c = n.x * n.y * a;
    t = float3(1.0 + s * n.x * n.x * a, s * c, -s * n.x);
    b = float3(c, s + n.y * n.y * a, -n.y);
}

// A golden angle's turn, by which each of a disk's samples follows the one before.
static const float2 GOLDEN = float2(-0.7373688780783197, 0.6754902942615238);

float2 turned_golden(float2 way) {
    return float2(way.x * GOLDEN.x - way.y * GOLDEN.y, way.x * GOLDEN.y + way.y * GOLDEN.x);
}

// The way a disk's first sample is turned by `noise`, 0 to 1 twice, and how far out it is, 0 to 1.
float3 turned_by(float2 noise) {
    float turn = 2.0 * PI * noise.x;
    return float3(cos(turn), sin(turn), noise.y);
}

// How lit `uv` at `depth` is in shadow map `map`, `size` texels across: texels 1 where `depth` is
// no farther from the light, weighted by Castaño's kernel of 5 ("Shadow Mapping Summary", 2013, as
// The Witness filters shadows): 4 at the point to 0 three texels away, in three straight pieces.
// It's continuous, so edges move smoothly. Nine comparison-filtered samples of four texels, placed
// so their weights sum to the kernel.
//
// Where `SLOPED`, each compares with `depth` at `uv` and `slope` more a texel, across and down: with a
// plane's.
float filtered<let SLOPED : bool>(uint map, float2 uv, float depth, float size, float2 slope) {
    Texture2D texture = textures[NonUniformResourceIndex(map)];
    SamplerComparisonState compare = comparisons[COMPARISON_SAMPLER];
    float2 texels = uv * size;
    // The texel corner nearest the point, and how far past the texel center before it the point
    // is, 0 to 1.
    float2 corner = floor(texels + 0.5);
    float2 s = texels + 0.5 - corner;
    float2 base = corner - 0.5;
    // Each sample's weight and place, from the texel center before the corner, across then down.
    float3 wu = float3(4.0 - 3.0 * s.x, 7.0, 1.0 + 3.0 * s.x);
    float3 u = float3((3.0 - 2.0 * s.x) / wu.x - 2.0, (3.0 + s.x) / 7.0, s.x / wu.z + 2.0);
    float3 wv = float3(4.0 - 3.0 * s.y, 7.0, 1.0 + 3.0 * s.y);
    float3 v = float3((3.0 - 2.0 * s.y) / wv.x - 2.0, (3.0 + s.y) / 7.0, s.y / wv.z + 2.0);
    float sum = 0.0;
    // Unrolled, as `shadowed`'s cascades are, so `u`, `v` and their weights index by constants.
    [ForceUnroll]
    for (uint j = 0; j < 3; j++) {
        [ForceUnroll]
        for (uint i = 0; i < 3; i++) {
            float2 at = (base + float2(u[i], v[j])) / size;
            float with = depth;
            if (SLOPED) {
                with += dot(slope, at * size - texels);
            }
            sum += wu[i] * wv[j] * texture.SampleCmpLevelZero(compare, at, with);
        }
    }
    return sum / 144.0;
}

float filtered(uint map, float2 uv, float depth, float size) {
    return filtered<false>(map, uv, depth, size, float2(0.0));
}

// Whether any of 16 texels round `uv` holds what lies past a surface's end, as `at_a_joint` takes it: a
// cheaper look, which most points of a surface pass.
bool ends_near(uint map, float2 uv, float depth, float size, float2 steep, float unit) {
    Texture2D texture = textures[NonUniformResourceIndex(map)];
    float farthest = 1.0;
    [ForceUnroll]
    for (uint i = 0; i < 4; i++) {
        float2 at = float2((i & 1) == 0 ? -2.0 : 2.0, (i & 2) == 0 ? -2.0 : 2.0);
        float4 held = texture.GatherRed(samplers[NEAREST_REPEAT], uv + at / size);
        farthest = min(farthest, min(min(held.x, held.y), min(held.z, held.w)));
    }
    return farthest < depth - max(steep.x, steep.y) - 3.0 * (steep.x + steep.y) - ENDS * unit;
}

// `lit`, what a map tells of a point moved off its surface, or less where the surface ends against
// something without thickness: `uv` and `depth` are the point's own, unmoved, on a triangle of normal
// `off` in the light's space, and `unit` is the map's depth over a texel, which is `texel` of the world's
// units.
//
// Moved toward the light, a point just under a ceiling that has no thickness is over it, and past the
// wall's top the filter finds nothing to shade it. So a line of sun ran along the joint. Here the texels
// are told apart by the surface's plane: those that shade the point, those past its end, where they hold
// what's far behind, and its own. It's lit only where most of the rest are its own (`OWN_LEAST`).
//
// It asks for what touches the surface. Leaves apart by more shade each other by chance, and there the
// texels beside a leaf tell of its light as well as its own.
float at_a_joint(uint map, float2 uv, float depth, float size, float lit, float unit, float texel,
                 float3 off) {
    float2 slope = float2(-off.x, off.y) * (unit / off.z);
    float2 steep = abs(slope);
    // A sample's four texels are up to one from it each way, and the maps push a plane's back by its slope.
    float push = max(steep.x, steep.y);
    float own = push + steep.x + steep.y + ENDS * unit;
    float past = filtered<true>(map, uv, depth - own, size, slope);
    if (!(past > 0.0)) {
        return lit;
    }
    // Over a bevel's edge another face of it can be pushed by next to nothing.
    float shades = SHADES * unit + steep.x + steep.y;
    float shaded = 1.0 - filtered<true>(map, uv, depth + shades, size, slope);
    if (!(shaded > 0.0)) {
        return lit;
    }
    float touches = min(TOUCHES, TOUCHES_MOST / texel) * unit;
    float apart = 1.0 - filtered<true>(map, uv, depth + touches, size, slope);
    float owned = saturate(1.0 - shaded - past);
    float share = owned / (owned + shaded);
    return lerp(lit, min(lit, saturate((share - OWN_LEAST) / (1.0 - OWN_LEAST))),
                saturate(2.0 - 2.0 * apart / shaded) * saturate(ENDED * past) * saturate(OWNED * owned));
}

// What glass lets through of the light to `uv` at `depth`, in map `map` of what it lets through,
// `size` texels across (model.slang's `passing_main`): of each of the four texels a bilinear read
// takes, exp(-rgb), its optical depth's light, where its nearest glass, in alpha, is nearer the
// light than `depth`; else all. They're weighed as a bilinear read weighs them. Reversed, depth
// falls away from the light.
float3 passed_through(uint map, float2 uv, float depth, float size) {
    Texture2D texture = textures[NonUniformResourceIndex(map)];
    SamplerState clamp_ = samplers[LINEAR_CLAMP];
    float4 red = texture.GatherRed(clamp_, uv);
    float4 green = texture.GatherGreen(clamp_, uv);
    float4 blue = texture.GatherBlue(clamp_, uv);
    float4 nearest = texture.GatherAlpha(clamp_, uv);
    // Gathered across from the bottom left, the second row first: (0, 1), (1, 1), (1, 0), (0, 0).
    float2 s = frac(uv * size - 0.5);
    float4 weights = float4((1.0 - s.x) * s.y, s.x * s.y, s.x * (1.0 - s.y),
                            (1.0 - s.x) * (1.0 - s.y));
    float3 passed = float3(0.0);
    [ForceUnroll]
    for (uint i = 0; i < 4; i++) {
        float3 through = depth < nearest[i] - PASSING_MARGIN
            ? exp(-float3(red[i], green[i], blue[i]))
            : float3(1.0);
        passed += weights[i] * through;
    }
    return passed;
}

// Shadows of lights of a size are percentage-closer soft shadows (Fernando, 2005): a search finds
// what stands between a point and the light, takes it all at its mean depth, and a filter as wide as
// the light's disk is there finds how much of the disk it covers.
//
// The search goes out to where something `LOOKED` times as near a lamp as the point is casts its
// penumbra. What's nearer the lamp than that casts a narrower one than paths show.
static const float LOOKED = 4.0;
// A texel counts for as far as this many times the radius its own penumbra has. Counted only
// within it, what's far from the point is missed from the penumbra's outer half.
static const float LOOKED_WIDE = 2.0;
// The reads that the search takes, of a texel each, and the filter, of four: in what the view shows,
// and the sun's in its reflections. Fewer miss what's thin more often, which lights its penumbra: on
// the tests' floor under a lamp of 20 cm, penumbrae are 5% too light with 5, and 3% with 8.
static const uint PENUMBRA_READS = 8;
static const uint REFLECTED_PENUMBRA_READS = 4;
// The least light, exposed, that a surface shows of a lamp whose penumbrae are filtered: a 600th of
// white, whose edge nobody sees. Most lamps that reach a point show less there, the more so on dark
// surfaces: their shadows are hard, which costs a quarter as much.
static const float SOFT_LEAST = 0.0016;
// The most texels the sun's search and filter reach, and `SOFT_MARGIN` in src/shadow.rs: the texels
// inside its sphere's sides a cascade of a light of a size keeps its points to, so that they reach
// only texels the map holds. What would cast a wider penumbra casts one this wide.
static const float SUN_REACH = 32.0;
static const float SOFT_MARGIN = 40.0;

// How much of the light casting the frame's shadows, half the angle of whose disk has tangent
// `tangent`, reaches a point at `uv` of shadow map `index`, `size` texels across, and `depth`, on a
// surface whose normal is `off` in the light's space. A texel there is `texel` of the world's units,
// which are `per_unit` of depth. `noise` turns the samples, a different way each pixel and frame,
// which TAA averages.
//
// The point's own plane doesn't shade it: a read compares with the plane's depth where it falls.
float sun_penumbra<let READS : uint>(uint index, float size, float2 uv, float depth, float3 off,
                                     float texel, float per_unit, float tangent, float2 noise) {
    Texture2D map = textures[NonUniformResourceIndex(index)];
    // The radius of what casts a penumbra a depth of 1 nearer the light, in texels.
    float widens = tangent / (per_unit * texel);
    float facing = max(off.z, 0.05);
    // A map's rows run down, against the light's space's Y.
    float2 slope = float2(-off.x, off.y) * (texel * per_unit / facing);
    float sine = sqrt(saturate(1.0 - off.z * off.z));
    float nearest = depth + (sine + LAMP_SPARE) * texel * per_unit / facing;
    float reach = clamp((1.0 - depth) * widens, 2.0, SUN_REACH);
    float turn = 2.0 * PI * noise.x;
    float2 way = float2(cos(turn), sin(turn));
    float weights = 0.0;
    float sum = 0.0;
    float clear = 0.0;
    [loop]
    for (uint k = 0; k < READS; k++) {
        float x = (float(k) + noise.y) / float(READS);
        float r = reach * x * x;
        float2 u = way * r;
        way = turned_golden(way);
        float found = map.SampleLevel(samplers[NEAREST_REPEAT], uv + u / size, 0.0).x;
        bool shades = found > nearest + max(dot(slope, u), 0.0);
        clear += shades ? 0.0 : 1.0;
        float casts = (found - depth) * widens;
        float wide = max(casts, 1.0);
        float weight = shades && min(casts, SUN_REACH) * LOOKED_WIDE >= r - 1.5
            ? x * x * x / (wide * wide)
            : 0.0;
        weights += weight;
        sum += weight * casts;
    }
    if (weights <= 0.0) {
        return 1.0;
    }
    if (clear == 0.0) {
        return 0.0;
    }
    float wide = min(sum / weights, SUN_REACH);
    float spread = sqrt(wide * wide + 1.0);
    float lit = 0.0;
    [loop]
    for (uint k = 0; k < READS; k++) {
        float2 u = way * (spread * sqrt((float(k) + noise.y) / float(READS)));
        way = turned_golden(way);
        lit += map.SampleCmpLevelZero(comparisons[COMPARISON_SAMPLER], uv + u / size,
                                      nearest + max(dot(slope, u), 0.0));
    }
    return lit / float(READS);
}

// How much of the light casting the frame's shadows reaches `world`, 0 to 1 a channel; `normal` is
// before the normal map, and `facet` its triangle's. The nearest of the first `COUNT` maps holding the
// point and the filter's texels shadows it, and lets through what glass does there (`passed_through`).
// Past them all it's lit. `known`: the share of that the maps tell, the rest taken as lit: 1, falling to
// 0 toward the last one's end, and 0 past it or them all.
// Along a map's far border, its shadows give way to the next one's. Under TAA each pixel takes one
// of the two, a different one each frame, by a number that the reads don't use. Without, it reads
// both.
// A light of `size`, half the angle its disk spans, casts penumbrae, by `READS` reads turned by
// `noise` (`sun_penumbra`). At a size of 0 the shadows are hard.
// The shadows are read through `frame`, each field where it's used, as `lit` says why: passed
// whole, their 256 bytes spilled from an M3's registers in the light loop.
float3 shadowed<let READS : uint, let COUNT : uint, let SURFACE : bool>(
    Frame* frame, float3 world, float3 normal, float3 facet, float3 to_light, float size,
    float2 noise, out float known) {
    float depth = dot(frame.shadows.view_depth.xyz, world) + frame.shadows.view_depth.w;
    float3 light = mul(frame.shadows.light_from_world, float4(world, 1.0)).xyz;
    float3 off = mul((float3x3)frame.shadows.light_from_world, normal);
    float3 plane = SURFACE ? mul((float3x3)frame.shadows.light_from_world, facet) : off;
    float n_dot_l = dot(normal, to_light);
    float sine = sqrt(saturate(1.0 - n_dot_l * n_dot_l));
    // Texels across a cascade's sphere.
    float span = frame.shadows.map_size * SPAN;
    float inside = 1.0 - 2.0 * (size > 0.0 ? SOFT_MARGIN : MARGIN) / span;
    bool dithers = frame.sky_noise != 0;
    // The difference spreads over TAA's 8 frames twice as evenly as the sum.
    float picked = frac(noise.x - noise.y);
    float3 sum = float3(0.0);
    // The share of the light that no map has told of yet.
    float left = 1.0;
    uint i = 0;
    [loop]
    while (left > 0.0) {
        // The map is found first, so the filters are inlined once, not in each of its turns.
        float3 n = float3(0.0);
        float4 cascade = float4(0.0);
        float share = 0.0;
        for (; i < COUNT; i++) {
            cascade = frame.shadows.cascades[i];
            n = (light - cascade.xyz) * cascade.w;
            float edge = max(max(abs(n.x), abs(n.y)), abs(n.z));
            if (edge >= inside) {
                continue;
            }
            float end = frame.shadows.ends[i];
            share = (end - depth) / (BORDER * end);
            // Its box reaches past its slice, and the next map holds what's past the box. But the
            // cascades' tiles are drawn no farther than the last one's end, which the boxes of a
            // view without perspective reach past.
            if (i + 1 < CASCADES) {
                float reach = frame.shadows.ends[CASCADES - 1];
                share = max(share, min(inside - edge, 1.0 - depth / reach) / BORDER);
            }
            share = dithers ? (share > picked ? 1.0 : 0.0) : saturate(share);
            if (share > 0.0) {
                break;
            }
        }
        if (i >= COUNT) {
            break;
        }
        float texel = 2.0 / (cascade.w * span);
        // The sphere's center's place in its map, which goes round its edges, and the depths the
        // map keeps.
        float4 placed = frame.shadow_places[i];
        // The light's space's +Z is toward the light.
        float3 moved = off * (NORMAL_OFFSET * sine) + float3(0.0, 0.0, LIGHT_OFFSET);
        float3 m = (light + moved * texel - cascade.xyz) * cascade.w;
        float2 offset = m.xy * float2(0.5, -0.5) * SPAN;
        float map_depth = m.z * placed.z + placed.w;
        // The point itself, unmoved.
        float2 own_uv = n.xy * float2(0.5, -0.5) * SPAN + placed.xy;
        float own_depth = n.z * placed.z + placed.w;
        float per_unit = cascade.w * placed.z;
        float reached;
        if (size > 0.0) {
            reached = sun_penumbra<READS>(frame.shadows.maps[i], frame.shadows.map_size, own_uv,
                                          own_depth, off, texel, per_unit, tan(size), noise);
        } else {
            reached = filtered(frame.shadows.maps[i], offset + placed.xy, map_depth,
                               frame.shadows.map_size);
        }
        // A plane along the light has no slope. By an interpolated normal's, a rounded edge would shade itself.
        if (SURFACE && reached > 1.0e-3 && plane.z > 0.05) {
            float unit = texel * per_unit;
            // A hard filter that's all lit has no joint by it, though its weights sum to a little under 1. A
            // penumbra's few reads can miss one.
            bool asks = size > 0.0
                ? ends_near(frame.shadows.maps[i], own_uv, own_depth, frame.shadows.map_size,
                            abs(plane.xy) * (unit / plane.z), unit)
                : reached < 1.0 - 1.0e-3;
            if (asks) {
                reached = at_a_joint(frame.shadows.maps[i], own_uv, own_depth, frame.shadows.map_size,
                                     reached, unit, texel, plane);
            }
        }
        float3 lit = float3(reached);
        uint passing = i < CASCADES ? frame.shadows.passing[i] : NO_PASSING;
        if (passing != NO_PASSING) {
            float4 pair = frame.shadows.passing_at[i / 2];
            float2 at = (i & 1) == 0 ? pair.xy : pair.zw;
            lit *= passed_through(passing, offset + at, map_depth, 0.5 * frame.shadows.map_size);
        }
        sum += left * share * lit;
        left *= 1.0 - share;
        i++;
    }
    known = 1.0 - left;
    return sum + left;
}

// `shadowed`'s, hard, for what the fog's volume blurs.
float3 shadowed(Frame* frame, float3 world, float3 normal, float3 to_light) {
    float known;
    return shadowed<1, MAPS, false>(frame, world, normal, normal, to_light, 0.0, float2(0.0), known);
}

// Which of a cube's faces a point `off` from its middle is ahead of, as `Shape::axes` in
// src/lamps.rs numbers them.
uint cube_face(float3 off) {
    float3 far = abs(off);
    uint axis = far.x >= far.y && far.x >= far.z ? 0 : (far.y >= far.z ? 1 : 2);
    float along = axis == 0 ? off.x : (axis == 1 ? off.y : off.z);
    return 2 * axis + (along < 0.0 ? 1 : 0);
}

// What lit shading reads of the frame's lamps' shadows. The tiles' address comes apart, as `lit`
// takes its lights': from the frame loaded whole. The rest is read through the frame where it's
// used: held across a walk of the hierarchies, it brings back KosmicKrisp's lost register writes.
struct LampMaps {
    LampFace* lamps;
    Frame* frame;
};

LampMaps lamp_maps(Frame* frame, LampFace* tiles) {
    LampMaps maps = { tiles, frame };
    return maps;
}

// The atlas that `face`'s tile is read from.
uint atlas_of(Frame* frame, LampFace face) {
    return (face.tile >> 24) == 0 ? frame.lamp_maps.x : frame.lamp_maps.y;
}

// Where a point `off` from `face`'s place falls: in the atlas, `size` texels across, and its depth.
// False where the tile doesn't hold it and the filter's texels round it, 3 each way. Nothing
// shades such a point: it's behind a spot, or past its cone as the tile has it.
bool in_tile(LampFace face, float3 off, float size, out float2 uv, out float depth) {
    float along = dot(face.ahead, off);
    float2 at = float2(dot(face.right, off), dot(face.down, off)) / (along * face.spread);
    float2 first = float2(float(face.tile & 0xFF), float(face.tile >> 8 & 0xFF)) * LAMP_CELL;
    float side = float(face.tile >> 16 & 0xFF) * LAMP_CELL;
    uv = (first + (at * 0.5 + 0.5) * side) / size;
    depth = LAMP_NEAR / along;
    return along > 0.0 && max(abs(at.x), abs(at.y)) * side <= side - 6.0;
}

// The offset along the normal that keeps a surface from shading itself in a lamp's tile, in texels:
// `LAMP_SLOPE` times the sine of the tile's axis's angle to the normal, and `LAMP_SPARE` more.
//
// A texel lies across the axis. So on a plane, a texel of the filter's that is `d` away is up to
// `d` sines nearer the light, by the normal. The filter's reach 3 away, and weigh less than a
// twentieth past 2.5. The spare is against rounding and the caster's level of detail, which is up
// to half a texel off.
static const float LAMP_SLOPE = 2.5;
static const float LAMP_SPARE = 0.5;

// Where a way from the lamp whose first tile is `first`, a cube's, falls in a tile beside the one
// `face`: `at` is where it crosses that one's plane, a unit ahead of the lamp. Its texel in
// `atlas`, and what the depth there is times to be `face`'s.
float2 lamp_beside(LampMaps maps, uint first, LampFace face, float2 at, out uint atlas,
                   out float per) {
    float3 way = face.ahead + face.right * at.x + face.down * at.y;
    LampFace beside = loadAligned<16>(&maps.lamps[first + cube_face(way)]);
    per = dot(beside.ahead, way);
    atlas = atlas_of(maps.frame, beside);
    float2 corner = float2(float(beside.tile & 0xFF), float(beside.tile >> 8 & 0xFF)) * LAMP_CELL;
    return corner + 0.5 * float(beside.tile >> 16 & 0xFF) * LAMP_CELL
        + float2(dot(beside.right, way), dot(beside.down, way)) / (per * beside.texel);
}

// How much of a lamp's sphere of `radius` reaches the point `off` from its middle, on a surface of
// `normal`, by its tiles, a cube's or one, from `first` (`lamp_shadow`'s). `face` is the point's
// own.
//
// All of it is in the plane of the point's tile, a unit ahead of the lamp, where depth is linear: a
// way from the point to the lamp's disk crosses it straight, by the disk's radii times how much
// nearer the lamp than the point it is, in 1 over the distance ahead. There, the disk that faces the
// point is an ellipse, longer by 1 over the cosine of the point's way to the axis, away from it.
//
// The point's own plane doesn't shade it: a read compares with the plane's depth where it falls, not
// the point's. `lift` moves the plane toward the light against rounding and what the tile's texels
// miss of it, in world units. It isn't the point that moves, so the shadow stays where it is.
//
// `turn` turns the samples, a different way each pixel and frame, which TAA averages.
//
// A read of the search takes one texel. Gathering four found penumbrae no better, and Bistro's view
// took a fifth longer to shade, by their arithmetic.
float lamp_penumbra<let READS : uint>(LampMaps maps, uint first, bool cube, LampFace face,
                                      float3 off, float3 normal, float radius, float lift,
                                      float3 turn) {
    float near = 1.0 / dot(face.ahead, off);
    float2 point = float2(dot(face.right, off), dot(face.down, off)) * near;
    float longer = sqrt(1.0 + dot(point, point));
    float2 stretch = point / (1.0 + longer);
    // The point's plane: its depth at the point, and how much more it is a unit along each way.
    float above = -dot(normal, off);
    float2 leans = float2(dot(normal, face.right), dot(normal, face.down));
    float plane = LAMP_NEAR * near / max(1.0 - lift / max(above, 1.0e-6), 0.25);
    float2 slope = leans * (plane / min(-above * near, -1.0e-3));
    // The radius of what casts a penumbra a depth of 1 nearer the lamp than the point is.
    float depth = LAMP_NEAR * near;
    float widens = radius / LAMP_NEAR;

    // The tile's middle, and half its side less the texels a read takes.
    float texel = face.texel;
    float side = float(face.tile >> 16 & 0xFF) * LAMP_CELL;
    float2 middle = float2(float(face.tile & 0xFF), float(face.tile >> 8 & 0xFF)) * LAMP_CELL
        + 0.5 * side;
    float inside = (0.5 * side - 1.0) * texel;
    float spare = inside - max(abs(point.x), abs(point.y));
    uint own = atlas_of(maps.frame, face);

    float reach = max(min(radius * (LOOKED - 1.0) * near, 1.0 - radius * near), 2.0 * texel);
    bool whole = reach * longer <= spare;
    float2 way = turn.xy;
    float weights = 0.0;
    float sum = 0.0;
    float clear = 0.0;
    [loop]
    for (uint i = 0; i < READS; i++) {
        // Closer together toward the middle, where what stands near the point shows.
        float x = (float(i) + turn.z) / float(READS);
        float r = reach * x * x;
        float2 u = way * r;
        way = turned_golden(way);
        float2 moved = u + stretch * dot(point, u);
        float2 at = point + moved;
        float2 read = middle + at / texel;
        uint atlas = own;
        float per = 1.0;
        if (!whole && max(abs(at.x), abs(at.y)) > inside) {
            // Nothing shades past a spot's cone.
            if (!cube) {
                clear += 1.0;
                continue;
            }
            read = lamp_beside(maps, first, face, at, atlas, per);
        }
        float found = textures[NonUniformResourceIndex(atlas)].Load(int3(int2(read), 0)).x * per;
        float casts = (found - depth) * widens;
        bool shades = found > plane + max(dot(slope, moved), 0.0);
        clear += shades ? 0.0 : 1.0;
        // By the area each read stands for, over the area its texel's penumbra spreads it over.
        float wide = max(casts, texel);
        float weight = shades && casts * LOOKED_WIDE >= r - 1.5 * texel
            ? x * x * x / (wide * wide)
            : 0.0;
        weights += weight;
        sum += weight * casts;
    }
    // Nothing stands between, or nothing is clear for as far as the filter could reach.
    if (weights <= 0.0) {
        return 1.0;
    }
    if (clear == 0.0) {
        return 0.0;
    }
    // A texel more, so that a narrow penumbra's edge doesn't step from texel to texel.
    float wide = sum / weights;
    float spread = sqrt(wide * wide + texel * texel);
    whole = spread * longer <= spare;
    // The lamp's height over the point's horizon, a radius along each way: what's under it counts
    // in the point's shading, not here.
    float2 rise = radius
        * (leans + (dot(leans, stretch) + above * near / longer) * point);
    float size = maps.frame.lamp_size;
    float lit = 0.0;
    float count = 0.0;
    [loop]
    for (uint i = 0; i < READS; i++) {
        float2 unit = way * sqrt((float(i) + turn.z) / float(READS));
        way = turned_golden(way);
        if (above + dot(rise, unit) <= 0.0) {
            continue;
        }
        float2 u = unit * spread;
        float2 moved = u + stretch * dot(point, u);
        float2 at = point + moved;
        float2 read = middle + at / texel;
        uint atlas = own;
        float per = 1.0;
        if (!whole && max(abs(at.x), abs(at.y)) > inside) {
            if (!cube) {
                continue;
            }
            read = lamp_beside(maps, first, face, at, atlas, per);
        }
        lit += textures[NonUniformResourceIndex(atlas)].SampleCmpLevelZero(
            comparisons[COMPARISON_SAMPLER], read / size,
            (plane + max(dot(slope, moved), 0.0)) / per);
        count += 1.0;
    }
    return count > 0.0 ? lit / count : 1.0;
}

// How much of `lights`' `i`th reaches `world`, 0 to 1, by its shadow's tiles: a point or spot
// light's, by `normal`, the point's before the normal map. Everything outside the light's
// sphere shades it, and nothing inside. If `soft`, a light of a size has penumbrae
// (`lamp_penumbra`), turned by `turn`.
//
// Everything is from where the light was as its tiles were drawn. A lamp among many that move waits
// for its turn, and its shadow stays whole till then.
//
// The offset is all along the normal: toward the light, it would take a point at a thin wall's foot
// through the wall. It's by the texel's size where the point is, and a pixel of the view more
// against the receiver's level of detail: the view may draw it that much farther in than the tile
// did.
//
// Where two of a cube's faces meet, each needs an offset of its own: on a floor, the least in the
// face that looks down at it and the most in the one beside. A step there would break a shadow in
// two. So near an edge, a face takes on the offset of the one beside it, all of it at the edge.
float lamp_shadow<let READS : uint>(LampMaps maps, Light* lights, uint i, float3 world,
                                    float3 normal, bool soft, float3 turn) {
    // The light's fields through its address, as `arriving` says why.
    uint shadow = lights[i].shadow;
    uint first = shadow & ~LAMP_CUBE;
    bool cube = shadow != first;
    float3 off = world - maps.lamps[first].place;
    float along;
    float sine;
    if (cube) {
        float3 far = abs(off);
        along = max(max(far.x, far.y), far.z);
        // 1 in the point's own face, and in another as near as its edge.
        float3 near = far / max(along, 1.0e-6);
        near *= near;
        float3 sines = sqrt(saturate(1.0 - normal * normal)) * (near * near);
        sine = max(max(sines.x, sines.y), sines.z);
    } else {
        float3 ahead = maps.lamps[first].ahead;
        along = max(dot(ahead, off), 0.0);
        float facing = dot(normal, ahead);
        sine = sqrt(saturate(1.0 - facing * facing));
    }
    float texel = maps.lamps[first].texel * along;
    float4 eye = maps.frame.eye;
    float pixel = maps.frame.lamp_pixel * (eye.w == 0.0 ? 1.0 : distance(eye.xyz, world));
    float radius = lights[i].size;
    if (READS > 0 && soft && radius > 0.0) {
        LampFace face = loadAligned<16>(&maps.lamps[cube ? first + cube_face(off) : first]);
        float lift = (sine + LAMP_SPARE) * texel + pixel;
        float lit = lamp_penumbra<READS>(maps, first, cube, face, off, normal, radius, lift, turn);
        return lerp(1.0, lit, face.strength);
    }
    off += normal * ((LAMP_SLOPE * sine + LAMP_SPARE) * texel + pixel);
    LampFace face = loadAligned<16>(&maps.lamps[cube ? first + cube_face(off) : first]);
    float size = maps.frame.lamp_size;
    float2 uv;
    float depth;
    if (!in_tile(face, off, size, uv, depth)) {
        return 1.0;
    }
    float lit = filtered(atlas_of(maps.frame, face), uv, depth, size);
    return lerp(1.0, lit, face.strength);
}

// `lamp_shadow` for a point in the air, by the four texels round it.
float lamp_shadow_in_air(LampMaps maps, Light* lights, uint i, float3 world, float3 to_light) {
    uint shadow = lights[i].shadow;
    uint first = shadow & ~LAMP_CUBE;
    float3 off = world - maps.lamps[first].place;
    float3 far = abs(off);
    float along = max(max(far.x, far.y), far.z);
    off += to_light * (LIGHT_OFFSET * maps.lamps[first].texel * along);
    LampFace face = loadAligned<16>(&maps.lamps[shadow != first ? first + cube_face(off) : first]);
    float2 uv;
    float depth;
    if (!in_tile(face, off, maps.frame.lamp_size, uv, depth)) {
        return 1.0;
    }
    Texture2D atlas = textures[NonUniformResourceIndex(atlas_of(maps.frame, face))];
    float lit = atlas.SampleCmpLevelZero(
        comparisons[COMPARISON_SAMPLER], uv, depth);
    return lerp(1.0, lit, face.strength);
}

// What a point's lights shade.
struct Surface {
    float3 world;
    float3 normal;
    // Before its normal map, where its shadows are sampled: the map's bumps cast none.
    float3 vertex_normal;
    // Of its triangle, toward the view: the plane that its shadow maps' texels lie on.
    float3 facet;
    float3 view;
    float n_dot_v;
    // Diffuse color, `alpha2`, roughness to the fourth power, and `roughness`, GGX's, alpha's
    // square root, by which the coat's albedo is read.
    float3 diffuse_color;
    float alpha2;
    float roughness;
    // What specular light is scaled by: 1, or 0 where the view shows diffuse light alone (a
    // diffuse color of 0 shows specular alone), or where the normal faces away from the view.
    float3 specular_weight;
    // Schlick's head-on color of the metal, or of a specular-glossiness material's specular, and
    // what its GGX takes of that Fresnel: how metallic the point is, times 1 more than
    // `scattered_again` of the metal's color; 1 for a specular-glossiness material.
    float3 metal;
    float3 metal_weight;
    // A metallic-roughness material's dielectric (dielectric.slang), and what its GGX takes of the
    // dielectric's Fresnel: 1 less how metallic the point is, times 1 more than its
    // `dielectric_again`; 0 for a specular-glossiness material, or a dielectric of IOR 1.
    Dielectric dielectric;
    CoatColor dielectric_weight;
    // The coat's albedo toward the view, A(v), and what its base gives off toward the view per
    // unit of light the coat lets through, (1 - A(v)) / (1 - Ā): dielectric.slang's `coat_albedo`
    // and `coat_mean`. 0 and 1 for a specular-glossiness material (`glossy`), whose diffuse loses
    // Schlick's Fresnel at v.h instead.
    CoatColor coat;
    CoatColor through_coat;
    bool glossy;
    // What the raster's glass reflects by GGX of Fresnel 1, per unit of its lobe: its glass's
    // share, (1 - metallic) times the transmission, of what its faces reflect (`glass_faces`),
    // over the lobe's albedo, as Cycles' Multiscatter GGX scales a lobe of Fresnel 1. 0 elsewhere,
    // and on paths traced, whose glass is a lobe of its own (trace.slang's `Glass`).
    float3 glass;
#if defined(TRANSLUCENT)
    // The diffuse color of light from behind it, which it lets through (`let_through`): 0 for none.
    float3 translucent;
#endif
#if defined(LAYERED)
    // What lies over all of it (layers.slang).
    Layers layers;
#endif
};

// The light `lights`' `i`th shines on `world`, before its shadows and the exposure, and which way
// it comes from, `to_light`.
float3 arriving(Light* lights, uint i, float3 world, out float3 to_light) {
    // Loaded here: passed in as a `Light`, it lost the lights' address in `lit`'s cluster loop on
    // AMD's driver (25.10.30) under slangc 2026.20.
    Light light = lights[i];
    float3 radiance = light.color;
    if (light.kind == 0) {
        to_light = -light.direction;
    } else {
        float3 between = light.position - world;
        // Kept off 0 at the light itself.
        float distance2 = max(dot(between, between), 1e-4);
        to_light = between * rsqrt(distance2);
        // The inverse square, eased to 0 at the range by KHR_lights_punctual's README's window,
        // max(min(1 - (distance / range)^4, 1), 0), not squared.
        float reach = sqrt(distance2) * light.inverse_range;
        float reach2 = reach * reach;
        float window = saturate(1.0 - reach2 * reach2);
        radiance *= window / distance2;
        float cone = saturate(dot(light.direction, -to_light) * light.angle_scale
            + light.angle_offset);
        radiance *= cone * cone;
    }
    return radiance;
}

// GGX's distribution's denominator before its square, (n.h)² (α² - 1) + 1, for unit normal and
// halfway ways whose cross product is `n_cross_h`. It takes 1 - (n.h)² as |n × h|² (Lagrange's
// identity), as Filament's `D_GGX` does. By subtraction, at the peak of a lobe of the least
// roughness, each f32 step in n.h moves D by 6%. The paths divide `brdf` by trace.slang's
// `specular_density`, which find n.h apart, so a mirror's light erred by percents: 2.7% dark on an
// RTX 4090.
float ggx_spread(float3 n_cross_h, float n_dot_h, float alpha2) {
    return dot(n_cross_h, n_cross_h) + alpha2 * n_dot_h * n_dot_h;
}

// GGX's specular about `normal` of `alpha2`, seen from `view` at a cosine of `n_dot_v` and lit from
// `to_light` at one of `n_dot_l`, per unit of Fresnel: its distribution times Smith's
// height-correlated visibility. `v_dot_h`: the cosine Fresnel takes, of the view to the halfway way.
float ggx_reflected(float3 normal, float3 view, float n_dot_v, float alpha2, float3 to_light,
                    float n_dot_l, out float v_dot_h) {
    float3 halfway = normalize(to_light + view);
    float n_dot_h = saturate(dot(normal, halfway));
    v_dot_h = saturate(dot(view, halfway));
    float spread = ggx_spread(cross(normal, halfway), n_dot_h, alpha2);
    float distribution = alpha2 / (PI * spread * spread);
    float visibility = 0.5
        / (n_dot_l * sqrt(n_dot_v * n_dot_v * (1.0 - alpha2) + alpha2)
            + n_dot_v * sqrt(n_dot_l * n_dot_l * (1.0 - alpha2) + alpha2));
    return distribution * visibility;
}

// `ggx_reflected` of `surface`.
float ggx_specular(Surface surface, float3 to_light, float n_dot_l, out float v_dot_h) {
    return ggx_reflected(surface.normal, surface.view, surface.n_dot_v, surface.alpha2, to_light,
                         n_dot_l, v_dot_h);
}

// What `surface` reflects toward its view of light from `to_light`, at a cosine of `n_dot_l` to its
// normal, per unit of that light, as paths traced take it, in two parts:
// - `specular`: GGX of the metal's Fresnel, the dielectric's and the raster's glass's, each by its
//   weight.
// - `diffuse`: a metallic-roughness material's is the coat's base, b (1 - A(v)) (1 - A(l)) / (π (1 -
//   Ā)), A the coat's albedo from its tables `coat` (dielectric.slang). A specular-glossiness
//   material's is Lambertian less Fresnel at v.h, as glTF's BRDF has it.
void brdf_parts(Surface surface, float3 to_light, float n_dot_l, float* coat, out float3 specular,
                out float3 diffuse) {
    float v_dot_h;
    float once = ggx_specular(surface, to_light, n_dot_l, v_dot_h);
    float3 fresnel = schlick(surface.metal, 1.0, v_dot_h) * surface.metal_weight
        + surface.dielectric_weight * dielectric_fresnel(surface.dielectric, v_dot_h)
        + surface.glass;
    float3 kept;
    if (surface.glossy) {
        kept = 1.0 - schlick(surface.metal, 1.0, v_dot_h);
    } else {
        // What the coat lets through from the light: 1 less its albedo that way.
        CoatColor albedo = coat_albedo_at(surface.dielectric, n_dot_l, surface.roughness, coat);
        kept = float3(surface.through_coat * (1.0 - albedo));
    }
    diffuse = kept * surface.diffuse_color / PI;
    specular = fresnel * (once * surface.specular_weight);
}

// `brdf_parts`' two, summed.
float3 brdf(Surface surface, float3 to_light, float n_dot_l, float* coat) {
    float3 specular;
    float3 diffuse;
    brdf_parts(surface, to_light, n_dot_l, coat, specular, diffuse);
    return diffuse + specular;
}

// What a point sees of a light of a size: a cone of even light, the sphere's or the disk's, cut by
// the point's horizon.
struct Shining {
    // Unit, toward the middle of what's above the horizon, and the sine of half the cone it spans.
    float3 to_light;
    float sine;
    // How much of the light is above the horizon, 0 to 1.
    float above;
};

// A light spanning a cone of sine `sine` about unit `to_light`, as a point of horizon `normal` sees
// it. What's above the horizon is taken as a cone of its own, as large, about its middle.
//
// Its two shares, of a disk cut by a line `t` of its radii under its middle, are polynomials within
// 0.002 of the exact ones: the area's, 1/2 + (asin t + t sqrt(1 - t²)) / π, and the area's times its
// middle's height over the line, t/2 + (t asin t + t² sqrt(1 - t²) + 2/3 (1 - t²)^(3/2)) / π.
Shining shining(float3 to_light, float sine, float3 normal) {
    Shining seen = { to_light, sine, 1.0 };
    float height = dot(normal, to_light);
    if (height >= sine) {
        return seen;
    }
    if (height <= -sine) {
        seen.above = 0.0;
        return seen;
    }
    float t = height / sine;
    float t2 = t * t;
    float above = 0.5 + t * (0.6366 - t2 * (0.0232 + 0.1134 * t2));
    float middle = 0.2122 + t * 0.5 + t2 * (0.3256 - 0.0378 * t2);
    seen.above = max(above, 1.0e-4);
    float raised = clamp(middle / seen.above, 0.0, 1.0) * sine;
    seen.to_light = normalize(to_light + normal * (raised - height));
    seen.sine = sine * sqrt(seen.above);
    return seen;
}

// GGX's specular of a light spanning a cone of sine `sine` about unit `to_light`, evenly bright: what
// a lobe of `alpha2`, roughness to the fourth power, about `normal` reflects toward `view`, at a
// cosine of `n_dot_v` to it, per unit of Fresnel and of the light's irradiance on what faces it.
// `v_dot_h`: the cosine Fresnel takes. As the cone narrows it's `ggx_specular`'s times n.l.
//
// The distribution's integral over the light is exact, in closed form. What's left, Smith's
// visibility and Fresnel, is taken at one way, the light's middle as the lobe sees it.
// - A way l is reflected by the normal h halfway to the view v, and h by l = 2 (v.h) h - v. So l is
//   within a cone of cosine C about c just where 2 (v.h) (c.h) - (v.c + C) h² >= 0: the light's image
//   among the normals is an elliptic cone, exactly.
// - GGX's distribution times n.h is a clamped cosine's with its normals' tangent parts scaled by
//   alpha (Walter; Heitz et al.'s linearly transformed cosines). So its integral over the cone is a
//   Lambertian's light from the cone scaled back, which has a closed form: with eigenvalues e3 > 0 >
//   e2, e1 of the scaled cone's quadratic form, it's e3 / sqrt((e3 - e1) (e3 - e2)) along e3's axis.
// - e3 is alpha² times the largest root of the cubic below. Newton's steps from above fall to it: 3
//   leave the light within 0.2%, over all roughnesses, sizes and ways. Its terms are written so that
//   nothing cancels as the light narrows.
// - The axis scaled back is the middle normal: halfway to a small light, and the lobe's peak for a
//   smooth lobe reflecting inside a large one.
// Held to integrals by the million over lights of up to 17 degrees' half-angle it's within 1% for
// metals and 5% at Fresnel's rise, off the horizon.
float sized_specular(float3 normal, float3 view, float n_dot_v, float alpha2, float3 to_light,
                     float sine, out float v_dot_h) {
    float n_dot_l = dot(normal, to_light);
    float sine2 = sine * sine;
    float cosine = sqrt(saturate(1.0 - sine2));
    float versine = sine2 / (1.0 + cosine);
    float3 between = view + to_light;
    float3 crossed = cross(normal, between);
    float up = n_dot_v + n_dot_l;
    float across = n_dot_v * n_dot_l;
    float along = dot(view, to_light) - across;
    float facing = max(0.5 * dot(between, between) - versine, 1.0e-6);
    float narrow = up * up - 2.0 * versine * across - sine2;
    // alpha2 m³ - t m² + b m - d.
    float b = dot(crossed, crossed) - 2.0 * versine * along - 2.0 * sine2 + alpha2 * narrow;
    float t = 2.0 * across - facing - 2.0 * alpha2 * (across + cosine);
    float d = sine2 * facing;
    // Bounds from above: the root had the other two been one, and the root without the cube.
    float m = (t + 2.0 * sqrt(max(t * t - 3.0 * alpha2 * b, 0.0))) / (3.0 * alpha2);
    if (t < 0.0) {
        float root = sqrt(max(b * b - 4.0 * t * d, 0.0));
        m = b > 0.0 ? 2.0 * d / (b + root) : min(m, (root - b) / (-2.0 * t));
    }
    [ForceUnroll]
    for (uint i = 0; i < 3; i++) {
        float value = ((alpha2 * m - t) * m + b) * m - d;
        float rise = (3.0 * alpha2 * m - 2.0 * t) * m + b;
        m = max(m - value / max(rise, 1.0e-20), 0.0);
    }
    float rise = max((3.0 * alpha2 * m - 2.0 * t) * m + b, 1.0e-20);
    float spread2 = max(narrow + (2.0 * (across + cosine) + m) * m, 1.0e-12);
    // The light's share of the distribution, over π sine².
    float share = alpha2 * m * sqrt(spread2) / (rise * PI * sine2);
    // The middle normal's slope: these much of the view's and the light's tangent parts.
    float g = cosine + m;
    float of_view = (n_dot_v + n_dot_l * g) / spread2;
    float of_light = (n_dot_l + n_dot_v * g) / spread2;
    float view2 = 1.0 - n_dot_v * n_dot_v;
    float light2 = 1.0 - n_dot_l * n_dot_l;
    float n_dot_h = rsqrt(1.0 + of_view * of_view * view2 + of_light * of_light * light2
                          + 2.0 * of_view * of_light * along);
    v_dot_h = saturate((n_dot_v + of_view * view2 + of_light * along) * n_dot_h);
    float cosine_l = max(2.0 * v_dot_h * n_dot_h - n_dot_v, 1.0e-4);
    float visibility = 0.5
        / (cosine_l * sqrt(n_dot_v * n_dot_v * (1.0 - alpha2) + alpha2)
            + n_dot_v * sqrt(cosine_l * cosine_l * (1.0 - alpha2) + alpha2));
    return share * 4.0 * v_dot_h / n_dot_h * visibility * cosine_l;
}

// Whether a light spanning a cone of sine `sine`, its middle `height` above the nearer of a point's
// horizons, lights a lobe of `alpha2` by its size. One wholly above it, a fifth as wide as the lobe
// or less, lights as a point as bright: a tilt of the normal by its half-angle's half dims GGX's peak
// by a 100th.
bool as_sized(float sine, float alpha2, float height) {
    return sine * sine > 0.04 * alpha2 || height < sine;
}

// `brdf_parts`' two times n.l, `n_dot_l`, of a light of a size, `seen`, per unit of the irradiance
// on what faces it of what's above the horizon. A sphere or a disk wholly above it lights Lambert's
// diffuse as a point as bright.
void sized_parts(Surface surface, Shining seen, float n_dot_l, float* coat, out float3 specular,
                 out float3 diffuse) {
    float v_dot_h;
    float once = sized_specular(surface.normal, surface.view, surface.n_dot_v, surface.alpha2,
                                seen.to_light, seen.sine, v_dot_h);
    float3 fresnel = schlick(surface.metal, 1.0, v_dot_h) * surface.metal_weight
        + surface.dielectric_weight * dielectric_fresnel(surface.dielectric, v_dot_h)
        + surface.glass;
    float3 kept;
    if (surface.glossy) {
        float3 halfway = normalize(seen.to_light + surface.view);
        kept = 1.0 - schlick(surface.metal, 1.0, saturate(dot(surface.view, halfway)));
    } else {
        CoatColor albedo = coat_albedo_at(surface.dielectric, n_dot_l, surface.roughness, coat);
        kept = float3(surface.through_coat * (1.0 - albedo));
    }
    diffuse = kept * surface.diffuse_color * (n_dot_l / PI);
    specular = fresnel * (once * surface.specular_weight);
}

// `sized_parts`' two, summed, by how much of the light is above the horizon.
float3 sized_brdf(Surface surface, Shining seen, float* coat) {
    float n_dot_l = dot(surface.normal, seen.to_light);
    if (n_dot_l <= 0.0 || seen.above <= 0.0) {
        return float3(0.0);
    }
    float3 specular;
    float3 diffuse;
    sized_parts(surface, seen, n_dot_l, coat, specular, diffuse);
    return seen.above * (diffuse + specular);
}

#if defined(TRANSLUCENT)
// The share and color of the light that `material` lets through from behind, in alpha and RGB, at
// `uv`, which changes by `across` and `down` a pixel. 0 for none.
float4 translucency_at(Material material, float2 uv, float2 across, float2 down) {
    if (!(material.translucency > 0.0)) {
        return float4(0.0);
    }
    uint maps[2] = material.translucent_textures;
    Texture2D shares = textures[NonUniformResourceIndex(texture_slot(maps[0] & 0x0FFFFFFF))];
    Texture2D colors = textures[NonUniformResourceIndex(texture_slot(maps[1] & 0x0FFFFFFF))];
    float share =
        shares.SampleGrad(samplers[NonUniformResourceIndex(maps[0] >> 28)], uv, across, down).a;
    float3 color =
        colors.SampleGrad(samplers[NonUniformResourceIndex(maps[1] >> 28)], uv, across, down).rgb;
    return saturate(float4(material.translucent_color * color, material.translucency * share));
}

// Has `lit`, a point of `material` that's `metallic`, let through light from behind it, as
// KHR_materials_diffuse_transmission mixes it: `through`'s alpha of what it diffuses comes from
// behind instead, colored `through`'s RGB rather than the base color (`translucency_at`).
void let_through(inout Surface lit, Material material, float metallic, float4 through) {
    float diffused = lit.glossy ? 1.0 - max(max(lit.metal.r, lit.metal.g), lit.metal.b)
                                : 1.0 - metallic;
    lit.diffuse_color *= 1.0 - through.a;
    lit.translucent = through.rgb * (through.a * diffused * (1.0 - material.transmission));
}

// Whether light on unit way `to_light` comes to `surface` from behind it, and through it.
bool comes_behind(Surface surface, float3 to_light) {
    return any(surface.translucent > 0.0) && dot(surface.vertex_normal, to_light) < 0.0;
}

// What `surface` lets through toward its view of light from unit `to_light`, behind it, at a cosine
// of `mu` to its normal turned over, per unit of that light: Lambertian, as `brdf_parts`' `diffuse`
// is, its light coming in through the coat of its far side, which is its near side's own. So it's
// the same either way, and what it diffuses and lets through is all that the coat does toward the
// view. GGX's tables `coat`.
float3 translucent_btdf(Surface surface, float3 to_light, float mu, float* coat) {
    float3 kept;
    if (surface.glossy) {
        float3 turned_over = to_light + (2.0 * mu) * surface.normal;
        float3 halfway = normalize(turned_over + surface.view);
        kept = 1.0 - schlick(surface.metal, 1.0, saturate(dot(surface.view, halfway)));
    } else {
        CoatColor albedo = coat_albedo_at(surface.dielectric, mu, surface.roughness, coat);
        kept = float3(surface.through_coat * (1.0 - albedo));
    }
    return kept * surface.translucent / PI;
}

// What `surface` lets through toward its view of a light behind it spanning a cone of sine `sine`
// about unit `to_light`, a point's if 0, per unit of its irradiance on what faces it: of what's
// above its far side's horizon and, on a `solid`, the interpolated normal's.
float3 light_through(Surface surface, float3 to_light, float sine, bool solid, float* coat) {
    float3 horizon = -surface.normal;
    if (solid && dot(surface.vertex_normal, to_light) > dot(surface.normal, to_light)) {
        horizon = -surface.vertex_normal;
    }
    Shining seen = shining(to_light, sine, horizon);
    float mu = -dot(surface.normal, seen.to_light);
    if (!(mu > 0.0) || !(seen.above > 0.0)) {
        return float3(0.0);
    }
    float3 light = translucent_btdf(surface, seen.to_light, mu, coat) * (mu * seen.above);
#if defined(LAYERED)
    light *= layers_through(surface, seen.to_light, mu, coat);
#endif
    return light;
}

// The sky's and bounce light from round `surface`'s far side that it lets through toward its view,
// as luminance before the exposure, and in `bounced` bounce light's part. `occlusion`: the share of
// it that reaches the far side. `solid` as `lit` has it, and `mature_only` as `bounce_at_with`.
float3 light_behind(Frame* frame, Surface surface, float occlusion, bool solid, bool mature_only,
                    out float3 bounced) {
    float3 normal = -surface.normal;
    float3 vertex_normal = -surface.vertex_normal;
    float4 found = float4(0.0, 0.0, 0.0, 1.0);
    if (frame.probes.irradiance != 0) {
        Ways ways;
        ways.world = surface.world;
        ways.vertex_normal = vertex_normal;
        ways.normal = normal;
        ways.view = reflect(surface.view, surface.normal);
        found = bounce_at_with(frame, ways, mature_only);
    }
    float3 sky = float3(0.0);
    if (frame.specular_levels > 0) {
        sky = cubes[frame.irradiance]
            .SampleLevel(samplers[LINEAR_CLAMP], sky_way(frame.sky_turn, normal), 0.0).rgb;
        if (solid) {
            sky = max(sky - hidden_sky(frame, normal, vertex_normal), 0.0);
        }
        sky *= found.a * frame.sky_luminance;
    }
    float3 through = surface.translucent * diffuse_kept(surface) * occlusion;
    bounced = found.rgb * through;
    return bounced + sky * through;
}
#endif

// The light the frame's `i`th light reflects from `surface` toward the view by `brdf`, the coat's
// tables `coat`, before the exposure. Light `shadowing` takes `shadow`, a channel each, as
// `shadow_of` found it, and one with a shadow in `lamps` that, its penumbra by `READS` reads
// turned by `turn` (`turned_by`). A light of a size shines from all of its sphere or disk
// (`sized_brdf`). With 0 `READS`, as in reflections, it shines from its middle, and its shadows are
// hard.
// On a `solid`'s surface (`lit`), none comes from below the interpolated normal, however a normal
// map turns the normal toward the light: the surface hides it, as paths traced and Cycles take it.
// Where `LAYERED`, it reflects off the layers over the surface too. Where `TRANSLUCENT`, what comes
// from behind the surface comes through it (`light_through`), by the shadows on its far side.
float3 reflected<let READS : uint>(Light* lights, float* coat, LampMaps lamps, Surface surface,
                                   uint i, uint shadowing, float3 shadow, bool solid,
                                   float3 turn) {
    float3 to_light;
    float3 radiance = arriving(lights, i, surface.world, to_light);
    float n_dot_l = dot(surface.normal, to_light);
    float size = READS > 0 ? lights[i].size : 0.0;
    // The sine of half the angle it spans here: none of a point's.
    float sine = 0.0;
    if (size > 0.0) {
        sine = lights[i].kind == 0 ? sin(size) : size / distance(lights[i].position, surface.world);
        // Nothing inside its sphere is lit by it.
        if (sine >= 1.0) {
            return float3(0.0);
        }
    }
#if defined(LAYERED)
    // Off a sheen, whose normal is between these, only where they'd reflect.
    if (surface.layers.coat.weight > 0.0) {
        n_dot_l = max(n_dot_l, dot(surface.layers.coat.normal, to_light));
    }
#endif
    // The interpolated normal of the side it lights.
    float3 side = surface.vertex_normal;
    // None from behind, or from past its range or outside its cone: a cluster lists every light
    // reaching its box, and most of its points can lie beyond a light's range.
    bool faces = !(n_dot_l <= -sine || (solid && dot(side, to_light) < -sine));
#if defined(TRANSLUCENT)
    float3 through = float3(0.0);
    if (any(surface.translucent > 0.0) && any(radiance > 0.0)) {
        through = light_through(surface, to_light, sine, solid, coat);
        side = comes_behind(surface, to_light) ? -side : side;
    }
    if ((!faces && all(through <= 0.0)) || all(radiance <= 0.0)) {
        return float3(0.0);
    }
#else
    if (!faces || all(radiance <= 0.0)) {
        return float3(0.0);
    }
#endif
    if (READS > 0) {
        // The view finds what it shows before its shadow, whose penumbra it finds only where that shows.
        float3 shown;
#if defined(LAYERED)
        shown = through * radiance;
        if (faces) {
            shown += layered_light(surface, to_light, sine, solid, coat) * radiance;
        }
#else
        // The nearer of its two horizons.
        bool hidden = solid && dot(side, to_light) < n_dot_l;
        float3 horizon = hidden ? side : surface.normal;
        if (as_sized(sine, surface.alpha2, dot(horizon, to_light))) {
            shown = sized_brdf(surface, shining(to_light, sine, horizon), coat) * radiance;
        } else {
            shown = brdf(surface, to_light, n_dot_l, coat) * (radiance * n_dot_l);
        }
#endif
        if (i == shadowing) {
            return shown * shadow;
        }
        if (lights[i].shadow == NO_LAMP_SHADOW) {
            return shown;
        }
        // Its surface before the normal map faces the light too, or the surface itself shades it.
        if (dot(side, to_light) <= -sine) {
            return float3(0.0);
        }
        bool soft = luminance(shown) * lamps.frame.exposure > SOFT_LEAST;
        return shown * lamp_shadow<READS>(lamps, lights, i, surface.world, side, soft, turn);
    }
    // Rays find the shadow first, and nothing where it's shaded.
    if (i == shadowing) {
        radiance *= shadow;
    } else if (lights[i].shadow != NO_LAMP_SHADOW) {
        float lit = dot(side, to_light) <= -sine
            ? 0.0
            : lamp_shadow<READS>(lamps, lights, i, surface.world, side, false, turn);
        if (lit <= 0.0) {
            return float3(0.0);
        }
        radiance *= lit;
    }
#if defined(TRANSLUCENT)
    if (!faces) {
        return through * radiance;
    }
#endif
    return brdf(surface, to_light, n_dot_l, coat) * (radiance * n_dot_l);
}

// GGX's Smith Λ toward unit `w`, above the horizon, of `alpha2`, roughness to the fourth power.
float smith_lambda(float3 w, float alpha2) {
    float z2 = w.z * w.z;
    return 0.5 * (sqrt(1.0 + alpha2 * (1.0 - z2) / z2) - 1.0);
}

// The most taps a pixel takes of the sky's specular light each frame under TAA (`sky_lobe`). Eight
// left rough metal grainy as the view turned: on gold of roughness 0.25, 2 to 10 times the split
// sum's pixels changed by 3 levels or more between frames. Sixteen leave 1.2 to 2.7 times. Each 8
// took about 0.35 ms of a frame of 2560 by 1440 on an M5 Max.
static const uint SKY_TAPS = 16;
// The least of the sky's light a point shows by reflection, as luminance, at which it takes all
// `SKY_TAPS` (`sky_light`); below it, half. Metal reflects half or more of the light, a dielectric
// 4% head-on and more at a glance. At 8 taps, the lab's dielectric spheres and all of Sponza showed
// no more grain than the split sum.
static const float SKY_TAPS_ALL = 0.25;
// About the least at which it takes any (`takes_sky_taps`). In a street or a room, where little of the sky
// shows, how much does errs by more than the split sum's lookup of its light. Bistro's opening view at
// 3024 by 1890 and a render scale of 0.75 takes 21.0 ms on an M5 Max so, and 22.2 with taps all over it.
static const float SKY_TAPS_LEAST = 0.02;
// The lattice the taps lie on in the cap's two numbers: tap i at (i, 5 i) / 16, then turned by
// the pixel's noise, wrapping round. Of the lattices of 16 points, its points lie furthest apart,
// and its even taps are the 8-point lattice of the same rule. Eight taps on that lattice flickered
// half as much as on a grid of 4 by 2.
static const uint SKY_LATTICE = 5;
// The taps that each tap's blur is chosen for: filtered importance sampling's N (Křivánek and
// Colbert, "Real-time Shading with Filtered Importance Sampling", 2008). It's 16 frames of
// `SKY_TAPS`, between the 10 or so a moving view's history holds and the 25 a still one's does
// (taa.slang). A pixel taking half the taps keeps it, so both counts blur alike and differ only in
// grain. At 128, a window's streak on a floor of roughness 0.5 came out 9% too wide at its far end.
static const float SKY_TAPS_AVERAGED = 256.0;

// Whether `pixel`, which shows `weight` of the sky's light by reflection, takes `sky_lobe`'s taps of it in
// this frame, and not the split sum: under TAA, more often the more it shows, from half `SKY_TAPS_LEAST`
// to one and a half, so that no edge shows between the two.
bool takes_sky_taps(Frame* frame, uint2 pixel, float weight) {
    return frame.sky_noise != 0
        && weight > SKY_TAPS_LEAST * (0.5 + noise_at(pixel, frame.sky_noise - 1).x);
}

// What each of `sky_lobe`'s taps reads of its lobe, found once a pixel.
struct SkyLobe {
    float3 t;
    float3 b;
    float3 n;
    float3 v;
    // The normal below whose horizon a tap takes no light: the interpolated normal on a solid's
    // surface (`lit`'s `solid`), else `n`, below whose horizon no tap falls.
    float3 horizon;
    float alpha;
    float alpha2;
    float lambda_v;
    float3 stretched;
    float bound;
    float per_distribution;
    float texel;
    float width;
    float most;
};

// Adds `sky_lobe`'s tap `i` of `lobe`, turned by `turned`: its light times its weight to `sum`,
// and its weight to `weights`; nothing where it reflects below the horizon. Below the interpolated
// normal's horizon it adds its weight alone: paths traced take no light from there, as Cycles'
// samples don't (trace.slang's header).
void sky_tap(Frame* frame, float* tables, Surface surface, SkyLobe lobe, uint i, float2 turned,
             inout float3 sum, inout float3 weights) {
    float2 u = frac(float2(float(i), float(i * SKY_LATTICE)) / float(SKY_TAPS) + turned);
    float phi = 2.0 * PI * u.x;
    float z = (1.0 - u.y) * (1.0 + lobe.bound) - lobe.bound;
    float sine = sqrt(saturate(1.0 - z * z));
    float3 h = float3(sine * cos(phi), sine * sin(phi), z) + lobe.stretched;
    float alpha = lobe.alpha;
    float alpha2 = lobe.alpha2;
    float3 m = normalize(float3(alpha * h.x, alpha * h.y, max(h.z, 0.0)));
    float v_dot_m = dot(lobe.v, m);
    float3 l = 2.0 * v_dot_m * m - lobe.v;
    if (l.z <= 0.0) {
        return;
    }
    float shadowing = 1.0 / (1.0 + lobe.lambda_v + smith_lambda(l, alpha2));
    float3 fresnel = schlick(surface.metal, 1.0, v_dot_m) * surface.metal_weight
        + surface.dielectric_weight * dielectric_fresnel(surface.dielectric, v_dot_m)
        + surface.glass;
    float3 weight = fresnel * shadowing;
#if defined(LAYERED)
    weight *= way_through(surface.layers, l.z);
#endif
    float spread = m.z * m.z * (alpha2 - 1.0) + 1.0;
    float density = alpha2 / (PI * spread * spread) * lobe.per_distribution;
    float solid = 1.0 / (SKY_TAPS_AVERAGED * density);
    float3 way = l.x * lobe.t + l.y * lobe.b + l.z * lobe.n;
    float above = dot(way, lobe.horizon);
    if (above < 0.0) {
        weights += weight;
        return;
    }
    // Each level's texels span 4 times the last's solid angle; the lesser of l.z and `above`, in
    // radians, is about the tap's height above the horizons, and the next level's texel spans
    // 2^(level + 1) of the first's across.
    float level = min(0.5 * log2(solid / lobe.texel), log2(min(l.z, above) / lobe.width) - 1.0);
    float3 shown = weight;
#if defined(LAYERED)
    // Not in `weights`: what a sheen holds back of a way is lost, not made up by the others.
    shown *= way_under_sheen(surface.layers, way, tables);
#endif
    sum += shown * cubes[frame.radiance]
        .SampleLevel(samplers[LINEAR_CLAMP], sky_way(frame.sky_turn, way),
                     clamp(level, 0.0, lobe.most))
        .rgb;
    weights += weight;
}

// The prefiltered sky's light over `surface`'s GGX lobe toward its view, per unit of reflectance,
// by taps that `pixel` turns each frame, where the split sum's one lookup misses a glancing view's
// lobe: `SKY_TAPS` where `strong`, half of them elsewhere. False if no tap reflects above the
// horizon. Where `solid`, as `lit` says, a tap below the interpolated normal's horizon counts its
// weight but no light, as a normal map's bumps on paths traced take none from there.
// - Each tap reflects the view off a normal visible from it, drawn as trace.slang's
//   `visible_normal` draws them, from Eto and Tokuyoshi's bounded cap ("Bounded VNDF Sampling for
//   Smith-GGX Reflections", 2023): less the normals whose reflections all fall below the horizon,
//   which would be taps wasted. Its density is D(m) / (2 (k v.z + t)), k their Eq. 5 and t the
//   length of the view stretched to alpha 1. GGX's specular times n.l over it is F G2 times what's
//   the same for every tap. So the taps' mean, each weighed by its Fresnel and Smith's
//   height-correlated G2, is the lobe's mean light: it converges on the paths' as TAA adds frames,
//   and is exact under a uniform sky.
// - Each tap reads the cube the light is prefiltered from (`Frame::radiance`), at the level whose
//   texels span the solid angle the tap stands for, 1 / (N p), N being `SKY_TAPS_AVERAGED` and p
//   its density. Each level averages the one before, so its blur reaches about a texel: unlike the
//   specular light's levels, whose GGX lobes reach far, it can be kept above the horizon. So a
//   tap reads no level whose texels, or the next level's that trilinear filtering takes, span
//   more than its height above either horizon: what's below adds no light the lobe can't see.
// - The taps lie on a lattice of the cap's two numbers (`SKY_LATTICE`), turned by the pixel's
//   noise for the frame (`noise_at`, `Frame::sky_noise`). Half the taps are the lattice's even
//   ones.
bool sky_lobe(Frame* frame, float* tables, Surface surface, uint2 pixel, bool strong, bool solid,
              out float3 radiance) {
    radiance = float3(0.0);
    if (frame.radiance == 0) {
        return false;
    }
    SkyLobe lobe;
    float3 n = surface.normal;
    lobe.n = n;
    lobe.horizon = solid ? surface.vertex_normal : n;
    // About the normal, the view in the XZ plane, at the cosine the rest of shading takes.
    float3 across = surface.view - n * dot(surface.view, n);
    float sideways = dot(across, across);
    if (sideways > 1e-8) {
        lobe.t = across * rsqrt(sideways);
        lobe.b = cross(n, lobe.t);
    } else {
        basis(n, lobe.t, lobe.b);
    }
    float n_dot_v = surface.n_dot_v;
    float3 v = float3(sqrt(saturate(1.0 - n_dot_v * n_dot_v)), 0.0, n_dot_v);
    lobe.v = v;
    float alpha2 = surface.alpha2;
    float alpha = sqrt(alpha2);
    lobe.alpha = alpha;
    lobe.alpha2 = alpha2;
    lobe.lambda_v = smith_lambda(v, alpha2);
    // The cap, stretched to alpha 1: the view's way there, and the bound below which no normal
    // reflects above the horizon. Alpha is at most 1, so Eq. 5's sign is 1.
    float3 lengthened = float3(alpha * v.x, 0.0, v.z);
    float stretched_length = length(lengthened);
    lobe.stretched = lengthened / stretched_length;
    float s = 1.0 + v.x;
    float k = (1.0 - alpha2) * s * s / (s * s + alpha2 * v.z * v.z);
    lobe.bound = k * lobe.stretched.z;
    lobe.per_distribution = 1.0 / (2.0 * (k * v.z + stretched_length));
    // The cube's mean texel's solid angle at its first level, the angle across it, and its last
    // level, its full chain's.
    float size = float(frame.radiance_size);
    lobe.texel = 4.0 * PI / (6.0 * size * size);
    lobe.width = sqrt(lobe.texel);
    lobe.most = log2(size);
    float2 turned = noise_at(pixel, frame.sky_noise - 1);
    float3 sum = float3(0.0);
    float3 weights = float3(0.0);
    uint apart = strong ? 1 : 2;
    [loop]
    for (uint i = 0; i < SKY_TAPS; i += apart) {
        sky_tap(frame, tables, surface, lobe, i, turned, sum, weights);
    }
    if (all(weights <= 0.0)) {
        return false;
    }
    radiance = sum / max(weights, float3(1e-12));
    return true;
}

// The angle between `u` and `v`, which needn't be unit: atan2's, exact near 0 and π, where acos's
// isn't.
float angle_between(float3 u, float3 v) {
    return atan2(length(cross(u, v)), dot(u, v));
}

// What the irradiance looked up toward a normal map's normal `n` takes from below the
// interpolated normal `v`'s horizon, in the irradiance cube's units, irradiance over π. Paths
// traced and Cycles' Lambertian take nothing from there (`reflected`).
// - What `n`'s cosine reaches behind that horizon is a lune, which takes (1 - n.v) / 2 of a sky of
//   1: the tilted plane's (1 + cos θ) / 2 is what's left.
// - The lune's part above the world's horizon is the triangle n.w > 0, v.w < 0, w.y > 0. By
//   Lambert's formula, it takes half the sum, over its edges, of each edge's angle times `n`'s
//   cosine to the inward normal of the edge's circle, over π. Where two circles are one, it's all
//   the lune or none of it.
// - The ground below the world's horizon is taken as even: the cube's light straight down. So a
//   floor's hidden light is exact under any sky over an even ground.
// - The sky above it is the cube's light toward the lune's middle, lifted to the horizon if below,
//   less the ground that lookup takes: (1 - y) / 2 of its cosine's weight. The lune's
//   cosine-weighted middle is along θ n - sin θ v. So the whole is exact under a sky even above
//   the horizon and even below.
float3 hidden_sky(Frame* frame, float3 n, float3 v) {
    float cosine = dot(n, v);
    float lune = 0.5 - 0.5 * cosine;
    if (lune < 1e-6) {
        return float3(0.0);
    }
    float3 up = float3(0.0, 1.0, 0.0);
    float3 behind = -v;
    float3 behind_up = cross(behind, up);
    float3 up_n = cross(up, n);
    float3 n_behind = cross(n, behind);
    float above;
    if (dot(behind_up, behind_up) < 1e-12) {
        above = v.y > 0.0 ? 0.0 : lune;
    } else if (dot(up_n, up_n) < 1e-12) {
        above = n.y > 0.0 ? lune : 0.0;
    } else {
        // Each corner is where two circles meet, along the cross product of their normals, signed
        // to lie inside the third.
        float inside = dot(n, behind_up) >= 0.0 ? 1.0 : -1.0;
        behind_up *= inside;
        up_n *= inside;
        n_behind *= inside;
        float along_n = angle_between(up_n, n_behind);
        float along_behind = angle_between(n_behind, behind_up);
        float along_up = angle_between(behind_up, up_n);
        above = clamp((along_n - along_behind * cosine + along_up * n.y) / (2.0 * PI), 0.0, lune);
    }
    SamplerState clamp_ = samplers[LINEAR_CLAMP];
    TextureCube irradiance = cubes[frame.irradiance];
    float3 ground = irradiance.SampleLevel(clamp_, -up, 0.0).rgb;
    float3 hidden = ground * (lune - above);
    if (above > 0.0) {
        float sine = length(n_behind);
        float3 middle = atan2(sine, cosine) * n - sine * v;
        middle.y = max(middle.y, 0.0);
        float3 way = dot(middle, middle) > 1e-12 ? normalize(middle) : up;
        float3 seen = irradiance.SampleLevel(clamp_, sky_way(frame.sky_turn, way), 0.0).rgb;
        float3 sky = max((seen - ground * (0.5 - 0.5 * way.y)) / (0.5 + 0.5 * way.y), 0.0);
        hidden += sky * above;
    }
    return hidden;
}

// Where GGX's lobes as cosines start in the buffer of GGX's tables, after the coat's: `GGX_LTC` in
// src/ggx_ltc.rs, 32 rows of 32 lobes of four numbers.
static const uint LTC_FIRST = LAYER_TABLES_END;

// Where Cycles' tables of GGX glass's albedo, which trace.slang reads, start in the buffer of GGX's
// tables, after the lobes as cosines: src/ggx_glass.rs's `GGX_GLASS_E`, `GGX_GLASS_E_AVG`,
// `GGX_GLASS_INV_E` then `GGX_GLASS_INV_E_AVG`, as `CoatTables` writes them.
static const uint GLASS_E_FIRST = LTC_FIRST + 4 * 1024;
static const uint GLASS_E_AVG_FIRST = GLASS_E_FIRST + 32 * 1024;
static const uint GLASS_INV_E_FIRST = GLASS_E_AVG_FIRST + 32 * 32;
static const uint GLASS_INV_E_AVG_FIRST = GLASS_INV_E_FIRST + 32 * 1024;
static const uint GLASS_TABLES_END = GLASS_INV_E_AVG_FIRST + 32 * 32;

// GGX's lobe toward a view at a cosine of `n_dot_v` to the normal, of `roughness`, as a linearly
// transformed cosine, from GGX's tables `tables` (src/ggx_ltc.rs): p, q, r and s of M's inverse,
// [[p, 0, q], [0, 1, 0], [r, 0, s]] in the normal's frame, the view toward +X.
float4 ggx_ltc(float* tables, float n_dot_v, float roughness) {
    float4* lobes = (float4*)(tables + LTC_FIRST);
    float down = sqrt(saturate(1.0 - n_dot_v)) * 31.0;
    uint row = min(uint(down), 31);
    uint next_row = min(row + 1, 31);
    float across = saturate(roughness) * 31.0;
    uint column = min(uint(across), 31);
    uint next_column = min(column + 1, 31);
    float t = across - float(column);
    float4 low = lerp(loadAligned<4>(lobes + row * 32 + column),
                      loadAligned<4>(lobes + row * 32 + next_column), t);
    float4 high = lerp(loadAligned<4>(lobes + next_row * 32 + column),
                       loadAligned<4>(lobes + next_row * 32 + next_column), t);
    return lerp(low, high, down - float(row));
}

// The plane of unit normal `plane`, in the frame of `ltc`'s lobe, as its clamped cosine sees it:
// M's transpose turns it. M is [[s, 0, -q], [0, p s - q r, 0], [-r, 0, p]] over p s - q r, which
// is more than 0.
float3 ltc_plane(float4 ltc, float3 plane) {
    float det = ltc.x * ltc.w - ltc.y * ltc.z;
    return normalize(float3(ltc.w * plane.x - ltc.z * plane.z, det * plane.y,
                            ltc.x * plane.z - ltc.y * plane.x));
}

// atan2(y, x) for a `y` of 0 or more, 0 to π, within 4e-6 and quicker: `split_sum_light` takes 12 a
// pixel. The arctangent up to 1 is an odd polynomial's, its greatest relative error the least.
float angle_above(float y, float x) {
    float over = abs(x);
    float slope = min(over, y) / max(over, y);
    float s = slope * slope;
    float angle = (((((-0.01348042 * s + 0.0574772) * s - 0.121239) * s + 0.1956359) * s
                    - 0.3329946) * s + 0.9999956) * slope;
    angle = y > over ? 0.5 * PI - angle : angle;
    return x < 0.0 ? PI - angle : angle;
}

// The angle between the ways unit `q` and `r` lean along the circle of unit `p`: their parts
// square to `p`. 0, not undefined, where one of them is `p`. The parts are found before their
// products: where `q` and `r` are within a thousandth of a radian of `p`, as `NUDGE` leaves a
// floor's planes at roughness 1, q.r less (p.q)(p.r) lost 2.4% of a metal floor's sky light to
// float's rounding.
float lean_between(float3 p, float3 q, float3 r) {
    float3 q_part = q - dot(p, q) * p;
    float3 r_part = r - dot(p, r) * p;
    return angle_above(abs(dot(p, cross(q_part, r_part))), dot(q_part, r_part) + 1e-30);
}

// The arc of the circle of unit `p` that the half-spaces of unit `q`, `r` and `s` leave: π less
// half the loop through the ways they lean along it, or none past a half turn.
float arc_left(float3 p, float3 q, float3 r, float3 s) {
    float loop = lean_between(p, q, r) + lean_between(p, r, s) + lean_between(p, s, q);
    return max(PI - 0.5 * loop, 0.0);
}

// The clamped cosine about +Z's share above the planes of unit normals +Z, `p1` and `p2`, no two
// of them one: half the sum over the region's edges of each one's length times its plane's Z,
// over π (Lambert's formula). The region is a triangle, whose edge on each plane's circle is π
// less the angle between the other two's ways along it. src/ggx_ltc/tests.rs holds it to the
// integral.
float cosine_share(float3 p1, float3 p2) {
    float3 z = float3(0.0, 0.0, 1.0);
    float sum = PI - lean_between(z, p1, p2) + (PI - lean_between(p1, z, p2)) * p1.z
        + (PI - lean_between(p2, z, p1)) * p2.z;
    return max(sum / (2.0 * PI), 0.0);
}

// The clamped cosine about +Z's share above the planes of unit normals +Z, `p1`, `p2` and `p3`, no
// two of them one, as the share above three: each plane's edge is the arc of its circle the
// others leave (`arc_left`).
float cosine_share(float3 p1, float3 p2, float3 p3) {
    float3 z = float3(0.0, 0.0, 1.0);
    float sum = arc_left(z, p1, p2, p3) + arc_left(p1, z, p2, p3) * p1.z
        + arc_left(p2, z, p1, p3) * p2.z + arc_left(p3, z, p1, p2) * p3.z;
    return max(sum / (2.0 * PI), 0.0);
}

// How far `split_sum_light` turns the planes that could be one with others: the lobe's horizon,
// one with +Z where the view is head-on, and the world's horizon, one with the interpolated
// normal's on a level floor or ceiling. A thousandth of a radian moves a share by less than its
// cosine's fit errs (src/ggx_ltc/tests.rs).
static const float NUDGE = 1e-3;

// Where `split_sum_light` looks the sky up: the mirror way up to a roughness of `AXIS_FROM`, the
// axis of GGX's lobe as a cosine (`ggx_ltc`) from `AXIS_TO`, smoothly between. A wide lobe leans
// off the mirror way, toward the normal where a glancing view's would reach below the horizon, and
// its axis holds that lean. Near grazing, the table's axis is up to a fifth of a degree off, as
// much as a narrow lobe is wide.
static const float AXIS_FROM = 0.05;
static const float AXIS_TO = 0.25;

// How far below the world's horizon `split_sum_light` looks the ground up, as the sine of the
// angle, per unit of alpha. The cube's lobe at a level reaches about 2 alpha from its way. In a
// model of walls, floors and ceilings under eight skies, at 4 alpha the lookup took enough sky that
// a surface of roughness 0.1 under the sky tests' sky reflected up to 28% too much. At 12, it took
// ground far below a hazy horizon's glow, up to 18% too little. At 8: 9% and 10%.
static const float GROUND_REACH = 8.0;

// The share above the world's horizon of the head-on lobe `head_on` about a way whose Y is `up`:
// the lobe of the cube's levels, which prefilter GGX seen head-on.
float upper_share(float4 head_on, float up) {
    return 0.5 + 0.5 * ltc_plane(head_on, float3(sqrt(saturate(1.0 - up * up)), 0.0, up)).z;
}

// The sky's light over `surface`'s GGX lobe toward its view, by the split sum, looked up at the
// cube's `level`. The cube's lobe about a way is GGX seen head-on, which reaches below the horizon
// as far as above it. A glancing view's lobe is cut at the surface's horizon and stretched along
// it. So the lookup is weighed by how much of the view's lobe takes the sky above the world's
// horizon and the ground below it. Where `solid` and normal-mapped, the lobe takes nothing from
// below the interpolated normal's horizon either, as paths traced take nothing (trace.slang's
// header).
// - The lobe is GGX's as a cosine (`ggx_ltc`). Its shares above the planes that its horizon, the
//   world's horizon and the interpolated normal's horizon become are Lambert's formula's
//   (`ltc_plane`, `cosine_share`), two of them turned apart by `NUDGE`, so that no two are one.
// - The lookup's light is split into the sky's and the ground's. The ground's is looked up below
//   the horizon in the lookup's heading (`GROUND_REACH`). The sky's is the lookup, lifted to the
//   horizon if below, less the ground its lobe takes, by the head-on lobe's share (`upper_share`).
// - The lookup is scaled by the view's lobe's light over its own lobe's, each the sky's and the
//   ground's by their shares. So it keeps what it sees, and under a sky even above the horizon and
//   even below, it's the paths' light, but for the cosine's fit. It's at most the lookup plus the
//   view's lobe's light, where the lookup sees light the two don't explain.
float3 split_sum_light(Frame* frame, float* tables, Surface surface, bool solid, float level) {
    TextureCube cube = cubes[frame.specular];
    SamplerState clamp_ = samplers[LINEAR_CLAMP];
    float3 n = surface.normal;
    // The lobe's frame, the view toward +X.
    float3 across = surface.view - n * dot(surface.view, n);
    float3 t;
    float3 b;
    if (dot(across, across) > 1e-8) {
        t = normalize(across);
        b = cross(n, t);
    } else {
        basis(n, t, b);
    }
    float roughness = surface.roughness;
    float4 ltc = ggx_ltc(tables, surface.n_dot_v, roughness);
    // The cosine's axis is M's Z, (-q, 0, p) in the lobe's frame.
    float3 axis = normalize(ltc.x * n - ltc.y * t);
    float3 mirror = reflect(-surface.view, n);
    float3 way = normalize(lerp(mirror, axis, smoothstep(AXIS_FROM, AXIS_TO, roughness)));
    float3 seen = cube.SampleLevel(clamp_, sky_way(frame.sky_turn, way), level).rgb;
    float3 horizon = normalize(ltc_plane(ltc, float3(0.0, 0.0, 1.0)) + float3(NUDGE, 0.0, 0.0));
    float3 sky = normalize(ltc_plane(ltc, float3(t.y, b.y, n.y)) + float3(0.0, NUDGE, 1.3 * NUDGE));
    float whole = 0.5 + 0.5 * horizon.z;
    float above = whole;
    float sky_above = cosine_share(horizon, sky);
    float3 bent = surface.vertex_normal;
    if (solid && dot(n, bent) <= 1.0 - 1e-6) {
        float3 shown = ltc_plane(ltc, float3(dot(bent, t), dot(bent, b), dot(bent, n)));
        above = cosine_share(horizon, shown);
        sky_above = cosine_share(horizon, shown, sky);
    }
    float4 head_on = ggx_ltc(tables, 1.0, roughness);
    float looked_up = upper_share(head_on, way.y);
    float2 heading = way.xz;
    heading = dot(heading, heading) > 1e-8 ? normalize(heading) : float2(1.0, 0.0);
    float down = min(GROUND_REACH * roughness * roughness, 1.0);
    float2 outward = heading * sqrt(1.0 - down * down);
    float3 ground =
        cube.SampleLevel(clamp_, sky_way(frame.sky_turn, float3(outward.x, -down, outward.y)),
                         level)
            .rgb;
    float3 sky_seen = seen;
    float sky_up = looked_up;
    if (way.y < 0.0) {
        sky_seen =
            cube.SampleLevel(clamp_, sky_way(frame.sky_turn, float3(heading.x, 0.0, heading.y)),
                             level)
                .rgb;
        sky_up = upper_share(head_on, 0.0);
    }
    float3 sky_light = max((sky_seen - ground * (1.0 - sky_up)) / max(sky_up, 1e-3), 0.0);
    float3 kept = (sky_above * sky_light + (above - sky_above) * ground) / max(whole, 1e-6);
    float3 looked = looked_up * sky_light + (1.0 - looked_up) * ground;
    float3 scaled = min(seen * kept / max(looked, 1e-12), seen + kept);
    return select(looked > 0.0, scaled, seen);
}

// How much of the light that reaches `surface` from all around it diffuses: 1 less its coat's
// albedo, or for a specular-glossiness material 1 less its mean Fresnel.
float3 diffuse_kept(Surface surface) {
    if (surface.glossy) {
        // 1 less the mean Fresnel, F0 + (1 - F0)(1 - v.h)^5, over the ways in.
        float3 f0 = surface.metal;
        return 1.0 - f0 - (1.0 - f0) * diffuse_fresnel(surface.n_dot_v);
    }
    return float3(1.0 - surface.coat);
}

// How much of incoming specular light `surface` reflects toward its view: the metal's GGX (from
// `Frame::brdf`, or the always-present `ggx_albedo` table without a sky), the dielectric coat's
// albedo, and the glass's lobe of Fresnel 1, scaled by `Surface::specular_weight`.
float3 specular_reflectance(Frame* frame, float* tables, Surface surface, float dielectric) {
    float n_dot_v = surface.n_dot_v;
    float roughness = surface.roughness;
    if (frame.brdf != 0) {
        float2 table = textures[frame.brdf]
            .SampleLevel(samplers[LINEAR_CLAMP], float2(n_dot_v, roughness), 0.0).rg;
        return ((surface.metal * table.x + table.y) * surface.metal_weight
            + dielectric * surface.coat + surface.glass * (table.x + table.y))
            * surface.specular_weight;
    }
    float e = ggx_albedo(n_dot_v, roughness, tables);
    return (schlick(surface.metal, 1.0, n_dot_v) * e * surface.metal_weight
        + dielectric * surface.coat + surface.glass * e)
        * surface.specular_weight;
}

// How much of the light round it reaches a surface of diffuse color `color` that ambient occlusion
// lets `occlusion` of through, with what the surfaces that hide the rest give back: Jimenez et al.'s
// fit ("Practical Real-Time Strategies for Accurate Indirect Occlusion", 2016), for neighbors of
// its color. So a white room's corners stay bright.
float3 near_light(float occlusion, float3 color) {
    float3 a = 2.0404 * color - 0.3324;
    float3 b = -4.7951 * color + 0.6417;
    float3 c = 2.7552 * color + 0.6903;
    return max(float3(occlusion), ((occlusion * a + b) * occlusion + c) * occlusion);
}

// How much of the probes' light a surface of diffuse color `color` takes, where the view's occlusion and its
// material's map let `occlusion` through, the less of the two, and the map alone `mat_occlusion`. The view's
// already counts the light of what hides the rest (ao.slang), but a map knows none.
float3 probes_share(float occlusion, float mat_occlusion, float3 color) {
    return near_light(mat_occlusion, color)
        * (mat_occlusion > 0.0 ? occlusion / mat_occlusion : 1.0);
}

// The roughness from which a surface reflects some of the light gathered over its hemisphere, and
// from which all of what it reflects is that.
static const float GATHERED_FROM = 0.35;
static const float GATHERED_WHOLE = 0.6;

// The indirect light (sky and bounce probes) that `surface` diffuses, as luminance before the
// exposure, and reflects, in `specular_light`, plus the geometry-only bounce component in
// `bounce_only`: `dielectric` of it its dielectric's coat and base, 1 less how metallic it is,
// less its glass's share, as `brdf` mixes them. Specular takes `specular_occlusion` and 1 less
// `taken`, the reflection's share. `reflectance`: how much of a reflection's light it reflects, by
// `Surface::specular_weight`. Under TAA, with `taps`, the specular's light is `sky_lobe`'s, turned
// by `pixel`, in place of the split sum's (`split_sum_light`, from GGX's tables `tables`). Where
// `solid`, as `lit` says, neither takes light from below the interpolated normal's horizon: the
// diffuse by `hidden_sky`, the specular by `sky_tap` and `split_sum_light`. `all_round`: the bounce
// light the diffuse takes from round the normal, and in alpha its share of the sky.
// - A metallic-roughness material's dielectric reflects its coat's albedo toward the view, A(v),
//   which Multiscatter GGX's scattering more than once already scales. Its base takes the sky's
//   irradiance times 1 less A(v), as the coat's base takes a uniform sky. Under any other sky it
//   counts light from near its normal, which the coat lets more of through, as from any way.
// - A specular-glossiness material's diffuse loses to Fresnel what glTF's BRDF does
//   (`diffuse_fresnel`), as its lights take it: 1 less the reflectance, as Fdez-Agüera has it, is a
//   third darker at grazing views.
// - The taps' grain scales with how much of the sky's light the point shows by reflection. So it
//   takes all of `sky_lobe`'s taps only where that's `SKY_TAPS_ALL` or more, half elsewhere, and none
//   where it's next to nothing (`takes_sky_taps`). No tap decides, so both counts' mean is the same.
// - When `frame.probes.irradiance != 0`, probes supply geometry-only bounce and how much of the sky
//   shows (`bounce_diffuse_along`): diffuse multiplies sky irradiance by `sky_vis_N` and adds
//   `geom_diff`; specular multiplies the sky by its own lobe's share, `sky_vis_R` (combined with
//   `specular_occlusion` by `min` so one occluder doesn't darken twice), and adds `geom_spec`,
//   which fills what's left of the lobe. When inactive, the sky's light takes no probes.
float3 sky_light(Frame* frame, float* tables, Surface surface, float dielectric, float occlusion,
                 float mat_occlusion, float taken, float verified_sky, uint2 pixel, bool taps,
                 bool solid, out float3 reflectance, out float3 specular_light,
                 out float3 bounce_only, out float4 all_round) {
    all_round = float4(0.0, 0.0, 0.0, 1.0);
    SamplerState clamp_ = samplers[LINEAR_CLAMP];
    float3 normal = surface.normal;
    float n_dot_v = surface.n_dot_v;
    float roughness = surface.roughness;
    float3 kept = diffuse_kept(surface);
    float spec_occ = specular_occlusion(n_dot_v, occlusion, roughness);
    float sky_unoccluded = verified_sky * (1.0 - smoothstep(0.10, 0.45, roughness));
    float mat_spec_occ = specular_occlusion(n_dot_v, mat_occlusion, roughness);
    float sky_spec_occ = lerp(spec_occ, mat_spec_occ, sky_unoccluded);
    float ssr_left = saturate(1.0 - taken);
    reflectance = specular_reflectance(frame, tables, surface, dielectric);
    if (frame.probes.irradiance == 0) {
        bounce_only = float3(0.0);
        float shown = sky_spec_occ * ssr_left;
        float3 irradiance =
            cubes[frame.irradiance].SampleLevel(clamp_, sky_way(frame.sky_turn, normal), 0.0).rgb;
        if (solid) {
            irradiance = max(irradiance - hidden_sky(frame, normal, surface.vertex_normal), 0.0);
        }
        float3 diffuse = irradiance * surface.diffuse_color * occlusion;
        float3 prefiltered = float3(0.0);
        if (shown > 0.0) {
            if (!taps || !takes_sky_taps(frame, pixel, luminance(reflectance) * shown)
                || !sky_lobe(frame, tables, surface, pixel,
                             luminance(reflectance) * shown >= SKY_TAPS_ALL, solid, prefiltered)) {
                float level = roughness * float(frame.specular_levels - 1);
                prefiltered = split_sum_light(frame, tables, surface, solid, level);
            }
        }
        specular_light = prefiltered * shown * reflectance * frame.sky_luminance;
        return diffuse * kept * frame.sky_luminance;
    }

    float3 R = reflect(-surface.view, normal);
    Ways ways;
    ways.world = surface.world;
    ways.vertex_normal = surface.vertex_normal;
    ways.normal = normal;
    ways.view = surface.view;
    // What's opaque takes the light gathered over its hemisphere (near_light.slang), which found
    // what's near and what's far. So the material's occlusion map, which stands for what's near,
    // darkens none of it. A lobe as wide as the hemisphere reflects that light too, and a narrower
    // one the probes'.
    bool gathered = taps && solid && (frame.probes.flags & PROBE_FLAG_NEAR) != 0u;
    float3 gathered_diffuse = float3(0.0);
    float3 gathered_specular = float3(0.0);
    float wide = smoothstep(GATHERED_FROM, GATHERED_WHOLE, roughness);
    if (gathered) {
#if defined(LAYERED)
        // A sheen's lobe takes the probes' light, not the gather's.
        if (surface.layers.sheen.strongest > 0.0) {
            all_round = bounce_at(frame, ways);
        }
#endif
        float4 found = textures[frame.ambient_occlusion].Load(int3(int2(pixel), 0));
        float3 light = found.rgb / max(frame.exposure, 1.0e-30);
        gathered_diffuse = light * surface.diffuse_color * kept;
        gathered_specular = light * from_gathered_alpha(found.a).x * ssr_left * reflectance;
        if (ssr_left <= 0.0 || wide >= 1.0) {
            specular_light = gathered_specular;
            bounce_only = gathered_diffuse + gathered_specular;
            return gathered_diffuse;
        }
    }
    float4 diff_probe = float4(0.0);
    float4 spec_probe;
    if (gathered) {
        ways.normal = R;
        spec_probe = bounce_along(frame, ways, roughness);
    } else {
        bounce_diffuse_along(frame, ways, R, roughness, diff_probe, spec_probe);
        all_round = diff_probe;
    }
    float3 geom_diff = diff_probe.rgb;
    float sky_vis_N = diff_probe.a;
    float3 geom_spec = spec_probe.rgb;
    float sky_vis_R = spec_probe.a;

    float3 sky_diff = float3(0.0);
    float3 sky_spec = float3(0.0);
    if (frame.specular_levels > 0) {
        float3 cube_irr =
            cubes[frame.irradiance].SampleLevel(clamp_, sky_way(frame.sky_turn, normal), 0.0).rgb;
        if (solid) {
            cube_irr = max(cube_irr - hidden_sky(frame, normal, surface.vertex_normal), 0.0);
        }
        sky_diff = cube_irr * sky_vis_N * frame.sky_luminance;

        // Found before `sky_lobe`, so that where none of the sky shows no tap reads it. What a ray
        // found open takes none of what the probes say hides it.
        geom_spec *= 1.0 - sky_unoccluded;
        float sky_vis_occ = min(lerp(sky_vis_R, 1.0, sky_unoccluded), sky_spec_occ);
        float sky_shown = sky_vis_occ * ssr_left;
        if (sky_shown > 0.0) {
            float3 prefiltered;
            float sky_weight = luminance(reflectance) * sky_shown;
            if (!taps || !takes_sky_taps(frame, pixel, sky_weight)
                || !sky_lobe(frame, tables, surface, pixel, sky_weight >= SKY_TAPS_ALL, solid,
                             prefiltered)) {
                float level = roughness * float(frame.specular_levels - 1);
                prefiltered = split_sum_light(frame, tables, surface, solid, level);
            }
            sky_spec = prefiltered * frame.sky_luminance * sky_vis_occ;
        }
    }

    // Local geometry bounce already reflects nearby occluders; floor its AO at diffuse `occlusion`
    // so grazing smooth surfaces do not develop a black mirror halo.
    float geom_spec_occ = max(occlusion, spec_occ);
    float3 near = probes_share(occlusion, mat_occlusion, surface.diffuse_color);
    // The view's occlusion is one number, of what's let through and of what near things give back for the
    // rest. They give back none of the sky's color, so the less is let through, the less of it shows.
    float through = mat_occlusion > 0.0 ? occlusion / mat_occlusion : 1.0;
    float3 all_round_it = sky_diff * through + geom_diff;
    near *= luminance(sky_diff + geom_diff) / max(luminance(all_round_it), 1.0e-30);
    float3 diffuse_indirect = all_round_it * surface.diffuse_color * near * kept;
    specular_light = (sky_spec + geom_spec * geom_spec_occ) * ssr_left * reflectance;
    if (gathered) {
        specular_light = lerp(specular_light, gathered_specular, wide);
        bounce_only = gathered_diffuse + specular_light;
        return gathered_diffuse;
    }
    bounce_only = geom_diff * surface.diffuse_color * near * kept
        + geom_spec * (geom_spec_occ * ssr_left) * reflectance;
    return diffuse_indirect;
}

// How much of the frame's shadow-casting light reaches `surface`, by `shadowed`; 1 without one, or
// where it lights the back of a surface that lets none through. Found once, before the lights'
// loops, so its filter's unrolled cascades are inlined once, not in each loop. `to_light` is the unit
// way to the light, and `known` is `shadowed`'s, 1 where no light needs it.
float3 shadow_of<let READS : uint, let COUNT : uint>(Frame* frame, Light* lights, Surface surface,
                                                    float2 noise, out float3 to_light,
                                                    out float known) {
    to_light = float3(0.0);
    known = 1.0;
    uint shadowing = frame.shadows.light;
    if (shadowing >= frame.light_count) {
        return float3(1.0);
    }
    arriving(lights, shadowing, surface.world, to_light);
    float size = lights[shadowing].size;
    float3 side = surface.vertex_normal;
#if defined(TRANSLUCENT)
    bool behind = comes_behind(surface, to_light);
    side = behind ? -side : side;
#else
    bool behind = false;
#endif
    if (!behind && dot(surface.normal, to_light) <= -size) {
        return float3(1.0);
    }
    // Reflections read fewer maps, and leave the joints as they are.
    float3 facet = side;
    if (COUNT == MAPS) {
        facet = dot(surface.facet, side) < 0.0 ? -surface.facet : surface.facet;
    }
    return shadowed<READS, COUNT, COUNT == MAPS>(frame, surface.world, side, facet, to_light, size,
                                                 noise, known);
}

float3 shadow_of(Frame* frame, Light* lights, Surface surface, float2 noise) {
    float3 to_light;
    float known;
    return shadow_of<PENUMBRA_READS, MAPS>(frame, lights, surface, noise, to_light, known);
}

// The ambient light's share reaching `pixel`: the less of the view's ambient occlusion and the
// material's `occlusion`, as Filament takes them; their product would darken twice where both see
// one occluder.
float ambient(Frame* frame, uint2 pixel, float occlusion) {
    if (frame.ambient_occlusion == 0) {
        return occlusion;
    }
    float4 found = textures[frame.ambient_occlusion].Load(int3(int2(pixel), 0));
    return min(occlusion, (frame.probes.flags & PROBE_FLAG_NEAR) != 0u
                              ? from_gathered_alpha(found.a).y : found.r);
}

// `material`'s roughness where its metallic-roughness map holds `surface`.
float roughness_of(Material material, float4 surface) {
    if ((material.flags & SPECULAR_GLOSSINESS) != 0) {
        return clamp(1.0 - material.glossiness * surface.a, LEAST_ROUGHNESS, 1.0);
    }
    return clamp(material.roughness * surface.g, LEAST_ROUGHNESS, 1.0);
}

// `material`'s roughness where its metallic-roughness map holds `surface`, as its glass takes it:
// `roughness_of` unfloored, as Cycles takes it.
float glass_roughness(Material material, float4 surface) {
    if ((material.flags & SPECULAR_GLOSSINESS) != 0) {
        return saturate(1.0 - material.glossiness * surface.a);
    }
    return saturate(material.roughness * surface.g);
}

// GGX's alpha for a thin wall's transmission, which crosses two faces, of alpha `alpha` and IOR
// `ior`: Kulla and Conty's roughening ("Revisiting Physically Based Shading at Imageworks", 2017,
// slide 40), as Cycles' `bsdf_thin_glass_transmission_alpha` maps it on alpha, the slides' 3.7 its
// 3.4.
float through_alpha(float alpha, float ior) {
    return saturate(alpha * 3.4 * (ior - 1.0) * (ior - 0.5) * (ior - 0.5) / (ior * ior * ior));
}

// How much `material` reflects head-on where its metallic-roughness map holds `surface`, as the
// reflections' trace takes it: the most of `specular_color`'s channels, but a metal's as
// `METAL_REFLECTANCE`, whose Fresnel hardly changes over a lobe.
static const float METAL_REFLECTANCE = 0.75;
float head_on_reflectance(Material material, float4 surface) {
    if ((material.flags & SPECULAR_GLOSSINESS) != 0) {
        float3 specular = material.specular * surface.rgb;
        return max(specular.r, max(specular.g, specular.b));
    }
    float root = (material.ior - 1.0) / (material.ior + 1.0);
    float3 color = material.specular;
    float dielectric =
        root * root * material.specular_factor * max(color.r, max(color.g, color.b));
    return lerp(dielectric, METAL_REFLECTANCE, saturate(material.metallic * surface.b));
}

// Whether `material` reflects nothing at any angle where its metallic-roughness map holds
// `surface`: a dielectric whose specular is off.
bool matte(Material material, float4 surface) {
    return material.specular_factor <= 0.0 && material.metallic * surface.b <= 0.0;
}

// `roughness` with `spread`, a normal map's own under the texels sampled (`mapped_spread`), added to
// the lobe's alpha squared.
float widened(float roughness, float spread) {
    float alpha = roughness * roughness;
    return sqrt(sqrt(saturate(alpha * alpha + spread)));
}

// The alpha beside the normal of `material`, where its metallic-roughness map holds `surface`, for
// the reflections' trace: `UNREFLECTING`, or `lobe_alpha` of its roughness and head-on reflectance
// where it may show one. The roughness is widened by its normal map's `spread` (`mapped_spread`), as
// its highlights' is. `most` is `Reflected::max_roughness`. The interpolated normal's change only
// widens the roughness tested here, so `reflection` shows nothing of what's marked.
float normal_alpha(Material material, float4 surface, float spread, float most) {
    float roughness = widened(roughness_of(material, surface), spread);
    if (roughness >= most || matte(material, surface) || (material.flags & UNLIT) != 0) {
        return UNREFLECTING;
    }
    return lobe_alpha(roughness, head_on_reflectance(material, surface));
}

// Geometric specular antialiasing's screen-space variance of the pixel's filter, and the most it
// adds to GGX's alpha squared, against its derivatives' error: Filament's defaults
// (`specularAntiAliasingVariance` and `specularAntiAliasingThreshold`).
static const float SPECULAR_VARIANCE = 0.15;
static const float SPECULAR_THRESHOLD = 0.2;

// `roughness` widened for a normal that turns by `across` and `down` a pixel across and down, the
// interpolated normal's change: the pixel's spread of normals added to the lobe's alpha squared
// (Tokuyoshi and Kaplanyan, "Improved Geometric Specular Antialiasing", 2019, as Filament's
// `normalFiltering` has it). A normal map's own spread is counted before (`widened`).
float filtered_roughness(float roughness, float3 across, float3 down) {
    float spread = min(2.0 * SPECULAR_VARIANCE * (dot(across, across) + dot(down, down)),
                       SPECULAR_THRESHOLD);
    float alpha = roughness * roughness;
    return sqrt(sqrt(saturate(alpha * alpha + spread)));
}

// The share of `Reflected::roughness`, below it, over which the view's reflections fade into the
// sky's specular light.
static const float ROUGHNESS_FADE = 0.25;
// And where resolve.slang averaged their lobes, which are right up to there: enough that a map's
// roughness crossing it shows no edge.
static const float LOBE_FADE = 0.1;
// The reflections' levels: `LEVELS` in src/reflections.rs.
static const uint REFLECTED_LEVELS = 7;
// A reflection's blur in pixels, as a standard deviation, per pixel its lobe's tangent spreads and
// per unit of GGX's alpha: a Gaussian's as wide at half its height as GGX's narrow lobe about the
// mirror way, whose half width there is 2 alpha sqrt(sqrt(2) - 1).
static const float BLUR_PER_ALPHA = 1.093;

// What a level of the reflections holds round a pixel: sums of light times its trust, of trust, of
// the share covered, of spread times trust, and of RT-verified sky escape weighted by coverage.
struct Around {
    float3 light;
    float trust;
    float covered;
    float spread;
    float verified;
};

// Level `level` of the reflections (`colors`) and their surfaces round `pixel`, read smoothly: a
// quadratic B-spline over the 3 by 3 texels nearest it, each weighed by how alike the normal it
// holds is to `normal` (eighth power of cosine, low enough that a ball's own reflection blurs over
// its curve) and by how close its plane-pyramid position lies to `pixel`'s tangent plane (so
// parallel surfaces at different heights don't bleed across each other). Weighed texel by texel,
// it stays continuous as the texels it reads change, however the weights differ.
Around around(Texture2D colors, Texture2D surfaces, Texture2D planes, uint2 pixel, uint level,
              float3 normal, float3 own_pos, float own_z, float pixel_world, float2 view_mul,
              float2 view_add) {
    uint width;
    uint height;
    colors.GetDimensions(width, height);
    int2 size = int2(uint2(width, height) >> level);
    float step = exp2(float(level));
    // The pixel's middle in the level's texels, from the first texel's middle, and how far it is
    // from the nearest texel's.
    float2 at = (float2(pixel) + 0.5) / step - 0.5;
    float2 nearest = floor(at + 0.5);
    float2 t = at - nearest;
    float2 weights[3] = { 0.5 * (0.5 - t) * (0.5 - t), 0.75 - t * t, 0.5 * (0.5 + t) * (0.5 + t) };
    float plane_sigma = max(0.02 * own_z, 0.5 * step * pixel_world);
    Around sum = { float3(0.0), 0.0, 0.0, 0.0, 0.0 };
    for (int y = 0; y < 3; y++) {
        for (int x = 0; x < 3; x++) {
            int2 texel = int2(nearest) + int2(x - 1, y - 1);
            if (any(texel < 0) || any(texel >= size)) {
                continue;
            }
            float2 plane = planes.Load(int3(texel, int(level))).xy;
            if (!(plane.x > 1.0e-5) || !(plane.y > 0.0)) {
                continue;
            }
            float4 color = colors.Load(int3(texel, int(level)));
            float4 surface = surfaces.Load(int3(texel, int(level)));
            float norm_len = length(surface.xyz);
            float alike = norm_len > 0.0 ? saturate(dot(surface.xyz, normal) / norm_len) : 0.0;
            float nb_z = plane.x / plane.y;
            float3 nb_pos =
                float3((((float2(texel) + 0.5) * step) * view_mul + view_add) * nb_z, nb_z);
            float plane_dist = abs(dot(normal, nb_pos - own_pos));
            float r = min(plane_dist / plane_sigma, 20.0);
            float plane_weight = exp(-0.5 * r * r);
            // Explicit coverage from the plane pyramid, floored by `color.a` so `trust / covered`
            // stays within 1.
            float covered = max(plane.x, color.a);
            alike *= alike;
            alike *= alike;
            float weight = weights[x].x * weights[y].y * alike * alike * plane_weight;
            sum.light += weight * color.rgb;
            sum.trust += weight * color.a;
            sum.covered += weight * covered;
            sum.spread += weight * surface.w;
            // Subtract `1.002 * plane.x` (above half-float unit-normal rounding error) so non-RT
            // pixels decode to exact 0 while RT-verified sky (`norm_len == 2 * plane.x`) stays 1.
            sum.verified += weight * max(norm_len - plane.x * 1.002, 0.0) / 0.998;
        }
    }
    return sum;
}

// `around`'s light times its trust, and its trust, per pixel covered; `own` where too little alike
// is round it.
float4 mean_of(Around around, float4 own) {
    return around.covered > 1.0e-4 ? float4(around.light, around.trust) / around.covered : own;
}

// `around`'s RT-verified sky fraction per pixel covered; `own_verified` where too little alike is
// round it.
float mean_verified_of(Around around, float own_verified) {
    return around.covered > 1.0e-4 ? saturate(around.verified / max(around.covered, 1.0e-6))
                                   : own_verified;
}

// The variance, in pixels squared, of a point's blur at level `level` past the first: of the
// binomial means down to it, a quarter of 4^level less 1, and of the quadratic B-spline over its
// texels, a quarter of 4^level.
float level_variance(uint level) {
    float texels = exp2(2.0 * float(level));
    return 0.25 * (texels - 1.0) + 0.25 * texels;
}

// The level of the surfaces `curve` reads: texels of 4 pixels, whose mean normals smooth out a
// normal map's finer bumps but follow a ball a few dozen pixels across.
static const uint CURVE_LEVEL = 2;

// How fast the surface at `pixel`, of normal `normal`, turns, in radians a pixel across and down:
// from its mean normals a texel of `CURVE_LEVEL` to either side, `normal` where none is.
float2 curve(Texture2D surfaces, uint2 pixel, float3 normal) {
    uint width;
    uint height;
    surfaces.GetDimensions(width, height);
    float2 texel = 1.0 / float2(width, height);
    float2 uv = (float2(pixel) + 0.5) * texel;
    float span = exp2(float(CURVE_LEVEL));
    SamplerState clamp_ = samplers[LINEAR_CLAMP];
    static const float2 WAYS[4] = { float2(-1.0, 0.0), float2(1.0, 0.0), float2(0.0, -1.0),
                                    float2(0.0, 1.0) };
    float3 sides[4];
    // Unrolled, so `sides` indexes by constants: stored by a counter, it went to memory on an M3.
    [ForceUnroll]
    for (uint i = 0; i < 4; i++) {
        float2 side = uv + WAYS[i] * span * texel;
        float3 mean = surfaces.SampleLevel(clamp_, side, float(CURVE_LEVEL)).xyz;
        float3 side_n = dot(mean, mean) > 1.0e-8 ? normalize(mean) : normal;
        sides[i] = dot(side_n, normal) >= 0.7 ? side_n : normal;
    }
    // Chords, as near the angles as a pixel's turn needs.
    return float2(length(sides[1] - sides[0]), length(sides[3] - sides[2])) / (2.0 * span);
}

// The view's reflection at `pixel` (reflections.slang): RGB the light its lobe's rays found,
// exposed, as resolve.slang averaged them, or its mirror ray's blurred by the lobe; alpha the share
// of the sky's specular light it replaces, fading out toward `Reflected::roughness`; 0 for none.
// Where `Frame::view_mode` asks, the first level as it is.
//
// Without `ReflectionPlanes::planes`, resolve.slang averaged the lobe's rays. The blur of a
// mirror's ray has the variance of a Gaussian as wide as GGX's lobe at the ray's hit or, where it
// found nothing, at those round it that did: the pixel's own reflection and the levels, mixed to
// that variance. On a curve the lobe spans fewer pixels: a ball's reflection stays on its side
// facing what it shows, read from levels fine enough not to swim as the view turns. It takes in
// only surfaces facing as the pixel's does, and its share is their mean trust.
float4 reflection(Frame* frame, uint2 pixel, float roughness, out float verified_sky) {
    verified_sky = 0.0;
    Reflected reflected = frame.reflections;
    if (reflected.colors == 0) {
        return float4(0.0);
    }
    bool lobes = frame.reflection_planes.planes == 0;
    // Shown as traced, whatever the roughness: the first level, light times trust, unblurred, or
    // each ray's outcome.
    if (frame.view_mode > VIEW_MODE_BOUNCE_LIGHT) {
        uint rays = lobes ? reflected.surfaces : reflected.colors;
        float4 traced = textures[rays].Load(int3(int2(pixel), 0));
        if (!lobes && frame.view_mode == VIEW_MODE_TRACED_REFLECTION && traced.a > 0.0) {
            traced.rgb = reflection_expanded(traced.rgb / traced.a) * traced.a;
        }
        return traced;
    }
    float most = reflected.max_roughness;
    float fade = saturate((most - roughness) / (most * (lobes ? LOBE_FADE : ROUGHNESS_FADE)));
    if (!(fade > 0.0)) {
        return float4(0.0);
    }
    // Averaged over the lobe already, by resolve.slang.
    if (lobes) {
        float4 mean = textures[reflected.colors].Load(int3(int2(pixel), 0));
        return mean.a > 0.0 ? float4(mean.rgb / mean.a, saturate(mean.a) * fade) : float4(0.0);
    }
    Texture2D colors = textures[reflected.colors];
    Texture2D surfaces = textures[reflected.surfaces];
    ReflectionPlanes rp = frame.reflection_planes;
    Texture2D planes = textures[rp.planes];
    int3 at = int3(int2(pixel), 0);
    float4 own = colors.Load(at);
    float4 surface = surfaces.Load(at);
    // None where the trace found nothing opaque.
    float own_len2 = dot(surface.xyz, surface.xyz);
    if (!(own_len2 > 0.0)) {
        return float4(0.0);
    }
    float2 own_plane = planes.Load(at).xy;
    if (!(own_plane.x > 0.0) || !(own_plane.y > 0.0)) {
        return float4(0.0);
    }
    float own_len = sqrt(own_len2);
    float own_verified = saturate((own_len - 1.002) / 0.998);
    // Assign before early returns so open mirror floors seeing only sky still lift GTAO/probe AO.
    verified_sky = own_verified * fade;
    float3 normal = surface.xyz / own_len;
    float own_z = own_plane.x / own_plane.y;
    float3 own_pos = float3(((float2(pixel) + 0.5) * rp.view_mul + rp.view_add) * own_z, own_z);
    float pixel_world = own_z * max(abs(rp.view_mul.x), abs(rp.view_mul.y));
    uint width;
    uint height;
    colors.GetDimensions(width, height);
    float2 uv = (float2(pixel) + 0.5) / float2(width, height);
    SamplerState clamp_ = samplers[LINEAR_CLAMP];
    // Read hit spread from `CURVE_LEVEL` (4x4 px) so bumpy normal maps do not jump blur mip
    // levels per pixel and frame; fall back to own pixel, then the coarsest level where needed.
    float local_trust = colors.SampleLevel(clamp_, uv, float(CURVE_LEVEL)).a;
    float spread;
    if (local_trust > 1.0e-4) {
        spread = surfaces.SampleLevel(clamp_, uv, float(CURVE_LEVEL)).w / local_trust;
    } else if (own.a > 0.0) {
        spread = surface.w / own.a;
    } else {
        float last = float(REFLECTED_LEVELS - 1);
        float trust = colors.SampleLevel(clamp_, uv, last).a;
        if (!(trust > 0.0)) {
            return float4(0.0);
        }
        spread = surfaces.SampleLevel(clamp_, uv, last).w / trust;
    }
    // The trace's spread is a flat mirror's. On a curve, each pixel spans more of the lobe's
    // tangent: twice the normal's turn more, as a mirror's rays turn twice as fast. The blur,
    // round, takes the geometric mean of the spreads across and down, as wide as the lobe's
    // footprint's area.
    float2 spreads = spread / (1.0 + 2.0 * spread * curve(surfaces, pixel, normal));
    spread = sqrt(spreads.x * spreads.y);
    float blur = BLUR_PER_ALPHA * roughness * roughness * spread;
    float variance = blur * blur;
    // The coarser of the two blurs mixed; the finer is the level before, or the pixel's own
    // reflection, of no variance, before the second.
    uint upper = 1;
    while (upper < REFLECTED_LEVELS - 1 && level_variance(upper) < variance) {
        upper++;
    }
    float below = upper == 1 ? 0.0 : level_variance(upper - 1);
    float f = saturate((variance - below) / (level_variance(upper) - below));
    float4 mean = float4(0.0);
    float mean_verified = 0.0;
    for (uint i = 0; i < 2; i++) {
        uint level = upper - 1 + i;
        float share = i == 0 ? 1.0 - f : f;
        // Each read only where it adds a visible share.
        if (share > 1.0 / 1024.0) {
            if (level == 0) {
                mean += share * own;
                mean_verified += share * own_verified;
            } else {
                Around nb = around(colors, surfaces, planes, pixel, level, normal, own_pos, own_z,
                                   pixel_world, rp.view_mul, rp.view_add);
                mean += share * mean_of(nb, own);
                mean_verified += share * mean_verified_of(nb, own_verified);
            }
        }
    }
    verified_sky = saturate(mean_verified) * fade;
    if (!(mean.a > 0.0)) {
        return float4(0.0);
    }
    // Blurred compressed, so a hot texel weighs no more than a white one; expanded once, here.
    return float4(reflection_expanded(mean.rgb / mean.a), saturate(mean.a) * fade);
}

// A point in no cluster.
static const uint NO_CLUSTER = 0xFFFFFFFF;

// The index of `world`'s cluster, as `Clusters` numbers them; `NO_CLUSTER` without clusters, or
// where the view doesn't see it. Read through `frame`, as `shadowed` is.
uint cluster(Frame* frame, float3 world) {
    if (frame.clusters.words == 0) {
        return NO_CLUSTER;
    }
    float4 p = float4(world, 1.0);
    float w = dot(frame.clusters.w, p);
    float2 tile = float2(dot(frame.clusters.x, p), dot(frame.clusters.y, p)) / w;
    float depth = dot(frame.clusters.depth, p);
    float slice = (frame.clusters.perspective != 0 ? log2(depth) : depth)
        * frame.clusters.slice_scale + frame.clusters.slice_bias;
    // So that NaN, from a point behind a perspective's eye, is outside too.
    bool inside = w > 0.0 && tile.x >= 0.0 && tile.y >= 0.0
        && tile.x < float(frame.clusters.across) && tile.y < float(frame.clusters.down)
        && slice >= 0.0;
    if (!inside) {
        return NO_CLUSTER;
    }
    uint3 at = uint3(uint2(tile), min(uint(slice), frame.clusters.slices - 1));
    return (at.z * frame.clusters.down + at.y) * frame.clusters.across + at.x;
}

// Unit `normal` bent along `tangent`, interpolated from tangents unit at the corners, by a normal
// map's X and Y, `mapped`, -1 to 1, scaled by `scale`; `facing` is -1 where `normal` was flipped
// toward a view of its back, else 1.
float3 bent_by_map(float3 normal, float4 tangent, float facing, float2 mapped, float scale) {
    // MikkTSpace's frame, as its bakers and Cycles' Normal Map node take it: the tangent as
    // interpolated, shorter than a unit between unlike corners and not square to the normal.
    // Squared up, the map's X and Y would bend a smooth mesh's normal further than it was
    // baked to.
    float3 along = tangent.xyz * facing;
    // Flipped with them, as glTF flips all three; their cross product alone isn't.
    float3 bitangent = cross(normal, along) * tangent.w * facing;
    // Z from the map's X and Y, all a BC5 map holds; then scaled, as glTF scales X and Y.
    float z = sqrt(saturate(1.0 - dot(mapped, mapped)));
    float3 local = float3(mapped * scale, z);
    return normalize(along * local.x + bitangent * local.y + normal * local.z);
}

// Which way a point of `material` faces, as `lit` shades it: its `interpolated` normal, flipped
// toward the view on a back face (a double-sided material's), then bent along `tangent` by its
// normal map's X and Y, `mapped`, -1 to 1, if it has one. `tangent` is interpolated from tangents
// unit at the corners, as `turned` gives them. `vertex_normal`: before the normal map.
float3 shading_normal(Material material, float3 interpolated, float4 tangent, bool front,
                      float2 mapped, out float3 vertex_normal) {
    // A double-sided material's back face faces the other way, its tangent space too.
    float facing = front ? 1.0 : -1.0;
    float3 normal = normalize(interpolated) * facing;
    vertex_normal = normal;
    if ((material.flags & NORMAL_MAPPED) != 0) {
        normal = bent_by_map(normal, tangent, facing, mapped, material.normal_scale);
    }
    return normal;
}

// The unit geometric normal of a face from its unnormalized cross product `raw`, oriented toward
// unit `view`; falls back to `fallback` (or `view`) when `raw` is degenerate.
float3 geometric_normal(float3 raw, float3 view, float3 fallback) {
    float len2 = dot(raw, raw);
    float3 g;
    if (len2 > 1e-30) {
        g = raw * rsqrt(len2);
    } else {
        float fb2 = dot(fallback, fallback);
        g = fb2 > 1e-30 ? fallback * rsqrt(fb2) : view;
    }
    return dot(g, view) < 0.0 ? -g : g;
}

// How strongly `adapt_normal` pulls grazing normals toward the geometric normal so smooth
// reflections stay above the face: 0 on sprites and pure Lambertian diffuse materials, 1 on smooth
// mirrors and glass. Uses unfiltered roughness so visibility, forward, glass, SSR normals, traced
// reflections and bounce probes adapt a normal alike.
float adaptation_strength(Material material, float4 surface, bool solid) {
    if (!solid) {
        return 0.0;
    }
    bool glossy = (material.flags & SPECULAR_GLOSSINESS) != 0;
    float metallic = glossy ? 0.0 : saturate(material.metallic * surface.b);
    bool has_glass = (1.0 - metallic) * material.transmission > 0.0;
    float kept = 1.0 - material.transmission;
    bool has_specular = glossy
        ? (kept > 0.0 && any(material.specular * surface.rgb > 0.0))
        : (metallic > 0.0 || (kept > 0.0 && material.specular_factor > 0.0));
    if (!has_glass && !has_specular) {
        return 0.0;
    }
    float r;
    if (has_glass && has_specular) {
        r = min(roughness_of(material, surface), glass_roughness(material, surface));
    } else if (has_glass) {
        r = glass_roughness(material, surface);
    } else {
        r = roughness_of(material, surface);
    }
    return lobe_adaptation(r);
}

// `adaptation_strength` of a lobe of GGX of roughness `r`.
float lobe_adaptation(float r) {
    float alpha = r * r;
    return (1.0 - alpha) * (sqrt(saturate(1.0 - alpha)) + alpha);
}

// Pulls unit `normal` in the `(normal, geometric)` plane toward `geometric` (oriented toward unit
// `view`) so the normal stays in the visible hemisphere and, weighted by `s` in [0, 1], its mirror
// reflection stays above `geometric`.
float3 adapt_normal(float3 geometric, float3 view, float3 normal, float s) {
    float z = dot(view, geometric);
    if (z < 0.0) {
        geometric = -geometric;
        z = -z;
    }
    if (z <= 1e-6) {
        return geometric;
    }
    float t = min(0.5 * z, 0.01);
    float n_dot_v = dot(normal, view);
    float n_dot_g = dot(normal, geometric);
    if (n_dot_v >= t && n_dot_g >= t && (s == 0.0 || 2.0 * n_dot_v * n_dot_g - z >= t)) {
        return normal;
    }
    float3 tangent = normal - n_dot_g * geometric;
    float len2 = dot(tangent, tangent);
    if (len2 <= 1e-12) {
        return geometric;
    }
    float sin_theta = sqrt(len2);
    float3 x_axis = tangent / sin_theta;
    float theta = atan2(sin_theta, n_dot_g);
    float x = dot(view, x_axis);
    float r = sqrt(x * x + z * z);
    float theta_vis = atan2(x, z) + acos(clamp(t / r, -1.0, 1.0));
    float theta_max = min((1.0 - 0.5 * s) * theta_vis, acos(t));
    if (theta <= theta_max) {
        return normal;
    }
    return sin(theta_max) * x_axis + cos(theta_max) * geometric;
}

// `shading_normal` about the interpolated normal adapted against `geometric` toward `view` by
// `adaptation_strength`, which `vertex_normal` holds, so coarse smooth outlines keep the sky's full
// energy. A normal map bends that as it bends paths traced's and Cycles', even to face away from the
// view.
float3 adapted_shading_normal(Material material, float3 geometric, float3 view,
                              float3 interpolated, float4 tangent, bool front, float4 surface,
                              float2 mapped, bool solid, out float3 vertex_normal) {
    float facing = front ? 1.0 : -1.0;
    float s = adaptation_strength(material, surface, solid);
    vertex_normal = adapt_normal(geometric, view, normalize(interpolated) * facing, s);
    if ((material.flags & NORMAL_MAPPED) == 0) {
        return vertex_normal;
    }
    return bent_by_map(vertex_normal, tangent, facing, mapped, material.normal_scale);
}

// The unit normal by which the view's and traced reflections mirror the view off a model's point:
// `adapted_shading_normal`, a normal map's adapted too. So the ray leaves above the triangle, where
// it finds the scene and not the surface it left. What's found is weighed about the normal as the
// map bends it.
float3 mirroring_normal(Material material, float3 geometric, float3 view, float3 interpolated,
                        float4 tangent, bool front, float4 surface, float2 mapped) {
    float3 vertex_normal;
    float3 normal = adapted_shading_normal(material, geometric, view, interpolated, tangent, front,
                                           surface, mapped, true, vertex_normal);
    if ((material.flags & NORMAL_MAPPED) == 0) {
        return normal;
    }
    return adapt_normal(geometric, view, normal, adaptation_strength(material, surface, true));
}

// What `material` reflects head-on, of base color `base` where its metallic-roughness map holds
// `surface`: a specular-glossiness material's specular color, or the dielectric's
// (`dielectric_of`), 0.04 by default, mixed with `base` by how metallic it is.
float3 specular_color(Material material, float3 base, float4 surface) {
    if ((material.flags & SPECULAR_GLOSSINESS) != 0) {
        return material.specular * surface.rgb;
    }
    float3 dielectric =
        float3(dielectric_of(material.specular_factor, material.ior, material.specular).f0);
    return lerp(dielectric, base, saturate(material.metallic * surface.b));
}

// The input of shading that `view_mode`, below `VIEW_MODE_DIRECT_LIGHT`, names, of `lit`'s
// arguments: colors as they are; values, and normals' axes from -1 to 1 as 0 to 1, by `stored_as`.
// An unlit material's base color, and black for the rest, which it doesn't read: a glTF one without
// normals has +Z everywhere.
float4 surface_in_mode(uint view_mode, Material material, float3 interpolated, float4 tangent,
                       bool front, float4 color, float4 surface, float roughness, float2 mapped,
                       float occlusion, float3 emission) {
    if (view_mode == VIEW_MODE_BASE_COLOR) {
        return color;
    }
    if ((material.flags & UNLIT) != 0) {
        return float4(0.0, 0.0, 0.0, color.a);
    }
    if (view_mode == VIEW_MODE_EMISSIVE) {
        return float4(emission, color.a);
    }
    if (view_mode == VIEW_MODE_SPECULAR_COLOR) {
        return float4(specular_color(material, color.rgb, surface), color.a);
    }
    float3 value;
    if (view_mode == VIEW_MODE_NORMAL || view_mode == VIEW_MODE_VERTEX_NORMAL) {
        float3 vertex_normal;
        float3 normal =
            shading_normal(material, interpolated, tangent, front, mapped, vertex_normal);
        value = (view_mode == VIEW_MODE_NORMAL ? normal : vertex_normal) * 0.5 + 0.5;
    } else if (view_mode == VIEW_MODE_METALLIC) {
        bool metal_rough = (material.flags & SPECULAR_GLOSSINESS) == 0;
        value = float3(metal_rough ? saturate(material.metallic * surface.b) : 0.0);
    } else if (view_mode == VIEW_MODE_ROUGHNESS) {
        value = float3(roughness);
    } else {
        value = float3(occlusion);
    }
    return float4(stored_as(value), color.a);
}

// The diffuse color of `material` of base color `base` where its surface map holds `surface` and
// its specular color is `f0`: a specular-glossiness material's, base times 1 less `f0`'s strongest
// channel, as its extension has it; else the base color less how metallic it is.
float3 diffuse_of(Material material, float3 base, float4 surface, float3 f0) {
    if ((material.flags & SPECULAR_GLOSSINESS) != 0) {
        return base * (1.0 - max(max(f0.r, f0.g), f0.b));
    }
    return base * (1.0 - saturate(material.metallic * surface.b));
}

// What the lights shade at `world` of a point of `material` seen from `view`, with `lit`'s
// arguments (`base`, its color's RGB), GGX's tables `coat` (`Frame::coat`), about its adapted
// normal; `metallic`: how metallic it is, 0 for specular-glossiness. GGX reflects nothing where a
// normal map turns that from the view, as paths traced's and Cycles' doesn't.
Surface surface_of(Material material, float3 world, float3 view, float3 geometric,
                   float3 interpolated, float4 tangent, bool front, float3 base, float4 surface,
                   float roughness, float2 mapped, float* coat, bool solid, out float metallic) {
    float3 vertex_normal;
    float3 normal = adapted_shading_normal(material, geometric, view, interpolated, tangent, front,
                                           surface, mapped, solid, vertex_normal);
    Surface out = surface_about(material, world, view, normal, vertex_normal, base, surface,
                                roughness, coat, metallic);
    out.facet = geometric;
    if (!(dot(normal, view) > 0.0)) {
        out.specular_weight = float3(0.0);
    }
    return out;
}

// `surface_of` about unit `normal`, `vertex_normal` before its normal map, whichever way they face.
//
// Glass takes its transmission's share of the dielectric, its coat and base the rest, as the
// Principled BSDF weighs its glass beside them: a specular-glossiness material's specular and
// diffuse alike. Its glass's own light is `Surface::glass` on the raster, and on paths traced
// trace.slang's `Glass`.
Surface surface_about(Material material, float3 world, float3 view, float3 normal,
                      float3 vertex_normal, float3 base, float4 surface, float roughness,
                      float* coat, out float metallic) {
    Surface out;
    out.world = world;
    out.normal = normal;
    out.vertex_normal = vertex_normal;
    out.facet = vertex_normal;
    out.view = view;
    out.n_dot_v = max(dot(out.normal, view), 1e-4);
    float3 f0 = specular_color(material, base, surface);
    float kept = 1.0 - material.transmission;
    out.diffuse_color = diffuse_of(material, base, surface, f0) * kept;
    out.glossy = (material.flags & SPECULAR_GLOSSINESS) != 0;
    metallic = out.glossy ? 0.0 : saturate(material.metallic * surface.b);
    float alpha = roughness * roughness;
    out.alpha2 = alpha * alpha;
    out.roughness = roughness;
    out.specular_weight = float3(1.0);
    out.glass = float3(0.0);
#if defined(TRANSLUCENT)
    out.translucent = float3(0.0);
#endif
#if defined(LAYERED)
    out.layers = no_layers();
#endif
    if (out.glossy) {
        out.metal = f0;
        out.metal_weight = float3(kept);
        out.dielectric.eta = 1.0;
        out.dielectric.f0 = CoatColor(0.0);
        out.dielectric.f0_real = 0.0;
        out.dielectric.colored = false;
        out.dielectric_weight = CoatColor(0.0);
        out.coat = CoatColor(0.0);
        out.through_coat = CoatColor(1.0);
        return out;
    }
    out.metal = base;
    float3 again = metallic > 0.0
        ? metallic * scattered_again(base, out.n_dot_v, roughness, coat)
        : float3(0.0);
    out.metal_weight = metallic + again;
    Dielectric dielectric =
        dielectric_of(material.specular_factor, material.ior, material.specular);
    bool reflecting = dielectric.eta != 1.0;
    float albedo = 1.0;
    CoatColor coat_again = CoatColor(0.0);
    if (reflecting) {
        coat_again = dielectric_again(dielectric, out.n_dot_v, roughness, coat, albedo);
    }
    out.dielectric = dielectric;
    out.dielectric_weight =
        reflecting ? (1.0 - metallic) * kept * (1.0 + coat_again) : CoatColor(0.0);
    out.coat = coat_albedo(dielectric, coat_again, albedo, out.n_dot_v, roughness, coat);
    out.through_coat = (1.0 - out.coat) / (1.0 - coat_mean(dielectric, roughness, coat));
    return out;
}

// What the glass of `material`, of base color `base`, reflects and passes straight through at a
// cosine of `c` to its normal, per unit of its glass's share, as the raster draws it: a thin wall's
// by its slab (dielectric.slang's `slab`), and each face of a solid as a face of the dielectric,
// what it lets in tinted by the base color's square root, as paths traced cross it (trace.slang's
// `Glass`). So a solid's two faces pass what Cycles' solid passes head-on, but for what it absorbs.
void glass_faces(Material material, float3 base, float c, out float3 reflected,
                 out float3 passed) {
    if ((material.flags & SOLID) != 0) {
        float fresnel = fresnel_dielectric(c, material.ior);
        reflected = float3(fresnel);
        passed = (1.0 - fresnel) * sqrt(saturate(base));
        return;
    }
    slab(c, material.ior, base, reflected, passed);
}

// What of the light behind a point of glass of `material`, with `lit`'s arguments (`base`, its
// color's RGB), passes straight through toward the view: its glass's share, (1 - metallic) times
// its transmission, of what its faces pass (`glass_faces`). 0 for all but glass. Paths traced pass
// a smooth thin wall's light the same way (trace.slang's `Glass`).
// `frame` is read through, as `lit` says why.
float3 passing(Frame* frame, Material material, float3 world, float3 geometric,
               float3 interpolated, float4 tangent, bool front, float3 base, float4 surface,
               float2 mapped) {
    float3 view = normalize(frame.eye.xyz - world * frame.eye.w);
    float3 vertex_normal;
    float3 normal = adapted_shading_normal(material, geometric, view, interpolated, tangent, front,
                                           surface, mapped, true, vertex_normal);
    bool glossy = (material.flags & SPECULAR_GLOSSINESS) != 0;
    float metallic = glossy ? 0.0 : saturate(material.metallic * surface.b);
    float3 reflected;
    float3 passed;
    glass_faces(material, base, max(dot(normal, view), 1e-4), reflected, passed);
    return (1.0 - metallic) * material.transmission * passed;
}

// The color of a point of `material`, lit or unlit. `front`: whether its triangle shows the side
// its mesh winds counterclockwise, which a mirroring transform reverses. `color` (vertices' and
// factor's in), `surface`, `mapped` (X and Y, -1 to 1), `occlusion`, `emission`: its maps there.
// `roughness`: the surface's, as `filtered_roughness` widens it. `pixel`: where it's shown. `taps`:
// whether TAA's history holds the point whole, as it holds what's opaque or masked, so the sky's
// specular light may take `sky_lobe`'s taps. `solid`: whether the point is on a solid's surface,
// which hides lights and the sky below its interpolated normal from its normal map's bumps
// (`reflected`, `hidden_sky`, `split_sum_light`), as a model's is. A sprite's quad only stands for
// a solid seen from the front, so its map's normals take light from behind it. Where `view_mode`
// asks: an input (`surface_in_mode`), or a part of its light, exposed, unhazed, none for what's
// unlit.
//
// `frame` is read through, each field where it's used. Held whole, its 528 bytes spilled from an
// M3's registers each pixel: 8 of Bistro's 47 ms at 3024×1890. `lights`, `tiles` and `coat` are
// its lights', their shadows' tiles' and the coat's tables' addresses, from a frame loaded whole: read
// through `frame`, each would be an address read through an address, which AMD's driver miscompiles
// (`compile` in src/shader/mod.rs says how).
//
// Where `LAYERED`, `maps` is what its layers' maps hold there, and `reflection` that of what's below
// them (`layered_reflection`).
float4 lit(Frame* frame, Light* lights, LampFace* tiles, float* coat, Material material,
#if defined(LAYERED)
           LayerMaps maps,
#endif
           float3 world, float3 geometric, float3 interpolated, float4 tangent, bool front,
           float4 color, float4 surface, float roughness, float2 mapped, float occlusion,
           float3 emission, float4 reflection, uint2 pixel, bool taps, bool solid,
           float mat_occlusion, float verified_sky, out bool is_lit) {
    if (frame.view_mode != VIEW_MODE_LIGHT && frame.view_mode < VIEW_MODE_DIRECT_LIGHT) {
        is_lit = false;
        return surface_in_mode(frame.view_mode, material, interpolated, tangent, front, color,
                               surface, roughness, mapped, occlusion, emission);
    }
    if (frame.view_mode > VIEW_MODE_BOUNCE_LIGHT) {
        is_lit = false;
        bool unlit = (material.flags & UNLIT) != 0;
        return float4(unlit ? float3(0.0) : min(reflection.rgb, BRIGHTEST), color.a);
    }
    emission *= frame.emission_shown;
    bool unlit = frame.light_count == 0 && frame.specular_levels == 0
        && frame.probes.irradiance == 0;
    if (unlit || (material.flags & UNLIT) != 0) {
        is_lit = false;
        if (frame.view_mode != VIEW_MODE_LIGHT) {
            return float4(0.0, 0.0, 0.0, color.a);
        }
        float3 shown = (material.flags & UNLIT) != 0
            ? color.rgb
            : min(color.rgb + emission, BRIGHTEST);
        return float4(shown, color.a);
    }
    is_lit = true;
    float3 view = normalize(frame.eye.xyz - world * frame.eye.w);
    float metallic;
    Surface lit = surface_of(material, world, view, geometric, interpolated, tangent, front,
                             color.rgb, surface, roughness, mapped, coat, solid, metallic);
    // Glass reflects its share of what its faces reflect by GGX of Fresnel 1, and passes what they
    // pass straight through (`passing`).
    if (material.transmission > 0.0) {
        float3 reflected;
        float3 passed;
        glass_faces(material, color.rgb, lit.n_dot_v, reflected, passed);
        lit.glass = (1.0 - metallic) * material.transmission * reflected
            / ggx_albedo(lit.n_dot_v, roughness, coat);
    }
    // The light that isn't the lights', exposed and summed before their loop, as what's shown
    // takes it; the lights' adds by `direct_scale`. Taken after, the color, emission, occlusion
    // and reflection it reads stayed live across the loop: model.slang's fragments spilled 48 bytes
    // on an M3.
    //
    // The view's reflection is already exposed (the trace takes it to this frame's exposure), so
    // neither the sky's luminance nor the exposure scales it: in place of its share of the sky's
    // specular light, times that light's reflectance.
    float3 mirrored = float3(0.0);
    float3 sky_diffused = float3(0.0);
    float3 sky_reflected = float3(0.0);
    float3 bounce_indirect = float3(0.0);
    float4 all_round = float4(0.0, 0.0, 0.0, 1.0);
    float dielectric = (1.0 - metallic) * (1.0 - material.transmission);
#if defined(LAYERED)
    float3 over = clearcoat_normal(material, maps, geometric, view, interpolated, tangent, front,
                                   solid);
    lit.layers = layers_of(maps, lit, over, coat);
    if (material.translucency > 0.0) {
        let_through(lit, material, metallic, maps.translucency);
    }
    emission *= layers_pass(maps, dot(lit.vertex_normal, view), coat);
#endif
    if (frame.specular_levels > 0 || frame.probes.irradiance != 0) {
        float3 reflectance;
        sky_diffused = sky_light(frame, coat, lit, dielectric, occlusion, mat_occlusion,
                                 reflection.a, verified_sky, pixel, taps, solid, reflectance,
                                 sky_reflected, bounce_indirect, all_round);
        mirrored = reflection.rgb * reflection.a * reflectance;
    } else if (reflection.a > 0.0) {
        float3 reflectance = specular_reflectance(frame, coat, lit, dielectric);
        mirrored = reflection.rgb * reflection.a * reflectance;
    }
#if defined(LAYERED)
    float passed = lit.layers.passed;
    sky_diffused *= passed;
    sky_reflected *= passed;
    bounce_indirect *= passed;
    mirrored *= passed;
    if (lit.layers.coat.weight > 0.0) {
        Surface over_lit = clearcoat_surface(lit);
        float4 over_reflection = maps.clearcoat_reflection;
        float3 reflectance = float3(0.0);
        if (frame.specular_levels > 0 || frame.probes.irradiance != 0) {
            float3 over_reflected;
            float3 over_bounced;
            float4 unused;
            sky_light(frame, coat, over_lit, 1.0, occlusion, mat_occlusion, over_reflection.a,
                      maps.clearcoat_verified, pixel, taps, solid, reflectance, over_reflected,
                      over_bounced, unused);
            sky_reflected += over_reflected * lit.layers.sheen.passed;
            bounce_indirect += over_bounced * lit.layers.sheen.passed;
        } else if (over_reflection.a > 0.0) {
            reflectance = specular_reflectance(frame, coat, over_lit, 1.0);
        }
        mirrored += over_reflection.rgb * over_reflection.a * reflectance * lit.layers.sheen.passed;
    }
    if (lit.layers.sheen.strongest > 0.0) {
        float3 sheen = lit.layers.sheen.color;
        float3 near = frame.probes.irradiance != 0 ? probes_share(occlusion, mat_occlusion, sheen)
                                                   : near_light(occlusion, sheen);
        float3 bounced = all_round.rgb * sheen * near;
        sky_diffused += bounced;
        bounce_indirect += bounced;
        if (frame.specular_levels > 0) {
            sky_diffused += sheen_sky(frame, lit, pixel, taps, solid)
                * (sheen * near * (all_round.a * frame.sky_luminance));
        }
    }
    if (any(lit.translucent > 0.0)) {
        float3 bounced;
        bool mature_only = (frame.probes.flags & PROBE_FLAG_MATURE_ONLY) != 0u;
        sky_diffused += passed * light_behind(frame, lit, occlusion, solid, mature_only, bounced);
        bounce_indirect += passed * bounced;
    }
#endif
    float exposure = frame.exposure;
    float3 rest;
    float direct_scale = exposure;
    if (frame.view_mode == VIEW_MODE_LIGHT) {
        rest = (sky_diffused + sky_reflected) * exposure + mirrored + emission;
    } else if (frame.view_mode == VIEW_MODE_DIRECT_LIGHT) {
        rest = float3(0.0);
    } else if (frame.view_mode == VIEW_MODE_SKY_LIGHT) {
        rest = (sky_diffused + sky_reflected) * exposure;
        direct_scale = 0.0;
    } else if (frame.view_mode == VIEW_MODE_DIFFUSE_LIGHT) {
        rest = sky_diffused * exposure;
    } else if (frame.view_mode == VIEW_MODE_SPECULAR_LIGHT) {
        rest = sky_reflected * exposure + mirrored;
    } else if (frame.view_mode == VIEW_MODE_BOUNCE_LIGHT) {
        rest = bounce_indirect * exposure;
        direct_scale = 0.0;
    } else {
        rest = mirrored;
        direct_scale = 0.0;
    }
    // Showing diffuse or specular light alone, the lights shade without the other.
    if (frame.view_mode == VIEW_MODE_SPECULAR_LIGHT) {
        lit.diffuse_color = float3(0.0);
#if defined(LAYERED)
        lit.layers.sheen.color = float3(0.0);
        lit.translucent = float3(0.0);
#endif
    }
    if (frame.view_mode == VIEW_MODE_DIFFUSE_LIGHT) {
        lit.specular_weight = float3(0.0);
#if defined(LAYERED)
        lit.layers.coat_scale = 0.0;
#endif
    }
    float3 light_sum = float3(0.0);
    // Found before the shadows, so the clusters' planes end before the shadows' reads begin.
    uint found = cluster(frame, world);
    uint shadowing = frame.shadows.light;
    float2 noise = noise_at(pixel, max(frame.sky_noise, 1) - 1);
    float3 shadow = shadow_of(frame, lights, lit, noise);
    float3 turn = turned_by(noise);
    LampMaps lamps = lamp_maps(frame, tiles);
    // One loop over the lights that light everywhere and then the cluster's, or all where there's none,
    // so that `reflected` is inlined once: three loops made Bistro's shading 3% slower on an M5 Max.
    //
    // Through the lights' address, which the cluster table follows (`Clusters` says why), by a
    // pointer made once: AMD's driver drops the address of an index past them made in the loop.
    // A change here needs AMD's ISA checked again, under both slangc releases the build may
    // use.
    uint* at = (uint*)lights + frame.clusters.bits;
    uint everywhere = frame.clusters.everywhere;
    uint count = everywhere;
    uint listed = 0;
    if (found == NO_CLUSTER) {
        count = frame.light_count;
    } else {
        count += min(at[found], MOST_IN_CLUSTER);
        listed = frame.clusters.across * frame.clusters.down * frame.clusters.slices
            + found * frame.clusters.words - everywhere;
    }
    [loop]
    for (uint k = 0; k < MOST_LIGHTS && k < count; k++) {
        uint i = k;
        if (found != NO_CLUSTER && k >= everywhere) {
            i = at[listed + k];
        }
        light_sum += reflected<PENUMBRA_READS>(lights, coat, lamps, lit, i, shadowing, shadow, solid,
                                               turn);
    }
    float3 shown = light_sum * direct_scale + rest;
    if (frame.view_mode != VIEW_MODE_LIGHT) {
        return float4(min(shown, BRIGHTEST), color.a);
    }
    return float4(min(hazed(frame, world, shown), BRIGHTEST), color.a);
}
