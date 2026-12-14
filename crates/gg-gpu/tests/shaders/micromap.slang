// Copies words a test uploaded into a graph buffer, as a pass writing opacity micromaps' states
// would, and traces rays straight down -z through a TLAS it takes by address, counting those that
// find otherwise than the test expects, so that it can check how the GPU reads micromaps.

// What the rays found otherwise than expected: how many, then one's index, what it found and what
// it should have.
struct Found {
    uint wrong;
    uint ray;
    uint found;
    uint expected;
};

struct Push {
    uint64_t tlas;
    // Copying: from where, to where.
    uint* from;
    uint* to;
    // Tracing: each ray's start, its x and y as bits, at z = 0, and what it should find: 0
    // nothing, 1 an opaque hit, 2 a candidate alone.
    uint4* rays;
    Found* found;
    // The words copied, or the rays traced.
    uint count;
};
[[vk::push_constant]] ConstantBuffer<Push> push;

[shader("compute")]
[numthreads(64, 1, 1)]
void copy_main(uint3 id: SV_DispatchThreadID) {
    if (id.x < push.count) {
        push.to[id.x] = push.from[id.x];
    }
}

[shader("compute")]
[numthreads(64, 1, 1)]
void trace_main(uint3 id: SV_DispatchThreadID) {
    if (id.x >= push.count) {
        return;
    }
    uint4 given = push.rays[id.x];
    RayDesc ray;
    ray.Origin = float3(asfloat(given.x), asfloat(given.y), 0.0);
    ray.Direction = float3(0.0, 0.0, -1.0);
    ray.TMin = 0.0;
    ray.TMax = 100.0;
    RayQuery<RAY_FLAG_NONE> query;
    query.TraceRayInline(RaytracingAccelerationStructure(push.tlas), RAY_FLAG_NONE, 0xff, ray);
    uint candidates = 0;
    while (query.Proceed()) {
        if (query.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE) {
            candidates += 1;
        }
    }
    // 3 for both, which no ray should find.
    bool hit = query.CommittedStatus() == COMMITTED_TRIANGLE_HIT;
    uint found = (hit ? 1 : 0) + (candidates > 0 ? 2 : 0);
    if (found != given.z) {
        uint before;
        InterlockedAdd(push.found->wrong, 1, before);
        if (before == 0) {
            push.found->ray = id.x;
            push.found->found = found;
            push.found->expected = given.z;
        }
    }
}
