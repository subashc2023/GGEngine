// A metallic-roughness material's dielectric as the raster and paths traced shade it: a coat over a
// Lambertian base. Included where it's used, after ggx_albedo.slang, never compiled alone.
//
// - The coat is Cycles' Principled BSDF's specular. The dielectric is Blender's glTF importer's:
//   the material's IOR (KHR_materials_ior), and Specular IOR Level half its specular factor
//   (KHR_materials_specular). So F0 is the IOR's times the factor, and the IOR is that F0's
//   (`dielectric_of`). The specular color, the importer's Specular Tint, colors F0 alone, in the
//   paths' shader only (`CoatColor`).
//   - Its Fresnel is the dielectric's own, unpolarized, remapped between the colored F0 and 1:
//     Cycles' generalized Schlick of a negative exponent (`dielectric_fresnel`).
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

// What a coat reflects by color: linear RGB in trace.slang, which defines `COLORED_COATS`. In the
// raster it's one number, for white light and white coats: RGB cost every dielectric it drew.
#if defined(COLORED_COATS)
typealias CoatColor = float3;
#else
typealias CoatColor = float;
#endif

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

// What a thin wall of glass reflects and lets through of light at a cosine of `c` to its normal:
// OpenPBR's thin-walled dielectric, as Cycles' `bsdf_thin_glass_fresnel` sums it.
// - Each of its faces is a dielectric's of IOR `ior`, and light crossing between them keeps `color`
//   of itself head-on, that to the power of 1 over its cosine inside (Beer and Lambert's law).
// - It sums the light that bounces between the faces: it lets through t' = c t² / (1 - (c r)²) and
//   reflects r + t' c r, c the color crossed, r a face's Fresnel and t 1 less it.
// - A clear pane of IOR 1.5 lets through (1 - r) / (1 + r) head-on, 92.3%, and reflects 7.7%.
void slab(float c, float ior, float3 color, out float3 reflected, out float3 passed) {
    float fresnel = fresnel_dielectric(c, ior);
    // The cosine inside, squared: 0 or less past total internal reflection, which only an IOR
    // below 1 reaches.
    float inside2 = 1.0 - (1.0 - c * c) / (ior * ior);
    float3 crossed = inside2 > 0.0 ? pow(saturate(color), 1.0 / sqrt(inside2)) : float3(0.0);
    float3 kept = crossed * fresnel;
    float3 lost = 1.0 - kept * kept;
    passed = select(lost > 0.0, crossed * (1.0 - fresnel) * (1.0 - fresnel) / lost, 0.0);
    reflected = fresnel + passed * kept;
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
    // What it reflects head-on, and what a dielectric of its IOR does, from which its own Fresnel is
    // remapped. They differ only by rounding, unless it's `colored`.
    CoatColor f0;
    float f0_real;
    // Whether its specular color isn't white: never where `COLORED_COATS` isn't defined.
    bool colored;
};

// How many slices of z the coat's tables hold, and where they and their means start in the buffer
// of GGX's tables, after ggx_albedo.slang's: src/ggx_coat.rs's `COAT_SLICES`, and its `GGX_COAT`,
// `GGX_COAT_MEAN` then `GGX_COAT_RISE_MEANS`, as `CoatTables` writes them.
static const uint COAT_SLICES = 22;
static const uint COAT_FIRST = GGX_TABLES_END;
static const uint COAT_MEAN_FIRST = COAT_FIRST + COAT_SLICES * 1024;
static const uint COAT_RISE_FIRST = COAT_MEAN_FIRST + COAT_SLICES * 32;
static const uint COAT_TABLES_END = COAT_RISE_FIRST + 2 * COAT_SLICES * 32;

// The IOR of the coat's tables' last slice, z of 21 / 31: 1402 / 520.
static const float COAT_MOST_IOR = 2.6961538;

// The dielectric of a metallic-roughness material of specular factor `factor`, IOR `ior` and
// specular color `color`, as the Principled BSDF makes it of that IOR, Specular IOR Level `factor`
// / 2 and Specular Tint `color`: F0 times twice the level, and the IOR of that F0, unless the
// level is 0.5. A factor of 0 gives IOR 1. An IOR past the coat's tables is kept to their last.
Dielectric dielectric_of(float factor, float ior, float3 color) {
    Dielectric dielectric;
    float f0 = f0_of(ior);
    float eta = ior;
    float level = max(0.5 * factor, 0.0);
    if (level != 0.5) {
        f0 *= 2.0 * level;
        eta = ior_of(f0);
    }
    if (eta > COAT_MOST_IOR) {
        eta = COAT_MOST_IOR;
        f0 = f0_of(eta);
    }
    dielectric.eta = eta;
    dielectric.f0_real = f0_of(eta);
#if defined(COLORED_COATS)
    dielectric.f0 = saturate(f0 * color);
    dielectric.colored = any(color != 1.0);
#else
    dielectric.f0 = saturate(f0);
    dielectric.colored = false;
#endif
    return dielectric;
}

// How far `dielectric`'s Fresnel rises from head-on to 1 at a cosine of `c`, 0 to 1.
float dielectric_rise(Dielectric dielectric, float c) {
    float real = fresnel_dielectric(c, dielectric.eta);
    return saturate((real - dielectric.f0_real) / (1.0 - dielectric.f0_real));
}

// `dielectric`'s Fresnel at a cosine of `c` between the way in and the microsurface's normal: the
// dielectric's own, remapped from `f0_real` to 1 onto `f0` to 1. Cycles'
// `generalized_schlick_fresnel` of a negative exponent.
CoatColor dielectric_fresnel(Dielectric dielectric, float c) {
    return lerp(dielectric.f0, CoatColor(1.0), CoatColor(dielectric_rise(dielectric, c)));
}

// The mean of the Fresnel of a dielectric of IOR `eta` over the ways in, cosine-weighted, at 1 and
// above: Kulla and Conty's fit ("Revisiting Physically Based Shading at Imageworks", 2017), Cycles'
// `fresnel_dielectric_Fss`.
float fresnel_dielectric_mean(float eta) {
    return (eta - 1.0) / (4.08567 + 1.00071 * eta);
}

// What light scattered again by a microsurface of mean albedo `mean` keeps of its color, off
// `dielectric` reflecting `f0` head-on: Fresnel's mean, that of `dielectric_fresnel`, summed over
// every scattering, which Cycles' `bsdf_microfacet_setup_fresnel_generalized_schlick` remaps as it
// remaps Fresnel.
CoatColor dielectric_bounced(Dielectric dielectric, CoatColor f0, float mean) {
    float real = fresnel_dielectric_mean(dielectric.eta);
    float s = saturate((real - dielectric.f0_real) / (1.0 - dielectric.f0_real));
    CoatColor fresnel = lerp(f0, CoatColor(1.0), CoatColor(s));
    return fresnel * mean / (1.0 - fresnel * (1.0 - mean));
}

// What `dielectric`'s GGX scatters past its first scattering, over what it scatters once, seen at a
// cosine of `mu`, of `roughness`, from GGX's tables `tables`: as ggx_albedo.slang's
// `scattered_again` has a metal's. `albedo`: GGX's there, of Fresnel 1.
CoatColor dielectric_again(Dielectric dielectric, float mu, float roughness, float* tables,
                           out float albedo) {
    albedo = ggx_albedo(mu, roughness, tables);
    float mean = ggx_mean_albedo(roughness, tables);
    return dielectric_bounced(dielectric, dielectric.f0, mean) * ((1.0 - albedo) / albedo);
}

// The coat's slice of z for IOR `eta`, kept to its tables' last: the slice below, and the fraction
// of the way to the next.
float coat_slice(float eta, out uint slice) {
    float z = min(sqrt(abs((eta - 1.0) / (eta + 1.0))) * 31.0, float(COAT_SLICES - 1));
    slice = min(uint(z), COAT_SLICES - 1);
    return z - float(slice);
}

// Row `row` of a table of the coat's slices' means, `first` where it starts in `coat`: linear in
// roughness, and in z by `t` from `slice` to the next.
float read_coat_mean(float* coat, uint first, uint slice, float t, float roughness) {
    float low = read_table(coat, first + slice * 32, 1, roughness, 0.0);
    uint next = min(slice + 1, COAT_SLICES - 1);
    return lerp(low, read_table(coat, first + next * 32, 1, roughness, 0.0), t);
}

// What `dielectric`'s coat of `roughness` reflects of light from a way at a cosine of `mu`, its
// albedo there: its GGX's single scattering from `coat`'s `GGX_COAT`, linear in mu's square root,
// in roughness and in z between its entries, scaled by 1 more than `again`, its `dielectric_again`
// there, which found `albedo`. A colored one's scattering is GGX's `albedo` times F0, and the rest
// of the table's by Fresnel's rise. 0 where it reflects nothing.
CoatColor coat_albedo(Dielectric dielectric, CoatColor again, float albedo, float mu,
                      float roughness, float* coat) {
    if (dielectric.eta == 1.0) {
        return CoatColor(0.0);
    }
    uint slice;
    float t = coat_slice(dielectric.eta, slice);
    float y = sqrt(saturate(mu));
    float low = read_table(coat, COAT_FIRST + slice * 1024, 32, roughness, y);
    uint next = min(slice + 1, COAT_SLICES - 1);
    float high = read_table(coat, COAT_FIRST + next * 1024, 32, roughness, y);
    float once = lerp(low, high, t);
    if (!dielectric.colored) {
        return (1.0 + again) * once;
    }
    float rise = (once - dielectric.f0_real * albedo) / (1.0 - dielectric.f0_real);
    return (1.0 + again) * lerp(CoatColor(rise), CoatColor(albedo), dielectric.f0);
}

// `coat_albedo` scaled by its own `dielectric_again`, both at a cosine of `mu`: the coat's albedo
// for a way that nothing else at the point reads it at, such as a light's. 0 where it reflects
// nothing.
CoatColor coat_albedo_at(Dielectric dielectric, float mu, float roughness, float* coat) {
    if (dielectric.eta == 1.0) {
        return CoatColor(0.0);
    }
    float albedo;
    CoatColor again = dielectric_again(dielectric, mu, roughness, coat, albedo);
    return coat_albedo(dielectric, again, albedo, mu, roughness, coat);
}

// `coat_albedo`'s mean over the ways in, cosine-weighted, of `dielectric` reflecting `f0` head-on,
// GGX's `mean` albedo, and `GGX_COAT_RISE_MEANS`' two, of Fresnel's rise and of it over GGX's
// albedo.
CoatColor colored_coat_mean(Dielectric dielectric, CoatColor f0, float mean, float2 rises) {
    CoatColor bounced = dielectric_bounced(dielectric, f0, mean);
    return lerp(lerp(CoatColor(rises.x), CoatColor(mean), f0),
                lerp(CoatColor(rises.y), CoatColor(1.0), f0), bounced);
}

// `coat_albedo`'s mean over the ways in, cosine-weighted: `coat`'s `GGX_COAT_MEAN`, linear in
// roughness and z between its entries, and for a colored one what its color changes it by. 0 where
// it reflects nothing.
CoatColor coat_mean(Dielectric dielectric, float roughness, float* coat) {
    if (dielectric.eta == 1.0) {
        return CoatColor(0.0);
    }
    uint slice;
    float t = coat_slice(dielectric.eta, slice);
    float own = read_coat_mean(coat, COAT_MEAN_FIRST, slice, t, roughness);
    if (!dielectric.colored) {
        return CoatColor(own);
    }
    float mean = ggx_mean_albedo(roughness, coat);
    float2 rises = float2(
        read_coat_mean(coat, COAT_RISE_FIRST, slice, t, roughness),
        read_coat_mean(coat, COAT_RISE_FIRST + COAT_SLICES * 32, slice, t, roughness));
    return own + colored_coat_mean(dielectric, dielectric.f0, mean, rises)
        - colored_coat_mean(dielectric, CoatColor(dielectric.f0_real), mean, rises);
}
