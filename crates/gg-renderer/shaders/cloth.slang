// Cloth's sheen (KHR_materials_sheen) over the whole of the material below it, its clearcoat too,
// as paths traced layer it. Included where it's used, after clearcoat.slang, never compiled alone.
//
// - The sheen is Cycles' Principled BSDF's: the light that fibers standing off a surface scatter,
//   more than once too, as a linearly transformed cosine (Zeltner, Burley and Chiang, "Practical
//   Multiple-Scattering Sheen Using Linearly Transformed Cosines", 2022). Toward a view, a white
//   one reflects E(v), its albedo there, and spreads it over the ways by a cosine that a matrix
//   turns and stretches (src/cloth.rs's `SHEEN_LTC`). Its fit isn't quite reciprocal.
// - Its color scales it. What it passes at a cosine to its normal is p, 1 less E there times the
//   color's strongest channel. So it doesn't tint what's below, as Cycles' doesn't.
// - Below it, a lobe keeps T(v, l) of what it reflects from l toward v, the same either way. Its
//   mean over any lobe is at most p(v), so the layers never reflect more than they're lit by.
//   - Of a dielectric's base, T is p(v) p(l) / (1 - m), m the mean of 1 - p over the ways the
//     dielectric's coat passes, from `SHEEN_BASE`: dielectric.slang's sum again. Its mean is p(v),
//     so a white base loses nothing.
//   - Of GGX, a clearcoat, what a clearcoat covers, and a specular-glossiness material, T is the
//     lesser of p(v) and p(l), KHR_materials_sheen's own scaling. A mirror loses nothing.
// - The Principled BSDF scales all below by p(v) alone, so it isn't reciprocal.
// - src/cloth/tests.rs holds these layers to white skies and to both ways, in f64.

#pragma once

// Where the sheen's tables start in the buffer of GGX's tables, after GGX glass's: src/cloth.rs's
// `SHEEN_LTC` and `SHEEN_BASE`, as `CoatTables` writes them.
static const uint SHEEN_LTC_FIRST = GLASS_TABLES_END;
static const uint SHEEN_BASE_FIRST = SHEEN_LTC_FIRST + 3 * 1024;

// The least roughness the sheen takes, as Cycles'.
static const float LEAST_SHEEN_ROUGHNESS = 1e-3;

// A point's sheen (`sheen_of`).
struct Sheen {
    // What it reflects toward the view of a white sky, E(v) times its color: 0 for none.
    float3 color;
    // Its color's strongest channel, 0 for none, and nothing else but `passed` then holds.
    float strongest;
    // What it passes toward the view, p(v): 1 for none.
    float passed;
    // 1 over 1 - m, for a dielectric's base.
    float base;
    float roughness;
    // Unit, and unit across it, toward the view.
    float3 normal;
    float3 across;
    // Its cosine's matrix, the first and last entries of M's inverse's first row, whose other
    // diagonal entries are the first and 1.
    float2 cosine;
};

// No sheen: it reflects nothing, and passes all.
Sheen no_sheen() {
    Sheen sheen = {};
    sheen.passed = 1.0;
    return sheen;
}

// E, a white sheen's albedo toward a way at a cosine of `mu` to its normal, from GGX's tables
// `tables`: linear in both, as Cycles reads it.
float sheen_albedo(float mu, float roughness, float* tables) {
    return read_table(tables, SHEEN_LTC_FIRST + 2 * 1024, 32, mu, roughness);
}

// The sheen of `color` and `roughness` over a material about unit `normal`, seen from `view`, whose
// dielectric is of IOR `eta` and `below_roughness`. `tables`: GGX's.
Sheen sheen_of(float3 color, float roughness, float3 normal, float3 view, float eta,
               float below_roughness, float* tables) {
    Sheen sheen = no_sheen();
    float mu = dot(normal, view);
    float2 cosine = float2(read_table(tables, SHEEN_LTC_FIRST, 32, mu, roughness),
                           read_table(tables, SHEEN_LTC_FIRST + 1024, 32, mu, roughness));
    float albedo = sheen_albedo(mu, roughness, tables);
    float strongest = max(color.r, max(color.g, color.b));
    // Cycles' own bounds, below which the smoothest sheens' cosines are no lobe.
    if (!(strongest > 0.0) || cosine.x < 1e-5 || albedo < 1e-5) {
        return sheen;
    }
    sheen.color = color * albedo;
    sheen.strongest = strongest;
    sheen.passed = 1.0 - strongest * albedo;
    sheen.roughness = roughness;
    sheen.normal = normal;
    float3 beside = cross(normal, view);
    float length2 = dot(beside, beside);
    float3 unused;
    if (length2 > 1e-12) {
        sheen.across = cross(beside * rsqrt(length2), normal);
    } else {
        basis(normal, sheen.across, unused);
    }
    sheen.cosine = cosine;
    float slices =
        min(sqrt(abs((eta - 1.0) / (eta + 1.0))) * (31.0 / 3.0), float(LAYER_IORS - 1));
    uint slice = min(uint(slices), LAYER_IORS - 1);
    uint next = min(slice + 1, LAYER_IORS - 1);
    float x = layer_axis(below_roughness);
    float mean = lerp(read_table(tables, SHEEN_BASE_FIRST + slice * 1024, 32, x, roughness),
                      read_table(tables, SHEEN_BASE_FIRST + next * 1024, 32, x, roughness),
                      slices - float(slice));
    sheen.base = 1.0 / (1.0 - strongest * mean);
    return sheen;
}

// What `sheen` keeps, T(v, l), of what lies below it reflects toward the view from a way at a
// cosine of `n_dot_l` to its normal: of GGX in `x`, and in `y` of a dielectric's base, or of any
// other if not `bare`.
float2 sheen_through(Sheen sheen, float n_dot_l, bool bare, float* tables) {
    float passed = 1.0 - sheen.strongest * sheen_albedo(n_dot_l, sheen.roughness, tables);
    float least = min(sheen.passed, passed);
    return float2(least, bare ? sheen.passed * passed * sheen.base : least);
}

// How much of what `sheen` reflects comes from each unit of solid angle about `way`, times that
// way's cosine: its cosine's density, which adds to 1 over the ways above its normal.
float sheen_density(Sheen sheen, float3 way) {
    float3 l = float3(dot(way, sheen.across), dot(way, cross(sheen.normal, sheen.across)),
                      dot(way, sheen.normal));
    if (!(l.z > 0.0)) {
        return 0.0;
    }
    float x = sheen.cosine.x * l.x + sheen.cosine.y * l.z;
    float y = sheen.cosine.x * l.y;
    float stretched = sheen.cosine.x / (x * x + y * y + l.z * l.z);
    return l.z * stretched * stretched / PI;
}

// A way in the world of density `sheen_density`, drawn by `u`: a cosine's, by the matrix.
float3 sheen_way(Sheen sheen, float2 u) {
    float r = sqrt(u.x);
    float phi = 2.0 * PI * u.y;
    float z = sqrt(1.0 - u.x);
    float3 l = normalize(float3(r * cos(phi) - z * sheen.cosine.y, r * sin(phi),
                                z * sheen.cosine.x));
    return sheen.across * l.x + cross(sheen.normal, sheen.across) * l.y + sheen.normal * l.z;
}
