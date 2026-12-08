// The vertex shader of a pass that draws over its whole target. Included where it's used, never
// compiled alone.

#pragma once

// A triangle over the viewport, from three vertices and no buffer: (-1, -1), (3, -1) and (-1, 3) in
// clip space.
[shader("vertex")]
float4 vertex_main(uint index: SV_VulkanVertexID) : SV_Position {
    float2 corner = float2((index << 1) & 2, index & 2);
    return float4(corner * 2.0 - 1.0, 0.0, 1.0);
}
