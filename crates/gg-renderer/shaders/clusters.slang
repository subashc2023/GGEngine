// Bins the frame's lights into the view's clusters, as src/cluster.rs plans them: `across` by
// `down` tiles, each cut into `slices` by depth. With perspective, slices grow exponentially from
// the near plane to the farthest light's reach; without, evenly from near to far. Each light with a
// range, past those lighting everywhere, is tested against each cluster's view-space box. A cluster
// keeps at most `CAP` (128) overlapping lights by peak box-surface contribution, sorted ascending by
// shader light index so shading is deterministic. The lights are copied to the front of the
// clusters' buffer, as `Clusters` in mesh.slang says why. `BinPush` matches its namesake in
// src/cluster.rs field for field.
//
// A workgroup bins a cluster, streaming lights in chunks of `GROUP` (64) into a 256-slot
// groupshared scratch array and running workgroup-uniform bitonic reductions whenever the count
// exceeds `REDUCE_AT` (192) or `CAP` (128) on the last chunk; the dispatch's threads also copy the
// lights' words, strided. Every array is a push-constant pointer, indexed, as `cull.slang` says
// why.

#include "mesh.slang"

// Threads per workgroup.
static const uint GROUP = 64;
// Max binned lights kept per cluster (`MAX_CLUSTER_LIGHTS` in src/cluster.rs).
static const uint CAP = 128;
// Groupshared staging capacity and reduction trigger (192 + 64 == 256 fits every chunk).
static const uint SCRATCH = 256;
static const uint REDUCE_AT = 192;
static const uint EMPTY_IDX = 0xFFFFFFFFu;
static const float MAX_FINITE = 3.402823466e38;

struct BinPush {
    // From the world to the view's space: `p` is `dot(right, q)` across, `dot(up, q)` up and
    // `dot(ahead, q)` ahead, `q = float4(p, 1.0)`.
    float4 right;
    float4 up;
    float4 ahead;
    // The frame's lights as uploaded, and their copy at the front of the clusters' buffer: word by
    // word, as slangc writes a whole struct through an address without the alignment Vulkan
    // requires.
    Light* lights;
    uint* copies;
    // Past the copies: each cluster's kept light count (`0..=words`), followed by each cluster's
    // `words` sorted shader light indices, in the order of shading.slang's `cluster` index.
    uint* clusters;
    // The first light binned, past those lighting everywhere, and how many are.
    uint first;
    uint count;
    // Max stored light indices per cluster (`min(count, CAP)`).
    uint words;
    uint across;
    uint down;
    uint slices;
    // How far across and up the view's space a point at 1 across and up the tiles' normalized
    // device coordinates is, whose Y may point down: a unit ahead with perspective, anywhere
    // without.
    float x_scale;
    float y_scale;
    // A point's slice from its depth: `log2(depth) * scale + bias` with perspective,
    // `depth * scale + bias` without.
    float slice_scale;
    float slice_bias;
    uint perspective;
    // Every light's words, copied.
    uint light_words;
    // Cell width in world units for the camera-centered `16 × 8 × 16` world-space light grid.
    float world_cell_size;
    // Word offset from `copies` to the world-space light grid's 4-word header.
    uint world_offset;
};
[[vk::push_constant]] ConstantBuffer<BinPush> push;

groupshared uint gs_score[SCRATCH];
groupshared uint gs_idx[SCRATCH];
groupshared uint gs_count;

// How far ahead of the view slice `slice` starts.
float slice_start(uint slice) {
    float from = (float(slice) - push.slice_bias) / push.slice_scale;
    if (push.perspective != 0) {
        return exp2(from);
    }
    return from;
}

// Distance from `p` to `[lo, hi]` along one world-grid axis, extending to -inf on cell 0 and +inf
// on cell `dim - 1` so points outside the bounded grid clamp into the nearest border cell.
float axis_dist(float p, float lo, float hi, uint idx, uint dim) {
    if (p < lo) {
        return idx == 0u ? 0.0 : (lo - p);
    }
    if (p > hi) {
        return (idx + 1u == dim) ? 0.0 : (p - hi);
    }
    return 0.0;
}

// Strict total order for top-128 reduction: higher contribution score first, smaller shader index
// breaks ties. Padding sentinels `(0, 0xFFFFFFFF)` always rank after every real light.
bool better_light(uint sa, uint ia, uint sb, uint ib) {
    return (sa > sb) || (sa == sb && ia < ib);
}

[shader("compute")]
[numthreads(GROUP, 1, 1)]
void bin_main(uint3 group: SV_GroupID, uint thread: SV_GroupIndex) {
    if (thread == 0u) {
        gs_count = 0u;
    }
    uint group_id = group.x;
    uint tiles = push.across * push.down;
    uint clusters = tiles * push.slices;
    bool is_world = group_id >= clusters;
    if (!is_world) {
        for (uint word = group_id * GROUP + thread; word < push.light_words;
             word += clusters * GROUP) {
            push.copies[word] = ((uint*)push.lights)[word];
        }
    }
    GroupMemoryBarrierWithGroupSync();

    uint cell = 0u;
    uint3 cell_coord = uint3(0u);
    float3 box_least;
    float3 box_most;
    if (is_world) {
        cell = group_id - clusters;
        cell_coord = uint3(cell % WORLD_GRID_X, (cell / WORLD_GRID_X) % WORLD_GRID_Y,
                           cell / (WORLD_GRID_X * WORLD_GRID_Y));
        float cell_size = push.world_cell_size;
        // Recover camera world position from orthonormal view basis `(right, up, ahead)`: each
        // row holds `(axis, -dot(axis, eye))`.
        float3 eye = -(push.right.w * push.right.xyz + push.up.w * push.up.xyz
                       + push.ahead.w * push.ahead.xyz);
        float3 grid_origin =
            eye - 0.5 * float3(WORLD_GRID_X, WORLD_GRID_Y, WORLD_GRID_Z) * cell_size;
        if (cell == 0u && thread == 0u) {
            uint* header = push.copies + push.world_offset;
            header[0] = asuint(grid_origin.x);
            header[1] = asuint(grid_origin.y);
            header[2] = asuint(grid_origin.z);
            header[3] = asuint(1.0 / cell_size);
        }
        box_least = grid_origin + float3(cell_coord) * cell_size;
        box_most = box_least + float3(cell_size);
    } else {
        uint tile = group_id % tiles;
        uint slice = group_id / tiles;
        float near = slice_start(slice);
        float far = slice_start(slice + 1);
        // The tile's sides in the view's space, a unit ahead or anywhere.
        float2 grid = float2(push.across, push.down);
        float2 at = float2(tile % push.across, tile / push.across);
        float2 scale = float2(push.x_scale, push.y_scale);
        float2 a = (at / grid * 2.0 - 1.0) * scale;
        float2 b = ((at + 1.0) / grid * 2.0 - 1.0) * scale;
        // The box round the cluster: with perspective, round its corners at its near and far sides.
        float2 least = min(a, b);
        float2 most = max(a, b);
        if (push.perspective != 0) {
            least = min(min(a * near, a * far), min(b * near, b * far));
            most = max(max(a * near, a * far), max(b * near, b * far));
        }
        box_least = float3(least, near);
        box_most = float3(most, far);
    }

    // Stream binned lights in chunks of 64, reducing 256 -> 128 whenever needed so every chunk's
    // overlapping lights fit in `gs_score`/`gs_idx`.
    for (uint base = 0u; base < push.count; base += GROUP) {
        uint local_i = base + thread;
        if (local_i < push.count) {
            Light light = push.lights[push.first + local_i];
            float dist_box2;
            if (is_world) {
                float dx =
                    axis_dist(light.position.x, box_least.x, box_most.x, cell_coord.x, WORLD_GRID_X);
                float dy =
                    axis_dist(light.position.y, box_least.y, box_most.y, cell_coord.y, WORLD_GRID_Y);
                float dz =
                    axis_dist(light.position.z, box_least.z, box_most.z, cell_coord.z, WORLD_GRID_Z);
                dist_box2 = dx * dx + dy * dy + dz * dz;
            } else {
                float4 p = float4(light.position, 1.0);
                float3 seen = float3(dot(push.right, p), dot(push.up, p), dot(push.ahead, p));
                float3 off = seen - clamp(seen, box_least, box_most);
                dist_box2 = dot(off, off);
            }
            float range = 1.0 / light.inverse_range;
            if (dist_box2 <= range * range) {
                float d2 = max(dist_box2, 1e-4);
                float reach = sqrt(d2) * light.inverse_range;
                float reach2 = reach * reach;
                float window = saturate(1.0 - reach2 * reach2);
                float lum = dot(light.color, float3(0.2126, 0.7152, 0.0722));
                float contrib = lum * (window / d2);
                float safe = (contrib > 0.0 && !isinf(contrib))
                    ? contrib
                    : ((contrib > 0.0) ? MAX_FINITE : 0.0);
                uint score = asuint(safe);
                uint slot;
                InterlockedAdd(gs_count, 1u, slot);
                gs_score[slot] = score;
                gs_idx[slot] = push.first + local_i;
            }
        }
        GroupMemoryBarrierWithGroupSync();
        uint kept = gs_count;
        uint limit = (base + GROUP < push.count) ? REDUCE_AT : CAP;
        if (kept > limit) {
            for (uint i = kept + thread; i < SCRATCH; i += GROUP) {
                gs_score[i] = 0u;
                gs_idx[i] = EMPTY_IDX;
            }
            GroupMemoryBarrierWithGroupSync();
            for (uint k = 2u; k <= SCRATCH; k <<= 1u) {
                for (uint j = k >> 1u; j > 0u; j >>= 1u) {
                    for (uint pair = thread; pair < SCRATCH / 2u; pair += GROUP) {
                        uint low = pair & (j - 1u);
                        uint lo = ((pair - low) << 1u) | low;
                        uint hi = lo | j;
                        uint sa = gs_score[lo];
                        uint ia = gs_idx[lo];
                        uint sb = gs_score[hi];
                        uint ib = gs_idx[hi];
                        bool forward = (lo & k) == 0u;
                        bool swap = forward
                            ? better_light(sb, ib, sa, ia)
                            : better_light(sa, ia, sb, ib);
                        if (swap) {
                            gs_score[lo] = sb;
                            gs_idx[lo] = ib;
                            gs_score[hi] = sa;
                            gs_idx[hi] = ia;
                        }
                    }
                    GroupMemoryBarrierWithGroupSync();
                }
            }
            if (thread == 0u) {
                gs_count = CAP;
            }
        }
        GroupMemoryBarrierWithGroupSync();
    }

    // Sort kept light indices ascending so every fragment accumulates lights in deterministic order.
    uint total = gs_count;
    if (total > 1u) {
        uint sort_n = 2u;
        while (sort_n < total) {
            sort_n <<= 1u;
        }
        for (uint i = total + thread; i < sort_n; i += GROUP) {
            gs_idx[i] = EMPTY_IDX;
        }
        GroupMemoryBarrierWithGroupSync();
        uint pairs = sort_n >> 1u;
        for (uint k = 2u; k <= sort_n; k <<= 1u) {
            for (uint j = k >> 1u; j > 0u; j >>= 1u) {
                if (thread < pairs) {
                    uint low = thread & (j - 1u);
                    uint lo = ((thread - low) << 1u) | low;
                    uint hi = lo | j;
                    uint ia = gs_idx[lo];
                    uint ib = gs_idx[hi];
                    bool forward = (lo & k) == 0u;
                    if (forward ? (ib < ia) : (ia < ib)) {
                        gs_idx[lo] = ib;
                        gs_idx[hi] = ia;
                    }
                }
                GroupMemoryBarrierWithGroupSync();
            }
        }
    }

    if (is_world) {
        uint* world_cells = push.copies + push.world_offset + WORLD_GRID_HEADER;
        if (thread == 0u) {
            world_cells[cell] = total;
        }
        uint out_base = WORLD_GRID_CELLS + cell * push.words;
        for (uint i = thread; i < total; i += GROUP) {
            world_cells[out_base + i] = gs_idx[i];
        }
    } else {
        if (thread == 0u) {
            push.clusters[group_id] = total;
        }
        uint out_base = clusters + group_id * push.words;
        for (uint i = thread; i < total; i += GROUP) {
            push.clusters[out_base + i] = gs_idx[i];
        }
    }
}
