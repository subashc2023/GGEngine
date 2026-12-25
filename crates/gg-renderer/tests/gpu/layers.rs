//! What lies over a material in the raster, held to paths traced: clearcoats, cloth's sheen, a
//! dielectric's specular color, and the light a leaf lets through.

use std::path::Path;
use std::sync::atomic::Ordering;

use gg_core::math::{self, DVec3, Mat4, Quat, Vec3, Vec4};
use gg_renderer::{
    AlphaMode, Antialiasing, Clearcoat, Draws, Map, Material, MeshDraw, Projection, Reflections,
    RenderData, RenderLight, RenderLightKind, Sampled, Sheen, SkyImage, Texels, Translucency,
    Viewpoint,
};

use crate::occlusion_reflections::{Strays, on_lavapipe};
use crate::path_tracing::{graded_sky, misses};
use crate::support::*;

/// The view's side, in pixels.
const SIDE: u32 = 240;
/// How far the eye is from the ball, a unit round, and half the view's angle.
const EYE: f32 = 5.0;
const HALF: f32 = 0.25;

/// What lights a [`Ball`].
#[derive(Clone, Copy, Debug, PartialEq)]
enum Lit {
    /// A lamp whose sphere has this radius, 0 for a point's.
    Lamp(f32),
    /// A sky, pale at the horizon over dark ground.
    Sky,
    /// That sky, and a bright block standing beside the ball, which reflects it.
    Block,
    /// No light but a curtain's beside the ball, which reflects it: a lamp's behind the curtain.
    Curtain,
}

/// A ball of paint: a red dielectric's, or a metal's, by default under a lamp, drawn under TAA with
/// its reflections traced through the scene.
#[derive(Clone, Copy, Debug)]
struct Ball {
    metal: bool,
    roughness: f32,
    /// Its clearcoat's roughness, or 0 for none.
    coat: f32,
    /// Its sheen's color and roughness, black for none.
    sheen: (Vec3, f32),
    /// Its dielectric's specular color, and its specular factor.
    specular: Vec3,
    factor: f32,
    lit: Lit,
    taa: bool,
    /// The paint is bumpy, by its normals, under a smooth clearcoat, as flakes are.
    bumps: bool,
    /// It blends, covering all.
    blends: bool,
    /// Light it gives off, below its clearcoat.
    glow: f32,
    /// Drawn by meshlets into the visibility buffer, not forward.
    meshlets: bool,
    /// A leaf in its place, green, which lets through this share of its diffuse light: a flat
    /// square, turned from the view, its lamp behind it and casting shadows. 0 for a ball.
    through: f32,
}

impl Default for Ball {
    fn default() -> Self {
        Self {
            metal: false,
            roughness: 0.5,
            coat: 0.0,
            sheen: (Vec3::ZERO, 0.0),
            specular: Vec3::ONE,
            factor: 1.0,
            lit: Lit::Lamp(0.0),
            taa: true,
            bumps: false,
            blends: false,
            glow: 0.0,
            meshlets: false,
            through: 0.0,
        }
    }
}

impl Ball {
    fn material(&self, stores: &mut Stores) -> Material {
        let bumps = self.bumps.then(|| {
            // Each texel tilted its own way, up to 17 degrees across and along.
            let tilts = (0u32..256 * 256).flat_map(|i| {
                let mixed = (i ^ (i >> 7)).wrapping_mul(0x9E37_79B1);
                let mixed = (mixed ^ (mixed >> 15)).wrapping_mul(0x85EB_CA77);
                let tilt = |bits: u32| 90 + ((bits & 255) * 76 / 255) as u8;
                [tilt(mixed >> 24), tilt(mixed >> 8), 246, 255]
            });
            let tilts: Vec<u8> = tilts.collect();
            let map = Texels::Map(Map::Normal);
            Sampled::of((stores.textures.add("bumps", [256; 2], &tilts, map)).expect("a map"))
        });
        Material {
            base_color: if self.metal {
                Vec4::new(0.75, 0.6, 0.4, 1.0)
            } else {
                Vec4::new(0.55, 0.04, 0.03, 1.0)
            },
            double_sided: self.through > 0.0,
            translucency: (self.through > 0.0).then(|| Translucency {
                factor: self.through,
                color: Vec3::new(0.3, 0.6, 0.05),
                ..Translucency::default()
            }),
            workflow: metallic(f32::from(u8::from(self.metal)), self.roughness),
            specular: self.factor,
            specular_color: self.specular,
            normal_texture: bumps,
            emissive: Vec3::splat(self.glow),
            alpha: if self.blends {
                AlphaMode::Blend
            } else {
                AlphaMode::Opaque
            },
            clearcoat: (self.coat > 0.0).then(|| Clearcoat {
                factor: 1.0,
                roughness: self.coat,
                ..Clearcoat::default()
            }),
            sheen: (self.sheen.0 != Vec3::ZERO).then(|| Sheen {
                color: self.sheen.0,
                roughness: self.sheen.1,
                ..Sheen::default()
            }),
            ..Material::default()
        }
    }
}

/// How far the raster's light of `ball` is from the paths', by squares of 8 pixels of its middle 95
/// in 100, whose outline antialiasing mixes. `None` where nothing traces paths.
fn off(ball: Ball) -> Option<Strays> {
    const PATHS: u32 = 256;
    let mut renderer = tracing_renderer(SIDE, SIDE)?;
    renderer.read_light(true);
    let mut stores = Stores::default();
    let cut = CUT_MESHLETS.swap(ball.meshlets, Ordering::Relaxed);
    let round = sphere(&mut stores.meshes, 1.0, 96, 192);
    let flat = model_square(&mut stores.meshes);
    CUT_MESHLETS.store(cut, Ordering::Relaxed);
    let paint = ball.material(&mut stores);
    let paint = stores.materials.add(&paint);
    let mut draws = Draws::default();
    let leaf = ball.through > 0.0;
    let shape = if leaf { flat } else { round };
    let draw = MeshDraw::with_material(shape, paint, &stores.materials, &mut stores.shaders);
    let placed = if leaf {
        Mat4::from_scale_rotation_translation(
            Vec3::splat(2.6),
            Quat::from_rotation_y(0.4),
            Vec3::ZERO,
        )
    } else {
        Mat4::IDENTITY
    };
    draws.push_draw(placed, &draw, 1);
    if let Lit::Lamp(size) = ball.lit {
        stores.lights = vec![RenderLight {
            kind: RenderLightKind::Point,
            position: Vec3::new(1.5, 2.5, if leaf { -4.0 } else { 4.0 }),
            direction: Vec3::NEG_Y,
            color: Vec3::splat(40.0),
            range: None,
            shadow_distance: leaf.then_some(20.0),
            size,
        }];
    } else if ball.lit == Lit::Curtain {
        // Black: reflections are traced only under a sky.
        let texture = sky_texture(&mut stores.textures, [32, 16], |_, _| [0.0; 3]);
        stores.sky = Some(SkyImage {
            texture,
            luminance: 1.0,
            rotation: 0.0,
        });
        let square = model_square(&mut stores.meshes);
        let cloth = Material {
            base_color: Vec4::new(0.7, 0.6, 0.5, 1.0),
            workflow: metallic(0.0, 0.8),
            double_sided: true,
            translucency: Some(Translucency {
                color: Vec3::new(0.8, 0.5, 0.3),
                ..Translucency::default()
            }),
            ..Material::default()
        };
        let cloth = stores.materials.add(&cloth);
        let draw = MeshDraw::with_material(square, cloth, &stores.materials, &mut stores.shaders);
        // Facing the ball, out of the view.
        let to_ball = Vec3::new(-0.83, 0.0, -0.557);
        let hung = Vec3::new(2.4, 0.2, 1.6);
        let turned = Quat::from_rotation_arc(Vec3::Z, to_ball.normalize());
        let placed = Mat4::from_scale_rotation_translation(Vec3::splat(2.0), turned, hung);
        draws.push_draw(placed, &draw, 2);
        stores.lights = vec![RenderLight {
            kind: RenderLightKind::Point,
            position: hung - 1.5 * to_ball + Vec3::Y * 0.4,
            direction: Vec3::NEG_Y,
            color: Vec3::splat(40.0),
            range: None,
            shadow_distance: Some(20.0),
            size: 0.0,
        }];
    } else {
        stores.sky = Some(graded_sky(&mut stores.textures));
    }
    if ball.lit == Lit::Block {
        let square = model_square(&mut stores.meshes);
        let glowing = Material {
            unlit: true,
            double_sided: true,
            ..Material::default()
        };
        let glowing = stores.materials.add(&glowing);
        let draw = MeshDraw::with_material(square, glowing, &stores.materials, &mut stores.shaders);
        let standing = Mat4::from_scale_rotation_translation(
            Vec3::new(0.5, 2.0, 1.0),
            Quat::from_rotation_y(-0.9),
            Vec3::new(2.2, 0.2, 2.2),
        );
        draws.push_draw(standing, &draw, 2);
    }
    let viewport = filling([SIDE; 2]);
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, f64::from(EYE)),
        rotation: Quat::IDENTITY,
        projection: Projection::Perspective {
            fov: 2.0 * HALF,
            near: 0.1,
        },
    };
    settle(&mut renderer, &mut stores, viewport, viewpoint, &draws);
    let mut shown: [Vec<Vec3>; 2] = Default::default();
    let frames = if ball.taa { 100 } else { 2 };
    for frame in 0..frames {
        let data = RenderData {
            antialiasing: if ball.taa {
                Antialiasing::Taa
            } else {
                Antialiasing::None
            },
            reflections: Some(Reflections {
                ray_traced: true,
                ..Reflections::default()
            }),
            ..stores.data(viewport, viewpoint, &draws)
        };
        render_without_ui(&mut renderer, data);
        if frame + 2 >= frames {
            shown.swap(0, 1);
            shown[1] = light_read(&renderer);
        }
    }
    let view = (viewport, viewpoint, &draws);
    let paths = traced_light(&mut renderer, &mut stores, view, PATHS, 1);
    shut_down(renderer);
    let strays = Strays::of(&shown, &paths, [SIDE; 2], 8, |pixel| {
        let across = pixel.map(|at| (at as f32 + 0.5) / SIDE as f32 * 2.0 - 1.0);
        let [x, y] = across.map(|at| at * math::libm::tanf(HALF));
        let way = Vec3::new(x, -y, -1.0).normalize();
        let to = Vec3::new(0.0, 0.0, -EYE);
        (to - way * to.dot(way)).length() < 0.95
    });
    println!("{ball:?}: {strays}");
    let dump = Path::new(env!("CARGO_TARGET_TMPDIR")).join("layers");
    std::fs::create_dir_all(&dump).expect("the test's folder");
    let paint = if ball.metal { "metal" } else { "paint" };
    let lit = format!("{:?}", ball.lit).replace(['(', ')'], "");
    for (what, light) in [("raster", &shown[1]), ("paths", &paths)] {
        let name = format!("{paint}_{}_{lit}_{what}.pfm", ball.coat);
        write_pfm(&dump.join(name), [SIDE; 2], light);
    }
    Some(strays)
}

/// Holds each of `balls` to its most mean difference from the paths, and the most that 95 squares in
/// 100 may differ by: all of them, or the first alone on lavapipe.
fn hold(balls: &[(Ball, [f32; 2])]) {
    let mut missed = Vec::new();
    for (index, &(ball, [mean, most])) in balls.iter().enumerate() {
        if index > 0 && on_lavapipe() {
            break;
        }
        let Some(strays) = off(ball) else {
            return;
        };
        if misses(strays.mean, mean) || misses(strays.most, most) {
            missed.push(format!("{ball:?}: {strays}"));
        }
    }
    assert!(missed.is_empty(), "off the paths:\n{}", missed.join("\n"));
}

/// Clearcoats match paths traced.
///
/// Red paint and metal under a clearcoat of roughness 0.03 or 0.3 show the paths' light: under a
/// lamp, under a sky, and beside a block that the clearcoat reflects sharply, and the paint below it
/// not. The clearcoat's roughness and the paint's part, so their reflections share the pixels.
///
/// Then without TAA, whose sky is the split sum, under a lamp of a size, with a bumpy paint below a
/// smooth clearcoat, with one that blends, and with one that gives off light; a few by meshlets. And
/// over paint whose specular is off, where the clearcoat's rays have every pixel. A point's
/// highlight on the smoother clearcoat isn't held: the raster widens it where the ball's normal
/// turns across a pixel.
pub(crate) fn clearcoats_match_paths_traced() {
    let ball = |metal, coat, lit| Ball {
        metal,
        roughness: if metal { 0.45 } else { 0.5 },
        coat,
        lit,
        ..Ball::default()
    };
    let raw = |ball| Ball { taa: false, ..ball };
    let meshlets = |ball| Ball {
        meshlets: true,
        ..ball
    };
    hold(&[
        (meshlets(ball(true, 0.03, Lit::Block)), [0.014, 0.028]),
        (ball(true, 0.03, Lit::Block), [0.014, 0.028]),
        (ball(false, 0.03, Lit::Block), [0.021, 0.04]),
        (ball(true, 0.3, Lit::Block), [0.014, 0.028]),
        (ball(false, 0.3, Lit::Block), [0.021, 0.04]),
        (ball(true, 0.03, Lit::Sky), [0.014, 0.028]),
        (ball(false, 0.03, Lit::Sky), [0.016, 0.038]),
        (ball(true, 0.3, Lit::Sky), [0.014, 0.028]),
        (ball(false, 0.3, Lit::Sky), [0.016, 0.03]),
        (ball(true, 0.03, Lit::Lamp(0.4)), [0.009, 0.006]),
        (ball(false, 0.03, Lit::Lamp(0.4)), [0.012, 0.01]),
        (ball(true, 0.3, Lit::Lamp(0.0)), [0.005, 0.006]),
        (ball(false, 0.3, Lit::Lamp(0.0)), [0.005, 0.006]),
        (raw(ball(true, 0.03, Lit::Sky)), [0.028, 0.085]),
        (raw(ball(false, 0.03, Lit::Block)), [0.024, 0.05]),
        (raw(ball(false, 0.3, Lit::Lamp(0.4))), [0.003, 0.006]),
        (
            raw(meshlets(ball(false, 0.03, Lit::Lamp(0.4)))),
            [0.009, 0.009],
        ),
        (raw(ball(true, 0.3, Lit::Lamp(0.0))), [0.003, 0.005]),
        (
            Ball {
                bumps: true,
                ..ball(true, 0.03, Lit::Sky)
            },
            [0.021, 0.058],
        ),
        (
            Ball {
                blends: true,
                ..raw(ball(false, 0.3, Lit::Lamp(0.4)))
            },
            [0.003, 0.006],
        ),
        (
            Ball {
                glow: 0.5,
                ..ball(false, 0.3, Lit::Lamp(0.0))
            },
            [0.004, 0.005],
        ),
        (
            Ball {
                roughness: 0.15,
                factor: 0.0,
                ..ball(false, 0.3, Lit::Block)
            },
            [0.02, 0.034],
        ),
    ]);
}

/// A dielectric's specular color matches paths traced, which color what it reflects head-on: under a
/// lamp, under a sky, and beside a block it reflects, under a clearcoat too.
pub(crate) fn a_dielectrics_specular_color_matches_paths_traced() {
    let ball = |roughness, coat, lit| Ball {
        roughness,
        coat,
        specular: Vec3::new(0.1, 0.4, 1.0),
        lit,
        ..Ball::default()
    };
    hold(&[
        (ball(0.2, 0.0, Lit::Block), [0.022, 0.042]),
        (
            Ball {
                meshlets: true,
                taa: false,
                ..ball(0.2, 0.0, Lit::Sky)
            },
            [0.015, 0.032],
        ),
        (ball(0.2, 0.0, Lit::Sky), [0.014, 0.028]),
        (ball(0.3, 0.0, Lit::Lamp(0.0)), [0.005, 0.006]),
        (ball(0.3, 0.03, Lit::Block), [0.023, 0.044]),
    ]);
}

/// What a leaf lets through matches paths traced: under a lamp behind it, which casts shadows but
/// not the leaf's own on itself, and under a sky, whose light comes through from the ground and the
/// horizon behind it. Bare, under a clearcoat, and under a sheen. Then in a metal ball that reflects
/// a curtain, out of the view, whose light is all from behind it.
pub(crate) fn leaves_match_paths_traced() {
    let leaf = |coat, lit| Ball {
        roughness: 0.45,
        coat,
        through: 0.6,
        lit,
        ..Ball::default()
    };
    let raw = |ball| Ball { taa: false, ..ball };
    let velvet = Ball {
        sheen: (Vec3::new(0.5, 0.42, 0.3), 0.45),
        ..leaf(0.0, Lit::Lamp(0.0))
    };
    hold(&[
        (leaf(0.0, Lit::Lamp(0.0)), [0.003, 0.004]),
        (
            Ball {
                meshlets: true,
                ..raw(leaf(0.0, Lit::Lamp(0.4)))
            },
            [0.002, 0.003],
        ),
        (leaf(0.0, Lit::Sky), [0.011, 0.02]),
        (raw(leaf(0.12, Lit::Lamp(0.0))), [0.002, 0.003]),
        (leaf(0.12, Lit::Sky), [0.016, 0.026]),
        (raw(velvet), [0.002, 0.003]),
        (
            Ball {
                metal: true,
                roughness: 0.2,
                lit: Lit::Curtain,
                ..Ball::default()
            },
            [0.025, 0.035],
        ),
    ]);
}

/// Cloth's sheen matches paths traced: velvet's and a smoother, stronger one's over rough cloth, and
/// dust's over a clearcoat and over metal, whose light it lets the lesser of two shares through.
///
/// Each under a lamp, under a sky, and beside a bright block, or without TAA.
pub(crate) fn sheens_match_paths_traced() {
    let velvet = |lit| Ball {
        roughness: 0.85,
        sheen: (Vec3::new(0.9, 0.4, 0.5), 0.3),
        lit,
        ..Ball::default()
    };
    let cotton = |lit| Ball {
        roughness: 0.9,
        sheen: (Vec3::new(0.5, 0.5, 0.55), 0.65),
        lit,
        ..Ball::default()
    };
    let dusty = |metal, coat, lit| Ball {
        metal,
        roughness: 0.4,
        coat,
        sheen: (Vec3::new(0.5, 0.42, 0.3), 0.45),
        lit,
        ..Ball::default()
    };
    hold(&[
        (velvet(Lit::Sky), [0.013, 0.025]),
        (cotton(Lit::Sky), [0.015, 0.028]),
        (velvet(Lit::Lamp(0.0)), [0.004, 0.005]),
        (cotton(Lit::Lamp(0.4)), [0.005, 0.007]),
        (cotton(Lit::Block), [0.026, 0.046]),
        (
            Ball {
                taa: false,
                meshlets: true,
                ..velvet(Lit::Sky)
            },
            [0.014, 0.029],
        ),
        (dusty(true, 0.0, Lit::Sky), [0.019, 0.031]),
        (dusty(true, 0.0, Lit::Lamp(0.0)), [0.005, 0.006]),
        (dusty(false, 0.12, Lit::Sky), [0.021, 0.064]),
        (dusty(true, 0.12, Lit::Lamp(0.4)), [0.008, 0.01]),
    ]);
}
