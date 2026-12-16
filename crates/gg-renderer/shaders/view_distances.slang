// The view's distances, a pixel a thread, after what's opaque draws: how far ahead of the viewpoint,
// along the view, what's opaque is at each pixel, from the view's depth. Soft particles fade by them
// (particles.slang), because no pass samples the depth it tests. Where depth is 0, nothing opaque
// is there. `DistancesPush` matches the one in src/particles.rs field for field.

[[vk::binding(0, 0)]] Texture2D<float> depths[];
[[vk::binding(2, 0)]] [format("r32f")] RWTexture2DArray<float> scalars[];

struct DistancesPush {
    // The view's drawn size in pixels.
    uint2 size;
    // Its depth, a bindless texture, and the distances, a bindless storage image.
    uint depth;
    uint target;
    // a and b, the projection's third row's Z and W, then c and e, its fourth's. Depth d is
    // (a z + b) / (c z + e) of view-space z, the distance ahead negated: reversed and infinite for a
    // perspective, linear for an orthographic projection. So the distance is (e d - b) / (c d - a).
    float4 rows;
};
[[vk::push_constant]] ConstantBuffer<DistancesPush> push;

// How many pixels across and down a workgroup takes: `DISTANCES_GROUP` in src/particles.rs.
static const uint GROUP = 8;

// Where nothing opaque is: the largest float, so every particle there shows whole.
static const float NOTHING = asfloat(0x7F7FFFFFu);

[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void distances_main(uint3 pixel: SV_DispatchThreadID) {
    if (any(pixel.xy >= push.size)) {
        return;
    }
    float depth = depths[push.depth].Load(int3(int2(pixel.xy), 0));
    float ahead = NOTHING;
    if (depth > 0.0) {
        float4 rows = push.rows;
        ahead = (rows.w * depth - rows.y) / (rows.z * depth - rows.x);
    }
    scalars[push.target][uint3(pixel.xy, 0)] = ahead;
}
