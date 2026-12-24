// A clearcoat (KHR_materials_clearcoat) over the whole of the material below it, metal, dielectric
// or both, as paths traced layer it. Included where it's used, after dielectric.slang, never
// compiled alone.
//
// - The clearcoat is Cycles' Principled BSDF's Coat, white: GGX of IOR 1.5's Fresnel, its light
//   scattered more than once added as Multiscatter GGX adds it, as dielectric.slang's coat of IOR
//   1.5 has it. What it passes at a cosine to its normal, p, is 1 less its albedo there
//   (`clearcoat_passed`).
// - Its factor is the share of the surface it covers. So a point is a mix of the material bare and
//   coated whole, as OpenPBR has it, and everything below is for a clearcoat over all of it.
// - Below it, a lobe keeps T(v, l) of what it reflects from l toward v, whose mean over a white lobe
//   is p(v). So a white material below reflects all that the clearcoat leaves of a white sky. The
//   base color is the albedo seen through the clearcoat, as Cycles and glTF take it: light between
//   the layers doesn't darken it.
//   - Of GGX, T is p(v) p(l) / (H(v) H(l)), H from `LAYER_SPECULAR` (src/ggx_layers.rs), solved for a
//     white lobe. The dielectric's own specular takes it too. Its Fresnel leans its lobe toward
//     grazing, where less passes, so a coated white dielectric loses up to 1.8% of a white sky.
//   - Of a dielectric's Lambertian base, T is p(v) p(l) / (1 - Ā), Ā the mean of the clearcoat's
//     albedo over the ways the dielectric's own coat passes, from `LAYER_BASE`: dielectric.slang's
//     sum again, over both coats.
// - T is the same either way where the layers share a normal, so they're reciprocal there.
// - A normal map may turn one layer from the other. Then p(v) takes the clearcoat's normal, and p(l)
//   and H the normal of what's below. So the mean of T is still what passes the clearcoat toward the
//   view, and the layers reflect no more than they're lit by, seen from any way. By the clearcoat's
//   normal throughout, they'd show up to a quarter too much, or lose what leaves below its horizon.
// - The Principled BSDF scales all below by 1 less its estimate of the clearcoat's albedo toward the
//   view alone, so it isn't reciprocal: light from a glancing way, which the clearcoat mostly
//   reflects, reaches a view from above as if all of it passed.
// - src/ggx_layers/tests.rs holds these layers to white skies and to both ways, in f64.

#pragma once

// How many cosines the clearcoat's table holds, how many of its roughnesses and IORs of the
// dielectric below the others do, and where they start in the buffer of GGX's tables, after the
// coat's: src/ggx_layers.rs's `LAYER_PASSED_ROWS`, `LAYER_COATS`, `LAYER_IORS`, and its
// `LAYER_PASSED`, `LAYER_SPECULAR` then `LAYER_BASE`, as `CoatTables` writes them.
static const uint LAYER_PASSED_ROWS = 64;
static const uint LAYER_COATS = 16;
static const uint LAYER_IORS = 8;
static const uint LAYER_PASSED_FIRST = COAT_TABLES_END;
static const uint LAYER_SPECULAR_FIRST = LAYER_PASSED_FIRST + LAYER_PASSED_ROWS * 32;
static const uint LAYER_BASE_FIRST = LAYER_SPECULAR_FIRST + LAYER_COATS * 1024;
static const uint LAYER_TABLES_END = LAYER_BASE_FIRST + LAYER_IORS * LAYER_COATS * 32;

// A point's clearcoat (`clearcoat_of`).
struct Clearcoat {
    // The share of the surface it covers: 0 for none, and nothing else then holds.
    float weight;
    // Unit, and the view's cosine to it: 0 where it faces away, and the clearcoat reflects nothing.
    float3 normal;
    float n_dot_v;
    // GGX's, alpha's square root.
    float roughness;
    // What it passes toward the view, p(v).
    float passed;
    // T's part that the view sets: p(v) / H(v) of GGX below it in `x`, and p(v) / (1 - Ā) of a
    // dielectric's base in `y`.
    float2 toward_view;
};

// `coat`'s roughness to the fourth power, as GGX takes it.
float clearcoat_alpha2(Clearcoat coat) {
    float alpha = coat.roughness * coat.roughness;
    return alpha * alpha;
}

// The clearcoat's dielectric, of IOR 1.5.
Dielectric clearcoat_dielectric() {
    Dielectric dielectric;
    dielectric.eta = 1.5;
    dielectric.f0 = CoatColor(0.04);
    dielectric.f0_real = 0.04;
    dielectric.colored = false;
    return dielectric;
}

// Where `roughness` is along the layers' tables, 0 to 1: they hold 0.045 + 0.955 x², from shading's
// least.
float layer_axis(float roughness) {
    return sqrt(saturate((roughness - LEAST_ROUGHNESS) / (1.0 - LEAST_ROUGHNESS)));
}

// What a clearcoat of `roughness` passes, p, of light at a cosine of `mu` to its normal, from GGX's
// tables `tables`: `LAYER_PASSED`, linear in each between its entries.
float clearcoat_passed(float mu, float roughness, float* tables) {
    return read_table(tables, LAYER_PASSED_FIRST, LAYER_PASSED_ROWS, layer_axis(roughness),
                      sqrt(saturate(mu)));
}

// `LAYER_SPECULAR`, H, from GGX's tables `tables`, under a clearcoat of `coat_roughness`, of GGX of
// `roughness` seen or lit at a cosine of `mu`: linear in each between its entries.
float layer_specular(float mu, float roughness, float coat_roughness, float* tables) {
    float slices = layer_axis(coat_roughness) * float(LAYER_COATS - 1);
    uint slice = min(uint(slices), LAYER_COATS - 1);
    uint next = min(slice + 1, LAYER_COATS - 1);
    float x = layer_axis(roughness);
    float y = sqrt(saturate(mu));
    return lerp(read_table(tables, LAYER_SPECULAR_FIRST + slice * 1024, 32, x, y),
                read_table(tables, LAYER_SPECULAR_FIRST + next * 1024, 32, x, y),
                slices - float(slice));
}

// `LAYER_BASE` from GGX's tables `tables`, under a clearcoat of `coat_roughness`, of the base of a
// dielectric of IOR `eta` and `roughness`: linear in each between its entries.
float layer_base(float eta, float roughness, float coat_roughness, float* tables) {
    float slices =
        min(sqrt(abs((eta - 1.0) / (eta + 1.0))) * (31.0 / 3.0), float(LAYER_IORS - 1));
    uint slice = min(uint(slices), LAYER_IORS - 1);
    uint next = min(slice + 1, LAYER_IORS - 1);
    float x = layer_axis(roughness);
    float y = layer_axis(coat_roughness);
    return lerp(read_table(tables, LAYER_BASE_FIRST + slice * LAYER_COATS * 32, LAYER_COATS, x, y),
                read_table(tables, LAYER_BASE_FIRST + next * LAYER_COATS * 32, LAYER_COATS, x, y),
                slices - float(slice));
}

// The clearcoat of `roughness` that covers `weight` of a point, about unit `normal` at a cosine of
// `n_dot_v` to the view, over a material of `below_roughness`, its dielectric of IOR `eta`, whose
// own normal is at a cosine of `below_n_dot_v` to the view. `tables`: GGX's.
Clearcoat clearcoat_of(float weight, float3 normal, float n_dot_v, float roughness,
                       float below_n_dot_v, float below_roughness, float eta, float* tables) {
    Clearcoat coat;
    coat.weight = weight;
    coat.normal = normal;
    coat.n_dot_v = n_dot_v;
    coat.roughness = roughness;
    coat.passed = clearcoat_passed(n_dot_v, roughness, tables);
    coat.toward_view = coat.passed
        / float2(layer_specular(below_n_dot_v, below_roughness, roughness, tables),
                 1.0 - layer_base(eta, below_roughness, roughness, tables));
    return coat;
}

// What `coat` keeps, T(v, l), of what lies below it reflects toward the view from a way at a cosine
// of `n_dot_l`, above 0, to the normal of what's below, of `roughness`: of GGX in `x`, and of a
// dielectric's base in `y`. All of it where the clearcoat doesn't cover.
float2 clearcoat_through(Clearcoat coat, float n_dot_l, float roughness, float* tables) {
    float2 kept = coat.toward_view * clearcoat_passed(n_dot_l, coat.roughness, tables);
    kept.x /= layer_specular(n_dot_l, roughness, coat.roughness, tables);
    return lerp(float2(1.0), kept, coat.weight);
}

// What `coat` itself reflects toward `view` of light from `to_light`, at a cosine of `n_dot_l` to
// its normal, above 0, per unit of that light, by its weight.
float clearcoat_reflected(Clearcoat coat, float3 view, float3 to_light, float n_dot_l,
                          float* tables) {
    Dielectric dielectric = clearcoat_dielectric();
    float unused;
    float again = dielectric_again(dielectric, coat.n_dot_v, coat.roughness, tables, unused).x;
    float v_dot_h;
    float once = ggx_reflected(coat.normal, view, coat.n_dot_v, clearcoat_alpha2(coat), to_light,
                               n_dot_l, v_dot_h);
    return coat.weight * (1.0 + again) * once * dielectric_fresnel(dielectric, v_dot_h).x;
}
