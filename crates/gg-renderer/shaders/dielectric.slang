// A metallic-roughness material's dielectric as the raster and paths traced shade it: a coat over a
// Lambertian base. Included where it's used, after ggx_albedo.slang, never compiled alone.
//
// - The coat is Cycles' Principled BSDF's specular. The dielectric is Blender's glTF importer's:
//   IOR 1.5, glTF's, and Specular IOR Level half the material's specular factor
//   (KHR_materials_specular). So F0 is 0.04 times the factor, and the IOR is that F0's
//   (`dielectric_of`).
//   - Its Fresnel is the dielectric's own, unpolarized, remapped between F0 and 1: Cycles'
//     generalized Schlick of a negative exponent (`dielectric_fresnel`).
//   - Its light scattered more than once scales its GGX, as Cycles'
//     `microfacet_ggx_preserve_energy` scales a metal's, with the dielectric's mean Fresnel
//     (`dielectric_again`).
// - The base is Lambertian, below the coat with nothing between, the light that bounces between
//   them summed. The coat lets each way through what it doesn't reflect, 1 less its albedo A
//   (`coat_albedo`), and the base gives off the same light each way. So the series sums in closed
//   form. Of base color b, glTF's, the albedo seen through the coat:
//   f(wi, wo) = b (1 - A(wi)) (1 - A(wo)) / (π (1 - Ā)), Ā A's mean (`coat_mean`).
//   - It's reciprocal. Of white, with the coat's light, it reflects all of a white sky seen from
//     any way. Lit from any way, it reflects all within 0.25%: the coat isn't reciprocal, as
//     Multiscatter GGX scales it by the view.
//   - It needs no albedo of the base's own: that's b η² / ((1 - Ā)(1 - b) + b η²), η the coat's
//     IOR.
//   - It's exact where the coat is reciprocal and loses nothing. tests/coat.rs holds it there to
//     Heitz et al.'s random walk on the coat's microsurface over a Lambertian base, in f64.
// - The coat's albedo A is its GGX's single scattering, `GGX_COAT` (src/ggx_coat.rs), scaled as
//   its Multiscatter GGX scales it.
//
// The Principled BSDF's functions are Cycles' (intern/cycles/kernel/closure/bsdf_microfacet.h and
// bsdf_util.h, intern/cycles/kernel/svm/closure.h), as Blender 5.3 has them.

#pragma once

// The share of light a dielectric of relative IOR `eta` reflects at a cosine of `c` to the normal,
// unpolarized: Cycles' `fresnel_dielectric`, the mean of each polarization's share. 1 past total
// internal reflection.
float fresnel_dielectric(float c, float eta) {
    float eta_cos_t_sq = eta * eta - (1.0 - c * c);
    if (eta_cos_t_sq <= 0.0) {
        return 1.0;
    }
    c = abs(c);
    // The refracted way's cosine to the normal, on the far side.
    float cos_t = -sqrt(eta_cos_t_sq) / eta;
    float r_s = (c + eta * cos_t) / (c - eta * cos_t);
    float r_p = (cos_t + eta * c) / (eta * c - cos_t);
    return 0.5 * (r_s * r_s + r_p * r_p);
}

// What a dielectric of IOR `ior` reflects head-on: Cycles' `F0_from_ior`.
float f0_of(float ior) {
    float r = (ior - 1.0) / (ior + 1.0);
    return r * r;
}

// The IOR of a dielectric that reflects `f0` head-on, `f0` kept to 0.99 at most: Cycles'
// `ior_from_F0`.
float ior_of(float f0) {
    float root = sqrt(clamp(f0, 0.0, 0.99));
    return (1.0 + root) / (1.0 - root);
}

// A dielectric's Fresnel, as the Principled BSDF's specular takes it.
struct Dielectric {
    // Its IOR: 1 where it reflects nothing, which the Principled BSDF leaves out.
    float eta;
    // What it reflects head-on, and what a dielectric of its IOR does, from which its own
    // Fresnel is remapped. They differ only by rounding.
    float f0;
    float f0_real;
};

// The dielectric of a metallic-roughness material of specular factor `factor`, as the Principled
// BSDF makes it of IOR 1.5 and Specular IOR Level `factor` / 2: F0 times twice the level, and the
// IOR of that F0, unless the level is 0.5. A factor of 0 gives IOR 1.
Dielectric dielectric_of(float factor) {
    Dielectric dielectric;
    float f0 = f0_of(1.5);
    float eta = 1.5;
    float level = max(0.5 * factor, 0.0);
    if (level != 0.5) {
        f0 *= 2.0 * level;
        eta = ior_of(f0);
    }
    dielectric.eta = eta;
    dielectric.f0 = saturate(f0);
    dielectric.f0_real = f0_of(eta);
    return dielectric;
}

// `dielectric`'s Fresnel at a cosine of `c` between the way in and the microsurface's normal: the
// dielectric's own, remapped from `f0_real` to 1 onto `f0` to 1. Cycles'
// `generalized_schlick_fresnel` of a negative exponent.
float dielectric_fresnel(Dielectric dielectric, float c) {
    float real = fresnel_dielectric(c, dielectric.eta);
    float s = saturate((real - dielectric.f0_real) / (1.0 - dielectric.f0_real));
    return lerp(dielectric.f0, 1.0, s);
}

// The mean of the Fresnel of a dielectric of IOR `eta` over the ways in, cosine-weighted, at 1 and
// above: Kulla and Conty's fit ("Revisiting Physically Based Shading at Imageworks", 2017), Cycles'
// `fresnel_dielectric_Fss`.
float fresnel_dielectric_mean(float eta) {
    return (eta - 1.0) / (4.08567 + 1.00071 * eta);
}

// What `dielectric`'s GGX scatters past its first scattering, over what it scatters once, seen at a
// cosine of `mu`, of `roughness`: as ggx_albedo.slang's `scattered_again` has a metal's, with
// Fresnel's mean that of `dielectric_fresnel`, which Cycles'
// `bsdf_microfacet_setup_fresnel_generalized_schlick` remaps as it remaps Fresnel.
float dielectric_again(Dielectric dielectric, float mu, float roughness) {
    float albedo = ggx_albedo(mu, roughness);
    float mean = ggx_mean_albedo(roughness);
    float real = fresnel_dielectric_mean(dielectric.eta);
    float s = saturate((real - dielectric.f0_real) / (1.0 - dielectric.f0_real));
    float fresnel = lerp(dielectric.f0, 1.0, s);
    float tinted = fresnel * mean / (1.0 - fresnel * (1.0 - mean));
    return tinted * ((1.0 - albedo) / albedo);
}

// How many slices of z the coat's tables hold, and where its means start in them: src/ggx_coat.rs's
// `COAT_SLICES`, and its `GGX_COAT` then `GGX_COAT_MEAN`, as the tracer's tables hold them.
static const uint COAT_SLICES = 15;
static const uint COAT_MEAN_FIRST = COAT_SLICES * 1024;

// `table`'s `rows` rows of 32 entries from `first`, at `x` across and `y` down, 0 to 1 each, linear
// between its entries: Cycles' `lookup_table_read_2D`.
float read_table(float* table, uint first, uint rows, float x, float y) {
    float down = saturate(y) * float(rows - 1);
    uint row = min(uint(down), rows - 1);
    uint next_row = min(row + 1, rows - 1);
    float across = saturate(x) * 31.0;
    uint column = min(uint(across), 31);
    uint next_column = min(column + 1, 31);
    float t = across - float(column);
    float low = lerp(table[first + row * 32 + column], table[first + row * 32 + next_column], t);
    float high = lerp(table[first + next_row * 32 + column],
                      table[first + next_row * 32 + next_column], t);
    return lerp(low, high, down - float(row));
}

// The coat's slice of z for IOR `eta`, kept to its tables' last: the slice below, and the fraction
// of the way to the next.
float coat_slice(float eta, out uint slice) {
    float z = min(sqrt(abs((eta - 1.0) / (eta + 1.0))) * 31.0, float(COAT_SLICES - 1));
    slice = min(uint(z), COAT_SLICES - 1);
    return z - float(slice);
}

// What `dielectric`'s coat of `roughness` reflects of light from a way at a cosine of `mu`, its
// albedo there: its GGX's single scattering from `coat`'s `GGX_COAT`, linear in mu's square root,
// in roughness and in z between its entries, scaled by 1 more than `again`, its `dielectric_again`
// there. 0 where it reflects nothing.
float coat_albedo(Dielectric dielectric, float again, float mu, float roughness, float* coat) {
    if (dielectric.eta == 1.0) {
        return 0.0;
    }
    uint slice;
    float t = coat_slice(dielectric.eta, slice);
    float y = sqrt(saturate(mu));
    float low = read_table(coat, slice * 1024, 32, roughness, y);
    float high = read_table(coat, min(slice + 1, COAT_SLICES - 1) * 1024, 32, roughness, y);
    return (1.0 + again) * lerp(low, high, t);
}

// `coat_albedo` scaled by its own `dielectric_again`, both at a cosine of `mu`: the coat's albedo
// for a way that nothing else at the point reads it at, such as a light's. 0 where it reflects
// nothing.
float coat_albedo_at(Dielectric dielectric, float mu, float roughness, float* coat) {
    if (dielectric.eta == 1.0) {
        return 0.0;
    }
    float again = dielectric_again(dielectric, mu, roughness);
    return coat_albedo(dielectric, again, mu, roughness, coat);
}

// `coat_albedo`'s mean over the ways in, cosine-weighted: `coat`'s `GGX_COAT_MEAN`, linear in
// roughness and z between its entries. 0 where it reflects nothing.
float coat_mean(Dielectric dielectric, float roughness, float* coat) {
    if (dielectric.eta == 1.0) {
        return 0.0;
    }
    uint slice;
    float t = coat_slice(dielectric.eta, slice);
    float low = read_table(coat, COAT_MEAN_FIRST + slice * 32, 1, roughness, 0.0);
    uint next = min(slice + 1, COAT_SLICES - 1);
    float high = read_table(coat, COAT_MEAN_FIRST + next * 32, 1, roughness, 0.0);
    return lerp(low, high, t);
}
