// Fits skinned meshes' hierarchies round their vertices as skin.slang has just moved them, for rays
// that walk them (trace.slang's `Walked`). gg-bvh builds a mesh's hierarchy once, over the mesh as
// bound. A pose keeps its tree, and moves its triangles and its boxes.
//
// `pose_triangles_main` writes the triangles, a thread each. Then `pose_nodes_main` writes the nodes,
// a level a dispatch from the deepest up, as a node's boxes are round its children's. `PosePush`
// matches its namesake in src/skin.rs byte for byte.

#include "shading.slang"

// `Node4` and `MeshTriangle` in trace.slang, as words.
struct Node {
    uint4 x;
    uint4 y;
    uint4 z;
    uint4 links;
};
static const uint TRIANGLE_WORDS = 6;

// gg-bvh's `LEAF` and `EMPTY`.
static const uint LEAF = 0x80000000u;
static const uint EMPTY = 0xFFFFFFFFu;

struct PosePush {
    // The hierarchy over the mesh as bound: its nodes, each level's before the next's, and its
    // triangles in its leaves' order.
    Node* nodes;
    uint* triangles;
    // The mesh's level 0's indices, and its vertices as skinned, its header first.
    uint* indices;
    PackedVertex* vertices;
    // Where rays walk it.
    Node* posed_nodes;
    uint* posed_triangles;
    // The triangles or nodes this dispatch writes.
    uint first;
    uint count;
};
[[vk::push_constant]] ConstantBuffer<PosePush> push;

[shader("compute")]
[numthreads(64, 1, 1)]
void pose_triangles_main(uint3 thread: SV_DispatchThreadID) {
    if (thread.x >= push.count) {
        return;
    }
    uint at = (push.first + thread.x) * TRIANGLE_WORDS;
    uint number = push.triangles[at + 5];
    uint2 a = halves_of(push.indices[3 * number]);
    uint2 b = halves_of(push.indices[3 * number + 1]);
    uint2 c = halves_of(push.indices[3 * number + 2]);
    push.posed_triangles[at] = a.x;
    push.posed_triangles[at + 1] = a.y | (b.x << 16);
    push.posed_triangles[at + 2] = (b.x >> 16) | (b.y << 16);
    push.posed_triangles[at + 3] = c.x;
    push.posed_triangles[at + 4] = c.y;
    push.posed_triangles[at + 5] = number;
}

// Vertex `index`'s position, in counts: X and Y in one word's halves, and Z.
uint2 halves_of(uint index) {
    PackedVertex vertex = push.vertices[HEADER + index];
    return uint2(vertex.position_xy, vertex.position_z_sign & 0xFFFF);
}

// Grows the box of `least` and `most` to hold the counts `least_too` and `most_too`.
void hold(inout uint3 least, inout uint3 most, uint3 least_too, uint3 most_too) {
    least = min(least, least_too);
    most = max(most, most_too);
}

[shader("compute")]
[numthreads(64, 1, 1)]
void pose_nodes_main(uint3 thread: SV_DispatchThreadID) {
    if (thread.x >= push.count) {
        return;
    }
    uint at = push.first + thread.x;
    uint4 links = push.nodes[at].links;
    uint* out = (uint*)(push.posed_nodes + at);
    for (uint slot = 0; slot < 4; slot++) {
        uint link = links[slot];
        uint3 least = uint3(0xFFFF);
        uint3 most = uint3(0);
        if (link == EMPTY) {
            least = uint3(0);
        } else if ((link & LEAF) != 0) {
            uint first = link & 0x0FFFFFFF;
            uint held = ((link >> 28) & 7) + 1;
            for (uint i = 0; i < held; i++) {
                uint* triangle = push.posed_triangles + (first + i) * TRIANGLE_WORDS;
                uint a_xy = triangle[0];
                uint a_z_b_x = triangle[1];
                uint b_yz = triangle[2];
                uint c_xy = triangle[3];
                uint3 a = uint3(a_xy & 0xFFFF, a_xy >> 16, a_z_b_x & 0xFFFF);
                uint3 b = uint3(a_z_b_x >> 16, b_yz & 0xFFFF, b_yz >> 16);
                uint3 c = uint3(c_xy & 0xFFFF, c_xy >> 16, triangle[4]);
                hold(least, most, min(a, min(b, c)), max(a, max(b, c)));
            }
        } else {
            uint4 below = push.nodes[link].links;
            Node child = push.posed_nodes[link];
            for (uint i = 0; i < 4; i++) {
                if (below[i] != EMPTY) {
                    uint3 box = uint3(child.x[i], child.y[i], child.z[i]);
                    hold(least, most, box & 0xFFFF, box >> 16);
                }
            }
        }
        out[slot] = least.x | (most.x << 16);
        out[4 + slot] = least.y | (most.y << 16);
        out[8 + slot] = least.z | (most.z << 16);
        out[12 + slot] = link;
    }
}
