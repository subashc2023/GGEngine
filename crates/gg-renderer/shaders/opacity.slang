// Bakes opacity micromaps, as src/trace.rs plans them: what a masked material's alpha test
// (trace.slang's `covers`) answers on each micro-triangle of a mesh's triangles, into gg-gpu's
// `Opacity` layout. A workgroup per triangle: its threads OR each micro-triangle's state into the
// triangle's words in its order, then write them, the triangle's `VkMicromapTriangleEXT` and its
// index.
//
// A state is known only where the test's answer is the same anywhere in the micro-triangle, so rays
// that skip the test find what testing finds:
// - The vertices' alpha is linear across it: between its least and most at the corners.
// - The color map's alpha at level 0, filtered nearest or bilinear by the material's sampler, is
//   between the least and most of the texels the filter reads anywhere in the corners' UV box, grown
//   by 1/16 texel for the hit's rounding. `GatherAlpha` reads them, wrapped as the sampler wraps.
// - Opaque where the least product clears the cutoff by `CUTOFF_MARGIN`, transparent where the most
//   falls short of it by as much; else unknown. A box over `MOST_TEXELS` either way is unknown.

#include "shading.slang"

// The most subdivision level baked: `MICROMAP_LEVEL` in src/trace.rs.
static const uint MOST_LEVEL = 5;
// Threads a workgroup: each takes every `GROUP`th micro-triangle.
static const uint GROUP = 64;
// Room round the cutoff for the filter's and the products' rounding.
static const float CUTOFF_MARGIN = 1.0 / 1024.0;
// The most texels across or down a known micro-triangle's box reads.
static const float MOST_TEXELS = 32.0;

struct OpacityPush {
    // The mesh's buffer, its header first, and its level 0's first index.
    uint* vertices;
    uint* indices;
    // Only its materials are read.
    Frame* frame;
    // Where the triangles' `Opacity` starts, and where its `VkMicromapTriangleEXT`s and indices
    // start in it, in words.
    uint* opacity;
    uint records;
    uint indexed;
    uint material;
    uint triangles;
    uint level;
};
[[vk::push_constant]] ConstantBuffer<OpacityPush> push;

// A triangle's states, 16 a word, low bits first.
groupshared uint states[(1u << (2 * MOST_LEVEL)) / 16];

// The index of the micro-triangle at weights `u` and `v` of a triangle's second and third corners
// among its micro-triangles at subdivision `level`, in their space-filling order: the Vulkan
// specification's `BarycentricsToSpaceFillingCurveIndex` (appendix VK_EXT_opacity_micromap,
// "Reference Code"), ported. Copyright 2022-2026 The Khronos Group Inc., CC-BY-4.0. gg-gpu's
// `rays_find_what_micromaps_say` pins it against the GPU.
uint micro_triangle(float u, float v, uint level) {
    u = clamp(u, 0.0, 1.0);
    v = clamp(v, 0.0, 1.0);
    uint n = 1u << level;
    // Quantize barycentric coordinates.
    float fu = u * float(n);
    float fv = v * float(n);
    uint iu = uint(fu);
    uint iv = uint(fv);
    float uf = fu - float(iu);
    float vf = fv - float(iv);
    if (iu >= n) {
        iu = n - 1u;
    }
    if (iv >= n) {
        iv = n - 1u;
    }
    uint iuv = iu + iv;
    if (iuv >= n) {
        iu -= iuv - n + 1u;
    }
    uint iw = ~(iu + iv);
    if (uf + vf >= 1.0 && iuv < n - 1u) {
        iw -= 1u;
    }
    uint b0 = ~(iu ^ iw);
    b0 &= n - 1u;
    uint t = (iu ^ iv) & b0;
    uint f = t;
    f ^= f >> 1u;
    f ^= f >> 2u;
    f ^= f >> 4u;
    f ^= f >> 8u;
    uint b1 = ((f ^ iu) & ~b0) | t;
    // Interleave bits.
    b0 = (b0 | (b0 << 8u)) & 0x00ff00ffu;
    b0 = (b0 | (b0 << 4u)) & 0x0f0f0f0fu;
    b0 = (b0 | (b0 << 2u)) & 0x33333333u;
    b0 = (b0 | (b0 << 1u)) & 0x55555555u;
    b1 = (b1 | (b1 << 8u)) & 0x00ff00ffu;
    b1 = (b1 | (b1 << 4u)) & 0x0f0f0f0fu;
    b1 = (b1 | (b1 << 2u)) & 0x33333333u;
    b1 = (b1 | (b1 << 1u)) & 0x55555555u;
    return b0 | (b1 << 1u);
}

// A triangle's corners and material.
struct Triangle {
    Vertex a;
    Vertex b;
    Vertex c;
    Material material;
};

// The state of the micro-triangle whose corners' weights of `triangle`'s second and third corners
// are `p0`, `p1` and `p2`: 0 transparent, 1 opaque, 2 unknown.
uint state_of(Triangle triangle, float2 p0, float2 p1, float2 p2) {
    Material material = triangle.material;
    // `covers` takes every candidate of a material without a cutoff.
    if (material.cutoff <= 0.0) {
        return 1;
    }
    float3 w0 = float3(1.0 - p0.x - p0.y, p0);
    float3 w1 = float3(1.0 - p1.x - p1.y, p1);
    float3 w2 = float3(1.0 - p2.x - p2.y, p2);
    float3 alphas = float3(triangle.a.color.a, triangle.b.color.a, triangle.c.color.a);
    float a0 = dot(w0, alphas);
    float a1 = dot(w1, alphas);
    float a2 = dot(w2, alphas);
    float vertices_lo = min(min(a0, a1), a2);
    float vertices_hi = max(max(a0, a1), a2);
    float2 uv0 = w0.x * triangle.a.uv + w0.y * triangle.b.uv + w0.z * triangle.c.uv;
    float2 uv1 = w1.x * triangle.a.uv + w1.y * triangle.b.uv + w1.z * triangle.c.uv;
    float2 uv2 = w2.x * triangle.a.uv + w2.y * triangle.b.uv + w2.z * triangle.c.uv;
    uint2 at = material.textures[0];
    Texture2D texture = textures[NonUniformResourceIndex(texture_slot(at.x))];
    SamplerState sampler = samplers[NonUniformResourceIndex(at.y)];
    uint width, height;
    texture.GetDimensions(width, height);
    float2 size = float2(width, height);
    // The texels a bilinear filter reads anywhere in the box: a nearest one reads among them.
    float2 first = floor(min(min(uv0, uv1), uv2) * size - 0.5 - 1.0 / 16.0);
    float2 last = floor(max(max(uv0, uv1), uv2) * size - 0.5 + 1.0 / 16.0) + 1.0;
    // Not a number fails the test too.
    if (!all(last - first < MOST_TEXELS)) {
        return 2;
    }
    float map_lo = 1.0;
    float map_hi = 0.0;
    for (float y = first.y; y <= last.y; y += 2.0) {
        for (float x = first.x; x <= last.x; x += 2.0) {
            // Texels x and x + 1 across, y and y + 1 down, wrapped as the sampler wraps.
            float4 g = texture.GatherAlpha(sampler, (float2(x, y) + 1.0) / size);
            map_lo = min(map_lo, min(min(g.x, g.y), min(g.z, g.w)));
            map_hi = max(map_hi, max(max(g.x, g.y), max(g.z, g.w)));
        }
    }
    float4 products = float4(vertices_lo * map_lo, vertices_lo * map_hi, vertices_hi * map_lo,
                             vertices_hi * map_hi) * material.base_color.a;
    float least = min(min(products.x, products.y), min(products.z, products.w));
    float most = max(max(products.x, products.y), max(products.z, products.w));
    if (least >= material.cutoff + CUTOFF_MARGIN) {
        return 1;
    }
    if (most < material.cutoff - CUTOFF_MARGIN) {
        return 0;
    }
    return 2;
}

[shader("compute")]
[numthreads(GROUP, 1, 1)]
void opacity_main(uint3 group: SV_GroupID, uint3 thread: SV_GroupThreadID) {
    // Up to 65,535 workgroups across, then down: src/trace.rs's `MOST_GROUPS`.
    uint t = group.y * 65535u + group.x;
    uint level = push.level;
    uint n = 1u << level;
    uint words = max((n * n) / 16u, 1u);
    for (uint w = thread.x; w < words; w += GROUP) {
        states[w] = 0;
    }
    GroupMemoryBarrierWithGroupSync();
    // Uniform across the group: it returns whole, after the barrier all its threads reach.
    if (t >= push.triangles) {
        return;
    }
    // Loaded whole, as model.slang's `shadow_main` says why.
    Frame frame = loadAligned<8>(push.frame);
    uint* words_of = push.vertices;
    Header header = *(Header*)words_of;
    uint3 index = uint3(push.indices[3 * t], push.indices[3 * t + 1], push.indices[3 * t + 2]);
    Triangle triangle;
    triangle.a = unpack(header, ((PackedVertex*)words_of)[HEADER + index.x]);
    triangle.b = unpack(header, ((PackedVertex*)words_of)[HEADER + index.y]);
    triangle.c = unpack(header, ((PackedVertex*)words_of)[HEADER + index.z]);
    triangle.material = frame.materials[push.material];
    // Cell (i, j) of the n by n grid of steps along the second and third edges: the
    // micro-triangle pointing as the triangle does at (i, j) where i + j < n, else the one pointing
    // the other way at (n - 1 - i, n - 1 - j), between them.
    float size = float(n);
    for (uint cell = thread.x; cell < n * n; cell += GROUP) {
        float i = float(cell % n);
        float j = float(cell / n);
        uint state;
        float2 centroid;
        if (i + j < size) {
            state = state_of(triangle, float2(i, j) / size, float2(i + 1.0, j) / size,
                             float2(i, j + 1.0) / size);
            centroid = (float2(i, j) + 1.0 / 3.0) / size;
        } else {
            float2 at = size - 1.0 - float2(i, j);
            state = state_of(triangle, (at + 1.0) / size, float2(at.x, at.y + 1.0) / size,
                             float2(at.x + 1.0, at.y) / size);
            centroid = (at + 2.0 / 3.0) / size;
        }
        uint k = micro_triangle(centroid.x, centroid.y, level);
        InterlockedOr(states[k / 16u], state << (2u * (k % 16u)));
    }
    GroupMemoryBarrierWithGroupSync();
    for (uint w = thread.x; w < words; w += GROUP) {
        push.opacity[t * words + w] = states[w];
    }
    if (thread.x == 0) {
        // Where its states start, in bytes; its level, and the format: 4 states.
        push.opacity[push.records + 2 * t] = t * words * 4u;
        push.opacity[push.records + 2 * t + 1] = level | (2u << 16);
        push.opacity[push.indexed + t] = t;
    }
}
