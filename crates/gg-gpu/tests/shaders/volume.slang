// Writes each slice of a volume its index in a compute pass, and draws what the volume holds at a
// point over the viewport, so that a test can read back what the GPU makes of 3D storage images:
// written through a storage slot, sampled through a texture slot, filtered between slices.

[[vk::binding(0, 0)]] Texture3D volumes[];
[[vk::binding(1, 0)]] SamplerState samplers[];
[[vk::binding(2, 0)]] [format("rgba16f")] RWTexture3D<float4> storage[];

// How many slices deep the test's volume is: what a slice's index is divided by when drawn.
static const float SLICES = 8.0;

struct Push {
    // Filling: the volume's storage slot. Drawing: its texture slot.
    uint image;
    // Drawing: the sampler's index.
    uint sampler;
    uint2 unused;
    // Filling: the volume's texels across, down and deep. Drawing: the point sampled, 0 to 1 each
    // way.
    float4 at;
};
[[vk::push_constant]] ConstantBuffer<Push> push;

[shader("compute")]
[numthreads(4, 4, 4)]
void fill_main(uint3 id: SV_DispatchThreadID) {
    if (any(float3(id) >= push.at.xyz)) {
        return;
    }
    storage[push.image][id] = float4(float(id.z), 0.0, 0.0, 1.0);
}

[shader("vertex")]
float4 vertex_main(uint index: SV_VulkanVertexID) : SV_Position {
    // One triangle that covers clip space.
    float2 corner = float2(float((index << 1) & 2), float(index & 2));
    return float4(corner * 2.0 - 1.0, 0.0, 1.0);
}

[shader("fragment")]
float4 fragment_main() : SV_Target0 {
    float slice = volumes[push.image].SampleLevel(samplers[push.sampler], push.at.xyz, 0.0).r;
    return float4(slice / SLICES, 0.0, 0.0, 1.0);
}
