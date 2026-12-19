// GPU culling of a frame's opaque runs, per view: the game's view's two passes and the shadow
// cascades the frame draws. An instance is kept if its bounding sphere reaches inside every plane of the view, at
// the level of detail `LodView` in src/mesh/draw.rs picks. Kept instances go into the view's
// arrays, by level in order, for the run's indirect draws, one per level. `Push` matches
// `CullPush` in src/mesh/cull.rs field for field; culling.slang holds what meshlets.slang shares.
//
// The game's view's first pass keeps what its second found unhidden last frame. The second keeps
// what the first didn't and the depth pyramid doesn't hide, and records what's unhidden for the
// next frame: what comes into view draws that frame. A cascade keeps all inside its planes, or,
// drawing only some of its map's tiles, what's over those (`over_tiles`): what holds still, for
// the map kept of it, or what moves, for the map with it drawn over.
// Unhidden is a word per instance in gathered order, kept from frame to frame. Instances coming or
// going earlier in that order shift it: the first pass then draws some hidden and leaves out some
// shown, which the second draws.
//
// Three passes, for the first pass's views, then, once the pyramid is built, the second's; views
// by the group's Y:
// - `choose_main`: each instance's level, and each block's count per level.
// - `offsets_main`: those summed per run into its commands and each block's place; and the draws
//   of runs drawn by meshlets, which meshlets.slang then culls.
// - `write_main`: each kept instance copied to its place.
//
// Each array is an indexed pointer from the push constants, each view's part an index: no pointer
// is held in buffer memory, nor offset and kept in a variable. AMD's driver (25.10.30.02)
// miscompiles both: it loaded a `uint*` read through a held address as its low word twice, and
// carried a pointer offset from a pushed one across a loop as another pushed one.

#include "culling.slang"

struct Push {
    Run* runs;
    // Each block's run and first instance in it.
    uint2* blocks;
    Level* levels;
    View* views;
    // As `gather.slang` gathered them, last frame's transforms `instances` past, and whether each
    // moves `params_words` past the parameters.
    float4x4* transforms;
    uint2* ids;
    uint* params;
    // Each view's kept instances, `instances` and `params_words` long, each run's at its `output`.
    // Past the views' transforms, last frame's of the game's view's, at `View::previous`.
    float4x4* kept_transforms;
    uint2* kept_ids;
    uint* kept_params;
    // Each view's, `run_count * MAX_LEVELS`. Then each view's meshlets at its `meshlets`, in words:
    // per run an eight-word draw, then its kept meshlets, two words each.
    Command* commands;
    // Whether each instance was unhidden, `instances` long, then per view what `codes_at` and
    // `block_levels_at` place.
    uint* scratch;
    // Drawn in the game's view: draws with an instance, instances, then triangles as a 64-bit
    // count, low word first.
    uint* counts;
    // For `KEEP_UNHIDDEN`: the game's view's, as `pyramid.slang` builds it.
    float* pyramid;
    uint run_count;
    uint block_count;
    // The runs' instances and parameter words.
    uint instances;
    uint params_words;
};
[[vk::push_constant]] ConstantBuffer<Push> push;

// Per level, 8 bits each, four to a word: a level keeps at most the block's 64.
groupshared uint2 sums[BLOCK];
// Parallel reduction and exclusive scan of a run's block counts in `offsets_main`.
groupshared uint offset_scan[BLOCK];
groupshared uint level_totals[MAX_LEVELS];
groupshared uint level_starts[MAX_LEVELS];

// The level `view` draws the instance at, or `CULLED`. `KEEP_UNHIDDEN` also records whether it's
// unhidden, for the next frame.
uint choose(Run run, View view, float4x4 transform, uint gathered) {
    float3x3 columns = transpose((float3x3)transform);
    float3 x = columns[0];
    float3 y = columns[1];
    float3 z = columns[2];
    float3 lengths = float3(dot(x, x), dot(y, y), dot(z, z));
    float3 center = mul(transform, float4(run.sphere.xyz, 1.0)).xyz;
    bool inside = true;
    bool hidden = false;
    if (!isinf(run.sphere.w)) {
        // Grown by the transform's most stretch.
        float radius = run.sphere.w * stretch(x, y, z);
        inside = radius >= view.least && reaches(view, center, radius)
            && over_tiles(view, center, radius);
        if (inside && view.keep == KEEP_UNHIDDEN) {
            hidden = hides(view, center, radius);
        }
    }
    if (view.keep == KEEP_STILL || view.keep == KEEP_MOVING) {
        bool moves = run.moving == MOVES_ALL
            || (run.moving == MOVES_SOME && push.params[push.params_words + gathered] != 0);
        if (moves != (view.keep == KEEP_MOVING)) {
            return CULLED;
        }
    }
    if (view.keep == KEEP_UNHIDDEN) {
        push.scratch[gathered] = inside && !hidden ? 1 : 0;
    }
    if (!inside) {
        return CULLED;
    }
    if (view.keep == KEEP_SHOWN && push.scratch[gathered] == 0) {
        return CULLED;
    }
    if (view.keep == KEEP_UNHIDDEN
        && (hidden || push.scratch[codes_at(FIRST) + gathered] != CULLED)) {
        return CULLED;
    }
    if (run.level_count == 1) {
        return 0;
    }
    // As `LodView::level`: the coarsest level whose scaled error spans at most a pixel at the
    // sphere's nearest; the finest if it reaches the camera's plane, or on NaN.
    float scale = sqrt(max(lengths.x, max(lengths.y, lengths.z)));
    float w = dot(view.w.xyz, center) + view.w.w;
    float near = w - run.sphere.w * scale * view.w_slope;
    if (!(near > 0.0)) {
        return 0;
    }
    float allowed = LOD_ERROR_PIXELS * near / (scale * view.pixels_per_unit);
    // A cascade or cover never picks a finer level than the game's view does: a finer caster's
    // surface bulges past a coarser receiver's chords and self-shadows it. `push.views[FIRST]` is
    // the game's view whenever `!counted(view)` runs (the second pass offsets `push.views` to
    // itself, and is counted).
    if (!counted(view)) {
        View main = push.views[FIRST];
        float main_w = dot(main.w.xyz, center) + main.w.w;
        float main_near = main_w - run.sphere.w * scale * main.w_slope;
        if (main_near > 0.0 && main.pixels_per_unit > 0.0) {
            float main_allowed = LOD_ERROR_PIXELS * main_near / (scale * main.pixels_per_unit);
            if (main_allowed > allowed) {
                allowed = main_allowed;
            }
        }
    }
    uint level = 0;
    for (uint i = 0; i < run.level_count; i++) {
        if (push.levels[run.levels + i].error <= allowed) {
            level = i;
        }
    }
    return level;
}

// Each instance's code, as `codes_at` says, and the block's count per level.
[shader("compute")]
[numthreads(BLOCK, 1, 1)]
void choose_main(uint3 group: SV_GroupID, uint3 thread: SV_GroupThreadID) {
    View view = push.views[group.y];
    uint codes = codes_at(view.slot);
    uint block_levels = block_levels_at(view.slot);
    if (view.slot == FIRST && group.x == 0 && thread.x < 4) {
        // `offsets_main` counts into these in both passes.
        push.counts[thread.x] = 0;
    }
    // Uniform across the group, so every thread reaches each barrier.
    for (uint block = group.x; block < push.block_count; block += groups()) {
        uint2 at = push.blocks[block];
        Run run = push.runs[at.x];
        if (skips(view, run)) {
            continue;
        }
        uint i = at.y + thread.x;
        uint level = CULLED;
        if (i < run.count) {
            level = choose(run, view, push.transforms[run.first + i], run.output + i);
        }
        uint2 one = uint2(0, 0);
        if (level != CULLED) {
            uint bit = 1u << ((level & 3) * 8);
            one = level < 4 ? uint2(bit, 0) : uint2(0, bit);
        }
        // An inclusive Hillis and Steele scan.
        sums[thread.x] = one;
        GroupMemoryBarrierWithGroupSync();
        for (uint offset = 1; offset < BLOCK; offset <<= 1) {
            uint2 before = thread.x >= offset ? sums[thread.x - offset] : uint2(0, 0);
            GroupMemoryBarrierWithGroupSync();
            sums[thread.x] += before;
            GroupMemoryBarrierWithGroupSync();
        }
        if (i < run.count) {
            uint code = CULLED;
            if (level != CULLED) {
                uint2 earlier = sums[thread.x] - one;
                uint word = level < 4 ? earlier.x : earlier.y;
                code = level | ((word >> ((level & 3) * 8)) & 0xFF) << 8;
            }
            push.scratch[codes + run.output + i] = code;
        }
        if (thread.x < run.level_count) {
            uint2 total = sums[BLOCK - 1];
            uint word = thread.x < 4 ? total.x : total.y;
            push.scratch[block_levels + block * MAX_LEVELS + thread.x] =
                (word >> ((thread.x & 3) * 8)) & 0xFF;
        }
        // Before the next block's scan overwrites this one's.
        GroupMemoryBarrierWithGroupSync();
    }
}

// A workgroup per run (grid-strided past `MOST_GROUPS`); each level's place in the run's room
// follows the last's.
[shader("compute")]
[numthreads(BLOCK, 1, 1)]
void offsets_main(uint3 group: SV_GroupID, uint3 thread: SV_GroupThreadID) {
    View view = push.views[group.y];
    // Only the game's view's passes count.
    bool is_counted = counted(view);
    uint block_levels = block_levels_at(view.slot);
    uint commands = view.slot * push.run_count * MAX_LEVELS;
    uint run_groups = min(push.run_count, MOST_GROUPS);
    // Uniform across the group, so every thread reaches each barrier.
    for (uint r = group.x; r < push.run_count; r += run_groups) {
        Run run = push.runs[r];
        // A run the view skips keeps nothing, and `choose_main` left its blocks alone.
        bool skipped = skips(view, run);
        // Pass 1: reduce block counts per level across the workgroup.
        for (uint l = 0; l < run.level_count; l++) {
            uint sum = 0;
            if (!skipped) {
                for (uint b = thread.x; b < run.block_count; b += BLOCK) {
                    sum += push.scratch[block_levels + (run.blocks + b) * MAX_LEVELS + l];
                }
            }
            offset_scan[thread.x] = sum;
            GroupMemoryBarrierWithGroupSync();
            for (uint stride = BLOCK >> 1; stride > 0; stride >>= 1) {
                if (thread.x < stride) {
                    offset_scan[thread.x] += offset_scan[thread.x + stride];
                }
                GroupMemoryBarrierWithGroupSync();
            }
            if (thread.x == 0) {
                level_totals[l] = offset_scan[0];
            }
            GroupMemoryBarrierWithGroupSync();
        }
        if (thread.x == 0) {
            uint start = 0;
            uint draws = 0;
            uint instances = 0;
            // `meshlets_main` counts the triangles of runs drawn by meshlets. A view culling no
            // meshlets draws every run by indices.
            bool by_meshlets = run.meshlets != NO_MESHLETS && view.meshlets != NO_MESHLETS;
            for (uint l = 0; l < run.level_count; l++) {
                uint total = level_totals[l];
                level_starts[l] = start;
                start += total;
                Level level = push.levels[run.levels + l];
                Command command = { level.count, total, level.start, 0, level_starts[l] };
                push.commands[commands + run.commands + l] = command;
                if (is_counted && total > 0) {
                    draws += 1;
                    instances += total;
                    if (!by_meshlets) {
                        add_wide(2, total * (level.count / 3));
                    }
                }
            }
            if (by_meshlets) {
                // Its meshlet draw, which `meshlets_main` fills: either a
                // `VkDrawIndexedIndirectCommand` (words 0..5) plus triangle counter (word 5) and
                // kept count (word 7), or a `VkDrawMeshTasksIndirectCommandEXT` (words 4..7) with
                // drawn count (word 1) and kept count (word 7).
                uint record = view.meshlets + run.meshlet_draw;
                if (view.meshlet_indices != NO_MESHLETS) {
                    ((uint*)push.commands)[record + 0] = 0;
                    ((uint*)push.commands)[record + 1] = 1;
                    ((uint*)push.commands)[record + 2] = view.meshlet_indices + run.index_first;
                    ((uint*)push.commands)[record + 3] = 0;
                    ((uint*)push.commands)[record + 4] = 0;
                    ((uint*)push.commands)[record + 5] = 0;
                    ((uint*)push.commands)[record + 6] = 0;
                    ((uint*)push.commands)[record + 7] = 0;
                } else {
                    ((uint*)push.commands)[record + 0] = 0;
                    ((uint*)push.commands)[record + 1] = 0;
                    ((uint*)push.commands)[record + 2] = 0;
                    ((uint*)push.commands)[record + 3] = 0;
                    ((uint*)push.commands)[record + 4] = 0;
                    ((uint*)push.commands)[record + 5] = 0;
                    ((uint*)push.commands)[record + 6] = 1;
                    ((uint*)push.commands)[record + 7] = 0;
                }
            }
            if (is_counted) {
                InterlockedAdd(push.counts[0], draws);
                InterlockedAdd(push.counts[1], instances);
            }
        }
        GroupMemoryBarrierWithGroupSync();
        // Pass 2: chunked parallel exclusive prefix scan of block counts per level.
        if (!skipped) {
            for (uint l = 0; l < run.level_count; l++) {
                uint base_offset = level_starts[l];
                for (uint chunk = 0; chunk < run.block_count; chunk += BLOCK) {
                    uint b = chunk + thread.x;
                    uint val = b < run.block_count
                        ? push.scratch[block_levels + (run.blocks + b) * MAX_LEVELS + l]
                        : 0;
                    offset_scan[thread.x] = val;
                    GroupMemoryBarrierWithGroupSync();
                    for (uint offset = 1; offset < BLOCK; offset <<= 1) {
                        uint before = thread.x >= offset ? offset_scan[thread.x - offset] : 0;
                        GroupMemoryBarrierWithGroupSync();
                        offset_scan[thread.x] += before;
                        GroupMemoryBarrierWithGroupSync();
                    }
                    if (b < run.block_count) {
                        push.scratch[block_levels + (run.blocks + b) * MAX_LEVELS + l] =
                            base_offset + (offset_scan[thread.x] - val);
                    }
                    base_offset += offset_scan[BLOCK - 1];
                    GroupMemoryBarrierWithGroupSync();
                }
            }
        }
    }
}

[shader("compute")]
[numthreads(BLOCK, 1, 1)]
void write_main(uint3 group: SV_GroupID, uint3 thread: SV_GroupThreadID) {
    View view = push.views[group.y];
    uint codes = codes_at(view.slot);
    uint block_levels = block_levels_at(view.slot);
    uint kept = view.slot * push.instances;
    uint kept_params = view.slot * push.params_words;
    for (uint block = group.x; block < push.block_count; block += groups()) {
        uint2 at = push.blocks[block];
        Run run = push.runs[at.x];
        uint i = at.y + thread.x;
        if (i >= run.count || skips(view, run)) {
            continue;
        }
        uint code = push.scratch[codes + run.output + i];
        if (code == CULLED) {
            continue;
        }
        uint place = push.scratch[block_levels + block * MAX_LEVELS + (code & 0xFF)] + (code >> 8);
        // Within the run's room, whatever `offsets_main` placed: past it, a write could leave the
        // view's arrays.
        if (place >= run.count) {
            continue;
        }
        uint from = run.first + i;
        push.kept_transforms[kept + run.output + place] = push.transforms[from];
        if (view.previous != NO_PREVIOUS) {
            push.kept_transforms[view.previous * push.instances + run.output + place] =
                push.transforms[push.instances + from];
        }
        push.kept_ids[kept + run.output + place] = push.ids[from];
        for (uint w = 0; w < run.params_words; w++) {
            push.kept_params[kept_params + run.params_output + place * run.params_words + w] =
                push.params[run.params + i * run.params_words + w];
        }
    }
}
