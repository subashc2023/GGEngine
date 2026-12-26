// Traces paths through the view's models, as src/trace.rs plans it: light as it travels, the plain
// mean of the paths, as Cycles renders it. Each pixel, a thread, traces `Trace::samples` paths from
// the camera, adds what they bring to the light its earlier paths brought, unexposed, and writes
// the mean, exposed, into the view's colors for the tonemap pass.
//
// Unidirectional path tracing with next-event estimation, as pbrt-v4's `PathIntegrator` has it:
// - At each point a path reaches, next-event estimation (`direct_light`) proposes up to four
//   unshadowed direct-light estimates — one delta light (`light_proposal`), one light of a size
//   (`sized_proposal`), one emitter triangle picked by the light tree (`emitter_proposal`), and one
//   sky direction (`sky_proposal`) — selects one by streaming WRS weighted by luminance
//   (`consider_proposal`), and traces at most one shadow ray per bounce. An image sky's sun isn't
//   among the frame's lights: it lights from the sky's image. The atmosphere's cube leaves out the
//   sun's disk: its sun is a light.
// - Then a bounce by one of the point's lobes (`Lobes`): diffuse, specular, its glass's, its
//   clearcoat's, its sheen's, or the diffuse light it lets through.
// - Emitters, lights of a size (`Shone`) and the sky are found both ways, by next-event estimation
//   and by bouncing into them. Each way's light is weighed against the other's density by the power
//   heuristic (Veach, 1997, chapter 9), so their weights add to 1 for each path.
// - Emission counts wherever a path finds it: emitters light what they face. An unlit material's
//   color is its emission.
// - Bounces count as Cycles' Max Bounces counts them: at `Trace::bounces` of 0, points are lit only
//   straight from lights, emitters and the sky. Next-event estimation runs at the camera's point
//   and after each of the first `bounces` bounces; one bounce more finds only emission and the sky,
//   weighed against it, through as many blends and smooth thin walls as it passes, as Cycles'
//   `PATH_RAY_TERMINATE_AFTER_TRANSPARENT` takes it.
//   - At 0, going through smooth glass doesn't count, as it does for Cycles. So what's behind a pane
//     or in a bottle is lit too, as the raster's straight light has it.
// - From the second bounce on, Russian roulette ends dim paths, as pbrt-v4's does: a path whose
//   throughput's largest part is below 1 goes on with that chance, weighed by 1 over it. Else
//   nothing ends a path sooner but its leaving the world or scattering nothing.
// - Materials as shading.slang's `surface_of` reads them, their maps at level 0, lit by its
//   `brdf`, as the raster lights them. A metallic-roughness material's dielectric is a coat over a
//   Lambertian base, the light between them summed (dielectric.slang): the coat is Cycles'
//   Principled BSDF's specular, GGX of the dielectric's own Fresnel. Its metal is GGX of Schlick's
//   Fresnel of its color. Each GGX is scaled as Cycles' Multiscatter GGX scales it
//   (`scattered_again`, `dielectric_again`). A specular-glossiness material keeps glTF's BRDF. A
//   clearcoat covers any of them, as Cycles' Principled BSDF's Coat, but alike either way
//   (clearcoat.slang). A cloth's sheen covers it all, as its Sheen, and so again (cloth.slang).
// - What a leaf or a curtain lets through (`let_through`) is Cycles' Translucent BSDF, Lambertian
//   about its normal turned over, below the coats that its diffuse is below. Its light comes from
//   behind by next-event estimation and by a bounce there, as rough glass's does.
// - Glass is Cycles' Principled BSDF's glass (`Glass`): a solid's (`SOLID`) its GGX glass, which
//   reflects and refracts off the normals of its microsurface, and a thin wall's its thin glass,
//   OpenPBR's, which reflects what its two faces return and lets the rest through. Each reflection
//   and refraction is a bounce. Smooth, each lobe is a delta.
//   - Inside a solid, light falls by Beer and Lambert's law, as Cycles' volume stack takes it: a
//     path tracks up to four nested solids in a register-only `VolumeStack` (absorption and IOR),
//     computing relative IOR across boundaries and restoring the outer volume on exit. Shadow rays
//     pass none of a solid, as Cycles' pass nothing that refracts, and take no absorption: only a
//     light inside glass would reach a point there.
//   - Past the camera's ray, a smooth thin wall's light passes straight through, as Cycles'
//     transparent closure passes it: that isn't a bounce. Shadow rays pass it times what it lets
//     through (`visibility`), so lights behind a pane reach a path by the shadow rays of points
//     past it. They pass none of a rough wall, as Cycles' pass only what's transparent.
//   - Next-event estimation takes light through rough glass, by a shadow ray from its far side,
//     and picks emitters on both sides of it (`Lobes::both`).
// - A blended material's triangles cover their alpha's share: paths pass them with the chance
//   their alpha leaves, and shadow rays times that share. Passing isn't bouncing.
// - A masked material's triangles are hit where its alpha, at level 0, is at least its cutoff, as
//   the masked shader draws them. Over an opacity micromap (src/trace.rs), rays test only where
//   opacity.slang left the answer unknown.
// - Back faces are culled, except where a material is double-sided, as the view's draws cull them.
// - Ways below a point's shading normal's horizon carry nothing. Nor do ways below its interpolated
//   normal's, where a normal map bends past it, except a specular bounce's, as Cycles'
//   `bump_shadowing_term` has it. Bounces below its triangle's horizon end, as Cycles' samples do,
//   while next-event estimation takes light from there and leaves it to the shadow ray, as Cycles'
//   evaluation does. Where only one way finds a light, it takes all the weight (`below`,
//   `last_beneath`).
// - Shadow rays from a smooth triangle near its terminator start off it, lifted toward the smooth
//   surface its corners' normals stand for, as Cycles' Geometry Offset of 0.1 lifts them
//   (`shadow_from`). So a coarse smooth mesh's terminator doesn't step from facet to facet.
// - Height fog (`IN_AIR`) scatters paths on their way, as fog.slang's density has it: a homogeneous
//   phase function, Henyey-Greenstein's, and as much of the light scattered again as its color says.
//   Each scattering is a bounce, as Cycles' volume bounces are. Shadow rays are dimmed by what the
//   fog takes out along them, in closed form. A frame with fog traces by an entry compiled for it
//   (src/trace.rs's `KERNELS`), so the others hold none of this. An atmosphere's haze stays out.
// - The first hit is antialiased by jittering each path within its pixel: a box filter a pixel
//   wide, as Cycles' Box filter of width 1.
//
// gpu.rs's `paths_traced_through_the_cornell_box_match_cycles` holds it to Cycles, pixel by pixel.
//
// Rays find what they hit through ray queries (`trace_main`), or, on a GPU without them, by walking
// the hierarchies of boxes src/trace.rs builds with gg-bvh (`walk_main`): one over the scene's
// instances, and one over each mesh's triangles. On a Mac whose GPU traces by hardware, the entries
// that walk ask Metal instead (`METAL_RAYS`). Each finds the same triangles, front faces and
// masks, and shadow rays pass the same glass and blends. A frame with a clearcoat, with a light of
// a size, with both, or with a sheen or something translucent traces by an entry of its own
// (`trace_coated_main` and the rest).
//
// On an M5 Max under KosmicKrisp, a value held across a walk can read wrong after it, in a rare
// frame (docs/DEFECTS.md). So a kernel that walks holds little there:
// - One small struct holds all of its path or ray: `PathState`, `ReflectedRay`.
// - The scene (`Rewalked`), the frame, the surface and the material are read after the walk that
//   needs them, and read again after the next.
// - A point's shadow ray goes last, once what shades the point is let go: its light waits in a
//   `ShadowRay`, and is added by what the walk lets through.
// Reading a kernel doesn't tell whether it fails: small changes moved the rate from no frame to 4 in
// 5. After changing one, or what it includes, run tests/gpu/retrace.rs as AGENTS.md says.
//
// `Traced`, `Trace`, `TracePush` and `Instance` match `Traced`, `TraceData`, `TracePush` and
// `Instance` in src/trace.rs field for field.

// A dielectric's specular color shows in what rays find (dielectric.slang), and the diffuse light it
// lets through (shading.slang's `let_through`).
#define COLORED_COATS
#define TRANSLUCENT

#include "shading.slang"
#include "fog.slang"
#include "ggx_albedo.slang"
#include "dielectric.slang"
#include "cloth.slang"
#include "emitter_tree.slang"
#include "equirect.slang"

[[vk::binding(2, 0)]] [format("rgba16f")] RWTexture2DArray<float4> storage[];

// What memory holds at `at` now, and `x` put there now, for a kernel that reads what it or its
// workgroup wrote in the same dispatch. Without them, Metal on macOS 26 may miss the write
// (`QUICK_LOADS` in gg-gpu).
uint reread(uint* at) {
    return spirv_asm { result:$$uint = OpLoad $at Volatile|Aligned 4; };
}
uint4 reread(uint4* at) {
    return spirv_asm { result:$$uint4 = OpLoad $at Volatile|Aligned 16; };
}
void rewrite(uint* at, uint x) {
    spirv_asm { OpStore $at $x Volatile|Aligned 4; };
}
void rewrite(uint4* at, uint4 x) {
    spirv_asm { OpStore $at $x Volatile|Aligned 16; };
}

// `reread` and `rewrite` of an emitters' tree's node, whose parts fill three `uint4`s.
EmitterNode reread_node(EmitterNode* at) {
    uint4 words[3] = { reread((uint4*)at), reread((uint4*)at + 1), reread((uint4*)at + 2) };
    EmitterNode node;
    node.lo = asfloat(words[0].xyz);
    node.power = asfloat(words[0].w);
    node.hi = asfloat(words[1].xyz);
    node.packed = words[1].w;
    node.axis = asfloat(words[2].xyz);
    node.spread = asfloat(words[2].w);
    return node;
}
void rewrite_node(EmitterNode* at, EmitterNode node) {
    rewrite((uint4*)at, uint4(asuint(node.lo), asuint(node.power)));
    rewrite((uint4*)at + 1, uint4(asuint(node.hi), node.packed));
    rewrite((uint4*)at + 2, uint4(asuint(node.axis), asuint(node.spread)));
}

// What hits on an instance read, by its custom index.
struct Traced {
    // Its mesh's buffer, its header first, and its level 0's first index: addresses, as two words
    // each, as visibility.slang's runs hold them.
    uint2 vertices;
    uint2 indices;
    // Its material's index.
    uint material;
    // Its first triangle's index among the emitters, its others' following in order; `NO_EMITTERS`
    // where it gives off no light.
    uint emitters;
    // Its tint, linear RGBA multiplying the base color, alpha included, and its emissive, linear RGB
    // added to its emission: arrays, as vectors would align the struct to 16 bytes.
    float tint[4];
    float emissive[3];
    // From its mesh's counts read as UNORM, as its BLAS holds them, to the world: a 3x4's rows, as
    // its TLAS instance's transform.
    float world_from_unorm[12];
    // `TRACED_BOTH_FACES`.
    uint flags;
};

static const uint NO_EMITTERS = 0xFFFFFFFF;

// In `Traced::flags`: rays find the instance's back faces too.
static const uint TRACED_BOTH_FACES = 1;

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
    // nodes of the scene's hierarchy (`Node4`).
    uint2 scene;
    // `walk_main`'s instances (`Instance`), an address as two words; else 0.
    uint2 instances;
    // The view's size in pixels.
    uint2 size;
    // The paths each pixel took in earlier frames, and how many more it takes in this one.
    uint taken;
    uint samples;
    // The view's colors, a bindless storage image, which the paths' pass writes.
    uint target;
    // The most a path bounces, as `path` counts them.
    uint bounces;
    // How many instances `walk_main` walks: without any, its hierarchy has no node.
    uint instance_count;
    // The parts of `walk_main`'s scene, two words each, an address as two words; else 0.
    uint2 parts;
    // From the world to `walk_main`'s scene's counts: `rows * (world - center) + MIDDLE`.
    float3 center;
    float3 rows[3];
    // 1 to take rough glass's refraction unchecked, as Cycles evaluates it (`glass_scattered`).
    uint glass_as_cycles;
    // The cosine and sine of how far an image sky is turned about +Y, counterclockwise seen from
    // above, as sky.rs's `SkyImage::rotation`; 1 and 0 for the atmosphere.
    float2 sky_turn;
    // Cycles' table of what a dielectric's GGX reflects, an address as two words, for paths to
    // layer sheens and coats as Cycles does (`cycles_layer_albedo`); 0 to layer them as
    // cloth.slang, clearcoat.slang and dielectric.slang do.
    uint2 cycles_layers;
    // The resource ID of the instances Metal built, as two words that start at a multiple of 8
    // bytes (`metal_begin`), or 0 without any. `scene` is then what a frame poses.
    uint2 metal;
    // 1 to light what's inside a light's sphere, and show spheres past smooth thin glass, as Cycles
    // does (`shone_from`, `meet`).
    uint lights_as_cycles;
};

// What the passes read: the paths' (`trace_main`, `walk_main`) all; the emitters'
// (`emitters_*_main`) all but `trace`, `sums` and `sky`, and only the materials of `frame`; the
// sky's (`sky_weights_main`, `sky_main`) `frame`'s sky and `sky`; ray-traced reflections'
// (`rt_reflections_main`) `trace`, `frame`, `traced`, `coat`, missed pixels at `sums`, indirect
// dispatch count at `sky[3]`, and `RtReflectionData` at `probes`.
struct TracePush {
    Trace* trace;
    Frame* frame;
    Traced* traced;
    // Each pixel's light, summed over its paths in two `float4`s (current block sum at `2 * i`,
    // folded total at `2 * i + 1`, `i = y * width + x`), unexposed: RGB; for `rt_reflections_main`,
    // `uint*` packed missed pixels (`x | (y << 16)`).
    float4* sums;
    // Each emitter, a triangle whose material gives off light: its instance's index in `traced`
    // and its index in the instance's mesh.
    uint2* emitters;
    // The emitters' tree (emitter_tree.slang), which `emitters_*_main` build.
    EmitterNode* tree;
    // The sky's distribution, which `sky_weights_main` and `sky_main` make: its grid's cells across
    // and down, 0 to draw none, then each cell's count of 2^32ths before it, a cell's count its
    // chance of being drawn, and the last their total (`sky_direction`). For `rt_reflections_main`,
    // the indirect dispatch arguments buffer whose word 3 holds the missed-pixel count.
    uint* sky;
    // GGX's tables, as `Frame::coat` in mesh.slang, written once.
    float* coat;
    // How many emitters there are: 0 for none, or where `tree` holds too few rows for them.
    uint emitter_count;
    // Per-pass parameter for the emitters' build passes: radix bit shift (`0`, `8`, `16`, `24`) for
    // `emitters_radix_hist_main` and `emitters_radix_scatter_main`, or dispatched workgroup count
    // for `emitters_topology_main`, `emitters_partition_main`, `emitters_leaves_main` and
    // `emitters_subtrees_main` (0 falls back to `sort_groups(emitter_count)` in `subtrees`).
    uint pass_param;
    // For bounce light's probe rays: pointer to `ProbesPush` (bounce.slang); for
    // `rt_reflections_main`, pointer to `RtReflectionData`; else 0.
    ProbesPush* probes;
};
[[vk::push_constant]] ConstantBuffer<TracePush> push;

// How many pixels across and down a workgroup takes: `GROUP` in src/trace.rs.
static const uint GROUP = 8;
// PCG's 32-bit generator (O'Neill, 2014), its state seeded by `pcg2d` from the pixel and the path.
struct Random {
    uint state;
};

Random seeded(uint2 pixel, uint path) {
    Random random;
    random.state = pcg2d(uint2(pixel.x | (pixel.y << 16), path)).x;
    return random;
}

// The next of `random`'s 32-bit words, each as likely.
uint next_word(inout Random random) {
    random.state = random.state * 747796405u + 2891336453u;
    uint word = ((random.state >> ((random.state >> 28u) + 4u)) ^ random.state) * 277803737u;
    return (word >> 22u) ^ word;
}

// The next of `random`'s numbers, from 0 to below 1.
float next(inout Random random) {
    return float(next_word(random) >> 8) * (1.0 / 16777216.0);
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

// From the space of the mesh whose header is `header` to the world, by the transform of the
// instance of custom index `instance`.
float4x4 world_from_traced(Header header, uint instance) {
    return world_from_mesh(header, world_from_unorm_of(push.traced[instance]));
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

// Whether Cycles takes a lobe of GGX of `alpha` as a delta (`alpha_is_almost_specular`): alpha²
// at most 2e-10, roughness 0.0038. So glass of roughness 0 is a mirror and a straight way through.
bool almost_specular(float alpha) {
    return alpha * alpha <= 2e-10;
}

// Whether paths layer coats as Cycles does, for the GPU tests that compare them.
bool layered_as_cycles() {
    return any(push.trace->cycles_layers != 0);
}

// What Cycles' `bsdf_microfacet_estimate_albedo` takes `dielectric`'s GGX of `roughness` to reflect
// toward a view at a cosine of `mu`: by its table of Fresnel's mean rise over the lobe, linear in
// mu's square root, in roughness and in z between its entries. It counts light that scatters more
// than once as if it all came back.
float3 cycles_layer_albedo(Dielectric dielectric, float mu, float roughness) {
    float* table = bit_cast<float*>(push.trace->cycles_layers);
    float slices = sqrt(abs((dielectric.eta - 1.0) / (dielectric.eta + 1.0))) * 31.0;
    uint slice = min(uint(slices), 31);
    uint next = min(slice + 1, 31);
    float y = sqrt(saturate(mu));
    float rise = lerp(read_table(table, slice * 1024, 32, roughness, y),
                      read_table(table, next * 1024, 32, roughness, y), slices - float(slice));
    return lerp(dielectric.f0, float3(1.0), rise);
}

// `packed`, a texture's index in 28 bits and its sampler's in the top 4, at `uv`.
float4 packed_sampled(uint packed, float2 uv) {
    Texture2D texture = textures[NonUniformResourceIndex(texture_slot(packed & 0x0FFFFFFF))];
    return texture.SampleGrad(samplers[NonUniformResourceIndex(packed >> 28)], uv, float2(0.0),
                              float2(0.0));
}

// The clearcoat's map `which` of `material` at `uv`: its factor's, its roughness's or its normals'.
float4 clearcoat_sampled(Material material, uint which, float2 uv) {
    return packed_sampled(material.clearcoat_textures[which], uv);
}

// The share of `material` its clearcoat covers at `uv`, and in `roughness` how rough it is, floored
// as `roughness_of` floors the material's.
float clearcoat_factor(Material material, float2 uv, out float roughness) {
    roughness = clamp(material.clearcoat_roughness * clearcoat_sampled(material, 1, uv).g,
                      LEAST_ROUGHNESS, 1.0);
    return saturate(material.clearcoat * clearcoat_sampled(material, 0, uv).r);
}

// What `material`'s clearcoat at `uv` lets through straight, or of what lies below it gives off,
// toward a way at a cosine of `mu` to the interpolated normal: 1 less its albedo there, by the
// share it covers, as the Principled BSDF's Coat dims its emission.
float clearcoat_passes(Material material, float2 uv, float mu) {
    if (!(material.clearcoat > 0.0)) {
        return 1.0;
    }
    float roughness;
    float weight = clearcoat_factor(material, uv, roughness);
    float passed = layered_as_cycles()
        ? 1.0 - cycles_layer_albedo(clearcoat_dielectric(), mu, roughness).x
        : clearcoat_passed(mu, roughness, push.coat);
    return lerp(1.0, saturate(passed), weight);
}

// The color of `material`'s sheen at `uv`, and in `roughness` how rough it is.
float3 sheen_color(Material material, float2 uv, out float roughness) {
    roughness = clamp(material.sheen_roughness * packed_sampled(material.sheen_textures[1], uv).a,
                      LEAST_SHEEN_ROUGHNESS, 1.0);
    return saturate(material.sheen * packed_sampled(material.sheen_textures[0], uv).rgb);
}

// `clearcoat_passes` times what `material`'s sheen over the clearcoat passes: 1 less its albedo by
// its color's strongest channel, as the Principled BSDF's Sheen dims its emission.
float layers_pass(Material material, float2 uv, float mu) {
    float passed = clearcoat_passes(material, uv, mu);
    if (any(material.sheen > 0.0)) {
        float roughness;
        float3 color = sheen_color(material, uv, roughness);
        float strongest = max(color.r, max(color.g, color.b));
        passed *= 1.0 - strongest * sheen_albedo(mu, roughness, push.coat);
    }
    return passed;
}

// What candidate `primitive` of the instance of custom index `instance` lets straight through of
// light along `direction`, where its second and third corners weigh `weights`: all where it
// doesn't cover, as `covers` says. Else what its alpha leaves if it blends, and of what it covers,
// a smooth thin wall's glass's share of what its slab lets through at its interpolated normal, as
// Cycles' transparent closure passes it (`Glass`): shadow rays read no normal map. A solid's glass
// and a rough wall's pass none, as Cycles' shadow rays pass only what's transparent.
// `object_to_world` is the instance's transform.
float3 passed(Material* materials, uint instance, uint primitive, float2 weights,
              float3x4 object_to_world, float3 direction, bool probing) {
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
    if (material.transmission <= 0.0 || (!probing && (material.flags & SOLID) != 0)) {
        return float3(left);
    }
    float4 surface = sampled_at(material, 1, uv);
    float roughness = glass_roughness(material, surface);
    if (!probing && !almost_specular(through_alpha(roughness * roughness, material.ior))) {
        return float3(left);
    }
    bool glossy = (material.flags & SPECULAR_GLOSSINESS) != 0;
    float metallic = glossy ? 0.0 : saturate(material.metallic * surface.b);
    float4x4 transform = world_from_mesh(corners.header, object_to_world);
    float3 normal = normalize(w.x * turned(corners.a, transform).normal
        + w.y * turned(corners.b, transform).normal + w.z * turned(corners.c, transform).normal);
    float3 reflected;
    float3 through;
    if (probing) {
        glass_faces(material, color.rgb, max(abs(dot(normal, direction)), 1e-4), reflected,
                    through);
    } else {
        slab(abs(dot(normal, direction)), material.ior, color.rgb, reflected, through);
        through *= layers_pass(material, uv, abs(dot(normal, direction)));
    }
    return left + (1.0 - left) * (1.0 - metallic) * material.transmission * through;
}

// What paths find their hits in.
interface IScene {
    // The nearest front face `direction` finds from `origin`, or a double-sided material's back
    // face.
    Hit nearest(Material* materials, float3 origin, float3 direction);
    // The nearest face `direction` finds from `origin`, front or back, as bounce light's probes
    // find what they're inside.
    Hit nearest_face(Material* materials, float3 origin, float3 direction);
    // What reaches `origin` of the light coming along `direction` from within `reach`: the product
    // of what each tested triangle lets through (`passed`), 0 behind an untested one. Each
    // triangle is met once.
    float3 visibility(Material* materials, float3 origin, float3 direction, float reach);
    // Visibility for bounce light's probe shadow and NEE rays, passing all glass via `glass_faces`.
    float3 probe_visibility(Material* materials, float3 origin, float3 direction, float reach);
};

// Commits `query`'s candidates that cover, as `covers` says, until it ends. Inlined, as
// `no_shader_passes_a_ray_query_to_a_function` checks: the RTX 4090's driver 621.24 ignores opacity
// micromaps for a query passed to a function, though it finds the same hits
// (`path_traced_micromaps_change_no_pixel`'s broken bound passed without it). 621.47 doesn't.
[ForceInline]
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
        if (all(address == 0u)) {
            Hit hit = {};
            return hit;
        }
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

    // As `nearest`, culling no face.
    Hit nearest_face(Material* materials, float3 origin, float3 direction) {
        if (all(address == 0u)) {
            Hit hit = {};
            return hit;
        }
        RaytracingAccelerationStructure tlas =
            RaytracingAccelerationStructure(bit_cast<uint64_t>(address));
        RayDesc ray;
        ray.Origin = origin;
        ray.Direction = direction;
        ray.TMin = 0.0;
        ray.TMax = FARTHEST;
        RayQuery<RAY_FLAG_NONE> query;
        query.TraceRayInline(tlas, RAY_FLAG_NONE, 0xFF, ray);
        proceed(query, materials);
        Hit hit = {};
        hit.found = query.CommittedStatus() == COMMITTED_TRIANGLE_HIT;
        if (hit.found) {
            hit.instance = query.CommittedInstanceID();
            hit.primitive = query.CommittedPrimitiveIndex();
            hit.weights = query.CommittedTriangleBarycentrics();
            hit.object_to_world = query.CommittedObjectToWorld3x4();
        }
        return hit;
    }

    // A tested instance's candidates are non-opaque, met once each as their BLAS says (trace.rs);
    // an untested one's are opaque, and the first ends the search.
    float3 visibility(Material* materials, float3 origin, float3 direction, float reach) {
        if (all(address == 0u)) {
            return float3(1.0);
        }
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
                              query.CandidateObjectToWorld3x4(), direction, false);
            // Nothing passes: committed, it ends the search as an opaque triangle does.
            if (!any(through > 0.0)) {
                query.CommitNonOpaqueTriangleHit();
            }
        }
        return query.CommittedStatus() == COMMITTED_NOTHING ? through : float3(0.0);
    }

    float3 probe_visibility(Material* materials, float3 origin, float3 direction, float reach) {
        if (all(address == 0u)) {
            return float3(1.0);
        }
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
                              query.CandidateObjectToWorld3x4(), direction, true);
            if (!any(through > 0.0)) {
                query.CommitNonOpaqueTriangleHit();
            }
        }
        return query.CommittedStatus() == COMMITTED_NOTHING ? through : float3(0.0);
    }
};

// In a node's link: the node is a leaf. gg-bvh's `LEAF`.
static const uint LEAF = 0x80000000u;
// In a node's child link: the slot holds no child. gg-bvh's `EMPTY`.
static const uint EMPTY = 0xFFFFFFFFu;
// The links a walk keeps at most: up to 3 per 4-wide level across gg-bvh's `SCENE_DEPTH` (12)
// and `MESH_DEPTH` (16).
static const uint MOST_LINKS = 84;
// How many boxes a walk goes down through at most before its threads test the triangles they came to.
// A GPU's threads run in step, so without a limit each waits for the one with the most boxes to go.
static const uint BOXES = 3;
// The most turns a walk takes, of up to `BOXES` boxes and a leaf each. A ray in Bistro goes through
// 640 boxes and leaves at most.
//
// KosmicKrisp can lose a value a walk holds (docs/DEFECTS.md), and a link or a count lost can send
// the walk round for good. The GPU then never finishes, and macOS, which draws its windows by it,
// restarts. So a walk past this ends with what it found.
static const uint MOST_TURNS = 8192;
// A part's first word: its instance's index, and above it, that rays find the instance's back
// faces too, and that they test what they find of it (`covers` and `passed`).
static const uint INSTANCE = 0x3FFFFFFFu;
static const uint BOTH_FACES = 0x40000000u;
static const uint TESTED = 0x80000000u;
// The middle of a hierarchy's counts.
static const float3 MIDDLE = float3(32767.5);
// What a walk is for: the nearest hit, what passes along the ray (`IScene::visibility`), the
// nearest face front or back (`IScene::nearest_face`), or probe visibility (`IScene::probe_visibility`).
static const uint NEAREST = 0;
static const uint THROUGH = 1;
static const uint FACES = 2;
static const uint PROBE_THROUGH = 3;

// A 4-wide node of a hierarchy (BVH4), as gg-bvh builds it: up to four children's boxes in
// structure-of-arrays 16-bit counts (`min | max << 16`), and their four links.
//
// - Unused slots have link `EMPTY`.
// - A mesh's leaf's link is `LEAF`, one less than its triangle count in bits 28 to 30, and where
//   its first triangle is among the mesh's `MeshTriangle`s in the low 28.
// - The scene's leaf's link is `LEAF` and its part's index.
// - Any other non-empty link is its child `Node4`'s index.
struct Node4 {
    uint4 x;
    uint4 y;
    uint4 z;
    uint4 links;
};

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
    // Its mesh's nodes (`Node4`) and triangles (`MeshTriangle`): addresses, as two words each.
    uint2 nodes;
    uint2 triangles;
};

// 1 over each of `direction`'s parts, a part of 0 as a tiny one: so no slab's end is 0 times
// infinity, which is no number.
float3 inverse_of(float3 direction) {
    return 1.0 / select(abs(direction) < 1.0e-20, float3(1.0e-20), direction);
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

// Puts two links and how far off their boxes are in the order of those distances. By choices, not a
// branch, which threads in step would each wait out.
void in_order(inout float first, inout uint first_link, inout float last, inout uint last_link) {
    bool swapped = first > last;
    float nearer = select(swapped, last, first);
    last = select(swapped, first, last);
    first = nearer;
    uint nearer_link = select(swapped, last_link, first_link);
    last_link = select(swapped, first_link, last_link);
    first_link = nearer_link;
}

// The scene as `walk_main` finds it, as gg-bvh's `Scene` is: the nodes of its hierarchy, the
// parts its leaves hold, its instances and how many there are, and its counts in the world.
//
// A part is a subtree of an instance's mesh's hierarchy: its two words are its instance's index
// with `BOTH_FACES` and `TESTED`, and the subtree's root's link.
struct Walked : IScene {
    Node4* nodes;
    uint2* parts;
    Instance* instances;
    uint count;
    float3 center;
    float3 rows[3];

    // What `direction` finds from `origin` before `reach`: front faces, or a double-sided
    // material's back faces (`FACES` tests all faces). `hit` is what another way found at `reach`,
    // if anything, and it's returned where the walk finds nothing nearer. A walk holds one hit
    // however it starts, as KosmicKrisp loses values the more a walk holds.
    //
    // - `NEAREST` / `FACES`: the nearest hit, where a tested instance's material covers. Each hit
    //   shortens `reach`, and stacked nodes whose entry distance exceeds `reach` are skipped on
    //   pop.
    // - `THROUGH` / `PROBE_THROUGH`: every triangle within `reach`, each once, as gg-bvh holds
    //   each triangle in one leaf and a walk visits each leaf once. `through` is multiplied by
    //   what each tested one lets through (`passed`), and set to 0 at an untested one. The walk
    //   ends once it's 0, and finds no hit.
    //
    // A walk descends both 4-wide hierarchies in one loop, nearer children first, pushing farther
    // hits onto the stack. Boxes have an inner loop of their own, of `BOXES` at most, and then comes
    // a leaf, if the walk is at one.
    //
    // The last pop ends the walk before it turns the ray back to the scene's counts, so it sets no
    // variable on the way out. Set there, `inv.y` was read now and then in place of a value the
    // shader computed after the walk, on an M5 Max under KosmicKrisp (docs/DEFECTS.md).
    Hit walk<let MODE : uint>(Material* materials, float3 origin, float3 direction, float reach,
                              Hit hit, inout float3 through) {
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
        // Written before it's read: a link is kept before `kept` counts it. `enters` is guarded by
        // `MODE == NEAREST || MODE == FACES` so NIR dead-eliminates it from `THROUGH` and
        // `PROBE_THROUGH`.
        uint links[MOST_LINKS + 3];
        float enters[MOST_LINKS + 3];
        uint kept = 0;
        uint link = 0u;
        // The ray where the walk is, in the scene's counts or a mesh's: from `o`, t counted from
        // `start`, `inv` its direction's `inverse_of`.
        bool in_mesh = false;
        Node4* at = nodes;
        float3 o = scene_from;
        float3 inv = scene_inverse;
        float start = scene_start;
        // The mesh the walk is in: the links its part's walk began over, its instance, and the
        // precomputed permuted shear basis for Woop's watertight triangle test.
        uint floor_kept = 0;
        uint index = 0;
        MeshTriangle* triangles = (MeshTriangle*)nodes;
        bool both = false;
        bool tested = false;
        float3 basis_x = float3(1.0, 0.0, 0.0);
        float3 basis_y = float3(0.0, 1.0, 0.0);
        float3 basis_z = float3(0.0, 0.0, 1.0);
        for (uint turn = 0u; turn < MOST_TURNS; turn++) {
            // Down the 4-wide boxes to a leaf, by a few of them, or until no link is left.
            bool left = false;
            for (uint box = 0u; box < BOXES && (link & LEAF) == 0u; box++) {
                Node4 n = at[link];
                float tmin_ray = -start;
                float tmax_ray = reach - start;
                float4 tx0 = (float4(n.x & 0xFFFFu) - o.x) * inv.x;
                float4 tx1 = (float4(n.x >> 16u) - o.x) * inv.x;
                float4 tnear = max(min(tx0, tx1), float4(tmin_ray));
                float4 tfar = max(tx0, tx1);

                float4 ty0 = (float4(n.y & 0xFFFFu) - o.y) * inv.y;
                float4 ty1 = (float4(n.y >> 16u) - o.y) * inv.y;
                tnear = max(tnear, min(ty0, ty1));
                tfar = min(tfar, max(ty0, ty1));

                float4 tz0 = (float4(n.z & 0xFFFFu) - o.z) * inv.z;
                float4 tz1 = (float4(n.z >> 16u) - o.z) * inv.z;
                tnear = max(tnear, min(tz0, tz1));
                tfar = min(tfar, max(tz0, tz1));

                // Later by more than the ends round off: a ray along a face of the box is in it
                // (Ize, "Robust BVH Ray Traversal", 2013).
                tfar += abs(tfar) * 4.0e-7;
                bool h0 = n.links.x != EMPTY && tnear.x <= tfar.x && tnear.x <= tmax_ray;
                bool h1 = n.links.y != EMPTY && tnear.y <= tfar.y && tnear.y <= tmax_ray;
                bool h2 = n.links.z != EMPTY && tnear.z <= tfar.z && tnear.z <= tmax_ray;
                bool h3 = n.links.w != EMPTY && tnear.w <= tfar.w && tnear.w <= tmax_ray;
                uint mask = (h0 ? 1u : 0u) | (h1 ? 2u : 0u) | (h2 ? 4u : 0u) | (h3 ? 8u : 0u);
                if (mask == 0u) {
                    for (;;) {
                        if (kept == 0u) {
                            left = true;
                            break;
                        }
                        if (in_mesh && kept == floor_kept) {
                            in_mesh = false;
                            at = nodes;
                            o = scene_from;
                            inv = scene_inverse;
                            start = scene_start;
                        }
                        kept = min(kept, MOST_LINKS) - 1u;
                        if ((MODE == NEAREST || MODE == FACES) && enters[kept] > reach) {
                            continue;
                        }
                        link = links[kept];
                        break;
                    }
                    if (left) {
                        break;
                    }
                } else if ((mask & (mask - 1u)) == 0u) {
                    link = h0 ? n.links.x : (h1 ? n.links.y : (h2 ? n.links.z : n.links.w));
                } else {
                    float4 te = tnear + start;
                    // Finite float keys instead of bit-reinterpreted `EMPTY` (`0xFFFFFFFF`, a NaN):
                    // KosmicKrisp canonicalizes NaN payloads to `0x7FC00000`, which would fail
                    // `!= EMPTY` and push empty slots. Missed lanes carry `l = EMPTY` directly.
                    float k0 = h0 ? max(te.x, 0.0) : 3.4e38;
                    float k1 = h1 ? max(te.y, 0.0) : 3.4e38;
                    float k2 = h2 ? max(te.z, 0.0) : 3.4e38;
                    float k3 = h3 ? max(te.w, 0.0) : 3.4e38;
                    uint l0 = h0 ? n.links.x : EMPTY;
                    uint l1 = h1 ? n.links.y : EMPTY;
                    uint l2 = h2 ? n.links.z : EMPTY;
                    uint l3 = h3 ? n.links.w : EMPTY;
                    // 5-comparator sorting network on finite entry distances (misses sort last).
                    in_order(k0, l0, k1, l1);
                    in_order(k2, l2, k3, l3);
                    in_order(k0, l0, k2, l2);
                    in_order(k1, l1, k3, l3);
                    in_order(k1, l1, k2, l2);
                    // Each is written, and a miss isn't counted, so the next goes over it: threads
                    // in step would each wait out a branch.
                    kept = min(kept, MOST_LINKS);
                    uint3 later = uint3(l3, l2, l1);
                    float3 later_enters = float3(k3, k2, k1);
                    for (uint i = 0u; i < 3u; i++) {
                        links[kept] = later[i];
                        if (MODE == NEAREST || MODE == FACES) {
                            enters[kept] = later_enters[i];
                        }
                        kept += later[i] != EMPTY ? 1u : 0u;
                    }
                    link = l0;
                }
            }
            if (left) {
                break;
            }
            if ((link & LEAF) == 0u) {
                continue;
            }
            if (!in_mesh) {
                // A part: the walk goes on in its mesh's counts, from its subtree's root.
                uint2 part = parts[link & ~LEAF];
                index = part.x & INSTANCE;
                both = (part.x & BOTH_FACES) != 0u;
                tested = (part.x & TESTED) != 0u;
                float4 to_counts[3] = instances[index].counts_from_world;
                // The direction keeps its length there, so a t is the same t in the world.
                float3 mesh_o = float3(dot(to_counts[0].xyz, origin) + to_counts[0].w,
                                       dot(to_counts[1].xyz, origin) + to_counts[1].w,
                                       dot(to_counts[2].xyz, origin) + to_counts[2].w);
                float3 d = float3(dot(to_counts[0].xyz, direction),
                                  dot(to_counts[1].xyz, direction),
                                  dot(to_counts[2].xyz, direction));
                at = bit_cast<Node4*>(instances[index].nodes);
                triangles = bit_cast<MeshTriangle*>(instances[index].triangles);
                start = started(mesh_o, d);
                o = mesh_o + d * start;
                inv = inverse_of(d);
                // Precomputed permuted shear basis where the ray runs along +Z from `o` (Woop et
                // al., "Watertight Ray/Triangle Intersection", 2013): each triangle subtracts `o`
                // from its corners before projecting, so shared edges shear identically.
                float3 size = abs(d);
                if (size.x > size.y && size.x > size.z) {
                    float inv_z = 1.0 / d.x;
                    basis_x = float3(-d.y * inv_z, 1.0, 0.0);
                    basis_y = float3(-d.z * inv_z, 0.0, 1.0);
                    basis_z = float3(inv_z, 0.0, 0.0);
                    if (d.x < 0.0) {
                        float3 swapped = basis_x;
                        basis_x = basis_y;
                        basis_y = swapped;
                    }
                } else if (size.y > size.z) {
                    float inv_z = 1.0 / d.y;
                    basis_x = float3(0.0, -d.z * inv_z, 1.0);
                    basis_y = float3(1.0, -d.x * inv_z, 0.0);
                    basis_z = float3(0.0, inv_z, 0.0);
                    if (d.y < 0.0) {
                        float3 swapped = basis_x;
                        basis_x = basis_y;
                        basis_y = swapped;
                    }
                } else {
                    float inv_z = 1.0 / d.z;
                    basis_x = float3(1.0, 0.0, -d.x * inv_z);
                    basis_y = float3(0.0, 1.0, -d.y * inv_z);
                    basis_z = float3(0.0, 0.0, inv_z);
                    if (d.z < 0.0) {
                        float3 swapped = basis_x;
                        basis_x = basis_y;
                        basis_y = swapped;
                    }
                }
                in_mesh = true;
                floor_kept = kept;
                link = part.y;
                continue;
            }
            uint first = link & 0x0FFFFFFFu;
            uint held = ((link >> 28u) & 7u) + 1u;
            for (uint i = 0u; i < held; i++) {
                MeshTriangle met = triangles[first + i];
                uint primitive = met.number;
                float3 a = float3(met.a_xy & 0xFFFFu, met.a_xy >> 16u, met.a_z_b_x & 0xFFFFu) - o;
                float3 b = float3(met.a_z_b_x >> 16u, met.b_yz & 0xFFFFu, met.b_yz >> 16u) - o;
                float3 c = float3(met.c_xy & 0xFFFFu, met.c_xy >> 16u, met.c_z & 0xFFFFu) - o;
                float2 sa = float2(dot(basis_x, a), dot(basis_y, a));
                float2 sb = float2(dot(basis_x, b), dot(basis_y, b));
                float2 sc = float2(dot(basis_x, c), dot(basis_y, c));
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
                if (sum == 0.0 || (sum < 0.0 && !both && MODE != FACES)) {
                    continue;
                }
                float t =
                    (u * dot(basis_z, a) + v * dot(basis_z, b) + w * dot(basis_z, c)) / sum + start;
                if (!(t > 0.0 && t < reach)) {
                    continue;
                }
                float2 weights = float2(v, w) / sum;
                if (MODE == THROUGH || MODE == PROBE_THROUGH) {
                    if (tested) {
                        float3x4 world_from_unorm = world_from_unorm_of(push.traced[index]);
                        through *= passed(materials, index, primitive, weights, world_from_unorm,
                                          direction, MODE == PROBE_THROUGH);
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
            for (;;) {
                if (kept == 0u) {
                    left = true;
                    break;
                }
                if (in_mesh && kept == floor_kept) {
                    in_mesh = false;
                    at = nodes;
                    o = scene_from;
                    inv = scene_inverse;
                    start = scene_start;
                }
                kept = min(kept, MOST_LINKS) - 1u;
                if ((MODE == NEAREST || MODE == FACES) && enters[kept] > reach) {
                    continue;
                }
                link = links[kept];
                break;
            }
            if (left) {
                break;
            }
        }
        return hit;
    }

    Hit nearest(Material* materials, float3 origin, float3 direction) {
        float3 unused = float3(1.0);
        Hit hit = {};
        hit = walk<NEAREST>(materials, origin, direction, FARTHEST, hit, unused);
        if (hit.found) {
            hit.object_to_world = world_from_unorm_of(push.traced[hit.instance]);
        }
        return hit;
    }

    Hit nearest_face(Material* materials, float3 origin, float3 direction) {
        float3 unused = float3(1.0);
        Hit hit = {};
        hit = walk<FACES>(materials, origin, direction, FARTHEST, hit, unused);
        if (hit.found) {
            hit.object_to_world = world_from_unorm_of(push.traced[hit.instance]);
        }
        return hit;
    }

    float3 visibility(Material* materials, float3 origin, float3 direction, float reach) {
        float3 through = float3(1.0);
        Hit none = {};
        walk<THROUGH>(materials, origin, direction, reach, none, through);
        return through;
    }

    float3 probe_visibility(Material* materials, float3 origin, float3 direction, float reach) {
        float3 through = float3(1.0);
        Hit none = {};
        walk<PROBE_THROUGH>(materials, origin, direction, reach, none, through);
        return through;
    }
};

// The scene `trace` has a walk find.
Walked walked_scene(Trace trace) {
    Walked scene;
    scene.nodes = bit_cast<Node4*>(trace.scene);
    scene.parts = bit_cast<uint2*>(trace.parts);
    scene.instances = bit_cast<Instance*>(trace.instances);
    scene.count = trace.instance_count;
    scene.center = trace.center;
    scene.rows = trace.rows;
    return scene;
}

#if defined(METAL_RAYS)
// The first of the marks that stand for a ray's steps, a word each: gg-gpu's metal.mm writes each
// load and store of one as Metal's own step as the driver compiles the shader. No memory is there,
// and a mark has to be known as the shader compiles, so no loop counts through them.
static const uint2 METAL_MARKS = uint2(0u, 0x67670000u);

uint metal_read(uint mark) {
    return reread(bit_cast<uint*>(METAL_MARKS + uint2(4u * mark, 0u)));
}
void metal_write(uint mark, uint x) {
    rewrite(bit_cast<uint*>(METAL_MARKS + uint2(4u * mark, 0u)), x);
}

// Begins a ray through the instances Metal built (`Trace::metal`), whose candidates are the
// triangles found on tested instances. `culling` passes back faces of what isn't double-sided, and
// `first` ends the ray at any hit.
void metal_begin(float3 origin, float3 direction, float reach, bool culling, bool first) {
    uint2 scene = bit_cast<uint2>(&push.trace->metal);
    metal_write(0, scene.x);
    metal_write(1, scene.y);
    metal_write(2, asuint(origin.x));
    metal_write(3, asuint(origin.y));
    metal_write(4, asuint(origin.z));
    metal_write(5, asuint(direction.x));
    metal_write(6, asuint(direction.y));
    metal_write(7, asuint(direction.z));
    metal_write(8, asuint(reach));
    metal_write(9, (culling ? 1u : 0u) | (first ? 2u : 0u));
}
// Goes on to the next candidate, false once there is none.
bool metal_next() {
    return metal_read(10) != 0u;
}
// The candidate, as an instance, a triangle and its weights, and taking it as the nearest hit.
Hit metal_candidate() {
    Hit hit = {};
    hit.instance = metal_read(11);
    hit.primitive = metal_read(12);
    hit.weights = float2(asfloat(metal_read(13)), asfloat(metal_read(14)));
    return hit;
}
void metal_commit() {
    metal_write(15, 1u);
}
// The nearest hit once no candidate is left, and how far it is.
Hit metal_hit(out float away) {
    Hit hit = {};
    hit.found = metal_read(16) != 0u;
    away = FARTHEST;
    if (hit.found) {
        hit.instance = metal_read(17);
        hit.primitive = metal_read(18);
        hit.weights = float2(asfloat(metal_read(19)), asfloat(metal_read(20)));
        away = asfloat(metal_read(21));
    }
    return hit;
}

// The scene as `walk_main` and the others find it on a Mac whose GPU traces rays by hardware: the
// instances Metal built. Poses move skinned meshes' triangles, so rays walk those, nothing else.
struct Rewalked : IScene {
    Hit nearest_of<let MODE : uint>(Material* materials, float3 origin, float3 direction) {
        Hit hit = {};
        float away = FARTHEST;
        if (any(push.trace->metal != 0u)) {
            metal_begin(origin, direction, FARTHEST, MODE == NEAREST, false);
            while (metal_next()) {
                Hit met = metal_candidate();
                if (covers(materials, met.instance, met.primitive, met.weights)) {
                    metal_commit();
                }
            }
            hit = metal_hit(away);
        }
        if (push.trace->instance_count != 0u) {
            float3 unused = float3(1.0);
            hit = walked_scene(*push.trace).walk<MODE>(materials, origin, direction, away, hit,
                                                       unused);
        }
        if (hit.found) {
            hit.object_to_world = world_from_unorm_of(push.traced[hit.instance]);
        }
        return hit;
    }

    float3 through<let MODE : uint>(Material* materials, float3 origin, float3 direction,
                                    float reach) {
        float3 left = float3(1.0);
        if (any(push.trace->metal != 0u)) {
            metal_begin(origin, direction, reach, true, true);
            while (metal_next()) {
                Hit met = metal_candidate();
                left *= passed(materials, met.instance, met.primitive, met.weights,
                               world_from_unorm_of(push.traced[met.instance]), direction,
                               MODE == PROBE_THROUGH);
                // Nothing passes: taken, it ends the ray as an untested triangle does.
                if (!any(left > 0.0)) {
                    metal_commit();
                }
            }
            if (metal_read(16) != 0u) {
                return float3(0.0);
            }
        }
        if (push.trace->instance_count != 0u) {
            Hit none = {};
            walked_scene(*push.trace).walk<MODE>(materials, origin, direction, reach, none, left);
        }
        return left;
    }

    Hit nearest(Material* materials, float3 origin, float3 direction) {
        return nearest_of<NEAREST>(materials, origin, direction);
    }

    Hit nearest_face(Material* materials, float3 origin, float3 direction) {
        return nearest_of<FACES>(materials, origin, direction);
    }

    float3 visibility(Material* materials, float3 origin, float3 direction, float reach) {
        return through<THROUGH>(materials, origin, direction, reach);
    }

    float3 probe_visibility(Material* materials, float3 origin, float3 direction, float reach) {
        return through<PROBE_THROUGH>(materials, origin, direction, reach);
    }
};
#else
// The scene as `walk_main`, `probes_main` and `rt_reflections_main` walk it: read anew by each walk,
// so that nothing of it is held from one to the next (`PathState`, `probe_light`, `ReflectedRay`).
struct Rewalked : IScene {
    Hit nearest(Material* materials, float3 origin, float3 direction) {
        return walked_scene(*push.trace).nearest(materials, origin, direction);
    }

    Hit nearest_face(Material* materials, float3 origin, float3 direction) {
        return walked_scene(*push.trace).nearest_face(materials, origin, direction);
    }

    float3 visibility(Material* materials, float3 origin, float3 direction, float reach) {
        return walked_scene(*push.trace).visibility(materials, origin, direction, reach);
    }

    float3 probe_visibility(Material* materials, float3 origin, float3 direction, float reach) {
        return walked_scene(*push.trace).probe_visibility(materials, origin, direction, reach);
    }
};
#endif

// What a hit found of its mesh, in the world: its material, the point, its interpolated normal and
// tangent as shading takes them, its UV, its vertices' color times its tint, its emissive, the
// triangle's unit normal on the side its mesh winds counterclockwise, whether the ray came from that
// side, the triangle's area, whether its corners' normals are alike, as on a flat face, and how far
// shadow rays start off it at most (`lifted_by`), toward the ray and, through glass, away from it:
// 0 on a flat face, as Cycles lifts none there.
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
    float area;
    // The triangle's area in UV.
    float uv_area;
    bool flat;
    float3 lifted;
    float3 lifted_far;
};

// How far corner `corner`'s tangent plane lies over `p` on the side `side` of its triangle of
// corners `corner`, `q` and `r`, raised by the farther of `q` and `r` over that plane on that side:
// 0 at least. Cycles' bound on `lifted_by`'s patch.
float over(Vertex corner, Vertex q, Vertex r, float3 p, float side) {
    float3 at = corner.position;
    float farther = max(max(side * dot(q.position - at, corner.normal),
                            side * dot(r.position - at, corner.normal)), 0.0);
    return max(side * dot(at - p, corner.normal) + farther, 0.0);
}

// How far a shadow ray from where corners `a`, `b` and `c` weigh `w` starts off their triangle at
// most, toward the smooth surface their normals stand for, in the world by `linear` from their
// mesh's space; on the side of `toward`, the triangle's unit normal toward the view. Hanika's
// offset ("Hacking the Shadow Terminator", Ray Tracing Gems II, 2021), as Cycles'
// `shadow_ray_smooth_surface_offset` takes it: a quadratic patch through the corners whose
// normals there are theirs, at least half of it, kept below the corners' tangent planes. Along
// the interpolated normal, unnormalized, as Cycles' is. 0 where the corners' normals are the
// triangle's.
float3 lifted_by(Vertex a, Vertex b, Vertex c, float3 w, float3x3 linear, float3 toward) {
    float3 p = w.x * a.position + w.y * b.position + w.z * c.position;
    float3 n = mul(linear, w.x * a.normal + w.y * b.normal + w.z * c.normal);
    // Each edge's bend, how far its corners' normals part along it, and the patch over the point.
    float ab = dot(a.normal - b.normal, a.position - b.position);
    float ac = dot(a.normal - c.normal, a.position - c.position);
    float bc = dot(b.normal - c.normal, b.position - c.position);
    float patch = ab * w.x * w.y + ac * w.x * w.z + bc * w.y * w.z;
    // On the interpolated normal's side of the triangle, or its other where that faces away.
    float side = dot(n, toward) > 0.0 ? 1.0 : -1.0;
    float under = min(min(over(a, b, c, p, side), over(b, a, c, p, side)), over(c, a, b, p, side));
    float h = side > 0.0 ? max(under, patch * 0.5) : min(-under, patch * 0.5);
    return n * h;
}

// The area in UV of the triangle of corners `a`, `b` and `c`.
float uv_area_of(Vertex a, Vertex b, Vertex c) {
    float2 ab = b.uv - a.uv;
    float2 ac = c.uv - a.uv;
    return 0.5 * abs(ab.x * ac.y - ab.y * ac.x);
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
    float3 crossed = cross(wb - wa, wc - wa);
    // A mirroring transform reverses the winding the cross product follows.
    out.geometric = normalize(crossed) * ta.side;
    out.front = dot(out.geometric, direction) < 0.0;
    out.area = 0.5 * length(crossed);
    out.uv_area = uv_area_of(a, b, c);
    out.flat = all(a.normal == b.normal) && all(b.normal == c.normal);
    float3 toward = out.front ? out.geometric : -out.geometric;
    out.lifted = out.flat ? float3(0.0) : lifted_by(a, b, c, w, (float3x3)transform, toward);
    out.lifted_far = out.flat || out.material.transmission <= 0.0
        ? float3(0.0)
        : lifted_by(a, b, c, w, (float3x3)transform, -toward);
    return out;
}

// Analytical UV and unit vertex-normal differentials across an RT reflection ray-cone footprint.
struct HitDiffs {
    float2 duv_1;
    float2 duv_2;
    float3 dn_1;
    float3 dn_2;
};

// True when `x` is finite (neither NaN nor ±Inf), preserving negative values (unlike `finite()`).
bool is_finite_f32(float x) {
    return (asuint(x) & 0x7F800000u) != 0x7F800000u;
}

// Replaces non-finite lanes of a signed 2D derivative with 0 while keeping negative values intact.
float2 finite_deriv2(float2 v) {
    return float2(is_finite_f32(v.x) ? v.x : 0.0, is_finite_f32(v.y) ? v.y : 0.0);
}

// Replaces non-finite lanes of a signed 3D derivative with 0 while keeping negative values intact.
float3 finite_deriv3(float3 v) {
    return float3(is_finite_f32(v.x) ? v.x : 0.0, is_finite_f32(v.y) ? v.y : 0.0,
                  is_finite_f32(v.z) ? v.z : 0.0);
}

// Unpacks `hit` as `found` does, and computes ray-cone texture UV and unit vertex-normal
// differentials across the circular cone of width `spread_angle * (d_eye + hit_dist)` projected
// onto the triangle plane with grazing clamp `0.15`.
Found found_with_diffs(Material* materials, Hit hit, float3 direction, float3 ray_start,
                       float d_eye, float spread_angle, out HitDiffs diffs) {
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
    float3 e1 = wb - wa;
    float3 e2 = wc - wa;
    float3 crossed = cross(e1, e2);
    float cross_len2 = dot(crossed, crossed);
    // A mirroring transform reverses the winding the cross product follows.
    out.geometric = normalize(crossed) * ta.side;
    out.front = dot(out.geometric, direction) < 0.0;
    out.area = 0.5 * length(crossed);
    out.uv_area = uv_area_of(a, b, c);
    out.flat = all(a.normal == b.normal) && all(b.normal == c.normal);
    float3 toward = out.front ? out.geometric : -out.geometric;
    out.lifted = out.flat ? float3(0.0) : lifted_by(a, b, c, w, (float3x3)transform, toward);
    out.lifted_far = out.flat || out.material.transmission <= 0.0
        ? float3(0.0)
        : lifted_by(a, b, c, w, (float3x3)transform, -toward);

    diffs = {};
    float hit_dist = distance(ray_start, out.world);
    float cone_width = spread_angle * (d_eye + hit_dist);
    if (cross_len2 > 1.0e-20 && cone_width > 0.0 && is_finite_f32(cone_width)) {
        float3 t1;
        float3 t2;
        basis(direction, t1, t2);
        float3 a1 = cone_width * t1;
        float3 a2 = cone_width * t2;
        float n_dot_r = dot(out.geometric, direction);
        float denom = (n_dot_r >= 0.0 ? 1.0 : -1.0) * max(abs(n_dot_r), 0.15);
        float3 dp1 = a1 - direction * (dot(a1, out.geometric) / denom);
        float3 dp2 = a2 - direction * (dot(a2, out.geometric) / denom);

        float inv_cross_len2 = 1.0 / cross_len2;
        float3 grad_b1 = cross(e2, crossed) * inv_cross_len2;
        float3 grad_b2 = cross(crossed, e1) * inv_cross_len2;
        float2 db1 = float2(dot(grad_b1, dp1), dot(grad_b2, dp1));
        float2 db2 = float2(dot(grad_b1, dp2), dot(grad_b2, dp2));

        float2 duv_e1 = b.uv - a.uv;
        float2 duv_e2 = c.uv - a.uv;
        diffs.duv_1 = finite_deriv2(duv_e1 * db1.x + duv_e2 * db1.y);
        diffs.duv_2 = finite_deriv2(duv_e1 * db2.x + duv_e2 * db2.y);

        if (!out.flat) {
            float n_len2 = dot(out.normal, out.normal);
            if (n_len2 > 1.0e-12) {
                float inv_n_len = rsqrt(n_len2);
                float3 n_hat = out.normal * inv_n_len;
                float3 dn_e1 = tb.normal - ta.normal;
                float3 dn_e2 = tc.normal - ta.normal;
                float3 raw_dn1 = dn_e1 * db1.x + dn_e2 * db1.y;
                float3 raw_dn2 = dn_e1 * db2.x + dn_e2 * db2.y;
                diffs.dn_1 = finite_deriv3((raw_dn1 - n_hat * dot(n_hat, raw_dn1)) * inv_n_len);
                diffs.dn_2 = finite_deriv3((raw_dn2 - n_hat * dot(n_hat, raw_dn2)) * inv_n_len);
            }
        }
    }
    return out;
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

// GGX's distribution of normals of `alpha2` at unit normal `h`, about +Z.
float ggx_distribution(float3 h, float alpha2) {
    float spread = ggx_spread(float3(-h.y, h.x, 0.0), h.z, alpha2);
    return alpha2 / (PI * spread * spread);
}

// The density by solid angle with which GGX's normals of `alpha2` visible from `v` reflect `v` to
// `l`, both about the normal, as `visible_normal` draws them: D(h) G1(v) / (4 v.z).
float specular_density(float3 v, float3 l, float alpha2) {
    float3 h = normalize(v + l);
    return ggx_distribution(h, alpha2) / ((1.0 + smith_lambda(v, alpha2)) * 4.0 * v.z);
}

// The density by solid angle with which GGX's normals about `coat`'s visible from `view` reflect it
// to `way`, both in the world: `specular_density` about a normal of its own. 0 below its horizon.
float clearcoat_density(Clearcoat coat, float3 view, float3 way) {
    if (!(dot(coat.normal, way) > 0.0)) {
        return 0.0;
    }
    float3 h = normalize(view + way);
    float n_dot_h = dot(coat.normal, h);
    float spread = ggx_spread(cross(coat.normal, h), n_dot_h, clearcoat_alpha2(coat));
    float shadowed = 1.0 + smith_lambda(float3(0.0, 0.0, coat.n_dot_v), clearcoat_alpha2(coat));
    return clearcoat_alpha2(coat) / (PI * spread * spread * shadowed * 4.0 * coat.n_dot_v);
}

// What a solid's glass of relative IOR `eta` and `roughness`, tinted by `tint` each crossing,
// scatters in all over what it scatters once, seen at a cosine of `mu`, from GGX's tables
// `tables`: Cycles' Multiscatter GGX, as its `microfacet_ggx_preserve_energy` scales its glass.
// - E is its albedo scattering once, untinted: `GGX_GLASS_E`, or `GGX_GLASS_INV_E` leaving the
//   denser side, linear in mu's square root, in roughness and in z, ((IOR - 1) / (IOR + 1))^(1/2),
//   the IOR 1 or more.
// - The scale is 1 + F (1 - E) / E, F the tint's sum over the bounces between the microsurface's
//   normals, tint Ē / (1 - tint (1 - Ē)), Ē E's mean: Kulla and Conty's F_ms over F, as
//   ggx_albedo.slang's `scattered_again` takes a metal's Fresnel. Untinted, it's 1 / E.
float3 glass_again(float eta, float mu, float roughness, float3 tint, float* tables) {
    bool leaving = eta < 1.0;
    float ior = leaving ? 1.0 / eta : eta;
    uint first = leaving ? GLASS_INV_E_FIRST : GLASS_E_FIRST;
    uint means = leaving ? GLASS_INV_E_AVG_FIRST : GLASS_E_AVG_FIRST;
    float z = sqrt((ior - 1.0) / (ior + 1.0));
    float y = sqrt(saturate(mu));
    float slices = saturate(z) * 31.0;
    uint slice = min(uint(slices), 31);
    uint next = min(slice + 1, 31);
    float albedo = lerp(read_table(tables, first + slice * 1024, 32, roughness, y),
                        read_table(tables, first + next * 1024, 32, roughness, y),
                        slices - float(slice));
    float mean = read_table(tables, means, 32, roughness, z);
    float3 bounced = tint * mean / (1.0 - tint * (1.0 - mean));
    return 1.0 + bounced * ((1.0 - albedo) / albedo);
}

// A point's glass: Cycles' Principled BSDF's, of weight (1 - metallic) times the transmission, as
// it weighs its glass beside the coat and the base (shading.slang's `surface_of`).
// - A solid's (`SOLID`) is its GGX glass: off each normal of its microsurface, it reflects the
//   dielectric's Fresnel, white, and refracts the rest by Snell's law (Walter et al., "Microfacet
//   Models for Refraction through Rough Surfaces", 2007), tinted by the base color's square root,
//   so light that passes in and out takes the base color.
// - A thin wall's is its thin glass, OpenPBR's thin-walled dielectric (dielectric.slang's `slab`).
//   It reflects what its faces return by GGX of Fresnel 1, and lets the rest through by GGX of the
//   view mirrored through its face, roughened (`through_alpha`): one lobe for two refractions.
// - Each lobe is scaled for the light it scatters more than once, as Cycles' Multiscatter GGX
//   scales it (`glass_again`, and for a thin wall's 1 over ggx_albedo.slang's `ggx_albedo`).
// - Smooth, each lobe is a delta (`almost_specular`).
struct Glass {
    // (1 - metallic) times the transmission; 0 for no glass.
    float weight;
    bool thin;
    // GGX's alpha, roughness squared, of its reflection, and of a solid's refraction or a thin
    // wall's transmission.
    float alpha;
    float alpha_through;
    // A solid's IOR, the far side's over the near side's, and its tint each crossing.
    float eta;
    float3 tint;
    // A solid's scale for the light scattered more than once; a thin wall's reflection's in `x`,
    // its transmission's in `y`.
    float3 again;
    // What it reflects and lets through toward the view per unit of light from those ways, times
    // its weight, before the scale: a solid's off its face, and a thin wall's slab's. Its lobes'
    // shares go by them.
    float3 reflected;
    float3 passed;
    // A smooth solid's way in, about the normal: 0 past total internal reflection.
    float3 way_in;
};

// No glass: it scatters nothing.
Glass no_glass() {
    Glass glass = {};
    return glass;
}

// A solid's glass of weight `weight`, `roughness`, relative IOR `eta` and tint `tint`, seen from
// `v` about its normal, from GGX's tables `tables`. None seen from below its normal, where Cycles'
// glass scatters nothing.
Glass solid_glass(float weight, float roughness, float eta, float3 tint, float3 v, float* tables) {
    Glass glass = no_glass();
    if (!(v.z > 0.0) || !(weight > 0.0) || !(eta > 0.0)) {
        return glass;
    }
    if (abs(eta - 1.0) < 1e-4) {
        glass.weight = weight;
        glass.alpha = 0.0;
        glass.alpha_through = 0.0;
        glass.eta = 1.0;
        glass.tint = tint;
        glass.again = float3(1.0);
        glass.reflected = float3(0.0);
        glass.passed = weight * tint;
        glass.way_in = -v;
        return glass;
    }
    glass.weight = weight;
    glass.alpha = roughness * roughness;
    glass.alpha_through = glass.alpha;
    glass.eta = eta;
    glass.tint = tint;
    glass.again = glass_again(eta, v.z, roughness, tint, tables);
    float fresnel = fresnel_dielectric(v.z, eta);
    glass.reflected = float3(weight * fresnel);
    glass.passed = weight * (1.0 - fresnel) * tint;
    // The refracted way's cosine to -n, squared: 0 or less past total internal reflection.
    float k = 1.0 - (1.0 - v.z * v.z) / (eta * eta);
    if (k > 0.0) {
        glass.way_in = float3(-v.xy / eta, -sqrt(k));
    }
    return glass;
}

// A thin wall's glass of weight `weight`, `roughness`, IOR `ior` and base color `base`, seen from
// `v` about its normal, from GGX's tables `tables`. None seen from below its normal.
Glass thin_glass(float weight, float roughness, float ior, float3 base, float3 v, float* tables) {
    Glass glass = no_glass();
    if (!(v.z > 0.0) || !(weight > 0.0)) {
        return glass;
    }
    glass.weight = weight;
    glass.thin = true;
    glass.alpha = roughness * roughness;
    glass.alpha_through = through_alpha(glass.alpha, ior);
    float3 reflected;
    float3 passed;
    slab(v.z, ior, base, reflected, passed);
    glass.reflected = weight * reflected;
    glass.passed = weight * passed;
    glass.again = float3(1.0 / ggx_albedo(v.z, roughness, tables),
                         1.0 / ggx_albedo(v.z, sqrt(glass.alpha_through), tables), 0.0);
    return glass;
}

// The share of a thin wall's glass's light that `glass_way` takes by its reflection: its share of
// what the wall reflects and lets through, 0 where it scatters nothing.
float reflected_share(Glass glass) {
    float reflected = luminance(glass.reflected);
    float sum = reflected + luminance(glass.passed);
    return sum > 0.0 ? reflected / sum : 0.0;
}

// The share of a solid's glass's light that `glass_way` reflects off a normal of its microsurface
// of cosine `c` to the view, as Cycles picks: what it reflects over what it scatters, by the
// channels' mean, of Fresnel `fresnel` there. 1 where it scatters nothing.
float reflected_chance(Glass glass, float fresnel) {
    float refracted = (1.0 - fresnel) * (glass.tint.r + glass.tint.g + glass.tint.b) / 3.0;
    float sum = fresnel + refracted;
    return sum > 0.0 ? fresnel / sum : 1.0;
}

// What `glass` scatters toward `v` of light from way `l`, both unit and about its normal, +Z, per
// unit of that light, times the cosine of `l` to the normal; and `density`, the density by solid
// angle with which `glass_way` takes `l`, as its lobes' shares weigh them. Above the normal its
// reflection, below it its refraction or way through; 0 for its deltas.
//
// A refraction's normal is Walter's, -(v + eta l), turned to `v`'s side. A normal that faces away
// from either way scatters nothing, as pbrt-v4's `DielectricBxDF` takes it: no microfacet bends
// light so. Cycles' evaluation doesn't check (its TODO), so its next-event estimation takes light
// from ways rough glass can't bend toward the view. In a uniform sky, that shows a white cube of
// rough glass 5% too bright at roughness 0.5 and 18% at 1, where it should vanish (gpu.rs's
// `rough_glass_vanishes_in_a_uniform_sky`). `Trace::glass_as_cycles` takes it as Cycles does, for
// the GPU tests.
float3 glass_scattered(Glass glass, float3 v, float3 l, out float density) {
    density = 0.0;
    if (!(glass.weight > 0.0) || l.z == 0.0) {
        return float3(0.0);
    }
    bool through = l.z < 0.0;
    float alpha = through ? glass.alpha_through : glass.alpha;
    if (almost_specular(alpha)) {
        return float3(0.0);
    }
    float alpha2 = alpha * alpha;
    float lambda_v = smith_lambda(v, alpha2);
    if (glass.thin || !through) {
        // A reflection, or a thin wall's way through as the reflection of `v` mirrored.
        float3 seen = float3(l.xy, abs(l.z));
        float3 h = normalize(v + seen);
        float common = ggx_distribution(h, alpha2) / (4.0 * v.z);
        float masked = 1.0 / (1.0 + lambda_v + smith_lambda(seen, alpha2));
        if (glass.thin) {
            float share = reflected_share(glass);
            density = (through ? 1.0 - share : share) * common / (1.0 + lambda_v);
            float3 lobe = through ? glass.passed * glass.again.y : glass.reflected * glass.again.x;
            return lobe * common * masked;
        }
        float fresnel = fresnel_dielectric(dot(v, h), glass.eta);
        density = reflected_chance(glass, fresnel) * common / (1.0 + lambda_v);
        return glass.weight * glass.again * (fresnel * common * masked);
    }
    float3 toward = v + glass.eta * l;
    float length2 = dot(toward, toward);
    if (!(length2 > 1e-12)) {
        return float3(0.0);
    }
    float3 h = -toward * rsqrt(length2);
    h = h.z < 0.0 ? -h : h;
    float v_dot_h = dot(v, h);
    float l_dot_h = dot(l, h);
    if (push.trace->glass_as_cycles != 0) {
        // Cycles' cosines, by magnitude whatever the normal faces.
        v_dot_h = abs(v_dot_h);
        l_dot_h = -abs(l_dot_h);
    }
    if (v_dot_h <= 0.0 || l_dot_h >= 0.0) {
        return float3(0.0);
    }
    float fresnel = fresnel_dielectric(v_dot_h, glass.eta);
    // By solid angle about `l`: Walter's Jacobian, eta² |l.h| / |v + eta l|², times v.h / v.z.
    float common = ggx_distribution(h, alpha2) * glass.eta * glass.eta * v_dot_h * -l_dot_h
        / (v.z * length2);
    float masked = 1.0 / (1.0 + lambda_v + smith_lambda(l, alpha2));
    density = (1.0 - reflected_chance(glass, fresnel)) * common / (1.0 + lambda_v);
    return glass.weight * glass.again * glass.tint * ((1.0 - fresnel) * common * masked);
}

// A way that `glass` takes light from toward `v`, about its normal: reflected or refracted off a
// normal of its microsurface visible from `v` (`visible_normal`), a thin wall's lobe picked by its
// share, or a delta's. `delta` says whether a delta took it; then `weight` is what the delta
// scatters toward the view per unit of light from that way, over the chance it was taken. 0 where
// it takes no way, as Cycles' sampling then takes none: a reflection below the normal, a
// refraction above it.
float3 glass_way(Glass glass, float3 v, inout Random random, out bool delta, out float3 weight) {
    delta = false;
    weight = float3(0.0);
    float u = next(random);
    if (glass.thin) {
        float share = reflected_share(glass);
        bool through = u >= share;
        if (almost_specular(through ? glass.alpha_through : glass.alpha)) {
            delta = true;
            if (through) {
                weight = glass.passed * glass.again.y / (1.0 - share);
                return -v;
            }
            weight = glass.reflected * glass.again.x / share;
            return float3(-v.xy, v.z);
        }
        float alpha = through ? glass.alpha_through : glass.alpha;
        float3 m = visible_normal(v, alpha, float2(next(random), next(random)));
        float3 l = reflect(-v, m);
        if (l.z <= 0.0) {
            return float3(0.0);
        }
        return through ? float3(l.xy, -l.z) : l;
    }
    if (almost_specular(glass.alpha)) {
        delta = true;
        float off = reflected_chance(glass, glass.reflected.x / glass.weight);
        bool reflects = u < off;
        if (reflects) {
            weight = (glass.reflected / off) * glass.again;
            return float3(-v.xy, v.z);
        }
        weight = (glass.passed / (1.0 - off)) * glass.again;
        return glass.way_in;
    }
    float3 m = visible_normal(v, glass.alpha, float2(next(random), next(random)));
    float v_dot_m = dot(v, m);
    float fresnel = fresnel_dielectric(v_dot_m, glass.eta);
    if (u < reflected_chance(glass, fresnel)) {
        float3 l = reflect(-v, m);
        return l.z > 0.0 ? l : float3(0.0);
    }
    float k = 1.0 - (1.0 - v_dot_m * v_dot_m) / (glass.eta * glass.eta);
    float3 l = (v_dot_m / glass.eta - sqrt(max(k, 0.0))) * m - v / glass.eta;
    return l.z < 0.0 ? l : float3(0.0);
}

// What a point scatters, about its shading normal, +Z, in six lobes, and the chance a bounce
// picks each. Their sum is shading.slang's `brdf`, its glass and its `translucent_btdf`, by what the
// clearcoat and the sheen over them let through, and their own.
// - Specular: GGX scattering once, of the metal's Fresnel and the dielectric's coat's, or a
//   specular-glossiness material's.
// - Diffuse: the coat's Lambertian base, or a specular-glossiness material's Lambertian diffuse
//   less Fresnel at v.h.
// - Its glass (`Glass`): off its face and through it.
// - Its clearcoat (clearcoat.slang), over the rest: GGX about a normal of its own.
// - Its sheen (cloth.slang), over the clearcoat too: a linearly transformed cosine.
// - The diffuse light it lets through: Lambertian, below its normal.
// Each lobe's chance is its share of what it scatters toward the view, which bounds its weight. A
// bounce picks one by its chance, then a way by it, and weighs the way by every lobe's density:
// one-sample multiple importance sampling over the lobes (Veach, 1997, 9.2.4), as pbrt-v4's and
// Cycles' mixtures do. Deltas have no density anywhere else. The coat's base takes ways by their
// cosine, as Lambertian diffuse does.
struct Lobes {
    // Toward the view.
    float3 v;
    float alpha2;
    Glass glass;
    // Whether next-event estimation takes light from any way: some lobe isn't a delta. And
    // whether it takes light from below the normal, through the glass or what's translucent, picking
    // emitters on both sides of the point.
    bool estimated;
    bool both;
    float specular_chance;
    float diffuse_chance;
    float glass_chance;
    float clearcoat_chance;
    Clearcoat clearcoat;
    float sheen_chance;
    Sheen sheen;
    float translucent_chance;
#if defined(IN_AIR)
    // Whether they are of a point in the fog, which scatters light by Henyey-Greenstein's phase
    // function of `forward` alone, whatever else is here.
    bool air;
    float forward;
#endif
};

// `lit`'s lobes, `v` toward its view about its normal, `dielectric` the weight of its dielectric's
// coat and base, 1 less how metallic it is, less its glass's share, `glass` its glass, already less
// what the layers over it take, `clearcoat` its clearcoat and `sheen` its sheen. Every chance is 0
// where it scatters nothing.
Lobes lobes_of<let LAYERS : uint>(Surface lit, float3 v, float dielectric, Glass glass,
                                  Clearcoat clearcoat, Sheen sheen) {
    Lobes lobes;
    lobes.v = v;
    lobes.alpha2 = lit.alpha2;
    lobes.glass = glass;
    lobes.clearcoat = clearcoat;
    lobes.sheen = sheen;
#if defined(IN_AIR)
    lobes.air = false;
    lobes.forward = 0.0;
#endif
    // Each lobe's share by its albedo toward the view: the coat's and the metal's, none where
    // `specular_weight` takes them away, and the base's, the base color times what the coat lets
    // through; a specular-glossiness material's diffuse less its head-on Fresnel. Then all three
    // by what the clearcoat leaves, and its own albedo, none where it faces away. Then all by what
    // the sheen leaves, and its own albedo.
    float over = clearcoat.weight * (1.0 - clearcoat.passed);
    float under = 1.0 - over;
    float cloth = 0.0;
    if (LAYERS > 1) {
        over *= sheen.passed;
        under *= sheen.passed;
        cloth = luminance(sheen.color);
    }
    float specular = luminance(dielectric * lit.coat
        + schlick(lit.metal, 1.0, lit.n_dot_v) * lit.metal_weight)
        * luminance(lit.specular_weight) * under;
    float diffuse = lit.glossy
        ? luminance(lit.diffuse_color * (1.0 - lit.metal))
        : luminance(lit.diffuse_color * (1.0 - lit.coat));
    diffuse *= under;
    float clear = luminance(glass.reflected) + luminance(glass.passed);
    float own = clearcoat.n_dot_v > 0.0 ? over : 0.0;
    float shares_sum = specular + diffuse + clear + own;
    float behind = 0.0;
    if (LAYERS > 1) {
        behind = (lit.glossy ? luminance(lit.translucent * (1.0 - lit.metal))
                             : luminance(lit.translucent * (1.0 - lit.coat))) * under;
        shares_sum += cloth + behind;
    }
    float scale = shares_sum > 0.0 ? 1.0 / shares_sum : 0.0;
    lobes.specular_chance = specular * scale;
    lobes.diffuse_chance = diffuse * scale;
    lobes.glass_chance = clear * scale;
    lobes.clearcoat_chance = own * scale;
    lobes.sheen_chance = cloth * scale;
    lobes.translucent_chance = behind * scale;
    bool glassy = lobes.glass_chance > 0.0;
    lobes.both = glassy && !almost_specular(glass.alpha_through);
    lobes.estimated = lobes.specular_chance + lobes.diffuse_chance + lobes.clearcoat_chance > 0.0
        || lobes.both || (glassy && !almost_specular(glass.alpha));
    if (LAYERS > 1) {
        lobes.estimated =
            lobes.estimated || lobes.sheen_chance > 0.0 || lobes.translucent_chance > 0.0;
        lobes.both = lobes.both || lobes.translucent_chance > 0.0;
    }
    return lobes;
}

// `lit`'s `specular` and `diffuse` as `brdf_parts` gives them, the diffuse Lambertian, by what the
// coats over them leave as Cycles layers them (`layered_as_cycles`): 1 less each coat's albedo
// toward the view.
float3 cycles_layered(Surface lit, Clearcoat clearcoat, float3 specular, float3 diffuse) {
    if (!lit.glossy) {
        diffuse = lit.diffuse_color / PI;
        if (lit.dielectric.eta != 1.0) {
            // `closure_layer_albedo`: the strongest channel's, by what Multiscatter GGX leaves each
            // channel of its scaling.
            float3 albedo = cycles_layer_albedo(lit.dielectric, lit.n_dot_v, lit.roughness);
            float once;
            float3 again = dielectric_again(lit.dielectric, lit.n_dot_v, lit.roughness, push.coat,
                                            once);
            diffuse *= 1.0 - once * (1.0 + again) * max(albedo.r, max(albedo.g, albedo.b));
        }
    }
    float under = 1.0;
    if (clearcoat.weight > 0.0) {
        under -= clearcoat.weight
            * cycles_layer_albedo(clearcoat_dielectric(), clearcoat.n_dot_v, clearcoat.roughness).x;
    }
    return (specular + diffuse) * under;
}

// Whether light from `way`, `l` about `lit`'s normal, comes through it: from below its normal and
// its interpolated normal both. A clearcoat's normal is its own, so it reflects ways below the
// other's.
bool comes_through(Surface lit, float3 way, float3 l) {
    return l.z < 0.0 && dot(lit.vertex_normal, way) < 0.0;
}

// What `lit`'s coat and base, metal, clearcoat and sheen reflect toward its view of light from
// `way`, `l` about its normal, per unit of that light, times the cosine to it: `brdf`, below what
// the clearcoat lets through, and the clearcoat's own, about its own normal, both below what the
// sheen lets through, and the sheen's own.
float3 reflected_by<let LAYERS : uint>(Surface lit, Lobes lobes, float3 way, float3 l) {
    bool as_cycles = LAYERS > 0 && layered_as_cycles();
    Clearcoat clearcoat = lobes.clearcoat;
    Sheen sheen = lobes.sheen;
    bool cloth = LAYERS > 1 && sheen.strongest > 0.0;
    if (LAYERS == 0 || (!(clearcoat.weight > 0.0) && !as_cycles && !cloth)) {
        return l.z > 0.0 ? brdf(lit, way, l.z, push.coat) * l.z : float3(0.0);
    }
    float2 kept = float2(1.0);
    if (cloth) {
        bool bare = !lit.glossy && !(clearcoat.weight > 0.0);
        kept = as_cycles
            ? float2(sheen.passed)
            : sheen_through(sheen, dot(sheen.normal, way), bare, push.coat);
    }
    float3 light = float3(0.0);
    float n_dot_l =
        clearcoat.weight > 0.0 && clearcoat.n_dot_v > 0.0 ? dot(clearcoat.normal, way) : 0.0;
    if (l.z > 0.0) {
        float3 specular;
        float3 diffuse;
        brdf_parts(lit, way, l.z, push.coat, specular, diffuse);
        if (as_cycles) {
            light = cycles_layered(lit, clearcoat, specular, diffuse) * l.z;
            if (LAYERS > 1) {
                light *= kept.x;
            }
        } else {
            float2 through = clearcoat_through(clearcoat, l.z, lit.roughness, push.coat);
            if (LAYERS > 1) {
                through *= kept;
            }
            light = (specular * through.x + diffuse * through.y) * l.z;
        }
    }
    if (n_dot_l > 0.0) {
        float own = clearcoat_reflected(clearcoat, lit.view, way, n_dot_l, push.coat) * n_dot_l;
        if (LAYERS > 1) {
            own *= kept.x;
        }
        light += own;
    }
    if (cloth) {
        light += sheen.color * sheen_density(sheen, way);
    }
    return light;
}

// What `lit` lets through toward its view of light from `way`, behind it, `l` about its normal, per
// unit of that light, times the cosine to it: `translucent_btdf`, below what its clearcoat and sheen
// let through, as `reflected_by` layers its diffuse.
float3 translucent_by(Surface lit, Lobes lobes, float3 way, float3 l) {
    float mu = -l.z;
    float3 light = translucent_btdf(lit, way, mu, push.coat);
    Clearcoat clearcoat = lobes.clearcoat;
    Sheen sheen = lobes.sheen;
    bool as_cycles = layered_as_cycles();
    float kept = mu;
    if (sheen.strongest > 0.0) {
        bool bare = !lit.glossy && !(clearcoat.weight > 0.0);
        kept *= as_cycles
            ? sheen.passed
            : sheen_through(sheen, -dot(sheen.normal, way), bare, push.coat).y;
    }
    if (as_cycles) {
        lit.diffuse_color = lit.translucent;
        return cycles_layered(lit, clearcoat, float3(0.0), light) * kept;
    }
    if (clearcoat.weight > 0.0) {
        kept *= clearcoat_through(clearcoat, mu, lit.roughness, push.coat).y;
    }
    return light * kept;
}

// The density by solid angle with which a bounce of `lobes` takes way `l` by its specular lobe,
// about the normal: 0 below the horizon.
float specular_bounce_density(Lobes lobes, float3 l) {
    if (l.z <= 0.0 || !(lobes.specular_chance > 0.0)) {
        return 0.0;
    }
    return lobes.specular_chance * specular_density(lobes.v, l, lobes.alpha2);
}

// The density by solid angle with which a bounce of `lobes` takes way `l` about the normal, `way` in
// the world as `view`, toward the view, which is above the triangle's horizon if `above`. Bounces
// take ways above both horizons, or below both through glass or what's translucent, as Cycles'
// sampling does: 0 elsewhere. `beneath`: on the wrong side of the interpolated normal, where the
// diffuse, the sheen and what's translucent take none.
float bounce_density<let LAYERS : uint>(Lobes lobes, float3 view, float3 way, float3 l, bool above,
                                        bool beneath) {
#if defined(IN_AIR)
    if (lobes.air) {
        return fog_phase(lobes.forward, -view, way);
    }
#endif
    float density = 0.0;
    if (above && l.z > 0.0) {
        density = specular_bounce_density(lobes, l);
        if (!beneath) {
            density += lobes.diffuse_chance * l.z / PI;
        }
    }
    if (above && lobes.clearcoat_chance > 0.0) {
        density += lobes.clearcoat_chance * clearcoat_density(lobes.clearcoat, view, way);
    }
    if (LAYERS > 1 && above && !beneath && lobes.sheen_chance > 0.0) {
        density += lobes.sheen_chance * sheen_density(lobes.sheen, way);
    }
    if (LAYERS > 1 && !above && !beneath && l.z < 0.0) {
        density += lobes.translucent_chance * -l.z / PI;
    }
    if (lobes.glass_chance > 0.0 && (l.z > 0.0) == above) {
        float glass;
        glass_scattered(lobes.glass, lobes.v, l, glass);
        density += lobes.glass_chance * glass;
    }
    return density;
}

// What `lit` scatters toward its view of light from way `way`, `l` about its normal, per unit of
// that light, times the cosine of `l` to the normal, as next-event estimation takes it: by
// `reflected_by` and its glass's reflection above its normal, except ways below its interpolated
// normal, and through its glass and by `translucent_by` below its normal, except ways on the
// reflection side of its interpolated normal, which only its clearcoat reflects.
float3 scattered_toward<let LAYERS : uint>(Surface lit, Lobes lobes, float3 way, float3 l) {
#if defined(IN_AIR)
    if (lobes.air) {
        return float3(fog_phase(lobes.forward, -lit.view, way));
    }
#endif
    bool beneath = dot(lit.vertex_normal, way) < 0.0;
    if (l.z > 0.0 && beneath) {
        return float3(0.0);
    }
    float3 light = beneath ? float3(0.0) : reflected_by<LAYERS>(lit, lobes, way, l);
    if (l.z < 0.0 && !beneath) {
        return light;
    }
    if (LAYERS > 1 && l.z < 0.0 && lobes.translucent_chance > 0.0) {
        light += translucent_by(lit, lobes, way, l);
    }
    if (lobes.glass_chance > 0.0) {
        float unused;
        light += glass_scattered(lobes.glass, lobes.v, l, unused);
    }
    return light;
}
// The light a material gives off where its color, maps', vertices' and tint's, is `color`, at `uv`,
// with its instance's `emissive`: an unlit one's color, else its emission. Light once it's over
// `Frame::emission_exposure`. The raster and what reflects show an unlit surface's color itself.
float3 emitted(Material material, float4 color, float2 uv, float3 emissive) {
    if ((material.flags & UNLIT) != 0) {
        return color.rgb;
    }
    return sampled_at(material, 4, uv).rgb * material.emissive + emissive;
}

// `emitted`, sampling the emissive map with analytical ray-cone UV derivatives `duv_1` and `duv_2`.
float3 emitted_by(Material material, float4 color, float2 uv, float2 duv_1, float2 duv_2,
                  float3 emissive) {
    if ((material.flags & UNLIT) != 0) {
        return color.rgb;
    }
    return sampled_by(material, 4, uv, duv_1, duv_2).rgb * material.emissive + emissive;
}

// The power heuristic's weight for a way of density `mine` against one of density `other`.
float weighed(float mine, float other) {
    if (other <= 0.0) {
        return 1.0;
    }
    float ratio = other / mine;
    return 1.0 / (1.0 + ratio * ratio);
}

// The emitter a walk of the tree picks at `p`, on a surface of normal `n`, drawing a number at each
// node, and its chance: 0 where none can light `p`, from either side of `n` where `both`
// (emitter_tree.slang's `lighting`). A tree of one emitter picks it where its power is above 0.
uint picked_emitter(float3 p, float3 n, bool both, inout Random random, out float chance) {
    uint count = push.emitter_count;
    TreeParts tree = parts_of(push.tree, count);
    if (count == 1) {
        chance = tree.nodes[0].power > 0.0 ? 1.0 : 0.0;
        return 0;
    }
    chance = 1.0;
    uint row = 0;
    for (uint depth = 0; depth < MOST_DEPTH; depth++) {
        EmitterNode node = tree.nodes[row];
        uint2 children = children_of(node, count);
        float share = left_share(tree.nodes[children.x], tree.nodes[children.y], p, n, both);
        if (share < 0.0) {
            break;
        }
        bool left = next(random) < share;
        chance *= left ? share : 1.0 - share;
        row = left ? children.x : children.y;
        if ((node.packed & (left ? LEFT_LEAF : RIGHT_LEAF)) != 0) {
            return tree.keys[row - (count - 1)].x;
        }
    }
    chance = 0.0;
    return 0;
}

// The chance `picked_emitter` picks `emitter` at `p`, on a surface of normal `n`, from either side
// of it where `both`: the same shares, multiplied in the same order, on the way to its sorted
// position.
float emitter_chance(uint emitter, float3 p, float3 n, bool both) {
    uint count = push.emitter_count;
    TreeParts tree = parts_of(push.tree, count);
    if (count == 1) {
        return tree.nodes[0].power > 0.0 ? 1.0 : 0.0;
    }
    uint position = tree.positions[emitter];
    float chance = 1.0;
    uint row = 0;
    for (uint depth = 0; depth < MOST_DEPTH; depth++) {
        EmitterNode node = tree.nodes[row];
        uint2 children = children_of(node, count);
        float share = left_share(tree.nodes[children.x], tree.nodes[children.y], p, n, both);
        if (share < 0.0) {
            break;
        }
        bool left = position <= (node.packed & SPLIT);
        chance *= left ? share : 1.0 - share;
        row = left ? children.x : children.y;
        if ((node.packed & (left ? LEFT_LEAF : RIGHT_LEAF)) != 0) {
            return chance;
        }
    }
    return 0.0;
}

// Cycles' Geometry Offset, by default: below this cosine to a light, shadow rays start lifted.
static const float GEOMETRY_OFFSET = 0.1;

// Where a shadow ray from `x` toward `to_light` starts: off the triangle of unit normal
// `geometric`, facing the view, and lifted by `lifted` (`Found::lifted`) toward the smooth
// surface as far as Cycles' `shadow_ray_offset` lifts it, `normal` the interpolated normal facing
// the view. Wholly where the light is below the triangle's horizon or near both, easing to not at
// all where it's `GEOMETRY_OFFSET` above the triangle's. A coarse smooth mesh's facet that turns
// from the light then doesn't shadow itself where the smooth surface would be lit, and the
// terminator doesn't step from facet to facet.
float3 shadow_from(float3 x, float3 geometric, float3 normal, float3 lifted, float3 to_light) {
    float n_dot_l = dot(normal, to_light);
    float g_dot_l = dot(geometric, to_light);
    float lift = n_dot_l < GEOMETRY_OFFSET
        ? saturate(2.0 - (g_dot_l + n_dot_l) / GEOMETRY_OFFSET)
        : saturate(1.0 - g_dot_l / GEOMETRY_OFFSET);
    return offset_ray(x + lifted * lift, geometric);
}

// Where a point's shadow rays start from: the point, its triangle's unit normal and its
// interpolated normal, both facing the view, and how far they're lifted toward the view and away
// from it (`Found::lifted`, `Found::lifted_far`).
struct Origin {
    float3 x;
    float3 geometric;
    float3 normal;
    float3 lifted;
    float3 lifted_far;
};

// Where a shadow ray from `origin` toward `to_light` starts (`shadow_from`): on its triangle's far
// side when `through` (`l.z < 0.0`, transmitted through glass), as Cycles' `shadow_ray_offset`
// turns its normals for a transmission.
float3 shadow_start(Origin origin, float3 to_light, bool through) {
    if (through) {
        return shadow_from(origin.x, -origin.geometric, -origin.normal, origin.lifted_far,
                           to_light);
    }
    return shadow_from(origin.x, origin.geometric, origin.normal, origin.lifted, to_light);
}

// Lights of a size, as Cycles has them. A point or a spot of radius r is a sphere giving off its
// intensity over its disk's area, π r², each way, and a directional light of half-angle a a disk of
// the sky giving off its light over π sin² a. So each lights what faces it, from however far, as it
// would without a size.
// - A sphere is no surface: rays pass on through it, lit. Next-event estimation's shadow rays stop
//   at it, so nothing inside shades its light: a bulb's own mesh doesn't shut its lamp in.
// - It shines outward alone, as pbrt-v4's sphere does: nothing inside is lit by it. So a lamp gives
//   the world its intensity whatever its bulb is made of. Cycles' shines inward too: a white bulb
//   inside then gives nearly half as much light again, which only bounces find: fireflies.
//   `Trace::lights_as_cycles` takes it as Cycles does, for the GPU tests.
// - Next-event estimation draws a way uniform over the cone a light spans, and bounces find it too
//   (`meet`), weighed by the power heuristic. The camera's own rays don't see one, as Cycles'
//   don't by default: they see the bulb. Nor do they past blends and smooth glass that leaves their
//   way straight, where Cycles' do, as `Trace::lights_as_cycles` takes it: a window put before a
//   lamp would show its sphere.
// - A spot's cone dims it by the way its light goes, not by where the point it lights is. glTF's
//   range dims it by how far its middle is from the point it lights.

// 1 less the cosine of half the cone a sphere of squared radius `radius2` spans from a point whose
// squared distance to its middle is `distance2`, outside it.
float cone_of(float radius2, float distance2) {
    float sine2 = radius2 / distance2;
    return sine2 / (1.0 + sqrt(max(1.0 - sine2, 0.0)));
}

// 1 less the cosine of `angle`.
float versine(float angle) {
    float s = sin(0.5 * angle);
    return 2.0 * s * s;
}

// What glTF's range leaves of `light` at a squared distance of `distance2` from its middle, as
// shading.slang's `arriving` has it.
float in_range(Light light, float distance2) {
    float reach2 = distance2 * light.inverse_range * light.inverse_range;
    return saturate(1.0 - reach2 * reach2);
}

// What a spot's cone leaves of its light going along `way`, as shading.slang's `arriving` has it:
// all of a point's.
float in_cone(Light light, float3 way) {
    float cone = saturate(dot(light.direction, way) * light.angle_scale + light.angle_offset);
    return cone * cone;
}

// A way drawn toward a light of a size.
struct Shone {
    // Unit, toward it, and the point it leaves its sphere from.
    float3 way;
    float3 target;
    // Its light along `way`, over the density by solid angle `way` was drawn with, and that density.
    float3 light;
    float density;
};

// The way numbers `u` draw toward `light`, of a size, from `x`: uniform over the cone it spans. From
// inside its sphere it gives no light, or as Cycles takes it, every way finds it: by its cosine to
// `n`, or uniform over them all where `both`, as Cycles draws them.
Shone shone_from(Light light, float3 x, float3 n, bool both, float2 u) {
    Shone shone;
    float turn = 2.0 * PI * u.y;
    float3 axis;
    float cone;
    float distance2 = 0.0;
    float radius2 = 0.0;
    if (light.kind == 0) {
        axis = -light.direction;
        cone = versine(light.size);
        // π sin² a is π (1 - cos a) (1 + cos a), and the cone 2 π (1 - cos a).
        shone.light = light.color * (2.0 / (2.0 - cone));
    } else {
        float3 between = light.position - x;
        distance2 = dot(between, between);
        radius2 = light.size * light.size;
        float window = in_range(light, distance2);
        if (distance2 <= radius2 && push.trace->lights_as_cycles == 0) {
            shone = {};
            return shone;
        }
        if (distance2 <= radius2) {
            float3 t, b;
            basis(n, t, b);
            float z = both ? 1.0 - 2.0 * u.x : sqrt(1.0 - u.x);
            float r = sqrt(both ? max(1.0 - z * z, 0.0) : u.x);
            shone.way = t * (r * cos(turn)) + b * (r * sin(turn)) + n * z;
            shone.density = both ? 0.25 / PI : z / PI;
            shone.light = z > 0.0 || both
                ? light.color * (window / (PI * radius2 * shone.density))
                : float3(0.0);
            float along = dot(between, shone.way);
            float across2 = max(distance2 - along * along, 0.0);
            shone.target = x + shone.way * (along + sqrt(max(radius2 - across2, 0.0)));
            return shone;
        }
        axis = between * rsqrt(distance2);
        cone = cone_of(radius2, distance2);
        shone.light = light.color * (window * 2.0 * cone / radius2);
    }
    // 1 less the drawn way's cosine to the axis, and its sine.
    float off = u.x * cone;
    float sine2 = off * (2.0 - off);
    float r = sqrt(sine2);
    float3 t, b;
    basis(axis, t, b);
    shone.way = t * (r * cos(turn)) + b * (r * sin(turn)) + axis * (1.0 - off);
    shone.density = 1.0 / (2.0 * PI * cone);
    shone.target = float3(0.0);
    if (light.kind != 0) {
        float near = sqrt(distance2) * (1.0 - off) - sqrt(max(radius2 - distance2 * sine2, 0.0));
        // Put back on the sphere, as Cycles puts it, so a small one far off keeps its size.
        float3 out = normalize(x + shone.way * near - light.position);
        shone.target = light.position + out * light.size;
        shone.light *= in_cone(light, -shone.way);
    }
    return shone;
}

// One unshadowed direct-light candidate before unified visibility testing (`direct_light`).
struct DirectProposal {
    // Unshadowed, MIS-weighted, unexposed contribution ready to multiply by shadow-ray visibility.
    float3 unshadowed;
    // Unit direction from `origin.x` toward the light source.
    float3 to_light;
    // World-space endpoint for finite shadow rays (`finite == true`).
    float3 target;
    bool finite;
    // Whether the light arrives from below the shading normal, through rough glass or what's
    // translucent.
    bool through;
    bool valid;
};

DirectProposal no_proposal() {
    DirectProposal p = {};
    return p;
}

// Unshadowed proposal for one of the frame's delta lights, selected in one pass by luminance WRS.
// Those of a size are `sized_proposal`'s.
DirectProposal light_proposal<let LAYERS : uint, let SIZED : bool>(Frame frame, Surface lit,
                                                                   Lobes lobes, Origin origin,
                                                                   float3 t, float3 b,
                                                                   inout Random random) {
    float total = 0.0;
    float held = 0.0;
    float3 unshadowed = float3(0.0);
    float3 to_held = float3(0.0);
    uint held_light = 0;
    bool held_through = false;
    for (uint i = 0; i < frame.light_count; i++) {
        // Past its range a light's window is 0: skipped before `arriving` weighs its cone.
        Light shining = frame.lights[i];
        float3 between = shining.position - origin.x;
        float reach2 = dot(between, between) * shining.inverse_range * shining.inverse_range;
        if ((shining.kind != 0 && reach2 >= 1.0) || (SIZED && shining.size > 0.0)) {
            continue;
        }
        float3 to_light;
        float3 arrived = arriving(frame.lights, i, origin.x, to_light);
        if (!any(arrived > 0.0)) {
            continue;
        }
        float3 l = float3(dot(to_light, t), dot(to_light, b), dot(lit.normal, to_light));
        float3 reflected = scattered_toward<LAYERS>(lit, lobes, to_light, l) * arrived;
        float share = luminance(reflected);
        uint exp_bits = asuint(share) & 0x7F800000u;
        if (exp_bits == 0x7F800000u || exp_bits == 0u || !(share > 0.0)) {
            continue;
        }
        total += share;
        if (held == 0.0 || next(random) * total < share) {
            held = share;
            unshadowed = reflected;
            to_held = to_light;
            held_light = i;
            held_through = comes_through(lit, to_light, l);
        }
    }
    if (!(held > 0.0)) {
        return no_proposal();
    }
    Light shining = frame.lights[held_light];
    DirectProposal p;
    // Divide by `held` before multiplying by `total`: `unshadowed / held` is O(1) so extreme
    // brightness ratios cannot overflow `total / held` to +Inf and turn zero channels into NaN.
    p.unshadowed = total == held ? unshadowed : (unshadowed / held) * total;
    p.to_light = to_held;
    p.target = shining.position;
    p.finite = shining.kind != 0;
    p.through = held_through;
    p.valid = true;
    return p;
}

// The light `shone` brings from a light of a size, reflected or let through by `lit`, MIS-weighted.
// `through`: it comes through `lit`.
float3 shone_onto<let LAYERS : uint>(Shone shone, Surface lit, Lobes lobes, Origin origin,
                                     float3 t, float3 b, out bool through) {
    float3 l = float3(dot(shone.way, t), dot(shone.way, b), dot(lit.normal, shone.way));
    through = comes_through(lit, shone.way, l);
    if (!any(shone.light > 0.0)) {
        return float3(0.0);
    }
    float3 reflected = scattered_toward<LAYERS>(lit, lobes, shone.way, l) * shone.light;
    if (!any(reflected > 0.0)) {
        return float3(0.0);
    }
    bool above = dot(origin.geometric, shone.way) > 0.0;
    float density = bounce_density<LAYERS>(lobes, lit.view, shone.way, l, above, false);
    return reflected * weighed(shone.density, density);
}

// Unshadowed MIS-weighted proposal for one of the frame's lights of a size, selected in one pass by
// luminance WRS as `light_proposal` selects, each by a way drawn toward it by numbers they share.
//
// The pass holds only which light it picked, and draws its way again after: with the way held too,
// up to 1 frame in 2 read a value wrong after a walk on an M5 Max under KosmicKrisp
// (docs/DEFECTS.md).
DirectProposal sized_proposal<let LAYERS : uint>(Frame frame, Surface lit, Lobes lobes,
                                                 Origin origin, float3 t, float3 b,
                                                 inout Random random) {
    float2 u = float2(next(random), next(random));
    float total = 0.0;
    float held = 0.0;
    uint held_light = 0;
    bool through;
    for (uint i = 0; i < frame.light_count; i++) {
        Light shining = frame.lights[i];
        if (!(shining.size > 0.0)) {
            continue;
        }
        float3 between = shining.position - origin.x;
        float reach2 = dot(between, between) * shining.inverse_range * shining.inverse_range;
        if (shining.kind != 0 && reach2 >= 1.0) {
            continue;
        }
        Shone shone = shone_from(shining, origin.x, lit.normal, lobes.both, u);
        float share = luminance(shone_onto<LAYERS>(shone, lit, lobes, origin, t, b, through));
        uint exp_bits = asuint(share) & 0x7F800000u;
        if (exp_bits == 0x7F800000u || exp_bits == 0u || !(share > 0.0)) {
            continue;
        }
        total += share;
        if (held == 0.0 || next(random) * total < share) {
            held = share;
            held_light = i;
        }
    }
    if (!(held > 0.0)) {
        return no_proposal();
    }
    Light picked = frame.lights[held_light];
    Shone shone = shone_from(picked, origin.x, lit.normal, lobes.both, u);
    float3 unshadowed = shone_onto<LAYERS>(shone, lit, lobes, origin, t, b, through);
    DirectProposal p;
    p.unshadowed = total == held ? unshadowed : (unshadowed / held) * total;
    p.to_light = shone.way;
    p.target = shone.target;
    p.finite = picked.kind != 0;
    p.through = through;
    p.valid = true;
    return p;
}

// Unshadowed MIS-weighted proposal for an emitter triangle picked by the light tree.
DirectProposal emitter_proposal<let LAYERS : uint>(Frame frame, Surface lit, Lobes lobes,
                                                   Origin origin, float3 t, float3 b,
                                                   inout Random random) {
    float chance;
    uint picked = picked_emitter(origin.x, lit.normal, lobes.both, random, chance);
    if (!(chance > 0.0)) {
        return no_proposal();
    }
    uint2 emitter = push.emitters[picked];
    Corners corners = corners_of(emitter.x, emitter.y);
    float4x4 transform = world_from_traced(corners.header, emitter.x);
    float3 pa = mul(transform, float4(corners.a.position, 1.0)).xyz;
    float3 pb = mul(transform, float4(corners.b.position, 1.0)).xyz;
    float3 pc = mul(transform, float4(corners.c.position, 1.0)).xyz;
    // A point uniform on the triangle, by its corners' weights.
    float root = sqrt(next(random));
    float u = next(random);
    float3 w = float3(1.0 - root, root * (1.0 - u), root * u);
    float3 crossed = cross(pb - pa, pc - pa);
    float crossed2 = dot(crossed, crossed);
    if (!(crossed2 > 0.0)) {
        return no_proposal();
    }
    // Its side that rays find, as `found` takes it.
    float3 front = (crossed * rsqrt(crossed2)) * (determinant((float3x3)transform) < 0.0 ? -1.0 : 1.0);
    float3 to = w.x * pa + w.y * pb + w.z * pc - origin.x;
    float distance2 = dot(to, to);
    if (!(distance2 > 1e-12)) {
        return no_proposal();
    }
    float3 to_light = to * rsqrt(distance2);
    float facing = -dot(front, to_light);
    bool two_sided = (push.traced[emitter.x].flags & TRACED_BOTH_FACES) != 0;
    if (facing == 0.0 || (facing < 0.0 && !two_sided)) {
        return no_proposal();
    }
    float3 l = float3(dot(to_light, t), dot(to_light, b), dot(lit.normal, to_light));
    float3 reflected = scattered_toward<LAYERS>(lit, lobes, to_light, l);
    if (!any(reflected > 0.0)) {
        return no_proposal();
    }
    Material material = frame.materials[corners.material];
    float2 uv = w.x * corners.a.uv + w.y * corners.b.uv + w.z * corners.c.uv;
    float4 vertices = w.x * corners.a.color + w.y * corners.b.color + w.z * corners.c.color;
    float4 color = sampled_at(material, 0, uv) * material.base_color * vertices * corners.tint;
    // Paths pass a mask's holes, and a blend with the chance its alpha leaves.
    if (color.a < material.cutoff) {
        return no_proposal();
    }
    float covered = (material.flags & BLENDED) != 0 ? saturate(color.a) : 1.0;
    float3 given = emitted(material, color, uv, corners.emissive) * covered;
    if (!any(given > 0.0)) {
        return no_proposal();
    }
    if (LAYERS > 0 && (material.clearcoat > 0.0 || any(material.sheen > 0.0))) {
        float3 normal = normalize(w.x * turned(corners.a, transform).normal
            + w.y * turned(corners.b, transform).normal
            + w.z * turned(corners.c, transform).normal);
        given *= layers_pass(material, uv, abs(dot(normal, to_light)));
    }
    float density = chance * distance2 / (0.5 * sqrt(crossed2) * abs(facing));
    if (!(density > 0.0)) {
        return no_proposal();
    }
    bool above = dot(origin.geometric, to_light) > 0.0;
    float bounced = bounce_density<LAYERS>(lobes, lit.view, to_light, l, above, false);
    float weight = weighed(density, bounced);
    DirectProposal p;
    p.unshadowed = reflected * given * (weight / (density * frame.emission_exposure));
    p.to_light = to_light;
    // To just short of it, so the shadow ray doesn't find it.
    p.target = offset_ray(origin.x + to, facing > 0.0 ? front : -front);
    p.finite = true;
    p.through = comes_through(lit, to_light, l);
    p.valid = true;
    return p;
}

// What a path that last bounced at `last_at`, of shading normal `last_normal`, by a way of density
// `last_density`, weighs the light of what it hit, `at`, along `direction`, against next-event
// estimation from there picking it, from either side of `last_normal` where `last_both`: 1 where
// the hit isn't an emitter paths pick.
float hit_weight(Hit hit, Found at, float3 direction, float3 last_at, float3 last_normal,
                 bool last_both, float last_density) {
    uint first = push.traced[hit.instance].emitters;
    if (push.emitter_count == 0 || first == NO_EMITTERS) {
        return 1.0;
    }
    float3 to = at.world - last_at;
    float facing = abs(dot(at.geometric, direction));
    float chance = emitter_chance(first + hit.primitive, last_at, last_normal, last_both);
    float density = chance * dot(to, to) / (at.area * facing);
    return weighed(last_density, density);
}

// The sky as a light, as pbrt-v4's `ImageInfiniteLight` is: next-event estimation draws its ways by
// a distribution `sky_main` makes over the cells of a grid across an equirectangular image, each
// weighed by its light times its solid angle (`sky_weight`), then a point uniform across its cell.
// An image sky's grid is its image's texels, halved until they fit `SKY_WIDTH` (`sky_grid`), laid
// over the image unturned: turning the sky turns the ways drawn. The atmosphere's grid is
// `ATMOSPHERE_GRID`, over its cube.
//
// - The cells' sums are integers below 2^32, and a word of 32 bits draws a cell: each cell's chance
//   is exactly what its density says. Floats would round the chances of a grid's dim cells by a
//   few percent, and a draw of 24 bits as much again.
// - Paths read the sky's light finer than the cells: still unbiased, as MIS gives bounces all the
//   weight where the distribution draws nothing.
// - A binary search finds the cell, in 19 steps for the largest grid. An alias table would draw in
//   one; the search costs little beside the shadow ray.

// The most cells across an image sky's grid; it has at most half as many down. Bistro's 1K sky
// keeps its texels, which put a sun of 0.5 degrees in a few cells.
static const uint SKY_WIDTH = 1024;
// The atmosphere's grid: its cube is smooth, as the sun's disk is a light.
static const uint2 ATMOSPHERE_GRID = uint2(256, 128);
// 2^32, what the sums count the cells' chances out of.
static const float WORDS = 4294967296.0;

// The grid of the sky's distribution in `frame`: its cells across and down, and how many times an
// image sky's texels were halved to it. None, 0, in a frame without a sky.
uint3 sky_grid(Frame frame) {
    if (frame.specular_levels == 0) {
        return uint3(0);
    }
    if (frame.sky == 0) {
        return uint3(ATMOSPHERE_GRID, 0);
    }
    uint width, height;
    textures[texture_slot(frame.sky)].GetDimensions(width, height);
    uint halved = 0;
    while ((width >> halved) > SKY_WIDTH || (height >> halved) > SKY_WIDTH / 2) {
        halved++;
    }
    return uint3(max(width >> halved, 1u), max(height >> halved, 1u), halved);
}

// The unit way through point `uv` of an equirectangular image, as `equirect` maps ways, and the
// sine of its angle from straight up.
float3 equirect_way(float2 uv, out float sine) {
    float across = 2.0 * PI * (uv.x - 0.5);
    float down = PI * uv.y;
    sine = sin(down);
    return float3(sine * cos(across), cos(down), sine * sin(across));
}

// Way `way` in the world, turned back into the sky's image, as `Trace::sky_turn` says.
float3 into_image(float3 way) {
    float2 turn = push.trace->sky_turn;
    return float3(turn.x * way.x - turn.y * way.z, way.y, turn.y * way.x + turn.x * way.z);
}

// Way `way` in the sky's image, turned into the world.
float3 out_of_image(float3 way) {
    float2 turn = push.trace->sky_turn;
    return float3(turn.x * way.x + turn.y * way.z, way.y, turn.x * way.z - turn.y * way.x);
}

// More than any sky's light, in cd/m²: what `sky_light` keeps an image's infinite texels to.
static const float SKY_BRIGHTEST = 1e20;

// The sky's light along unit way `way`, unexposed: an image sky's image, filtered as the view
// draws it (sky.slang), else the atmosphere's cube, its specular light's level 0.
float3 sky_light(Frame frame, float3 way) {
    if (frame.sky != 0) {
        Texture2D image = textures[texture_slot(frame.sky)];
        uint width, height;
        image.GetDimensions(width, height);
        SamplerState repeat = samplers[LINEAR_REPEAT];
        float3 light = equirect(image, repeat, float2(width, height), into_image(way));
        // Kept finite, as a game's own texels may not be, but not to what the view's colors hold: a
        // day's sun is 10^9 cd/m² and more. NaN is told as `finite` tells it. Bounded last: with
        // the luminance multiplied in after, KosmicKrisp lost a write now and then, and a few
        // paths brought 10^9 times their light.
        light *= frame.sky_luminance;
        bool3 nan = (asuint(light) & 0x7FFFFFFF) > 0x7F800000;
        return clamp(select(nan, float3(0.0), light), 0.0, SKY_BRIGHTEST);
    }
    SamplerState clamp_ = samplers[LINEAR_CLAMP];
    return cubes[frame.specular].SampleLevel(clamp_, way, 0.0).rgb * frame.sky_luminance;
}

// Sum `i` of the sky's distribution: the cells' counts before cell `i`, past its header.
uint sky_sum(uint i) {
    return push.sky[2 + i];
}

// The density by solid angle with which the sky's distribution draws a way through cell `i` of
// its grid, `grid` cells, `sine` the sine of the way's angle from straight up.
float cell_density(uint i, uint2 grid, float sine) {
    float chance = float(sky_sum(i + 1) - sky_sum(i)) / WORDS;
    // A cell is uniform over its share of the image, and a point of it spans 2π² sin θ of solid
    // angle over a unit of the image's area.
    return chance * float(grid.x * grid.y) / (2.0 * PI * PI * max(sine, 1e-6));
}

// A way toward the sky drawn by its distribution, and the density by solid angle it's drawn with:
// 0 for none. A word past the sums' total, about one in a hundred, draws none (`sky_main`).
float3 sky_direction(inout Random random, out float density) {
    uint2 grid = uint2(push.sky[0], push.sky[1]);
    uint count = grid.x * grid.y;
    density = 0.0;
    uint drawn = next_word(random);
    if (count == 0 || drawn >= sky_sum(count)) {
        return float3(0.0, 1.0, 0.0);
    }
    // The cell whose sums before and after it hold the word drawn: one of some weight.
    // Every thread takes as many steps, a power of two each: a loop they leave apart is where
    // KosmicKrisp loses registers.
    uint low = 0;
    for (uint step = 1u << firstbithigh(count); step > 0; step >>= 1) {
        uint next_cell = low + step;
        if (next_cell < count && sky_sum(next_cell) <= drawn) {
            low = next_cell;
        }
    }
    float2 cell = float2(low % grid.x, low / grid.x);
    float2 uv = (cell + float2(next(random), next(random))) / float2(grid);
    float sine;
    float3 way = equirect_way(uv, sine);
    density = cell_density(low, grid, sine);
    return out_of_image(way);
}

// The density by solid angle with which `sky_direction` draws unit `way`: 0 for none.
float sky_density(float3 way) {
    uint2 grid = uint2(push.sky[0], push.sky[1]);
    if (grid.x == 0) {
        return 0.0;
    }
    float3 seen = into_image(way);
    float u = 0.5 + exact_atan2(seen.z, seen.x) / (2.0 * PI);
    float2 uv = float2(u, exact_acos(clamp(seen.y, -1.0, 1.0)) / PI);
    uint2 cell = min(uint2(uv * float2(grid)), grid - 1);
    float sine = sqrt(max(1.0 - seen.y * seen.y, 0.0));
    return cell_density(cell.y * grid.x + cell.x, grid, sine);
}

// Unshadowed MIS-weighted proposal for a sky direction drawn from its distribution.
DirectProposal sky_proposal<let LAYERS : uint>(Frame frame, Surface lit, Lobes lobes,
                                               Origin origin, float3 t, float3 b,
                                               inout Random random) {
    float density;
    float3 to_sky = sky_direction(random, density);
    if (!(density > 0.0)) {
        return no_proposal();
    }
    float3 l = float3(dot(to_sky, t), dot(to_sky, b), dot(lit.normal, to_sky));
    float3 reflected = scattered_toward<LAYERS>(lit, lobes, to_sky, l);
    if (!any(reflected > 0.0)) {
        return no_proposal();
    }
    float3 sky = sky_light(frame, to_sky);
    if (!any(sky > 0.0)) {
        return no_proposal();
    }
    bool above = dot(origin.geometric, to_sky) > 0.0;
    float bounced = bounce_density<LAYERS>(lobes, lit.view, to_sky, l, above, false);
    float weight = weighed(density, bounced);
    DirectProposal p;
    p.unshadowed = reflected * sky * (weight / density);
    p.to_light = to_sky;
    p.target = float3(0.0);
    p.finite = false;
    p.through = comes_through(lit, to_sky, l);
    p.valid = true;
    return p;
}

// Streaming weighted reservoir step over direct-light classes, weighted by unshadowed luminance.
// Rejects NaN, Inf, zero and subnormal shares by exponent bits; skips the RNG draw on the first
// valid proposal.
void consider_proposal(DirectProposal candidate, inout DirectProposal held, inout float held_share,
                       inout float total_share, inout Random random) {
    if (!candidate.valid) {
        return;
    }
    float share = luminance(candidate.unshadowed);
    uint exp_bits = asuint(share) & 0x7F800000u;
    if (exp_bits == 0x7F800000u || exp_bits == 0u || !(share > 0.0)) {
        return;
    }
    total_share += share;
    if (held_share == 0.0) {
        held = candidate;
        held_share = share;
        return;
    }
    if (next(random) * total_share < share) {
        held = candidate;
        held_share = share;
    }
}

// A shadow ray still to trace, and the light it brings where nothing stops it, unexposed: 0 for no
// ray. It starts at `from` along unit `way`, to `reach`: 0 where its light is at the point itself.
struct ShadowRay {
    float3 light;
    float3 from;
    float3 way;
    float reach;
};

ShadowRay no_shadow_ray() {
    ShadowRay ray = {};
    return ray;
}

// Unified next-event estimation: proposes lights, emitters and sky, and selects one by streaming
// WRS, whose shadow ray `step_path` traces. Preserves exact MIS unbiasedness. Unexposed.
// `LAYERS`: 1 if a clearcoat may cover `lit`, 2 if a sheen may too and `lit` may be translucent, else
// 0. `SIZED`: some of the lights have a size.
ShadowRay direct_light<let LAYERS : uint, let SIZED : bool>(Frame frame, Surface lit, Lobes lobes,
                                                            Origin origin, float3 t, float3 b,
                                                            inout Random random) {
    DirectProposal held = no_proposal();
    float held_share = 0.0;
    float total_share = 0.0;
    if (frame.light_count > 0) {
        DirectProposal p = light_proposal<LAYERS, SIZED>(frame, lit, lobes, origin, t, b, random);
        consider_proposal(p, held, held_share, total_share, random);
    }
    if (SIZED) {
        DirectProposal p = sized_proposal<LAYERS>(frame, lit, lobes, origin, t, b, random);
        consider_proposal(p, held, held_share, total_share, random);
    }
    if (push.emitter_count > 0) {
        DirectProposal p = emitter_proposal<LAYERS>(frame, lit, lobes, origin, t, b, random);
        consider_proposal(p, held, held_share, total_share, random);
    }
    if (frame.specular_levels > 0) {
        DirectProposal p = sky_proposal<LAYERS>(frame, lit, lobes, origin, t, b, random);
        consider_proposal(p, held, held_share, total_share, random);
    }
    if (!(held_share > 0.0)) {
        return no_shadow_ray();
    }
    ShadowRay ray;
    ray.from = shadow_start(origin, held.to_light, held.through);
    ray.way = held.to_light;
    ray.reach = FARTHEST;
    if (held.finite) {
        float3 between = held.target - ray.from;
        float reach2 = dot(between, between);
        ray.reach = 0.0;
        if (reach2 > 1e-12 && dot(between, held.to_light) > 0.0) {
            ray.reach = sqrt(reach2);
            ray.way = between / ray.reach;
        }
    }
    // Divide by `held_share` before multiplying by `total_share` so extreme ratios between classes
    // never overflow `total_share / held_share` to +Inf and turn shadowed/zero channels into NaN.
    ray.light =
        total_share == held_share ? held.unshadowed : (held.unshadowed / held_share) * total_share;
    return ray;
}

// What a smooth thin wall of `material` lets straight through along `direction`, per unit of light
// behind it, where its color is `color` and its maps hold `surface` and `mapped`, `at` the hit: its
// glass's share of what its slab lets through at its shading normal, as Cycles' transparent closure
// passes it. 0 for any other material, a rough wall, or a normal that faces away.
float3 passed_straight(Material material, float3 color, float4 surface, float2 mapped, Found at,
                       float3 direction) {
    if (material.transmission <= 0.0 || (material.flags & SOLID) != 0) {
        return float3(0.0);
    }
    float roughness = glass_roughness(material, surface);
    if (!almost_specular(through_alpha(roughness * roughness, material.ior))) {
        return float3(0.0);
    }
    float3 vertex_normal;
    float3 normal =
        shading_normal(material, at.normal, at.tangent, at.front, mapped, vertex_normal);
    float c = -dot(normal, direction);
    if (!(c > 0.0)) {
        return float3(0.0);
    }
    bool glossy = (material.flags & SPECULAR_GLOSSINESS) != 0;
    float metallic = glossy ? 0.0 : saturate(material.metallic * surface.b);
    float3 reflected;
    float3 passed;
    slab(c, material.ior, color, reflected, passed);
    float over = layers_pass(material, at.uv, abs(dot(normalize(at.normal), direction)));
    return (1.0 - metallic) * material.transmission * over * passed;
}

// The clearcoat of `material`, whose lit point is `lit`, at the hit `at`, `geometric` its triangle's
// normal toward the view: about its own normal map's normal, else the interpolated normal, whatever
// the material's normal map. Where that faces away, it reflects nothing, and passes what it passes at
// grazing, as Cycles' Coat does. Weight 0 for none.
Clearcoat clearcoat_at(Material material, Found at, Surface lit, float3 geometric) {
    Clearcoat none = {};
    if (!(material.clearcoat > 0.0)) {
        return none;
    }
    float roughness;
    float weight = clearcoat_factor(material, at.uv, roughness);
    if (!(weight > 0.0)) {
        return none;
    }
    float facing = at.front ? 1.0 : -1.0;
    float3 normal = at.flat ? geometric : normalize(at.normal) * facing;
    if ((material.flags & CLEARCOAT_NORMAL_MAPPED) != 0) {
        float2 mapped = clearcoat_sampled(material, 2, at.uv).xy * 2.0 - 1.0;
        normal = bent_by_map(normal, at.tangent, facing, mapped, material.clearcoat_normal_scale);
    }
    float n_dot_v = dot(normal, lit.view);
    n_dot_v = n_dot_v > 0.0 ? max(n_dot_v, 1e-4) : 0.0;
    return clearcoat_of(weight, normal, n_dot_v, roughness, lit.n_dot_v, lit.roughness,
                        lit.dielectric.eta, push.coat);
}

// The sheen of `material`, whose lit point is `lit`, at the hit `at`, seen from `lit`'s view: about
// its normal, or between it and its clearcoat's by how much of it the clearcoat covers, as Cycles
// has it.
Sheen sheen_at(Material material, Found at, Surface lit, Clearcoat clearcoat) {
    if (!any(material.sheen > 0.0)) {
        return no_sheen();
    }
    float roughness;
    float3 color = sheen_color(material, at.uv, roughness);
    float3 normal = lit.normal;
    if (clearcoat.weight > 0.0) {
        normal = normalize(lerp(normal, clearcoat.normal, clearcoat.weight));
    }
    return sheen_of(color, roughness, normal, lit.view, lit.dielectric.eta, lit.roughness,
                    push.coat);
}

// The most times a path passes through blends and straight through smooth thin walls, which aren't
// bounces, as Cycles' transparent ones aren't: past it, the path ends.
static const uint MOST_PASSES = 64;

// The solid-glass volumes a path is inside, top first (`s0`), up to depth 4, in named registers
// so no local array spills to scratch memory. Each slot stores `xyz = absorption`, `w = ior`;
// outside any solid is `(0, 0, 0, 1)`.
struct VolumeStack {
    float4 s0;
    float4 s1;
    float4 s2;
    float4 s3;
    uint depth;
};

VolumeStack empty_volumes() {
    VolumeStack v;
    v.s0 = float4(0.0, 0.0, 0.0, 1.0);
    v.s1 = float4(0.0, 0.0, 0.0, 1.0);
    v.s2 = float4(0.0, 0.0, 0.0, 1.0);
    v.s3 = float4(0.0, 0.0, 0.0, 1.0);
    v.depth = 0;
    return v;
}

void push_volume(inout VolumeStack v, float3 absorption, float ior) {
    v.s3 = v.s2;
    v.s2 = v.s1;
    v.s1 = v.s0;
    v.s0 = float4(absorption, ior);
    v.depth = min(v.depth + 1u, 4u);
}

void pop_volume(inout VolumeStack v) {
    if (v.depth == 0) {
        return;
    }
    v.s0 = v.s1;
    v.s1 = v.s2;
    v.s2 = v.s3;
    v.s3 = float4(0.0, 0.0, 0.0, 1.0);
    v.depth--;
}

// Per-path state carried across bounce iterations of a pixel's path in `traced`. Contains no local
// arrays so it stays in registers.
//
// It's all of a path that a walk holds. The scene and the frame are read anew where they're used,
// and the path's light goes into the sums as it's found: with them held, an M5 Max under KosmicKrisp
// lost one after a walk now and then (docs/DEFECTS.md).
struct PathState {
    float3 origin;
    float3 direction;
    // Where `push.sums` keeps its pixel's block (`traced`), which takes its light as it's found.
    uint block;
    float3 throughput;
    VolumeStack volumes;
    // Where the path last bounced, its shading normal there, whether next-event estimation there
    // picked emitters on both sides (`Lobes::both`), whether its way ran below the interpolated
    // normal, and its directional density: 0 before the first bounce, and of a delta. The normal
    // stays 0 while the path has only passed straight on from the camera (`meet`), and is 0 where fog
    // turned it, whose density isn't.
    float3 last_at;
    float3 last_normal;
    float last_density;
    bool last_both;
    bool last_beneath;
    uint bounce;
    uint passes;
    Random random;
#if defined(IN_AIR)
    // How far along its way the fog scatters it, below 0 before the near plane, or `FARTHEST` where
    // it gets to what it hits. Held in a variable of its own over `meet`'s loop, 1 frame in 4 lost a
    // value on an M5 Max.
    float scatters;
#endif
};

// Adds `light`, which path `p` brings its pixel.
void bring(PathState p, float3 light) {
    uint4* sum = (uint4*)(push.sums + p.block);
    rewrite(sum, asuint(asfloat(reread(sum)) + float4(light, 0.0)));
}

// Initializes camera ray `sample_index` for `pixel` with box-filter jittering.
PathState start_path(Trace trace, uint2 pixel, uint sample_index, uint block) {
    PathState p;
    p.block = block;
    p.random = seeded(pixel, sample_index);
    float2 at = (float2(pixel) + float2(next(p.random), next(p.random))) / float2(trace.size);
    float4 clip = float4(at * 2.0 - 1.0, 1.0, 1.0);
    // Reversed depth: the near plane at 1, the far one (infinite for a perspective) at 0.
    float4 near = mul(trace.world_from_clip, clip);
    float4 far = mul(trace.world_from_clip, float4(clip.xy, 0.0, 1.0));
    p.origin = near.xyz / near.w;
    p.direction = normalize(far.xyz - p.origin * far.w);
    p.throughput = float3(1.0);
    p.volumes = empty_volumes();
    p.last_at = float3(0.0);
    p.last_normal = float3(0.0);
    p.last_density = 0.0;
    p.last_both = false;
    p.last_beneath = false;
    p.bounce = 0;
    p.passes = 0;
#if defined(IN_AIR)
    p.scatters = FARTHEST;
#endif
    return p;
}

// A way of `coat`'s lobe, seen from `view`, about the normal `normal` and its basis `t` and `b`,
// drawn by `u` off a normal of the clearcoat visible from the view: 0 for one below the
// clearcoat's horizon.
float3 clearcoat_way(Clearcoat coat, float3 view, float3 t, float3 b, float3 normal, float2 u) {
    float3 coat_t;
    float3 coat_b;
    basis(coat.normal, coat_t, coat_b);
    float3 v =
        normalize(float3(dot(view, coat_t), dot(view, coat_b), coat.n_dot_v));
    float3 l = reflect(-v, visible_normal(v, sqrt(clearcoat_alpha2(coat)), u));
    if (!(l.z > 0.0)) {
        return float3(0.0);
    }
    float3 way = coat_t * l.x + coat_b * l.y + coat.normal * l.z;
    return float3(dot(way, t), dot(way, b), dot(way, normal));
}

// Adds the lights of a size that path `p` meets within `reach` of `p.origin` along its way, each
// weighed against next-event estimation from `p.last_at` finding it, and dimmed by the glass
// between: `p.throughput` holds what glass took before `p.origin`. A `reach` of `FARTHEST` is out of
// the world, where the disks of the sky are. A path meets none until something turns its way from the
// camera's (`PathState::last_normal`). A way crosses a light's sphere where it first enters it, or, as
// Cycles takes it, leaves it from inside.
//
// Called once the way's walk is done, so no walk holds a light the path is on its way to: held, up to
// 1 frame in 5 read one wrong on an M5 Max under KosmicKrisp (docs/DEFECTS.md). And called from one
// place: from two, one for a hit and one for a miss, 1 frame in 2 did.
void meet(Frame frame, PathState p, float reach) {
    bool weighs = p.last_density > 0.0 && !p.last_beneath;
    // How far the path had come since it last bounced: blends and smooth thin walls don't turn it.
    float come = dot(p.origin - p.last_at, p.direction);
    float3 absorption = p.volumes.s0.xyz;
    float3 met = float3(0.0);
    for (uint i = 0; i < frame.light_count; i++) {
        Light shining = frame.lights[i];
        if (!(shining.size > 0.0)) {
            continue;
        }
        float3 given;
        float density;
        if (shining.kind == 0) {
            float cone = versine(shining.size);
            // Half the squared distance between two unit ways is 1 less their cosine.
            float3 off = p.direction + shining.direction;
            if (reach < FARTHEST || 0.5 * dot(off, off) >= cone) {
                continue;
            }
            // Glass the path never leaves takes all it absorbs any of.
            given = select(absorption > 0.0, 0.0, 1.0) * shining.color
                / (PI * cone * (2.0 - cone));
            density = 1.0 / (2.0 * PI * cone);
        } else {
            float3 between = shining.position - p.last_at;
            float distance2 = dot(between, between);
            float radius2 = shining.size * shining.size;
            float along = dot(between, p.direction);
            bool outside = distance2 > radius2;
            float3 across = between - along * p.direction;
            float across2 = dot(across, across);
            if (across2 >= radius2 || (outside && along <= 0.0)
                || (!outside && push.trace->lights_as_cycles == 0)) {
                continue;
            }
            float half_chord = sqrt(radius2 - across2);
            float at = (outside ? along - half_chord : along + half_chord) - come;
            if (at < 0.0 || at >= reach) {
                continue;
            }
            given = shining.color * (in_range(shining, distance2) / (PI * radius2))
                * exp(-absorption * at);
            if (outside) {
                given *= in_cone(shining, -p.direction);
                density = 1.0 / (2.0 * PI * cone_of(radius2, distance2));
            } else {
                density = p.last_both ? 0.25 / PI : max(dot(p.last_normal, p.direction), 0.0) / PI;
            }
        }
        met += given * (weighs ? weighed(p.last_density, density) : 1.0);
    }
    if (any(met > 0.0)) {
        bring(p, p.throughput * met);
    }
}

#if defined(IN_AIR)
// Whether path `p` is still on the camera's own way: nothing has turned it, though it may have passed
// blends and smooth thin walls, the first of which counts as a bounce.
bool on_cameras_way(PathState p) {
    return p.last_density == 0.0 && all(p.last_normal == 0.0);
}

// Whether the fog scatters path `p` before `reach` along its way, and how far along it does, `at`.
//
// The point is drawn by the light the fog takes out on the way there, so a path that gets past it
// weighs what it did: Beer and Lambert's law is the chance that it does. The density is exponential
// in height, so its depth along a way inverts in closed form.
//
// The camera's own way is fogged as the raster fogs it: from `Fog::start` on, and letting
// `Fog::least` through, past a blend or a pane of the rest of the way alone. Those are the look's,
// not light's, so light on its other ways meets all of the fog. None is inside a solid's glass.
bool air_scatters(Frame frame, inout PathState p, float reach, out float at) {
    Fog fog = frame.fog;
    at = reach;
    if (p.volumes.depth > 0) {
        return false;
    }
    // How far behind `p.origin` the fog on the way begins, and where that is.
    float behind = 0.0;
    if (on_cameras_way(p)) {
        float seen = dot(p.origin - frame.camera, p.direction);
        // The camera's rays start at its near plane, and fog at its eye. Past what blends or a pane,
        // the way there is fogged already.
        behind = p.passes + p.bounce == 0 ? seen : 0.0;
        fog.start = max(fog.start - (seen - behind), 0.0);
    } else {
        fog.start = 0.0;
        fog.least = 0.0;
    }
    float3 origin = p.origin - p.direction * behind;
    float left =
        transmittance(fog, origin, p.direction, 0.0, reach + behind, reach >= FARTHEST);
    float taken = 1.0 - max(left, fog.least);
    float drawn = next(p.random);
    if (drawn >= taken) {
        return false;
    }
    float depth = -log(1.0 - drawn / taken * (1.0 - left));
    // The density's exponent there, and how far the depth is at that density.
    float thick = fog.falloff * (fog.height - origin.y - p.direction.y * fog.start);
    float along = depth / (fog.density * exp(min(thick, DENSEST)));
    // Then by how it thins on the way: -ln(1 - z) / z, or its series where the division would cancel.
    float rise = fog.falloff * p.direction.y;
    float z = along * rise;
    if (rise >= 0.0 && !(z < 1.0)) {
        // It thins away before it takes as much.
        return false;
    }
    if (!(z > -1e6)) {
        // From far above, where the density may be less than a float holds.
        along = (log(depth * -rise / fog.density) - thick) / -rise;
    } else {
        along *= abs(z) < 0.01 ? 1.0 + z * (0.5 + z / 3.0) : -log(1.0 - z) / z;
    }
    at = min(fog.start + along - behind, reach);
    return true;
}

// `scatter_path`'s part for a point of the fog, `at` along path `p`'s way: the fog takes its color's
// share of the light there, light finds it by next-event estimation as at a surface, and the path goes
// on by the phase function, whose density cancels it.
bool scatter_in_air<let LAYERS : uint, let SIZED : bool>(Frame frame, uint bounces, float at,
                                                         inout PathState p,
                                                         inout ShadowRay shadow) {
    // In a world without a sky, the light from all around that `Fog::luminance` gives what the eye
    // sees, as the raster has it.
    if (on_cameras_way(p) && frame.specular_levels == 0) {
        bring(p, p.throughput * frame.fog.ambient / frame.exposure);
    }
    if (p.bounce > bounces) {
        return false;
    }
    p.throughput *= frame.fog.scattered / frame.exposure;
    float g = frame.fog.anisotropy;
    p.origin += p.direction * at;
    Surface lit = {};
    lit.view = -p.direction;
    Lobes lobes = {};
    lobes.air = true;
    lobes.forward = g;
    lobes.both = true;
    // No normal: light comes from every way, and nothing lifts its shadow rays. Inside a lamp's sphere,
    // which lights only as Cycles has it (`Trace::lights_as_cycles`), next-event estimation then draws
    // its ways round one circle. Given an axis there, 1 frame in 4 lost a value on an M5 Max.
    Origin from = {};
    from.x = p.origin;
    shadow = direct_light<LAYERS, SIZED>(frame, lit, lobes, from, float3(0.0), float3(0.0),
                                         p.random);
    shadow.light *= p.throughput;
    float u = next(p.random);
    float turned = (1.0 - g * g) / (1.0 - g + 2.0 * g * u);
    float cosine = g < 0.001 ? 1.0 - 2.0 * u : (1.0 + g * g - turned * turned) / (2.0 * g);
    float sine = sqrt(max(1.0 - cosine * cosine, 0.0));
    float phi = 2.0 * PI * next(p.random);
    float3 t;
    float3 b;
    basis(p.direction, t, b);
    float3 way = normalize(t * (sine * cos(phi)) + b * (sine * sin(phi)) + p.direction * cosine);
    p.last_density = fog_phase(g, p.direction, way);
    p.last_at = p.origin;
    p.last_normal = float3(0.0);
    p.last_both = true;
    p.last_beneath = false;
    p.direction = way;
    p.bounce++;
    // Russian roulette, as `scatter_path` plays it.
    float most = max(p.throughput.r, max(p.throughput.g, p.throughput.b));
    if (p.bounce > 1 && most < 1.0) {
        if (next(p.random) < 1.0 - most) {
            return false;
        }
        p.throughput /= most;
    }
    return true;
}
#endif

// Advances path `p` by one ray segment (transparent pass or bounce). Returns true while the path
// continues, false once it terminates.
bool step_path<S : IScene, let LAYERS : uint, let SIZED : bool>(S scene, uint bounces,
                                                                inout PathState p) {
    ShadowRay shadow = no_shadow_ray();
    bool goes_on = scatter_path<S, LAYERS, SIZED>(scene, bounces, p, shadow);
    // Traced last, once the next way is drawn, so its walk holds the path and none of the point's
    // lobes, as `PathState` says why.
    if (any(shadow.light > 0.0)) {
        float3 passed = float3(1.0);
        if (shadow.reach > 0.0) {
            passed = scene.visibility(loadAligned<8>(push.frame).materials, shadow.from,
                                      shadow.way, shadow.reach);
#if defined(IN_AIR)
            Fog fog = loadAligned<8>(push.frame).fog;
            fog.start = 0.0;
            passed *= transmittance(fog, shadow.from, shadow.way, 0.0, shadow.reach,
                                    shadow.reach >= FARTHEST);
#endif
        }
        bring(p, shadow.light * passed);
    }
    return goes_on;
}

// `step_path` up to its shadow ray, `shadow`: what the segment finds, the light there and the next
// way.
bool scatter_path<S : IScene, let LAYERS : uint, let SIZED : bool>(S scene, uint bounces,
                                                                   inout PathState p,
                                                                   inout ShadowRay shadow) {
    // Loaded whole, as model.slang's `shadow_main` says why, and again once the walk is done, so
    // the walk holds none of it.
    Hit hit = scene.nearest(loadAligned<8>(push.frame).materials, p.origin, p.direction);
    Frame frame = loadAligned<8>(push.frame);
    if (SIZED) {
        float reach = FARTHEST;
        if (hit.found) {
            reach = distance(p.origin, found(frame.materials, hit, p.direction).world);
        }
#if defined(IN_AIR)
        float at;
        p.scatters = air_scatters(frame, p, reach, at) ? at : FARTHEST;
        reach = min(reach, p.scatters);
#endif
        // Turned by smooth glass, a path of 0 bounces meets them before its first bounce.
        if (any(p.last_normal != 0.0) || (p.bounce > 0 && push.trace->lights_as_cycles != 0)
#if defined(IN_AIR)
            // Where the fog turned it, it has no normal.
            || p.last_density > 0.0
#endif
        ) {
            meet(frame, p, reach);
        }
#if defined(IN_AIR)
        if (p.scatters < FARTHEST) {
            return scatter_in_air<LAYERS, SIZED>(loadAligned<8>(push.frame), bounces, p.scatters, p,
                                                 shadow);
        }
#endif
    }
    if (!hit.found) {
        if (frame.specular_levels > 0) {
            float3 sky = sky_light(frame, p.direction);
            float weight = p.last_density > 0.0 && !p.last_beneath
                ? weighed(p.last_density, sky_density(p.direction))
                : 1.0;
            // A path that leaves the world from inside glass never leaves the glass, which
            // takes all it absorbs any of.
            float3 left = select(p.volumes.s0.xyz > 0.0, 0.0, 1.0);
            bring(p, p.throughput * left * sky * weight);
        }
        return false;
    }
    Found at = found(frame.materials, hit, p.direction);
    // Inside glass, by Beer and Lambert's law over the way through it.
    if (any(p.volumes.s0.xyz > 0.0)) {
        p.throughput *= exp(-p.volumes.s0.xyz * distance(p.origin, at.world));
    }
    Material material = at.material;
    float4 color = sampled_at(material, 0, at.uv) * material.base_color * at.color;
    // Facing the side the ray came from.
    float3 geometric = at.front ? at.geometric : -at.geometric;
    // A blended surface covers its alpha's share: the rest of the paths go on from its far
    // side, as if it weren't there.
    if ((material.flags & BLENDED) != 0 && next(p.random) >= color.a) {
        p.passes++;
        if (p.passes > MOST_PASSES) {
            return false;
        }
        p.origin = offset_ray(at.world, -geometric);
        return true;
    }
    float3 given = emitted(material, color, at.uv, at.emissive);
    if (any(given > 0.0)) {
        if (LAYERS > 0) {
            given *=
                layers_pass(material, at.uv, abs(dot(normalize(at.normal), p.direction)));
        }
        float weight = p.last_density > 0.0 && !p.last_beneath
            ? hit_weight(hit, at, p.direction, p.last_at, p.last_normal, p.last_both,
                         p.last_density)
            : 1.0;
        bring(p, p.throughput * given * (weight / frame.emission_exposure));
    }
    // An unlit surface scatters nothing.
    if ((material.flags & UNLIT) != 0) {
        return false;
    }
    float4 surface = sampled_at(material, 1, at.uv);
    float2 mapped = sampled_at(material, 2, at.uv).xy * 2.0 - 1.0;
    // Past `bounces` a point only gives off light, and passes what a smooth thin wall lets
    // through, as Cycles' path then takes its transparent closures alone: shadow rays reach
    // emitters through them too, so the two ways weigh each other right.
    if (p.bounce > bounces) {
        float3 through =
            passed_straight(material, color.rgb, surface, mapped, at, p.direction);
        if (!any(through > 0.0)) {
            return false;
        }
        p.passes++;
        if (p.passes > MOST_PASSES) {
            return false;
        }
        p.throughput *= through;
        p.origin = offset_ray(at.world, -geometric);
        return true;
    }
    float roughness = roughness_of(material, surface);
    float metallic;
    float3 vertex_normal;
    float3 normal =
        shading_normal(material, at.normal, at.tangent, at.front, mapped, vertex_normal);
    Surface lit = surface_about(material, at.world, -p.direction, normal, vertex_normal, color.rgb,
                                surface, roughness, push.coat, metallic);
    // GGX, its glass's too, reflects nothing where the normal faces away from the view, as Cycles'
    // doesn't: a smooth mesh's at its outline, or a normal map's.
    bool facing = dot(lit.normal, lit.view) > 0.0;
    if (!facing) {
        lit.specular_weight = float3(0.0);
    }
    // A flat face's own normal, as Cycles takes it, where its corners' packed copies of it
    // would tip ways at its horizon to either side.
    if (at.flat) {
        lit.vertex_normal = geometric;
    }
    // Ways about the shading normal.
    float3 t;
    float3 b;
    basis(lit.normal, t, b);
    float3 view = -p.direction;
    float3 v = normalize(float3(dot(view, t), dot(view, b), lit.n_dot_v));
    Clearcoat clearcoat = {};
    if (LAYERS > 0) {
        clearcoat = clearcoat_at(material, at, lit, geometric);
    }
    Sheen sheen = no_sheen();
    if (LAYERS > 1) {
        sheen = sheen_at(material, at, lit, clearcoat);
        if (material.translucency > 0.0) {
            let_through(lit, material, metallic,
                        translucency_at(material, at.uv, float2(0.0), float2(0.0)));
        }
    }
    // Its glass, beside its coat and base (`surface_of`). A clearcoat leaves it what it doesn't
    // reflect toward the view, from either side of the glass, as Cycles' does, and so does a sheen.
    Glass glass = no_glass();
    float glass_weight = facing ? (1.0 - metallic) * material.transmission : 0.0;
    if (clearcoat.weight > 0.0 && glass_weight > 0.0) {
        glass_weight *= clearcoat_passes(material, at.uv, clearcoat.n_dot_v);
    }
    if (LAYERS > 1) {
        glass_weight *= sheen.passed;
    }
    if (glass_weight > 0.0) {
        float glassy = glass_roughness(material, surface);
        if ((material.flags & SOLID) != 0) {
            // Into the solid through its front face, else out of it, relative to the volume stack.
            float current_ior = p.volumes.depth > 0 ? p.volumes.s0.w : material.ior;
            float next_ior = p.volumes.depth > 0 ? p.volumes.s1.w : 1.0;
            float eta = at.front ? material.ior / p.volumes.s0.w : next_ior / current_ior;
            glass = solid_glass(glass_weight, glassy, eta, sqrt(saturate(color.rgb)), v,
                                push.coat);
        } else {
            glass = thin_glass(glass_weight, glassy, material.ior, color.rgb, v, push.coat);
        }
    }
    float dielectric = (1.0 - metallic) * (1.0 - material.transmission);
    Lobes lobes = lobes_of<LAYERS>(lit, v, dielectric, glass, clearcoat, sheen);
    // Next-event estimation finds nothing where every lobe is a delta, as smooth glass's are.
    if (lobes.estimated) {
        Origin from;
        from.x = at.world;
        from.geometric = geometric;
        from.normal = lit.vertex_normal;
        from.lifted = at.lifted;
        from.lifted_far = at.lifted_far;
        shadow = direct_light<LAYERS, SIZED>(frame, lit, lobes, from, t, b, p.random);
        shadow.light *= p.throughput;
    }
    // The next way: one lobe, picked by its chance. A way below the normal is the glass's, or what's
    // translucent's.
    float picked = next(p.random);
    float sheen_from = lobes.clearcoat_chance;
    float glass_from = sheen_from;
    if (LAYERS > 1) {
        glass_from += lobes.sheen_chance;
    }
    float specular_from = glass_from + lobes.glass_chance;
    float diffuse_from = specular_from + lobes.specular_chance;
    float translucent_from = diffuse_from + lobes.diffuse_chance;
    float3 l;
    bool delta = false;
    float3 delta_weight = float3(0.0);
    bool as_cloth = LAYERS > 1 && picked >= sheen_from && picked < glass_from;
    if (as_cloth) {
        float3 way = sheen_way(sheen, float2(next(p.random), next(p.random)));
        l = float3(dot(way, t), dot(way, b), dot(way, lit.normal));
    } else if (picked < sheen_from) {
        l = clearcoat_way(clearcoat, view, t, b, lit.normal, float2(next(p.random), next(p.random)));
    } else if (picked < specular_from) {
        l = glass_way(glass, v, p.random, delta, delta_weight);
    } else if (picked < diffuse_from) {
        float3 m = visible_normal(v, sqrt(lit.alpha2), float2(next(p.random), next(p.random)));
        l = reflect(-v, m);
        l = l.z > 0.0 ? l : float3(0.0);
    } else if (lobes.diffuse_chance > 0.0 || (LAYERS > 1 && lobes.translucent_chance > 0.0)) {
        float2 u = float2(next(p.random), next(p.random));
        float r = sqrt(u.x);
        float phi = 2.0 * PI * u.y;
        l = float3(r * cos(phi), r * sin(phi), sqrt(1.0 - u.x));
        // Rounding may take `picked` past the last chance above 0.
        if (LAYERS > 1 && lobes.translucent_chance > 0.0 && picked >= translucent_from) {
            l.z = -l.z;
        }
    } else {
        // It scatters nothing, or rounding took `picked` past the chances.
        return false;
    }
    // No way: Cycles' sampling ends the path.
    if (l.z == 0.0) {
        return false;
    }
    bool through = l.z < 0.0 && picked >= glass_from;
    // A smooth thin wall's or matched-IOR solid's straight-through delta keeps the ray's direction.
    bool straight_thin = delta && through && glass.thin;
    bool straight = straight_thin || (delta && through && abs(glass.eta - 1.0) < 1e-4);
    if (!straight) {
        p.direction = t * l.x + b * l.y + lit.normal * l.z;
    }
    // A way to the triangle's wrong side ends the path, as Cycles' sampling ends it.
    float side = dot(p.direction, geometric);
    if (through ? side >= 0.0 : side <= 0.0) {
        return false;
    }
    if (delta) {
        p.throughput *= delta_weight / lobes.glass_chance;
        if (straight_thin && p.bounce > 0) {
            // Past the camera's ray, a smooth wall passes light as Cycles' transparent closure
            // does: as a blend passes it, not a bounce.
            p.passes++;
            if (p.passes > MOST_PASSES) {
                return false;
            }
            p.origin = offset_ray(at.world, -geometric);
            return true;
        }
        // A delta's way: what it finds weighs nothing against next-event estimation, which
        // can't find it.
        p.last_density = 0.0;
        p.last_beneath = false;
        if (SIZED) {
            // Where lights of a size are met from (`meet`).
            p.last_at = at.world;
            if (!straight) {
                p.last_normal = lit.normal;
            }
        }
    } else {
        // Past the interpolated normal's horizon (which only a normal map reaches past): NEE
        // rejects reflected ways below it and transmitted ways above it. For reflection, Cycles'
        // Lambertian, its sheen and what's translucent take no way (`bump_shadowing_term`), so their
        // bounces end while specular and glass keep full MIS weight (`last_beneath`). For
        // transmission, glass keeps full MIS weight against the rejected NEE direction.
        bool beneath = through ? dot(p.direction, lit.vertex_normal) >= 0.0
                               : dot(p.direction, lit.vertex_normal) < 0.0;
        if (beneath && (picked >= diffuse_from || as_cloth)) {
            return false;
        }
        float density = bounce_density<LAYERS>(lobes, view, p.direction, l, !through, beneath);
        if (!(density > 0.0)) {
            return false;
        }
        if (beneath) {
            lit.diffuse_color = float3(0.0);
            lobes.sheen.color = float3(0.0);
            lit.translucent = float3(0.0);
        }
        float3 scattered =
            through ? float3(0.0) : reflected_by<LAYERS>(lit, lobes, p.direction, l);
        if (LAYERS > 1 && through && lobes.translucent_chance > 0.0) {
            scattered = translucent_by(lit, lobes, p.direction, l);
        }
        // Below its normal only by going through: a clearcoat's way there comes from the near side.
        if (lobes.glass_chance > 0.0 && (through || l.z > 0.0)) {
            float unused;
            scattered += glass_scattered(glass, v, l, unused);
        }
        p.throughput *= scattered / density;
        p.last_density = density;
        p.last_at = at.world;
        p.last_normal = lit.normal;
        p.last_both = lobes.both;
        p.last_beneath = beneath;
    }
    p.origin = offset_ray(at.world, through ? -geometric : geometric);
    // Into a solid through its front face, or out of it through its back face.
    if (through && !glass.thin && (LAYERS < 2 || (material.flags & SOLID) != 0)) {
        if (at.front) {
            push_volume(p.volumes, material.absorption, material.ior);
        } else {
            pop_volume(p.volumes);
        }
    }
    // Without bounces, smooth glass is only passed. Returning from here instead, paths came out wrong
    // in 1 frame of 13 on an M5 Max under KosmicKrisp.
    uint free = bounces == 0 && delta && through && p.passes < MOST_PASSES ? 1u : 0u;
    p.passes += free;
    p.bounce += 1u - free;
    // Russian roulette, as pbrt-v4's `PathIntegrator` plays it: from the second bounce on, a
    // path whose throughput's largest part is below 1 goes on with that part's chance, and
    // what it brings is weighed by 1 over it. It ends dim paths, and leaves the mean as it was.
    float most = max(p.throughput.r, max(p.throughput.g, p.throughput.b));
    if (p.bounce > 1 && most < 1.0) {
        if (next(p.random) < 1.0 - most) {
            return false;
        }
        p.throughput /= most;
    }
    return true;
}

// How rough a surface a probe's ray finds is at least, so that no light in a mirror is found by one
// ray in thousands: a probe spreads what it finds over a lobe about as wide.
static const float PROBE_LEAST_ROUGHNESS = 0.25;

// The most glass and blends a probe ray passes through before terminating.
static const uint PROBE_PASSES = 8;

// Light from one of `frame.lights` at a probe's hit, by all the lobes of `lit`. It's picked in one
// pass by the luminance `lit` sends on of each, its specular lobe spread evenly as `reflectance`.
//
// A light of a size lights as one without: a sphere wholly above a point's horizon lights it exactly
// so. Its shadow ray goes to a point drawn on its sphere, or a way drawn in its disk, as paths' do,
// so it stops at the lamp's sphere, short of the lamp's own bulb. The light of index `apart` is left
// out.
float3 probe_direct_light<S : IScene>(Frame frame, S scene, Surface lit, float3 reflectance,
                                      Origin origin, uint apart, inout Random random) {
    float total = 0.0;
    float held = 0.0;
    float3 unshadowed = float3(0.0);
    float3 held_arrived = float3(0.0);
    float3 to_held = float3(0.0);
    uint held_light = 0;
    for (uint i = 0; i < MOST_LIGHTS && i < frame.light_count; i++) {
        if (i == apart) {
            continue;
        }
        Light shining = frame.lights[i];
        float3 between = shining.position - origin.x;
        float reach2 = dot(between, between) * shining.inverse_range * shining.inverse_range;
        if (shining.kind != 0 && reach2 >= 1.0) {
            continue;
        }
        // Nothing inside a light's sphere is lit by it.
        if (shining.kind != 0 && dot(between, between) <= shining.size * shining.size) {
            continue;
        }
        float3 to_light;
        float3 arrived = arriving(frame.lights, i, origin.x, to_light);
        if (!any(arrived > 0.0)) {
            continue;
        }
        float n_dot_l = dot(lit.normal, to_light);
        bool behind = comes_behind(lit, to_light);
        if (!behind && (n_dot_l <= 0.0 || dot(lit.vertex_normal, to_light) < 0.0)) {
            continue;
        }
        float3 reflected;
        if (behind) {
            reflected = light_through(lit, to_light, 0.0, true, push.coat) * arrived;
        } else {
            float3 kept_diff;
            if (lit.glossy) {
                float3 f0 = lit.metal;
                kept_diff = 1.0 - f0 - (1.0 - f0) * diffuse_fresnel(n_dot_l);
            } else {
                float3 albedo = coat_albedo_at(lit.dielectric, n_dot_l, lit.roughness, push.coat);
                kept_diff = lit.through_coat * (1.0 - albedo);
            }
            reflected = (kept_diff * lit.diffuse_color + reflectance) * (arrived * n_dot_l / PI);
        }
        float share = luminance(reflected);
        uint exp_bits = asuint(share) & 0x7F800000u;
        if (exp_bits == 0x7F800000u || exp_bits == 0u || !(share > 0.0)) {
            continue;
        }
        total += share;
        if (held == 0.0 || next(random) * total < share) {
            held = share;
            unshadowed = reflected;
            held_arrived = arrived * n_dot_l;
            to_held = to_light;
            held_light = i;
        }
    }
    if (!(held > 0.0)) {
        return float3(0.0);
    }
    // It was picked by how much it lights, and lights by the surface's lobes: `unshadowed` holds what
    // comes through it whole.
    bool through_it = comes_behind(lit, to_held);
    if (!through_it) {
        unshadowed = brdf(lit, to_held, dot(lit.normal, to_held), push.coat) * held_arrived;
    }
    float3 from = shadow_start(origin, to_held, through_it);
    float3 way = to_held;
    float reach = FARTHEST;
    Light shining = frame.lights[held_light];
    bool trace_shadow = shining.kind == 0;
    float3 target = shining.position;
    if (shining.size > 0.0) {
        Shone shone = shone_from(shining, origin.x, lit.normal, false,
                                 float2(next(random), next(random)));
        way = shone.way;
        to_held = way;
        target = shone.target;
    }
    if (shining.kind != 0) {
        float3 between = target - from;
        float reach2 = dot(between, between);
        if (reach2 > 1e-12 && dot(between, to_held) > 0.0) {
            reach = sqrt(reach2);
            way = between / reach;
            trace_shadow = true;
        }
    }
    float3 through = trace_shadow
        ? scene.probe_visibility(frame.materials, from, way, reach)
        : float3(1.0);
    // Divide by `held` before multiplying by `total`: `unshadowed / held` is O(1) so extreme
    // brightness ratios cannot overflow `total / held` to +Inf and turn zero channels into NaN.
    float3 estimate = total == held ? unshadowed : (unshadowed / held) * total;
    return estimate * through;
}

// How far apart in UV the texels are that a probe's ray, or the gather's, reads `far` from where it
// left, on a triangle of `area` that takes `uv_area` of UV. The ray stands for a patch as wide as one
// of `RAYS` rays' share of a sphere. One texel of level 0 would stand for all of that patch, so a
// texture's contrast would show as noise.
//
// They are at most a 16th as far apart as a square of the triangle's UV area is wide. Past its edges
// an atlas holds other things, which texels reach over. By a model, a glowing panel of two triangles
// in a black atlas so gives 0.96 of its light, and a strip 40 times as long as wide 0.88. By texels of
// half the triangle, they would give 0.6 and 0.2.
float texels_apart(float uv_area, float area, float far) {
    float wide = far * sqrt(4.0 * PI / float(RAYS));
    return sqrt(uv_area) * min(wide / sqrt(area), 1.0 / 16.0);
}

// `material`'s map `which` at `uv`, by texels `apart` in UV (`texels_apart`).
float4 sampled_wide(Material material, uint which, float2 uv, float apart) {
    return sampled_by(material, which, uv, float2(apart, 0.0), float2(0.0, apart));
}

// `emitted`, by such texels.
float3 emitted_wide(Material material, float4 color, float2 uv, float apart, float3 emissive) {
    return emitted_by(material, color, uv, float2(apart, 0.0), float2(0.0, apart), emissive);
}

// The most a probe's ray goes on over what it finds round a lamp, and the least share of the light there
// that must come by it for that. A lantern's black iron sends on too little to be worth two walks more,
// and reads the probes round it.
static const uint LAMP_BOUNCES = 4;
static const float LAMP_LEAST = 0.2;

// Whether `world` is round a lamp, as a shade's inside is.
bool beside_lamp(Frame frame, float3 world) {
    for (uint i = 0; i < MOST_LIGHTS && i < frame.light_count; i++) {
        float3 between = frame.lights[i].position - world;
        if (frame.lights[i].kind != 0 && dot(between, between) < LAMP_ROUND * LAMP_ROUND) {
            return true;
        }
    }
    return false;
}

// How many rays of a probe's update draw random numbers: those it traces, then its emitters' samples.
static const uint PROBE_DRAWS = ALL_RAYS + NEE_RAYS;

// Random numbers for draw `draw` of probe `group_x & 1` of scheduled pair `group_x >> 1`, by the probe and
// its turn alone. So a turn traced again draws the same lights (probes.slang's `follows`). They're made
// after a walk, from memory, so that none is held across it.
Random probe_random(uint group_x, uint draw) {
    uint4 selected = loadAligned<8>(push.probes).selected[group_x >> 1u];
    uint half = group_x & 1u;
    uint probe = ((selected.x >> 16u) * PROBE_PAIRS + (selected.x & 0xFFFFu)) * 2u + half;
    return seeded(uint2(probe, draw), half_turn(selected, half));
}

// Traces one bounce-light probe ray from `origin` along `direction`, ray `ray` of probe `group_x`.
// - Unoccluded sky misses return `(0, 0, 0, SKY_MISS)`; sky misses after glass attenuation return
//   `SKY_MISS` with probability `saturate(luminance(throughput))` so tinted/partial glass preserves
//   accumulated light and attenuates sky visibility.
// - Blended surfaces pass through stochastically with probability `1 - color.a`, matching `path()`.
// - Solid-glass exit faces (`SOLID && !at.front`) attenuate `throughput` by the exit face's
//   `glass_faces` before stepping through, matching `probe_visibility` without backface termination;
//   double-sided thin glass shades both faces via `slab()`, and single-sided thin glass backfaces
//   pass through. Opaque single-sided backfaces return `(0, 0, 0, -total_dist)`.
// - Opaque hits evaluate direct light, emission (over `Frame::emission_exposure`)
//   with balance-heuristic MIS against probe emitter NEE, and multi-bounce probe lookup.
// - Round a lamp the ray goes on over a hit that sends much light on as a path does, up to
//   `LAMP_BOUNCES` times, in place of that lookup. No probe stands inside a shade, and the light that
//   bounces about in there is many times the room's, which probes would give.
//
// It holds little across a walk: it reads the frame after the hit, and the probes round the hit
// before the shadow ray. With more held, a value still read wrong after a walk in 1 frame of
// 329,000 on an M5 Max under KosmicKrisp (`Walked::walk`, docs/DEFECTS.md).
float4 probe_light<S : IScene>(S scene, float3 origin, float3 direction,
                               bool bouncing, float emission_exposure, uint group_x, uint ray) {
    float3 throughput = float3(1.0);
    float3 light = float3(0.0);
    float3 start = origin;
    float first_dist = 0.0;
    bool hit_any = false;
    uint bounces = 0;
    // Read from the frame whole, as model.slang's `shadow_main` says why.
    Material* materials = loadAligned<8>(push.frame).materials;
    float inv_emission_exposure = 1.0 / max(emission_exposure, 1e-6);
    for (uint passes = 0; passes <= PROBE_PASSES; passes++) {
        Hit hit = scene.nearest_face(materials, origin, direction);
        Random random = probe_random(group_x, ray + passes * PROBE_DRAWS);
        if (!hit.found) {
            if (!hit_any) {
                return float4(0.0, 0.0, 0.0, SKY_MISS);
            }
            if (bounces > 0) {
                Frame frame = loadAligned<8>(push.frame);
                if (frame.specular_levels > 0u) {
                    // Blurred as a mirror is, for the same reason.
                    float level = PROBE_LEAST_ROUGHNESS * float(frame.specular_levels - 1);
                    light += throughput * frame.sky_luminance
                        * cubes[frame.specular]
                              .SampleLevel(samplers[LINEAR_CLAMP],
                                           sky_way(frame.sky_turn, direction), level)
                              .rgb;
                }
                return float4(min(finite(max(light, 0.0)), BRIGHTEST), first_dist);
            }
            float sky_p = saturate(luminance(throughput));
            if (next(random) < sky_p) {
                return float4(0.0, 0.0, 0.0, SKY_MISS);
            }
            float3 out_light = any(light > 0.0)
                ? light / max(1.0 - sky_p, 0.05)
                : float3(0.0);
            return float4(min(finite(max(out_light, 0.0)), BRIGHTEST), first_dist);
        }
        Found at = found(materials, hit, direction);
        Material material = at.material;
        float3 geometric = at.front ? at.geometric : -at.geometric;
        float apart = texels_apart(at.uv_area, at.area, distance(start, at.world));
        bool is_glass = material.transmission > 0.0;
        bool is_solid = (material.flags & SOLID) != 0u;
        bool is_blended = (material.flags & BLENDED) != 0u;
        bool is_two_sided = (push.traced[hit.instance].flags & TRACED_BOTH_FACES) != 0u;

        // Check glass and blended passthrough BEFORE opaque backface termination.
        if (is_blended && !at.front && !is_two_sided) {
            origin = offset_ray(at.world, -geometric);
            continue;
        }
        if (is_glass && !at.front) {
            if (is_solid) {
                float4 exit_color =
                    sampled_wide(material, 0, at.uv, apart) * material.base_color * at.color;
                float4 exit_surface = sampled_wide(material, 1, at.uv, apart);
                bool glossy = (material.flags & SPECULAR_GLOSSINESS) != 0u;
                float exit_metallic = glossy ? 0.0 : saturate(material.metallic * exit_surface.b);
                float3 exit_reflected;
                float3 exit_through;
                float c = max(abs(dot(geometric, direction)), 1e-4);
                glass_faces(material, exit_color.rgb, c, exit_reflected, exit_through);
                if (!hit_any) {
                    hit_any = true;
                    first_dist = distance(start, at.world);
                }
                throughput *= (1.0 - exit_metallic) * material.transmission * exit_through;
                if (!any(throughput > 0.0)) {
                    return float4(min(finite(max(light, 0.0)), BRIGHTEST), first_dist);
                }
                origin = offset_ray(at.world, -geometric);
                continue;
            }
            if (!is_two_sided) {
                origin = offset_ray(at.world, -geometric);
                continue;
            }
        }
        if (!at.front && !is_two_sided && !is_glass && !is_blended) {
            if (bounces > 0) {
                return float4(min(finite(max(light, 0.0)), BRIGHTEST), first_dist);
            }
            return float4(0.0, 0.0, 0.0, -distance(start, at.world));
        }

        float4 color = sampled_wide(material, 0, at.uv, apart) * material.base_color * at.color;
        if (is_blended && next(random) >= saturate(color.a)) {
            origin = offset_ray(at.world, -geometric);
            continue;
        }
        if (!hit_any) {
            hit_any = true;
            first_dist = distance(start, at.world);
        }
        float4 surface = sampled_wide(material, 1, at.uv, apart);
        float3 passed = float3(0.0);
        float3 own = float3(0.0);
        bool goes_on = false;

        float3 given =
            emitted_wide(material, color, at.uv, apart, at.emissive) * inv_emission_exposure;
        if (any(given > 0.0)) {
            float w_ray = 1.0;
            uint first = push.traced[hit.instance].emitters;
            if (bounces == 0 && push.emitter_count > 0u && first != NO_EMITTERS) {
                float3 to = at.world - start;
                float dist2 = max(dot(to, to), 1e-6);
                float emit_facing = abs(dot(at.geometric, direction));
                float solid_angle = min(at.area * emit_facing / dist2, 2.0 * PI);
                float chance = emitter_chance(first + hit.primitive, start, float3(0.0), true);
                float p_nee = solid_angle > 1e-12 ? chance / solid_angle : 0.0;
                float p_ray = 1.0 / (4.0 * PI);
                w_ray = p_ray / (p_ray + (float(NEE_RAYS) / float(RAYS)) * p_nee);
            }
            own += given * w_ray;
        }

        if ((material.flags & UNLIT) == 0u) {
            // Wholly rough once the ray has gone on: a lamp's light off brass beside it, sent one way,
            // is found by one ray in thousands.
            float roughness = bounces > 0
                ? 1.0 : max(roughness_of(material, surface), PROBE_LEAST_ROUGHNESS);
            float metallic;
            // Bumps are finer than what a ray stands for, so no normal map is read.
            Surface lit = surface_of(material, at.world, -direction, geometric, at.normal,
                                     at.tangent, at.front, color.rgb, surface, roughness,
                                     float2(0.0), push.coat, true, metallic);
            if (at.flat) {
                lit.vertex_normal = geometric;
            }
            if (material.translucency > 0.0) {
                let_through(lit, material, metallic,
                            translucency_at(material, at.uv, float2(apart, 0.0), float2(0.0, apart)));
            }
            if (is_glass) {
                float3 reflected;
                float3 through;
                float c = max(abs(dot(lit.normal, direction)), 1e-4);
                glass_faces(material, color.rgb, c, reflected, through);
                passed += (1.0 - metallic) * material.transmission * through;
            }
            float dielectric =
                lit.glossy ? 0.0 : (1.0 - metallic) * (1.0 - material.transmission);
            float3 reflectance = specular_reflectance(push.frame, push.coat, lit, dielectric);
            if (any(lit.diffuse_color + lit.translucent + reflectance > 0.0)) {
                Origin from;
                from.x = at.world;
                from.geometric = geometric;
                from.normal = lit.vertex_normal;
                from.lifted = at.lifted;
                from.lifted_far = at.lifted_far;
                Frame frame = loadAligned<8>(push.frame);
                float3 bounced = float3(0.0);
                // As if all it reflects were diffuse.
                float3 sent = lit.diffuse_color * diffuse_kept(lit) + reflectance;
                goes_on = bouncing && bounces < LAMP_BOUNCES && !is_glass
                    && luminance(throughput * sent) >= LAMP_LEAST
                    && beside_lamp(frame, at.world);
                if (goes_on) {
                    passed = sent;
                } else if (bouncing) {
                    Ways ways;
                    ways.world = at.world;
                    ways.vertex_normal = lit.vertex_normal;
                    ways.normal = lit.normal;
                    ways.view = -direction;
                    // About where the specular lobe's middle is (Lagarde and de Rousiers, "Moving
                    // Frostbite to Physically Based Rendering", 2014).
                    float smooth = 1.0 - roughness;
                    float3 mirror = reflect(direction, lit.normal);
                    float3 toward = normalize(lerp(lit.normal, mirror,
                                                   smooth * (sqrt(smooth) + roughness)));
                    float4 diffuse_probed;
                    float4 specular_probed;
                    bounce_for_probe(push.frame, ways, toward, diffuse_probed, specular_probed);
                    float3 diffused = diffuse_probed.rgb;
                    float3 mirrored = specular_probed.rgb;
                    if (frame.specular_levels > 0u) {
                        SamplerState clamp_ = samplers[LINEAR_CLAMP];
                        diffused += cubes[frame.irradiance]
                            .SampleLevel(clamp_, sky_way(frame.sky_turn, lit.normal), 0.0)
                            .rgb * (diffuse_probed.a * frame.sky_luminance);
                        mirrored += cubes[frame.specular]
                            .SampleLevel(clamp_, sky_way(frame.sky_turn, toward),
                                         roughness * float(frame.specular_levels - 1))
                            .rgb * (specular_probed.a * frame.sky_luminance);
                    }
                    bounced = diffused * lit.diffuse_color * diffuse_kept(lit)
                        + mirrored * reflectance;
                    if (any(lit.translucent > 0.0)) {
                        float3 unused;
                        bounced += light_behind(push.frame, lit, 1.0, false, false, unused);
                    }
                }
                own += probe_direct_light(frame, scene, lit, reflectance, from, 0xFFFFFFFFu, random);
                own += bounced;
            }
        }
        light += throughput * own;
        throughput *= passed;
        if (!any(throughput > 0.0)) {
            return float4(min(finite(max(light, 0.0)), BRIGHTEST), first_dist);
        }
        if (goes_on) {
            bounces++;
            // Seeded anew, so that nothing random is held across the shadows' walks.
            Random turned = probe_random(group_x, ray + (PROBE_PASSES + 1 + passes) * PROBE_DRAWS);
            float u = next(turned);
            direction = turned_from(geometric, sqrt(u), sqrt(1.0 - u), TAU * next(turned));
        }
        origin = offset_ray(at.world, goes_on ? geometric : -geometric);
    }
    return float4(min(finite(max(light, 0.0)), BRIGHTEST), hit_any ? first_dist : distance(start, origin));
}

// Omnidirectional emitter NEE sample for a probe at `probe_pos`, balance-MIS weighted against the
// `RAYS` primary rays. An emission of 1 shows as 1 at `emission_exposure`. `u` places it on the
// emitter picked.
void probe_nee<S : IScene>(Frame frame, S scene, float3 probe_pos, float emission_exposure,
                           float2 u, inout Random random, out float3 out_dir,
                           out float3 out_flux) {
    out_dir = float3(0.0);
    out_flux = float3(0.0);
    float chance;
    uint picked = picked_emitter(probe_pos, float3(0.0), true, random, chance);
    if (!(chance > 0.0)) {
        return;
    }
    uint2 emitter = push.emitters[picked];
    Corners corners = corners_of(emitter.x, emitter.y);
    float4x4 transform = world_from_traced(corners.header, emitter.x);
    float3 pa = mul(transform, float4(corners.a.position, 1.0)).xyz;
    float3 pb = mul(transform, float4(corners.b.position, 1.0)).xyz;
    float3 pc = mul(transform, float4(corners.c.position, 1.0)).xyz;
    float root = sqrt(u.x);
    float3 w = float3(1.0 - root, root * (1.0 - u.y), root * u.y);
    float3 crossed = cross(pb - pa, pc - pa);
    float area = 0.5 * length(crossed);
    if (!(area > 0.0)) {
        return;
    }
    float3 front = normalize(crossed) * (determinant((float3x3)transform) < 0.0 ? -1.0 : 1.0);
    float3 point = w.x * pa + w.y * pb + w.z * pc;
    float3 to = point - probe_pos;
    float dist2 = dot(to, to);
    if (!(dist2 > 1e-8)) {
        return;
    }
    float3 nee_dir = to * rsqrt(dist2);
    float facing = -dot(front, nee_dir);
    bool two_sided = (push.traced[emitter.x].flags & TRACED_BOTH_FACES) != 0u;
    if (facing == 0.0 || (facing < 0.0 && !two_sided)) {
        return;
    }
    Material material = frame.materials[corners.material];
    float2 uv = w.x * corners.a.uv + w.y * corners.b.uv + w.z * corners.c.uv;
    float4 vertices = w.x * corners.a.color + w.y * corners.b.color + w.z * corners.c.color;
    float4 color = sampled_at(material, 0, uv) * material.base_color * vertices * corners.tint;
    if (color.a < material.cutoff) {
        return;
    }
    float covered = (material.flags & BLENDED) != 0u ? saturate(color.a) : 1.0;
    // An unlit one gives off the color read above, of level 0. With that read by such texels too, more
    // frames lost values after a walk (docs/DEFECTS.md).
    float apart = texels_apart(uv_area_of(corners.a, corners.b, corners.c), area, sqrt(dist2));
    float3 L_emit = emitted_wide(material, color, uv, apart, corners.emissive) * covered
        / max(emission_exposure, 1e-6);
    if (!any(L_emit > 0.0)) {
        return;
    }
    float3 short_of = offset_ray(point, facing > 0.0 ? front : -front) - probe_pos;
    float3 through = float3(1.0);
    if (dot(short_of, nee_dir) > 0.0) {
        float reach = length(short_of);
        if (reach > 1e-6) {
            through = scene.probe_visibility(frame.materials, probe_pos, short_of / reach, reach);
        }
    }
    if (!any(through > 0.0)) {
        return;
    }
    float solid_angle = min(area * abs(facing) / max(dist2, 1e-6), 2.0 * PI);
    float p_nee = solid_angle > 1e-12 ? chance / solid_angle : 0.0;
    float p_ray = 1.0 / (4.0 * PI);
    float w_nee = p_nee > 0.0 ? p_nee / (p_nee + (float(RAYS) / float(NEE_RAYS)) * p_ray) : 0.0;
    out_dir = nee_dir;
    out_flux = min(finite(max(L_emit * through * solid_angle * w_nee / max(chance, 1e-6), 0.0)),
                   BRIGHTEST);
}

// Traces ray `ray_idx` (and emitter NEE sample if `ray_idx < NEE_RAYS`) for selected probe
// `group_x` (`pair_idx = group_x >> 1`, `half = group_x & 1`) through `scene`.
void probe_rays<S : IScene>(S scene, uint group_x, uint ray_idx) {
    ProbesPush probes = loadAligned<8>(push.probes);
    uint pair_idx = group_x >> 1u;
    uint half = group_x & 1u;
    if (pair_idx >= probes.control[0].x) {
        return;
    }
    ProbeUpdate update = *probes.update;
    uint packed = probes.selected[pair_idx].x;
    uint cascade = packed >> 16u;
    uint pair_in_c = packed & 0xFFFFu;
    uint probe_idx = pair_in_c * 2u + half;
    float4 corner = update.corners[cascade];
    uint3 wraps = update.wraps[cascade].xyz;
    uint slot = update.wraps[cascade].w;
    uint3 at_cell = (probe_slot(probe_idx) + PROBES - wraps % PROBES) % PROBES;
    float4 state = textures[update.states_sampled].Load(int3(probe_texel(slot, probe_idx), 0));
    bool state_finite = all((asuint(state) & 0x7F800000u) != 0x7F800000u);
    float3 offset = state_finite ? state.xyz : float3(0.0);
    float3 origin = corner.xyz + (float3(at_cell) + offset) * corner.w;

    uint place = probe_place(slot, probe_idx);
    uint turn = half_turn(probes.selected[pair_idx], half);
    float3 dir = ray_way(place, turn, ray_idx);
    // The frame that finds that all have entered knows it first.
    bool bouncing = update.bouncing != 0u || probes.control[0].w == 0u;
    float4 found = probe_light(scene, origin, dir, bouncing,
                               update.emission_exposure, group_x, ray_idx);
    // Read anew after a walk, which may lose an address held: a write would then land anywhere.
    float4* found_at = loadAligned<8>(push.probes).rays;
    found_at[group_x * ALL_RAYS + ray_idx] = found;

    // The rays aimed round lamps go to threads that trace no emitter's.
    uint aimed = ray_idx - NEE_RAYS;
    if (aimed < AIMED_RAYS) {
        float4* ways = loadAligned<8>(push.probes).nee;
        float4 way = ways[group_x * NEE_STRIDE + AIMED_WAYS + aimed];
        float4 lit = float4(0.0);
        if (way.w > 0.0) {
            lit = probe_light(scene, origin, way.xyz, bouncing,
                              update.emission_exposure, group_x, RAYS + aimed);
        }
        found_at = loadAligned<8>(push.probes).rays;
        found_at[group_x * ALL_RAYS + RAYS + aimed] = lit;
    }

    if (push.emitter_count > 0u && ray_idx < NEE_RAYS) {
        float3 nee_dir;
        float3 nee_flux;
        float2 u = r2_point(~place, turn * NEE_RAYS + ray_idx);
        Random random = probe_random(group_x, ALL_RAYS + ray_idx);
        probe_nee(loadAligned<8>(push.frame), scene, origin, update.emission_exposure, u, random,
                  nee_dir, nee_flux);
        uint nee_base = group_x * NEE_STRIDE + ray_idx * 2u;
        float4* samples = loadAligned<8>(push.probes).nee;
        samples[nee_base] = float4(nee_dir, 0.0);
        samples[nee_base + 1u] = float4(nee_flux, 0.0);
    }
}

// The half float nearest `x`, 0 to `BRIGHTEST`, as an f32. The view's colors hold halves, and a
// store may round toward zero, as KosmicKrisp's does: every pixel half a step dark, 0.035% on
// average. A half stores exactly.
float3 nearest_half(float3 x) {
    // Normal halves keep 10 of an f32's 23 bits of mantissa; below 2^-14, steps of 2^-24.
    uint3 kept = (asuint(x) + 0x1000u) & ~0x1FFFu;
    return select(x < 6.103515625e-5, round(x * 16777216.0) / 16777216.0, asfloat(kept));
}

// Paths summed into one pixel's block slot before folding into its total slot (`SUM_BLOCK` is a
// power of two), so long runs preserve f32 precision without holding an accumulator across paths.
static const uint SUM_BLOCK = 4096u;

// Traces `pixel`'s paths of this frame through `scene`, and writes its light so far. Each path runs
// in its own inner loop rather than flattening `(sample, bounce)` into one loop: flattening kept
// `PathState` live across divergent sample restarts and corrupted isolated textured pixels to NaN
// on Apple M5 Max under KosmicKrisp.
void traced<S : IScene, let LAYERS : uint, let SIZED : bool>(Trace trace, S scene, uint2 pixel) {
    if (pixel.x >= trace.size.x || pixel.y >= trace.size.y) {
        return;
    }
    // Loaded whole, as model.slang's `shadow_main` says why. Only its exposure is used, once the
    // paths are done, but it's loaded here: loaded there, pixels came out wrong in 1 to 6% of frames
    // on an M5 Max under KosmicKrisp (docs/DEFECTS.md). Where a sheen may cover points, it's the
    // other way round: held over the paths, the exposure was lost in 3% of frames, and loaded there
    // in none.
    Frame frame = loadAligned<8>(push.frame);
    uint base = (pixel.y * trace.size.x + pixel.x) * 2u;
    if (trace.taken == 0) {
        rewrite((uint4*)(push.sums + base), uint4(0u));
        rewrite((uint4*)(push.sums + base + 1u), uint4(0u));
    }
    for (uint s = 0; s < trace.samples; s++) {
        uint n = trace.taken + s;
        PathState p = start_path(trace, pixel, n, base);
        while (step_path<S, LAYERS, SIZED>(scene, trace.bounces, p)) {
        }
        if (((n + 1u) & (SUM_BLOCK - 1u)) == 0u) {
            uint4* sums = (uint4*)(push.sums + base);
            rewrite(sums + 1, asuint(asfloat(reread(sums + 1)) + asfloat(reread(sums))));
            rewrite(sums, uint4(0u));
        }
    }
    uint total = trace.taken + trace.samples;
    float3 mean = total > 0u
        ? (asfloat(reread((uint4*)(push.sums + base + 1u)).rgb)
           + asfloat(reread((uint4*)(push.sums + base)).rgb)) / float(total)
        : float3(0.0);
    float exposure = LAYERS > 1 ? loadAligned<8>(push.frame).exposure : frame.exposure;
    float3 shown = min(mean * exposure, BRIGHTEST);
    storage[trace.target][uint3(pixel, 0)] = float4(nearest_half(shown), 1.0);
}


[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void trace_main(uint3 pixel: SV_DispatchThreadID) {
    Trace trace = *push.trace;
    Queried scene;
    scene.address = trace.scene;
    traced<Queried, 0, false>(trace, scene, pixel.xy);
}

[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void walk_main(uint3 pixel: SV_DispatchThreadID) {
    Rewalked scene;
    traced<Rewalked, 0, false>(*push.trace, scene, pixel.xy);
}

// `trace_main` and `walk_main` where a material has a clearcoat or coats are layered as Cycles does
// (`coated`), where some of the frame's lights have a size (`sized`), and where both are so
// (`coated_sized`). Apart from them, so a frame without either holds none of their registers. Where
// a material has a sheen or is translucent, one more traces all of it (`cloth`).

[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void trace_coated_main(uint3 pixel: SV_DispatchThreadID) {
    Trace trace = *push.trace;
    Queried scene;
    scene.address = trace.scene;
    traced<Queried, 1, false>(trace, scene, pixel.xy);
}

[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void walk_coated_main(uint3 pixel: SV_DispatchThreadID) {
    Rewalked scene;
    traced<Rewalked, 1, false>(*push.trace, scene, pixel.xy);
}

[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void trace_sized_main(uint3 pixel: SV_DispatchThreadID) {
    Trace trace = *push.trace;
    Queried scene;
    scene.address = trace.scene;
    traced<Queried, 0, true>(trace, scene, pixel.xy);
}

[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void walk_sized_main(uint3 pixel: SV_DispatchThreadID) {
    Rewalked scene;
    traced<Rewalked, 0, true>(*push.trace, scene, pixel.xy);
}

[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void trace_coated_sized_main(uint3 pixel: SV_DispatchThreadID) {
    Trace trace = *push.trace;
    Queried scene;
    scene.address = trace.scene;
    traced<Queried, 1, true>(trace, scene, pixel.xy);
}

[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void walk_coated_sized_main(uint3 pixel: SV_DispatchThreadID) {
    Rewalked scene;
    traced<Rewalked, 1, true>(*push.trace, scene, pixel.xy);
}

[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void trace_cloth_main(uint3 pixel: SV_DispatchThreadID) {
    Trace trace = *push.trace;
    Queried scene;
    scene.address = trace.scene;
    traced<Queried, 2, true>(trace, scene, pixel.xy);
}

[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void walk_cloth_main(uint3 pixel: SV_DispatchThreadID) {
    Rewalked scene;
    traced<Rewalked, 2, true>(*push.trace, scene, pixel.xy);
}

void probes_walk(uint3 group, uint3 local) {
    Rewalked scene;
    probe_rays(scene, group.x, local.x);
}

#if defined(WALKED_PROBES)
#define PROBES_USE_WALKED 1
#elif defined(QUERIED)
#if QUERIED == 0
#define PROBES_USE_WALKED 1
#endif
#endif

#if defined(PROBES_USE_WALKED)
[shader("compute")]
[numthreads(RAYS, 1, 1)]
void probes_main(uint3 group: SV_GroupID, uint3 local: SV_GroupThreadID) {
    probes_walk(group, local);
}
#else
[shader("compute")]
[numthreads(RAYS, 1, 1)]
void probes_main(uint3 group: SV_GroupID, uint3 local: SV_GroupThreadID) {
    Queried scene;
    scene.address = push.trace->scene;
    probe_rays(scene, group.x, local.x);
}
#endif

// Threads per workgroup and max X workgroups for `rt_reflections_main`'s 2D indirect dispatch.
static const uint RT_REFLECTION_GROUP = 64u;
static const uint RT_REFLECTION_MAX_GROUPS_X = 4096u;
// The most blends and glass a reflected ray passes through, as many as a probe's.
static const uint RT_REFLECTION_PASSES = 8u;
// Minimum effective roughness on RT reflection secondary hits: bounds single-sample GGX variance
// while letting curved surfaces widen further via `filtered_roughness`.
static const float RT_MIN_HIT_ROUGHNESS = 0.12;

// The rays a lobe's mean holds that each one's share of the sky is chosen for, as shading.slang's
// `SKY_TAPS_AVERAGED`: 64 frames of 9 pixels', and 24 where they're grainy.
static const float LOBE_RAYS_AVERAGED = 1024.0;

// Data for `rt_reflections_main`, uploaded and bound at `push.probes`.
// Pure POD (zero pointers, 128 bytes); matches `RtReflectionData` in `src/reflections.rs` field
// for field.
struct RtReflectionData {
    // 0..64: ahead-Z view space (X right, Y up, Z ahead) to world space:
    // `world_from_view * scale(1, 1, -1)` (column-major `mul(world_from_ahead, v)`).
    float4x4 world_from_ahead;
    // 64..72: per-UV view-space X/Y scale (`Unprojection::view_mul`, as in `reflections.slang`).
    float2 view_mul;
    // 72..80: per-UV view-space X/Y offset (`Unprojection::view_add`):
    // `center = float3((view_mul * uv + view_add) * z, z)`.
    float2 view_add;
    // 80..84: view-space depth numerator (`Unprojection::depth_mul`).
    float depth_mul;
    // 84..88: view-space depth offset (`Unprojection::depth_add`):
    // `z = min(depth_mul / (depth_add + depth), FARTHEST)`.
    float depth_add;
    // 88..92: padding.
    float _pad0;
    // 92..96: `Trace::noise` in reflections.slang, not 0 where each ray is a way over its surface's
    // lobe: `surfaces` holds lobe.slang's surfaces, and `push.tree` each pixel's ray.
    uint lobes;
    // 96..104: view dimensions in pixels.
    uint2 size;
    // 104..112: bindless sampled front depth textures (same pair as `reflections.slang`).
    uint2 depths;
    // 112..116: mip-0 bindless storage slot of the reflections image (`rgba16f`).
    uint reflected;
    // 116..120: mip-0 bindless storage slot of the surfaces image (`rgba16f`).
    uint surfaces;
    // 120..128: padding to 128 bytes.
    uint2 _pad1;
};

// What a pixel's reflected ray starts from, by the pixel's depth, surface and ray. It's read anew
// wherever it's used (`reflected_from`), so no walk holds it.
struct ReflectedFrom {
    // The pixel's point in the world, how far that is from the eye, and the normal there, in the
    // view's space too where rays don't spread over lobes.
    float3 world;
    float away;
    float3 normal;
    float3 view_normal;
    // Its texel of the surfaces image.
    float4 surface;
    // Where the ray starts, off the surface, its way, and a lobe's ray's density.
    float3 start;
    float3 way;
    float density;
};

// Reads `pixel`'s `from`: false where nothing reflects.
bool reflected_from(RtReflectionData rt, uint2 pixel, out ReflectedFrom from) {
    from = {};
    if (any(pixel >= rt.size)) {
        return false;
    }
    float depth = max(textures[rt.depths.x].Load(int3(int2(pixel), 0)).r,
                      textures[rt.depths.y].Load(int3(int2(pixel), 0)).r);
    if (!(depth > 0.0)) {
        return false;
    }
    float z = min(rt.depth_mul / (rt.depth_add + depth), FARTHEST);
    float2 uv = (float2(pixel) + 0.5) / float2(rt.size);
    float3 center = float3((rt.view_mul * uv + rt.view_add) * z, z);
    from.world = mul(rt.world_from_ahead, float4(center, 1.0)).xyz;
    from.away = length(center);
    from.surface = storage[rt.surfaces][uint3(pixel, 0)];
    if (rt.lobes != 0u) {
        if (!(from.surface.z >= 1.0)) {
            return false;
        }
        from.normal = lobe_from_octahedral(from.surface.xy);
        float went;
        from.way = ray_unpacked(((uint2*)push.tree)[pixel.y * rt.size.x + pixel.x], went,
                                from.density);
        if (!(from.density > 0.0)) {
            return false;
        }
    } else {
        float normal_len2 = dot(from.surface.xyz, from.surface.xyz);
        if (!(normal_len2 > 1.0e-8 && normal_len2 < 1.0e8)) {
            return false;
        }
        from.view_normal = from.surface.xyz * rsqrt(normal_len2);
        from.normal = normalize(mul((float3x3)rt.world_from_ahead, from.view_normal));
        float4 eye = push.frame.eye;
        float3 to_eye = normalize(eye.xyz - from.world * eye.w);
        if (!(dot(to_eye, from.normal) > 0.0)) {
            return false;
        }
        from.way = reflect(-to_eye, from.normal);
    }
    float bias = max(1.0e-3, 2.0e-3 * from.away);
    from.start = offset_ray(from.world + from.normal * bias, from.normal);
    return true;
}

// All of a reflected ray that a walk holds, as `PathState` is of a path.
struct ReflectedRay {
    uint2 pixel;
    float3 origin;
    float3 direction;
    // The light found so far, and the share of what's farther that reaches the pixel.
    float3 light;
    float3 throughput;
    // How far its first hit is, past those that `goes_past` passed: below 0 before one.
    float first;
    // Whether it left the scene.
    bool escaped;
    // What's left of the random number that has it stop or go on (`goes_past`).
    float chance;
};

// A number from 0 to below 1 for `pixel` in a frame of noise `lobes` (`RtReflectionData::lobes`), by
// steps of `by`: a third, fourth and fifth of `noise_at`'s, whose two turn a ray over its lobe. Were a
// ray's picks its way's own numbers, each way would always find the same lamp.
//
// A pixel steps by 288 of `by` a frame, which must be far from a whole number. The golden ratio's is
// 0.006 off one, so a pixel would pick the same lamp frame after frame. `Frame::sky_noise` can't stand
// for `lobes`: while the view holds still it repeats after 8 to 32 frames, and rays' ways after 64.
float chance_at(uint2 pixel, uint lobes, float by) {
    uint frame = max(lobes, 1u) - 1u;
    return frac(float(hilbert_index(pixel.x % 64, pixel.y % 64) + 288 * (frame % 64)) * by);
}

// One of the lamps that light a point, picked as often as its light is of all of theirs before their
// shadows. So one shadow stands for all of them, and the mean over a lobe's rays holds each.
struct LampPick {
    uint lamp;
    // The picked lamp's light, as luminance, and all of theirs.
    float light;
    float sum;
    // What's left of the random number that picks, uniform still.
    float chance;
};

// What lamp `i` reflects from `lit`, as `reflected` has it with hard shadows; or where `picks`, none yet,
// as `pick` weighs it against the others.
float3 lamp_light(Light* lights, LampMaps lamps, Surface lit, uint i, uint shadowing, float3 shadow,
                  bool picks, inout LampPick pick) {
    float3 light = reflected<0>(lights, push.coat, lamps, lit, i, picks ? i : shadowing,
                                picks ? float3(1.0) : shadow, true, float3(0.0));
    if (!picks) {
        return light;
    }
    float own = luminance(light);
    if (own > 0.0) {
        pick.sum += own;
        float share = own / pick.sum;
        if (pick.chance < share) {
            pick.lamp = i;
            pick.light = own;
            pick.chance /= share;
        } else {
            pick.chance = (pick.chance - share) / (1.0 - share);
        }
    }
    return float3(0.0);
}

// Whether `ray`, one of many over a lobe, lights the one thing it stops at. Those of a lobe about a
// pixel wide light all they pass, as few rays average there.
bool lights_one(RtReflectionData rt, ReflectedFrom from) {
    return rt.lobes != 0u && lobe_surface(from.surface.z).x >= NARROW;
}

// Whether `ray` goes on past `hit`, if it `lights_one`: past a pane's culled back, and by chance past
// what blends or is glass. Its share of the light then grows by how rare its choice was, so the mean of a
// lobe's rays holds all that each could show. No ray waits for others of its SIMD group to light what
// they pass: in Bistro, whose windows are panes, that took a third of the time.
bool goes_past(Hit hit, inout ReflectedRay ray) {
    Frame frame = loadAligned<8>(push.frame);
    Traced* traced = &push.traced[hit.instance];
    Material* what = &frame.materials[traced->material];
    if ((what->flags & BLENDED) == 0u && !(what->transmission > 0.0)) {
        return false;
    }
    RtReflectionData rt = loadAligned<8>((RtReflectionData*)push.probes);
    ReflectedFrom from;
    reflected_from(rt, ray.pixel, from);
    if (!lights_one(rt, from)) {
        return false;
    }
    float spread_angle = abs(rt.view_mul.y) / float(max(rt.size.y, 1u));
    HitDiffs diffs;
    Found at = found_with_diffs(frame.materials, hit, ray.direction, from.start, from.away,
                                spread_angle, diffs);
    Material material = at.material;
    bool is_glass = material.transmission > 0.0;
    float3 past = float3(1.0);
    float share = 1.0;
    if (at.front || (traced->flags & TRACED_BOTH_FACES) != 0u) {
        float4 color = sampled_by(material, 0, at.uv, diffs.duv_1, diffs.duv_2)
            * material.base_color * at.color;
        float alpha = (material.flags & BLENDED) != 0u ? saturate(color.a) : 1.0;
        past = float3(1.0 - alpha);
        if (is_glass) {
            bool glossy = (material.flags & SPECULAR_GLOSSINESS) != 0u;
            float metallic = glossy
                ? 0.0
                : saturate(material.metallic
                           * sampled_by(material, 1, at.uv, diffs.duv_1, diffs.duv_2).b);
            float3 glass_reflected;
            float3 through;
            glass_faces(material, color.rgb, max(abs(dot(at.geometric, ray.direction)), 1.0e-4),
                        glass_reflected, through);
            past += alpha * saturate((1.0 - metallic) * material.transmission * through);
        }
        share = saturate(luminance(past));
    } else if (is_glass && (material.flags & SOLID) != 0u) {
        // Its exit takes its share in `reflect_step`.
        return false;
    }
    // Half stop at the clearest pane too. Were it only as many as the light it holds back, each would
    // stand for so much of the sky it mirrors that resolve.slang took it for a speck, and dimmed it.
    float goes = share > 0.999 ? 1.0 : min(share, 0.5);
    if (ray.chance < goes) {
        ray.chance /= goes;
        ray.throughput *= past / goes;
        ray.origin = offset_ray(at.world, at.front ? -at.geometric : at.geometric);
        return true;
    }
    ray.chance = (ray.chance - goes) / (1.0 - goes);
    ray.throughput /= 1.0 - goes;
    return false;
}

// Takes `ray` to what it finds next, and adds the light there. False once the ray
// ends. Where the shadows' maps don't reach, the light casting them is left in `shadow`, which the
// caller traces once all that shades the point is let go.
bool reflect_step<S : IScene>(S scene, inout ReflectedRay ray, inout ShadowRay shadow) {
    Hit hit;
    for (uint passed = 0u; passed <= RT_REFLECTION_PASSES; passed++) {
        hit = scene.nearest_face(loadAligned<8>(push.frame).materials, ray.origin, ray.direction);
        if (!hit.found) {
            ray.escaped = true;
            return false;
        }
        if (passed == RT_REFLECTION_PASSES || !goes_past(hit, ray)) {
            break;
        }
    }
    // Read once the walk is done, the frame whole, as `traced` says why.
    Frame frame = loadAligned<8>(push.frame);
    RtReflectionData rt = loadAligned<8>((RtReflectionData*)push.probes);
    ReflectedFrom from;
    reflected_from(rt, ray.pixel, from);
    float spread_angle = abs(rt.view_mul.y) / float(max(rt.size.y, 1u));
    HitDiffs diffs;
    Found at = found_with_diffs(frame.materials, hit, ray.direction, from.start, from.away,
                                spread_angle, diffs);
    float hit_dist = distance(from.start, at.world);
    Material material = at.material;
    float3 geometric = at.front ? at.geometric : -at.geometric;
    bool is_two_sided = (push.traced[hit.instance].flags & TRACED_BOTH_FACES) != 0u;
    bool is_blended = (material.flags & BLENDED) != 0u;
    bool is_glass = material.transmission > 0.0;

    // Single-sided blended and thin-glass backfaces are culled in rasterization; solid-glass
    // exit faces attenuate throughput by the exit face's transmission.
    if (!at.front && !is_two_sided) {
        if (is_blended) {
            ray.origin = offset_ray(at.world, -geometric);
            return true;
        }
        if (is_glass) {
            if ((material.flags & SOLID) != 0u) {
                float4 exit_color = sampled_by(material, 0, at.uv, diffs.duv_1, diffs.duv_2)
                    * material.base_color * at.color;
                float4 exit_surface = sampled_by(material, 1, at.uv, diffs.duv_1, diffs.duv_2);
                bool exit_glossy = (material.flags & SPECULAR_GLOSSINESS) != 0u;
                float exit_metallic =
                    exit_glossy ? 0.0 : saturate(material.metallic * exit_surface.b);
                float3 exit_reflected;
                float3 exit_through;
                float c = max(abs(dot(geometric, ray.direction)), 1.0e-4);
                glass_faces(material, exit_color.rgb, c, exit_reflected, exit_through);
                if (ray.first < 0.0) {
                    ray.first = hit_dist;
                }
                ray.throughput *=
                    saturate((1.0 - exit_metallic) * material.transmission * exit_through);
                if (max(ray.throughput.r, max(ray.throughput.g, ray.throughput.b)) < 0.01) {
                    return false;
                }
            }
            ray.origin = offset_ray(at.world, -geometric);
            return true;
        }
        // Opaque single-sided backface: treat as opaque black hit so interiors don't leak sky.
        if (ray.first < 0.0) {
            ray.first = hit_dist;
        }
        if (frame.fog.density > 0.0 || frame.aerial.luminance > 0.0) {
            float4 back_haze = aerial_between(frame.aerial, frame.exposure, from.world, at.world);
            Fog refl_fog_params = fog_from(frame.fog, frame.camera, from.world);
            float4 back_fog = fog_along_analytic(refl_fog_params, frame.irradiance,
                                                 frame.specular_levels, frame.sky_turn,
                                                 from.world, ray.direction,
                                                 length(at.world - from.world), false);
            ray.light += ray.throughput * fogged(back_fog, float4(back_haze.rgb, 1.0)).rgb;
        }
        ray.throughput = float3(0.0);
        return false;
    }

    float4 color = sampled_by(material, 0, at.uv, diffs.duv_1, diffs.duv_2)
        * material.base_color * at.color;
    float alpha = is_blended ? saturate(color.a) : 1.0;
    if (is_blended && alpha <= 1.0e-4) {
        ray.origin = offset_ray(at.world, -geometric);
        return true;
    }
    if (ray.first < 0.0) {
        ray.first = hit_dist;
    }

    float3 hit_radiance;
    float3 glass_pass = float3(0.0);
    bool unlit_scene = frame.light_count == 0u && frame.specular_levels == 0u
        && frame.probes.irradiance == 0u;
    if (unlit_scene || (material.flags & UNLIT) != 0u) {
        hit_radiance = finite(color.rgb);
    } else {
        float4 surface_map = sampled_by(material, 1, at.uv, diffs.duv_1, diffs.duv_2);
        float2 mapped = sampled_by(material, 2, at.uv, diffs.duv_1, diffs.duv_2).xy * 2.0 - 1.0;
        // A light's highlight on what a rough lobe's ray hits is a speck its rays rarely meet, a
        // hundred times what's round it. As wide as the lobe that blurs it, it holds the same
        // light, and most rays near it find some.
        float least_roughness = rt.lobes == 0u
            ? RT_MIN_HIT_ROUGHNESS
            : max(RT_MIN_HIT_ROUGHNESS, lobe_surface(from.surface.z).x);
        float raw_roughness = roughness_of(material, surface_map);
        float roughness = max(filtered_roughness(raw_roughness, diffs.dn_1, diffs.dn_2),
                              least_roughness);
        float metallic;
        Surface lit = surface_of(material, at.world, -ray.direction, geometric, at.normal,
                                 at.tangent, at.front, color.rgb, surface_map, roughness, mapped,
                                 push.coat, true, metallic);
        if (at.flat) {
            lit.vertex_normal = geometric;
        }
        if (material.translucency > 0.0) {
            let_through(lit, material, metallic,
                        translucency_at(material, at.uv, diffs.duv_1, diffs.duv_2));
        }
        if (is_glass) {
            float3 glass_reflected;
            float3 glass_through;
            glass_faces(material, color.rgb, lit.n_dot_v, glass_reflected, glass_through);
            lit.glass = (1.0 - metallic) * material.transmission * glass_reflected
                / ggx_albedo(lit.n_dot_v, roughness, push.coat);
            glass_pass = saturate((1.0 - metallic) * material.transmission * glass_through);
        }

        // Direct light by clustered lights, and off the view by the world-space light grid. The
        // shadow maps shadow the light that casts them, and where they don't reach, a ray does.
        float3 direct = float3(0.0);
        bool picks = lights_one(rt, from);
        if (frame.light_count > 0u) {
            uint found_cluster = cluster(push.frame, at.world);
            uint shadowing = frame.shadows.light;
            // The shadows' maps are placed for what the view shows, so a point behind the camera
            // can lie past them all, where `shadow_of` takes it as lit. The share the maps don't
            // know is left to a ray, which passes glass, as the maps do. So is what's past the
            // cascades: the map there is coarse, and holds only what the view reads.
            float3 to_light;
            float known;
            // Turns a penumbra's reads.
            float2 turn = noise_at(ray.pixel, max(frame.sky_noise, 1u) - 1u);
            float3 sun_shadow = shadow_of<REFLECTED_PENUMBRA_READS, CASCADES>(
                push.frame, frame.lights, lit, turn, to_light, known);
            float unknown = 1.0 - known;
            sun_shadow -= unknown;
            LampMaps lamps = lamp_maps(push.frame, frame.lamps);
            if (unknown > 0.0) {
                Origin start;
                start.x = at.world;
                start.geometric = geometric;
                start.normal = lit.vertex_normal;
                start.lifted = at.lifted;
                start.lifted_far = at.lifted_far;
                float3 light = reflected<0>(frame.lights, push.coat, lamps, lit, shadowing,
                                            shadowing, float3(unknown), true, float3(0.0));
                shadow.light = min(finite(max(light * frame.exposure, 0.0)), BRIGHTEST);
                shadow.from = shadow_start(start, to_light, comes_behind(lit, to_light));
                shadow.way = to_light;
                shadow.reach = FARTHEST;
            }
            LampPick pick = { 0u, 0.0, 0.0, chance_at(ray.pixel, rt.lobes, 0.44224957) };
            uint everywhere = frame.clusters.everywhere;
            for (uint i = 0u; i < everywhere; i++) {
                direct += reflected<0>(frame.lights, push.coat, lamps, lit, i, shadowing,
                                       sun_shadow, true, float3(0.0));
            }
            if (found_cluster == NO_CLUSTER) {
                uint woff = frame.clusters.world_offset;
                if (woff != 0u) {
                    // Single base pointer from `frame.lights`, as `Clusters` in mesh.slang
                    // says why (AMD driver).
                    uint* buf = (uint*)frame.lights;
                    float3 grid_origin = float3(asfloat(buf[woff]), asfloat(buf[woff + 1u]),
                                                asfloat(buf[woff + 2u]));
                    float inv_cell = asfloat(buf[woff + 3u]);
                    float3 rel = floor((at.world - grid_origin) * inv_cell);
                    bool rel_finite = is_finite_f32(rel.x) && is_finite_f32(rel.y)
                        && is_finite_f32(rel.z);
                    float3 clamped = clamp(rel_finite ? rel : float3(0.0), float3(0.0),
                                           float3(float(WORLD_GRID_X - 1u),
                                                  float(WORLD_GRID_Y - 1u),
                                                  float(WORLD_GRID_Z - 1u)));
                    uint3 wcell = uint3(clamped);
                    uint cell =
                        (wcell.z * WORLD_GRID_Y + wcell.y) * WORLD_GRID_X + wcell.x;
                    uint wbase = woff + WORLD_GRID_HEADER;
                    uint count = min(buf[wbase + cell], MOST_IN_CLUSTER);
                    uint list_base = wbase + WORLD_GRID_CELLS + cell * frame.clusters.words;
                    for (uint k = 0u; k < count; k++) {
                        direct += lamp_light(frame.lights, lamps, lit, buf[list_base + k],
                                             shadowing, sun_shadow, picks, pick);
                    }
                } else {
                    for (uint i = everywhere; i < MOST_LIGHTS && i < frame.light_count; i++) {
                        Light shining = frame.lights[i];
                        float3 between = shining.position - at.world;
                        float reach2 = dot(between, between) * shining.inverse_range
                            * shining.inverse_range;
                        if (shining.kind != 0u && reach2 >= 1.0) {
                            continue;
                        }
                        direct += lamp_light(frame.lights, lamps, lit, i, shadowing, sun_shadow,
                                             picks, pick);
                    }
                }
            } else {
                uint* at_bits = (uint*)frame.lights + frame.clusters.bits;
                uint count = min(at_bits[found_cluster], MOST_IN_CLUSTER);
                uint base = frame.clusters.across * frame.clusters.down * frame.clusters.slices
                    + found_cluster * frame.clusters.words;
                for (uint k = 0u; k < count; k++) {
                    direct += lamp_light(frame.lights, lamps, lit, at_bits[base + k], shadowing,
                                         sun_shadow, picks, pick);
                }
            }
            if (pick.sum > 0.0) {
                direct += reflected<0>(frame.lights, push.coat, lamps, lit, pick.lamp, shadowing,
                                       sun_shadow, true, float3(0.0))
                    * (pick.sum / pick.light);
            }
        }

        // Indirect diffuse and specular at hit: bounce probes (if active) + sky irradiance and
        // prefiltered specular cube so reflected metals stay lit.
        float3 hit_reflect = reflect(ray.direction, lit.normal);
        float4 diffuse_probed = float4(0.0, 0.0, 0.0, 1.0);
        float4 specular_probed = diffuse_probed;
        if (frame.probes.irradiance != 0u) {
            Ways ways;
            ways.world = at.world;
            ways.vertex_normal = lit.vertex_normal;
            ways.normal = lit.normal;
            ways.view = -ray.direction;
            // Apart, which takes a third of a millisecond of Bistro less than one look-up for both.
            if (picks) {
                bounce_by_one(push.frame, ways, hit_reflect, lit.roughness,
                              chance_at(ray.pixel, rt.lobes, 0.41421356), diffuse_probed,
                              specular_probed);
            } else {
                bounce_diffuse_along(push.frame, ways, hit_reflect, lit.roughness, diffuse_probed,
                                     specular_probed);
            }
        }
        SamplerState clamp_ = samplers[LINEAR_CLAMP];
        float3 sky_diff = float3(0.0);
        float3 sky_spec = float3(0.0);
        if (frame.specular_levels > 0u) {
            float3 sky_irr = cubes[frame.irradiance]
                .SampleLevel(clamp_, sky_way(frame.sky_turn, lit.normal), 0.0)
                .rgb;
            sky_irr = max(sky_irr - hidden_sky(push.frame, lit.normal, lit.vertex_normal), 0.0);
            sky_diff = sky_irr * diffuse_probed.a * frame.sky_luminance;

            float level = lit.roughness * float(frame.specular_levels - 1u);
            float3 prefiltered = cubes[frame.specular]
                .SampleLevel(clamp_, sky_way(frame.sky_turn, hit_reflect), level)
                .rgb;
            sky_spec = prefiltered * specular_probed.a * frame.sky_luminance;
        }
        float dielectric = (1.0 - metallic) * (1.0 - material.transmission);
        float3 hit_reflectance = specular_reflectance(push.frame, push.coat, lit, dielectric);
        float3 indirect = (diffuse_probed.rgb + sky_diff) * lit.diffuse_color * diffuse_kept(lit)
            + (specular_probed.rgb + sky_spec) * hit_reflectance;
        if (any(lit.translucent > 0.0)) {
            float3 unused;
            bool mature_only = (frame.probes.flags & PROBE_FLAG_MATURE_ONLY) != 0u;
            indirect += light_behind(push.frame, lit, 1.0, true, mature_only, unused);
        }

        float3 emission = emitted_by(material, color, at.uv, diffs.duv_1, diffs.duv_2,
                                     at.emissive) / frame.emission_exposure;
        hit_radiance =
            min(finite(max((direct + indirect + emission) * frame.exposure, 0.0)), BRIGHTEST);
    }

    if (frame.fog.density > 0.0 || frame.aerial.luminance > 0.0) {
        float4 hit_haze = aerial_between(frame.aerial, frame.exposure, from.world, at.world);
        hit_radiance = hit_radiance * hit_haze.a + hit_haze.rgb;
        Fog refl_fog_params = fog_from(frame.fog, frame.camera, from.world);
        float4 hit_fog = fog_along_analytic(refl_fog_params, frame.irradiance,
                                            frame.specular_levels, frame.sky_turn, from.world,
                                            ray.direction, length(at.world - from.world), false);
        hit_radiance = fogged(hit_fog, float4(hit_radiance, 1.0)).rgb;
        shadow.light *= hit_haze.a * hit_fog.a;
    }
    ray.light += ray.throughput * (alpha * hit_radiance);
    shadow.light *= ray.throughput * alpha;
    if ((!is_blended && !is_glass) || lights_one(rt, from)) {
        ray.throughput = float3(0.0);
        return false;
    }
    ray.throughput *= float3(1.0 - alpha) + alpha * glass_pass;
    if (max(ray.throughput.r, max(ray.throughput.g, ray.throughput.b)) < 0.01) {
        return false;
    }
    ray.origin = offset_ray(at.world, -geometric);
    return true;
}

// Fills `ray`'s pixel with what it found.
void reflect_end(ReflectedRay ray) {
    Frame frame = loadAligned<8>(push.frame);
    RtReflectionData rt = loadAligned<8>((RtReflectionData*)push.probes);
    ReflectedFrom from;
    reflected_from(rt, ray.pixel, from);
    uint3 to = uint3(ray.pixel, 0);
    uint2* rays = (uint2*)push.tree;
    uint at = ray.pixel.y * rt.size.x + ray.pixel.x;
    bool hit_any = ray.first >= 0.0;
    // What's left of the ray goes to the sky where it escaped. Where it ran out of passes, or was
    // too dim to follow, nothing says it found the sky, so the light it found stands in for the
    // rest.
    float left = saturate(luminance(ray.throughput));
    float covered = 1.0 - left;
    float sky_escape = ray.escaped ? left : 0.0;
    float filled = ray.escaped ? covered : 1.0;
    if (rt.lobes != 0u) {
        // A ray that escaped finds the sky, or nothing under none, so it's known whole. The sky's
        // texels span the way's share of its lobe, as shading.slang's `sky_tap` reads them.
        float known = filled;
        if (ray.escaped && (frame.radiance != 0u || frame.specular_levels == 0u)) {
            if (frame.radiance != 0u) {
                float size = float(frame.radiance_size);
                float texel = 4.0 * PI / (6.0 * size * size);
                float solid = 1.0 / (LOBE_RAYS_AVERAGED * from.density);
                float above = max(dot(ray.direction, from.normal), 1.0e-4);
                float level = min(0.5 * log2(solid / texel), log2(above / sqrt(texel)) - 1.0);
                ray.light += ray.throughput * frame.sky_luminance * frame.exposure
                    * cubes[frame.radiance]
                          .SampleLevel(samplers[LINEAR_CLAMP],
                                       sky_way(frame.sky_turn, ray.direction),
                                       clamp(level, 0.0, log2(size)))
                          .rgb;
            }
            known = 1.0;
        } else if (!ray.escaped) {
            ray.light /= max(covered, 1.0e-4);
        }
        float4 seen = storage[rt.reflected][to];
        float rest = saturate(1.0 - seen.a);
        if (known > 0.0) {
            float3 light = min(finite(ray.light), BRIGHTEST);
            storage[rt.reflected][to] = float4(min(seen.rgb + rest * light, BRIGHTEST),
                                               saturate(seen.a + rest * known));
        }
        // Where it's mostly what this ray found, how far that was.
        if (rest > 0.5) {
            rays[at] = ray_packed(ray.direction, hit_any ? ray.first : RAY_ESCAPED, from.density,
                                  ray_moves(rays[at]));
        }
        return;
    }
    if (!hit_any || !(covered > 1.0e-4)) {
        if (sky_escape > 1.0e-4) {
            storage[rt.surfaces][to] =
                float4(from.view_normal * (1.0 + sky_escape), from.surface.w);
        }
        return;
    }

    float per_unit = float(rt.size.y) / max(abs(rt.view_mul.y), 1.0e-4);
    float rt_spread = min(ray.first / max(from.away + ray.first, 1.0e-4), 1.0) * per_unit;
    float4 old_ref = storage[rt.reflected][to];
    float fill = saturate(1.0 - old_ref.a) * filled;
    float3 rt_color = reflection_compressed(min(finite(ray.light / covered), BRIGHTEST));
    storage[rt.reflected][to] =
        float4(min(finite(old_ref.rgb + fill * rt_color), BRIGHTEST), saturate(old_ref.a + fill));
    float spread_out = finite(float3(from.surface.w + fill * rt_spread, 0.0, 0.0)).x;
    storage[rt.surfaces][to] =
        float4(from.view_normal * (1.0 + sky_escape), min(spread_out, BRIGHTEST));
}

// Traces and shades one SSR-missed reflection pixel `idx` against `scene`, filling the remaining
// trust `(1 - old_ref.a)` in mip 0 of `reflected`, its light compressed as SSR's is
// (`reflection_compressed`), and `surfaces`. Encodes the fraction of the ray
// that escaped to the sky (`sky_escape` in `[0, 1]`) in `surfaces.xyz` length (`1 + sky_escape`),
// so `shading.slang` lifts GTAO and coarse probe specular occlusion on mirror pixels whose traced
// ray verified an unobstructed sky path while `sky_lobe` still shades the sky without
// double-counting.
[ForceInline]
void rt_reflect_pixel<S : IScene>(S scene, uint idx) {
    uint packed = ((uint*)push.sums)[idx];
    uint2 pixel = uint2(packed & 0xFFFFu, packed >> 16u);
    RtReflectionData rt = loadAligned<8>((RtReflectionData*)push.probes);
    ReflectedFrom from;
    if (!reflected_from(rt, pixel, from)) {
        return;
    }
    ReflectedRay ray;
    ray.pixel = pixel;
    ray.origin = from.start;
    ray.direction = from.way;
    ray.light = float3(0.0);
    ray.throughput = float3(1.0);
    ray.first = -1.0;
    ray.escaped = false;
    ray.chance = chance_at(pixel, rt.lobes, 0.73205081);
    for (uint pass = 0u; pass <= RT_REFLECTION_PASSES; pass++) {
        ShadowRay shadow = no_shadow_ray();
        bool goes_on = reflect_step(scene, ray, shadow);
        if (any(shadow.light > 0.0)) {
            ray.light += shadow.light
                * scene.probe_visibility(loadAligned<8>(push.frame).materials, shadow.from,
                                         shadow.way, shadow.reach);
        }
        if (!goes_on) {
            break;
        }
    }
    reflect_end(ray);
}

[shader("compute")]
[numthreads(RT_REFLECTION_GROUP, 1, 1)]
void rt_reflections_main(uint3 group: SV_GroupID, uint3 local: SV_GroupThreadID) {
    uint idx = (group.y * RT_REFLECTION_MAX_GROUPS_X + group.x) * RT_REFLECTION_GROUP + local.x;
    uint count = push.sky[3];
    if (idx >= count) {
        return;
    }
#if defined(PROBES_USE_WALKED)
    Rewalked scene;
#else
    Queried scene;
    scene.address = push.trace->scene;
#endif
    rt_reflect_pixel(scene, idx);
}

// Emitter `emitter`'s corners, `transform` taking them to the world, and their places there, a row
// each.
float3x3 placed_corners(uint2 emitter, out Corners corners, out float4x4 transform) {
    corners = corners_of(emitter.x, emitter.y);
    transform = world_from_traced(corners.header, emitter.x);
    return float3x3(mul(transform, float4(corners.a.position, 1.0)).xyz,
                    mul(transform, float4(corners.b.position, 1.0)).xyz,
                    mul(transform, float4(corners.c.position, 1.0)).xyz);
}

// The power of an emitter of `corners`, at `a`, `b` and `c` in the world, as a guide to picking it:
// its area times the luminance it gives off, unexposed, at its UV's center, times its alpha where
// it blends. Its maps are read at the level whose texels cover it.
float power_of(Material* materials, Corners corners, float3 a, float3 b, float3 c) {
    float area = 0.5 * length(cross(b - a, c - a));
    Material material = materials[corners.material];
    float2 uv = (corners.a.uv + corners.b.uv + corners.c.uv) / 3.0;
    float2 across = corners.b.uv - corners.a.uv;
    float2 down = corners.c.uv - corners.a.uv;
    float4 vertices = (corners.a.color + corners.b.color + corners.c.color) / 3.0;
    float4 color = sampled_by(material, 0, uv, across, down) * material.base_color * vertices
                   * corners.tint;
    float3 emission = sampled_by(material, 4, uv, across, down).rgb * material.emissive
                      + corners.emissive;
    float3 given = (material.flags & UNLIT) != 0 ? color.rgb : emission;
    float covered = (material.flags & BLENDED) != 0 ? saturate(color.a) : 1.0;
    return area * luminance(given) * covered;
}

// Emitter `emitter`'s leaf: its triangle's box, its power, and its normal on the face rays find.
EmitterNode leaf_of(Material* materials, uint2 emitter) {
    Corners corners;
    float4x4 transform;
    float3x3 at = placed_corners(emitter, corners, transform);
    float3 crossed = cross(at[1] - at[0], at[2] - at[0]);
    EmitterNode leaf;
    leaf.lo = min(at[0], min(at[1], at[2]));
    leaf.hi = max(at[0], max(at[1], at[2]));
    leaf.power = power_of(materials, corners, at[0], at[1], at[2]);
    bool both = (push.traced[emitter.x].flags & TRACED_BOTH_FACES) != 0;
    leaf.packed = both ? TWO_SIDED : 0;
    // As `emitter_proposal` takes it; any way for a triangle of no area, whose power is 0.
    float side = determinant((float3x3)transform) < 0.0 ? -1.0 : 1.0;
    leaf.axis = dot(crossed, crossed) > 0.0 ? normalize(crossed) * side : float3(0.0, 0.0, 1.0);
    leaf.spread = 1.0;
    return leaf;
}

// Multi-workgroup light-tree build passes (emitter_tree.slang). Every entry point uses <= 9 KiB of
// groupshared memory, 32-bit operations only (no Int64, no subgroups), and zero cross-workgroup
// polling:
// - Full build: `centroids` -> `morton` -> (`radix_scan`, `radix_scatter(0)`) ->
//   for shift in {8, 16, 24}: (`radix_hist(shift)`, `radix_scan`, `radix_scatter(shift)`) ->
//   `topology` -> `partition` -> `leaves` -> `subtrees` -> `trunk`.
// - Refit (fixed emitter set/order): `leaves` -> `subtrees` -> `trunk`.

// Pass 1: per-emitter centroids into `nodes[count - 1 + i].lo` and per-WG partial boxes into
// `nodes[g].{lo, hi}` (for `count == 1`, `nodes[0].lo` is both the centroid and WG 0's `lo`).
// Dispatch: `[sort_groups(count), 1, 1]`. Groupshared: 8.0 KiB (16-byte padded float3 arrays).
groupshared float3 cent_lows[BUILDING];
groupshared float3 cent_highs[BUILDING];

[shader("compute")]
[numthreads(BUILDING, 1, 1)]
void emitters_centroids_main(uint3 group: SV_GroupID, uint3 thread: SV_GroupThreadID) {
    uint count = push.emitter_count;
    uint groups = sort_groups(count);
    uint g = group.x;
    if (g >= groups) {
        return;
    }
    uint t = thread.x;
    TreeParts tree = parts_of(push.tree, count);
    uint2 slice = sort_slice(count, g, groups);
    float3 lo = float3(FARTHEST);
    float3 hi = float3(-FARTHEST);
    for (uint i = slice.x + t; i < slice.y; i += BUILDING) {
        Corners corners;
        float4x4 transform;
        float3x3 at = placed_corners(push.emitters[i], corners, transform);
        float3 centroid = (at[0] + at[1] + at[2]) / 3.0;
        tree.nodes[count - 1u + i].lo = centroid;
        lo = min(lo, centroid);
        hi = max(hi, centroid);
    }
    cent_lows[t] = lo;
    cent_highs[t] = hi;
    for (uint half = BUILDING / 2u; half > 0u; half /= 2u) {
        GroupMemoryBarrierWithGroupSync();
        if (t < half) {
            cent_lows[t] = min(cent_lows[t], cent_lows[t + half]);
            cent_highs[t] = max(cent_highs[t], cent_highs[t + half]);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (t == 0u) {
        tree.nodes[g].lo = cent_lows[0];
        tree.nodes[g].hi = cent_highs[0];
    }
}

// Pass 2: reduces the `groups` partial boxes to the global centroid box, writes `(i, morton)` keys
// to `keys[0..count-1]`, and writes the pass-0 (`shift = 0`) group histogram to `scratch`.
// Dispatch: `[sort_groups(count), 1, 1]`. Groupshared: 9.0 KiB.
groupshared uint morton_hist[BUILDING];

[shader("compute")]
[numthreads(BUILDING, 1, 1)]
void emitters_morton_main(uint3 group: SV_GroupID, uint3 thread: SV_GroupThreadID) {
    uint count = push.emitter_count;
    uint groups = sort_groups(count);
    uint g = group.x;
    if (g >= groups) {
        return;
    }
    uint t = thread.x;
    TreeParts tree = parts_of(push.tree, count);
    float3 lo = float3(FARTHEST);
    float3 hi = float3(-FARTHEST);
    if (t < groups) {
        lo = tree.nodes[t].lo;
        hi = tree.nodes[t].hi;
    }
    cent_lows[t] = lo;
    cent_highs[t] = hi;
    morton_hist[t] = 0u;
    for (uint half = BUILDING / 2u; half > 0u; half /= 2u) {
        GroupMemoryBarrierWithGroupSync();
        if (t < half) {
            cent_lows[t] = min(cent_lows[t], cent_lows[t + half]);
            cent_highs[t] = max(cent_highs[t], cent_highs[t + half]);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    float3 box_lo = cent_lows[0];
    float3 box_hi = cent_highs[0];
    uint2 slice = sort_slice(count, g, groups);
    for (uint i = slice.x + t; i < slice.y; i += BUILDING) {
        float3 centroid = tree.nodes[count - 1u + i].lo;
        uint code = morton(centroid, box_lo, box_hi);
        tree.keys[i] = uint2(i, code);
        InterlockedAdd(morton_hist[code & 0xFFu], 1u);
    }
    GroupMemoryBarrierWithGroupSync();
    tree.scratch[g * BUILDING + t] = morton_hist[t];
}

// Pass 3: per-group 8-bit digit histogram for `pass_param = shift` in `{8, 16, 24}` (reads `count`
// for `shift in {8, 24}`, `0` for `shift == 16`).
// Dispatch: `[sort_groups(count), 1, 1]`. Groupshared: 1.0 KiB.
groupshared uint radix_hist[BUILDING];

[shader("compute")]
[numthreads(BUILDING, 1, 1)]
void emitters_radix_hist_main(uint3 group: SV_GroupID, uint3 thread: SV_GroupThreadID) {
    uint count = push.emitter_count;
    uint groups = sort_groups(count);
    uint g = group.x;
    if (g >= groups) {
        return;
    }
    uint t = thread.x;
    radix_hist[t] = 0u;
    GroupMemoryBarrierWithGroupSync();
    TreeParts tree = parts_of(push.tree, count);
    uint shift = push.pass_param;
    uint src_off = (shift & 8u) != 0u ? count : 0u;
    uint2 slice = sort_slice(count, g, groups);
    for (uint i = slice.x + t; i < slice.y; i += BUILDING) {
        uint digit = (tree.keys[src_off + i].y >> shift) & 0xFFu;
        InterlockedAdd(radix_hist[digit], 1u);
    }
    GroupMemoryBarrierWithGroupSync();
    tree.scratch[g * BUILDING + t] = radix_hist[t];
}

// Pass 4: exclusive prefix scan over the per-group histograms in `scratch`, turning
// `scratch[g * 256 + bucket]` into the global output base for workgroup `g`'s items of `bucket`.
// Dispatch: `[1, 1, 1]`. Groupshared: 1.0 KiB.
groupshared uint scan_totals[BUILDING];

[shader("compute")]
[numthreads(BUILDING, 1, 1)]
void emitters_radix_scan_main(uint3 thread: SV_GroupThreadID) {
    uint count = push.emitter_count;
    uint groups = sort_groups(count);
    uint t = thread.x;
    TreeParts tree = parts_of(push.tree, count);
    uint sum = 0u;
    for (uint g = 0u; g < groups; g++) {
        uint idx = g * BUILDING + t;
        uint c = tree.scratch[idx];
        rewrite(tree.scratch + idx, sum);
        sum += c;
    }
    scan_totals[t] = sum;
    for (uint apart = 1u; apart < BUILDING; apart *= 2u) {
        GroupMemoryBarrierWithGroupSync();
        uint before = 0u;
        if (t >= apart) {
            before = scan_totals[t - apart];
        }
        GroupMemoryBarrierWithGroupSync();
        scan_totals[t] += before;
    }
    GroupMemoryBarrierWithGroupSync();
    uint bucket_base = 0u;
    if (t > 0u) {
        bucket_base = scan_totals[t - 1u];
    }
    for (uint g = 0u; g < groups; g++) {
        uint* base = tree.scratch + g * BUILDING + t;
        rewrite(base, reread(base) + bucket_base);
    }
}

// Pass 5: stable 4x2-bit in-WG radix sort + coalesced scatter for `pass_param = shift` in
// `{0, 8, 16, 24}`. Ping-pong: `shift in {0, 16}` reads `0` -> writes `count`; `shift in {8, 24}`
// reads `count` -> writes `0`, so sorted keys land in `keys[0..count-1]` after pass 3.
// Dispatch: `[sort_groups(count), 1, 1]`. Groupshared: 6.0 KiB.
groupshared uint scatter_global[BUILDING];
groupshared uint2 scatter_keys[BUILDING];
groupshared uint2 scatter_scan[BUILDING];
groupshared uint scatter_first[BUILDING];

[shader("compute")]
[numthreads(BUILDING, 1, 1)]
void emitters_radix_scatter_main(uint3 group: SV_GroupID, uint3 thread: SV_GroupThreadID) {
    uint count = push.emitter_count;
    uint groups = sort_groups(count);
    uint g = group.x;
    if (g >= groups) {
        return;
    }
    uint t = thread.x;
    TreeParts tree = parts_of(push.tree, count);
    uint shift = push.pass_param;
    uint src_off = (shift & 8u) != 0u ? count : 0u;
    uint dst_off = (shift & 8u) != 0u ? 0u : count;
    scatter_global[t] = tree.scratch[g * BUILDING + t];
    GroupMemoryBarrierWithGroupSync();
    uint2 slice = sort_slice(count, g, groups);
    for (uint base = slice.x; base < slice.y; base += BUILDING) {
        uint chunk_len = min(BUILDING, slice.y - base);
        bool active = t < chunk_len;
        uint2 key = active ? tree.keys[src_off + base + t] : uint2(0u, 0u);
        // 4 stable 2-bit radix passes keep active keys in `0..chunk_len-1`.
        for (uint sub = 0u; sub < 8u; sub += 2u) {
            uint d2 = (key.y >> (shift + sub)) & 3u;
            uint2 vote = uint2(0u, 0u);
            if (active) {
                vote = d2 < 2u
                    ? uint2(d2 == 0u ? 1u : (1u << 16u), 0u)
                    : uint2(0u, d2 == 2u ? 1u : (1u << 16u));
            }
            scatter_scan[t] = vote;
            for (uint apart = 1u; apart < BUILDING; apart *= 2u) {
                GroupMemoryBarrierWithGroupSync();
                uint2 prev = uint2(0u, 0u);
                if (t >= apart) {
                    prev = scatter_scan[t - apart];
                }
                GroupMemoryBarrierWithGroupSync();
                scatter_scan[t] += prev;
            }
            GroupMemoryBarrierWithGroupSync();
            uint2 total = scatter_scan[BUILDING - 1u];
            uint tot0 = total.x & 0xFFFFu;
            uint tot1 = total.x >> 16u;
            uint tot2 = total.y & 0xFFFFu;
            uint2 before = uint2(0u, 0u);
            if (t > 0u) {
                before = scatter_scan[t - 1u];
            }
            if (active) {
                uint pos;
                if (d2 == 0u) {
                    pos = before.x & 0xFFFFu;
                } else if (d2 == 1u) {
                    pos = tot0 + (before.x >> 16u);
                } else if (d2 == 2u) {
                    pos = tot0 + tot1 + (before.y & 0xFFFFu);
                } else {
                    pos = tot0 + tot1 + tot2 + (before.y >> 16u);
                }
                scatter_keys[pos] = key;
            }
            GroupMemoryBarrierWithGroupSync();
            if (active) {
                key = scatter_keys[t];
            }
            GroupMemoryBarrierWithGroupSync();
        }
        uint digit = (key.y >> shift) & 0xFFu;
        bool is_first = false;
        bool is_last = false;
        if (active) {
            if (t == 0u) {
                is_first = true;
            } else {
                is_first = ((scatter_keys[t - 1u].y >> shift) & 0xFFu) != digit;
            }
            if (t + 1u == chunk_len) {
                is_last = true;
            } else {
                is_last = ((scatter_keys[t + 1u].y >> shift) & 0xFFu) != digit;
            }
            if (is_first) {
                scatter_first[digit] = t;
            }
        }
        GroupMemoryBarrierWithGroupSync();
        if (active) {
            uint local_rank = t - scatter_first[digit];
            tree.keys[dst_off + scatter_global[digit] + local_rank] = key;
        }
        GroupMemoryBarrierWithGroupSync();
        if (active && is_last) {
            scatter_global[digit] += (t - scatter_first[digit] + 1u);
        }
        GroupMemoryBarrierWithGroupSync();
    }
}

// Pass 6: builds Karras tree topology (`packed`, `parents`, `sub_lo`, `sub_size`), writes each
// emitter's sorted position into `positions`, and clears `header[0..3]`. Handles `count == 1`.
// Dispatch: `[min(ceil(count / 256), MOST_GROUPS), 1, 1]` with `pass_param = groups`.
// Groupshared: 0 B.
[shader("compute")]
[numthreads(BUILDING, 1, 1)]
void emitters_topology_main(uint3 id: SV_DispatchThreadID) {
    uint count = push.emitter_count;
    TreeParts tree = parts_of(push.tree, count);
    uint stride = max(push.pass_param, 1u) * BUILDING;
    for (uint i = id.x; i < count; i += stride) {
        if (i == 0u) {
            tree.header[0] = 0u;
            tree.header[1] = 0u;
            tree.header[2] = 0u;
            tree.header[3] = 0u;
            tree.parents[0] = 0u;
        }
        tree.positions[tree.keys[i].x] = i;
        if (i + 1u < count) {
            uint2 split = split_of(tree.keys, count, int(i));
            uint lo = min(i, split.y);
            uint hi = max(i, split.y);
            uint packed = split.x;
            if (split.x == lo) {
                packed |= LEFT_LEAF;
            } else {
                tree.parents[split.x] = i;
            }
            if (split.x + 1u == hi) {
                packed |= RIGHT_LEAF;
            } else {
                tree.parents[split.x + 1u] = i;
            }
            tree.nodes[i].packed = packed;
            tree.sub_lo[i] = i == lo ? lo : lo + 1u;
            tree.sub_size[i] = hi - lo;
        }
    }
}

// Pass 7: partitions inner nodes into trunk (`sub_size > SUBTREE_CAP`, stored down from
// `list[count - 1]`, counted in `header[1]`) and frontier roots (`sub_size <= SUBTREE_CAP` whose
// parent is trunk or root 0, stored up from `list[0]`, counted in `header[0]`).
// Dispatch: `[min(ceil(count / 256), MOST_GROUPS), 1, 1]` with `pass_param = groups`.
// Groupshared: 16 B.
groupshared uint part_front_count;
groupshared uint part_trunk_count;
groupshared uint part_front_base;
groupshared uint part_trunk_base;

[shader("compute")]
[numthreads(BUILDING, 1, 1)]
void emitters_partition_main(uint3 group: SV_GroupID, uint3 thread: SV_GroupThreadID) {
    uint count = push.emitter_count;
    uint t = thread.x;
    TreeParts tree = parts_of(push.tree, count);
    uint stride = max(push.pass_param, 1u) * BUILDING;
    for (uint base = group.x * BUILDING; base < count; base += stride) {
        if (t == 0u) {
            part_front_count = 0u;
            part_trunk_count = 0u;
        }
        GroupMemoryBarrierWithGroupSync();
        uint k = base + t;
        bool is_front = false;
        bool is_trunk = false;
        uint local_slot = 0u;
        if (k + 1u < count) {
            uint sz = tree.sub_size[k];
            if (sz > SUBTREE_CAP) {
                is_trunk = true;
                InterlockedAdd(part_trunk_count, 1u, local_slot);
            } else {
                bool root_or_trunk_parent = (k == 0u);
                if (!root_or_trunk_parent) {
                    root_or_trunk_parent = tree.sub_size[tree.parents[k]] > SUBTREE_CAP;
                }
                if (root_or_trunk_parent) {
                    is_front = true;
                    InterlockedAdd(part_front_count, 1u, local_slot);
                }
            }
        }
        GroupMemoryBarrierWithGroupSync();
        if (t == 0u) {
            if (part_front_count > 0u) {
                InterlockedAdd(tree.header[0], part_front_count, part_front_base);
            }
            if (part_trunk_count > 0u) {
                InterlockedAdd(tree.header[1], part_trunk_count, part_trunk_base);
            }
        }
        GroupMemoryBarrierWithGroupSync();
        if (is_front) {
            tree.list[part_front_base + local_slot] = k;
        } else if (is_trunk) {
            tree.list[count - 1u - (part_trunk_base + local_slot)] = k;
        }
        GroupMemoryBarrierWithGroupSync();
    }
}

// Pass 8: computes every leaf node `nodes[count - 1 + s]` from the sorted emitter order.
// Dispatch: `[min(ceil(count / 256), MOST_GROUPS), 1, 1]` with `pass_param = groups`.
// Groupshared: 0 B.
[shader("compute")]
[numthreads(BUILDING, 1, 1)]
void emitters_leaves_main(uint3 id: SV_DispatchThreadID) {
    uint count = push.emitter_count;
    // Loaded whole, as model.slang's `shadow_main` says why.
    Frame frame = loadAligned<8>(push.frame);
    TreeParts tree = parts_of(push.tree, count);
    uint stride = max(push.pass_param, 1u) * BUILDING;
    for (uint s = id.x; s < count; s += stride) {
        tree.nodes[count - 1u + s] = leaf_of(frame.materials, push.emitters[tree.keys[s].x]);
    }
}

// Pass 9: WG-strided bottom-up intra-WG wavefront reduction over every frontier subtree
// `[sub_lo[r], sub_lo[r] + sub_size[r] - 1]` (`sub_size[r] <= SUBTREE_CAP`).
// Dispatch: `[G, 1, 1]` with `pass_param = G` (0 falls back to `sort_groups(count)`).
// Groupshared: 6.0 KiB.
groupshared uint sub_ready[SUBTREE_CAP];
groupshared uint sub_q_a[SUBTREE_CAP];
groupshared uint sub_q_b[SUBTREE_CAP];
groupshared uint sub_next_len;

[shader("compute")]
[numthreads(BUILDING, 1, 1)]
void emitters_subtrees_main(uint3 group: SV_GroupID, uint3 thread: SV_GroupThreadID) {
    uint count = push.emitter_count;
    TreeParts tree = parts_of(push.tree, count);
    uint front_count = tree.header[0];
    uint stride = push.pass_param > 0u ? push.pass_param : sort_groups(count);
    uint t = thread.x;
    for (uint fi = group.x; fi < front_count; fi += stride) {
        uint r = tree.list[fi];
        uint base = tree.sub_lo[r];
        uint size = tree.sub_size[r];
        GroupMemoryBarrierWithGroupSync();
        if (t == 0u) {
            sub_next_len = 0u;
        }
        GroupMemoryBarrierWithGroupSync();
        for (uint local = t; local < size; local += BUILDING) {
            uint k = base + local;
            uint packed = tree.nodes[k].packed;
            uint pending = 0u;
            if ((packed & LEFT_LEAF) == 0u) {
                pending++;
            }
            if ((packed & RIGHT_LEAF) == 0u) {
                pending++;
            }
            sub_ready[local] = pending;
            if (pending == 0u) {
                uint slot;
                InterlockedAdd(sub_next_len, 1u, slot);
                sub_q_a[slot] = local;
            }
        }
        GroupMemoryBarrierWithGroupSync();
        uint q_len = sub_next_len;
        bool ping = false;
        while (q_len > 0u) {
            GroupMemoryBarrierWithGroupSync();
            if (t == 0u) {
                sub_next_len = 0u;
            }
            GroupMemoryBarrierWithGroupSync();
            for (uint i = t; i < q_len; i += BUILDING) {
                uint local = ping ? sub_q_b[i] : sub_q_a[i];
                uint k = base + local;
                EmitterNode node = reread_node(tree.nodes + k);
                uint2 children = children_of(node, count);
                EmitterNode bounds = joined(reread_node(tree.nodes + children.x),
                                            reread_node(tree.nodes + children.y));
                bounds.packed |= node.packed & ~TWO_SIDED;
                rewrite_node(tree.nodes + k, bounds);
                if (k != r) {
                    uint p_local = tree.parents[k] - base;
                    uint prev;
                    InterlockedAdd(sub_ready[p_local], 0xFFFFFFFFu, prev);
                    if (prev == 1u) {
                        uint slot;
                        InterlockedAdd(sub_next_len, 1u, slot);
                        if (ping) {
                            sub_q_a[slot] = p_local;
                        } else {
                            sub_q_b[slot] = p_local;
                        }
                    }
                }
            }
            AllMemoryBarrierWithGroupSync();
            q_len = sub_next_len;
            ping = !ping;
        }
    }
}

// Pass 10: single-WG bottom-up wavefront reduction over trunk nodes (`sub_size > SUBTREE_CAP`),
// using `ready` and `keys[count..2*count-1]` aliased as `queue_a`/`queue_b`. Initializes `ready`
// itself so refits need only `leaves` -> `subtrees` -> `trunk`.
// Dispatch: `[1, 1, 1]`. Groupshared: 4 B.
groupshared uint trunk_next_len;

[shader("compute")]
[numthreads(BUILDING, 1, 1)]
void emitters_trunk_main(uint3 thread: SV_GroupThreadID) {
    uint count = push.emitter_count;
    TreeParts tree = parts_of(push.tree, count);
    uint trunk_count = tree.header[1];
    if (trunk_count == 0u) {
        return;
    }
    uint* queue_a = (uint*)(tree.keys + count);
    uint* queue_b = queue_a + count;
    uint t = thread.x;
    if (t == 0u) {
        trunk_next_len = 0u;
    }
    GroupMemoryBarrierWithGroupSync();
    for (uint i = t; i < trunk_count; i += BUILDING) {
        uint k = tree.list[count - 1u - i];
        uint packed = tree.nodes[k].packed;
        uint split = packed & SPLIT;
        uint pending = 0u;
        if ((packed & LEFT_LEAF) == 0u && tree.sub_size[split] > SUBTREE_CAP) {
            pending++;
        }
        if ((packed & RIGHT_LEAF) == 0u && tree.sub_size[split + 1u] > SUBTREE_CAP) {
            pending++;
        }
        rewrite(tree.ready + k, pending);
        if (pending == 0u) {
            uint slot;
            InterlockedAdd(trunk_next_len, 1u, slot);
            rewrite(queue_a + slot, k);
        }
    }
    AllMemoryBarrierWithGroupSync();
    uint q_len = trunk_next_len;
    bool ping = false;
    while (q_len > 0u) {
        GroupMemoryBarrierWithGroupSync();
        if (t == 0u) {
            trunk_next_len = 0u;
        }
        GroupMemoryBarrierWithGroupSync();
        for (uint i = t; i < q_len; i += BUILDING) {
            uint k = reread((ping ? queue_b : queue_a) + i);
            EmitterNode node = reread_node(tree.nodes + k);
            uint2 children = children_of(node, count);
            EmitterNode bounds = joined(reread_node(tree.nodes + children.x),
                                        reread_node(tree.nodes + children.y));
            bounds.packed |= node.packed & ~TWO_SIDED;
            rewrite_node(tree.nodes + k, bounds);
            if (k != 0u) {
                uint p = tree.parents[k];
                uint prev;
                InterlockedAdd(tree.ready[p], 0xFFFFFFFFu, prev);
                if (prev == 1u) {
                    uint slot;
                    InterlockedAdd(trunk_next_len, 1u, slot);
                    rewrite((ping ? queue_a : queue_b) + slot, p);
                }
            }
        }
        AllMemoryBarrierWithGroupSync();
        q_len = trunk_next_len;
        ping = !ping;
    }
}

// The weight of cell `cell` of the sky's grid `grid` (`sky_grid`): its light's luminance times its
// solid angle. Its light is the mean over it of the image's, or of the cube's at its quarters.
// - Of an image's own texels, by reads at their quarters. Bilinear filtering spreads a texel's
//   light linearly over each half texel round it, so the midpoint rule on each half is exact.
// - Of texels halved, the mean of each 2 by 2 by a read where they meet.
// Weights need only roughly follow the light, which MIS leaves unbiased.
float sky_weight(Frame frame, uint2 cell, uint3 grid) {
    float2 size = float2(grid.xy);
    float3 light = float3(0.0);
    if (frame.sky != 0) {
        Texture2D image = textures[texture_slot(frame.sky)];
        uint width, height;
        image.GetDimensions(width, height);
        // Kept off the top and bottom rows' far halves, as `equirect` reads them.
        float edge = 0.5 / float(height);
        SamplerState repeat = samplers[LINEAR_REPEAT];
        uint side = grid.z == 0 ? 2 : 1u << (grid.z - 1);
        for (uint i = 0; i < side * side; i++) {
            float2 at = (float2(cell) + (float2(i % side, i / side) + 0.5) / float(side)) / size;
            at.y = clamp(at.y, edge, 1.0 - edge);
            // Kept finite, as `sky_light` keeps the light.
            light += finite(image.SampleLevel(repeat, at, 0.0).rgb);
        }
        light /= float(side * side);
    } else {
        TextureCube cube = cubes[frame.specular];
        SamplerState clamp_ = samplers[LINEAR_CLAMP];
        for (uint quarter = 0; quarter < 4; quarter++) {
            float2 at = (float2(cell) + float2(quarter & 1, quarter >> 1) * 0.5 + 0.25) / size;
            float sine;
            light += cube.SampleLevel(clamp_, equirect_way(at, sine), 0.0).rgb;
        }
        light /= 4.0;
    }
    // 2π over the cells across, by the fall of the cosine from straight up across its row.
    float top = cos(PI * float(cell.y) / size.y);
    float bottom = cos(PI * float(cell.y + 1) / size.y);
    return max(luminance(light), 0.0) * (2.0 * PI / size.x) * (top - bottom);
}

// Writes the weight of each cell of the sky's grid (`sky_weight`), a thread a cell, for `sky_main`
// to make the sums of: where the sum after the cell goes, as a float's bits.
[shader("compute")]
[numthreads(8, 8, 1)]
void sky_weights_main(uint3 id: SV_DispatchThreadID) {
    // Loaded whole, as model.slang's `shadow_main` says why.
    Frame frame = loadAligned<8>(push.frame);
    uint3 grid = sky_grid(frame);
    if (id.x >= grid.x || id.y >= grid.y) {
        return;
    }
    push.sky[3 + id.y * grid.x + id.x] = asuint(sky_weight(frame, id.xy, grid));
}

groupshared float run_weights[BUILDING];
groupshared uint run_counts[BUILDING];

// Makes the sky's distribution (`TracePush::sky`) from the weights `sky_weights_main` wrote, in one
// workgroup, as the sky changes (src/trace.rs): its grid's cells across and down, then the counts
// of its cells before each. Each weight becomes a count of 2^32ths, scaled so that their total is
// 99% of 2^32: the floats' total is good to about a part in 10^4, and rounding adds at most half a
// count a cell. A word past the total draws none. Each thread takes a run of cells, and a scan
// adds the runs before it. No atomics, so the sums are the same from run to run. A grid of no
// light, or a frame without a sky, draws none: its size is 0.
[shader("compute")]
[numthreads(BUILDING, 1, 1)]
void sky_main(uint3 thread: SV_GroupThreadID) {
    // Loaded whole, as model.slang's `shadow_main` says why.
    Frame frame = loadAligned<8>(push.frame);
    uint3 grid = sky_grid(frame);
    uint count = grid.x * grid.y;
    uint t = thread.x;
    uint run = (count + BUILDING - 1) / BUILDING;
    uint first = min(t * run, count);
    uint last = min(first + run, count);
    float weight = 0.0;
    for (uint i = first; i < last; i++) {
        weight += asfloat(push.sky[3 + i]);
    }
    // The runs' weights summed by halving, then read by every thread alike.
    run_weights[t] = weight;
    for (uint apart = BUILDING / 2; apart > 0; apart /= 2) {
        GroupMemoryBarrierWithGroupSync();
        if (t < apart) {
            run_weights[t] += run_weights[t + apart];
        }
    }
    GroupMemoryBarrierWithGroupSync();
    float total = run_weights[0];
    bool draws = total > 0.0 && !isinf(total);
    float scale = draws ? 0.99 * WORDS / total : 0.0;
    uint counts = 0;
    for (uint i = first; i < last; i++) {
        uint share = uint(asfloat(push.sky[3 + i]) * scale + 0.5);
        rewrite(push.sky + 3 + i, share);
        counts += share;
    }
    // The runs' counts scanned by Hillis and Steele's doubling: each the counts of its run and
    // those before it.
    run_counts[t] = counts;
    for (uint apart = 1; apart < BUILDING; apart *= 2) {
        GroupMemoryBarrierWithGroupSync();
        uint before = t >= apart ? run_counts[t - apart] : 0;
        GroupMemoryBarrierWithGroupSync();
        run_counts[t] += before;
    }
    GroupMemoryBarrierWithGroupSync();
    // Each thread turns the counts it wrote alone into sums.
    uint sum = t > 0 ? run_counts[t - 1] : 0;
    for (uint i = first; i < last; i++) {
        sum += reread(push.sky + 3 + i);
        rewrite(push.sky + 3 + i, sum);
    }
    if (t == 0) {
        push.sky[0] = draws ? grid.x : 0;
        push.sky[1] = draws ? grid.y : 0;
        push.sky[2] = 0;
    }
}

// The gather's rays for the view's light at close range.
#define NEAR_TRACES 1
#include "near_rays.slang"
