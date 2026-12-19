// Culls the meshlets of the instances cull.slang kept, of runs drawn by meshlets, for each view
// that draws them. A meshlet of its instance's level is kept where:
// - its sphere, placed by the instance's transform, reaches inside every plane of the view, and
//   is over a tile the view draws, for a cascade drawing only some of its map's (`over_tiles`);
// - for a run drawing fronts alone, of an instance whose transform keeps angles, the view sees its
//   triangles' fronts, by their cone;
// - in the game's view's second pass, the depth pyramid doesn't hide it. The first pass runs
//   before the pyramid is built.
// Each is written into its run's draw in the view, as its instance's place among the run's kept
// instances and its index in its mesh, for model.slang's `meshlet_vertex_main` and `mesh_main`.
// The game's view counts their triangles.
//
// A workgroup takes blocks of a run's instances in turn, as cull.slang's passes do, and their
// meshlets a thread each. Each round's kept meshlets are placed by a group count, then by one
// atomic add to the run's draw. Every array is reached through a push-constant pointer, indexed, as
// in cull.slang. `Push` matches `MeshletPush` in src/mesh/cull.rs field for field.

#include "culling.slang"

// Workgroups across a mesh shader's draw of meshlets, rows as needed: `MESHLET_ACROSS` in
// src/mesh/cull.rs, `ACROSS` in model.slang.
static const uint ACROSS = 32768;

// How near a transform's axes must be to one length and right angles, as a fraction of the
// longest's square, for a meshlet's cone to turn with it: a rotation, mirror or uniform scale.
static const float SIMILAR = 1e-3;

// `MeshletBounds` in src/packed.rs, in the renderer's table.
struct MeshletBounds {
    float3 center;
    float radius;
    // Its cone's axis's X, Y and Z, then its cutoff, a signed byte each, X lowest.
    uint cone;
    uint triangles;
};

struct Push {
    Run* runs;
    // Each block's run, and its first instance in the run.
    uint2* blocks;
    Level* levels;
    // By the group's Y.
    View* views;
    // The frame's instances' transforms, as gather.slang gathered them.
    float4x4* transforms;
    // The scratch, as cull.slang left it: each view's codes and its blocks' levels.
    uint* scratch;
    // What the game's view drew, as cull.slang counts it.
    uint* counts;
    // The game's view's depth pyramid, for `KEEP_UNHIDDEN`.
    float* pyramid;
    // The renderer's table of meshlets' bounds, each run's mesh's from its `meshlets`.
    MeshletBounds* bounds;
    // The culling's commands, as words: each view's meshlets where its `meshlets` says.
    uint* commands;
    // Each meshlet view's culled triangle indices, when drawing meshlets through vertex shaders.
    uint* indices;
    uint run_count;
    uint block_count;
    uint instances;
    uint unused;
};
[[vk::push_constant]] ConstantBuffer<Push> push;

// Phase A: surviving instances in the block, and inclusive prefix sum of their meshlet counts.
groupshared uint gs_place_cones[BLOCK];
groupshared uint gs_mfirst[BLOCK];
groupshared float gs_grown[BLOCK];
groupshared uint gs_prefix[BLOCK];
// Phase B: round scan of kept meshlets and triangles, plus surviving meshlets' index emission.
groupshared uint2 gs_scan[BLOCK];
groupshared uint gs_tri_scan[BLOCK];
groupshared uint gs_round_first;
groupshared uint gs_round_tri_first;
groupshared uint gs_kept_id[BLOCK];
groupshared uint gs_kept_meshlet[BLOCK];
groupshared uint gs_kept_tri_off[BLOCK];
groupshared uint gs_kept_tri_cnt[BLOCK];
groupshared uint gs_owner[BLOCK];

// Whether `view` sees only the backs of a meshlet's triangles, by its sphere in the world and its
// `cone` in mesh space, of an instance whose `transform` keeps angles: meshoptimizer's sphere and
// cone test without the apex (`meshopt_computeClusterBounds`). A cone of no axis faces every way.
bool faces_away(View view, float4x4 transform, float3 center, float radius, uint cone) {
    float3 axis = float3(int(cone << 24) >> 24, int(cone << 16) >> 24, int(cone << 8) >> 24);
    float cutoff = float(int(cone) >> 24) / 127.0;
    float3 turned = mul((float3x3)transform, axis / 127.0);
    float turned_length = length(turned);
    if (!(turned_length > 0.0)) {
        return false;
    }
    turned /= turned_length;
    if (view.eye.w != 0.0) {
        float3 d = center - view.eye.xyz;
        return dot(d, turned) >= cutoff * length(d) + radius;
    }
    return dot(view.eye.xyz, turned) >= cutoff;
}

// For each block of each view (the group's Y): the kept instances' meshlets culled across
// multi-instance rounds, written into the run's draw and (without mesh shaders) packed indices.
[shader("compute")]
[numthreads(BLOCK, 1, 1)]
void meshlets_main(uint3 group: SV_GroupID, uint3 thread: SV_GroupThreadID) {
    View view = push.views[group.y];
    uint codes = codes_at(view.slot);
    uint block_levels = block_levels_at(view.slot);
    bool is_counted = counted(view);
    bool indexed = view.meshlet_indices != NO_MESHLETS;
    uint t = thread.x;
    // Uniform across the group, so every thread reaches each barrier.
    for (uint block = group.x; block < push.block_count; block += groups()) {
        uint2 at = push.blocks[block];
        Run run = push.runs[at.x];
        if (run.meshlets == NO_MESHLETS || skips(view, run)) {
            continue;
        }
        uint record = view.meshlets + run.meshlet_draw;
        // Phase A: load one instance per thread and prefix-sum its level's meshlet count.
        uint i = at.y + t;
        uint m_count = 0;
        uint m_first = 0;
        uint place_cones = 0;
        float grown = 0.0;
        if (i < run.count) {
            uint code = push.scratch[codes + run.output + i];
            if (code != CULLED) {
                uint l = code & 0xFF;
                uint place = push.scratch[block_levels + block * MAX_LEVELS + l] + (code >> 8);
                // Within the run's room, as write_main keeps it.
                if (place < run.count) {
                    Level level = push.levels[run.levels + l];
                    float4x4 transform = push.transforms[run.first + i];
                    float3x3 columns = transpose((float3x3)transform);
                    float3 x = columns[0];
                    float3 y = columns[1];
                    float3 z = columns[2];
                    grown = stretch(x, y, z);
                    float3 lengths = float3(dot(x, x), dot(y, y), dot(z, z));
                    float longest = max(lengths.x, max(lengths.y, lengths.z));
                    float shortest = min(lengths.x, min(lengths.y, lengths.z));
                    float skew = max(abs(dot(x, y)), max(abs(dot(x, z)), abs(dot(y, z))));
                    bool cones = run.cones != 0 && shortest >= longest * (1.0 - SIMILAR)
                        && skew <= longest * SIMILAR;
                    m_first = level.meshlet_first;
                    m_count = level.meshlet_count;
                    place_cones = (cones ? 0x80000000u : 0u) | place;
                }
            }
        }
        gs_place_cones[t] = place_cones;
        gs_mfirst[t] = m_first;
        gs_grown[t] = grown;
        gs_prefix[t] = m_count;
        GroupMemoryBarrierWithGroupSync();
        for (uint offset = 1; offset < BLOCK; offset <<= 1) {
            uint before = t >= offset ? gs_prefix[t - offset] : 0;
            GroupMemoryBarrierWithGroupSync();
            gs_prefix[t] += before;
            GroupMemoryBarrierWithGroupSync();
        }
        uint total_meshlets = gs_prefix[BLOCK - 1];
        if (total_meshlets == 0) {
            // Wait for every thread to read `gs_prefix[BLOCK - 1]` before the next block writes it.
            GroupMemoryBarrierWithGroupSync();
            continue;
        }
        // Phase B: cull up to 64 meshlets per round across all surviving instances in the block.
        for (uint round_start = 0; round_start < total_meshlets; round_start += BLOCK) {
            uint g = round_start + t;
            bool keep = false;
            uint triangles = 0;
            uint place = 0;
            uint meshlet_idx = 0;
            if (g < total_meshlets) {
                // Exact 6-step branchless binary search for the instance `k` owning meshlet `g`.
                uint k = 0;
                if (gs_prefix[k + 31] <= g) k += 32;
                if (gs_prefix[k + 15] <= g) k += 16;
                if (gs_prefix[k + 7] <= g) k += 8;
                if (gs_prefix[k + 3] <= g) k += 4;
                if (gs_prefix[k + 1] <= g) k += 2;
                if (gs_prefix[k] <= g) k += 1;
                uint local_m = g - (k == 0 ? 0 : gs_prefix[k - 1]);
                meshlet_idx = gs_mfirst[k] + local_m;
                uint packed_pc = gs_place_cones[k];
                place = packed_pc & 0x7FFFFFFFu;
                bool cones = (packed_pc & 0x80000000u) != 0;
                float inst_grown = gs_grown[k];
                float4x4 transform = push.transforms[run.first + at.y + k];
                MeshletBounds bounds = push.bounds[run.meshlets + meshlet_idx];
                float3 center = mul(transform, float4(bounds.center, 1.0)).xyz;
                float radius = bounds.radius * inst_grown;
                keep = reaches(view, center, radius) && over_tiles(view, center, radius);
                if (keep && cones) {
                    keep = !faces_away(view, transform, center, radius, bounds.cone);
                }
                if (keep && view.keep == KEEP_UNHIDDEN) {
                    keep = !hides(view, center, radius);
                }
                triangles = bounds.triangles;
            }
            uint2 val = keep ? uint2(1, triangles) : uint2(0, 0);
            gs_scan[t] = val;
            GroupMemoryBarrierWithGroupSync();
            for (uint offset = 1; offset < BLOCK; offset <<= 1) {
                uint2 before = t >= offset ? gs_scan[t - offset] : uint2(0, 0);
                GroupMemoryBarrierWithGroupSync();
                gs_scan[t] += before;
                GroupMemoryBarrierWithGroupSync();
            }
            uint slot = gs_scan[t].x - val.x;
            uint round_kept = gs_scan[BLOCK - 1].x;
            uint round_triangles = gs_scan[BLOCK - 1].y;
            if (round_kept > 0) {
                if (t == 0) {
                    // Those past the draw's room are dropped; the drawn count still takes them in,
                    // as a diagnostic.
                    uint kept;
                    InterlockedAdd(push.commands[record + 7], round_kept, kept);
                    gs_round_first = kept;
                    if (!indexed) {
                        uint drawn = min(kept + round_kept, run.meshlet_room);
                        InterlockedMax(push.commands[record + 1], drawn);
                        InterlockedMax(push.commands[record + 4], min(drawn, ACROSS));
                        InterlockedMax(push.commands[record + 5], (drawn + ACROSS - 1) / ACROSS);
                    }
                    if (is_counted) {
                        add_wide(2, round_triangles);
                    }
                }
                GroupMemoryBarrierWithGroupSync();
                uint round_first = gs_round_first;
                bool survives = keep && round_first + slot < run.meshlet_room;
                if (survives) {
                    uint entry = record + 8 + 2 * (round_first + slot);
                    push.commands[entry] = place;
                    push.commands[entry + 1] = meshlet_idx;
                }
                if (indexed) {
                    uint tri_val = survives ? triangles : 0;
                    gs_tri_scan[t] = tri_val;
                    GroupMemoryBarrierWithGroupSync();
                    for (uint offset = 1; offset < BLOCK; offset <<= 1) {
                        uint before = t >= offset ? gs_tri_scan[t - offset] : 0;
                        GroupMemoryBarrierWithGroupSync();
                        gs_tri_scan[t] += before;
                        GroupMemoryBarrierWithGroupSync();
                    }
                    uint tri_slot = gs_tri_scan[t] - tri_val;
                    uint surviving_tris = gs_tri_scan[BLOCK - 1];
                    uint surviving_count = min(
                        round_kept,
                        run.meshlet_room > round_first ? run.meshlet_room - round_first : 0);
                    if (surviving_tris > 0) {
                        uint tri_room = run.index_room / 3;
                        if (t == 0) {
                            uint tri_first;
                            InterlockedAdd(push.commands[record + 5], surviving_tris, tri_first);
                            gs_round_tri_first = tri_first;
                            InterlockedMax(
                                push.commands[record + 0],
                                min(tri_first + surviving_tris, tri_room) * 3);
                        }
                        if (survives) {
                            gs_kept_id[slot] = round_first + slot;
                            gs_kept_meshlet[slot] = meshlet_idx;
                            gs_kept_tri_off[slot] = tri_slot;
                            gs_kept_tri_cnt[slot] = triangles;
                        }
                        GroupMemoryBarrierWithGroupSync();
                        uint round_tri_first = gs_round_tri_first;
                        for (uint s = 0; s < surviving_count; s++) {
                            uint tri_off = round_tri_first + gs_kept_tri_off[s];
                            if (tri_off >= tri_room) {
                                continue;
                            }
                            uint emit_tris = min(gs_kept_tri_cnt[s], tri_room - tri_off);
                            uint m_id = gs_kept_meshlet[s];
                            uint* mesh = bit_cast<uint*>(run.vertices);
                            uint meshlets_at = mesh[8];
                            uint triangles_at = mesh[10];
                            uint first_triangle = mesh[meshlets_at + m_id * 4 + 2];
                            gs_owner[t] = 0x7Fu;
                            GroupMemoryBarrierWithGroupSync();
                            for (uint tri = t; tri < emit_tris; tri += BLOCK) {
                                uint byte = first_triangle + 3 * tri;
                                uint c0 =
                                    (mesh[triangles_at + byte / 4] >> ((byte & 3) * 8)) & 0xFF;
                                InterlockedMin(gs_owner[c0], tri);
                            }
                            GroupMemoryBarrierWithGroupSync();
                            uint out_base = view.meshlet_indices + run.index_first + tri_off * 3;
                            uint kept_bits = gs_kept_id[s] << 13;
                            for (uint tri = t; tri < emit_tris; tri += BLOCK) {
                                uint byte = first_triangle + 3 * tri;
                                uint c0 =
                                    (mesh[triangles_at + byte / 4] >> ((byte & 3) * 8)) & 0xFF;
                                uint c1 = (mesh[triangles_at + (byte + 1) / 4]
                                           >> (((byte + 1) & 3) * 8))
                                    & 0xFF;
                                uint c2 = (mesh[triangles_at + (byte + 2) / 4]
                                           >> (((byte + 2) & 3) * 8))
                                    & 0xFF;
                                push.indices[out_base + 3 * tri + 0] = kept_bits | (tri << 6) | c0;
                                push.indices[out_base + 3 * tri + 1] =
                                    kept_bits | (gs_owner[c1] << 6) | c1;
                                push.indices[out_base + 3 * tri + 2] =
                                    kept_bits | (gs_owner[c2] << 6) | c2;
                            }
                            GroupMemoryBarrierWithGroupSync();
                        }
                    }
                }
            }
            // Before the next round or block overwrites shared memory.
            GroupMemoryBarrierWithGroupSync();
        }
    }
}
