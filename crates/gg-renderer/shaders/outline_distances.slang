// The outline's first pass, a pixel a thread, before outline.slang: into an image of scalars, each
// pixel's distance along its row, within a reach, to the nearest pixel that what's outlined covers.
// What's outlined drew alone, and covers a pixel where it left depth or an ID. Euclidean distance
// separates, so the second pass finishes it over the rows.
//
// A workgroup takes 64 pixels of 4 rows. Each pixel is read once and shared through groupshared
// memory with the `reach` pixels either side: about 1 + 2 * reach / 64 reads a pixel instead of
// 1 + 2 * reach.
//
// `Push` matches `DistancePush` in src/view.rs field for field.

[[vk::binding(0, 0)]] Texture2D<float> depths[];
[[vk::binding(0, 0)]] Texture2D<uint2> ids[];
[[vk::binding(2, 0)]] [format("r32f")] RWTexture2DArray<float> scalars[];

// Pixels across and down a workgroup: `GROUP_X` and `GROUP_Y` in src/view.rs.
static const uint GROUP_X = 64;
static const uint GROUP_Y = 4;
// The largest reach: `MAX_REACH` in src/view.rs.
static const uint MAX_REACH = 17;

struct Push {
    // The view's, in pixels.
    uint2 size;
    // What's outlined's depth, cleared to 0, and its IDs, 0 for none (bindless textures).
    uint depth;
    uint ids;
    // The target (a bindless storage image).
    uint target;
    // How far along a row a pixel looks, in pixels, from 1 to MAX_REACH.
    uint reach;
};
[[vk::push_constant]] ConstantBuffer<Push> push;

// Whether each pixel of the workgroup's rows, and `reach` past their ends, is covered.
groupshared uint covered[GROUP_Y][GROUP_X + 2 * MAX_REACH];

// Whether what's outlined covers the pixel at `at`; none outside the view is.
bool is_covered(int2 at) {
    if (any(at < 0) || any(at >= int2(push.size))) {
        return false;
    }
    if (depths[push.depth].Load(int3(at, 0)) > 0.0) {
        return true;
    }
    return push.ids != 0 && any(ids[push.ids].Load(int3(at, 0)) != 0);
}

[shader("compute")]
[numthreads(GROUP_X, GROUP_Y, 1)]
void distances_main(uint3 pixel: SV_DispatchThreadID, uint3 local: SV_GroupThreadID) {
    int reach = int(push.reach);
    // Slot s of a row holds the pixel s - reach from the workgroup's first. A thread fills its own
    // pixel's slot and, the halo being under 64 pixels, at most one more.
    int first = int(pixel.x - local.x) - reach;
    int slot = int(local.x);
    covered[local.y][slot] = is_covered(int2(first + slot, pixel.y)) ? 1 : 0;
    slot += GROUP_X;
    if (slot < GROUP_X + 2 * reach) {
        covered[local.y][slot] = is_covered(int2(first + slot, pixel.y)) ? 1 : 0;
    }
    GroupMemoryBarrierWithGroupSync();
    if (any(pixel.xy >= push.size)) {
        return;
    }
    // Past the reach, which the second pass reads as no pixel along the row.
    float nearest = float(reach + 1);
    int middle = int(local.x) + reach;
    for (int away = 0; away <= reach; away++) {
        if (covered[local.y][middle - away] != 0 || covered[local.y][middle + away] != 0) {
            nearest = float(away);
            break;
        }
    }
    scalars[push.target][uint3(pixel.xy, 0)] = nearest;
}
