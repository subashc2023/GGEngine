// Traces paths through the view's models, as src/trace.rs plans it: a reference for the light the
// view shades. Each pixel, a thread, traces `Trace::samples` paths from the camera, adds what they
// bring to the light its earlier paths brought, unexposed, and writes the mean, exposed, into the
// view's colors for the tonemap pass.
//
// Unidirectional path tracing, at most `MOST_BOUNCES` bounces, Russian roulette after
// `SURE_BOUNCES`:
// - At each hit, every light whose light reaches it by next-event estimation, with a shadow ray:
//   the frame's lights are deltas, and the sky holds no sun a directional light stands for. A
//   faint light's shadow ray is traced by chance (`FAINT`).
// - Then a bounce: the walk's way out (below), the cosine, or straight through, picked by their
//   estimated shares.
// - Straight through is glass: a smooth thin wall, as KHR_materials_transmission has it without a
//   volume, passing its transmission's share of the diffuse, tinted. Shadow rays pass it times
//   what it lets through (`visibility`). The lobe is a delta, with no next-event estimate of its
//   own: lights behind a pane reach a path only by the shadow rays of points past it.
// - The sky's light (its specular cube's level 0) where a path escapes, emission where it hits it,
//   and an unlit material's color, each over the exposure, as the view shows them already exposed.
// - Emission and unlit colors only on paths whose every bounce took the specular lobe or went
//   straight through, as the raster shows them: directly and in reflections, lighting nothing;
//   lights stand for what glows.
// - Materials as shading.slang's `surface_of` reads them, their maps at level 0, by its `brdf`.
//   Specular light scattered more than once, which `brdf`'s GGX loses, by Heitz et al.'s random
//   walk on the microsurface (`walked`): exact, where compensations such as Turquin's and the
//   raster's Fdez-Agüera's are 10% off for a rough colored metal.
// - After a bounce, surfaces at least as rough as the roughest the path has bounced off (passing
//   straight through isn't bouncing off), a diffuse bounce the roughest, up to
//   `MOST_ROUGHNESS_FLOOR`: path space regularization (Kaplanyan and Dachsbacher, 2013). A rough
//   bounce rarely finds a smooth surface's peak toward a light, so a few paths bring all its light:
//   specks. It blurs that light, which the raster's diffuse light leaves out and its reflections
//   show only as the view sees it.
// - The first hit antialiased by jittering each path within its pixel.
// - Back faces culled but where a material is double-sided, as the view's draws cull them.
// - A masked material's triangles hit where its alpha, at level 0, is at least its cutoff, as the
//   masked shader draws them.
// - A blended material's triangles cover their alpha's share, as glTF's coverage: paths pass them
//   with the chance their alpha leaves, and shadow rays times that share. Passes count toward
//   `MOST_BOUNCES`.
//
// Rays find what they hit through ray queries (`trace_main`), or, on a GPU without them, by walking
// the hierarchies of boxes src/trace.rs builds with gg-bvh (`walk_main`): one over the scene's
// instances, and one over each mesh's triangles. Both find the same triangles, front faces and
// masks, and shadow rays pass the same glass and blends.
//
// `Traced`, `Trace`, `TracePush` and `Instance` match `Traced`, `TraceData`, `TracePush` and
// `Instance` in src/trace.rs field for field.

#include "shading.slang"

[[vk::binding(2, 0)]] [format("rgba16f")] RWTexture2DArray<float4> storage[];

// What hits on an instance read, by its custom index.
struct Traced {
    // Its mesh's buffer, its header first, and its level 0's first index: addresses, as two words
    // each, as visibility.slang's runs hold them.
    uint2 vertices;
    uint2 indices;
    // Its material's index, its tint, linear RGBA multiplying the base color, alpha included, and
    // its emissive, linear RGB added to its emission: arrays, as vectors would align the struct to 16
    // bytes.
    uint material;
    float tint[4];
    float emissive[3];
    // From its mesh's counts read as UNORM, as its BLAS holds them, to the world: a 3x4's rows, as
    // its TLAS instance's transform.
    float world_from_unorm[12];
};

// `traced`'s tint.
float4 tint_of(Traced traced) {
    return float4(traced.tint[0], traced.tint[1], traced.tint[2], traced.tint[3]);
}

// `traced`'s transform, from its mesh's counts read as UNORM to the world.
float3x4 world_from_unorm_of(Traced traced) {
    float m[12] = traced.world_from_unorm;
    return float3x4(m[0], m[1], m[2], m[3], m[4], m[5], m[6], m[7], m[8], m[9], m[10], m[11]);
}

// The view, and how many paths its pixels have taken.
struct Trace {
    // From the view's clip space, unjittered, to the world.
    float4x4 world_from_clip;
    // What rays find their hits in, an address as two words: the TLAS, or for `walk_main` the
    // nodes of the scene's hierarchy (`Node`).
    uint2 scene;
    // `walk_main`'s instances (`Instance`), an address as two words; else 0.
    uint2 instances;
    // The view's size in pixels.
    uint2 size;
    // The paths each pixel took in earlier frames, and how many more it takes in this one.
    uint taken;
    uint samples;
    // The view's colors, a bindless storage image.
    uint target;
    // How many instances `walk_main` walks: without any, its hierarchy has no node.
    uint instance_count;
    // The parts of `walk_main`'s scene, two words each, an address as two words; else 0.
    uint2 parts;
    // From the world to `walk_main`'s scene's counts: `rows * (world - center) + MIDDLE`.
    float3 center;
    float3 rows[3];
};

struct TracePush {
    Trace* trace;
    Frame* frame;
    Traced* traced;
    // Each pixel's light, summed over its paths, unexposed: RGB, by `y * width + x`.
    float4* sums;
};
[[vk::push_constant]] ConstantBuffer<TracePush> push;

// How many pixels across and down a workgroup takes: `GROUP` in src/trace.rs.
static const uint GROUP = 8;
// Roulette ends nearly every path before it: at 8, a closed room of albedo 0.8 loses 0.8^8 of its
// light, 17%.
static const uint MOST_BOUNCES = 64;
static const uint SURE_BOUNCES = 3;
// The most the roughness floor rises to. At 0.4, Bistro keeps half again as many specks by its
// manhole; at 1, it loses nearly twice the light there, for a tenth fewer. Cycles' Filter Glossy,
// at its default, floors GGX's alpha after a diffuse bounce at 0.41 or more; this, at 0.25.
static const float MOST_ROUGHNESS_FLOOR = 0.5;
// The least light a light's shadow ray is always traced for: what it reflects unshadowed, exposed,
// in its strongest channel (`strongest`). A fainter one's is traced by chance, its light over the
// chance, so none brings a path more than this in any channel; judged by luminance, a pure blue
// one brought 14 times it. Bistro's 96 point lights' shadow rays were 40% of its paths' time.
static const float FAINT = 0.01;

// The strongest of a color's channels.
float strongest(float3 color) {
    return max(max(color.r, color.g), color.b);
}

// PCG's 32-bit generator (O'Neill, 2014), its state seeded by `pcg2d` from the pixel and the path.
struct Random {
    uint state;
};

Random seeded(uint2 pixel, uint path) {
    Random random;
    random.state = pcg2d(uint2(pixel.x | (pixel.y << 16), path)).x;
    return random;
}

// The next of `random`'s numbers, from 0 to below 1.
float next(inout Random random) {
    random.state = random.state * 747796405u + 2891336453u;
    uint word = ((random.state >> ((random.state >> 28u) + 4u)) ^ random.state) * 277803737u;
    word = (word >> 22u) ^ word;
    return float(word >> 8) * (1.0 / 16777216.0);
}

// Where a ray leaving `p` on a surface of unit normal `n`, toward `n`'s side, starts so that it
// doesn't find that surface again: moved along `n` by a few units of `p`'s last place, or by a
// fixed amount near the origin (Wächter and Binder, "A Fast and Robust Method for Avoiding
// Self-Intersection", Ray Tracing Gems, 2019).
float3 offset_ray(float3 p, float3 n) {
    int3 moved = int3(256.0 * n);
    float3 stepped = asfloat(asint(p) + select(p < 0.0, -moved, moved));
    return select(abs(p) < 1.0 / 32.0, p + n / 65536.0, stepped);
}

// What a ray found: its instance's custom index, its triangle and the weights of its second and
// third corners there, and the instance's transform (`Traced::world_from_unorm`).
struct Hit {
    bool found;
    uint instance;
    uint primitive;
    float2 weights;
    float3x4 object_to_world;
};

// `material`'s map `which` at `uv`, level 0.
float4 sampled_at(Material material, uint which, float2 uv) {
    return sampled_by(material, which, uv, float2(0.0), float2(0.0));
}

// Triangle `primitive` of the instance of custom index `instance`: its mesh's header, its corners
// in mesh space, and the instance's material, tint and emissive, as `Traced` has them.
struct Corners {
    Header header;
    Vertex a;
    Vertex b;
    Vertex c;
    uint material;
    float4 tint;
    float3 emissive;
};

Corners corners_of(uint instance, uint primitive) {
    Traced traced = push.traced[instance];
    uint* words = bit_cast<uint*>(traced.vertices);
    uint* indices = bit_cast<uint*>(traced.indices);
    uint first = 3 * primitive;
    uint3 index = uint3(indices[first], indices[first + 1], indices[first + 2]);
    Corners out;
    out.header = *(Header*)words;
    out.a = unpack(out.header, ((PackedVertex*)words)[HEADER + index.x]);
    out.b = unpack(out.header, ((PackedVertex*)words)[HEADER + index.y]);
    out.c = unpack(out.header, ((PackedVertex*)words)[HEADER + index.z]);
    out.material = traced.material;
    out.tint = tint_of(traced);
    out.emissive = float3(traced.emissive[0], traced.emissive[1], traced.emissive[2]);
    return out;
}

// From the space of the mesh whose header is `header` to the world, by the instance's transform,
// which takes the counts its BLAS holds, read as UNORM (trace.rs): this one takes the mesh's
// positions, `offset + steps * step`.
float4x4 world_from_mesh(Header header, float3x4 object_to_world) {
    float scale = header.step * 65535.0;
    float3 moved = -header.offset / scale;
    float4x4 counts_from_mesh = float4x4(
        1.0 / scale, 0.0, 0.0, moved.x,
        0.0, 1.0 / scale, 0.0, moved.y,
        0.0, 0.0, 1.0 / scale, moved.z,
        0.0, 0.0, 0.0, 1.0);
    float4x4 world_from_counts = float4x4(object_to_world[0], object_to_world[1],
                                          object_to_world[2], float4(0.0, 0.0, 0.0, 1.0));
    return mul(world_from_counts, counts_from_mesh);
}

// Whether candidate `primitive` of the instance of custom index `instance` covers where its second
// and third corners weigh `weights`: where its alpha, its color map's at level 0 times its
// factor's, its vertices' and its tint's, is at least its material's cutoff, which only a masked one
// has.
bool covers(Material* materials, uint instance, uint primitive, float2 weights) {
    Material material = materials[push.traced[instance].material];
    if (material.cutoff <= 0.0) {
        return true;
    }
    Corners corners = corners_of(instance, primitive);
    float3 w = float3(1.0 - weights.x - weights.y, weights);
    float2 uv = w.x * corners.a.uv + w.y * corners.b.uv + w.z * corners.c.uv;
    float alpha = w.x * corners.a.color.a + w.y * corners.b.color.a + w.z * corners.c.color.a;
    alpha *= sampled_at(material, 0, uv).a * material.base_color.a * corners.tint.a;
    return alpha >= material.cutoff;
}

// What candidate `primitive` of the instance of custom index `instance` lets straight through of
// light along `direction`, where its second and third corners weigh `weights`: all where it
// doesn't cover, as `covers` says. Else what its alpha leaves if it blends, and of what it covers,
// its transmission's share of its diffuse, less Fresnel's share at its triangle's normal, as
// shadow rays read no normal map. `object_to_world` is the instance's transform.
float3 passed(Material* materials, uint instance, uint primitive, float2 weights,
              float3x4 object_to_world, float3 direction) {
    Corners corners = corners_of(instance, primitive);
    Material material = materials[corners.material];
    float3 w = float3(1.0 - weights.x - weights.y, weights);
    float2 uv = w.x * corners.a.uv + w.y * corners.b.uv + w.z * corners.c.uv;
    float4 vertices = w.x * corners.a.color + w.y * corners.b.color + w.z * corners.c.color;
    float4 color = sampled_at(material, 0, uv) * material.base_color * vertices * corners.tint;
    if (color.a < material.cutoff) {
        return float3(1.0);
    }
    float left = (material.flags & BLENDED) != 0 ? 1.0 - saturate(color.a) : 0.0;
    if (material.transmission <= 0.0) {
        return float3(left);
    }
    float4 surface = sampled_at(material, 1, uv);
    float3 f0 = specular_color(material, color.rgb, surface);
    float3 diffuse_f0;
    float3 diffuse = diffuse_of(material, color.rgb, surface, f0, diffuse_f0);
    float4x4 transform = world_from_mesh(corners.header, object_to_world);
    float3 a = mul(transform, float4(corners.a.position, 1.0)).xyz;
    float3 b = mul(transform, float4(corners.b.position, 1.0)).xyz;
    float3 c = mul(transform, float4(corners.c.position, 1.0)).xyz;
    float cosine = abs(dot(normalize(cross(b - a, c - a)), direction));
    float3 through = material.transmission * diffuse * (1.0 - schlick(diffuse_f0, cosine));
    return left + (1.0 - left) * through;
}

// What paths find their hits in.
interface IScene {
    // The nearest front face `direction` finds from `origin`, or a double-sided material's back
    // face.
    Hit nearest(Material* materials, float3 origin, float3 direction);
    // What reaches `origin` of the light coming along `direction` from within `reach`: the product
    // of what each tested triangle lets through (`passed`), 0 behind an untested one. Each
    // triangle is met once.
    float3 visibility(Material* materials, float3 origin, float3 direction, float reach);
};

// Commits `query`'s candidates that cover, as `covers` says, until it ends.
void proceed<let Flags : uint>(inout RayQuery<Flags> query, Material* materials) {
    while (query.Proceed()) {
        if (query.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE
            && covers(materials, query.CandidateInstanceID(), query.CandidatePrimitiveIndex(),
                      query.CandidateTriangleBarycentrics())) {
            query.CommitNonOpaqueTriangleHit();
        }
    }
}

// The instances as ray queries find them: a TLAS, by its address as two words.
struct Queried : IScene {
    uint2 address;

    Hit nearest(Material* materials, float3 origin, float3 direction) {
        RaytracingAccelerationStructure tlas =
            RaytracingAccelerationStructure(bit_cast<uint64_t>(address));
        RayDesc ray;
        ray.Origin = origin;
        ray.Direction = direction;
        ray.TMin = 0.0;
        ray.TMax = FARTHEST;
        RayQuery<RAY_FLAG_CULL_BACK_FACING_TRIANGLES> query;
        query.TraceRayInline(tlas, RAY_FLAG_NONE, 0xFF, ray);
        proceed(query, materials);
        Hit hit = {};
        hit.found = query.CommittedStatus() == COMMITTED_TRIANGLE_HIT;
        // Only of a hit: a miss's are undefined, and lavapipe reads them through a null instance.
        if (hit.found) {
            hit.instance = query.CommittedInstanceID();
            hit.primitive = query.CommittedPrimitiveIndex();
            hit.weights = query.CommittedTriangleBarycentrics();
            // The query's own: read from `Traced`, Bistro's traced frames took 0.4% longer.
            hit.object_to_world = query.CommittedObjectToWorld3x4();
        }
        return hit;
    }

    // A tested instance's candidates are non-opaque, met once each as their BLAS says (trace.rs);
    // an untested one's are opaque, and the first ends the search.
    float3 visibility(Material* materials, float3 origin, float3 direction, float reach) {
        RaytracingAccelerationStructure tlas =
            RaytracingAccelerationStructure(bit_cast<uint64_t>(address));
        RayDesc ray;
        ray.Origin = origin;
        ray.Direction = direction;
        ray.TMin = 0.0;
        ray.TMax = reach;
        RayQuery<RAY_FLAG_CULL_BACK_FACING_TRIANGLES | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH>
            query;
        query.TraceRayInline(tlas, RAY_FLAG_NONE, 0xFF, ray);
        float3 through = float3(1.0);
        while (query.Proceed()) {
            if (query.CandidateType() != CANDIDATE_NON_OPAQUE_TRIANGLE) {
                continue;
            }
            through *= passed(materials, query.CandidateInstanceID(),
                              query.CandidatePrimitiveIndex(), query.CandidateTriangleBarycentrics(),
                              query.CandidateObjectToWorld3x4(), direction);
            // Nothing passes: committed, it ends the search as an opaque triangle does.
            if (!any(through > 0.0)) {
                query.CommitNonOpaqueTriangleHit();
            }
        }
        return query.CommittedStatus() == COMMITTED_NOTHING ? through : float3(0.0);
    }
};

// In a node's link: the node is a leaf. gg-bvh's `LEAF`.
static const uint LEAF = 0x80000000u;
// The links a walk keeps at most: a node a level, down gg-bvh's `SCENE_DEPTH` and `MESH_DEPTH`.
static const uint MOST_LINKS = 64;
// A part's first word: its instance's index, and above it, that rays find the instance's back
// faces too, and that they test what they find of it (`covers` and `passed`).
static const uint INSTANCE = 0x3FFFFFFFu;
static const uint BOTH_FACES = 0x40000000u;
static const uint TESTED = 0x80000000u;
// The middle of a hierarchy's counts.
static const float3 MIDDLE = float3(32767.5);
// What a walk is for: the nearest hit, or what passes along the ray (`IScene::visibility`).
static const uint NEAREST = 0;
static const uint THROUGH = 1;

// A node of a hierarchy, as gg-bvh builds it: its box in the hierarchy's counts, as 16-bit
// halves, and its link.
//
// - A mesh's leaf's link is `LEAF`, one less than its triangle count in bits 28 to 30, and where
//   its first triangle is among the mesh's `MeshTriangle`s in the low 28.
// - The scene's leaf's link is `LEAF` and its part's index.
// - Any other's is its first child's index, and its second child is the next node.
struct Node {
    uint least_xy;
    uint least_z_most_x;
    uint most_yz;
    uint link;
};

float3 least_of(Node node) {
    return float3(node.least_xy & 0xFFFF, node.least_xy >> 16, node.least_z_most_x & 0xFFFF);
}

float3 most_of(Node node) {
    return float3(node.least_z_most_x >> 16, node.most_yz & 0xFFFF, node.most_yz >> 16);
}

// A triangle of a mesh's hierarchy, in its leaves' order: its corners in the mesh's counts, as
// 16-bit halves, and its number among its mesh's level 0's.
struct MeshTriangle {
    uint a_xy;
    uint a_z_b_x;
    uint b_yz;
    uint c_xy;
    uint c_z;
    uint number;
};

// An instance `walk_main`'s rays find, by its `Traced`'s index: what a walk reads as it enters one
// of the instance's parts.
struct Instance {
    // From the world to its mesh's counts: a 3x4's rows.
    float4 counts_from_world[3];
    // Its mesh's nodes (`Node`) and triangles (`MeshTriangle`): addresses, as two words each.
    uint2 nodes;
    uint2 triangles;
};

// 1 over each of `direction`'s parts, a part of 0 as a tiny one: so no slab's end is 0 times
// infinity, which is no number.
float3 inverse_of(float3 direction) {
    return 1.0 / select(abs(direction) < 1.0e-20, float3(1.0e-20), direction);
}

// Whether `origin + t * direction` is in the box from `least` to `most` for some t from `first` to
// `last`, by the slabs between its faces, and the least such t. `inverse` is `inverse_of` the
// direction.
bool crosses(float3 least, float3 most, float3 origin, float3 inverse, float first, float last,
             out float entered) {
    float3 a = (least - origin) * inverse;
    float3 b = (most - origin) * inverse;
    float3 near = min(a, b);
    float3 far = max(a, b);
    entered = max(max(near.x, near.y), max(near.z, first));
    float left = min(min(far.x, far.y), far.z);
    // Later by more than the ends round off: a ray along a face of the box is in it (Ize, "Robust
    // BVH Ray Traversal", 2013).
    left += abs(left) * 4.0e-7;
    return entered <= min(left, last);
}

// Where along the ray from `o` along `d`, in a hierarchy's counts, a walk counts t from.
//
// - From in or near the counts, the origin: a hit a hair along the ray stays apart from none.
// - From far off, where the ray passes nearest the counts' middle. There the origin's counts are
//   so large that corners' and faces' distances from it would round to whole counts or worse.
//
// It's the same for every part of an instance, so the ray shears a corner the same in each.
float started(float3 o, float3 d) {
    float3 off = abs(o - MIDDLE);
    return max(max(off.x, off.y), off.z) <= 65536.0 ? 0.0 : dot(MIDDLE - o, d) / dot(d, d);
}

// The scene as `walk_main` finds it, as gg-bvh's `Scene` is: the nodes of its hierarchy, the
// parts its leaves hold, its instances and how many there are, and its counts in the world.
//
// A part is a subtree of an instance's mesh's hierarchy: its two words are its instance's index
// with `BOTH_FACES` and `TESTED`, and the subtree's root's link.
struct Walked : IScene {
    Node* nodes;
    uint2* parts;
    Instance* instances;
    uint count;
    float3 center;
    float3 rows[3];

    // What `direction` finds from `origin` before `reach`: front faces, or a double-sided
    // material's back faces.
    //
    // - `NEAREST`: the nearest, where a tested instance's material covers. Each hit shortens
    //   `reach`.
    // - `THROUGH`: every triangle within `reach`, each once, as gg-bvh holds each triangle in one
    //   leaf and a walk visits each leaf once. `through` is multiplied by what each tested one lets
    //   through (`passed`), and set to 0 at an untested one. The walk ends once it's 0, and finds
    //   no hit.
    //
    // A walk goes down the scene's hierarchy, and from each part whose box the ray crosses down
    // the part's mesh's, nearer child first. It keeps the farther child's link for later: a
    // node's link, read with its box, is all a walk needs of a node it comes back to.
    //
    // It walks both hierarchies in one loop, the ray in the counts of the one it's in. Boxes have
    // a loop of their own inside it, and then comes a leaf. A GPU's threads run in step: in one
    // loop of boxes and leaves, each turn would cost every thread its neighbors' leaves, and in a
    // loop of meshes inside one of the scene, their whole meshes.
    Hit walk<let MODE : uint>(Material* materials, float3 origin, float3 direction, float reach,
                              inout float3 through) {
        Hit hit = {};
        if (count == 0) {
            return hit;
        }
        float3 p = origin - center;
        float3 scene_o = float3(dot(rows[0], p), dot(rows[1], p), dot(rows[2], p)) + MIDDLE;
        float3 scene_d =
            float3(dot(rows[0], direction), dot(rows[1], direction), dot(rows[2], direction));
        float3 scene_inverse = inverse_of(scene_d);
        float scene_start = started(scene_o, scene_d);
        float3 scene_from = scene_o + scene_d * scene_start;
        Node root = nodes[0];
        float entered;
        if (!crosses(least_of(root), most_of(root), scene_from, scene_inverse, -scene_start,
                     reach - scene_start, entered)) {
            return hit;
        }
        // Written before it's read: a link is kept before `kept` counts it.
        uint links[MOST_LINKS];
        uint kept = 0;
        uint link = root.link;
        // The ray where the walk is, in the scene's counts or a mesh's: from `o`, t counted from
        // `start`, `inv` its direction's `inverse_of`.
        bool in_mesh = false;
        Node* at = nodes;
        float3 o = scene_from;
        float3 inv = scene_inverse;
        float start = scene_start;
        // The mesh the walk is in: the links its part's walk began over, its instance, and how
        // the ray meets its triangles.
        uint floor_kept = 0;
        uint index = 0;
        MeshTriangle* triangles = (MeshTriangle*)nodes;
        bool both = false;
        bool tested = false;
        uint kx = 0;
        uint ky = 1;
        uint kz = 2;
        float3 shear = float3(0.0);
        for (;;) {
            // Down the boxes to a leaf, or until no link is left.
            bool left = false;
            while ((link & LEAF) == 0) {
                Node one = at[link];
                Node other = at[link + 1];
                float first;
                float second;
                bool in_first =
                    crosses(least_of(one), most_of(one), o, inv, -start, reach - start, first);
                bool in_second = crosses(least_of(other), most_of(other), o, inv, -start,
                                         reach - start, second);
                if (in_first && in_second) {
                    bool first_nearer = first <= second;
                    if (kept < MOST_LINKS) {
                        links[kept++] = first_nearer ? other.link : one.link;
                    }
                    link = first_nearer ? one.link : other.link;
                } else if (in_first || in_second) {
                    link = in_first ? one.link : other.link;
                } else {
                    if (in_mesh && kept == floor_kept) {
                        in_mesh = false;
                        at = nodes;
                        o = scene_from;
                        inv = scene_inverse;
                        start = scene_start;
                    }
                    if (kept == 0) {
                        left = true;
                        break;
                    }
                    link = links[--kept];
                }
            }
            if (left) {
                break;
            }
            if (!in_mesh) {
                // A part: the walk goes on in its mesh's counts, from its subtree's root.
                uint2 part = parts[link & ~LEAF];
                index = part.x & INSTANCE;
                both = (part.x & BOTH_FACES) != 0;
                tested = (part.x & TESTED) != 0;
                float4 to_counts[3] = instances[index].counts_from_world;
                // The direction keeps its length there, so a t is the same t in the world.
                float3 mesh_o = float3(dot(to_counts[0].xyz, origin) + to_counts[0].w,
                                       dot(to_counts[1].xyz, origin) + to_counts[1].w,
                                       dot(to_counts[2].xyz, origin) + to_counts[2].w);
                float3 d = float3(dot(to_counts[0].xyz, direction),
                                  dot(to_counts[1].xyz, direction),
                                  dot(to_counts[2].xyz, direction));
                at = bit_cast<Node*>(instances[index].nodes);
                triangles = bit_cast<MeshTriangle*>(instances[index].triangles);
                start = started(mesh_o, d);
                o = mesh_o + d * start;
                inv = inverse_of(d);
                // Triangles are met in the space where the ray runs along +Z from `o`, sheared
                // there, each edge by which side of it `o` is on. A corner shears the same for
                // every triangle that has it, so no ray passes between two triangles that share
                // an edge (Woop et al., "Watertight Ray/Triangle Intersection", 2013).
                float3 size = abs(d);
                kz = size.x > size.y ? (size.x > size.z ? 0 : 2) : (size.y > size.z ? 1 : 2);
                kx = kz == 2 ? 0 : kz + 1;
                ky = kx == 2 ? 0 : kx + 1;
                if (d[kz] < 0.0) {
                    uint swapped = kx;
                    kx = ky;
                    ky = swapped;
                }
                shear = float3(d[kx], d[ky], 1.0) / d[kz];
                in_mesh = true;
                floor_kept = kept;
                link = part.y;
                continue;
            }
            uint first = link & 0x0FFFFFFF;
            uint held = ((link >> 28) & 7) + 1;
            for (uint i = 0; i < held; i++) {
                MeshTriangle met = triangles[first + i];
                uint primitive = met.number;
                float3 a = float3(met.a_xy & 0xFFFF, met.a_xy >> 16, met.a_z_b_x & 0xFFFF) - o;
                float3 b = float3(met.a_z_b_x >> 16, met.b_yz & 0xFFFF, met.b_yz >> 16) - o;
                float3 c = float3(met.c_xy & 0xFFFF, met.c_xy >> 16, met.c_z & 0xFFFF) - o;
                float2 sa = float2(a[kx], a[ky]) - shear.xy * a[kz];
                float2 sb = float2(b[kx], b[ky]) - shear.xy * b[kz];
                float2 sc = float2(c[kx], c[ky]) - shear.xy * c[kz];
                // Twice the areas `o` makes with each edge: the weights of the corners across
                // from them, scaled alike. All positive from a front face, wound
                // counterclockwise, and all negative from a back.
                float u = sc.x * sb.y - sc.y * sb.x;
                float v = sa.x * sc.y - sa.y * sc.x;
                float w = sb.x * sa.y - sb.y * sa.x;
                if ((u < 0.0 || v < 0.0 || w < 0.0) && (u > 0.0 || v > 0.0 || w > 0.0)) {
                    continue;
                }
                float sum = u + v + w;
                if (sum == 0.0 || (sum < 0.0 && !both)) {
                    continue;
                }
                float t = (u * a[kz] + v * b[kz] + w * c[kz]) * shear.z / sum + start;
                if (!(t > 0.0 && t < reach)) {
                    continue;
                }
                float2 weights = float2(v, w) / sum;
                if (MODE == THROUGH) {
                    if (tested) {
                        float3x4 world_from_unorm = world_from_unorm_of(push.traced[index]);
                        through *= passed(materials, index, primitive, weights, world_from_unorm,
                                          direction);
                    } else {
                        through = float3(0.0);
                    }
                    if (!any(through > 0.0)) {
                        return hit;
                    }
                    continue;
                }
                if (tested && !covers(materials, index, primitive, weights)) {
                    continue;
                }
                reach = t;
                hit.found = true;
                hit.instance = index;
                hit.primitive = primitive;
                hit.weights = weights;
            }
            if (kept == floor_kept) {
                in_mesh = false;
                at = nodes;
                o = scene_from;
                inv = scene_inverse;
                start = scene_start;
            }
            if (kept == 0) {
                break;
            }
            link = links[--kept];
        }
        return hit;
    }

    Hit nearest(Material* materials, float3 origin, float3 direction) {
        float3 unused = float3(1.0);
        Hit hit = walk<NEAREST>(materials, origin, direction, FARTHEST, unused);
        if (hit.found) {
            hit.object_to_world = world_from_unorm_of(push.traced[hit.instance]);
        }
        return hit;
    }

    float3 visibility(Material* materials, float3 origin, float3 direction, float reach) {
        float3 through = float3(1.0);
        walk<THROUGH>(materials, origin, direction, reach, through);
        return through;
    }
};

// What a hit found of its mesh, in the world: its material, the point, its interpolated normal and
// tangent as shading takes them, its UV, its vertices' color times its tint, the triangle's unit
// normal on the side its mesh winds counterclockwise, and whether the ray came from that side.
struct Found {
    Material material;
    float3 world;
    float3 normal;
    float4 tangent;
    float2 uv;
    float4 color;
    float3 emissive;
    float3 geometric;
    bool front;
    // The point lifted onto the smooth surface its corners' normals describe, on the side the ray
    // came from: onto each corner's tangent plane it lies under, weighted as the point is (Hanika,
    // "Hacking the Shadow Terminator", Ray Tracing Gems II, 2021).
    float3 lifted;
};

// How far `p` lies under the plane through `corner` square to unit `normal`, as a vector along
// `normal`; 0 above it.
float3 under(float3 p, float3 corner, float3 normal) {
    return min(dot(p - corner, normal), 0.0) * normal;
}

Found found(Material* materials, Hit hit, float3 direction) {
    Corners corners = corners_of(hit.instance, hit.primitive);
    Vertex a = corners.a;
    Vertex b = corners.b;
    Vertex c = corners.c;
    float4x4 transform = world_from_mesh(corners.header, hit.object_to_world);
    Turned ta = turned(a, transform);
    Turned tb = turned(b, transform);
    Turned tc = turned(c, transform);
    float3 w = float3(1.0 - hit.weights.x - hit.weights.y, hit.weights);
    float3 wa = mul(transform, float4(a.position, 1.0)).xyz;
    float3 wb = mul(transform, float4(b.position, 1.0)).xyz;
    float3 wc = mul(transform, float4(c.position, 1.0)).xyz;
    Found out;
    out.material = materials[corners.material];
    out.world = w.x * wa + w.y * wb + w.z * wc;
    out.normal = w.x * ta.normal + w.y * tb.normal + w.z * tc.normal;
    out.tangent = w.x * ta.tangent + w.y * tb.tangent + w.z * tc.tangent;
    out.uv = w.x * a.uv + w.y * b.uv + w.z * c.uv;
    out.color = (w.x * a.color + w.y * b.color + w.z * c.color) * corners.tint;
    out.emissive = corners.emissive;
    // A mirroring transform reverses the winding the cross product follows.
    out.geometric = normalize(cross(wb - wa, wc - wa)) * ta.side;
    out.front = dot(out.geometric, direction) < 0.0;
    float toward = out.front ? 1.0 : -1.0;
    out.lifted = out.world - w.x * under(out.world, wa, normalize(ta.normal) * toward)
        - w.y * under(out.world, wb, normalize(tb.normal) * toward)
        - w.z * under(out.world, wc, normalize(tc.normal) * toward);
    return out;
}

// An orthonormal basis about unit `n` (Duff et al., "Building an Orthonormal Basis, Revisited",
// 2017).
void basis(float3 n, out float3 t, out float3 b) {
    float s = n.z >= 0.0 ? 1.0 : -1.0;
    float a = -1.0 / (s + n.z);
    float c = n.x * n.y * a;
    t = float3(1.0 + s * n.x * n.x * a, s * c, -s * n.x);
    b = float3(c, s + n.y * n.y * a, -n.y);
}

// A normal of GGX's of `alpha` visible from `v`, about +Z, from two uniform numbers `u` (Dupuy and
// Benyoub, "Sampling Visible GGX Normals with Spherical Caps", 2023). `v` may be below the horizon,
// as a walk's are: its density, v·h over π on the sphere, holds for any `v`.
float3 visible_normal(float3 v, float alpha, float2 u) {
    float3 stretched = normalize(float3(alpha * v.x, alpha * v.y, v.z));
    float phi = 2.0 * PI * u.x;
    float z = (1.0 - u.y) * (1.0 + stretched.z) - stretched.z;
    float sine = sqrt(saturate(1.0 - z * z));
    float3 h = float3(sine * cos(phi), sine * sin(phi), z) + stretched;
    return normalize(float3(alpha * h.x, alpha * h.y, max(h.z, 0.0)));
}

// Schlick's Fresnel of head-on color `f0` at cosine `c` to the normal.
float3 schlick(float3 f0, float c) {
    return f0 + (1.0 - f0) * pow5(1.0 - saturate(c));
}

// Specular light on a GGX microsurface by Heitz et al.'s random walk ("Multiple-Scattering
// Microfacet BSDFs with the Smith Model", 2016, its conductor): heights uniform from -1 to 1,
// directions about +Z. A walk from the top meets the surface where Smith's masking says, reflects
// off a normal visible from where it came, by Schlick's Fresnel, and leaves or meets it again. Its
// first scattering is `brdf`'s specular.

// The most scatterings a walk takes: rough GGX's need more than 8 for 0.02% of their light, 16 for
// none of a million paths.
static const uint MOST_SCATTERINGS = 16;
// The height of a walk that left: above every height of the surface.
static const float LEFT = 2.0;

// Smith's Λ of GGX of `alpha2` toward unit `w`, either side of the horizon: Λ(-w) = -1 - Λ(w).
float smith_lambda(float3 w, float alpha2) {
    float z2 = w.z * w.z;
    float root = sqrt(1.0 + alpha2 * (1.0 - z2) / z2);
    return w.z > 0.0 ? 0.5 * (root - 1.0) : -0.5 * (root + 1.0);
}

// The share of the surface's heights below `h`.
float below(float h) {
    return saturate(0.5 * (h + 1.0));
}

// Where a walk going `w` from height `h` next meets the surface, or `LEFT`, from uniform `u`. Going
// up, it leaves with the chance nothing above masks it, Smith's G1 at `h`: below(h)^Λ(w).
float next_height(float3 w, float h, float alpha2, float u) {
    if (w.z > 0.9999) {
        return LEFT;
    }
    if (w.z < -0.9999) {
        return 2.0 * u * below(h) - 1.0;
    }
    if (abs(w.z) < 0.0001) {
        return h;
    }
    float lambda = smith_lambda(w, alpha2);
    if (w.z > 0.0 && u > 1.0 - pow(below(h), lambda)) {
        return LEFT;
    }
    return clamp(2.0 * below(h) / pow(1.0 - u, 1.0 / lambda) - 1.0, -1.0, 1.0);
}

// A way `l` out of the surface from view `v` by one walk, and what of the light arriving along it
// reaches `v`, its scatterings' Fresnel: the BRDF times the cosine over the density of `l`. False
// where the walk hasn't left after `MOST_SCATTERINGS`.
bool walked(float3 v, float alpha2, float3 f0, inout Random random, out float3 l,
            out float3 carried) {
    float alpha = sqrt(alpha2);
    l = -v;
    carried = float3(1.0);
    float h = 1.0;
    for (uint i = 0; i <= MOST_SCATTERINGS; i++) {
        h = next_height(l, h, alpha2, next(random));
        if (h == LEFT) {
            return true;
        }
        if (i == MOST_SCATTERINGS) {
            break;
        }
        float3 from = -l;
        float3 m = visible_normal(from, alpha, float2(next(random), next(random)));
        carried *= schlick(f0, dot(from, m));
        l = reflect(l, m);
    }
    return false;
}

// The light from `l` that one walk from view `v` reflects toward `v` after its first scattering,
// per unit of that light: the BRDF past `brdf`'s specular, times the cosine, as an estimate whose
// mean is exact. At each scattering, the share its normals visible from where it came reflect
// toward `l`, times the chance nothing above masks `l`.
float3 scattered_later(float3 v, float3 l, float alpha2, float3 f0, inout Random random) {
    float alpha = sqrt(alpha2);
    float lambda = smith_lambda(l, alpha2);
    float3 way = -v;
    float3 carried = float3(1.0);
    float3 sum = float3(0.0);
    float h = 1.0;
    for (uint i = 0; i < MOST_SCATTERINGS; i++) {
        h = next_height(way, h, alpha2, next(random));
        if (h == LEFT) {
            break;
        }
        float3 from = -way;
        float3 m = normalize(from + l);
        float c = dot(from, m);
        if (i > 0 && m.z > 0.0 && c > 0.0) {
            float spread = m.z * m.z * (alpha2 - 1.0) + 1.0;
            float distribution = alpha2 / (PI * spread * spread);
            // The surface's area seen from `from`, by which its visible normals' density divides.
            float seen = 0.5 * (from.z + sqrt(from.z * from.z + (1.0 - from.z * from.z) * alpha2));
            float unmasked = l.z > 0.9999 ? 1.0 : pow(below(h), lambda);
            sum += carried * schlick(f0, c) * (distribution / (4.0 * seen) * unmasked);
        }
        float3 next_normal = visible_normal(from, alpha, float2(next(random), next(random)));
        carried *= schlick(f0, dot(from, next_normal));
        way = reflect(way, next_normal);
    }
    return sum;
}

// The light one path from `origin` along `direction` brings, unexposed.
float3 path<S : IScene>(Frame frame, S scene, float3 origin, float3 direction,
                        inout Random random) {
    SamplerState clamp_ = samplers[LINEAR_CLAMP];
    float3 light = float3(0.0);
    float3 throughput = float3(1.0);
    // Whether every bounce so far took the specular lobe or went straight through.
    bool shown = true;
    // How rough surfaces are at least: the roughest the path has bounced off, a diffuse bounce the
    // roughest, up to `MOST_ROUGHNESS_FLOOR`. It never falls, as each surface is at least it.
    float least_roughness = 0.0;
    for (uint bounce = 0; bounce < MOST_BOUNCES; bounce++) {
        Hit hit = scene.nearest(frame.materials, origin, direction);
        if (!hit.found) {
            if (frame.specular_levels > 0) {
                float3 sky = cubes[frame.specular].SampleLevel(clamp_, direction, 0.0).rgb;
                light += throughput * sky * frame.sky_luminance;
            }
            break;
        }
        Found at = found(frame.materials, hit, direction);
        Material material = at.material;
        float4 color = sampled_at(material, 0, at.uv) * material.base_color * at.color;
        // Facing the side the ray came from.
        float3 geometric = at.front ? at.geometric : -at.geometric;
        // A blended surface covers its alpha's share: the rest of the paths go on from its far
        // side, as if it weren't there.
        if ((material.flags & BLENDED) != 0 && next(random) >= color.a) {
            origin = offset_ray(at.world, -geometric);
            continue;
        }
        if ((material.flags & UNLIT) != 0) {
            if (shown) {
                light += throughput * color.rgb / frame.exposure;
            }
            break;
        }
        float4 surface = sampled_at(material, 1, at.uv);
        float2 mapped = sampled_at(material, 2, at.uv).xy * 2.0 - 1.0;
        if (shown) {
            float3 emission = sampled_at(material, 4, at.uv).rgb * material.emissive + at.emissive;
            light += throughput * emission / frame.exposure;
        }
        float roughness = max(roughness_of(material, surface), least_roughness);
        float metallic;
        Surface lit = surface_of(material, at.world, -direction, at.normal, at.tangent, at.front,
                                 color.rgb, surface, roughness, mapped, metallic);
        // The share of the diffuse that passes straight through instead.
        float3 passing = material.transmission * lit.diffuse_color;
        lit.diffuse_color -= passing;
        float3 from = offset_ray(at.world, geometric);
        // Ways about the shading normal, for the walk.
        float3 t;
        float3 b;
        basis(lit.normal, t, b);
        float3 view = -direction;
        float3 v = normalize(float3(dot(view, t), dot(view, b), lit.n_dot_v));
        for (uint i = 0; i < frame.light_count; i++) {
            // Out of range: `arriving`'s window is 0 there, but it would weigh the cone first.
            // Bistro's paths found 97% of its 96 lights out of range; skipping them here took a
            // tenth off the pass.
            Light shining = frame.lights[i];
            float3 between = shining.position - at.world;
            float reach2 = dot(between, between) * shining.inverse_range * shining.inverse_range;
            if (shining.kind != 0 && reach2 >= 1.0) {
                continue;
            }
            float3 to_light;
            float3 arrived = arriving(frame.lights, i, at.world, to_light);
            float n_dot_l = dot(lit.normal, to_light);
            // Lights out of cone skipped too: under Bistro's 96 point lights, their shadow rays and
            // walks would be most of a path's cost.
            if (n_dot_l <= 0.0 || !any(arrived > 0.0)) {
                continue;
            }
            // A faint light's shadow ray is traced by chance, its light over the chance: what it
            // reflects unshadowed, exposed, in its strongest channel, over `FAINT`.
            float3 reflected = brdf(lit, to_light, n_dot_l) * n_dot_l;
            float kept = min(strongest(throughput * reflected * arrived) * frame.exposure / FAINT,
                             1.0);
            if (!(kept > 0.0) || next(random) >= kept) {
                continue;
            }
            // Where the triangle's face turns from the light before its normal does, a shadow ray
            // leaving the face would find the triangle: light would end at triangles' edges, in
            // steps along the terminator. It leaves the smooth surface instead.
            float3 leaving =
                dot(geometric, to_light) > 0.0 ? from : offset_ray(at.lifted, geometric);
            float reach = shining.kind == 0 ? FARTHEST : length(shining.position - leaving);
            float3 through = scene.visibility(frame.materials, leaving, to_light, reach);
            if (any(through > 0.0)) {
                float3 l = float3(dot(to_light, t), dot(to_light, b), n_dot_l);
                float3 later = scattered_later(v, l, lit.alpha2, lit.f0, random);
                light += throughput * (reflected + later) * arrived * through / kept;
            }
        }
        // The next way: one lobe, picked by its estimated share, its light over the chance. The
        // diffuse's share takes the reflectance head-on, which bounds its weight. The reflectance
        // toward the view is nearly 1 where a normal map turns the normal from it: the diffuse
        // would be taken once in thousands of paths and weighed thousands of times. Straight
        // through's share is its weight: what passes, less Fresnel's share toward the view.
        passing *= 1.0 - schlick(lit.diffuse_f0, lit.n_dot_v);
        float specular_share = luminance(schlick(lit.f0, lit.n_dot_v));
        float diffuse_share = luminance(lit.diffuse_color * (1.0 - lit.diffuse_f0));
        float passing_share = luminance(passing);
        float shares = specular_share + diffuse_share + passing_share;
        if (shares <= 0.0) {
            break;
        }
        float picked = next(random) * shares;
        if (picked < specular_share + diffuse_share) {
            float3 l;
            if (picked < specular_share) {
                float3 carried;
                if (!walked(v, lit.alpha2, lit.f0, random, l, carried)) {
                    break;
                }
                throughput *= carried * (shares / specular_share);
                least_roughness = min(roughness, MOST_ROUGHNESS_FLOOR);
            } else {
                float2 u = float2(next(random), next(random));
                float r = sqrt(u.x);
                float phi = 2.0 * PI * u.y;
                l = float3(r * cos(phi), r * sin(phi), sqrt(1.0 - u.x));
                // `brdf`'s diffuse over the cosine's density, l.z over π.
                float3 halfway = normalize(v + l);
                throughput *= (1.0 - schlick(lit.diffuse_f0, dot(v, halfway))) * lit.diffuse_color
                    * (shares / diffuse_share);
                shown = false;
                least_roughness = MOST_ROUGHNESS_FLOOR;
            }
            direction = t * l.x + b * l.y + lit.normal * l.z;
            if (l.z <= 0.0 || dot(direction, geometric) <= 0.0) {
                break;
            }
        } else if (passing_share > 0.0) {
            // On the way it came, from the wall's far side: a delta, so it keeps `shown` and the
            // roughness floor.
            throughput *= passing * (shares / passing_share);
            from = offset_ray(at.world, -geometric);
        } else {
            // Only rounding takes `picked` past the shares.
            break;
        }
        if (bounce + 1 >= SURE_BOUNCES) {
            float kept = min(max(max(throughput.r, throughput.g), throughput.b), 0.95);
            if (next(random) >= kept) {
                break;
            }
            throughput /= kept;
        }
        origin = from;
    }
    return light;
}

// Traces `pixel`'s paths of this frame through `scene`, and writes its light so far.
void traced<S : IScene>(Trace trace, S scene, uint2 pixel) {
    if (pixel.x >= trace.size.x || pixel.y >= trace.size.y) {
        return;
    }
    // Loaded whole, as model.slang's `shadow_main` says why.
    Frame frame = loadAligned<8>(push.frame);
    uint index = pixel.y * trace.size.x + pixel.x;
    float3 sum = trace.taken > 0 ? push.sums[index].rgb : float3(0.0);
    for (uint s = 0; s < trace.samples; s++) {
        Random random = seeded(pixel, trace.taken + s);
        float2 at = (float2(pixel) + float2(next(random), next(random))) / float2(trace.size);
        float4 clip = float4(at * 2.0 - 1.0, 1.0, 1.0);
        // Reversed depth: the near plane at 1, the far one (infinite for a perspective) at 0.
        float4 near = mul(trace.world_from_clip, clip);
        float4 far = mul(trace.world_from_clip, float4(clip.xy, 0.0, 1.0));
        float3 origin = near.xyz / near.w;
        float3 direction = normalize(far.xyz - origin * far.w);
        sum += path(frame, scene, origin, direction, random);
    }
    push.sums[index] = float4(sum, 0.0);
    float3 mean = sum / float(trace.taken + trace.samples);
    storage[trace.target][uint3(pixel, 0)] = float4(min(mean * frame.exposure, BRIGHTEST), 1.0);
}

[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void trace_main(uint3 pixel: SV_DispatchThreadID) {
    Trace trace = *push.trace;
    Queried scene;
    scene.address = trace.scene;
    traced(trace, scene, pixel.xy);
}

[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void walk_main(uint3 pixel: SV_DispatchThreadID) {
    Trace trace = *push.trace;
    Walked scene;
    scene.nodes = bit_cast<Node*>(trace.scene);
    scene.parts = bit_cast<uint2*>(trace.parts);
    scene.instances = bit_cast<Instance*>(trace.instances);
    scene.count = trace.instance_count;
    scene.center = trace.center;
    scene.rows = trace.rows;
    traced(trace, scene, pixel.xy);
}
