// Models' meshes, shaded as shading.slang says, each instance with its own transform, ID,
// material, tint and emissive. It writes its ID, and its motion in the world since the frame
// before, for antialiasing. `Params` matches `Params` in src/model.rs byte for byte.
//
// As is, it's for blended materials: it discards what's fully transparent, for picks, and what
// its pass doesn't draw at the view's glass (mesh.slang's `split_away`). It writes no depth,
// keeping early depth testing. model_opaque.slang and model_masked.slang include it with OPAQUE or
// MASKED defined, for materials drawn fully opaque, alpha 1:
// - Only MASKED discards, below the cutoff: discarding while writing depth loses early depth
//   testing on some GPUs. Its shadows are cut out by `shadow_main`; opaque ones draw whole,
//   without a fragment shader.
// - Both draw normals and motion by `normal_main` for reflections and ambient occlusion, or motion
//   alone by `motion_main` when ambient occlusion runs without reflections, where they aren't
//   drawn into the visibility buffer.
// model_glass.slang includes it with GLASS defined, for glass in any alpha mode: `through_main`
// multiplies what's behind by what passes through it, then `fragment_main` adds its own light,
// which reflects the view as drawn before glass (refraction.slang).
// model_refracting.slang includes it with REFRACTING defined too, for glass that bends light or
// blurs it, a solid's or a rough wall's: `fragment_main` draws its own light over what it lets
// through of the view as drawn before it (refraction.slang), and writes depth. `back_main` draws a
// solid's back faces' normals, from which its rays leave it, and `beyond_main` what solids past
// those take of the light. Both glass shaders draw what they let through of the shadows' light into
// their maps of it by `passing_main`, and their normals by `front_main`, for their rays.
//
// What blends fogs itself (fog.slang); the fog's pass fogs what's opaque.
//
// The build compiles it again for opaque, masked and blended materials with LAYERED defined, for
// those with a clearcoat or a colored dielectric (layers.slang).
//
// Kept meshlets also draw into the visibility buffer, which visibility.slang shades: each fragment
// writes its draw, meshlet, triangle and ID, cut out as `fragment_main` cuts it.

#define SHADES_VIEW
#define ASKS_WALLS
#if defined(GLASS)
#define LIGHTS_AIR
#endif
#include "shading.slang"
#include "fog.slang"
#if defined(GLASS)
#include "air.slang"
#include "refraction.slang"
#endif

struct Params {
    // The material's index in the frame's table.
    uint material;
    // Linear RGBA multiplying the base color, alpha included: words 1 to 4, as visibility.slang
    // reads them. An array, as a float4 would align the struct to 16 bytes.
    float tint[4];
    // Linear RGB added to the material's emission: words 5 to 7.
    float emissive[3];
};

// Instance `instance`'s tint.
float4 tint_of(uint instance) {
    Params params = push.params[instance];
    return float4(params.tint[0], params.tint[1], params.tint[2], params.tint[3]);
}

// Instance `instance`'s emissive.
float3 emissive_of(uint instance) {
    Params params = push.params[instance];
    return float3(params.emissive[0], params.emissive[1], params.emissive[2]);
}

[[vk::push_constant]] ConstantBuffer<Push<PackedVertex, Params>> push;

Vertex unpacked(uint index) {
    Header header = *(Header*)push.vertices;
    return unpack(header, push.vertices[HEADER + index]);
}

struct Varyings {
    float4 position : SV_Position;
    // Where it is in the world, and how far it moved there since the frame before.
    float3 world;
    float3 moved;
    float2 uv;
    float4 color;
    float3 normal;
    float4 tangent;
    // In x, -1 where the instance's transform mirrors it, else 1. Both are vectors: the validation
    // layer warns of a scalar output the next stage doesn't read, as `shadow_main` and opaque
    // `motion_main` don't.
    nointerpolation float2 side;
    nointerpolation uint2 instance;
    nointerpolation uint2 id;
};

[shader("vertex")]
Varyings vertex_main(uint index: SV_VulkanVertexID, uint instance: SV_VulkanInstanceID) {
    Header header = *(Header*)push.vertices;
    Vertex v = unpack(header, push.vertices[HEADER + index]);
    float3 prev = previous_position(header, push.vertices, index, v.position);
    return placed(v, prev, instance);
}

// The most vertices and triangles a meshlet has: `MAX_MESHLET_VERTICES` and
// `MAX_MESHLET_TRIANGLES` in src/packed.rs.
static const uint MAX_VERTICES = 64;
static const uint MAX_TRIANGLES = 124;
// Where a draw's meshlets start in `push.meshlets`, past the draw's eight words.
static const uint KEPT = 4;
// Workgroups across a mesh shader's draw of meshlets: `ACROSS` in meshlets.slang.
static const uint ACROSS = 32768;

// The mesh's index of vertex `local` of the draw's `kept`th meshlet, drawn indexed through vertex
// shaders, and its instance's place among the draw's.
uint2 meshlet_vertex(uint local, uint kept) {
    uint2 entry = push.meshlets[KEPT + kept];
    Header header = *(Header*)push.vertices;
    // What draws the meshlet: `GpuMeshlet` in src/packed.rs.
    uint first_vertex = ((uint*)push.vertices)[header.meshlets + entry.y * 4];
    uint index = ((uint*)push.vertices)[header.meshlet_vertices + first_vertex + local];
    return uint2(index, entry.x);
}

// A kept meshlet's vertex through indexed vertex shaders. Each 32-bit index packs the kept
// meshlet in bits 31..13, its provoking triangle in bits 12..6, and the local vertex in bits 5..0.
[shader("vertex")]
Varyings meshlet_vertex_main(uint packed: SV_VulkanVertexID) {
    uint kept = packed >> 13;
    uint local = packed & 63u;
    uint2 vertex = meshlet_vertex(local, kept);
    Vertex v = unpacked(vertex.x);
    return placed(v, v.position, vertex.y);
}

// A kept meshlet, through a mesh shader: a workgroup each, `ACROSS` across and as many rows as they
// take, those past the draw's meshlets drawing nothing. A thread per vertex, and per triangle and
// the one `MAX_VERTICES` after it.
[shader("mesh")]
[outputtopology("triangle")]
[numthreads(MAX_VERTICES, 1, 1)]
void mesh_main(uint3 group: SV_GroupID, uint thread: SV_GroupIndex,
               OutputVertices<Varyings, MAX_VERTICES> vertices,
               OutputIndices<uint3, MAX_TRIANGLES> triangles) {
    uint kept = group.y * ACROSS + group.x;
    // How many the draw has, its second word.
    if (kept >= push.meshlets[0].y) {
        SetMeshOutputCounts(0, 0);
        return;
    }
    uint2 entry = push.meshlets[KEPT + kept];
    Header header = *(Header*)push.vertices;
    uint at = header.meshlets + entry.y * 4;
    uint first_vertex = ((uint*)push.vertices)[at];
    uint vertex_count = ((uint*)push.vertices)[at + 1];
    uint first_triangle = ((uint*)push.vertices)[at + 2];
    uint triangle_count = ((uint*)push.vertices)[at + 3];
    SetMeshOutputCounts(vertex_count, triangle_count);
    if (thread < vertex_count) {
        uint index = ((uint*)push.vertices)[header.meshlet_vertices + first_vertex + thread];
        Vertex v = unpacked(index);
        vertices[thread] = placed(v, v.position, entry.x);
    }
    for (uint t = thread; t < triangle_count; t += MAX_VERTICES) {
        uint word = ((uint*)push.vertices)[header.triangles + first_triangle + t];
        triangles[t] = triangle_corners(word);
    }
}

// `vertex` placed by `instance` in the world and the view, and its previous local position
// `prev_local` by its transform the frame before.
Varyings placed(Vertex vertex, float3 prev_local, uint instance) {
    float4x4 transform = push.transforms[instance];
    float4 world = mul(transform, float4(vertex.position, 1.0));
    float4 was = mul(push.transforms[instance + push.previous], float4(prev_local, 1.0));
    Turned turned = turned(vertex, transform);
    Varyings out;
    out.position = mul(push.clip_from_world, world);
    out.world = world.xyz;
    out.moved = world.xyz - was.xyz;
    out.uv = vertex.uv;
    out.color = vertex.color;
    out.normal = turned.normal;
    out.tangent = turned.tangent;
    out.side = float2(turned.side, 0.0);
    out.instance = uint2(instance, 0);
    out.id = push.ids[instance];
    return out;
}

// The color, the instance's ID, and its motion in the world since the frame before, which the view
// keeps where what's opaque shows, as games' shaders may return it.
struct Shaded {
    float4 color : SV_Target0;
    uint2 id : SV_Target1;
    float4 motion : SV_Target2;
    float4 lit : SV_Target3;
};

[shader("fragment")]
Shaded fragment_main(Varyings input, bool front: SV_IsFrontFace) {
    // Loaded whole for its addresses, as `shadow_main` says why; the rest read through `frame`
    // where used, as shading.slang's `lit` says why.
    Frame whole = loadAligned<8>(push.frame);
    Frame* frame = push.frame;
    Material material = whole.materials[push.params[input.instance.x].material];
    // Every texture sampled before any branch or discard, which would leave the derivatives that
    // pick their levels undefined, and the normal's too. Base, emission and specular-glossiness
    // specular colors decode from sRGB as sampled; other maps, and glossiness in alpha, read as
    // stored.
    float4 color =
        sampled(material, 0, input.uv, whole.mip_bias) * material.base_color * input.color
        * tint_of(input.instance.x);
    float4 surface = sampled(material, 1, input.uv, whole.mip_bias);
    float2 mapped = sampled(material, 2, input.uv, whole.mip_bias).xy * 2.0 - 1.0;
    float occluded = sampled(material, 3, input.uv, whole.mip_bias).r;
    float mat_occlusion = 1.0 + material.occlusion_strength * (occluded - 1.0);
    float occlusion = mat_occlusion;
    float3 emission = sampled(material, 4, input.uv, whole.mip_bias).rgb * material.emissive
        + emissive_of(input.instance.x);
    // Widened by the normal's change a pixel across and down, and the face's geometric normal
    // before any discard so screen-space derivatives stay well-defined.
    float3 unit = normalize(input.normal);
    float sharpened = exp2(whole.mip_bias);
    float spread =
        mapped_spread(material, input.uv, ddx(input.uv) * sharpened, ddy(input.uv) * sharpened);
    float unfiltered = widened(roughness_of(material, surface), spread);
    float roughness = filtered_roughness(unfiltered, ddx(unit), ddy(unit));
    float3 face = cross(ddy(input.world), ddx(input.world));
#if defined(LAYERED)
    LayerMaps layer_maps =
        layer_maps_at(material, input.uv, whole.mip_bias, ddx(unit), ddy(unit));
#endif
#if defined(MASKED)
    if (color.a < material.cutoff) {
        discard;
    }
#elif defined(GLASS)
    color.a = covered(material, color.a);
    if (color.a == 0.0) {
        discard;
    }
#if defined(REFRACTING)
    // A solid's glass draws twice: its front faces, then its back faces seen from inside it, where
    // no front face is nearer (`Push::draw` 1). A thin wall's draws once, its faces as it has them.
    bool solid = (material.flags & SOLID) != 0;
    bool seen_front = front != (input.side.x < 0.0);
    if (push.draw == 0 ? solid && !seen_front : !solid || seen_front) {
        discard;
    }
#endif
#elif !defined(OPAQUE)
    if (color.a == 0.0 || split_away(frame.split, input.position)) {
        discard;
    }
#endif
#if defined(OPAQUE) || defined(MASKED)
    color.a = 1.0;
#endif
    Shaded out;
    out.id = input.id;
    // Vulkan's front winds counterclockwise as seen, whichever faces the run draws; a mirroring
    // transform shows its mesh's backs so.
    bool shows_front = front != (input.side.x < 0.0);
    float3 view = normalize(frame.eye.xyz - input.world * frame.eye.w);
    float3 geometric = geometric_normal(face, view, input.normal);
    float4 reflected = float4(0.0);
    float verified_sky = 0.0;
    uint2 pixel = uint2(input.position.xy);
    // What blends takes the sky's specular by the split sum: TAA holds less of the history under it.
    bool taps = false;
#if defined(OPAQUE) || defined(MASKED)
    // The view's ambient occlusion and reflections are of the opaque depth; what blends over it
    // takes neither.
    occlusion = ambient(frame, pixel, mat_occlusion);
#if defined(LAYERED)
    reflected = layered_reflection(frame, pixel, layer_maps,
                                   below_clearcoat(material, surface, unfiltered), roughness,
                                   verified_sky);
#else
    reflected = reflection(frame, pixel, roughness, verified_sky);
#endif
    taps = true;
#elif defined(GLASS)
    // Glass reflects the view as drawn before it, using unfloored glass roughness so smooth panes
    // stay sharp.
    reflected = glass_reflection(frame, material, input, geometric, shows_front, surface, mapped,
                                 glass_roughness(material, surface), verified_sky);
#endif
    bool is_lit;
    out.color = lit(frame, whole.lights, whole.lamps, whole.coat, material,
#if defined(LAYERED)
                    layer_maps,
#endif
                    input.world, geometric, input.normal, input.tangent, shows_front, color,
                    surface, roughness, mapped, occlusion, emission, reflected, pixel, taps, true,
                    mat_occlusion, verified_sky, is_lit);
    out.motion = float4(input.moved, 0.0);
#if defined(REFRACTING)
    // Its light where it covers, `a`, over what it lets through of the view as drawn before it.
    // Thin walls keep eye-space behind colors (already hazed and fogged); solids return
    // glass-exit-space colors and apply eye-to-glass haze and fog once (skipping air fog/haze
    // when looking out from inside a solid).
    float a = color.a;
    Through through = refracting(frame, material, input, geometric, shows_front, color, surface,
                                 mapped, reflected);
    float3 passed = through.passed;
    float4 eye_haze = float4(0.0, 0.0, 0.0, 1.0);
    if (frame.view_mode == VIEW_MODE_LIGHT) {
        eye_haze = aerial_at(frame.aerial, frame.camera, frame.exposure, input.world);
    }
    bool inside_solid = (material.flags & SOLID) != 0 && !shows_front;
    float3 shown;
    if (through.eye_space) {
        float3 own = a * (out.color.rgb + through.inner - passed * eye_haze.rgb);
        float4 fog = fog_at(*frame, input.world);
        shown = own * fog.a + a * (fog.rgb * (1.0 - passed) + passed * through.light);
    } else if (!inside_solid) {
        float3 hazed_at_glass =
            out.color.rgb + (through.inner + passed * through.light) * eye_haze.a;
        float4 fog = fog_at(*frame, input.world);
        shown = a * (hazed_at_glass * fog.a + fog.rgb);
    } else {
        float3 own_color = unhazed(eye_haze, out.color.rgb);
        shown = a * (own_color + through.inner + passed * through.light);
    }
    out.color = float4(min(shown, BRIGHTEST), a);
    // Tracked static glass (`push.previous != 0`) matches its background's zero screen velocity
    // when neither the camera nor the mesh moved, so it omits reactive coverage on still frames
    // and lets TAA settle immediately. Moving cameras, moving meshes, and untracked draws
    // (`push.previous == 0`) keep full reactive coverage.
    bool reactive = push.previous == 0u || any(input.moved != 0.0) || frame.camera_moved != 0u;
    // Refracting glass writes depth and overwrites motion, so mark TAA reactive wherever refracted
    // or background pixels show through.
    out.motion.w = reactive ? saturate(max(1.0 - out.color.a, material.transmission)) : 0.0;
    float v = is_lit ? a : 0.0;
    out.lit = float4(v, v, v, a);
#elif defined(GLASS)
    // Its light where it covers, `a`, added to what `through_main` left of what's behind, which is
    // hazed and fogged already: hazed and fogged by what it hides of that, a (1 - T).
    float a = color.a;
    float3 passed =
        glass_passing(frame, material, input, geometric, shows_front, color, surface, mapped);
    float3 inscattered = float3(0.0);
    if (frame.view_mode == VIEW_MODE_LIGHT) {
        inscattered = hazed(frame, input.world, float3(0.0));
    }
    float3 own = a * (out.color.rgb - passed * inscattered);
    float4 fog = fog_at(*frame, input.world);
    out.color = float4(min(own * fog.a + fog.rgb * (a * (1.0 - passed)), BRIGHTEST), 0.0);
    // Thin glass writes no depth (`motion.w` blends by MAX); mark reactive by opacity or glass
    // transmission coverage while moving or untracked so TAA does not ghost parallax or panes.
    bool reactive = push.previous == 0u || any(input.moved != 0.0) || frame.camera_moved != 0u;
    float opaque_share = 1.0 - min(passed.r, min(passed.g, passed.b));
    out.motion.w = reactive ? saturate(a * max(opaque_share, 0.5 * material.transmission)) : 0.0;
    float hide = a * (1.0 - max(passed.r, max(passed.g, passed.b)));
    float v = is_lit ? hide : 0.0;
    out.lit = float4(v, v, v, 0.0);
#elif !defined(OPAQUE) && !defined(MASKED)
    out.color = fogged(fog_at(*frame, input.world), out.color);
    out.motion.w = saturate(out.color.a);
    float v = is_lit ? 1.0 : 0.0;
    out.lit = float4(v, v, v, saturate(out.color.a));
#else
    float v = is_lit ? 1.0 : 0.0;
    out.lit = float4(v, v, v, 1.0);
#endif
    return out;
}

#if defined(GLASS)
// How much of what's behind glass of `material` it covers at `alpha`: its alpha where it blends,
// else all; 0 in a mask's holes, which discard.
float covered(Material material, float alpha) {
    if (alpha < material.cutoff) {
        return 0.0;
    }
    return (material.flags & BLENDED) != 0 ? alpha : 1.0;
}

// What glass reflects of the view as drawn before it (refraction.slang's `found_shown`), as `lit`
// takes the view's reflections: what the mirror's way off its shading normal finds, exposed,
// blurred by its lobe of `roughness`, and 1 in alpha. Else what its ray found off the view, where
// the frame traces any (`with_traced`), or nothing, and `lit` takes the sky's light: unoccluded by
// `verified_sky`, the share of the ray that found it. None where the view shows an input, or
// without the view as drawn before glass, as on the canvas.
float4 glass_reflection(Frame* frame, Material material, Varyings input, float3 geometric,
                        bool shows_front, float4 surface, float2 mapped, float roughness,
                        out float verified_sky) {
    verified_sky = 0.0;
    bool input_shown = frame.view_mode != VIEW_MODE_LIGHT && frame.view_mode < VIEW_MODE_DIRECT_LIGHT;
    if (input_shown || frame.behind.levels == 0) {
        return float4(0.0);
    }
    float3 to_eye = normalize(frame.eye.xyz - input.world * frame.eye.w);
    float3 normal = mirroring_normal(material, geometric, to_eye, input.normal, input.tangent,
                                     shows_front, surface, mapped);
    // A mirror turns a way twice as far as its normal: GGX's slopes spread by alpha² / 2 each way,
    // a reflection's ways by 2 alpha² (`spread_roughness`).
    float alpha = roughness * roughness;
    float3 spread = float3(0.0, 0.0, 2.0 * alpha * alpha);
    float4 shown = found_shown(frame, push.clip_from_world, push.view, input.world,
                               reflect(-to_eye, normal), spread);
    return with_traced(frame, push.view, input.position.xyz, roughness, shown, verified_sky);
}

// The view's nearest glass, for its rays to set out from (glass_rays.slang): its normal in the
// world, as `glass_reflection` mirrors by it, and its roughness in alpha.
[shader("fragment")]
float4 front_main(Varyings input, bool front: SV_IsFrontFace) : SV_Target0 {
    // Loaded whole, as `shadow_main` says why.
    Frame frame = loadAligned<8>(push.frame);
    Material material = frame.materials[push.params[input.instance.x].material];
    // Sampled and differentiated before the discard, as `fragment_main` says why.
    float4 color =
        sampled(material, 0, input.uv, frame.mip_bias) * material.base_color * input.color
        * tint_of(input.instance.x);
    float4 surface = sampled(material, 1, input.uv, frame.mip_bias);
    float2 mapped = sampled(material, 2, input.uv, frame.mip_bias).xy * 2.0 - 1.0;
    float3 face = cross(ddy(input.world), ddx(input.world));
    if (covered(material, color.a) == 0.0) {
        discard;
    }
    bool shows_front = front != (input.side.x < 0.0);
    float3 view = normalize(frame.eye.xyz - input.world * frame.eye.w);
    float3 geometric = geometric_normal(face, view, input.normal);
    float3 normal = mirroring_normal(material, geometric, view, input.normal, input.tangent,
                                     shows_front, surface, mapped);
    return float4(normal, glass_roughness(material, surface));
}

// What passes straight through glass toward the view (`passing`); none where the view shows an
// input, or has no light to see by, where it covers as other materials do.
float3 glass_passing(Frame* frame, Material material, Varyings input, float3 geometric,
                     bool shows_front, float4 color, float4 surface, float2 mapped) {
    bool input_shown = frame.view_mode != VIEW_MODE_LIGHT && frame.view_mode < VIEW_MODE_DIRECT_LIGHT;
    bool unlit = frame.light_count == 0 && frame.specular_levels == 0
        && frame.probes.irradiance == 0;
    if (input_shown || unlit) {
        return float3(0.0);
    }
    return passing(frame, material, input.world, geometric, input.normal, input.tangent,
                   shows_front, color.rgb, surface, mapped);
}

// What of the view's colors behind glass shows through it, 1 less what it hides, a (1 - T), which
// they're multiplied by (`Blend::Multiply`) before `fragment_main` adds its own light.
[shader("fragment")]
Shaded through_main(Varyings input, bool front: SV_IsFrontFace) {
    // Loaded whole for its addresses, as `fragment_main`'s is; the rest read through `frame`.
    Frame whole = loadAligned<8>(push.frame);
    Frame* frame = push.frame;
    Material material = whole.materials[push.params[input.instance.x].material];
    // Sampled and differentiated before the discard, as `fragment_main` says why.
    float4 color =
        sampled(material, 0, input.uv, whole.mip_bias) * material.base_color * input.color
        * tint_of(input.instance.x);
    float4 surface = sampled(material, 1, input.uv, whole.mip_bias);
    float2 mapped = sampled(material, 2, input.uv, whole.mip_bias).xy * 2.0 - 1.0;
    float3 face = cross(ddy(input.world), ddx(input.world));
    float a = covered(material, color.a);
    if (a == 0.0) {
        discard;
    }
    bool shows_front = front != (input.side.x < 0.0);
    float3 view = normalize(frame.eye.xyz - input.world * frame.eye.w);
    float3 geometric = geometric_normal(face, view, input.normal);
    float3 passed =
        glass_passing(frame, material, input, geometric, shows_front, color, surface, mapped);
    Shaded out;
    out.color = float4(1.0 - a * (1.0 - passed), 1.0);
    out.id = input.id;
    out.motion = float4(input.moved, 0.0);
    float hide = a * (1.0 - max(passed.r, max(passed.g, passed.b)));
    float keep = saturate(1.0 - hide);
    out.lit = float4(keep, keep, keep, 1.0);
    return out;
}

// The least share of light glass lets through into the shadows' maps of it, against log(0).
static const float LEAST_PASSED = 1e-6;

// What glass lets through of the light casting the frame's shadows, into cascade `push.draw`'s map
// of it (shading.slang's `passed_through`): its optical depth in rgb, -ln of what it lets through,
// which the map sums (`Blend::Summed`), and its depth in alpha, of which the map keeps the nearest
// the light. Drawn from the light, both sides of each triangle, after the cascade's shadow map.
// Glass farther from the light than what that map holds there adds nothing: no point the map
// lights there is behind it.
// - A thin wall lets through what its slab does along the light (`slab`), at its interpolated
//   normal, as paths traced pass a smooth wall's light to their shadow rays (trace.slang's
//   `passed`). Where it blends, it covers its alpha's share.
// - A solid lets through, at each face, what the face's Fresnel leaves at its interpolated normal,
//   times its color's square root, as the view's glass does (shading.slang's `glass_faces`), and
//   its glass's share once, where the light comes in. Inside, light falls by Beer and Lambert's law
//   along a straight line. Each face adds the absorption times its distance toward the light from
//   the instance's origin where the light comes in, and takes it away where it leaves. Each
//   distance stops at what the shadow map holds, so a solid partly past that absorbs only to
//   there, and one wholly past it nothing.
[shader("fragment")]
float4 passing_main(Varyings input, bool front: SV_IsFrontFace) : SV_Target0 {
    // Loaded whole, as `shadow_main` says why; the shadows read through `frame`.
    Frame whole = loadAligned<8>(push.frame);
    Frame* frame = push.frame;
    Material material = whole.materials[push.params[input.instance.x].material];
    // Sampled before the discard, as `fragment_main` says why. The maps have their own texels, so
    // no bias.
    float4 color = sampled(material, 0, input.uv, 0.0) * material.base_color * input.color
        * tint_of(input.instance.x);
    float4 surface = sampled(material, 1, input.uv, 0.0);
    float a = covered(material, color.a);
    if (a == 0.0) {
        discard;
    }
    // Where it is in the cascade's box and its shadow map, as shading.slang's `shadowed` reads it.
    uint i = push.draw;
    float4x4 light_from_world = frame.shadows.light_from_world;
    float3 light = mul(light_from_world, float4(input.world, 1.0)).xyz;
    float4 cascade = frame.shadows.cascades[i];
    float4 placed = frame.shadow_places[i];
    float3 n = (light - cascade.xyz) * cascade.w;
    float depth = n.z * placed.z + placed.w;
    float size = frame.shadows.map_size;
    float2 uv = frac(n.xy * float2(0.5, -0.5) * SPAN + placed.xy);
    uint2 texel = min(uint2(uv * size), uint2(size - 1.0));
    float held = textures[NonUniformResourceIndex(frame.shadows.maps[i])].Load(int3(texel, 0)).r;
    // Reversed, depth falls away from the light.
    bool nearer = depth >= held;
    float shown = nearer ? saturate(depth) : 0.0;
    // The light space's +Z, toward the light.
    float3 to_light = normalize(light_from_world[2].xyz);
    float c = max(abs(dot(normalize(input.normal), to_light)), 1e-4);
    bool glossy = (material.flags & SPECULAR_GLOSSINESS) != 0;
    float metallic = glossy ? 0.0 : saturate(material.metallic * surface.b);
    float weight = (1.0 - metallic) * material.transmission;
    if ((material.flags & SOLID) == 0) {
        if (!nearer) {
            return float4(0.0);
        }
        float3 reflected;
        float3 passed;
        slab(c, material.ior, color.rgb, reflected, passed);
        float3 through = 1.0 - a * (1.0 - weight * passed);
        return float4(-log(max(through, LEAST_PASSED)), shown);
    }
    // The light comes in where the light sees a face's front.
    bool coming_in = front != (input.side.x < 0.0);
    float3 deep = float3(0.0);
    if (nearer) {
        float3 face = (1.0 - fresnel_dielectric(c, material.ior)) * sqrt(saturate(color.rgb));
        float3 through = coming_in ? 1.0 - a * (1.0 - weight * face) : face;
        deep = -log(max(through, LEAST_PASSED));
    }
    float4x4 transform = push.transforms[input.instance.x];
    float4 origin = float4(transform[0][3], transform[1][3], transform[2][3], 1.0);
    float held_z = (held - placed.w) / placed.z / cascade.w + cascade.z;
    float toward = max(light.z, held_z) - mul(light_from_world, origin).z;
    deep += material.absorption * (coming_in ? toward : -toward);
    return float4(deep, shown);
}
#endif

#if defined(REFRACTING)
// What glass that bends light lets through toward the view where it shows (refraction.slang): none
// where the view shows an input, or has no light to see by, where it covers as other materials do,
// and none without the view as drawn before it, as on the canvas. `mirrored` is what it reflects of
// that view (`glass_reflection`).
Through refracting(Frame* frame, Material material, Varyings input, float3 geometric,
                   bool shows_front, float4 color, float4 surface, float2 mapped,
                   float4 mirrored) {
    Through none = none_through();
    bool input_shown = frame.view_mode != VIEW_MODE_LIGHT && frame.view_mode < VIEW_MODE_DIRECT_LIGHT;
    bool unlit = frame.light_count == 0 && frame.specular_levels == 0
        && frame.probes.irradiance == 0;
    if (input_shown || unlit || frame.behind.levels == 0) {
        return none;
    }
    float3 to_eye = normalize(frame.eye.xyz - input.world * frame.eye.w);
    float3 vertex_normal;
    float3 normal = adapted_shading_normal(material, geometric, to_eye, input.normal, input.tangent,
                                           shows_front, surface, mapped, true, vertex_normal);
    bool glossy = (material.flags & SPECULAR_GLOSSINESS) != 0;
    float metallic = glossy ? 0.0 : saturate(material.metallic * surface.b);
    float weight = (1.0 - metallic) * material.transmission;
    float glassy = glass_roughness(material, surface);
    float2 pixel = input.position.xy;
    if ((material.flags & SOLID) == 0) {
        return wall_through(frame, push.clip_from_world, push.view, material, input.world,
                            normal, to_eye, color.rgb, weight, glassy, pixel);
    }
    if (shows_front) {
        return solid_through(frame, push.clip_from_world, push.view, material, input.world,
                             normal, to_eye, color.rgb, weight, glassy, pixel, mirrored);
    }
    return solid_from_inside(frame, push.clip_from_world, push.view, material, input.world,
                             normal, to_eye, color.rgb, weight, pixel);
}

// A solid's back face's normal in the world, facing out of it, as `fragment_main` bends it, and 1
// in alpha: for glass that bends light to find where its rays leave the solid
// (refraction.slang). Drawn alone, nearest first; none of a thin wall's, nor of a front face, which
// a double-sided solid draws here too.
[shader("fragment")]
float4 back_main(Varyings input, bool front: SV_IsFrontFace) : SV_Target0 {
    // Loaded whole, as `shadow_main` says why.
    Frame frame = loadAligned<8>(push.frame);
    Material material = frame.materials[push.params[input.instance.x].material];
    // Sampled before the discard, as `fragment_main` says why.
    float4 color =
        sampled(material, 0, input.uv, frame.mip_bias) * material.base_color * input.color
        * tint_of(input.instance.x);
    float2 mapped = sampled(material, 2, input.uv, frame.mip_bias).xy * 2.0 - 1.0;
    bool seen_front = front != (input.side.x < 0.0);
    if ((material.flags & SOLID) == 0 || seen_front || covered(material, color.a) == 0.0) {
        discard;
    }
    float3 vertex_normal;
    return float4(shading_normal(material, input.normal, input.tangent, true, mapped,
                                 vertex_normal),
                  1.0);
}

// Whether world point `at` is in the cube the mesh's positions are packed in (`Header`), which holds
// the mesh, as `transform` places it.
bool in_packed_box(float4x4 transform, float3 at) {
    Header header = *(Header*)push.vertices;
    float3 x = float3(transform[0][0], transform[1][0], transform[2][0]);
    float3 y = float3(transform[0][1], transform[1][1], transform[2][1]);
    float3 z = float3(transform[0][2], transform[1][2], transform[2][2]);
    float3 from = at - float3(transform[0][3], transform[1][3], transform[2][3]);
    // By Cramer's rule.
    float3 local = float3(dot(from, cross(y, z)), dot(from, cross(z, x)), dot(from, cross(x, y)))
        / dot(x, cross(y, z));
    return all(local >= header.offset) && all(local <= header.offset + 65535.0 * header.step);
}

// What a solid's face takes of the light past the view's nearest back face of such glass, as
// optical depths that sum in any order (`Blend::Added`): in all, per channel, and in alpha what the
// face reflects alone. So a bottle's far wall colors what shows through its near one, from which
// its ray leaves it. Drawn from the view, both sides of each triangle, without depth.
//
// Each face takes what its Fresnel does, times its color's square root, and its glass's share once,
// where the view's way goes in, as `passing_main` counts the light's. Inside, light falls by Beer
// and Lambert's law along the view's way: each face takes away the absorption times its distance
// that way from the instance's origin where the way goes in, and adds it where the way leaves. Each
// distance stops at the nearest back face, and at what's opaque. So what's nearer than the one, or
// behind the other, sums to nothing.
//
// From inside a solid, its way in doesn't draw, so its way out has nothing to sum with. Where the
// pixel's way starts in the box its mesh is packed in, distances are from the nearest back face
// instead, where the way in would add nothing. They aren't everywhere, because far behind that face
// they're too long for half floats to tell a wall's thickness.
//
// A way bends toward the normal inside a wall, which shortens it by the ratio of its cosines
// outside and inside. That's taken at the nearest back face, which a bottle's far wall meets at the
// same slant. One ratio for all of a pixel's faces keeps their distances in step.
[shader("fragment")]
float4 beyond_main(Varyings input, bool front: SV_IsFrontFace) : SV_Target0 {
    // Loaded whole, as `shadow_main` says why.
    Frame whole = loadAligned<8>(push.frame);
    Frame* frame = push.frame;
    Material material = whole.materials[push.params[input.instance.x].material];
    // Sampled before the discard, as `fragment_main` says why.
    float4 color =
        sampled(material, 0, input.uv, whole.mip_bias) * material.base_color * input.color
        * tint_of(input.instance.x);
    float4 surface = sampled(material, 1, input.uv, whole.mip_bias);
    float a = covered(material, color.a);
    // Depth falls away from the view, to 0 where nothing was drawn.
    float back = depth_shown(frame.behind.backs, push.view, input.position.xyz);
    float opaque = depth_shown(frame.behind.depth, push.view, input.position.xyz);
    if ((material.flags & SOLID) == 0 || a == 0.0 || !(back > opaque)) {
        discard;
    }
    float3 to_eye = normalize(frame.eye.xyz - input.world * frame.eye.w);
    float at = input.position.z;
    bool going_in = front != (input.side.x < 0.0);
    float3 deep = float3(0.0);
    float reflected = 0.0;
    if (at < back * (1.0 - SAME_GLASS) && at >= opaque) {
        float c = max(abs(dot(normalize(input.normal), to_eye)), 1e-4);
        float passed = 1.0 - fresnel_dielectric(c, material.ior);
        float3 face = passed * sqrt(saturate(color.rgb));
        bool glossy = (material.flags & SPECULAR_GLOSSINESS) != 0;
        float metallic = glossy ? 0.0 : saturate(material.metallic * surface.b);
        float weight = (1.0 - metallic) * material.transmission;
        float3 through = going_in ? 1.0 - a * (1.0 - weight * face) : face;
        deep = -log(max(through, LEAST_PASSED));
        reflected = -log(max(going_in ? 1.0 - a * weight * (1.0 - passed) : passed, LEAST_PASSED));
    }
    float3 stopped = world_at(frame, push.view, float3(input.position.xy, clamp(at, opaque, back)));
    float4x4 transform = push.transforms[input.instance.x];
    float3 origin = float3(transform[0][3], transform[1][3], transform[2][3]);
    if (in_packed_box(transform, world_at(frame, push.view, float3(input.position.xy, 1.0)))) {
        origin = world_at(frame, push.view, float3(input.position.xy, back));
    }
    float3 nearest = textures[frame.behind.back_normals].Load(int3(int2(input.position.xy), 0)).xyz;
    float slant = max(abs(dot(nearest, to_eye)), 1e-4);
    float bent = 1.0 - (1.0 - slant * slant) / (material.ior * material.ior);
    float shorter = slant / sqrt(max(bent, slant * slant));
    float away = shorter * dot(origin - stopped, to_eye);
    deep += material.absorption * (going_in ? -away : away);
    return float4(deep, reflected);
}
#endif

#if defined(MASKED)
// A masked material's shadow: none below its cutoff, where it draws nothing.
[shader("fragment")]
void shadow_main(Varyings input) {
    // Loaded whole, as fragment_main's is. Read for its material table alone, slangc reaches the
    // table's address through a pointer into the frame, even unoptimized, which AMD's driver
    // (25.10.30) miscompiles beside a texture sample: it reads the frame at address 0 and loses
    // the device.
    Frame frame = loadAligned<8>(push.frame);
    Material material = frame.materials[push.params[input.instance.x].material];
    // Biased as `fragment_main` is, for the depth drawn before it shades to have its holes.
    float alpha = sampled(material, 0, input.uv, frame.mip_bias).a * material.base_color.a
        * input.color.a * tint_of(input.instance.x).a;
    if (alpha < material.cutoff) {
        discard;
    }
}
#endif

#if defined(OPAQUE) || defined(MASKED)
// A lamp's shadow, of a caster that may reach into the light's own sphere: none inside it, as
// light shines from the sphere's surface, and none below a masked material's cutoff. `push.view` is
// the sphere's radius and how far off the tile's axis a texel is, per unit along it, and
// `push.draw` the tile's middle in the target, its X in the low half.
[shader("fragment")]
void lamp_main(Varyings input) {
#if defined(MASKED)
    // Loaded whole, as `shadow_main` says why.
    Frame frame = loadAligned<8>(push.frame);
    Material material = frame.materials[push.params[input.instance.x].material];
    float alpha = sampled(material, 0, input.uv, frame.mip_bias).a * material.base_color.a
        * input.color.a * tint_of(input.instance.x).a;
    bool holed = alpha < material.cutoff;
#else
    bool holed = false;
#endif
    float2 middle = float2(float(push.draw & 0xFFFF), float(push.draw >> 16));
    float2 off = (input.position.xy - middle) * push.view.y;
    float along = LAMP_NEAR / input.position.z;
    if (holed || along * along * (1.0 + dot(off, off)) < push.view.x * push.view.x) {
        discard;
    }
}

// The world normal and world motion of what's opaque, drawn together before reflections and
// ambient occlusion run.
struct NormalTargets {
    float4 normal : SV_Target0;
    float4 motion : SV_Target1;
};

// The world normal of what's opaque, as `fragment_main` shades it, and `normal_alpha` in alpha, for
// the view's reflections' rays, beside its world motion since the frame before. Drawn against the
// finished depth, where nearest, before anything shades; none below a masked material's cutoff.
[shader("fragment")]
NormalTargets normal_main(Varyings input, bool front: SV_IsFrontFace) {
    // Loaded whole, as `shadow_main` says why.
    Frame frame = loadAligned<8>(push.frame);
    Material material = frame.materials[push.params[input.instance.x].material];
    // Sampled and differentiated before the discard, as `fragment_main` says why.
    float2 mapped = sampled(material, 2, input.uv, frame.mip_bias).xy * 2.0 - 1.0;
    float4 surface = sampled(material, 1, input.uv, frame.mip_bias);
    float sharpened = exp2(frame.mip_bias);
    float spread =
        mapped_spread(material, input.uv, ddx(input.uv) * sharpened, ddy(input.uv) * sharpened);
    float3 face = cross(ddy(input.world), ddx(input.world));
#if defined(LAYERED)
    LayerMaps layer_maps =
        layer_maps_at(material, input.uv, frame.mip_bias, float3(0.0), float3(0.0));
#endif
#if defined(MASKED)
    float alpha = sampled(material, 0, input.uv, frame.mip_bias).a * material.base_color.a
        * input.color.a * tint_of(input.instance.x).a;
    if (alpha < material.cutoff) {
        discard;
    }
#endif
    bool shows_front = front != (input.side.x < 0.0);
    float3 view = normalize(frame.eye.xyz - input.world * frame.eye.w);
    float3 geometric = geometric_normal(face, view, input.normal);
    NormalTargets out;
    out.normal = float4(mirroring_normal(material, geometric, view, input.normal, input.tangent,
                                         shows_front, surface, mapped),
                        normal_alpha(material, surface, spread, frame.reflections.max_roughness));
#if defined(LAYERED)
    float below =
        below_clearcoat(material, surface, widened(roughness_of(material, surface), spread));
    out.normal = layered_normal(push.frame, material, layer_maps, below,
                                uint2(input.position.xy), geometric, view, input.normal,
                                input.tangent, shows_front, out.normal);
#endif
    out.motion = float4(input.moved, 0.0);
    return out;
}

// The world motion of what's opaque since the frame before, drawn against the finished depth before
// ambient occlusion when reflections don't run `normal_main`; none below a masked material's
// cutoff.
[shader("fragment")]
float4 motion_main(Varyings input) : SV_Target0 {
#if defined(MASKED)
    // Loaded whole, as `shadow_main` says why.
    Frame frame = loadAligned<8>(push.frame);
    Material material = frame.materials[push.params[input.instance.x].material];
    // Biased as `fragment_main` is, matching the depth drawn before shading.
    float alpha = sampled(material, 0, input.uv, frame.mip_bias).a * material.base_color.a
        * input.color.a * tint_of(input.instance.x).a;
    if (alpha < material.cutoff) {
        discard;
    }
#endif
    return float4(input.moved, 0.0);
}
#endif

// What a fragment drawn into the visibility buffer takes; `triangle`, through vertex shaders, its
// meshlet and triangle.
struct Visible {
    float4 position : SV_Position;
#if defined(MASKED)
    float2 uv;
    float alpha;
    nointerpolation uint instance;
#endif
    nointerpolation uint2 id;
    nointerpolation uint triangle;
};

// `vertex` placed as `placed` does, of the meshlet and triangle `triangle` says.
Visible visible(Vertex vertex, uint instance, uint triangle) {
    float4x4 transform = push.transforms[instance];
    float4 world = mul(transform, float4(vertex.position, 1.0));
    Visible out;
    out.position = mul(push.clip_from_world, world);
#if defined(MASKED)
    out.uv = vertex.uv;
    out.alpha = vertex.color.a;
    out.instance = instance;
#endif
    out.id = push.ids[instance];
    out.triangle = triangle;
    return out;
}

// `meshlet_vertex_main` into the visibility buffer, unpacking its kept meshlet, provoking
// triangle, and local vertex from the packed index `meshlets.slang` wrote.
[shader("vertex")]
Visible meshlet_visibility_main(uint packed: SV_VulkanVertexID) {
    uint kept = packed >> 13;
    uint tri = (packed >> 6) & 0x7Fu;
    uint local = packed & 63u;
    uint2 vertex = meshlet_vertex(local, kept);
    return visible(unpacked(vertex.x), vertex.y, kept << 7 | tri);
}

// Each triangle's meshlet's place in the draw and its own in the meshlet, as its primitive ID,
// which its fragments read.
struct Primitive {
    uint triangle : SV_PrimitiveID;
};

// `mesh_main` into the visibility buffer.
[shader("mesh")]
[outputtopology("triangle")]
[numthreads(MAX_VERTICES, 1, 1)]
void mesh_visibility_main(uint3 group: SV_GroupID, uint thread: SV_GroupIndex,
                          OutputVertices<Visible, MAX_VERTICES> vertices,
                          OutputIndices<uint3, MAX_TRIANGLES> triangles,
                          OutputPrimitives<Primitive, MAX_TRIANGLES> primitives) {
    uint kept = group.y * ACROSS + group.x;
    if (kept >= push.meshlets[0].y) {
        SetMeshOutputCounts(0, 0);
        return;
    }
    uint2 entry = push.meshlets[KEPT + kept];
    Header header = *(Header*)push.vertices;
    uint at = header.meshlets + entry.y * 4;
    uint first_vertex = ((uint*)push.vertices)[at];
    uint vertex_count = ((uint*)push.vertices)[at + 1];
    uint first_triangle = ((uint*)push.vertices)[at + 2];
    uint triangle_count = ((uint*)push.vertices)[at + 3];
    SetMeshOutputCounts(vertex_count, triangle_count);
    if (thread < vertex_count) {
        uint index = ((uint*)push.vertices)[header.meshlet_vertices + first_vertex + thread];
        vertices[thread] = visible(unpacked(index), entry.x, 0);
    }
    for (uint t = thread; t < triangle_count; t += MAX_VERTICES) {
        uint word = ((uint*)push.vertices)[header.triangles + first_triangle + t];
        triangles[t] = triangle_corners(word);
        Primitive primitive;
        primitive.triangle = kept << 7 | t;
        primitives[t] = primitive;
    }
}

// What a fragment writes into the visibility buffer, and its instance's ID.
struct Seen {
    // Which draw drew it, `push.draw`, and the meshlet and triangle it shows.
    uint2 visible : SV_Target0;
    uint2 id : SV_Target1;
};

// What a fragment of `triangle` writes: none below a masked material's cutoff.
Seen seen(Visible input, uint triangle) {
#if defined(MASKED)
    // Loaded whole, as `shadow_main` says why.
    Frame frame = loadAligned<8>(push.frame);
    Material material = frame.materials[push.params[input.instance].material];
    // Unbiased, because nothing cuts it again: a finer level's edges would alias more.
    float alpha = sampled(material, 0, input.uv, 0.0).a * material.base_color.a * input.alpha
        * tint_of(input.instance).a;
    if (alpha < material.cutoff) {
        discard;
    }
#endif
    Seen out;
    out.visible = uint2(push.draw, triangle);
    out.id = input.id;
    return out;
}

// Through vertex shaders, whose corners carry their triangle.
[shader("fragment")]
Seen visibility_main(Visible input) {
    return seen(input, input.triangle);
}

// Behind a mesh shader, which writes the triangle as the primitive ID. A module of its own:
// reading it takes the Geometry capability, which only devices drawing through mesh shaders enable.
[shader("fragment")]
Seen visibility_primitive_main(Visible input, uint triangle: SV_PrimitiveID) {
    return seen(input, triangle);
}
